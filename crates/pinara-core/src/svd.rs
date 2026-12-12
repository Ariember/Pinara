use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Maximum expanded items generated from a single `<dim>` element to guard against malformed SVDs.
pub const MAX_SVD_DIM_EXPANSION: usize = 512;
/// Maximum total expanded registers produced for a single peripheral (across nested clusters/dims).
pub const MAX_SVD_PERIPHERAL_REGISTERS: usize = 512;
/// Maximum total expanded bitfields produced for a single register.
pub const MAX_SVD_REGISTER_FIELDS: usize = 512;

/// Origin of an SVD asset (docking contract between local selection, T2 CMSIS-Pack discovery, and ST tools).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SvdSourceOrigin {
    #[default]
    LocalSelection,
    CmsisPack,
    VendorToolchain,
    WorkspaceRelative,
}

impl SvdSourceOrigin {
    pub fn label(self) -> &'static str {
        match self {
            Self::LocalSelection => crate::tr!("core.svd.origin_local_selection"),
            Self::CmsisPack => crate::tr!("core.svd.origin_cmsis_pack"),
            Self::VendorToolchain => crate::tr!("core.svd.origin_vendor_toolchain"),
            Self::WorkspaceRelative => crate::tr!("core.svd.origin_workspace"),
        }
    }
}

/// Reference to a concrete `.svd` file on disk (compatible with `TargetChipSpec::svd_source` in T2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SvdAssetRef {
    pub path: PathBuf,
    #[serde(default)]
    pub origin: SvdSourceOrigin,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pack_id: Option<String>,
}

impl SvdAssetRef {
    pub fn local_file(path: PathBuf) -> Self {
        let device_name = path
            .file_stem()
            .and_then(|s| s.to_str())
            .map(str::to_owned)
            .filter(|s| !s.is_empty());
        Self {
            path,
            origin: SvdSourceOrigin::LocalSelection,
            device_name,
            pack_id: None,
        }
    }

    pub fn display_title(&self) -> String {
        if let Some(dev) = self.device_name.as_deref().filter(|s| !s.is_empty()) {
            dev.to_owned()
        } else {
            self.path
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| self.path.display().to_string())
        }
    }
}

/// CMSIS-SVD `<access>` permission.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SvdAccess {
    ReadOnly,
    WriteOnly,
    ReadWrite,
    WriteOnce,
    ReadWriteOnce,
}

impl SvdAccess {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "read-only" => Some(Self::ReadOnly),
            "write-only" => Some(Self::WriteOnly),
            "read-write" | "read-write " => Some(Self::ReadWrite),
            "writeOnce" | "write-once" => Some(Self::WriteOnce),
            "read-writeOnce" | "read-write-once" => Some(Self::ReadWriteOnce),
            _ => None,
        }
    }

    pub const fn is_readable(self) -> bool {
        matches!(self, Self::ReadOnly | Self::ReadWrite | Self::ReadWriteOnce)
    }

    pub const fn is_write_only(self) -> bool {
        matches!(self, Self::WriteOnly | Self::WriteOnce)
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::ReadOnly => crate::tr!("core.svd.access_read_only"),
            Self::WriteOnly => crate::tr!("core.svd.access_write_only"),
            Self::ReadWrite => crate::tr!("core.svd.access_read_write"),
            Self::WriteOnce => crate::tr!("core.svd.access_write_once"),
            Self::ReadWriteOnce => crate::tr!("core.svd.access_read_write_once"),
        }
    }
}

/// CMSIS-SVD `<readAction>` hardware side effect on bus read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SvdReadAction {
    Clear,
    Set,
    Modify,
    ModifyExternal,
}

impl SvdReadAction {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "clear" => Some(Self::Clear),
            "set" => Some(Self::Set),
            "modify" => Some(Self::Modify),
            "modifyExternal" | "modify-external" => Some(Self::ModifyExternal),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Clear => crate::tr!("core.svd.read_action_clear"),
            Self::Set => crate::tr!("core.svd.read_action_set"),
            Self::Modify => crate::tr!("core.svd.read_action_modify"),
            Self::ModifyExternal => crate::tr!("core.svd.read_action_modify_external"),
        }
    }
}

/// Hardware read safety classification enforcing Red Line #7 (never auto-read `readAction` or `write-only`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SvdReadSafety {
    /// Readable without declared or inferred side effects; read only when user expands its peripheral.
    SafeAutoRead,
    /// Reading this register mutates hardware state (e.g. `USART->DR` / `RDR` clearing RXNE) per SVD `<readAction>`.
    /// Must display warning badge and require explicit per-register user click.
    SideEffectGuarded(SvdReadAction),
    /// Vendor SVD omitted `<readAction>`, but register is a known potential read-clear or FIFO pop
    /// register (e.g. `USART/SPI/I2C/ADC->DR`, `RDR`, `RXDR`, `FIFO`, `I2C->SR2`).
    /// Guarded from automatic reads; requires explicit per-register user click.
    HeuristicSideEffectGuarded,
    /// Write-only register (`write-only` / `writeOnce`); never auto-read.
    WriteOnlyGuarded,
}

impl SvdReadSafety {
    pub const fn allows_auto_read_on_expand(self) -> bool {
        matches!(self, Self::SafeAutoRead)
    }

    pub fn badge_label(self) -> String {
        match self {
            Self::SafeAutoRead => crate::tr!("core.svd.safety_auto_read").to_owned(),
            Self::SideEffectGuarded(action) => {
                crate::tr!("core.svd.safety_side_effect", action = action.label())
            }
            Self::HeuristicSideEffectGuarded => {
                crate::tr!("core.svd.safety_potential_side_effect").to_owned()
            }
            Self::WriteOnlyGuarded => crate::tr!("core.svd.safety_write_only").to_owned(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum SvdParseError {
    #[error("{}", crate::tr!("core.svd.err_missing_device"))]
    MissingDeviceRoot,
    #[error("{}", crate::tr!("core.svd.err_malformed_xml", detail = detail))]
    MalformedXml { detail: String },
    #[error("{}", crate::tr!("core.svd.err_invalid_number", field = field, raw = raw))]
    InvalidNumber { field: &'static str, raw: String },
    #[error("{}", crate::tr!("core.svd.err_peripheral_not_found", name = name))]
    PeripheralNotFound { name: String },
    #[error("{}", crate::tr!("core.svd.err_derived_target_not_found", target = target))]
    DerivedTargetNotFound { target: String },
    #[error("{}", crate::tr!("core.svd.err_derived_cycle", chain = chain))]
    DerivedFromCycle { chain: String },
    #[error("{}", crate::tr!("core.svd.err_dim_limit_exceeded", name = name, count = count))]
    DimLimitExceeded { name: String, count: usize },
    #[error("{}", crate::tr!("core.svd.err_peripheral_register_limit_exceeded", name = name, max = max))]
    PeripheralRegisterLimitExceeded { name: String, max: usize },
    #[error("{}", crate::tr!("core.svd.err_register_field_limit_exceeded", name = name, max = max))]
    RegisterFieldLimitExceeded { name: String, max: usize },
    #[error("{}", crate::tr!("core.svd.err_invalid_bit_range", name = name, detail = detail))]
    InvalidBitRange { name: String, detail: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RegisterProperties {
    size_bits: Option<u32>,
    access: Option<SvdAccess>,
    read_action: Option<SvdReadAction>,
    reset_value: Option<u64>,
    reset_mask: Option<u64>,
}

impl RegisterProperties {
    fn inherit_over(self, parent: Self) -> Self {
        Self {
            size_bits: self.size_bits.or(parent.size_bits),
            access: self.access.or(parent.access),
            read_action: self.read_action.or(parent.read_action),
            reset_value: self.reset_value.or(parent.reset_value),
            reset_mask: self.reset_mask.or(parent.reset_mask),
        }
    }
}

/// Enumerated semantic value for a bitfield (`<enumeratedValue>`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SvdEnumeratedValue {
    pub name: String,
    pub description: String,
    /// Concrete bit value (with don't-care bits set to 0).
    pub value: Option<u64>,
    /// Bits set to `1` in `dont_care_mask` are ignored when matching `#10x` patterns.
    pub dont_care_mask: u64,
    pub is_default: bool,
}

impl SvdEnumeratedValue {
    pub fn matches(&self, field_value: u64) -> bool {
        let Some(expected) = self.value else {
            return false;
        };
        (field_value & !self.dont_care_mask) == (expected & !self.dont_care_mask)
    }
}

/// Bitfield inside an `SvdRegister` (`[msb:lsb]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SvdField {
    pub name: String,
    pub description: String,
    pub lsb: u8,
    pub msb: u8,
    pub access: Option<SvdAccess>,
    pub read_action: Option<SvdReadAction>,
    pub enumerated_values: Vec<SvdEnumeratedValue>,
}

impl SvdField {
    pub const fn bit_width(&self) -> u8 {
        self.msb - self.lsb + 1
    }

    pub const fn mask(&self) -> u64 {
        let width = self.bit_width();
        let unshifted = if width >= 64 {
            u64::MAX
        } else {
            (1u64 << width) - 1
        };
        if self.lsb >= 64 {
            0
        } else {
            unshifted << self.lsb
        }
    }

    pub const fn extract(&self, register_value: u64) -> u64 {
        if self.lsb >= 64 {
            return 0;
        }
        let width = self.bit_width();
        let unshifted = if width >= 64 {
            u64::MAX
        } else {
            (1u64 << width) - 1
        };
        (register_value >> self.lsb) & unshifted
    }

    pub fn bit_range_label(&self) -> String {
        if self.msb == self.lsb {
            format!("[{}]", self.lsb)
        } else {
            format!("[{}:{}]", self.msb, self.lsb)
        }
    }

    pub fn decode_enum(&self, register_value: u64) -> Option<&SvdEnumeratedValue> {
        let raw = self.extract(register_value);
        self.enumerated_values
            .iter()
            .find(|ev| ev.matches(raw))
            .or_else(|| self.enumerated_values.iter().find(|ev| ev.is_default))
    }
}

/// Fully expanded peripheral register ready for safe on-demand reading and bitfield decoding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SvdRegister {
    pub name: String,
    pub display_name: Option<String>,
    pub cluster_path: Option<String>,
    pub description: String,
    pub address_offset: u64,
    pub absolute_address: u64,
    pub size_bits: u32,
    pub access: SvdAccess,
    pub read_action: Option<SvdReadAction>,
    /// True when vendor SVD omitted `<readAction>` on a known read-clear / FIFO data register.
    pub inferred_read_side_effect: bool,
    pub reset_value: Option<u64>,
    pub fields: Vec<SvdField>,
}

impl SvdRegister {
    /// Effective read side effect, taking into account both `<register><readAction>`
    /// and any child `<field><readAction>` (reading the register bus word triggers field side effects).
    pub fn effective_read_action(&self) -> Option<SvdReadAction> {
        self.read_action
            .or_else(|| self.fields.iter().find_map(|f| f.read_action))
    }

    pub fn read_safety(&self) -> SvdReadSafety {
        if let Some(action) = self.effective_read_action() {
            SvdReadSafety::SideEffectGuarded(action)
        } else if self.access.is_write_only() || !self.access.is_readable() {
            SvdReadSafety::WriteOnlyGuarded
        } else if self.inferred_read_side_effect {
            SvdReadSafety::HeuristicSideEffectGuarded
        } else {
            SvdReadSafety::SafeAutoRead
        }
    }

    pub const fn byte_width(&self) -> usize {
        match self.size_bits {
            0..=8 => 1,
            9..=16 => 2,
            17..=32 => 4,
            _ => 8,
        }
    }
}

/// Lightweight Stage-1 summary for one peripheral (created without expanding all fields/enums).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SvdPeripheralSummary {
    pub name: String,
    pub group_name: Option<String>,
    pub description: String,
    pub base_address: u64,
    pub derived_from: Option<String>,
    /// Uppercase register name hints extracted during Stage 1 for instant register-name search.
    register_search_tokens: Vec<String>,
    /// Index into `SvdDeviceCatalog::raw_peripherals` + dim expansion index.
    raw_index: usize,
    dim_sub_index: Option<(usize, String)>,
}

impl SvdPeripheralSummary {
    pub fn matches_query(&self, query: &str) -> bool {
        let q = query.trim();
        if q.is_empty() {
            return true;
        }
        let upper = q.to_ascii_uppercase();
        if self.name.to_ascii_uppercase().contains(&upper)
            || self
                .group_name
                .as_deref()
                .is_some_and(|g| g.to_ascii_uppercase().contains(&upper))
            || self.description.to_ascii_uppercase().contains(&upper)
        {
            return true;
        }
        self.register_search_tokens
            .iter()
            .any(|tok| matches_register_token(tok, &upper))
    }
}

fn matches_register_token(token: &str, upper_query: &str) -> bool {
    if token.contains(upper_query) {
        return true;
    }
    if let Some((prefix, suffix)) = token.split_once("%S") {
        // Allows querying e.g. "CCR1" against an unexpanded dimmed template "CCR%s".
        if !prefix.is_empty() && upper_query.starts_with(prefix) && upper_query.ends_with(suffix) {
            return true;
        }
    }
    false
}

/// Conservative heuristic guard for real vendor SVDs (such as Keil/ST `STM32F103xx.svd`)
/// that omit `<readAction>` on data/FIFO/status-clear registers whose bus read pops RX data
/// or clears hardware status flags (`RXNE`, `EOC`, `ORE`, `IDLE`, `ADDR`).
pub fn infer_potential_read_side_effect(
    peripheral_name: &str,
    group_name: Option<&str>,
    register_name: &str,
) -> bool {
    let p_up = peripheral_name.trim().to_ascii_uppercase();
    let g_up = group_name.map(|g| g.trim().to_ascii_uppercase());

    let mut leaf = register_name
        .trim()
        .rsplit('.')
        .next()
        .unwrap_or(register_name)
        .trim()
        .to_ascii_uppercase();
    if !p_up.is_empty()
        && let Some(stripped) = leaf.strip_prefix(&p_up).and_then(|s| s.strip_prefix('_'))
    {
        leaf = stripped.to_owned();
    } else if let Some(g) = g_up.as_deref()
        && !g.is_empty()
        && let Some(stripped) = leaf.strip_prefix(g).and_then(|s| s.strip_prefix('_'))
    {
        leaf = stripped.to_owned();
    }

    if matches!(
        leaf.as_str(),
        "RDR" | "RXDR" | "RXDATA" | "POPR" | "FIFO" | "RXFIFO" | "DFIFO"
    ) {
        return true;
    }

    if leaf == "DR" {
        let is_passive_storage = [&p_up, g_up.as_deref().unwrap_or("")]
            .into_iter()
            .any(|tok| {
                tok.starts_with("CRC")
                    || tok.starts_with("BKP")
                    || tok.starts_with("RTC")
                    || tok.starts_with("TAMP")
            });
        return !is_passive_storage;
    }

    // On STM32F1/F2/F4 SPI, reading SPI_DR followed by SPI_SR clears OVR (RM0008 §25.4.8),
    // and reading SPI_SR in I2S mode clears UDR. Guard unannotated SPI SR from automatic reads.
    if (leaf == "SR" || leaf == "SPI_SR")
        && (p_up.starts_with("SPI") || g_up.as_deref().is_some_and(|g| g.starts_with("SPI")))
    {
        return true;
    }

    // On STM32F1/F2/F4 I2C, reading SR1 followed by SR2 clears ADDR and releases clock stretching.
    (leaf == "SR2" || leaf == "I2C_SR2")
        && (p_up.starts_with("I2C") || g_up.as_deref().is_some_and(|g| g.starts_with("I2C")))
}

/// Expanded peripheral returned on demand when the user opens a peripheral group in the UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SvdPeripheral {
    pub name: String,
    pub group_name: Option<String>,
    pub description: String,
    pub base_address: u64,
    pub derived_from: Option<String>,
    pub registers: Vec<SvdRegister>,
}

impl SvdPeripheral {
    /// Returns ONLY registers that are safe to read automatically when this peripheral is expanded.
    pub fn safe_auto_read_registers(&self) -> Vec<&SvdRegister> {
        self.registers
            .iter()
            .filter(|r| r.read_safety().allows_auto_read_on_expand())
            .collect()
    }

    pub fn filter_registers<'a>(&'a self, query: &str) -> Vec<&'a SvdRegister> {
        let q = query.trim();
        if q.is_empty() {
            return self.registers.iter().collect();
        }
        let upper = q.to_ascii_uppercase();
        // If the query matches the peripheral name itself, keep all registers visible.
        if self.name.to_ascii_uppercase().contains(&upper) {
            return self.registers.iter().collect();
        }
        self.registers
            .iter()
            .filter(|r| {
                r.name.to_ascii_uppercase().contains(&upper)
                    || r.description.to_ascii_uppercase().contains(&upper)
                    || r.fields
                        .iter()
                        .any(|f| f.name.to_ascii_uppercase().contains(&upper))
            })
            .collect()
    }
}

#[derive(Debug, Clone)]
struct RawPeripheralSlice {
    raw_name: String,
    derived_from: Option<String>,
    group_name: Option<String>,
    description: String,
    base_address: u64,
    dim: Option<DimSpec>,
    props: RegisterProperties,
    /// Byte range `[start..end]` inside `SvdDeviceCatalog::xml` for `<registers>...</registers>`.
    registers_span: Option<(usize, usize)>,
    raw_register_tokens: Vec<String>,
}

/// Two-stage on-demand CMSIS-SVD device catalog.
///
/// Stage 1 (`from_xml`) performs a fast single-pass scan of `<device>` and `<peripheral>` headers
/// without building full register/field/enum trees for all peripherals.
/// Stage 2 (`expand_peripheral`) parses and resolves `derivedFrom`, `<cluster>`, `<dim>`, bitfields,
/// and `<enumeratedValues>` strictly on demand for the requested peripheral.
#[derive(Debug, Clone)]
pub struct SvdDeviceCatalog {
    pub device_name: String,
    pub description: String,
    pub cpu_name: Option<String>,
    xml: String,
    device_defaults: RegisterProperties,
    raw_peripherals: Vec<RawPeripheralSlice>,
    summaries: Vec<SvdPeripheralSummary>,
    summary_by_upper_name: HashMap<String, usize>,
}

impl SvdDeviceCatalog {
    pub fn from_xml(raw_xml: &str) -> Result<Self, SvdParseError> {
        let stripped = raw_xml.strip_prefix('\u{feff}').unwrap_or(raw_xml);
        let xml = stripped.to_owned();
        let root = find_element_in(&xml, 0, xml.len(), "device")
            .ok_or(SvdParseError::MissingDeviceRoot)?;

        let mut device_name = String::new();
        let mut description = String::new();
        let mut cpu_name = None;
        let mut device_props = RegisterProperties {
            size_bits: Some(32),
            access: Some(SvdAccess::ReadWrite),
            read_action: None,
            reset_value: None,
            reset_mask: None,
        };
        let mut peripherals_span = None;

        for child in iter_child_elements(&xml, root.inner_start, root.inner_end)? {
            match child.tag {
                "name" => device_name = unescape_xml(child.inner_text(&xml)).trim().to_owned(),
                "description" => {
                    description = collapse_ws(&unescape_xml(child.inner_text(&xml)));
                }
                "cpu" => {
                    for cpu_child in iter_child_elements(&xml, child.inner_start, child.inner_end)?
                    {
                        if cpu_child.tag == "name" {
                            cpu_name =
                                Some(unescape_xml(cpu_child.inner_text(&xml)).trim().to_owned());
                        }
                    }
                }
                "size" => {
                    device_props.size_bits =
                        Some(parse_u64("size", child.inner_text(&xml))? as u32);
                }
                "access" => {
                    device_props.access = SvdAccess::parse(&unescape_xml(child.inner_text(&xml)));
                }
                "readAction" => {
                    device_props.read_action =
                        SvdReadAction::parse(&unescape_xml(child.inner_text(&xml)));
                }
                "resetValue" => {
                    device_props.reset_value =
                        Some(parse_u64("resetValue", child.inner_text(&xml))?);
                }
                "resetMask" => {
                    device_props.reset_mask = Some(parse_u64("resetMask", child.inner_text(&xml))?);
                }
                "peripherals" => {
                    peripherals_span = Some((child.inner_start, child.inner_end));
                }
                _ => {}
            }
        }

        let mut raw_peripherals = Vec::new();
        if let Some((p_start, p_end)) = peripherals_span {
            for p_elem in iter_child_elements(&xml, p_start, p_end)? {
                if p_elem.tag != "peripheral" {
                    continue;
                }
                let derived_from = p_elem
                    .attr(&xml, "derivedFrom")
                    .map(|v| unescape_xml(v).trim().to_owned())
                    .filter(|s| !s.is_empty());

                let mut raw_name = String::new();
                let mut group_name = None;
                let mut p_desc = String::new();
                let mut base_address = None;
                let mut dim_builder = DimBuilder::default();
                let mut props = RegisterProperties {
                    size_bits: None,
                    access: None,
                    read_action: None,
                    reset_value: None,
                    reset_mask: None,
                };
                let mut registers_span = None;
                let mut raw_register_tokens = Vec::new();

                for field in iter_child_elements(&xml, p_elem.inner_start, p_elem.inner_end)? {
                    match field.tag {
                        "name" => raw_name = unescape_xml(field.inner_text(&xml)).trim().to_owned(),
                        "groupName" => {
                            let g = unescape_xml(field.inner_text(&xml)).trim().to_owned();
                            if !g.is_empty() {
                                group_name = Some(g);
                            }
                        }
                        "description" => {
                            p_desc = collapse_ws(&unescape_xml(field.inner_text(&xml)));
                        }
                        "baseAddress" => {
                            base_address = Some(parse_u64("baseAddress", field.inner_text(&xml))?);
                        }
                        "dim" | "dimIncrement" | "dimIndex" => {
                            dim_builder.accept(field.tag, field.inner_text(&xml))?;
                        }
                        "size" => {
                            props.size_bits =
                                Some(parse_u64("size", field.inner_text(&xml))? as u32);
                        }
                        "access" => {
                            props.access = SvdAccess::parse(&unescape_xml(field.inner_text(&xml)));
                        }
                        "readAction" => {
                            props.read_action =
                                SvdReadAction::parse(&unescape_xml(field.inner_text(&xml)));
                        }
                        "resetValue" => {
                            props.reset_value =
                                Some(parse_u64("resetValue", field.inner_text(&xml))?);
                        }
                        "resetMask" => {
                            props.reset_mask =
                                Some(parse_u64("resetMask", field.inner_text(&xml))?);
                        }
                        "registers" => {
                            registers_span = Some((field.inner_start, field.inner_end));
                            collect_lightweight_register_tokens(
                                &xml,
                                field.inner_start,
                                field.inner_end,
                                &mut raw_register_tokens,
                            )?;
                        }
                        _ => {}
                    }
                }

                if raw_name.is_empty() {
                    continue;
                }

                raw_peripherals.push(RawPeripheralSlice {
                    dim: dim_builder.finish(&raw_name)?,
                    raw_name,
                    derived_from,
                    group_name,
                    description: p_desc,
                    base_address: base_address.unwrap_or(0),
                    props,
                    registers_span,
                    raw_register_tokens,
                });
            }
        }

        // Propagate inherited metadata (description, group_name, register search tokens) for Stage-1 summaries.
        let raw_index_by_name: HashMap<String, usize> = raw_peripherals
            .iter()
            .enumerate()
            .flat_map(|(ix, raw)| {
                let mut names = vec![(raw.raw_name.to_ascii_uppercase(), ix)];
                if let Some(dim) = &raw.dim {
                    for idx_label in &dim.indices {
                        names.push((
                            expand_dim_name(&raw.raw_name, idx_label).to_ascii_uppercase(),
                            ix,
                        ));
                    }
                }
                names
            })
            .collect();

        let mut summaries = Vec::new();
        let mut summary_by_upper_name = HashMap::new();

        for (raw_ix, raw) in raw_peripherals.iter().enumerate() {
            let (eff_group, eff_desc, eff_tokens) =
                resolve_summary_inheritance(raw_ix, &raw_peripherals, &raw_index_by_name);
            if let Some(dim) = &raw.dim {
                for (step, idx_label) in dim.indices.iter().enumerate() {
                    let expanded_name = expand_dim_name(&raw.raw_name, idx_label);
                    let addr = raw
                        .base_address
                        .wrapping_add((step as u64).saturating_mul(dim.increment));
                    let desc = replace_dim_placeholder(&eff_desc, idx_label);
                    let sum_ix = summaries.len();
                    summary_by_upper_name.insert(expanded_name.to_ascii_uppercase(), sum_ix);
                    summaries.push(SvdPeripheralSummary {
                        name: expanded_name,
                        group_name: eff_group.clone(),
                        description: desc,
                        base_address: addr,
                        derived_from: raw.derived_from.clone(),
                        register_search_tokens: eff_tokens.clone(),
                        raw_index: raw_ix,
                        dim_sub_index: Some((step, idx_label.clone())),
                    });
                }
            } else {
                let sum_ix = summaries.len();
                summary_by_upper_name.insert(raw.raw_name.to_ascii_uppercase(), sum_ix);
                summaries.push(SvdPeripheralSummary {
                    name: raw.raw_name.clone(),
                    group_name: eff_group,
                    description: eff_desc,
                    base_address: raw.base_address,
                    derived_from: raw.derived_from.clone(),
                    register_search_tokens: eff_tokens,
                    raw_index: raw_ix,
                    dim_sub_index: None,
                });
            }
        }

        summaries.sort_by(|a, b| {
            a.name
                .to_ascii_uppercase()
                .cmp(&b.name.to_ascii_uppercase())
                .then_with(|| a.base_address.cmp(&b.base_address))
        });
        summary_by_upper_name.clear();
        for (ix, s) in summaries.iter().enumerate() {
            summary_by_upper_name.insert(s.name.to_ascii_uppercase(), ix);
        }

        Ok(Self {
            device_name,
            description,
            cpu_name,
            xml,
            device_defaults: device_props,
            raw_peripherals,
            summaries,
            summary_by_upper_name,
        })
    }

    pub fn peripherals(&self) -> &[SvdPeripheralSummary] {
        &self.summaries
    }

    pub fn filter_peripherals<'a>(&'a self, query: &str) -> Vec<&'a SvdPeripheralSummary> {
        self.summaries
            .iter()
            .filter(|p| p.matches_query(query))
            .collect()
    }

    /// Expands a single peripheral's full register, cluster, bitfield, and enum model on demand.
    pub fn expand_peripheral(&self, name: &str) -> Result<SvdPeripheral, SvdParseError> {
        let upper = name.trim().to_ascii_uppercase();
        let &sum_ix = self.summary_by_upper_name.get(&upper).ok_or_else(|| {
            SvdParseError::PeripheralNotFound {
                name: name.to_owned(),
            }
        })?;
        let summary = &self.summaries[sum_ix];
        let mut ctx = CatalogExpansionCtx {
            catalog: self,
            peripheral_cache: HashMap::new(),
        };
        let root_scope = ctx.peripheral_root_scope(summary.raw_index)?;

        let mut registers = Vec::new();
        for tmpl in &root_scope.scope_items.clone() {
            ctx.expand_item_template(
                &summary.name,
                tmpl,
                summary.base_address,
                0,
                None,
                &root_scope,
                &mut registers,
            )?;
        }

        for reg in &mut registers {
            reg.inferred_read_side_effect = infer_potential_read_side_effect(
                &summary.name,
                summary.group_name.as_deref(),
                &reg.name,
            );
        }

        registers.sort_by(|a, b| {
            a.address_offset
                .cmp(&b.address_offset)
                .then_with(|| a.name.cmp(&b.name))
        });

        Ok(SvdPeripheral {
            name: summary.name.clone(),
            group_name: summary.group_name.clone(),
            description: summary.description.clone(),
            base_address: summary.base_address,
            derived_from: summary.derived_from.clone(),
            registers,
        })
    }

    fn find_raw_peripheral_by_target(&self, target: &str) -> Option<usize> {
        let upper = target.trim().to_ascii_uppercase();
        if let Some(&sum_ix) = self.summary_by_upper_name.get(&upper) {
            return Some(self.summaries[sum_ix].raw_index);
        }
        self.raw_peripherals
            .iter()
            .position(|r| r.raw_name.eq_ignore_ascii_case(target.trim()))
    }

    fn collect_peripheral_templates(
        &self,
        raw_ix: usize,
        visited: &mut Vec<usize>,
    ) -> Result<(RegisterProperties, Vec<ItemTemplate>), SvdParseError> {
        if visited.contains(&raw_ix) {
            let mut names: Vec<String> = visited
                .iter()
                .map(|&ix| self.raw_peripherals[ix].raw_name.clone())
                .collect();
            names.push(self.raw_peripherals[raw_ix].raw_name.clone());
            return Err(SvdParseError::DerivedFromCycle {
                chain: names.join(" -> "),
            });
        }
        visited.push(raw_ix);

        let raw = &self.raw_peripherals[raw_ix];
        let (base_props, mut items) = if let Some(target) = &raw.derived_from {
            let parent_ix = self.find_raw_peripheral_by_target(target).ok_or_else(|| {
                SvdParseError::DerivedTargetNotFound {
                    target: target.clone(),
                }
            })?;
            self.collect_peripheral_templates(parent_ix, visited)?
        } else {
            (
                RegisterProperties {
                    size_bits: None,
                    access: None,
                    read_action: None,
                    reset_value: None,
                    reset_mask: None,
                },
                Vec::new(),
            )
        };

        let merged_props = raw.props.inherit_over(base_props);
        if let Some((r_start, r_end)) = raw.registers_span {
            let own_items = parse_registers_or_clusters(&self.xml, r_start, r_end)?;
            for own in own_items {
                if let Some(pos) = items
                    .iter()
                    .position(|existing| existing.raw_name().eq_ignore_ascii_case(own.raw_name()))
                {
                    items[pos] = own;
                } else {
                    items.push(own);
                }
            }
        }

        visited.pop();
        Ok((merged_props, items))
    }
}

fn resolve_summary_inheritance(
    start_ix: usize,
    raws: &[RawPeripheralSlice],
    by_name: &HashMap<String, usize>,
) -> (Option<String>, String, Vec<String>) {
    let mut visited = Vec::new();
    let mut cur_ix = Some(start_ix);
    let mut group = None;
    let mut desc = String::new();
    let mut tokens = Vec::new();

    while let Some(ix) = cur_ix {
        if visited.contains(&ix) {
            break;
        }
        visited.push(ix);
        let raw = &raws[ix];
        if group.is_none() {
            group.clone_from(&raw.group_name);
        }
        if desc.is_empty() && !raw.description.is_empty() {
            desc.clone_from(&raw.description);
        }
        for tok in &raw.raw_register_tokens {
            if !tokens.contains(tok) {
                tokens.push(tok.clone());
            }
        }
        cur_ix = raw
            .derived_from
            .as_ref()
            .and_then(|t| by_name.get(&t.to_ascii_uppercase()).copied());
    }
    (group, desc, tokens)
}

fn collect_lightweight_register_tokens(
    xml: &str,
    start: usize,
    end: usize,
    out: &mut Vec<String>,
) -> Result<(), SvdParseError> {
    for elem in iter_child_elements(xml, start, end)? {
        match elem.tag {
            "register" => {
                for child in iter_child_elements(xml, elem.inner_start, elem.inner_end)? {
                    if child.tag == "name" {
                        let tok = unescape_xml(child.inner_text(xml))
                            .trim()
                            .to_ascii_uppercase();
                        if !tok.is_empty() {
                            out.push(tok);
                        }
                        break;
                    }
                }
            }
            "cluster" => {
                let mut cluster_prefix = String::new();
                for child in iter_child_elements(xml, elem.inner_start, elem.inner_end)? {
                    if child.tag == "name" {
                        cluster_prefix = unescape_xml(child.inner_text(xml))
                            .trim()
                            .to_ascii_uppercase();
                    }
                }
                if !cluster_prefix.is_empty() {
                    out.push(cluster_prefix);
                }
                collect_lightweight_register_tokens(xml, elem.inner_start, elem.inner_end, out)?;
            }
            _ => {}
        }
    }
    Ok(())
}

#[derive(Debug, Clone)]
struct DimSpec {
    indices: Vec<String>,
    increment: u64,
}

#[derive(Default)]
struct DimBuilder {
    dim: Option<usize>,
    increment: Option<u64>,
    dim_index: Option<String>,
}

impl DimBuilder {
    fn accept(&mut self, tag: &str, raw_text: &str) -> Result<(), SvdParseError> {
        match tag {
            "dim" => self.dim = Some(parse_u64("dim", raw_text)? as usize),
            "dimIncrement" => self.increment = Some(parse_u64("dimIncrement", raw_text)?),
            "dimIndex" => self.dim_index = Some(unescape_xml(raw_text).trim().to_owned()),
            _ => {}
        }
        Ok(())
    }

    fn finish(self, owner_name: &str) -> Result<Option<DimSpec>, SvdParseError> {
        let Some(count) = self.dim else {
            return Ok(None);
        };
        if count == 0 {
            return Ok(None);
        }
        if count > MAX_SVD_DIM_EXPANSION {
            return Err(SvdParseError::DimLimitExceeded {
                name: owner_name.to_owned(),
                count,
            });
        }
        let increment = self.increment.unwrap_or(0);
        let indices = match self.dim_index.as_deref().map(str::trim) {
            Some(spec) if !spec.is_empty() => parse_dim_indices(spec, count),
            _ => (0..count).map(|i| i.to_string()).collect(),
        };
        if indices.len() > MAX_SVD_DIM_EXPANSION {
            return Err(SvdParseError::DimLimitExceeded {
                name: owner_name.to_owned(),
                count: indices.len(),
            });
        }
        Ok(Some(DimSpec { indices, increment }))
    }
}

fn parse_dim_indices(spec: &str, expected_count: usize) -> Vec<String> {
    if spec.contains(',') {
        return spec
            .split(',')
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .collect();
    }
    if let Some((lhs, rhs)) = spec.split_once('-') {
        let lhs = lhs.trim();
        let rhs = rhs.trim();
        if let (Ok(a), Ok(b)) = (lhs.parse::<usize>(), rhs.parse::<usize>())
            && a <= b
            && (b - a + 1) <= MAX_SVD_DIM_EXPANSION
        {
            return (a..=b).map(|n| n.to_string()).collect();
        }
        if lhs.len() == 1
            && rhs.len() == 1
            && let (Some(ca), Some(cb)) = (lhs.chars().next(), rhs.chars().next())
            && ca.is_ascii_alphabetic()
            && cb.is_ascii_alphabetic()
            && (ca as u32) <= (cb as u32)
            && ((cb as u32 - ca as u32 + 1) as usize) <= MAX_SVD_DIM_EXPANSION
        {
            return (ca as u8..=cb as u8)
                .map(|b| (b as char).to_string())
                .collect();
        }
    }
    (0..expected_count).map(|i| i.to_string()).collect()
}

fn expand_dim_name(template: &str, idx_label: &str) -> String {
    if template.contains("%s") {
        template.replace("%s", idx_label)
    } else if template.contains("[%s]") {
        template.replace("[%s]", &format!("[{idx_label}]"))
    } else {
        format!("{template}{idx_label}")
    }
}

fn replace_dim_placeholder(text: &str, idx_label: &str) -> String {
    if text.contains("%s") {
        text.replace("%s", idx_label)
    } else {
        text.to_owned()
    }
}

#[derive(Debug, Clone)]
enum ItemTemplate {
    Register(RegisterTemplate),
    Cluster(ClusterTemplate),
}

impl ItemTemplate {
    fn raw_name(&self) -> &str {
        match self {
            Self::Register(r) => &r.raw_name,
            Self::Cluster(c) => &c.raw_name,
        }
    }
}

#[derive(Debug, Clone)]
struct ClusterTemplate {
    raw_name: String,
    derived_from: Option<String>,
    description: String,
    address_offset: u64,
    dim: Option<DimSpec>,
    props: RegisterProperties,
    children: Vec<ItemTemplate>,
}

#[derive(Debug, Clone)]
struct RegisterTemplate {
    raw_name: String,
    display_name: Option<String>,
    derived_from: Option<String>,
    description: String,
    address_offset: Option<u64>,
    dim: Option<DimSpec>,
    props: RegisterProperties,
    fields: Vec<FieldTemplate>,
}

#[derive(Debug, Clone)]
struct FieldTemplate {
    raw_name: String,
    derived_from: Option<String>,
    description: String,
    lsb: Option<u8>,
    msb: Option<u8>,
    dim: Option<DimSpec>,
    access: Option<SvdAccess>,
    read_action: Option<SvdReadAction>,
    enum_sets: Vec<EnumSetTemplate>,
}

#[derive(Debug, Clone)]
struct EnumSetTemplate {
    name: Option<String>,
    derived_from: Option<String>,
    values: Vec<SvdEnumeratedValue>,
}

fn parse_registers_or_clusters(
    xml: &str,
    start: usize,
    end: usize,
) -> Result<Vec<ItemTemplate>, SvdParseError> {
    let mut items = Vec::new();
    for elem in iter_child_elements(xml, start, end)? {
        match elem.tag {
            "register" => items.push(ItemTemplate::Register(parse_register_template(xml, &elem)?)),
            "cluster" => items.push(ItemTemplate::Cluster(parse_cluster_template(xml, &elem)?)),
            _ => {}
        }
    }
    Ok(items)
}

fn parse_cluster_template(
    xml: &str,
    elem: &XmlElement<'_>,
) -> Result<ClusterTemplate, SvdParseError> {
    let derived_from = elem
        .attr(xml, "derivedFrom")
        .map(|s| unescape_xml(s).trim().to_owned())
        .filter(|s| !s.is_empty());
    let mut raw_name = String::new();
    let mut description = String::new();
    let mut address_offset = 0u64;
    let mut dim_builder = DimBuilder::default();
    let mut props = RegisterProperties {
        size_bits: None,
        access: None,
        read_action: None,
        reset_value: None,
        reset_mask: None,
    };
    let mut children = Vec::new();

    for child in iter_child_elements(xml, elem.inner_start, elem.inner_end)? {
        match child.tag {
            "name" => raw_name = unescape_xml(child.inner_text(xml)).trim().to_owned(),
            "description" => description = collapse_ws(&unescape_xml(child.inner_text(xml))),
            "addressOffset" => {
                address_offset = parse_u64("addressOffset", child.inner_text(xml))?;
            }
            "dim" | "dimIncrement" | "dimIndex" => {
                dim_builder.accept(child.tag, child.inner_text(xml))?;
            }
            "size" => props.size_bits = Some(parse_u64("size", child.inner_text(xml))? as u32),
            "access" => props.access = SvdAccess::parse(&unescape_xml(child.inner_text(xml))),
            "readAction" => {
                props.read_action = SvdReadAction::parse(&unescape_xml(child.inner_text(xml)));
            }
            "resetValue" => {
                props.reset_value = Some(parse_u64("resetValue", child.inner_text(xml))?);
            }
            "resetMask" => {
                props.reset_mask = Some(parse_u64("resetMask", child.inner_text(xml))?);
            }
            "register" => children.push(ItemTemplate::Register(parse_register_template(
                xml, &child,
            )?)),
            "cluster" => children.push(ItemTemplate::Cluster(parse_cluster_template(xml, &child)?)),
            _ => {}
        }
    }

    Ok(ClusterTemplate {
        dim: dim_builder.finish(&raw_name)?,
        raw_name,
        derived_from,
        description,
        address_offset,
        props,
        children,
    })
}

fn parse_register_template(
    xml: &str,
    elem: &XmlElement<'_>,
) -> Result<RegisterTemplate, SvdParseError> {
    let derived_from = elem
        .attr(xml, "derivedFrom")
        .map(|s| unescape_xml(s).trim().to_owned())
        .filter(|s| !s.is_empty());
    let mut raw_name = String::new();
    let mut display_name = None;
    let mut description = String::new();
    let mut address_offset = None;
    let mut dim_builder = DimBuilder::default();
    let mut props = RegisterProperties {
        size_bits: None,
        access: None,
        read_action: None,
        reset_value: None,
        reset_mask: None,
    };
    let mut fields = Vec::new();

    for child in iter_child_elements(xml, elem.inner_start, elem.inner_end)? {
        match child.tag {
            "name" => raw_name = unescape_xml(child.inner_text(xml)).trim().to_owned(),
            "displayName" => {
                let d = unescape_xml(child.inner_text(xml)).trim().to_owned();
                if !d.is_empty() {
                    display_name = Some(d);
                }
            }
            "description" => description = collapse_ws(&unescape_xml(child.inner_text(xml))),
            "addressOffset" => {
                address_offset = Some(parse_u64("addressOffset", child.inner_text(xml))?);
            }
            "dim" | "dimIncrement" | "dimIndex" => {
                dim_builder.accept(child.tag, child.inner_text(xml))?;
            }
            "size" => props.size_bits = Some(parse_u64("size", child.inner_text(xml))? as u32),
            "access" => props.access = SvdAccess::parse(&unescape_xml(child.inner_text(xml))),
            "readAction" => {
                props.read_action = SvdReadAction::parse(&unescape_xml(child.inner_text(xml)));
            }
            "resetValue" => {
                props.reset_value = Some(parse_u64("resetValue", child.inner_text(xml))?);
            }
            "resetMask" => {
                props.reset_mask = Some(parse_u64("resetMask", child.inner_text(xml))?);
            }
            "fields" => {
                for f_elem in iter_child_elements(xml, child.inner_start, child.inner_end)? {
                    if f_elem.tag == "field" {
                        fields.push(parse_field_template(xml, &f_elem)?);
                    }
                }
            }
            _ => {}
        }
    }

    Ok(RegisterTemplate {
        dim: dim_builder.finish(&raw_name)?,
        raw_name,
        display_name,
        derived_from,
        description,
        address_offset,
        props,
        fields,
    })
}

fn parse_field_template(xml: &str, elem: &XmlElement<'_>) -> Result<FieldTemplate, SvdParseError> {
    let derived_from = elem
        .attr(xml, "derivedFrom")
        .map(|s| unescape_xml(s).trim().to_owned())
        .filter(|s| !s.is_empty());
    let mut raw_name = String::new();
    let mut description = String::new();
    let mut bit_offset: Option<u64> = None;
    let mut bit_width: Option<u64> = None;
    let mut lsb: Option<u64> = None;
    let mut msb: Option<u64> = None;
    let mut bit_range: Option<String> = None;
    let mut dim_builder = DimBuilder::default();
    let mut access = None;
    let mut read_action = None;
    let mut enum_sets = Vec::new();

    for child in iter_child_elements(xml, elem.inner_start, elem.inner_end)? {
        match child.tag {
            "name" => raw_name = unescape_xml(child.inner_text(xml)).trim().to_owned(),
            "description" => description = collapse_ws(&unescape_xml(child.inner_text(xml))),
            "bitOffset" => bit_offset = Some(parse_u64("bitOffset", child.inner_text(xml))?),
            "bitWidth" => bit_width = Some(parse_u64("bitWidth", child.inner_text(xml))?),
            "lsb" => lsb = Some(parse_u64("lsb", child.inner_text(xml))?),
            "msb" => msb = Some(parse_u64("msb", child.inner_text(xml))?),
            "bitRange" => bit_range = Some(unescape_xml(child.inner_text(xml)).trim().to_owned()),
            "dim" | "dimIncrement" | "dimIndex" => {
                dim_builder.accept(child.tag, child.inner_text(xml))?;
            }
            "access" => access = SvdAccess::parse(&unescape_xml(child.inner_text(xml))),
            "readAction" => {
                read_action = SvdReadAction::parse(&unescape_xml(child.inner_text(xml)));
            }
            "enumeratedValues" => {
                enum_sets.push(parse_enum_set_template(xml, &child)?);
            }
            _ => {}
        }
    }

    let (resolved_lsb, resolved_msb) = if let Some(range_str) = bit_range {
        let inner = range_str
            .trim()
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .ok_or_else(|| SvdParseError::InvalidBitRange {
                name: raw_name.clone(),
                detail: range_str.clone(),
            })?;
        let (hi_s, lo_s) = inner
            .split_once(':')
            .ok_or_else(|| SvdParseError::InvalidBitRange {
                name: raw_name.clone(),
                detail: range_str.clone(),
            })?;
        let hi = parse_u64("bitRange", hi_s)?;
        let lo = parse_u64("bitRange", lo_s)?;
        if lo > hi || hi >= 64 {
            return Err(SvdParseError::InvalidBitRange {
                name: raw_name,
                detail: range_str,
            });
        }
        (Some(lo as u8), Some(hi as u8))
    } else if let (Some(lo), Some(hi)) = (lsb, msb) {
        if lo > hi || hi >= 64 {
            return Err(SvdParseError::InvalidBitRange {
                name: raw_name,
                detail: format!("lsb={lo}, msb={hi}"),
            });
        }
        (Some(lo as u8), Some(hi as u8))
    } else if let Some(off) = bit_offset {
        let width = bit_width.unwrap_or(1);
        if width == 0 || off + width > 64 {
            return Err(SvdParseError::InvalidBitRange {
                name: raw_name,
                detail: format!("bitOffset={off}, bitWidth={width}"),
            });
        }
        (Some(off as u8), Some((off + width - 1) as u8))
    } else if derived_from.is_some() {
        (None, None)
    } else {
        return Err(SvdParseError::InvalidBitRange {
            name: raw_name,
            detail: "missing bitOffset/lsb/bitRange".to_owned(),
        });
    };

    Ok(FieldTemplate {
        dim: dim_builder.finish(&raw_name)?,
        raw_name,
        derived_from,
        description,
        lsb: resolved_lsb,
        msb: resolved_msb,
        access,
        read_action,
        enum_sets,
    })
}

fn parse_enum_set_template(
    xml: &str,
    elem: &XmlElement<'_>,
) -> Result<EnumSetTemplate, SvdParseError> {
    let derived_from = elem
        .attr(xml, "derivedFrom")
        .map(|s| unescape_xml(s).trim().to_owned())
        .filter(|s| !s.is_empty());
    let mut name = None;
    let mut values = Vec::new();
    for child in iter_child_elements(xml, elem.inner_start, elem.inner_end)? {
        match child.tag {
            "name" => {
                let n = unescape_xml(child.inner_text(xml)).trim().to_owned();
                if !n.is_empty() {
                    name = Some(n);
                }
            }
            "enumeratedValue" => {
                let mut ev_name = String::new();
                let mut ev_desc = String::new();
                let mut ev_val = None;
                let mut dont_care_mask = 0u64;
                let mut is_default = false;
                for sub in iter_child_elements(xml, child.inner_start, child.inner_end)? {
                    match sub.tag {
                        "name" => ev_name = unescape_xml(sub.inner_text(xml)).trim().to_owned(),
                        "description" => {
                            ev_desc = collapse_ws(&unescape_xml(sub.inner_text(xml)));
                        }
                        "value" => {
                            let (v, mask) = parse_enum_pattern("value", sub.inner_text(xml))?;
                            ev_val = Some(v);
                            dont_care_mask = mask;
                        }
                        "isDefault" => {
                            let t = unescape_xml(sub.inner_text(xml))
                                .trim()
                                .to_ascii_lowercase();
                            is_default = matches!(t.as_str(), "true" | "1");
                        }
                        _ => {}
                    }
                }
                values.push(SvdEnumeratedValue {
                    name: ev_name,
                    description: ev_desc,
                    value: ev_val,
                    dont_care_mask,
                    is_default,
                });
            }
            _ => {}
        }
    }
    Ok(EnumSetTemplate {
        name,
        derived_from,
        values,
    })
}

#[derive(Clone)]
struct ScopeContext {
    periph_ix: usize,
    scope_path: String,
    scope_items: Vec<ItemTemplate>,
    root_items: Vec<ItemTemplate>,
    eff_props: RegisterProperties,
}

struct CatalogExpansionCtx<'a> {
    catalog: &'a SvdDeviceCatalog,
    peripheral_cache: HashMap<usize, (RegisterProperties, Vec<ItemTemplate>)>,
}

fn matches_template_name(raw_name: &str, dim: Option<&DimSpec>, seg: &str) -> bool {
    raw_name.eq_ignore_ascii_case(seg)
        || dim.is_some_and(|d| {
            d.indices
                .iter()
                .any(|idx| expand_dim_name(raw_name, idx).eq_ignore_ascii_case(seg))
        })
}

fn find_cluster_in<'a>(items: &'a [ItemTemplate], seg: &str) -> Option<&'a ClusterTemplate> {
    items.iter().find_map(|item| match item {
        ItemTemplate::Cluster(c) if matches_template_name(&c.raw_name, c.dim.as_ref(), seg) => {
            Some(c)
        }
        _ => None,
    })
}

fn find_register_in<'a>(items: &'a [ItemTemplate], seg: &str) -> Option<&'a RegisterTemplate> {
    items.iter().find_map(|item| match item {
        ItemTemplate::Register(r) if matches_template_name(&r.raw_name, r.dim.as_ref(), seg) => {
            Some(r)
        }
        _ => None,
    })
}

fn find_field_in<'a>(fields: &'a [FieldTemplate], seg: &str) -> Option<&'a FieldTemplate> {
    fields
        .iter()
        .find(|f| matches_template_name(&f.raw_name, f.dim.as_ref(), seg))
}

fn find_enum_values_in_fields(
    fields: &[FieldTemplate],
    enum_or_field_name: &str,
) -> Option<Vec<SvdEnumeratedValue>> {
    for f in fields {
        for es in &f.enum_sets {
            if es
                .name
                .as_deref()
                .is_some_and(|n| n.eq_ignore_ascii_case(enum_or_field_name))
                && !es.values.is_empty()
            {
                return Some(es.values.clone());
            }
        }
    }
    for f in fields {
        if matches_template_name(&f.raw_name, f.dim.as_ref(), enum_or_field_name) {
            for es in &f.enum_sets {
                if !es.values.is_empty() {
                    return Some(es.values.clone());
                }
            }
        }
    }
    None
}

impl<'a> CatalogExpansionCtx<'a> {
    fn peripheral_root_scope(&mut self, raw_ix: usize) -> Result<ScopeContext, SvdParseError> {
        let (props, items) = if let Some(cached) = self.peripheral_cache.get(&raw_ix) {
            cached.clone()
        } else {
            let loaded = self
                .catalog
                .collect_peripheral_templates(raw_ix, &mut Vec::new())?;
            self.peripheral_cache.insert(raw_ix, loaded.clone());
            loaded
        };
        let eff_props = props.inherit_over(self.catalog.device_defaults);
        Ok(ScopeContext {
            periph_ix: raw_ix,
            scope_path: String::new(),
            scope_items: items.clone(),
            root_items: items,
            eff_props,
        })
    }

    fn descend_clusters(
        &mut self,
        mut scope: ScopeContext,
        cluster_segs: &[&str],
        visited: &mut Vec<String>,
    ) -> Result<Option<ScopeContext>, SvdParseError> {
        for &seg in cluster_segs {
            let Some(c) = find_cluster_in(&scope.scope_items, seg).cloned() else {
                return Ok(None);
            };
            let resolved = self.resolve_cluster_inheritance(&scope, &c, visited)?;
            let next_path = if scope.scope_path.is_empty() {
                resolved.raw_name.to_ascii_uppercase()
            } else {
                format!(
                    "{}.{}",
                    scope.scope_path,
                    resolved.raw_name.to_ascii_uppercase()
                )
            };
            scope.eff_props = resolved.props.inherit_over(scope.eff_props);
            scope.scope_path = next_path;
            scope.scope_items = resolved.children;
        }
        Ok(Some(scope))
    }

    fn locate_cluster(
        &mut self,
        cur: &ScopeContext,
        target: &str,
        visited: &mut Vec<String>,
    ) -> Result<(ScopeContext, ClusterTemplate), SvdParseError> {
        let parts: Vec<&str> = target.split('.').map(str::trim).collect();
        if parts.is_empty() || parts.iter().any(|p| p.is_empty()) {
            return Err(SvdParseError::DerivedTargetNotFound {
                target: target.to_owned(),
            });
        }
        if parts.len() == 1 {
            let c = find_cluster_in(&cur.scope_items, parts[0])
                .cloned()
                .ok_or_else(|| SvdParseError::DerivedTargetNotFound {
                    target: target.to_owned(),
                })?;
            return Ok((cur.clone(), c));
        }

        if let Some(p_ix) = self.catalog.find_raw_peripheral_by_target(parts[0]) {
            let p_root = self.peripheral_root_scope(p_ix)?;
            if let Some(target_scope) =
                self.descend_clusters(p_root, &parts[1..parts.len() - 1], visited)?
                && let Some(c) = find_cluster_in(&target_scope.scope_items, parts[parts.len() - 1])
            {
                return Ok((target_scope.clone(), c.clone()));
            }
        }

        let mut start_scopes = vec![cur.clone()];
        if !cur.scope_path.is_empty() {
            start_scopes.push(self.peripheral_root_scope(cur.periph_ix)?);
        }
        for start in start_scopes {
            if let Some(target_scope) =
                self.descend_clusters(start, &parts[..parts.len() - 1], visited)?
                && let Some(c) = find_cluster_in(&target_scope.scope_items, parts[parts.len() - 1])
            {
                return Ok((target_scope.clone(), c.clone()));
            }
        }

        Err(SvdParseError::DerivedTargetNotFound {
            target: target.to_owned(),
        })
    }

    fn locate_register(
        &mut self,
        cur: &ScopeContext,
        target: &str,
        visited: &mut Vec<String>,
    ) -> Result<(ScopeContext, RegisterTemplate), SvdParseError> {
        let parts: Vec<&str> = target.split('.').map(str::trim).collect();
        if parts.is_empty() || parts.iter().any(|p| p.is_empty()) {
            return Err(SvdParseError::DerivedTargetNotFound {
                target: target.to_owned(),
            });
        }
        if parts.len() == 1 {
            let r = find_register_in(&cur.scope_items, parts[0])
                .cloned()
                .ok_or_else(|| SvdParseError::DerivedTargetNotFound {
                    target: target.to_owned(),
                })?;
            return Ok((cur.clone(), r));
        }

        // Qualified path: try `<peripheral>.[<cluster>...].<register>` first, then relative `<cluster>...<register>`.
        // Never discard outer segments to fall back on a bare current-scope lookup.
        if let Some(p_ix) = self.catalog.find_raw_peripheral_by_target(parts[0]) {
            let p_root = self.peripheral_root_scope(p_ix)?;
            if let Some(target_scope) =
                self.descend_clusters(p_root, &parts[1..parts.len() - 1], visited)?
                && let Some(r) = find_register_in(&target_scope.scope_items, parts[parts.len() - 1])
            {
                return Ok((target_scope.clone(), r.clone()));
            }
        }

        let mut start_scopes = vec![cur.clone()];
        if !cur.scope_path.is_empty() {
            start_scopes.push(self.peripheral_root_scope(cur.periph_ix)?);
        }
        for start in start_scopes {
            if let Some(target_scope) =
                self.descend_clusters(start, &parts[..parts.len() - 1], visited)?
                && let Some(r) = find_register_in(&target_scope.scope_items, parts[parts.len() - 1])
            {
                return Ok((target_scope.clone(), r.clone()));
            }
        }

        Err(SvdParseError::DerivedTargetNotFound {
            target: target.to_owned(),
        })
    }

    fn resolve_cluster_inheritance(
        &mut self,
        cur: &ScopeContext,
        cluster: &ClusterTemplate,
        visited: &mut Vec<String>,
    ) -> Result<ClusterTemplate, SvdParseError> {
        let Some(target) = &cluster.derived_from else {
            return Ok(cluster.clone());
        };
        let key = format!(
            "P{}:{}:C:{}",
            cur.periph_ix,
            cur.scope_path,
            cluster.raw_name.to_ascii_uppercase()
        );
        if visited.contains(&key) {
            visited.push(key);
            return Err(SvdParseError::DerivedFromCycle {
                chain: visited.join(" -> "),
            });
        }
        visited.push(key);
        let (base_scope, base) = self.locate_cluster(cur, target, visited)?;
        let mut base_resolved = self.resolve_cluster_inheritance(&base_scope, &base, visited)?;
        visited.pop();

        if base_scope.periph_ix != cur.periph_ix || base_scope.scope_path != cur.scope_path {
            base_resolved.props = base_resolved.props.inherit_over(base_scope.eff_props);
        }

        let mut children = base_resolved.children;
        for own in &cluster.children {
            if let Some(pos) = children
                .iter()
                .position(|c| c.raw_name().eq_ignore_ascii_case(own.raw_name()))
            {
                children[pos] = own.clone();
            } else {
                children.push(own.clone());
            }
        }

        Ok(ClusterTemplate {
            raw_name: cluster.raw_name.clone(),
            derived_from: None,
            description: if cluster.description.is_empty() {
                base_resolved.description
            } else {
                cluster.description.clone()
            },
            address_offset: cluster.address_offset,
            dim: cluster.dim.clone().or(base_resolved.dim),
            props: cluster.props.inherit_over(base_resolved.props),
            children,
        })
    }

    fn resolve_register_inheritance(
        &mut self,
        cur: &ScopeContext,
        reg: &RegisterTemplate,
        visited: &mut Vec<String>,
    ) -> Result<RegisterTemplate, SvdParseError> {
        let key = format!(
            "P{}:{}:R:{}",
            cur.periph_ix,
            cur.scope_path,
            reg.raw_name.to_ascii_uppercase()
        );
        if visited.contains(&key) {
            visited.push(key);
            return Err(SvdParseError::DerivedFromCycle {
                chain: visited.join(" -> "),
            });
        }
        visited.push(key);

        let resolved = if let Some(target) = &reg.derived_from {
            let (base_scope, base) = self.locate_register(cur, target, visited)?;
            let mut base_resolved =
                self.resolve_register_inheritance(&base_scope, &base, visited)?;
            if base_scope.periph_ix != cur.periph_ix || base_scope.scope_path != cur.scope_path {
                base_resolved.props = base_resolved.props.inherit_over(base_scope.eff_props);
            }
            let own_resolved_fields = self.resolve_fields_in_scope(
                cur,
                &reg.raw_name,
                &reg.fields,
                &base_resolved.fields,
                visited,
            )?;
            let mut fields = base_resolved.fields;
            for own in own_resolved_fields {
                if let Some(pos) = fields
                    .iter()
                    .position(|f| f.raw_name.eq_ignore_ascii_case(&own.raw_name))
                {
                    fields[pos] = own;
                } else {
                    fields.push(own);
                }
            }
            RegisterTemplate {
                raw_name: reg.raw_name.clone(),
                display_name: reg.display_name.clone().or(base_resolved.display_name),
                derived_from: None,
                description: if reg.description.is_empty() {
                    base_resolved.description
                } else {
                    reg.description.clone()
                },
                address_offset: reg.address_offset.or(base_resolved.address_offset),
                dim: reg.dim.clone().or(base_resolved.dim),
                props: reg.props.inherit_over(base_resolved.props),
                fields,
            }
        } else {
            let fields =
                self.resolve_fields_in_scope(cur, &reg.raw_name, &reg.fields, &[], visited)?;
            RegisterTemplate {
                raw_name: reg.raw_name.clone(),
                display_name: reg.display_name.clone(),
                derived_from: None,
                description: reg.description.clone(),
                address_offset: reg.address_offset,
                dim: reg.dim.clone(),
                props: reg.props,
                fields,
            }
        };

        visited.pop();
        Ok(resolved)
    }

    fn resolve_fields_in_scope(
        &mut self,
        cur: &ScopeContext,
        cur_reg_name: &str,
        own_fields: &[FieldTemplate],
        inherited_fields: &[FieldTemplate],
        visited: &mut Vec<String>,
    ) -> Result<Vec<FieldTemplate>, SvdParseError> {
        let mut combined_siblings: Vec<FieldTemplate> = inherited_fields.to_vec();
        for own in own_fields {
            if let Some(pos) = combined_siblings
                .iter()
                .position(|f| f.raw_name.eq_ignore_ascii_case(&own.raw_name))
            {
                combined_siblings[pos] = own.clone();
            } else {
                combined_siblings.push(own.clone());
            }
        }

        let mut out = Vec::with_capacity(own_fields.len());
        for tmpl in own_fields {
            out.push(self.resolve_field_inheritance(
                cur,
                cur_reg_name,
                tmpl,
                &combined_siblings,
                visited,
            )?);
        }
        Ok(out)
    }

    fn resolve_field_inheritance(
        &mut self,
        cur: &ScopeContext,
        cur_reg_name: &str,
        field: &FieldTemplate,
        sibling_fields: &[FieldTemplate],
        visited: &mut Vec<String>,
    ) -> Result<FieldTemplate, SvdParseError> {
        let key = format!(
            "P{}:{}:R:{}:F:{}",
            cur.periph_ix,
            cur.scope_path,
            cur_reg_name.to_ascii_uppercase(),
            field.raw_name.to_ascii_uppercase()
        );
        if visited.contains(&key) {
            visited.push(key);
            return Err(SvdParseError::DerivedFromCycle {
                chain: visited.join(" -> "),
            });
        }
        visited.push(key);

        let own_enum_sets =
            self.resolve_enum_sets(cur, cur_reg_name, &field.enum_sets, sibling_fields, visited)?;

        let resolved = if let Some(target) = &field.derived_from {
            let parts: Vec<&str> = target.split('.').map(str::trim).collect();
            if parts.is_empty() || parts.iter().any(|p| p.is_empty()) {
                visited.pop();
                return Err(SvdParseError::DerivedTargetNotFound {
                    target: target.clone(),
                });
            }

            let base_resolved = if parts.len() == 1 {
                let base = find_field_in(sibling_fields, parts[0])
                    .cloned()
                    .ok_or_else(|| SvdParseError::DerivedTargetNotFound {
                        target: target.clone(),
                    })?;
                self.resolve_field_inheritance(cur, cur_reg_name, &base, sibling_fields, visited)?
            } else {
                let reg_path = parts[..parts.len() - 1].join(".");
                let field_seg = parts[parts.len() - 1];
                if parts.len() == 2 && parts[0].eq_ignore_ascii_case(cur_reg_name) {
                    let base = find_field_in(sibling_fields, field_seg)
                        .cloned()
                        .ok_or_else(|| SvdParseError::DerivedTargetNotFound {
                            target: target.clone(),
                        })?;
                    self.resolve_field_inheritance(
                        cur,
                        cur_reg_name,
                        &base,
                        sibling_fields,
                        visited,
                    )?
                } else {
                    let (reg_scope, reg_tmpl) = self.locate_register(cur, &reg_path, visited)?;
                    if reg_scope.periph_ix == cur.periph_ix
                        && reg_scope.scope_path == cur.scope_path
                        && reg_tmpl.raw_name.eq_ignore_ascii_case(cur_reg_name)
                    {
                        let base = find_field_in(sibling_fields, field_seg)
                            .cloned()
                            .ok_or_else(|| SvdParseError::DerivedTargetNotFound {
                                target: target.clone(),
                            })?;
                        self.resolve_field_inheritance(
                            cur,
                            cur_reg_name,
                            &base,
                            sibling_fields,
                            visited,
                        )?
                    } else {
                        let resolved_reg =
                            self.resolve_register_inheritance(&reg_scope, &reg_tmpl, visited)?;
                        find_field_in(&resolved_reg.fields, field_seg)
                            .cloned()
                            .ok_or_else(|| SvdParseError::DerivedTargetNotFound {
                                target: target.clone(),
                            })?
                    }
                }
            };

            FieldTemplate {
                raw_name: field.raw_name.clone(),
                derived_from: None,
                description: if field.description.is_empty() {
                    base_resolved.description
                } else {
                    field.description.clone()
                },
                lsb: field.lsb.or(base_resolved.lsb),
                msb: field.msb.or(base_resolved.msb),
                dim: field.dim.clone().or(base_resolved.dim),
                access: field.access.or(base_resolved.access),
                read_action: field.read_action.or(base_resolved.read_action),
                enum_sets: if own_enum_sets.is_empty() {
                    base_resolved.enum_sets
                } else {
                    own_enum_sets
                },
            }
        } else {
            FieldTemplate {
                raw_name: field.raw_name.clone(),
                derived_from: None,
                description: field.description.clone(),
                lsb: field.lsb,
                msb: field.msb,
                dim: field.dim.clone(),
                access: field.access,
                read_action: field.read_action,
                enum_sets: own_enum_sets,
            }
        };

        visited.pop();
        Ok(resolved)
    }

    fn resolve_enum_sets(
        &mut self,
        cur: &ScopeContext,
        cur_reg_name: &str,
        enum_sets: &[EnumSetTemplate],
        sibling_fields: &[FieldTemplate],
        visited: &mut Vec<String>,
    ) -> Result<Vec<EnumSetTemplate>, SvdParseError> {
        let mut named_in_reg: BTreeMap<String, Vec<SvdEnumeratedValue>> = BTreeMap::new();
        for f in sibling_fields {
            for es in &f.enum_sets {
                if !es.values.is_empty() {
                    if let Some(name) = &es.name {
                        named_in_reg.insert(name.to_ascii_uppercase(), es.values.clone());
                    }
                    named_in_reg
                        .entry(f.raw_name.to_ascii_uppercase())
                        .or_insert_with(|| es.values.clone());
                }
            }
        }

        let mut out = Vec::with_capacity(enum_sets.len());
        for es in enum_sets {
            if !es.values.is_empty() || es.derived_from.is_none() {
                out.push(EnumSetTemplate {
                    name: es.name.clone(),
                    derived_from: None,
                    values: es.values.clone(),
                });
                continue;
            }
            let target = es.derived_from.as_ref().unwrap();
            let parts: Vec<&str> = target.split('.').map(str::trim).collect();
            if parts.is_empty() || parts.iter().any(|p| p.is_empty()) {
                return Err(SvdParseError::DerivedTargetNotFound {
                    target: target.clone(),
                });
            }

            let resolved_vals = if parts.len() == 1 {
                named_in_reg
                    .get(&parts[0].to_ascii_uppercase())
                    .cloned()
                    .or_else(|| find_enum_values_in_fields(sibling_fields, parts[0]))
            } else if parts.len() == 2 {
                if let Some(f) = find_field_in(sibling_fields, parts[0]) {
                    find_enum_values_in_fields(std::slice::from_ref(f), parts[1]).or_else(|| {
                        f.enum_sets
                            .iter()
                            .find(|e| !e.values.is_empty())
                            .map(|e| e.values.clone())
                    })
                } else if parts[0].eq_ignore_ascii_case(cur_reg_name) {
                    find_enum_values_in_fields(sibling_fields, parts[1])
                } else if let Ok((r_scope, r_tmpl)) = self.locate_register(cur, parts[0], visited) {
                    let r_res = self.resolve_register_inheritance(&r_scope, &r_tmpl, visited)?;
                    find_enum_values_in_fields(&r_res.fields, parts[1])
                } else {
                    None
                }
            } else {
                // 3+ segments: try `[Periph.][Cluster...]Reg.Field.EnumName` first, then `[Periph.][Cluster...]Reg.EnumName`
                let reg_via_field = parts[..parts.len() - 2].join(".");
                let field_seg = parts[parts.len() - 2];
                let enum_seg = parts[parts.len() - 1];
                let from_reg_field = if let Ok((r_scope, r_tmpl)) =
                    self.locate_register(cur, &reg_via_field, visited)
                {
                    let r_fields = if r_scope.periph_ix == cur.periph_ix
                        && r_scope.scope_path == cur.scope_path
                        && r_tmpl.raw_name.eq_ignore_ascii_case(cur_reg_name)
                    {
                        sibling_fields.to_vec()
                    } else {
                        self.resolve_register_inheritance(&r_scope, &r_tmpl, visited)?
                            .fields
                    };
                    find_field_in(&r_fields, field_seg).and_then(|f| {
                        find_enum_values_in_fields(std::slice::from_ref(f), enum_seg).or_else(
                            || {
                                f.enum_sets
                                    .iter()
                                    .find(|e| !e.values.is_empty())
                                    .map(|e| e.values.clone())
                            },
                        )
                    })
                } else {
                    None
                };

                if from_reg_field.is_some() {
                    from_reg_field
                } else {
                    let reg_direct = parts[..parts.len() - 1].join(".");
                    if let Ok((r_scope, r_tmpl)) = self.locate_register(cur, &reg_direct, visited) {
                        let r_fields = if r_scope.periph_ix == cur.periph_ix
                            && r_scope.scope_path == cur.scope_path
                            && r_tmpl.raw_name.eq_ignore_ascii_case(cur_reg_name)
                        {
                            sibling_fields.to_vec()
                        } else {
                            self.resolve_register_inheritance(&r_scope, &r_tmpl, visited)?
                                .fields
                        };
                        find_enum_values_in_fields(&r_fields, enum_seg)
                    } else {
                        None
                    }
                }
            };

            let Some(values) = resolved_vals else {
                return Err(SvdParseError::DerivedTargetNotFound {
                    target: target.clone(),
                });
            };
            out.push(EnumSetTemplate {
                name: es.name.clone(),
                derived_from: None,
                values,
            });
        }
        Ok(out)
    }

    #[allow(clippy::too_many_arguments)]
    fn expand_item_template(
        &mut self,
        peripheral_name: &str,
        item: &ItemTemplate,
        peripheral_base: u64,
        parent_offset: u64,
        cluster_prefix: Option<&str>,
        cur_scope: &ScopeContext,
        out: &mut Vec<SvdRegister>,
    ) -> Result<(), SvdParseError> {
        if out.len() >= MAX_SVD_PERIPHERAL_REGISTERS {
            return Err(SvdParseError::PeripheralRegisterLimitExceeded {
                name: peripheral_name.to_owned(),
                max: MAX_SVD_PERIPHERAL_REGISTERS,
            });
        }
        match item {
            ItemTemplate::Cluster(cluster) => {
                let resolved =
                    self.resolve_cluster_inheritance(cur_scope, cluster, &mut Vec::new())?;
                let eff_props = resolved.props.inherit_over(cur_scope.eff_props);
                let next_scope_path = if cur_scope.scope_path.is_empty() {
                    resolved.raw_name.to_ascii_uppercase()
                } else {
                    format!(
                        "{}.{}",
                        cur_scope.scope_path,
                        resolved.raw_name.to_ascii_uppercase()
                    )
                };
                let child_scope = ScopeContext {
                    periph_ix: cur_scope.periph_ix,
                    scope_path: next_scope_path,
                    scope_items: resolved.children.clone(),
                    root_items: cur_scope.root_items.clone(),
                    eff_props,
                };
                if let Some(dim) = &resolved.dim {
                    for (step, idx_label) in dim.indices.iter().enumerate() {
                        let c_name = expand_dim_name(&resolved.raw_name, idx_label);
                        let full_prefix = match cluster_prefix {
                            Some(p) => format!("{p}.{c_name}"),
                            None => c_name,
                        };
                        let c_off = parent_offset
                            .wrapping_add(resolved.address_offset)
                            .wrapping_add((step as u64).saturating_mul(dim.increment));
                        for child in &resolved.children {
                            self.expand_item_template(
                                peripheral_name,
                                child,
                                peripheral_base,
                                c_off,
                                Some(&full_prefix),
                                &child_scope,
                                out,
                            )?;
                        }
                    }
                } else {
                    let c_name = &resolved.raw_name;
                    let full_prefix = match cluster_prefix {
                        Some(p) if !c_name.is_empty() => format!("{p}.{c_name}"),
                        Some(p) => p.to_owned(),
                        None => c_name.clone(),
                    };
                    let prefix_opt = (!full_prefix.is_empty()).then_some(full_prefix.as_str());
                    let c_off = parent_offset.wrapping_add(resolved.address_offset);
                    for child in &resolved.children {
                        self.expand_item_template(
                            peripheral_name,
                            child,
                            peripheral_base,
                            c_off,
                            prefix_opt,
                            &child_scope,
                            out,
                        )?;
                    }
                }
            }
            ItemTemplate::Register(reg) => {
                let resolved =
                    self.resolve_register_inheritance(cur_scope, reg, &mut Vec::new())?;
                let eff_props = resolved.props.inherit_over(cur_scope.eff_props);
                let base_offset = resolved.address_offset.unwrap_or(0);
                let fields = expand_fields(&resolved.raw_name, &resolved.fields, eff_props)?;

                let mut emit = |reg_name: String,
                                disp: Option<String>,
                                desc: String,
                                rel_offset: u64|
                 -> Result<(), SvdParseError> {
                    if out.len() >= MAX_SVD_PERIPHERAL_REGISTERS {
                        return Err(SvdParseError::PeripheralRegisterLimitExceeded {
                            name: peripheral_name.to_owned(),
                            max: MAX_SVD_PERIPHERAL_REGISTERS,
                        });
                    }
                    let full_name = match cluster_prefix {
                        Some(prefix) => format!("{prefix}_{reg_name}"),
                        None => reg_name,
                    };
                    let total_offset = parent_offset.wrapping_add(rel_offset);
                    out.push(SvdRegister {
                        name: full_name,
                        display_name: disp,
                        cluster_path: cluster_prefix.map(str::to_owned),
                        description: desc,
                        address_offset: total_offset,
                        absolute_address: peripheral_base.wrapping_add(total_offset),
                        size_bits: eff_props.size_bits.unwrap_or(32),
                        access: eff_props.access.unwrap_or(SvdAccess::ReadWrite),
                        read_action: eff_props.read_action,
                        inferred_read_side_effect: false,
                        reset_value: eff_props.reset_value,
                        fields: fields.clone(),
                    });
                    Ok(())
                };

                if let Some(dim) = &resolved.dim {
                    for (step, idx_label) in dim.indices.iter().enumerate() {
                        let r_name = expand_dim_name(&resolved.raw_name, idx_label);
                        let disp = resolved
                            .display_name
                            .as_deref()
                            .map(|d| expand_dim_name(d, idx_label));
                        let desc = replace_dim_placeholder(&resolved.description, idx_label);
                        let off =
                            base_offset.wrapping_add((step as u64).saturating_mul(dim.increment));
                        emit(r_name, disp, desc, off)?;
                    }
                } else {
                    emit(
                        resolved.raw_name,
                        resolved.display_name,
                        resolved.description,
                        base_offset,
                    )?;
                }
            }
        }
        Ok(())
    }
}

fn expand_fields(
    reg_name: &str,
    templates: &[FieldTemplate],
    reg_props: RegisterProperties,
) -> Result<Vec<SvdField>, SvdParseError> {
    let mut out = Vec::new();
    for resolved in templates {
        let base_lsb = resolved.lsb.ok_or_else(|| SvdParseError::InvalidBitRange {
            name: resolved.raw_name.clone(),
            detail: "missing lsb".to_owned(),
        })?;
        let base_msb = resolved.msb.ok_or_else(|| SvdParseError::InvalidBitRange {
            name: resolved.raw_name.clone(),
            detail: "missing msb".to_owned(),
        })?;
        let width = base_msb - base_lsb;

        let mut enums = Vec::new();
        for es in &resolved.enum_sets {
            enums.extend(es.values.clone());
        }

        let eff_access = resolved.access.or(reg_props.access);
        let eff_read_action = resolved.read_action.or(reg_props.read_action);

        if let Some(dim) = &resolved.dim {
            for (step, idx_label) in dim.indices.iter().enumerate() {
                if out.len() >= MAX_SVD_REGISTER_FIELDS {
                    return Err(SvdParseError::RegisterFieldLimitExceeded {
                        name: reg_name.to_owned(),
                        max: MAX_SVD_REGISTER_FIELDS,
                    });
                }
                let shift = (step as u64).saturating_mul(dim.increment);
                let lsb_u64 = u64::from(base_lsb) + shift;
                let msb_u64 = lsb_u64 + u64::from(width);
                if msb_u64 >= 64 {
                    return Err(SvdParseError::InvalidBitRange {
                        name: resolved.raw_name.clone(),
                        detail: format!("dim shift exceeds 64 bits at {idx_label}"),
                    });
                }
                out.push(SvdField {
                    name: expand_dim_name(&resolved.raw_name, idx_label),
                    description: replace_dim_placeholder(&resolved.description, idx_label),
                    lsb: lsb_u64 as u8,
                    msb: msb_u64 as u8,
                    access: eff_access,
                    read_action: eff_read_action,
                    enumerated_values: enums.clone(),
                });
            }
        } else {
            if out.len() >= MAX_SVD_REGISTER_FIELDS {
                return Err(SvdParseError::RegisterFieldLimitExceeded {
                    name: reg_name.to_owned(),
                    max: MAX_SVD_REGISTER_FIELDS,
                });
            }
            out.push(SvdField {
                name: resolved.raw_name.clone(),
                description: resolved.description.clone(),
                lsb: base_lsb,
                msb: base_msb,
                access: eff_access,
                read_action: eff_read_action,
                enumerated_values: enums,
            });
        }
    }

    out.sort_by(|a, b| a.lsb.cmp(&b.lsb).then_with(|| a.msb.cmp(&b.msb)));
    Ok(out)
}

fn parse_u64(field: &'static str, raw: &str) -> Result<u64, SvdParseError> {
    let cleaned = unescape_xml(raw);
    let s = cleaned.trim();
    if s.is_empty() {
        return Err(SvdParseError::InvalidNumber {
            field,
            raw: s.to_owned(),
        });
    }
    let (num_part, scale) = match s.as_bytes().last().copied() {
        Some(b'k' | b'K') if !s.starts_with("0x") && !s.starts_with("0X") => {
            (&s[..s.len() - 1], 1024u64)
        }
        Some(b'm' | b'M') if !s.starts_with("0x") && !s.starts_with("0X") => {
            (&s[..s.len() - 1], 1024 * 1024)
        }
        _ => (s, 1u64),
    };
    let clean_digits: String = num_part.chars().filter(|&c| c != '_').collect();
    let parsed = if let Some(hex) = clean_digits
        .strip_prefix("0x")
        .or_else(|| clean_digits.strip_prefix("0X"))
    {
        u64::from_str_radix(hex, 16)
    } else if let Some(bin) = clean_digits
        .strip_prefix('#')
        .or_else(|| clean_digits.strip_prefix("0b"))
        .or_else(|| clean_digits.strip_prefix("0B"))
    {
        u64::from_str_radix(bin, 2)
    } else if clean_digits.eq_ignore_ascii_case("true") {
        Ok(1)
    } else if clean_digits.eq_ignore_ascii_case("false") {
        Ok(0)
    } else {
        clean_digits.parse::<u64>()
    };
    parsed
        .ok()
        .and_then(|v| v.checked_mul(scale))
        .ok_or_else(|| SvdParseError::InvalidNumber {
            field,
            raw: s.to_owned(),
        })
}

fn parse_enum_pattern(field: &'static str, raw: &str) -> Result<(u64, u64), SvdParseError> {
    let cleaned = unescape_xml(raw);
    let s = cleaned.trim();
    if let Some(bin) = s
        .strip_prefix('#')
        .or_else(|| s.strip_prefix("0b"))
        .or_else(|| s.strip_prefix("0B"))
    {
        if bin.is_empty() || bin.len() > 64 {
            return Err(SvdParseError::InvalidNumber {
                field,
                raw: s.to_owned(),
            });
        }
        let mut val = 0u64;
        let mut mask = 0u64;
        for ch in bin.chars() {
            if ch == '_' {
                continue;
            }
            val <<= 1;
            mask <<= 1;
            match ch {
                '1' => val |= 1,
                '0' => {}
                'x' | 'X' => mask |= 1,
                _ => {
                    return Err(SvdParseError::InvalidNumber {
                        field,
                        raw: s.to_owned(),
                    });
                }
            }
        }
        return Ok((val, mask));
    }
    Ok((parse_u64(field, s)?, 0))
}

fn collapse_ws(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for word in input.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}

fn unescape_xml(input: &str) -> String {
    let trimmed = input.trim();
    if let Some(cdata) = trimmed
        .strip_prefix("<![CDATA[")
        .and_then(|s| s.strip_suffix("]]>"))
    {
        return cdata.to_owned();
    }
    if !input.contains('&') {
        return input.to_owned();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        if let Some(semi) = after.find(';') {
            let entity = &after[..semi];
            match entity {
                "lt" => out.push('<'),
                "gt" => out.push('>'),
                "amp" => out.push('&'),
                "quot" => out.push('"'),
                "apos" => out.push('\''),
                _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                    if let Some(ch) = u32::from_str_radix(&entity[2..], 16)
                        .ok()
                        .and_then(char::from_u32)
                    {
                        out.push(ch);
                    }
                }
                _ if entity.starts_with('#') => {
                    if let Some(ch) = entity[1..].parse::<u32>().ok().and_then(char::from_u32) {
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

#[derive(Debug, Clone, Copy)]
struct XmlElement<'a> {
    tag: &'a str,
    attrs_start: usize,
    attrs_end: usize,
    inner_start: usize,
    inner_end: usize,
}

impl<'a> XmlElement<'a> {
    fn inner_text(&self, xml: &'a str) -> &'a str {
        &xml[self.inner_start..self.inner_end]
    }

    fn attr(&self, xml: &'a str, key: &str) -> Option<&'a str> {
        let mut s = xml[self.attrs_start..self.attrs_end].trim();
        while !s.is_empty() {
            let name_len = s
                .bytes()
                .take_while(|b| !b.is_ascii_whitespace() && *b != b'=')
                .count();
            if name_len == 0 {
                break;
            }
            let attr_name = &s[..name_len];
            s = s[name_len..].trim_start();
            if !s.starts_with('=') {
                continue;
            }
            s = s[1..].trim_start();
            let quote = s.as_bytes().first().copied()?;
            if quote != b'"' && quote != b'\'' {
                break;
            }
            s = &s[1..];
            let end_q = s.find(quote as char)?;
            let val = &s[..end_q];
            if attr_name == key {
                return Some(val);
            }
            s = s[end_q + 1..].trim_start();
        }
        None
    }
}

fn find_element_in<'a>(
    xml: &'a str,
    start: usize,
    end: usize,
    wanted_tag: &str,
) -> Option<XmlElement<'a>> {
    iter_child_elements(xml, start, end)
        .ok()?
        .into_iter()
        .find(|el| el.tag == wanted_tag)
}

fn iter_child_elements<'a>(
    xml: &'a str,
    start: usize,
    end: usize,
) -> Result<Vec<XmlElement<'a>>, SvdParseError> {
    let bytes = xml.as_bytes();
    let mut pos = start;
    let mut out = Vec::new();

    while pos < end {
        let Some(rel_lt) = xml[pos..end].find('<') else {
            break;
        };
        let lt = pos + rel_lt;
        if lt + 1 >= end {
            break;
        }
        // Comments `<!-- ... -->`
        if xml[lt..end].starts_with("<!--") {
            let close =
                xml[lt + 4..end]
                    .find("-->")
                    .ok_or_else(|| SvdParseError::MalformedXml {
                        detail: "unclosed XML comment".to_owned(),
                    })?;
            pos = lt + 4 + close + 3;
            continue;
        }
        // CDATA `<![CDATA[ ... ]]>`
        if xml[lt..end].starts_with("<![CDATA[") {
            let close =
                xml[lt + 9..end]
                    .find("]]>")
                    .ok_or_else(|| SvdParseError::MalformedXml {
                        detail: "unclosed CDATA section".to_owned(),
                    })?;
            pos = lt + 9 + close + 3;
            continue;
        }
        // Processing instruction `<? ... ?>`
        if bytes[lt + 1] == b'?' {
            let close = xml[lt + 2..end]
                .find("?>")
                .ok_or_else(|| SvdParseError::MalformedXml {
                    detail: "unclosed XML declaration".to_owned(),
                })?;
            pos = lt + 2 + close + 2;
            continue;
        }
        // DOCTYPE `<! ... >`
        if bytes[lt + 1] == b'!' {
            let close =
                find_tag_gt(xml, lt + 2, end).ok_or_else(|| SvdParseError::MalformedXml {
                    detail: "unclosed XML declaration tag".to_owned(),
                })?;
            pos = close + 1;
            continue;
        }
        // Unexpected closing tag at current level
        if bytes[lt + 1] == b'/' {
            return Err(SvdParseError::MalformedXml {
                detail: format!(
                    "unexpected closing tag near byte {lt}: {}",
                    &xml[lt..(lt + 24).min(end)]
                ),
            });
        }

        let gt = find_tag_gt(xml, lt + 1, end).ok_or_else(|| SvdParseError::MalformedXml {
            detail: format!("unclosed opening tag at byte {lt}"),
        })?;
        let self_closing = bytes[gt - 1] == b'/';
        let tag_end_limit = if self_closing { gt - 1 } else { gt };
        let header = &xml[lt + 1..tag_end_limit];
        let name_len = header
            .bytes()
            .take_while(|b| !b.is_ascii_whitespace() && *b != b'/')
            .count();
        if name_len == 0 {
            return Err(SvdParseError::MalformedXml {
                detail: format!("empty XML tag name at byte {lt}"),
            });
        }
        let raw_tag = &header[..name_len];
        let local_tag = raw_tag.rsplit(':').next().unwrap_or(raw_tag);
        let attrs_start = lt + 1 + name_len;
        let attrs_end = tag_end_limit;

        if self_closing {
            out.push(XmlElement {
                tag: local_tag,
                attrs_start,
                attrs_end,
                inner_start: gt + 1,
                inner_end: gt + 1,
            });
            pos = gt + 1;
            continue;
        }

        let inner_start = gt + 1;
        let (inner_end, after_close) = find_matching_close(xml, inner_start, end, raw_tag)?;
        out.push(XmlElement {
            tag: local_tag,
            attrs_start,
            attrs_end,
            inner_start,
            inner_end,
        });
        pos = after_close;
    }

    Ok(out)
}

fn find_tag_gt(xml: &str, start: usize, end: usize) -> Option<usize> {
    let bytes = xml.as_bytes();
    let mut i = start;
    let mut quote: Option<u8> = None;
    while i < end {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
        } else if b == b'"' || b == b'\'' {
            quote = Some(b);
        } else if b == b'>' {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn find_matching_close(
    xml: &str,
    start: usize,
    end: usize,
    open_tag: &str,
) -> Result<(usize, usize), SvdParseError> {
    let bytes = xml.as_bytes();
    let mut pos = start;
    let mut depth = 1usize;

    while pos < end {
        let Some(rel_lt) = xml[pos..end].find('<') else {
            break;
        };
        let lt = pos + rel_lt;
        if lt + 1 >= end {
            break;
        }
        if xml[lt..end].starts_with("<!--") {
            let close =
                xml[lt + 4..end]
                    .find("-->")
                    .ok_or_else(|| SvdParseError::MalformedXml {
                        detail: "unclosed XML comment".to_owned(),
                    })?;
            pos = lt + 4 + close + 3;
            continue;
        }
        if xml[lt..end].starts_with("<![CDATA[") {
            let close =
                xml[lt + 9..end]
                    .find("]]>")
                    .ok_or_else(|| SvdParseError::MalformedXml {
                        detail: "unclosed CDATA section".to_owned(),
                    })?;
            pos = lt + 9 + close + 3;
            continue;
        }
        if bytes[lt + 1] == b'?' {
            let close = xml[lt + 2..end]
                .find("?>")
                .ok_or_else(|| SvdParseError::MalformedXml {
                    detail: "unclosed XML PI".to_owned(),
                })?;
            pos = lt + 2 + close + 2;
            continue;
        }
        if bytes[lt + 1] == b'!' {
            let gt = find_tag_gt(xml, lt + 2, end).ok_or_else(|| SvdParseError::MalformedXml {
                detail: "unclosed XML declaration".to_owned(),
            })?;
            pos = gt + 1;
            continue;
        }
        let gt = find_tag_gt(xml, lt + 1, end).ok_or_else(|| SvdParseError::MalformedXml {
            detail: format!("unclosed XML tag while matching </{open_tag}>"),
        })?;
        if bytes[lt + 1] == b'/' {
            let close_name = xml[lt + 2..gt].trim();
            if close_name == open_tag {
                depth -= 1;
                if depth == 0 {
                    return Ok((lt, gt + 1));
                }
            }
            pos = gt + 1;
            continue;
        }
        let self_closing = bytes[gt - 1] == b'/';
        if !self_closing {
            let header = &xml[lt + 1..gt];
            let name_len = header
                .bytes()
                .take_while(|b| !b.is_ascii_whitespace())
                .count();
            if &header[..name_len] == open_tag {
                depth += 1;
            }
        }
        pos = gt + 1;
    }

    Err(SvdParseError::MalformedXml {
        detail: format!("missing closing tag </{open_tag}>"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_STM32_SVD: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<device schemaVersion="1.3">
  <name>STM32F103xx</name>
  <description>Medium density Cortex-M3 MCU</description>
  <cpu>
    <name>CM3</name>
  </cpu>
  <size>32</size>
  <access>read-write</access>
  <resetValue>0x00000000</resetValue>
  <peripherals>
    <peripheral>
      <name>GPIO%s</name>
      <dim>2</dim>
      <dimIncrement>0x400</dimIncrement>
      <dimIndex>A,B</dimIndex>
      <groupName>GPIO</groupName>
      <description>General purpose I/O port %s</description>
      <baseAddress>0x40010800</baseAddress>
      <registers>
        <register>
          <name>ODR</name>
          <description>Port output data register</description>
          <addressOffset>0x0C</addressOffset>
          <fields>
            <field>
              <name>ODR%s</name>
              <dim>4</dim>
              <dimIncrement>1</dimIncrement>
              <dimIndex>0-3</dimIndex>
              <bitOffset>0</bitOffset>
              <bitWidth>1</bitWidth>
              <enumeratedValues>
                <name>PinLevel</name>
                <enumeratedValue>
                  <name>Low</name>
                  <description>Output driven low</description>
                  <value>0</value>
                </enumeratedValue>
                <enumeratedValue>
                  <name>High</name>
                  <description>Output driven high</description>
                  <value>1</value>
                </enumeratedValue>
              </enumeratedValues>
            </field>
          </fields>
        </register>
        <register>
          <name>BSRR</name>
          <description>Port bit set/reset register</description>
          <addressOffset>0x10</addressOffset>
          <access>write-only</access>
        </register>
      </registers>
    </peripheral>

    <peripheral>
      <name>USART1</name>
      <groupName>USART</groupName>
      <description>Universal synchronous asynchronous receiver transmitter</description>
      <baseAddress>0x40013800</baseAddress>
      <registers>
        <register>
          <name>SR</name>
          <addressOffset>0x00</addressOffset>
          <resetValue>0x00C0</resetValue>
          <fields>
            <field>
              <name>RXNE</name>
              <description>Read data register not empty</description>
              <bitRange>[5:5]</bitRange>
            </field>
            <field>
              <name>TXE</name>
              <description>Transmit data register empty</description>
              <lsb>7</lsb>
              <msb>7</msb>
            </field>
          </fields>
        </register>
        <register>
          <name>DR</name>
          <description>Data register (reading clears RXNE)</description>
          <addressOffset>0x04</addressOffset>
          <readAction>clear</readAction>
          <fields>
            <field>
              <name>DR</name>
              <bitRange>[8:0]</bitRange>
            </field>
          </fields>
        </register>
        <register>
          <name>BRR</name>
          <description>Baud rate register</description>
          <addressOffset>0x08</addressOffset>
          <fields>
            <field>
              <name>DIV_Fraction</name>
              <bitOffset>0</bitOffset>
              <bitWidth>4</bitWidth>
            </field>
            <field>
              <name>DIV_Mantissa</name>
              <bitOffset>4</bitOffset>
              <bitWidth>12</bitWidth>
            </field>
          </fields>
        </register>
      </registers>
    </peripheral>

    <peripheral derivedFrom="USART1">
      <name>USART2</name>
      <baseAddress>0x40004400</baseAddress>
    </peripheral>

    <peripheral>
      <name>TIM2</name>
      <groupName>TIM</groupName>
      <baseAddress>0x40000000</baseAddress>
      <registers>
        <cluster>
          <name>CH%s</name>
          <dim>2</dim>
          <dimIncrement>0x08</dimIncrement>
          <dimIndex>1,2</dimIndex>
          <addressOffset>0x34</addressOffset>
          <register>
            <name>CCR</name>
            <addressOffset>0x00</addressOffset>
          </register>
        </cluster>
        <register>
          <name>FIFO_STATUS</name>
          <addressOffset>0x50</addressOffset>
          <fields>
            <field>
              <name>POP_FLAG</name>
              <bitOffset>0</bitOffset>
              <bitWidth>2</bitWidth>
              <readAction>modifyExternal</readAction>
              <enumeratedValues>
                <enumeratedValue>
                  <name>AnyHigh</name>
                  <description>Matches 10 or 11</description>
                  <value>#1x</value>
                </enumeratedValue>
              </enumeratedValues>
            </field>
          </fields>
        </register>
      </registers>
    </peripheral>
  </peripherals>
</device>
"#;

    #[test]
    fn expands_dim_inheritance_clusters_bitfields_enums_and_enforces_read_safety() {
        let catalog = SvdDeviceCatalog::from_xml(SAMPLE_STM32_SVD).expect("parse SVD index");
        assert_eq!(catalog.device_name, "STM32F103xx");
        assert_eq!(catalog.cpu_name.as_deref(), Some("CM3"));

        let names: Vec<&str> = catalog
            .peripherals()
            .iter()
            .map(|p| p.name.as_str())
            .collect();
        assert_eq!(names, ["GPIOA", "GPIOB", "TIM2", "USART1", "USART2"]);

        // Search filter matches both peripheral name and register name (including inherited USART2.BRR).
        let brr_matches: Vec<&str> = catalog
            .filter_peripherals("brr")
            .into_iter()
            .map(|p| p.name.as_str())
            .collect();
        assert_eq!(brr_matches, ["USART1", "USART2"]);

        //GPIOB base address = 0x40010800 + 0x400 = 0x40010C00
        let gpiob = catalog.expand_peripheral("GPIOB").expect("expand GPIOB");
        assert_eq!(gpiob.base_address, 0x4001_0C00);
        assert_eq!(gpiob.registers.len(), 2);
        let odr = &gpiob.registers[0];
        assert_eq!(odr.name, "ODR");
        assert_eq!(odr.absolute_address, 0x4001_0C0C);
        assert_eq!(odr.read_safety(), SvdReadSafety::SafeAutoRead);
        assert_eq!(odr.fields.len(), 4);
        assert_eq!(odr.fields[2].name, "ODR2");
        assert_eq!(odr.fields[2].extract(0b0100), 1);
        assert_eq!(
            odr.fields[2].decode_enum(0b0100).map(|e| e.name.as_str()),
            Some("High")
        );

        let bsrr = &gpiob.registers[1];
        assert_eq!(bsrr.name, "BSRR");
        assert_eq!(bsrr.read_safety(), SvdReadSafety::WriteOnlyGuarded);
        assert_eq!(
            gpiob
                .safe_auto_read_registers()
                .iter()
                .map(|r| r.name.as_str())
                .collect::<Vec<_>>(),
            ["ODR"]
        );

        // USART2 inherits from USART1 with overridden base address 0x40004400; DR is guarded!
        let usart2 = catalog.expand_peripheral("USART2").expect("expand USART2");
        assert_eq!(usart2.base_address, 0x4000_4400);
        let dr = usart2.registers.iter().find(|r| r.name == "DR").unwrap();
        assert_eq!(dr.absolute_address, 0x4000_4404);
        assert_eq!(
            dr.read_safety(),
            SvdReadSafety::SideEffectGuarded(SvdReadAction::Clear)
        );
        // Safe auto-read list MUST exclude DR so expanding USART2 never swallows received bytes!
        let safe_usart: Vec<&str> = usart2
            .safe_auto_read_registers()
            .into_iter()
            .map(|r| r.name.as_str())
            .collect();
        assert_eq!(safe_usart, ["SR", "BRR"]);

        // Cluster dim expansion & field-level readAction propagation + #1x don't-care enum matching
        let tim2 = catalog.expand_peripheral("TIM2").expect("expand TIM2");
        let ch1 = tim2.registers.iter().find(|r| r.name == "CH1_CCR").unwrap();
        let ch2 = tim2.registers.iter().find(|r| r.name == "CH2_CCR").unwrap();
        assert_eq!(ch1.absolute_address, 0x4000_0034);
        assert_eq!(ch2.absolute_address, 0x4000_003C);
        let fifo = tim2
            .registers
            .iter()
            .find(|r| r.name == "FIFO_STATUS")
            .unwrap();
        assert_eq!(
            fifo.read_safety(),
            SvdReadSafety::SideEffectGuarded(SvdReadAction::ModifyExternal)
        );
        assert_eq!(
            fifo.fields[0].decode_enum(0b11).map(|e| e.name.as_str()),
            Some("AnyHigh")
        );
        assert!(fifo.fields[0].decode_enum(0b01).is_none());
    }

    #[test]
    fn detects_derived_from_cycles_without_infinite_recursion() {
        let cyclic = r#"
        <device>
          <name>CyclicMcu</name>
          <peripherals>
            <peripheral derivedFrom="P2"><name>P1</name><baseAddress>0x1000</baseAddress></peripheral>
            <peripheral derivedFrom="P1"><name>P2</name><baseAddress>0x2000</baseAddress></peripheral>
          </peripherals>
        </device>"#;
        let catalog = SvdDeviceCatalog::from_xml(cyclic).expect("index cyclic SVD");
        let err = catalog
            .expand_peripheral("P1")
            .expect_err("must reject cycle");
        assert!(matches!(err, SvdParseError::DerivedFromCycle { .. }));
    }

    #[test]
    fn guards_unannotated_vendor_svd_dr_rdr_fifo_and_i2c_sr2_while_keeping_rcc_gpio_crc_safe() {
        let unannotated_svd = r#"
        <device>
          <name>STM32F103xx</name>
          <size>32</size>
          <access>read-write</access>
          <peripherals>
            <peripheral>
              <name>RCC</name>
              <groupName>RCC</groupName>
              <baseAddress>0x40021000</baseAddress>
              <registers>
                <register><name>CR</name><addressOffset>0x00</addressOffset></register>
                <register><name>CFGR</name><addressOffset>0x04</addressOffset></register>
              </registers>
            </peripheral>
            <peripheral>
              <name>GPIOA</name>
              <groupName>GPIO</groupName>
              <baseAddress>0x40010800</baseAddress>
              <registers>
                <register><name>CRL</name><addressOffset>0x00</addressOffset></register>
                <register><name>IDR</name><addressOffset>0x08</addressOffset><access>read-only</access></register>
                <register><name>ODR</name><addressOffset>0x0C</addressOffset></register>
                <register><name>BSRR</name><addressOffset>0x10</addressOffset><access>write-only</access></register>
              </registers>
            </peripheral>
            <peripheral>
              <name>USART1</name>
              <groupName>USART</groupName>
              <baseAddress>0x40013800</baseAddress>
              <registers>
                <register><name>SR</name><addressOffset>0x00</addressOffset></register>
                <register><name>DR</name><addressOffset>0x04</addressOffset></register>
                <register><name>BRR</name><addressOffset>0x08</addressOffset></register>
              </registers>
            </peripheral>
            <peripheral derivedFrom="USART1">
              <name>USART2</name>
              <baseAddress>0x40004400</baseAddress>
            </peripheral>
            <peripheral>
              <name>LPUART1</name>
              <baseAddress>0x40008000</baseAddress>
              <registers>
                <register><name>ISR</name><addressOffset>0x1C</addressOffset></register>
                <register><name>RDR</name><addressOffset>0x24</addressOffset><access>read-only</access></register>
                <register><name>TDR</name><addressOffset>0x28</addressOffset></register>
              </registers>
            </peripheral>
            <peripheral>
              <name>I2C1</name>
              <groupName>I2C</groupName>
              <baseAddress>0x40005400</baseAddress>
              <registers>
                <register><name>CR1</name><addressOffset>0x00</addressOffset></register>
                <register><name>DR</name><addressOffset>0x10</addressOffset></register>
                <register><name>SR1</name><addressOffset>0x14</addressOffset></register>
                <register><name>SR2</name><addressOffset>0x18</addressOffset></register>
              </registers>
            </peripheral>
            <peripheral>
              <name>CRC</name>
              <groupName>CRC</groupName>
              <baseAddress>0x40023000</baseAddress>
              <registers>
                <register><name>DR</name><addressOffset>0x00</addressOffset></register>
              </registers>
            </peripheral>
          </peripherals>
        </device>"#;

        let catalog = SvdDeviceCatalog::from_xml(unannotated_svd).unwrap();

        let rcc = catalog.expand_peripheral("RCC").unwrap();
        assert_eq!(rcc.safe_auto_read_registers().len(), 2);

        let gpioa = catalog.expand_peripheral("GPIOA").unwrap();
        let safe_gpio: Vec<&str> = gpioa
            .safe_auto_read_registers()
            .into_iter()
            .map(|r| r.name.as_str())
            .collect();
        assert_eq!(safe_gpio, ["CRL", "IDR", "ODR"]);

        for uname in ["USART1", "USART2"] {
            let u = catalog.expand_peripheral(uname).unwrap();
            let dr = u.registers.iter().find(|r| r.name == "DR").unwrap();
            assert_eq!(dr.read_action, None);
            assert_eq!(dr.read_safety(), SvdReadSafety::HeuristicSideEffectGuarded);
            let safe_u: Vec<&str> = u
                .safe_auto_read_registers()
                .into_iter()
                .map(|r| r.name.as_str())
                .collect();
            assert_eq!(safe_u, ["SR", "BRR"]);
        }

        let lpuart = catalog.expand_peripheral("LPUART1").unwrap();
        let rdr = lpuart.registers.iter().find(|r| r.name == "RDR").unwrap();
        assert_eq!(rdr.read_safety(), SvdReadSafety::HeuristicSideEffectGuarded);
        let safe_lp: Vec<&str> = lpuart
            .safe_auto_read_registers()
            .into_iter()
            .map(|r| r.name.as_str())
            .collect();
        assert_eq!(safe_lp, ["ISR", "TDR"]);

        let i2c1 = catalog.expand_peripheral("I2C1").unwrap();
        let safe_i2c: Vec<&str> = i2c1
            .safe_auto_read_registers()
            .into_iter()
            .map(|r| r.name.as_str())
            .collect();
        assert_eq!(safe_i2c, ["CR1", "SR1"]);

        let crc = catalog.expand_peripheral("CRC").unwrap();
        assert_eq!(crc.registers[0].read_safety(), SvdReadSafety::SafeAutoRead);
    }
}
