use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::PinaraError;
use crate::workspace::strip_windows_verbatim_prefix;

/// Schema version for the lightweight Level-1 CMSIS-Pack directory index cache.
pub const CMSIS_PACK_INDEX_CACHE_SCHEMA_VERSION: u32 = 1;

/// Origin of a CMSIS-Pack root directory in priority order (Development Plan v0.2 §2.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PackRootSource {
    /// Explicitly configured by the user in `tools.toml`.
    UserConfigured,
    /// `CMSIS_PACK_ROOT` environment variable.
    CmsisPackRootEnv,
    /// `RTEPATH` parsed from Keil `<MDK_ROOT>\TOOLS.INI`.
    KeilToolsIniRtePath,
    /// Standard Windows Arm Pack cache (`%LOCALAPPDATA%\Arm\Packs`).
    LocalAppDataArmPacks,
    /// Legacy Keil MDK bundled pack folder (`<MDK_ROOT>\ARM\PACK`).
    KeilMdkArmPack,
}

impl PackRootSource {
    pub fn label(self) -> &'static str {
        match self {
            PackRootSource::UserConfigured => crate::tr!("core.tools.pack_source_user"),
            PackRootSource::CmsisPackRootEnv => crate::tr!("core.tools.pack_source_env"),
            PackRootSource::KeilToolsIniRtePath => crate::tr!("core.tools.pack_source_rtepath"),
            PackRootSource::LocalAppDataArmPacks => crate::tr!("core.tools.pack_source_appdata"),
            PackRootSource::KeilMdkArmPack => crate::tr!("core.tools.pack_source_mdk"),
        }
    }
}

/// Summary of one scanned CMSIS-Pack root folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredPackRoot {
    pub path: PathBuf,
    pub source: PackRootSource,
    pub pack_count: usize,
    #[serde(default)]
    pub dir_mtime_unix_ms: u64,
}

/// Unique CMSIS-Pack release coordinate (`<Vendor>.<Name>.<Version>`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PackId {
    pub vendor: String,
    pub name: String,
    pub version: String,
}

impl PackId {
    pub fn new(
        vendor: impl Into<String>,
        name: impl Into<String>,
        version: impl Into<String>,
    ) -> Self {
        Self {
            vendor: vendor.into(),
            name: name.into(),
            version: version.into(),
        }
    }

    pub fn display_id(&self) -> String {
        format!("{}.{}.{}", self.vendor, self.name, self.version)
    }

    pub fn package_key(&self) -> (String, String) {
        (
            self.vendor.to_ascii_lowercase(),
            self.name.to_ascii_lowercase(),
        )
    }

    pub fn matches_vendor_and_name(&self, vendor: &str, name: &str) -> bool {
        self.vendor.eq_ignore_ascii_case(vendor.trim())
            && self.name.eq_ignore_ascii_case(name.trim())
    }

    pub fn matches_version_prefix(&self, prefix: &str) -> bool {
        let clean = prefix.trim().trim_start_matches(['v', 'V']);
        if clean.is_empty() {
            return true;
        }
        let ver = self.version.trim().trim_start_matches(['v', 'V']);
        if ver == clean {
            return true;
        }
        ver.strip_prefix(clean).is_some_and(|rest| {
            rest.starts_with('.') || rest.starts_with('-') || rest.starts_with('+')
        })
    }

    /// Parses common Keil / CMSIS Pack ID strings such as:
    /// - `"Keil.STM32F1xx_DFP.2.4.1"`
    /// - `"Keil::STM32F1xx_DFP@2.4.1"`
    /// - `"Keil.STM32F1xx_DFP"`
    pub fn parse_pack_reference(raw: &str) -> Option<(String, String, Option<String>)> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        if let Some((lhs, rhs)) = trimmed.split_once("::") {
            let vendor = lhs.trim();
            if vendor.is_empty() {
                return None;
            }
            if let Some((name, ver)) = rhs.split_once('@') {
                let name = name.trim();
                let ver = ver.trim();
                if name.is_empty() {
                    return None;
                }
                return Some((
                    vendor.to_string(),
                    name.to_string(),
                    (!ver.is_empty()).then(|| ver.to_string()),
                ));
            }
            let name = rhs.trim();
            return (!name.is_empty()).then(|| (vendor.to_string(), name.to_string(), None));
        }

        let mut parts = trimmed.splitn(3, '.');
        let vendor = parts.next()?.trim();
        let name = parts.next()?.trim();
        if vendor.is_empty() || name.is_empty() {
            return None;
        }
        let version = parts
            .next()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string);
        Some((vendor.to_string(), name.to_string(), version))
    }
}

/// Compares two CMSIS-Pack semantic version strings (`MAJOR.MINOR.PATCH[-prerelease]`).
pub fn compare_pack_versions(a: &str, b: &str) -> Ordering {
    let parse_parts = |raw: &str| -> (Vec<u64>, Option<String>) {
        let trimmed = raw.trim().trim_start_matches(['v', 'V']);
        let main_and_meta = trimmed.split('+').next().unwrap_or(trimmed);
        let (core, pre) = match main_and_meta.split_once('-') {
            Some((c, p)) => (c, Some(p.to_ascii_lowercase())),
            None => (main_and_meta, None),
        };
        let nums = core
            .split('.')
            .map(|seg| {
                let digits: String = seg.chars().take_while(|c| c.is_ascii_digit()).collect();
                digits.parse::<u64>().unwrap_or(0)
            })
            .collect();
        (nums, pre)
    };

    let (nums_a, pre_a) = parse_parts(a);
    let (nums_b, pre_b) = parse_parts(b);
    let max_len = nums_a.len().max(nums_b.len());
    for idx in 0..max_len {
        let va = nums_a.get(idx).copied().unwrap_or(0);
        let vb = nums_b.get(idx).copied().unwrap_or(0);
        match va.cmp(&vb) {
            Ordering::Equal => continue,
            non_eq => return non_eq,
        }
    }
    // Stable release ranks higher than pre-release (`2.4.0 > 2.4.0-rc1`).
    match (&pre_a, &pre_b) {
        (None, None) => a.cmp(b),
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(pa), Some(pb)) => pa.cmp(pb),
    }
}

/// Level-1 lightweight directory entry for an installed `.pdsc` descriptor (no XML parsing).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CmsisPackCatalogEntry {
    pub pack_id: PackId,
    pub root_dir: PathBuf,
    pub pdsc_path: PathBuf,
    pub pdsc_mtime_unix_ms: u64,
    pub pdsc_byte_len: u64,
    pub is_dfp: bool,
}

/// Level-1 CMSIS-Pack index across all configured/discovered Pack roots.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CmsisPackIndex {
    pub schema_version: u32,
    pub indexed_unix_ms: u64,
    pub roots: Vec<DiscoveredPackRoot>,
    pub entries: Vec<CmsisPackCatalogEntry>,
}

impl Default for CmsisPackIndex {
    fn default() -> Self {
        Self::empty()
    }
}

impl CmsisPackIndex {
    pub fn empty() -> Self {
        Self {
            schema_version: CMSIS_PACK_INDEX_CACHE_SCHEMA_VERSION,
            indexed_unix_ms: 0,
            roots: Vec::new(),
            entries: Vec::new(),
        }
    }

    pub fn total_pack_count(&self) -> usize {
        self.entries.len()
    }

    pub fn dfp_count(&self) -> usize {
        self.entries.iter().filter(|e| e.is_dfp).count()
    }

    pub fn unique_package_count(&self) -> usize {
        let mut keys = std::collections::BTreeSet::new();
        for entry in &self.entries {
            keys.insert(entry.pack_id.package_key());
        }
        keys.len()
    }

    pub fn vendor_counts(&self) -> BTreeMap<String, usize> {
        let mut counts = BTreeMap::new();
        for entry in &self.entries {
            *counts.entry(entry.pack_id.vendor.clone()).or_insert(0) += 1;
        }
        counts
    }

    /// Finds the highest-version installed Pack matching `(vendor, name, optional version_prefix)`.
    pub fn find_best_matching_pack(
        &self,
        vendor: &str,
        name: &str,
        version_prefix: Option<&str>,
    ) -> Option<&CmsisPackCatalogEntry> {
        self.entries
            .iter()
            .filter(|e| {
                e.pack_id.matches_vendor_and_name(vendor, name)
                    && version_prefix.is_none_or(|p| e.pack_id.matches_version_prefix(p))
            })
            .max_by(|a, b| compare_pack_versions(&a.pack_id.version, &b.pack_id.version))
    }

    /// Orders candidate `.pdsc` entries for on-demand Level-2 chip lookup:
    /// prioritizes DFPs whose name matches the chip family prefix (e.g. `STM32F103C8` -> `STM32F1`)
    /// and prefers newer versions of each `(vendor, name)` first.
    pub fn candidate_entries_for_chip(&self, chip_query: &str) -> Vec<&CmsisPackCatalogEntry> {
        let upper = chip_query.trim().to_ascii_uppercase();
        let family_hint: String = if upper.starts_with("STM32") && upper.len() >= 7 {
            upper.chars().take(7).collect()
        } else {
            upper.chars().take(5).collect()
        };

        let mut candidates: Vec<&CmsisPackCatalogEntry> = self.entries.iter().collect();
        candidates.sort_by(|a, b| {
            let a_hint = !family_hint.is_empty()
                && a.pack_id.name.to_ascii_uppercase().contains(&family_hint);
            let b_hint = !family_hint.is_empty()
                && b.pack_id.name.to_ascii_uppercase().contains(&family_hint);
            b_hint
                .cmp(&a_hint)
                .then_with(|| b.is_dfp.cmp(&a.is_dfp))
                .then_with(|| {
                    if a.pack_id.package_key() == b.pack_id.package_key() {
                        compare_pack_versions(&b.pack_id.version, &a.pack_id.version)
                    } else {
                        a.pack_id.name.cmp(&b.pack_id.name).then_with(|| {
                            compare_pack_versions(&b.pack_id.version, &a.pack_id.version)
                        })
                    }
                })
        });
        candidates
    }
}

/// Strictly distinguishes three independent capability dimensions (Development Plan v0.2 §2.1):
/// `有芯片参数/SVD` != `有烧录后端支持` != `已通过真板验证`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PackDeviceCapabilityMatrix {
    /// Chip memory parameters and/or SVD register file exist locally from `.pdsc` / SVD directory.
    pub has_chip_spec_or_svd: bool,
    /// A Pinara flash/debug backend driver (e.g. OpenOCD target script) is mapped for this chip.
    pub has_flash_backend_support: bool,
    /// Flashing and debugging have been verified end-to-end on real physical hardware.
    pub is_hardware_board_verified: bool,
}

impl PackDeviceCapabilityMatrix {
    pub const fn from_pack_only(has_spec_or_svd: bool) -> Self {
        Self {
            has_chip_spec_or_svd: has_spec_or_svd,
            has_flash_backend_support: false,
            is_hardware_board_verified: false,
        }
    }

    pub fn chip_spec_badge(&self) -> &'static str {
        if self.has_chip_spec_or_svd {
            crate::tr!("core.tools.pack_cap_spec_ready")
        } else {
            crate::tr!("core.tools.pack_cap_spec_missing")
        }
    }

    pub fn flash_backend_badge(&self) -> &'static str {
        if self.has_flash_backend_support {
            crate::tr!("core.tools.pack_cap_backend_ready")
        } else {
            crate::tr!("core.tools.pack_cap_backend_missing")
        }
    }

    pub fn hardware_verification_badge(&self) -> &'static str {
        if self.is_hardware_board_verified {
            crate::tr!("core.tools.pack_cap_board_verified")
        } else {
            crate::tr!("core.tools.pack_cap_board_unverified")
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PackFpuKind {
    #[default]
    None,
    SinglePrecision,
    DoublePrecision,
}

impl PackFpuKind {
    pub fn from_pdsc_attr(raw: &str) -> Self {
        match raw.trim().to_ascii_uppercase().as_str() {
            "DP_FPU" | "2" => PackFpuKind::DoublePrecision,
            "SP_FPU" | "FPU" | "1" => PackFpuKind::SinglePrecision,
            _ => PackFpuKind::None,
        }
    }
}

/// Effective `<processor>` specification after `family -> subFamily -> device` inheritance.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ProcessorSpec {
    pub core: String,
    pub core_version: Option<String>,
    pub fpu: PackFpuKind,
    pub mpu: Option<bool>,
    pub endian: Option<String>,
    pub clock_hz: Option<u64>,
    pub pname: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PackMemoryKind {
    Flash,
    Ram,
    CcmRam,
    Other,
}

impl PackMemoryKind {
    pub fn classify(id_or_name: &str, access: Option<&str>, start: u64) -> Self {
        let upper = id_or_name.trim().to_ascii_uppercase();
        if upper.contains("CCM")
            || upper.contains("ITCM")
            || upper.contains("DTCM")
            || (0x1000_0000..0x1004_0000).contains(&start)
        {
            return PackMemoryKind::CcmRam;
        }
        if upper.starts_with("IROM") || upper.contains("FLASH") || upper.starts_with("ROM") {
            return PackMemoryKind::Flash;
        }
        if upper.starts_with("IRAM") || upper.contains("SRAM") || upper.starts_with("RAM") {
            return PackMemoryKind::Ram;
        }
        if let Some(acc) = access {
            let acc_low = acc.to_ascii_lowercase();
            if acc_low.contains('w') {
                return PackMemoryKind::Ram;
            }
            if acc_low.contains('r') && !acc_low.contains('w') {
                return PackMemoryKind::Flash;
            }
        }
        if (0x0800_0000..0x1000_0000).contains(&start) {
            PackMemoryKind::Flash
        } else if (0x1000_0000..0x1002_0000).contains(&start) {
            PackMemoryKind::CcmRam
        } else if (0x2000_0000..0x4000_0000).contains(&start) {
            PackMemoryKind::Ram
        } else {
            PackMemoryKind::Other
        }
    }
}

/// Effective `<memory>` address region extracted from `.pdsc`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackMemoryRegion {
    pub id: String,
    pub kind: PackMemoryKind,
    pub start: u64,
    pub size: u64,
    pub default: bool,
    pub startup: bool,
    pub access: Option<String>,
}

/// Validated `<debug svd="..."/>` reference inside a Pack directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackSvdAsset {
    pub relative_path: String,
    /// `Some` if and only if the relative path stays strictly inside `pack_root` AND exists on disk.
    pub resolved_path: Option<PathBuf>,
    pub path_rejected_traversal: bool,
}

/// Validated `<algorithm name=".../*.FLM" .../>` Flash programming algorithm reference.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackFlashAlgorithm {
    pub relative_path: String,
    /// `Some` if and only if the relative path stays strictly inside `pack_root` AND exists on disk.
    pub resolved_path: Option<PathBuf>,
    pub path_rejected_traversal: bool,
    pub start: u64,
    pub size: u64,
    pub ram_start: Option<u64>,
    pub ram_size: Option<u64>,
    pub default: bool,
}

/// Validated `<compile header="..." define="..."/>` metadata for Keil/derived `clangd` integration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackCompileHeader {
    pub header_relative: Option<String>,
    pub resolved_header_path: Option<PathBuf>,
    pub resolved_include_dir: Option<PathBuf>,
    pub define: Option<String>,
    pub path_rejected_traversal: bool,
}

/// Full Level-2 device specification resolved from a `.pdsc` `family -> subFamily -> device -> variant` tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackDeviceSpec {
    pub pack_id: PackId,
    pub pack_root_dir: PathBuf,
    pub pdsc_path: PathBuf,
    pub device_name: String,
    pub matched_variant: Option<String>,
    pub family_name: String,
    pub sub_family_name: Option<String>,
    pub vendor: Option<String>,
    pub processor: ProcessorSpec,
    pub memories: Vec<PackMemoryRegion>,
    pub svd: Option<PackSvdAsset>,
    pub algorithms: Vec<PackFlashAlgorithm>,
    pub compile_header: Option<PackCompileHeader>,
    pub capabilities: PackDeviceCapabilityMatrix,
}

impl PackDeviceSpec {
    /// Only use the SVD declared by this device's PDSC and resolved within its Pack.
    pub fn svd_asset(&self) -> Option<crate::SvdAssetRef> {
        Some(crate::SvdAssetRef {
            path: self.svd.as_ref()?.resolved_path.clone()?,
            origin: crate::SvdSourceOrigin::CmsisPack,
            device_name: Some(
                self.matched_variant
                    .as_ref()
                    .unwrap_or(&self.device_name)
                    .clone(),
            ),
            pack_id: Some(self.pack_id.display_id()),
        })
    }

    pub fn total_default_flash_bytes(&self) -> u64 {
        let default_sum: u64 = self
            .memories
            .iter()
            .filter(|m| m.kind == PackMemoryKind::Flash && m.default)
            .map(|m| m.size)
            .sum();
        if default_sum > 0 {
            default_sum
        } else {
            self.memories
                .iter()
                .filter(|m| m.kind == PackMemoryKind::Flash)
                .map(|m| m.size)
                .sum()
        }
    }

    pub fn total_default_ram_bytes(&self) -> u64 {
        let default_sum: u64 = self
            .memories
            .iter()
            .filter(|m| matches!(m.kind, PackMemoryKind::Ram | PackMemoryKind::CcmRam) && m.default)
            .map(|m| m.size)
            .sum();
        if default_sum > 0 {
            default_sum
        } else {
            self.memories
                .iter()
                .filter(|m| matches!(m.kind, PackMemoryKind::Ram | PackMemoryKind::CcmRam))
                .map(|m| m.size)
                .sum()
        }
    }

    pub fn primary_flash_region(&self) -> Option<&PackMemoryRegion> {
        self.memories
            .iter()
            .find(|m| m.kind == PackMemoryKind::Flash && (m.startup || m.default))
            .or_else(|| {
                self.memories
                    .iter()
                    .find(|m| m.kind == PackMemoryKind::Flash)
            })
    }

    pub fn primary_ram_region(&self) -> Option<&PackMemoryRegion> {
        self.memories
            .iter()
            .find(|m| m.kind == PackMemoryKind::Ram && m.default)
            .or_else(|| self.memories.iter().find(|m| m.kind == PackMemoryKind::Ram))
    }
}

/// Outcome of validating a `.pdsc`-referenced asset path (`.svd`, `.FLM`, header) against `pack_root`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SafePackAssetResolution {
    /// Safe relative path inside `pack_root` and verified to exist as a regular file on disk.
    ResolvedExisting(PathBuf),
    /// Safe relative path inside `pack_root`, but the referenced file is absent on disk.
    SafeButMissing(PathBuf),
    /// Rejected due to path traversal (`..` escaping root), drive/UNC prefix, or absolute path.
    RejectedTraversal,
}

/// Safely resolves a relative asset path declared inside a `.pdsc` file (e.g. `SVD/STM32F103xx.svd`
/// or `Flash/STM32F10x_128.FLM`), strictly blocking path traversal outside `pack_root`.
pub fn resolve_safe_pack_asset_path(
    pack_root: &Path,
    raw_relative: &str,
) -> SafePackAssetResolution {
    let trimmed = raw_relative.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return SafePackAssetResolution::RejectedTraversal;
    }
    // Reject absolute paths, UNC paths, and Windows drive prefixes (`C:\...` or `C:...`).
    if trimmed.starts_with('/') || trimmed.starts_with('\\') {
        return SafePackAssetResolution::RejectedTraversal;
    }
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return SafePackAssetResolution::RejectedTraversal;
    }

    let normalized_rel = trimmed.replace('\\', "/");
    let mut rel_parts: Vec<&str> = Vec::new();
    for part in normalized_rel.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if rel_parts.pop().is_none() {
                    return SafePackAssetResolution::RejectedTraversal;
                }
            }
            seg => {
                if Path::new(seg)
                    .components()
                    .any(|c| !matches!(c, Component::Normal(_)))
                {
                    return SafePackAssetResolution::RejectedTraversal;
                }
                rel_parts.push(seg);
            }
        }
    }

    if rel_parts.is_empty() {
        return SafePackAssetResolution::RejectedTraversal;
    }

    let clean_root = strip_windows_verbatim_prefix(pack_root);
    let mut candidate = clean_root.clone();
    for seg in rel_parts {
        candidate.push(seg);
    }

    if candidate.is_file() {
        // Guard against symlink/junction traversal escaping `pack_root`.
        if let (Ok(canon_root), Ok(canon_file)) = (
            std::fs::canonicalize(&clean_root),
            std::fs::canonicalize(&candidate),
        ) {
            let root_norm = strip_windows_verbatim_prefix(&canon_root);
            let file_norm = strip_windows_verbatim_prefix(&canon_file);
            if !file_norm.starts_with(&root_norm) {
                return SafePackAssetResolution::RejectedTraversal;
            }
            return SafePackAssetResolution::ResolvedExisting(file_norm);
        }
        SafePackAssetResolution::ResolvedExisting(candidate)
    } else {
        SafePackAssetResolution::SafeButMissing(candidate)
    }
}

/// Summary of top-level `.pdsc` package metadata + all declared device names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PdscPackageSummary {
    pub pack_id: PackId,
    pub description: Option<String>,
    pub device_names: Vec<String>,
}

/// Decodes `.pdsc` raw bytes (handling UTF-8, UTF-8 BOM, UTF-16 BOM, GBK, or Windows-1252 XML headers).
pub fn decode_pdsc_bytes(raw: &[u8]) -> String {
    if raw.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(&raw[3..]).into_owned();
    }
    if raw.starts_with(&[0xFF, 0xFE]) {
        let (cow, _, _) = encoding_rs::UTF_16LE.decode(&raw[2..]);
        return cow.into_owned();
    }
    if raw.starts_with(&[0xFE, 0xFF]) {
        let (cow, _, _) = encoding_rs::UTF_16BE.decode(&raw[2..]);
        return cow.into_owned();
    }
    if let Ok(utf8) = std::str::from_utf8(raw) {
        return utf8.to_string();
    }
    // Check XML declaration encoding attribute in first 200 ASCII bytes.
    let head = String::from_utf8_lossy(&raw[..raw.len().min(200)]).to_ascii_lowercase();
    if head.contains("gbk") || head.contains("gb2312") || head.contains("gb18030") {
        let (cow, _, _) = encoding_rs::GBK.decode(raw);
        return cow.into_owned();
    }
    let (cow, _, had_errors) = encoding_rs::GBK.decode(raw);
    if !had_errors {
        return cow.into_owned();
    }
    let (cow, _, _) = encoding_rs::WINDOWS_1252.decode(raw);
    cow.into_owned()
}

/// Parses `.pdsc` package summary and all declared device/variant names.
pub fn summarize_pdsc_bytes(
    raw: &[u8],
    pdsc_path: &Path,
) -> Result<PdscPackageSummary, PinaraError> {
    let xml = decode_pdsc_bytes(raw);
    let root = parse_xml_document(&xml).map_err(|msg| PinaraError::ConfigCorrupted {
        path: pdsc_path.to_path_buf(),
        message: msg,
    })?;
    let pkg = find_package_node(&root).ok_or_else(|| PinaraError::ConfigCorrupted {
        path: pdsc_path.to_path_buf(),
        message: "missing <package> root element in .pdsc".to_string(),
    })?;
    let pack_id = extract_pack_id(pkg);
    let description = pkg.child_text("description").map(|s| s.trim().to_string());
    let mut device_names = Vec::new();
    if let Some(devices_node) = pkg.child("devices") {
        collect_declared_device_names(devices_node, &mut device_names);
    }
    Ok(PdscPackageSummary {
        pack_id,
        description,
        device_names,
    })
}

/// Resolves a target chip (`chip_query`, e.g. `"STM32F103C8Tx"`, `"STM32F103C8"`, `"STM32F407VG"`)
/// from a single `.pdsc` byte buffer, evaluating the full `family -> subFamily -> device -> variant`
/// inheritance chain and validating `.svd` / `.FLM` / header paths against `pack_root`.
pub fn resolve_device_from_pdsc_bytes(
    raw: &[u8],
    pack_root: &Path,
    pdsc_path: &Path,
    chip_query: &str,
    preferred_pname: Option<&str>,
) -> Result<Option<PackDeviceSpec>, PinaraError> {
    let query = chip_query.trim();
    if query.is_empty() {
        return Ok(None);
    }
    let xml = decode_pdsc_bytes(raw);
    let root = parse_xml_document(&xml).map_err(|msg| PinaraError::ConfigCorrupted {
        path: pdsc_path.to_path_buf(),
        message: msg,
    })?;
    let pkg = find_package_node(&root).ok_or_else(|| PinaraError::ConfigCorrupted {
        path: pdsc_path.to_path_buf(),
        message: "missing <package> root element in .pdsc".to_string(),
    })?;

    let pack_id = extract_pack_id(pkg);
    let Some(devices_node) = pkg.child("devices") else {
        return Ok(None);
    };

    let clean_root = strip_windows_verbatim_prefix(pack_root);
    let clean_pdsc = strip_windows_verbatim_prefix(pdsc_path);

    let mut best_match: Option<(u8, PackDeviceSpec)> = None;

    for family_node in devices_node.children_named("family") {
        let family_name = family_node
            .attr("Dfamily")
            .unwrap_or_default()
            .trim()
            .to_string();

        // Devices directly under <family>
        for dev_node in family_node.children_named("device") {
            consider_device_node(
                dev_node,
                &family_name,
                None,
                &[family_node],
                query,
                preferred_pname,
                &pack_id,
                &clean_root,
                &clean_pdsc,
                &mut best_match,
            );
        }

        // <subFamily> children under <family>
        for sub_node in family_node.children_named("subFamily") {
            let sub_name = sub_node
                .attr("DsubFamily")
                .unwrap_or_default()
                .trim()
                .to_string();

            for dev_node in sub_node.children_named("device") {
                consider_device_node(
                    dev_node,
                    &family_name,
                    Some(sub_name.as_str()),
                    &[family_node, sub_node],
                    query,
                    preferred_pname,
                    &pack_id,
                    &clean_root,
                    &clean_pdsc,
                    &mut best_match,
                );
            }
        }
    }

    Ok(best_match.map(|(_, spec)| spec))
}

#[derive(Debug, Clone, Default)]
struct RawMemoryAttr {
    id: String,
    start: u64,
    size: u64,
    default: bool,
    startup: bool,
    access: Option<String>,
}

#[derive(Debug, Clone, Default)]
struct RawAlgorithmAttr {
    name: String,
    start: u64,
    size: u64,
    ram_start: Option<u64>,
    ram_size: Option<u64>,
    default: bool,
}

#[derive(Debug, Clone, Default)]
struct InheritedDeviceProps {
    vendor: Option<String>,
    core: Option<String>,
    core_version: Option<String>,
    fpu: Option<PackFpuKind>,
    mpu: Option<bool>,
    endian: Option<String>,
    clock_hz: Option<u64>,
    pname: Option<String>,
    svd_rel: Option<String>,
    header_rel: Option<String>,
    define: Option<String>,
    memories: Vec<RawMemoryAttr>,
    algorithms: Vec<RawAlgorithmAttr>,
}

impl InheritedDeviceProps {
    fn resolve_effective_pname(
        chain: &[&XmlNode],
        preferred_pname: Option<&str>,
    ) -> Result<Option<String>, ()> {
        let requested = preferred_pname.map(str::trim).filter(|s| !s.is_empty());
        let mut declared_pnames: Vec<String> = Vec::new();
        for node in chain {
            for proc_node in node.children_named("processor") {
                if let Some(p) = proc_node
                    .attr("Pname")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    && !declared_pnames
                        .iter()
                        .any(|existing| existing.eq_ignore_ascii_case(p))
                {
                    declared_pnames.push(p.to_string());
                }
            }
        }

        if let Some(want) = requested {
            if let Some(matched) = declared_pnames
                .iter()
                .find(|have| have.eq_ignore_ascii_case(want))
            {
                Ok(Some(matched.clone()))
            } else {
                Err(())
            }
        } else {
            Ok(declared_pnames.into_iter().next())
        }
    }

    fn apply_node_props(&mut self, node: &XmlNode, active_pname: Option<&str>) {
        if let Some(v) = node
            .attr("Dvendor")
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            self.vendor = Some(v.to_string());
        }
        if let Some(p) = active_pname {
            self.pname = Some(p.to_string());
        }

        let pname_matches = |child: &XmlNode| -> bool {
            let child_pname = child.attr("Pname").map(str::trim).filter(|s| !s.is_empty());
            match (active_pname, child_pname) {
                (_, None) => true,
                (Some(want), Some(have)) => have.eq_ignore_ascii_case(want),
                (None, Some(_)) => false,
            }
        };

        for proc_node in node.children_named("processor") {
            if !pname_matches(proc_node) {
                continue;
            }
            if let Some(p) = proc_node
                .attr("Pname")
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                self.pname = Some(p.to_string());
            }
            if let Some(c) = proc_node.attr("Dcore") {
                self.core = Some(c.trim().to_string());
            }
            if let Some(cv) = proc_node.attr("DcoreVersion") {
                self.core_version = Some(cv.trim().to_string());
            }
            if let Some(fpu) = proc_node.attr("Dfpu") {
                self.fpu = Some(PackFpuKind::from_pdsc_attr(fpu));
            }
            if let Some(mpu) = proc_node.attr("Dmpu") {
                self.mpu = Some(matches!(
                    mpu.trim().to_ascii_uppercase().as_str(),
                    "MPU" | "1" | "TRUE"
                ));
            }
            if let Some(end) = proc_node.attr("Dendian") {
                self.endian = Some(end.trim().to_string());
            }
            if let Some(clk) = proc_node.attr("Dclock").and_then(parse_pdsc_u64) {
                self.clock_hz = Some(clk);
            }
        }

        for dbg_node in node.children_named("debug") {
            if !pname_matches(dbg_node) {
                continue;
            }
            if let Some(svd) = dbg_node.attr("svd")
                && !svd.trim().is_empty()
            {
                self.svd_rel = Some(svd.trim().to_string());
            }
        }

        for cmp_node in node.children_named("compile") {
            if !pname_matches(cmp_node) {
                continue;
            }
            if let Some(hdr) = cmp_node.attr("header")
                && !hdr.trim().is_empty()
            {
                self.header_rel = Some(hdr.trim().to_string());
            }
            if let Some(def) = cmp_node.attr("define")
                && !def.trim().is_empty()
            {
                self.define = Some(def.trim().to_string());
            }
        }

        for mem_node in node.children_named("memory") {
            if !pname_matches(mem_node) {
                continue;
            }
            let id = mem_node
                .attr("id")
                .or_else(|| mem_node.attr("name"))
                .unwrap_or("MEM")
                .trim()
                .to_string();
            let Some(start) = mem_node.attr("start").and_then(parse_pdsc_u64) else {
                continue;
            };
            let Some(size) = mem_node.attr("size").and_then(parse_pdsc_u64) else {
                continue;
            };
            let default = mem_node
                .attr("default")
                .is_some_and(|v| v.trim() == "1" || v.trim().eq_ignore_ascii_case("true"));
            let startup = mem_node
                .attr("startup")
                .is_some_and(|v| v.trim() == "1" || v.trim().eq_ignore_ascii_case("true"));
            let access = mem_node.attr("access").map(|s| s.trim().to_string());

            let entry = RawMemoryAttr {
                id: id.clone(),
                start,
                size,
                default,
                startup,
                access,
            };
            if let Some(existing) = self
                .memories
                .iter_mut()
                .find(|m| m.id.eq_ignore_ascii_case(&id))
            {
                *existing = entry;
            } else {
                self.memories.push(entry);
            }
        }

        for alg_node in node.children_named("algorithm") {
            if !pname_matches(alg_node) {
                continue;
            }
            let Some(name) = alg_node
                .attr("name")
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let start = alg_node.attr("start").and_then(parse_pdsc_u64).unwrap_or(0);
            let size = alg_node.attr("size").and_then(parse_pdsc_u64).unwrap_or(0);
            let ram_start = alg_node.attr("RAMstart").and_then(parse_pdsc_u64);
            let ram_size = alg_node.attr("RAMsize").and_then(parse_pdsc_u64);
            let default = alg_node
                .attr("default")
                .is_some_and(|v| v.trim() == "1" || v.trim().eq_ignore_ascii_case("true"));

            let entry = RawAlgorithmAttr {
                name: name.to_string(),
                start,
                size,
                ram_start,
                ram_size,
                default,
            };
            if let Some(existing) = self
                .algorithms
                .iter_mut()
                .find(|a| a.name.eq_ignore_ascii_case(name) && a.start == start)
            {
                *existing = entry;
            } else {
                self.algorithms.push(entry);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn consider_device_node(
    dev_node: &XmlNode,
    family_name: &str,
    sub_family_name: Option<&str>,
    ancestors: &[&XmlNode],
    query: &str,
    preferred_pname: Option<&str>,
    pack_id: &PackId,
    pack_root: &Path,
    pdsc_path: &Path,
    best_match: &mut Option<(u8, PackDeviceSpec)>,
) {
    let dname = dev_node.attr("Dname").unwrap_or_default().trim();
    if dname.is_empty() {
        return;
    }

    // Score: 4 = exact variant match, 3 = exact Dname match, 2 = wildcard match, 1 = package-stripped match.
    let mut matched_score: u8 = 0;
    let mut matched_variant: Option<String> = None;
    let mut variant_node_matched: Option<&XmlNode> = None;

    for var_node in dev_node.children_named("variant") {
        let vname = var_node.attr("Dvariant").unwrap_or_default().trim();
        if vname.is_empty() {
            continue;
        }
        if vname.eq_ignore_ascii_case(query) {
            matched_score = 4;
            matched_variant = Some(vname.to_string());
            variant_node_matched = Some(var_node);
            break;
        } else if matched_score < 2 && matches_pdsc_device_pattern(vname, query) {
            matched_score = 2;
            matched_variant = Some(vname.to_string());
            variant_node_matched = Some(var_node);
        }
    }

    if matched_score < 3 && dname.eq_ignore_ascii_case(query) {
        matched_score = 3;
    } else if matched_score < 2 && matches_pdsc_device_pattern(dname, query) {
        matched_score = 2;
    } else if matched_score == 0 && matches_package_stripped_chip(dname, query) {
        matched_score = 1;
    }

    if matched_score == 0 {
        return;
    }
    if best_match
        .as_ref()
        .is_some_and(|(prev_score, _)| *prev_score >= matched_score)
    {
        return;
    }

    let mut chain: Vec<&XmlNode> = Vec::with_capacity(ancestors.len() + 2);
    chain.extend_from_slice(ancestors);
    chain.push(dev_node);
    if let Some(vnode) = variant_node_matched {
        chain.push(vnode);
    }

    let Ok(effective_pname) =
        InheritedDeviceProps::resolve_effective_pname(&chain, preferred_pname)
    else {
        return;
    };

    let mut ctx = InheritedDeviceProps::default();
    for node in &chain {
        ctx.apply_node_props(node, effective_pname.as_deref());
    }

    let memories: Vec<PackMemoryRegion> = ctx
        .memories
        .into_iter()
        .map(|m| {
            let kind = PackMemoryKind::classify(&m.id, m.access.as_deref(), m.start);
            PackMemoryRegion {
                id: m.id,
                kind,
                start: m.start,
                size: m.size,
                default: m.default,
                startup: m.startup,
                access: m.access,
            }
        })
        .collect();

    let svd = ctx
        .svd_rel
        .map(|rel| match resolve_safe_pack_asset_path(pack_root, &rel) {
            SafePackAssetResolution::ResolvedExisting(path) => PackSvdAsset {
                relative_path: rel,
                resolved_path: Some(path),
                path_rejected_traversal: false,
            },
            SafePackAssetResolution::SafeButMissing(_) => PackSvdAsset {
                relative_path: rel,
                resolved_path: None,
                path_rejected_traversal: false,
            },
            SafePackAssetResolution::RejectedTraversal => PackSvdAsset {
                relative_path: rel,
                resolved_path: None,
                path_rejected_traversal: true,
            },
        });

    let algorithms: Vec<PackFlashAlgorithm> = ctx
        .algorithms
        .into_iter()
        .map(|alg| {
            let (resolved_path, path_rejected_traversal) =
                match resolve_safe_pack_asset_path(pack_root, &alg.name) {
                    SafePackAssetResolution::ResolvedExisting(p) => (Some(p), false),
                    SafePackAssetResolution::SafeButMissing(_) => (None, false),
                    SafePackAssetResolution::RejectedTraversal => (None, true),
                };
            PackFlashAlgorithm {
                relative_path: alg.name,
                resolved_path,
                path_rejected_traversal,
                start: alg.start,
                size: alg.size,
                ram_start: alg.ram_start,
                ram_size: alg.ram_size,
                default: alg.default,
            }
        })
        .collect();

    let compile_header = if ctx.header_rel.is_some() || ctx.define.is_some() {
        let mut resolved_header_path = None;
        let mut resolved_include_dir = None;
        let mut path_rejected_traversal = false;
        if let Some(hdr) = &ctx.header_rel {
            match resolve_safe_pack_asset_path(pack_root, hdr) {
                SafePackAssetResolution::ResolvedExisting(p) => {
                    resolved_include_dir = p.parent().map(Path::to_path_buf);
                    resolved_header_path = Some(p);
                }
                SafePackAssetResolution::SafeButMissing(p) => {
                    resolved_include_dir = p.parent().filter(|d| d.is_dir()).map(Path::to_path_buf);
                }
                SafePackAssetResolution::RejectedTraversal => {
                    path_rejected_traversal = true;
                }
            }
        }
        Some(PackCompileHeader {
            header_relative: ctx.header_rel,
            resolved_header_path,
            resolved_include_dir,
            define: ctx.define,
            path_rejected_traversal,
        })
    } else {
        None
    };

    let has_spec_or_svd =
        !memories.is_empty() || svd.as_ref().is_some_and(|s| s.resolved_path.is_some());

    let spec = PackDeviceSpec {
        pack_id: pack_id.clone(),
        pack_root_dir: pack_root.to_path_buf(),
        pdsc_path: pdsc_path.to_path_buf(),
        device_name: dname.to_string(),
        matched_variant,
        family_name: family_name.to_string(),
        sub_family_name: sub_family_name.map(str::to_string),
        vendor: ctx.vendor,
        processor: ProcessorSpec {
            core: ctx.core.unwrap_or_default(),
            core_version: ctx.core_version,
            fpu: ctx.fpu.unwrap_or_default(),
            mpu: ctx.mpu,
            endian: ctx.endian,
            clock_hz: ctx.clock_hz,
            pname: ctx.pname,
        },
        memories,
        svd,
        algorithms,
        compile_header,
        capabilities: PackDeviceCapabilityMatrix::from_pack_only(has_spec_or_svd),
    };

    *best_match = Some((matched_score, spec));
}

fn collect_declared_device_names(devices_node: &XmlNode, out: &mut Vec<String>) {
    for fam in devices_node.children_named("family") {
        for dev in fam.children_named("device") {
            if let Some(dname) = dev.attr("Dname").map(str::trim).filter(|s| !s.is_empty()) {
                out.push(dname.to_string());
            }
        }
        for sub in fam.children_named("subFamily") {
            for dev in sub.children_named("device") {
                if let Some(dname) = dev.attr("Dname").map(str::trim).filter(|s| !s.is_empty()) {
                    out.push(dname.to_string());
                }
            }
        }
    }
}

fn extract_pack_id(pkg: &XmlNode) -> PackId {
    let vendor = pkg
        .child_text("vendor")
        .unwrap_or("Unknown")
        .trim()
        .to_string();
    let name = pkg
        .child_text("name")
        .unwrap_or("Unknown")
        .trim()
        .to_string();
    let version = pkg
        .child("releases")
        .and_then(|rels| {
            rels.children_named("release")
                .filter_map(|r| r.attr("version"))
                .max_by(|a, b| compare_pack_versions(a, b))
        })
        .unwrap_or("0.0.0")
        .trim()
        .to_string();
    PackId {
        vendor,
        name,
        version,
    }
}

fn find_package_node(nodes: &[XmlNode]) -> Option<&XmlNode> {
    nodes
        .iter()
        .find(|n| n.name.eq_ignore_ascii_case("package"))
}

fn parse_pdsc_u64(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    if let Some(hex) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        u64::from_str_radix(hex, 16).ok()
    } else {
        trimmed.parse::<u64>().ok()
    }
}

/// Matches CMSIS-Pack device pattern (supports `*`, `?`, `x` trailing wildcard, and `[ABC]` char sets).
fn matches_pdsc_device_pattern(pattern: &str, query: &str) -> bool {
    let p_bytes = pattern.as_bytes();
    let q_bytes = query.as_bytes();
    matches_pattern_inner(p_bytes, q_bytes)
}

fn matches_pattern_inner(p: &[u8], q: &[u8]) -> bool {
    if p.is_empty() {
        return q.is_empty();
    }
    if p[0] == b'*' {
        return matches_pattern_inner(&p[1..], q)
            || (!q.is_empty() && matches_pattern_inner(p, &q[1..]));
    }
    if p[0] == b'[' {
        let Some(close_idx) = p.iter().position(|&b| b == b']') else {
            return false;
        };
        if q.is_empty() {
            return false;
        }
        let q_up = q[0].to_ascii_uppercase();
        let matched = p[1..close_idx]
            .iter()
            .any(|&ch| ch.to_ascii_uppercase() == q_up);
        return matched && matches_pattern_inner(&p[close_idx + 1..], &q[1..]);
    }
    if q.is_empty() {
        return false;
    }
    let char_ok = p[0] == b'?'
        || (p[0] == b'x' && q[0].is_ascii_alphanumeric())
        || p[0].eq_ignore_ascii_case(&q[0]);
    char_ok && matches_pattern_inner(&p[1..], &q[1..])
}

/// Matches CubeMX MCU names with package/temp suffix (e.g. `STM32F103C8Tx` or `STM32F103C8T6`)
/// against a shorter Keil `<device Dname="STM32F103C8">`.
fn matches_package_stripped_chip(dname: &str, query: &str) -> bool {
    if query.len() > dname.len() && query.len() <= dname.len() + 3 {
        let (head, tail) = query.split_at(dname.len());
        head.eq_ignore_ascii_case(dname) && tail.chars().all(|c| c.is_ascii_alphanumeric())
    } else {
        false
    }
}

// -----------------------------------------------------------------------------
// Minimal zero-dependency XML DOM parser tailored for CMSIS-Pack `.pdsc` files
// -----------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct XmlNode {
    name: String,
    attrs: Vec<(String, String)>,
    text: String,
    children: Vec<XmlNode>,
}

impl XmlNode {
    fn attr(&self, key: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.as_str())
    }

    fn child(&self, tag: &str) -> Option<&XmlNode> {
        self.children
            .iter()
            .find(|c| c.name.eq_ignore_ascii_case(tag))
    }

    fn child_text(&self, tag: &str) -> Option<&str> {
        self.child(tag).map(|c| c.text.as_str())
    }

    fn children_named<'a>(&'a self, tag: &'a str) -> impl Iterator<Item = &'a XmlNode> {
        self.children
            .iter()
            .filter(move |c| c.name.eq_ignore_ascii_case(tag))
    }
}

fn parse_xml_document(input: &str) -> Result<Vec<XmlNode>, String> {
    let bytes = input.as_bytes();
    let mut pos = 0usize;
    let mut root_children: Vec<XmlNode> = Vec::new();
    let mut stack: Vec<XmlNode> = Vec::new();

    while pos < bytes.len() {
        if let Some(lt_rel) = bytes[pos..].iter().position(|&b| b == b'<') {
            if lt_rel > 0
                && let Some(top) = stack.last_mut()
            {
                let text_slice = &input[pos..pos + lt_rel];
                if !text_slice.trim().is_empty() {
                    top.text.push_str(&unescape_xml(text_slice));
                }
            }
            pos += lt_rel;
        } else {
            break;
        }

        let rest = &input[pos..];
        if let Some(after_comment) = rest.strip_prefix("<!--") {
            let Some(end) = after_comment.find("-->") else {
                return Err("unterminated XML comment".to_string());
            };
            pos += 4 + end + 3;
            continue;
        }
        if let Some(after_cdata) = rest.strip_prefix("<![CDATA[") {
            let Some(end) = after_cdata.find("]]>") else {
                return Err("unterminated XML CDATA section".to_string());
            };
            if let Some(top) = stack.last_mut() {
                top.text.push_str(&after_cdata[..end]);
            }
            pos += 9 + end + 3;
            continue;
        }
        if let Some(after_pi) = rest.strip_prefix("<?") {
            let Some(end) = after_pi.find("?>") else {
                return Err("unterminated XML processing instruction".to_string());
            };
            pos += 2 + end + 2;
            continue;
        }
        if rest.starts_with("<!") {
            pos += skip_xml_declaration(rest)?;
            continue;
        }
        if let Some(after_close) = rest.strip_prefix("</") {
            let Some(gt) = after_close.find('>') else {
                return Err("unterminated closing XML tag".to_string());
            };
            let close_name = strip_ns_prefix(after_close[..gt].trim());
            pos += 2 + gt + 1;
            let Some(finished) = stack.pop() else {
                return Err(format!("unexpected closing tag </{close_name}>"));
            };
            if !finished.name.eq_ignore_ascii_case(close_name) {
                return Err(format!(
                    "mismatched closing tag: expected </{}>, found </{close_name}>",
                    finished.name
                ));
            }
            if let Some(parent) = stack.last_mut() {
                parent.children.push(finished);
            } else {
                root_children.push(finished);
            }
            continue;
        }

        let (node, self_closing, consumed) = parse_open_tag(rest)?;
        pos += consumed;
        if self_closing {
            if let Some(parent) = stack.last_mut() {
                parent.children.push(node);
            } else {
                root_children.push(node);
            }
        } else {
            stack.push(node);
        }
    }

    if let Some(unclosed) = stack.last() {
        return Err(format!("unclosed XML element <{}>", unclosed.name));
    }

    Ok(root_children)
}

fn skip_xml_declaration(rest: &str) -> Result<usize, String> {
    let b = rest.as_bytes();
    let mut idx = 2usize;
    let mut bracket_depth = 0usize;
    let mut quote: Option<u8> = None;
    while idx < b.len() {
        let ch = b[idx];
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            }
        } else {
            match ch {
                b'"' | b'\'' => quote = Some(ch),
                b'[' => bracket_depth += 1,
                b']' => bracket_depth = bracket_depth.saturating_sub(1),
                b'>' if bracket_depth == 0 => return Ok(idx + 1),
                _ => {}
            }
        }
        idx += 1;
    }
    Err("unterminated XML declaration".to_string())
}

fn parse_open_tag(rest: &str) -> Result<(XmlNode, bool, usize), String> {
    let b = rest.as_bytes();
    let mut idx = 1usize;
    let mut quote: Option<u8> = None;
    let mut gt_pos: Option<usize> = None;
    while idx < b.len() {
        let ch = b[idx];
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            }
        } else if ch == b'"' || ch == b'\'' {
            quote = Some(ch);
        } else if ch == b'>' {
            gt_pos = Some(idx);
            break;
        }
        idx += 1;
    }
    let Some(end_gt) = gt_pos else {
        return Err("unterminated opening XML tag".to_string());
    };

    let mut inner = &rest[1..end_gt];
    let self_closing = inner.trim_end().ends_with('/');
    if self_closing {
        let trimmed = inner.trim_end();
        inner = &trimmed[..trimmed.len() - 1];
    }

    let inner = inner.trim();
    if inner.is_empty() {
        return Err("empty XML tag <>".to_string());
    }

    let name_end = inner
        .find(|c: char| c.is_whitespace())
        .unwrap_or(inner.len());
    let raw_name = &inner[..name_end];
    let name = strip_ns_prefix(raw_name).to_string();
    let attrs = parse_tag_attributes(&inner[name_end..])?;

    Ok((
        XmlNode {
            name,
            attrs,
            text: String::new(),
            children: Vec::new(),
        },
        self_closing,
        end_gt + 1,
    ))
}

fn parse_tag_attributes(mut s: &str) -> Result<Vec<(String, String)>, String> {
    let mut attrs = Vec::new();
    loop {
        s = s.trim_start();
        if s.is_empty() {
            break;
        }
        let eq_pos = s
            .find('=')
            .ok_or_else(|| format!("malformed XML attribute near `{}`", &s[..s.len().min(24)]))?;
        let key = strip_ns_prefix(s[..eq_pos].trim()).to_string();
        s = s[eq_pos + 1..].trim_start();
        let Some(quote_ch) = s.chars().next().filter(|&c| c == '"' || c == '\'') else {
            return Err(format!("expected quoted attribute value for `{key}`"));
        };
        s = &s[quote_ch.len_utf8()..];
        let close_pos = s
            .find(quote_ch)
            .ok_or_else(|| format!("unterminated attribute value for `{key}`"))?;
        let val = unescape_xml(&s[..close_pos]);
        attrs.push((key, val));
        s = &s[close_pos + quote_ch.len_utf8()..];
    }
    Ok(attrs)
}

fn strip_ns_prefix(name: &str) -> &str {
    match name.split_once(':') {
        Some((_, local)) if !local.is_empty() => local,
        _ => name,
    }
}

fn unescape_xml(raw: &str) -> String {
    if !raw.contains('&') {
        return raw.to_string();
    }
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        if let Some(semi) = after.find(';') {
            let entity = &after[..semi];
            match entity {
                "amp" => out.push('&'),
                "lt" => out.push('<'),
                "gt" => out.push('>'),
                "quot" => out.push('"'),
                "apos" => out.push('\''),
                _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                    if let Ok(code) = u32::from_str_radix(&entity[2..], 16)
                        && let Some(ch) = char::from_u32(code)
                    {
                        out.push(ch);
                    }
                }
                _ if entity.starts_with('#') => {
                    if let Ok(code) = entity[1..].parse::<u32>()
                        && let Some(ch) = char::from_u32(code)
                    {
                        out.push(ch);
                    }
                }
                _ => {
                    out.push('&');
                    out.push_str(entity);
                    out.push(';');
                }
            }
            rest = &after[semi + 1..];
        } else {
            out.push('&');
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_pack_test_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("pinara-pdsc-{tag}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create temp pdsc dir");
        dir
    }

    const SYNTHETIC_STM32_PDSC: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<package schemaVersion="1.7.2" xmlns:xs="http://www.w3.org/2001/XMLSchema-instance">
  <vendor>Keil</vendor>
  <name>STM32F4xx_DFP</name>
  <description>STMicroelectronics STM32F4 Series Device Support</description>
  <releases>
    <release version="2.17.1" date="2024-06-01">Latest release</release>
    <release version="2.9.0" date="2020-01-01">Old release</release>
  </releases>
  <devices>
    <family Dfamily="STM32F4 Series" Dvendor="STMicroelectronics:13">
      <processor Dcore="Cortex-M4" DcoreVersion="r0p1" Dfpu="1" Dmpu="1" Dendian="Little-endian"/>
      <compile header="Drivers/CMSIS/Device/ST/STM32F4xx/Include/stm32f4xx.h"/>
      <subFamily DsubFamily="STM32F407">
        <processor Dclock="168000000"/>
        <debug svd="CMSIS/SVD/STM32F407.svd"/>
        <compile define="STM32F407xx"/>
        <memory id="IRAM2" start="0x10000000" size="0x10000" init="0" default="0"/>
        <device Dname="STM32F407VE">
          <memory id="IROM1" start="0x08000000" size="0x80000" startup="1" default="1"/>
          <memory id="IRAM1" start="0x20000000" size="0x20000" init="0" default="1"/>
          <algorithm name="CMSIS/Flash/STM32F4xx_512.FLM" start="0x08000000" size="0x80000" RAMstart="0x20000000" RAMsize="0x4000" default="1"/>
          <variant Dvariant="STM32F407VETx">
            <feature type="QFP" n="100"/>
          </variant>
        </device>
        <device Dname="STM32F407VG">
          <memory id="IROM1" start="0x08000000" size="0x100000" startup="1" default="1"/>
          <memory id="IRAM1" start="0x20000000" size="0x20000" init="0" default="1"/>
          <!-- Malicious traversal paths that must be blocked -->
          <debug svd="..\..\secrets\outside.svd"/>
          <algorithm name="../escape.FLM" start="0x08000000" size="0x100000" default="1"/>
        </device>
      </subFamily>
    </family>
  </devices>
</package>
"#;

    #[test]
    fn resolves_pdsc_inheritance_chain_and_blocks_path_traversal() {
        let pack_root = unique_pack_test_dir("inherit");
        let svd_file = pack_root.join("CMSIS").join("SVD").join("STM32F407.svd");
        let flm_file = pack_root
            .join("CMSIS")
            .join("Flash")
            .join("STM32F4xx_512.FLM");
        let hdr_file = pack_root
            .join("Drivers")
            .join("CMSIS")
            .join("Device")
            .join("ST")
            .join("STM32F4xx")
            .join("Include")
            .join("stm32f4xx.h");
        std::fs::create_dir_all(svd_file.parent().unwrap()).unwrap();
        std::fs::create_dir_all(flm_file.parent().unwrap()).unwrap();
        std::fs::create_dir_all(hdr_file.parent().unwrap()).unwrap();
        std::fs::write(&svd_file, "<device/>").unwrap();
        std::fs::write(&flm_file, b"\x7fELF").unwrap();
        std::fs::write(&hdr_file, "/* stm32f4xx.h */").unwrap();
        let pdsc_path = pack_root.join("Keil.STM32F4xx_DFP.pdsc");

        // 1. Match via `<variant Dvariant="STM32F407VETx">` inheriting family + subFamily + device
        let spec = resolve_device_from_pdsc_bytes(
            SYNTHETIC_STM32_PDSC.as_bytes(),
            &pack_root,
            &pdsc_path,
            "STM32F407VETx",
            None,
        )
        .expect("parse pdsc")
        .expect("must match STM32F407VETx");

        assert_eq!(spec.pack_id.vendor, "Keil");
        assert_eq!(spec.pack_id.name, "STM32F4xx_DFP");
        assert_eq!(spec.pack_id.version, "2.17.1");
        assert_eq!(spec.device_name, "STM32F407VE");
        assert_eq!(spec.matched_variant.as_deref(), Some("STM32F407VETx"));
        assert_eq!(spec.family_name, "STM32F4 Series");
        assert_eq!(spec.sub_family_name.as_deref(), Some("STM32F407"));
        assert_eq!(spec.processor.core, "Cortex-M4");
        assert_eq!(spec.processor.fpu, PackFpuKind::SinglePrecision);
        assert_eq!(spec.processor.mpu, Some(true));
        assert_eq!(spec.processor.clock_hz, Some(168_000_000));
        assert_eq!(spec.total_default_flash_bytes(), 512 * 1024);
        assert_eq!(spec.total_default_ram_bytes(), 128 * 1024);
        // CCMRAM (`0x10000000`) inherited from subFamily + IROM1/IRAM1 from device
        assert_eq!(spec.memories.len(), 3);
        assert!(
            spec.memories
                .iter()
                .any(|m| m.kind == PackMemoryKind::CcmRam && m.size == 64 * 1024)
        );
        let asset = spec.svd_asset().expect("device SVD");
        assert_eq!(asset.device_name.as_deref(), Some("STM32F407VETx"));
        assert_eq!(asset.pack_id, Some(spec.pack_id.display_id()));
        assert_eq!(Some(asset.path), spec.svd.as_ref().unwrap().resolved_path);
        assert!(!spec.svd.as_ref().unwrap().path_rejected_traversal);
        assert_eq!(spec.algorithms.len(), 1);
        assert!(spec.algorithms[0].resolved_path.is_some());
        let hdr = spec.compile_header.as_ref().unwrap();
        assert_eq!(hdr.define.as_deref(), Some("STM32F407xx"));
        assert!(hdr.resolved_include_dir.is_some());

        // Capability matrix strictly distinguishes Pack Spec != Flash Backend != Hardware Verified
        assert!(spec.capabilities.has_chip_spec_or_svd);
        assert!(!spec.capabilities.has_flash_backend_support);
        assert!(!spec.capabilities.is_hardware_board_verified);

        // 2. Match STM32F407VG with malicious `..` paths -> traversal rejected!
        let bad_spec = resolve_device_from_pdsc_bytes(
            SYNTHETIC_STM32_PDSC.as_bytes(),
            &pack_root,
            &pdsc_path,
            "STM32F407VG",
            None,
        )
        .expect("parse pdsc")
        .expect("must match STM32F407VG");
        let bad_svd = bad_spec.svd.as_ref().unwrap();
        assert!(bad_svd.resolved_path.is_none());
        assert!(bad_svd.path_rejected_traversal);
        assert!(bad_spec.svd_asset().is_none());
        assert!(bad_spec.algorithms[0].resolved_path.is_none());
        assert!(bad_spec.algorithms[0].path_rejected_traversal);

        // Also reject drive-letter and UNC paths directly
        assert_eq!(
            resolve_safe_pack_asset_path(&pack_root, r"C:\Windows\System32\cmd.exe"),
            SafePackAssetResolution::RejectedTraversal
        );
        assert_eq!(
            resolve_safe_pack_asset_path(&pack_root, r"\\evil\share\a.svd"),
            SafePackAssetResolution::RejectedTraversal
        );

        let _ = std::fs::remove_dir_all(&pack_root);
    }

    #[test]
    fn compares_pack_versions_semantically_and_parses_pack_references() {
        assert_eq!(compare_pack_versions("2.10.0", "2.9.0"), Ordering::Greater);
        assert_eq!(
            compare_pack_versions("2.4.0", "2.4.0-rc1"),
            Ordering::Greater
        );
        assert_eq!(
            PackId::parse_pack_reference("Keil.STM32F1xx_DFP.2.4.1"),
            Some((
                "Keil".to_string(),
                "STM32F1xx_DFP".to_string(),
                Some("2.4.1".to_string())
            ))
        );
        assert_eq!(
            PackId::parse_pack_reference("STMicroelectronics::STM32G4xx_DFP@1.6.0"),
            Some((
                "STMicroelectronics".to_string(),
                "STM32G4xx_DFP".to_string(),
                Some("1.6.0".to_string())
            ))
        );
    }

    #[test]
    fn dual_core_pdsc_inherits_all_attributes_under_single_effective_pname() {
        let pack_root = unique_pack_test_dir("dual-core");
        std::fs::create_dir_all(pack_root.join("SVD")).unwrap();
        std::fs::create_dir_all(pack_root.join("Flash")).unwrap();
        std::fs::write(pack_root.join("SVD").join("STM32H7x_CM7.svd"), "<device/>").unwrap();
        std::fs::write(pack_root.join("SVD").join("STM32H7x_CM4.svd"), "<device/>").unwrap();
        std::fs::write(pack_root.join("Flash").join("STM32H7_CM7.FLM"), b"\x7fELF").unwrap();
        std::fs::write(pack_root.join("Flash").join("STM32H7_CM4.FLM"), b"\x7fELF").unwrap();

        let dual_pdsc = r#"<?xml version="1.0" encoding="UTF-8"?>
<package schemaVersion="1.7.2">
  <vendor>Keil</vendor>
  <name>STM32H7xx_DFP</name>
  <releases><release version="3.1.0"/></releases>
  <devices>
    <family Dfamily="STM32H7 Series" Dvendor="STMicroelectronics:13">
      <memory id="D3_SRAM" start="0x38000000" size="0x00010000" default="0"/>
      <memory Pname="CM7" id="IRAM1" start="0x24000000" size="0x00080000" default="1"/>
      <memory Pname="CM4" id="IRAM1" start="0x10000000" size="0x00048000" default="1"/>
      <subFamily DsubFamily="STM32H745">
        <processor Pname="CM7" Dcore="Cortex-M7" Dfpu="DP_FPU" Dmpu="MPU" Dclock="480000000"/>
        <processor Pname="CM4" Dcore="Cortex-M4" Dfpu="SP_FPU" Dmpu="MPU" Dclock="240000000"/>
        <debug Pname="CM7" svd="SVD/STM32H7x_CM7.svd"/>
        <debug Pname="CM4" svd="SVD/STM32H7x_CM4.svd"/>
        <compile Pname="CM7" header="Inc/stm32h7xx.h" define="CORE_CM7"/>
        <compile Pname="CM4" header="Inc/stm32h7xx.h" define="CORE_CM4"/>
        <device Dname="STM32H745XIHx">
          <memory Pname="CM7" id="IROM1" start="0x08000000" size="0x00100000" startup="1" default="1"/>
          <memory Pname="CM4" id="IROM1" start="0x08100000" size="0x00100000" startup="1" default="1"/>
          <algorithm Pname="CM7" name="Flash/STM32H7_CM7.FLM" start="0x08000000" size="0x00100000" default="1"/>
          <algorithm Pname="CM4" name="Flash/STM32H7_CM4.FLM" start="0x08100000" size="0x00100000" default="1"/>
        </device>
      </subFamily>
    </family>
  </devices>
</package>"#;
        let pdsc_path = pack_root.join("Keil.STM32H7xx_DFP.pdsc");

        // 1. Unspecified `Pname` locks onto the first declared core (`CM7`) for ALL attributes:
        // `CM4`'s `IROM1`, `IRAM1`, and `STM32H7_CM4.FLM` must NEVER overwrite or pollute `CM7`!
        let cm7 = resolve_device_from_pdsc_bytes(
            dual_pdsc.as_bytes(),
            &pack_root,
            &pdsc_path,
            "STM32H745XIHx",
            None,
        )
        .expect("parse dual-core pdsc")
        .expect("match CM7 default");
        assert_eq!(cm7.processor.pname.as_deref(), Some("CM7"));
        assert_eq!(cm7.processor.core, "Cortex-M7");
        assert_eq!(
            cm7.svd.as_ref().map(|s| s.relative_path.as_str()),
            Some("SVD/STM32H7x_CM7.svd")
        );
        assert_eq!(
            cm7.compile_header
                .as_ref()
                .and_then(|c| c.define.as_deref()),
            Some("CORE_CM7")
        );
        let cm7_irom = cm7.memories.iter().find(|m| m.id == "IROM1").unwrap();
        assert_eq!(cm7_irom.start, 0x0800_0000);
        assert_eq!(cm7_irom.size, 0x0010_0000);
        let cm7_iram = cm7.memories.iter().find(|m| m.id == "IRAM1").unwrap();
        assert_eq!(cm7_iram.start, 0x2400_0000);
        assert_eq!(cm7_iram.size, 0x0008_0000);
        assert!(cm7.memories.iter().any(|m| m.id == "D3_SRAM"));
        assert_eq!(cm7.algorithms.len(), 1);
        assert_eq!(cm7.algorithms[0].relative_path, "Flash/STM32H7_CM7.FLM");

        // 2. Explicit `Pname = Some("CM4")` inherits ONLY shared + `CM4` attributes.
        let cm4 = resolve_device_from_pdsc_bytes(
            dual_pdsc.as_bytes(),
            &pack_root,
            &pdsc_path,
            "STM32H745XIHx",
            Some("CM4"),
        )
        .expect("parse dual-core pdsc for CM4")
        .expect("match CM4");
        assert_eq!(cm4.processor.pname.as_deref(), Some("CM4"));
        assert_eq!(cm4.processor.core, "Cortex-M4");
        assert_eq!(
            cm4.svd.as_ref().map(|s| s.relative_path.as_str()),
            Some("SVD/STM32H7x_CM4.svd")
        );
        assert_eq!(
            cm4.compile_header
                .as_ref()
                .and_then(|c| c.define.as_deref()),
            Some("CORE_CM4")
        );
        let cm4_irom = cm4.memories.iter().find(|m| m.id == "IROM1").unwrap();
        assert_eq!(cm4_irom.start, 0x0810_0000);
        let cm4_iram = cm4.memories.iter().find(|m| m.id == "IRAM1").unwrap();
        assert_eq!(cm4_iram.start, 0x1000_0000);
        assert!(cm4.memories.iter().any(|m| m.id == "D3_SRAM"));
        assert_eq!(cm4.algorithms.len(), 1);
        assert_eq!(cm4.algorithms[0].relative_path, "Flash/STM32H7_CM4.FLM");

        // 3. Unknown core `Pname` does not return mismatched core data.
        let missing_core = resolve_device_from_pdsc_bytes(
            dual_pdsc.as_bytes(),
            &pack_root,
            &pdsc_path,
            "STM32H745XIHx",
            Some("CM33"),
        )
        .expect("parse dual-core pdsc for unknown core");
        assert!(missing_core.is_none());

        let _ = std::fs::remove_dir_all(&pack_root);
    }
}
