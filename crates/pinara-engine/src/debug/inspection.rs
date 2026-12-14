use std::fmt::Write as _;

use pinara_core::{
    FaultAnalysisReport, FaultRawInputs, MAX_SVD_PERIPHERAL_REGISTERS, SCB_BFAR_ADDR,
    SCB_CFSR_ADDR, SCB_HFSR_ADDR, SCB_ICSR_ADDR, SCB_MMFAR_ADDR, SCB_SHCSR_ADDR,
    decode_cortex_m_fault, select_exception_stack_pointer,
};
use tokio::sync::oneshot;

use super::{
    DebugState, SourceLine, StopPolicy,
    control::{
        RawMiSourceFields, extract_raw_mi_source_fields, field_text,
        resolve_mi_raw_source_pair_sync,
    },
    gdb_mi::{MiField, MiResult, MiValue},
    session::requested_stop,
    transport::{Gdb, error_message},
};
use crate::persistence::{MAX_WATCH_EXPRESSIONS, PersistedMemoryViewMode};

#[cfg(test)]
mod tests;

pub const WATCH_DEFAULT_PAGE_SIZE: usize = 16;
pub const WATCH_MAX_PAGE_SIZE: usize = 64;
pub const MEMORY_MIN_PAGE_SIZE: usize = 64;
pub const MEMORY_DEFAULT_PAGE_SIZE: usize = 256;
pub const MEMORY_MAX_PAGE_SIZE: usize = 1024;
pub const SVD_READ_BATCH_SIZE: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StopId {
    pub session: pinara_core::TaskId,
    pub generation: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameContext {
    pub stop: StopId,
    pub level: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StackFrame {
    pub level: u32,
    pub function: Option<String>,
    pub address: Option<String>,
    pub source: Option<SourceLine>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalVariable {
    pub name: String,
    pub type_name: Option<String>,
    pub value: Option<String>,
    pub argument: bool,
}

#[derive(Debug)]
pub struct StopOverview {
    /// GDB thread used for this stack, if identified by the stop record.
    pub thread_id: Option<String>,
    pub frames: Result<Vec<StackFrame>, String>,
    pub registers: Result<Vec<(String, String)>, String>,
}

/// Result of evaluating one persistent Watch root expression at a stop/frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WatchEntrySnapshot {
    pub expression: String,
    pub value: Option<String>,
    pub type_name: Option<String>,
    pub num_children: usize,
    pub has_more: bool,
}

/// Path segment identifying a nested struct member or array element under a Watch root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WatchChildSegment {
    pub index: usize,
    pub exp: String,
}

/// Single child element inside a paginated array/struct Watch expansion.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WatchChildItem {
    pub index: usize,
    pub exp: String,
    pub value: Option<String>,
    pub type_name: Option<String>,
    pub num_children: usize,
}

/// Paginated slice `[offset .. offset + children.len())` of a Watch struct/array node.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WatchChildPage {
    pub offset: usize,
    pub limit: usize,
    pub total_children: Option<usize>,
    pub has_more: bool,
    pub children: Vec<WatchChildItem>,
}

/// Memory display mode for the stop-point Memory viewer (`D2-03`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MemoryViewMode {
    #[default]
    Hex16,
    Word32,
    Ascii,
}

impl From<PersistedMemoryViewMode> for MemoryViewMode {
    fn from(mode: PersistedMemoryViewMode) -> Self {
        match mode {
            PersistedMemoryViewMode::Hex16 => Self::Hex16,
            PersistedMemoryViewMode::Word32 => Self::Word32,
            PersistedMemoryViewMode::Ascii => Self::Ascii,
        }
    }
}

impl From<MemoryViewMode> for PersistedMemoryViewMode {
    fn from(mode: MemoryViewMode) -> Self {
        match mode {
            MemoryViewMode::Hex16 => Self::Hex16,
            MemoryViewMode::Word32 => Self::Word32,
            MemoryViewMode::Ascii => Self::Ascii,
        }
    }
}

/// Contiguous readable sub-block inside a `MemoryPageData`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemorySegment {
    pub offset: usize,
    pub bytes: Vec<u8>,
}

/// Formatted monospace line for one row of `MemoryPageData`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FormattedMemoryRow {
    pub address: u64,
    pub data_column: String,
    pub ascii_column: String,
    pub has_unreadable: bool,
}

/// Stop-point memory page returned by `-data-read-memory-bytes`, preserving partial unreadable gaps.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemoryPageData {
    pub resolved_base_address: u64,
    pub page_address: u64,
    pub length: usize,
    pub segments: Vec<MemorySegment>,
    pub unreadable_ranges: Vec<(u64, u64)>,
}

impl MemoryPageData {
    pub fn byte_at(&self, offset: usize) -> Option<u8> {
        if offset >= self.length {
            return None;
        }
        self.segments.iter().find_map(|seg| {
            let rel = offset.checked_sub(seg.offset)?;
            seg.bytes.get(rel).copied()
        })
    }

    pub fn word32_le_at(&self, offset: usize) -> Option<u32> {
        let b0 = self.byte_at(offset)?;
        let b1 = self.byte_at(offset + 1)?;
        let b2 = self.byte_at(offset + 2)?;
        let b3 = self.byte_at(offset + 3)?;
        Some(u32::from_le_bytes([b0, b1, b2, b3]))
    }

    pub fn format_rows(&self, mode: MemoryViewMode) -> Vec<FormattedMemoryRow> {
        let stride = match mode {
            MemoryViewMode::Hex16 | MemoryViewMode::Word32 => 16usize,
            MemoryViewMode::Ascii => 32usize,
        };
        let mut rows = Vec::with_capacity(self.length.div_ceil(stride));
        let mut row_off = 0usize;
        while row_off < self.length {
            let row_len = (self.length - row_off).min(stride);
            let row_addr = self.page_address.wrapping_add(row_off as u64);
            let mut has_unreadable = false;
            match mode {
                MemoryViewMode::Hex16 => {
                    let mut hex = String::with_capacity(50);
                    let mut ascii = String::with_capacity(16);
                    for i in 0..stride {
                        if i > 0 {
                            hex.push(' ');
                        }
                        if i == 8 {
                            hex.push(' ');
                        }
                        if i < row_len {
                            match self.byte_at(row_off + i) {
                                Some(b) => {
                                    let _ = write!(hex, "{b:02X}");
                                    ascii.push(printable_ascii_char(b));
                                }
                                None => {
                                    has_unreadable = true;
                                    hex.push_str("??");
                                    ascii.push('?');
                                }
                            }
                        } else {
                            hex.push_str("  ");
                        }
                    }
                    rows.push(FormattedMemoryRow {
                        address: row_addr,
                        data_column: hex,
                        ascii_column: ascii,
                        has_unreadable,
                    });
                }
                MemoryViewMode::Word32 => {
                    let mut words = String::with_capacity(36);
                    let mut ascii = String::with_capacity(16);
                    for w in 0..4 {
                        if w > 0 {
                            words.push(' ');
                        }
                        let w_off = row_off + w * 4;
                        if w_off + 4 <= row_off + row_len {
                            if let Some(word) = self.word32_le_at(w_off) {
                                let _ = write!(words, "{word:08X}");
                            } else {
                                has_unreadable = true;
                                words.push_str("????????");
                            }
                        } else if w_off < row_off + row_len {
                            has_unreadable = true;
                            words.push_str("????????");
                        } else {
                            words.push_str("        ");
                        }
                    }
                    for i in 0..row_len {
                        match self.byte_at(row_off + i) {
                            Some(b) => ascii.push(printable_ascii_char(b)),
                            None => {
                                has_unreadable = true;
                                ascii.push('?');
                            }
                        }
                    }
                    rows.push(FormattedMemoryRow {
                        address: row_addr,
                        data_column: words,
                        ascii_column: ascii,
                        has_unreadable,
                    });
                }
                MemoryViewMode::Ascii => {
                    let mut text = String::with_capacity(row_len);
                    let mut readable_count = 0usize;
                    for i in 0..row_len {
                        match self.byte_at(row_off + i) {
                            Some(b) => {
                                readable_count += 1;
                                text.push(printable_ascii_char(b));
                            }
                            None => {
                                has_unreadable = true;
                                text.push('?');
                            }
                        }
                    }
                    rows.push(FormattedMemoryRow {
                        address: row_addr,
                        data_column: text,
                        ascii_column: format!("{readable_count}/{row_len}B"),
                        has_unreadable,
                    });
                }
            }
            row_off += stride;
        }
        rows
    }
}

fn printable_ascii_char(byte: u8) -> char {
    if (0x20..=0x7E).contains(&byte) {
        byte as char
    } else {
        '.'
    }
}

/// Request descriptor for reading one SVD MMIO register at natural bus width.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvdRegisterReadSpec {
    pub name: String,
    pub address: u64,
    pub size_bits: u32,
    pub has_side_effect_or_write_only: bool,
    pub explicit_user_confirm: bool,
}

/// Symbol / line / instruction resolved for a Cortex-M stacked fault `PC` or `LR`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FaultSourceResolution {
    pub address: u32,
    pub function: Option<String>,
    pub instruction: Option<String>,
    pub source: Option<SourceLine>,
}

/// Complete engine-level HardFault diagnosis snapshot bound to a `StopId`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FaultInspectionSnapshot {
    pub report: FaultAnalysisReport,
    pub pc_location: Option<FaultSourceResolution>,
    pub lr_location: Option<FaultSourceResolution>,
}

/// Validates that an expression cannot mutate target state (`++`, `--`, assignment operators).
pub fn validate_readonly_expression(expression: &str) -> Result<(), String> {
    let trimmed = expression.trim();
    if trimmed.is_empty()
        || trimmed.len() > 256
        || trimmed.contains("++")
        || trimmed.contains("--")
        || !trimmed.bytes().all(|b| {
            b.is_ascii_alphanumeric() || b"_ .[]()><+-*/%&|^~!:?,$".contains(&b) || b == b'='
        })
        || contains_assignment_operator(trimmed.as_bytes())
    {
        return Err(pinara_core::tr!("engine.debug.eval_expression_rules").into());
    }
    Ok(())
}

fn contains_assignment_operator(bytes: &[u8]) -> bool {
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'=' {
            // `==` is comparison
            if i + 1 < bytes.len() && bytes[i + 1] == b'=' {
                i += 2;
                continue;
            }
            // `!=`, `<=`, `>=` are comparisons (provided `<` / `>` wasn't `<<=` / `>>=`)
            if i > 0 && matches!(bytes[i - 1], b'!' | b'<' | b'>') {
                let is_shift_assign =
                    i >= 2 && bytes[i - 1] == bytes[i - 2] && matches!(bytes[i - 1], b'<' | b'>');
                if !is_shift_assign {
                    i += 1;
                    continue;
                }
            }
            return true;
        }
        i += 1;
    }
    false
}

fn result_field(reply: MiResult, key: &str) -> Result<MiValue, String> {
    if reply.class != "done" {
        return Err(error_message(reply));
    }
    reply
        .fields
        .into_iter()
        .find(|f| f.name == key)
        .map(|f| f.value)
        .ok_or_else(|| pinara_core::tr!("engine.debug.gdb_missing_field", key = key))
}

fn tuples(value: MiValue) -> Result<Vec<Vec<MiField>>, String> {
    let values = match value {
        MiValue::ResultList(fields) => fields.into_iter().map(|f| f.value).collect(),
        MiValue::List(values) => values,
        _ => return Err(pinara_core::tr!("engine.debug.gdb_missing_list").into()),
    };
    values
        .into_iter()
        .map(|v| match v {
            MiValue::Tuple(fields) => Ok(fields),
            _ => Err(pinara_core::tr!("engine.debug.gdb_list_item_missing_fields").into()),
        })
        .collect()
}

type RawStackEntry = (
    u32,
    Option<String>,
    Option<String>,
    Option<RawMiSourceFields>,
);

fn parse_raw_stack(reply: MiResult) -> Result<Vec<RawStackEntry>, String> {
    tuples(result_field(reply, "stack")?)?
        .into_iter()
        .map(|fields| {
            Ok((
                field_text(&fields, "level")
                    .and_then(|n| n.parse().ok())
                    .ok_or_else(|| pinara_core::tr!("engine.debug.missing_frame_level"))?,
                field_text(&fields, "func"),
                field_text(&fields, "addr"),
                extract_raw_mi_source_fields(&fields),
            ))
        })
        .collect()
}

fn locals(reply: MiResult) -> Result<Vec<LocalVariable>, String> {
    tuples(result_field(reply, "variables")?)?
        .into_iter()
        .map(|fields| {
            Ok(LocalVariable {
                name: field_text(&fields, "name")
                    .ok_or_else(|| pinara_core::tr!("engine.debug.missing_variable_name"))?,
                type_name: field_text(&fields, "type"),
                value: field_text(&fields, "value"),
                argument: field_text(&fields, "arg").as_deref() == Some("1"),
            })
        })
        .collect()
}

fn all_named_registers(reply: MiResult) -> Result<Vec<(usize, String)>, String> {
    let MiValue::List(names) = result_field(reply, "register-names")? else {
        return Err(pinara_core::tr!("engine.debug.missing_register_names").into());
    };
    let mut result = Vec::new();
    for (number, name) in names.into_iter().enumerate() {
        let MiValue::Const(bytes) = name else {
            return Err(pinara_core::tr!("engine.debug.invalid_register_name_format").into());
        };
        let text = String::from_utf8_lossy(&bytes).trim().to_owned();
        if !text.is_empty() {
            result.push((number, text));
        }
    }
    Ok(result)
}

fn core_registers(reply: MiResult) -> Result<Vec<(usize, String)>, String> {
    let all = all_named_registers(reply)?;
    let result: Vec<(usize, String)> = all
        .into_iter()
        .filter(|(_, name)| {
            matches!(name.as_str(), "sp" | "lr" | "pc" | "xpsr")
                || name
                    .strip_prefix('r')
                    .and_then(|r| r.parse::<u8>().ok())
                    .is_some_and(|r| r <= 15)
        })
        .collect();
    if result.is_empty() {
        return Err(pinara_core::tr!("engine.debug.missing_cortex_m_registers").into());
    }
    Ok(result)
}

fn register_values(
    reply: MiResult,
    names: &[(usize, String)],
) -> Result<Vec<(String, String)>, String> {
    let mut values = std::collections::BTreeMap::new();
    for fields in tuples(result_field(reply, "register-values")?)? {
        let number = field_text(&fields, "number")
            .and_then(|n| n.parse::<usize>().ok())
            .ok_or_else(|| pinara_core::tr!("engine.debug.missing_register_number"))?;
        if let Some(value) = field_text(&fields, "value") {
            values.insert(number, value);
        }
    }
    Ok(names
        .iter()
        .map(|(n, name)| {
            (
                name.clone(),
                values.remove(n).unwrap_or_else(|| {
                    pinara_core::tr!("engine.debug.register_unavailable").into()
                }),
            )
        })
        .collect())
}

/// Strictly parses a standalone integer literal (`0x...`, `0b...`, or decimal digits, allowing `_`),
/// rejecting expressions with trailing operators or tokens (such as `"536870912 + 4"`).
pub(crate) fn parse_strict_integer_literal(raw: &str) -> Option<u64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        let clean: String = hex.chars().filter(|&c| c != '_').collect();
        if clean.is_empty() || !clean.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        u64::from_str_radix(&clean, 16).ok()
    } else if let Some(bin) = s.strip_prefix("0b").or_else(|| s.strip_prefix("0B")) {
        let clean: String = bin.chars().filter(|&c| c != '_').collect();
        if clean.is_empty() || !clean.bytes().all(|b| matches!(b, b'0' | b'1')) {
            return None;
        }
        u64::from_str_radix(&clean, 2).ok()
    } else {
        let clean: String = s.chars().filter(|&c| c != '_').collect();
        if clean.is_empty() || !clean.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        clean.parse::<u64>().ok()
    }
}

/// Parses an integer value emitted by GDB MI (such as `"0x20000000"`, `"536870912"`,
/// or GDB's annotated pointer form `"0x20000000 <g_boot_magic>"`).
pub(crate) fn parse_gdb_integer_output(raw: &str) -> Option<u64> {
    if let Some(exact) = parse_strict_integer_literal(raw) {
        return Some(exact);
    }
    let s = raw.trim();
    let mut parts = s.split_whitespace();
    let first = parts.next()?;
    let second = parts.next()?;
    if second.starts_with('<') || second.starts_with('"') {
        parse_strict_integer_literal(first)
    } else {
        None
    }
}

pub(crate) fn is_c_pointer_type(c_type: &str) -> bool {
    let mut s = c_type.trim().to_ascii_lowercase();
    loop {
        let trimmed = s.trim_end();
        let stripped = trimmed
            .strip_suffix("const")
            .or_else(|| trimmed.strip_suffix("volatile"))
            .or_else(|| trimmed.strip_suffix("restrict"))
            .filter(|r| r.ends_with(|c: char| c.is_ascii_whitespace() || c == '*'));
        if let Some(rest) = stripped {
            s = rest.to_owned();
        } else {
            break;
        }
    }
    let clean = s.trim();
    clean.ends_with('*') || clean.contains("(*")
}

pub(crate) fn is_unreadable_memory_mi_error(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("unable to read memory")
        || lower.contains("cannot access memory")
        || lower.contains("memory read failed")
}

fn decode_hex_bytes(hex: &str) -> Result<Vec<u8>, String> {
    let trimmed = hex.trim();
    if !trimmed.len().is_multiple_of(2) {
        return Err("odd hex byte string length in MI memory block".to_owned());
    }
    let mut bytes = Vec::with_capacity(trimmed.len() / 2);
    let raw = trimmed.as_bytes();
    let mut i = 0;
    while i < raw.len() {
        let pair = std::str::from_utf8(&raw[i..i + 2]).map_err(|e| e.to_string())?;
        let b = u8::from_str_radix(pair, 16).map_err(|e| e.to_string())?;
        bytes.push(b);
        i += 2;
    }
    Ok(bytes)
}

pub(crate) fn parse_memory_page_reply(
    resolved_base_address: u64,
    page_address: u64,
    length: usize,
    reply: MiResult,
) -> Result<MemoryPageData, String> {
    if reply.class != "done" {
        let msg = error_message(reply);
        if is_unreadable_memory_mi_error(&msg) {
            return Ok(MemoryPageData {
                resolved_base_address,
                page_address,
                length,
                segments: Vec::new(),
                unreadable_ranges: vec![(page_address, page_address.saturating_add(length as u64))],
            });
        }
        return Err(msg);
    }
    let mem_val = result_field(reply, "memory")?;
    let mut segments = Vec::new();
    for fields in tuples(mem_val)? {
        let begin = field_text(&fields, "begin").and_then(|s| parse_gdb_integer_output(&s));
        let offset_field = field_text(&fields, "offset").and_then(|s| parse_gdb_integer_output(&s));
        let contents = field_text(&fields, "contents").unwrap_or_default();
        let bytes = decode_hex_bytes(&contents)?;
        if bytes.is_empty() {
            continue;
        }
        let seg_offset = if let Some(off) = offset_field {
            off as usize
        } else if let Some(b) = begin {
            b.saturating_sub(page_address) as usize
        } else {
            0
        };
        if seg_offset < length {
            let max_take = length - seg_offset;
            let clipped = if bytes.len() > max_take {
                bytes[..max_take].to_vec()
            } else {
                bytes
            };
            segments.push(MemorySegment {
                offset: seg_offset,
                bytes: clipped,
            });
        }
    }
    segments.sort_by_key(|s| s.offset);

    let mut covered = vec![false; length];
    for seg in &segments {
        for slot in covered.iter_mut().skip(seg.offset).take(seg.bytes.len()) {
            *slot = true;
        }
    }

    let mut unreadable_ranges = Vec::new();
    let mut idx = 0;
    while idx < length {
        if !covered[idx] {
            let start = idx;
            while idx < length && !covered[idx] {
                idx += 1;
            }
            unreadable_ranges.push((
                page_address.saturating_add(start as u64),
                page_address.saturating_add(idx as u64),
            ));
        } else {
            idx += 1;
        }
    }

    Ok(MemoryPageData {
        resolved_base_address,
        page_address,
        length,
        segments,
        unreadable_ranges,
    })
}

pub(crate) fn source_line(fields: &[MiField]) -> Option<SourceLine> {
    let (fullname, file, line) = extract_raw_mi_source_fields(fields)?;
    resolve_mi_raw_source_pair_sync(
        fullname.as_deref(),
        file.as_deref(),
        line,
        None,
        None,
        &mut Default::default(),
    )
}

fn parse_disassemble_location(target_addr: u32, reply: MiResult) -> Option<FaultSourceResolution> {
    if reply.class != "done" {
        return None;
    }
    let asm_insns = result_field(reply, "asm_insns").ok()?;
    let mut best_enclosing: Option<FaultSourceResolution> = None;
    let mut single_candidate: Option<FaultSourceResolution> = None;
    let mut total_insns = 0usize;

    let mut consider_insn =
        |insn: &[MiField], line_src: &Option<SourceLine>| -> Option<FaultSourceResolution> {
            total_insns += 1;
            let addr = field_text(insn, "address")
                .and_then(|s| parse_gdb_integer_output(&s))
                .map(|v| v as u32);
            let resolved = FaultSourceResolution {
                address: addr.unwrap_or(target_addr),
                function: field_text(insn, "func-name"),
                instruction: field_text(insn, "inst"),
                source: line_src.clone().or_else(|| source_line(insn)),
            };
            if addr.is_none() || addr == Some(target_addr) {
                return Some(resolved);
            }
            if let Some(a) = addr
                && a < target_addr
                && target_addr - a <= 2
                && best_enclosing.as_ref().is_none_or(|prev| a >= prev.address)
            {
                best_enclosing = Some(resolved.clone());
            }
            if total_insns == 1 {
                single_candidate = Some(resolved);
            } else {
                single_candidate = None;
            }
            None
        };

    let mut inspect_tuple = |fields: &[MiField]| -> Option<FaultSourceResolution> {
        let src = source_line(fields);
        if let Some(insns_field) = fields.iter().find(|f| f.name == "line_asm_insn")
            && let Ok(insn_tuples) = tuples_ref(&insns_field.value)
        {
            for insn in &insn_tuples {
                if let Some(exact) = consider_insn(insn, &src) {
                    return Some(exact);
                }
            }
            return None;
        }
        if field_text(fields, "address").is_some() || field_text(fields, "inst").is_some() {
            return consider_insn(fields, &src);
        }
        None
    };

    match asm_insns {
        MiValue::ResultList(items) => {
            for item in items {
                if let MiValue::Tuple(fields) = item.value
                    && let Some(exact) = inspect_tuple(&fields)
                {
                    return Some(exact);
                }
            }
        }
        MiValue::List(values) => {
            for v in values {
                if let MiValue::Tuple(fields) = v
                    && let Some(exact) = inspect_tuple(&fields)
                {
                    return Some(exact);
                }
            }
        }
        _ => return None,
    }

    best_enclosing.or(single_candidate)
}

fn tuples_ref(value: &MiValue) -> Result<Vec<&[MiField]>, ()> {
    match value {
        MiValue::List(list) => list
            .iter()
            .map(|v| match v {
                MiValue::Tuple(f) => Ok(f.as_slice()),
                _ => Err(()),
            })
            .collect(),
        MiValue::ResultList(list) => list
            .iter()
            .map(|f| match &f.value {
                MiValue::Tuple(inner) => Ok(inner.as_slice()),
                _ => Err(()),
            })
            .collect(),
        _ => Err(()),
    }
}

impl Gdb {
    pub(super) fn at_stop(&self, stop: StopId) -> bool {
        self.target == Some(DebugState::Halted)
            && !self.detached
            && self.session_id == stop.session
            && self.exec_sequence == stop.generation
    }

    async fn disable_write_permissions(&mut self) -> Result<(), String> {
        for permission in ["may-write-memory", "may-write-registers"] {
            self.command("-gdb-set", &[permission, "off"], "done")
                .await?;
        }
        Ok(())
    }

    async fn restore_write_permissions(&mut self) -> Result<(), String> {
        for permission in ["may-write-registers", "may-write-memory"] {
            self.command("-gdb-set", &[permission, "on"], "done")
                .await?;
        }
        Ok(())
    }

    async fn stack_frames(&mut self, reply: MiResult) -> Result<Vec<StackFrame>, String> {
        let raw_entries = parse_raw_stack(reply)?;
        let ws = self.workspace_root.clone();
        let cwd = self.working_dir.clone();
        let cache = std::sync::Arc::clone(&self.resolved_mi_paths);
        tokio::task::spawn_blocking(move || {
            let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
            let mut out = Vec::with_capacity(raw_entries.len());
            for (level, function, address, raw_src) in raw_entries {
                let source = raw_src.and_then(|(fullname, file, line)| {
                    resolve_mi_raw_source_pair_sync(
                        fullname.as_deref(),
                        file.as_deref(),
                        line,
                        Some(&ws),
                        Some(&cwd),
                        &mut guard,
                    )
                });
                out.push(StackFrame {
                    level,
                    function,
                    address,
                    source,
                });
            }
            out
        })
        .await
        .map_err(|e| e.to_string())
    }

    pub(super) async fn stop_overview(&mut self, stop: StopId) -> Result<StopOverview, String> {
        // The CLI's selected thread can differ from the one that hit the breakpoint.
        let thread_id = self.stopped_thread.clone();
        let stack_reply = match thread_id.as_deref() {
            Some(thread) => {
                self.request("-stack-list-frames", &["--thread", thread, "0", "63"])
                    .await?
            }
            None => self.request("-stack-list-frames", &["0", "63"]).await?,
        };
        let frames = self.stack_frames(stack_reply).await;
        let registers = if self.at_stop(stop) {
            let names = core_registers(self.request("-data-list-register-names", &[]).await?);
            match names {
                Ok(names) if self.at_stop(stop) => {
                    let ids: Vec<_> = names.iter().map(|(n, _)| n.to_string()).collect();
                    let mut args = vec!["x"];
                    args.extend(ids.iter().map(String::as_str));
                    let reply = self.request("-data-list-register-values", &args).await?;
                    register_values(reply, &names)
                }
                Ok(_) => Err(pinara_core::tr!("engine.debug.stop_expired").into()),
                Err(e) => Err(e),
            }
        } else {
            Err(pinara_core::tr!("engine.debug.stop_expired").into())
        };
        Ok(StopOverview {
            thread_id,
            frames,
            registers,
        })
    }

    pub(super) async fn frame_locals(
        &mut self,
        frame: FrameContext,
    ) -> Result<Result<Vec<LocalVariable>, String>, String> {
        let Some(thread) = self.stopped_thread.clone() else {
            return Ok(Err(
                pinara_core::tr!("engine.debug.stop_missing_thread").into()
            ));
        };
        let reply = self
            .request(
                "-stack-list-variables",
                &[
                    "--thread",
                    &thread,
                    "--frame",
                    &frame.level.to_string(),
                    "--simple-values",
                ],
            )
            .await?;
        Ok(locals(reply))
    }

    pub(super) async fn evaluate(
        &mut self,
        frame: FrameContext,
        expression: &str,
    ) -> Result<Result<String, String>, String> {
        let Some(thread) = self.stopped_thread.clone() else {
            return Ok(Err(
                pinara_core::tr!("engine.debug.stop_missing_thread").into()
            ));
        };
        if let Err(rule_err) = validate_readonly_expression(expression) {
            return Ok(Err(rule_err));
        }
        // Debug macros may expand to assignments even when the submitted text is a name.
        // Scope the GDB write permissions to this query so run control retains its defaults.
        self.disable_write_permissions().await?;
        let result = self
            .evaluate_raw_in_frame(frame, &thread, &format!("({expression})"))
            .await?;
        self.restore_write_permissions().await?;
        Ok(result)
    }

    async fn evaluate_raw_in_frame(
        &mut self,
        frame: FrameContext,
        thread: &str,
        wrapped_expr: &str,
    ) -> Result<Result<String, String>, String> {
        if !self.at_stop(frame.stop) {
            return Ok(Err(pinara_core::tr!("engine.debug.stop_expired").into()));
        }
        let level_str = frame.level.to_string();
        let reply = self
            .request(
                "-data-evaluate-expression",
                &["--thread", thread, "--frame", &level_str, wrapped_expr],
            )
            .await?;
        Ok(match result_field(reply, "value") {
            Ok(MiValue::Const(bytes)) => Ok(crate::platform::decode_process_output_mixed(&bytes)),
            Ok(_) => Err(pinara_core::tr!("engine.debug.eval_result_invalid_format").into()),
            Err(e) => Err(e),
        })
    }

    pub(super) async fn evaluate_watch_batch(
        &mut self,
        frame: FrameContext,
        expressions: &[String],
        mut stop_rx: Option<&mut oneshot::Receiver<StopPolicy>>,
    ) -> Result<
        (
            Vec<(String, Result<WatchEntrySnapshot, String>)>,
            Option<StopPolicy>,
        ),
        String,
    > {
        let Some(thread) = self.stopped_thread.clone() else {
            let err: String = pinara_core::tr!("engine.debug.stop_missing_thread").into();
            return Ok((
                expressions
                    .iter()
                    .map(|e| (e.clone(), Err(err.clone())))
                    .collect(),
                None,
            ));
        };
        self.disable_write_permissions().await?;
        let level_str = frame.level.to_string();
        let mut results = Vec::with_capacity(expressions.len());

        for (idx, expr) in expressions.iter().enumerate() {
            if idx >= MAX_WATCH_EXPRESSIONS {
                results.push((
                    expr.clone(),
                    Err(pinara_core::tr!(
                        "engine.debug.watch_limit_exceeded",
                        max = MAX_WATCH_EXPRESSIONS
                    )),
                ));
                continue;
            }
            if let Some(rx) = stop_rx.as_deref_mut()
                && let Some(policy) = requested_stop(rx)
            {
                self.restore_write_permissions().await?;
                return Ok((results, Some(policy)));
            }
            if let Err(rule_err) = validate_readonly_expression(expr) {
                results.push((expr.clone(), Err(rule_err)));
                continue;
            }
            if !self.at_stop(frame.stop) {
                results.push((
                    expr.clone(),
                    Err(pinara_core::tr!("engine.debug.stop_expired").into()),
                ));
                continue;
            }
            let wrapped = format!("({expr})");
            let reply = self
                .request(
                    "-var-create",
                    &[
                        "--thread", &thread, "--frame", &level_str, "-", "*", &wrapped,
                    ],
                )
                .await?;
            if reply.class == "done" {
                let var_name = field_text(&reply.fields, "name");
                let value = field_text(&reply.fields, "value");
                let type_name = field_text(&reply.fields, "type");
                let num_children = field_text(&reply.fields, "numchild")
                    .and_then(|n| n.parse::<usize>().ok())
                    .unwrap_or(0);
                let has_more = field_text(&reply.fields, "has_more").as_deref() == Some("1");
                if let Some(vname) = var_name {
                    let _ = self.request("-var-delete", &[&vname]).await?;
                }
                results.push((
                    expr.clone(),
                    Ok(WatchEntrySnapshot {
                        expression: expr.clone(),
                        value,
                        type_name,
                        num_children,
                        has_more,
                    }),
                ));
            } else {
                let var_err = error_message(reply);
                match self.evaluate_raw_in_frame(frame, &thread, &wrapped).await? {
                    Ok(val) => results.push((
                        expr.clone(),
                        Ok(WatchEntrySnapshot {
                            expression: expr.clone(),
                            value: Some(val),
                            type_name: None,
                            num_children: 0,
                            has_more: false,
                        }),
                    )),
                    Err(_) => results.push((expr.clone(), Err(var_err))),
                }
            }
        }

        self.restore_write_permissions().await?;
        Ok((results, None))
    }

    pub(super) async fn expand_watch_children(
        &mut self,
        frame: FrameContext,
        expression: &str,
        path: &[WatchChildSegment],
        offset: usize,
        limit: usize,
    ) -> Result<Result<WatchChildPage, String>, String> {
        let Some(thread) = self.stopped_thread.clone() else {
            return Ok(Err(
                pinara_core::tr!("engine.debug.stop_missing_thread").into()
            ));
        };
        if let Err(rule_err) = validate_readonly_expression(expression) {
            return Ok(Err(rule_err));
        }
        let clamped_limit = limit.clamp(1, WATCH_MAX_PAGE_SIZE);
        self.disable_write_permissions().await?;

        let outcome = async {
            if !self.at_stop(frame.stop) {
                return Ok(Err(pinara_core::tr!("engine.debug.stop_expired").into()));
            }
            let level_str = frame.level.to_string();
            let wrapped = format!("({expression})");
            let root_reply = self
                .request(
                    "-var-create",
                    &[
                        "--thread", &thread, "--frame", &level_str, "-", "*", &wrapped,
                    ],
                )
                .await?;
            if root_reply.class != "done" {
                return Ok(Err(error_message(root_reply)));
            }
            let Some(root_var) = field_text(&root_reply.fields, "name") else {
                return Ok(Err(pinara_core::tr!(
                    "engine.debug.gdb_missing_field",
                    key = "name"
                )));
            };

            let mut target_var = root_var.clone();
            let mut target_total =
                field_text(&root_reply.fields, "numchild").and_then(|n| n.parse::<usize>().ok());

            let walk_res: Result<(), String> = async {
                for seg in path {
                    let from_s = seg.index.to_string();
                    let to_s = (seg.index + 1).to_string();
                    let step_reply = self
                        .request(
                            "-var-list-children",
                            &["--simple-values", &target_var, &from_s, &to_s],
                        )
                        .await
                        .map_err(|e| format!("transport:{e}"))?;
                    if step_reply.class != "done" {
                        return Err(error_message(step_reply));
                    }
                    let children_val = step_reply
                        .fields
                        .into_iter()
                        .find(|f| f.name == "children")
                        .map(|f| f.value);
                    let mut matched = None;
                    if let Some(val) = children_val {
                        for child_fields in tuples(val)? {
                            let cname = field_text(&child_fields, "name");
                            let cexp = field_text(&child_fields, "exp").unwrap_or_default();
                            let cnum = field_text(&child_fields, "numchild")
                                .and_then(|n| n.parse::<usize>().ok());
                            if cexp == seg.exp || matched.is_none() {
                                matched = cname.map(|n| (n, cnum));
                            }
                        }
                    }
                    let Some((next_var, next_total)) = matched else {
                        return Err(pinara_core::tr!(
                            "engine.debug.watch_child_not_found",
                            segment = seg.exp.as_str()
                        ));
                    };
                    target_var = next_var;
                    target_total = next_total;
                }
                Ok(())
            }
            .await;

            if let Err(err) = walk_res {
                let _ = self.request("-var-delete", &[&root_var]).await?;
                if let Some(transport_err) = err.strip_prefix("transport:") {
                    return Err(transport_err.to_owned());
                }
                return Ok(Err(err));
            }

            let from_s = offset.to_string();
            let to_s = offset.saturating_add(clamped_limit).to_string();
            let list_reply = self
                .request(
                    "-var-list-children",
                    &["--simple-values", &target_var, &from_s, &to_s],
                )
                .await?;
            let _ = self.request("-var-delete", &[&root_var]).await?;

            if list_reply.class != "done" {
                return Ok(Err(error_message(list_reply)));
            }
            let mi_has_more = field_text(&list_reply.fields, "has_more").as_deref() == Some("1");
            let mut children = Vec::new();
            if let Some(cval) = list_reply
                .fields
                .into_iter()
                .find(|f| f.name == "children")
                .map(|f| f.value)
            {
                for (i, cfields) in tuples(cval)?.into_iter().enumerate() {
                    children.push(WatchChildItem {
                        index: offset + i,
                        exp: field_text(&cfields, "exp")
                            .unwrap_or_else(|| (offset + i).to_string()),
                        value: field_text(&cfields, "value"),
                        type_name: field_text(&cfields, "type"),
                        num_children: field_text(&cfields, "numchild")
                            .and_then(|n| n.parse::<usize>().ok())
                            .unwrap_or(0),
                    });
                }
            }
            let has_more = mi_has_more
                || target_total.is_some_and(|tot| offset.saturating_add(children.len()) < tot);
            Ok(Ok(WatchChildPage {
                offset,
                limit: clamped_limit,
                total_children: target_total,
                has_more,
                children,
            }))
        }
        .await;

        self.restore_write_permissions().await?;
        outcome
    }

    pub(super) async fn read_memory_page(
        &mut self,
        frame: FrameContext,
        address_expr: &str,
        page_offset: i64,
        length: usize,
    ) -> Result<Result<MemoryPageData, String>, String> {
        let clamped_len = length.clamp(MEMORY_MIN_PAGE_SIZE, MEMORY_MAX_PAGE_SIZE);
        let trimmed = address_expr.trim();
        if trimmed.is_empty() {
            return Ok(Err(pinara_core::tr!(
                "engine.debug.memory_invalid_address",
                expr = trimmed
            )));
        }

        let resolved_base = if let Some(lit) = parse_strict_integer_literal(trimmed) {
            lit
        } else {
            let Some(thread) = self.stopped_thread.clone() else {
                return Ok(Err(
                    pinara_core::tr!("engine.debug.stop_missing_thread").into()
                ));
            };
            if let Err(rule_err) = validate_readonly_expression(trimmed) {
                return Ok(Err(rule_err));
            }
            self.disable_write_permissions().await?;
            let eval_outcome: Result<Result<u64, Option<String>>, String> = async {
                let level_str = frame.level.to_string();
                let wrapped = format!("({trimmed})");
                let var_reply = self
                    .request(
                        "-var-create",
                        &[
                            "--thread", &thread, "--frame", &level_str, "-", "*", &wrapped,
                        ],
                    )
                    .await?;
                let mut var_type = None;
                let mut last_reason = None;
                if var_reply.class == "done" {
                    var_type = field_text(&var_reply.fields, "type");
                    if let Some(vname) = field_text(&var_reply.fields, "name") {
                        let _ = self.request("-var-delete", &[&vname]).await?;
                    }
                } else {
                    last_reason = Some(error_message(var_reply));
                }

                let prefer_value = trimmed.starts_with('&')
                    || trimmed.starts_with('$')
                    || var_type.as_deref().is_some_and(is_c_pointer_type);

                if prefer_value {
                    match self
                        .evaluate_raw_in_frame(
                            frame,
                            &thread,
                            &format!("(unsigned long long)({trimmed})"),
                        )
                        .await?
                    {
                        Ok(val) => match parse_gdb_integer_output(&val) {
                            Some(addr) => Ok(Ok(addr)),
                            None => Ok(Err(Some(val))),
                        },
                        Err(err) => Ok(Err(Some(err))),
                    }
                } else {
                    match self
                        .evaluate_raw_in_frame(
                            frame,
                            &thread,
                            &format!("(unsigned long long)&({trimmed})"),
                        )
                        .await?
                    {
                        Ok(val) => match parse_gdb_integer_output(&val) {
                            Some(addr) => Ok(Ok(addr)),
                            None => Ok(Err(Some(val))),
                        },
                        Err(addr_err) => {
                            let lower = addr_err.to_ascii_lowercase();
                            let non_addressable_object = lower.contains("in register")
                                || lower.contains("optimized out")
                                || lower.contains("no symbol");
                            if non_addressable_object {
                                Ok(Err(Some(addr_err)))
                            } else {
                                match self
                                    .evaluate_raw_in_frame(
                                        frame,
                                        &thread,
                                        &format!("(unsigned long long)({trimmed})"),
                                    )
                                    .await?
                                {
                                    Ok(val) => match parse_gdb_integer_output(&val) {
                                        Some(addr) => Ok(Ok(addr)),
                                        None => Ok(Err(Some(val))),
                                    },
                                    Err(val_err) => Ok(Err(Some(last_reason.unwrap_or(val_err)))),
                                }
                            }
                        }
                    }
                }
            }
            .await;
            self.restore_write_permissions().await?;
            match eval_outcome? {
                Ok(addr) => addr,
                Err(Some(reason)) if !reason.trim().is_empty() => {
                    return Ok(Err(pinara_core::tr!(
                        "engine.debug.memory_invalid_address_with_reason",
                        expr = trimmed,
                        reason = reason.trim()
                    )));
                }
                Err(_) => {
                    return Ok(Err(pinara_core::tr!(
                        "engine.debug.memory_invalid_address",
                        expr = trimmed
                    )));
                }
            }
        };

        if !self.at_stop(frame.stop) {
            return Ok(Err(pinara_core::tr!("engine.debug.stop_expired").into()));
        }
        let page_address = if page_offset >= 0 {
            resolved_base.saturating_add(page_offset as u64)
        } else {
            resolved_base.saturating_sub(page_offset.unsigned_abs())
        };
        let addr_arg = format!("0x{page_address:x}");
        let len_arg = clamped_len.to_string();
        let reply = self
            .request("-data-read-memory-bytes", &[&addr_arg, &len_arg])
            .await?;
        Ok(parse_memory_page_reply(
            resolved_base,
            page_address,
            clamped_len,
            reply,
        ))
    }

    pub(super) async fn read_svd_registers(
        &mut self,
        stop: StopId,
        specs: &[SvdRegisterReadSpec],
        mut stop_rx: Option<&mut oneshot::Receiver<StopPolicy>>,
    ) -> Result<(Vec<(String, Result<u64, String>)>, Option<StopPolicy>), String> {
        if specs.len() > MAX_SVD_PERIPHERAL_REGISTERS {
            let err = pinara_core::tr!(
                "engine.debug.svd_register_batch_limit_exceeded",
                max = MAX_SVD_PERIPHERAL_REGISTERS
            );
            let rejected = specs
                .iter()
                .take(1)
                .map(|spec| (spec.name.clone(), Err(err.clone())))
                .collect();
            return Ok((rejected, None));
        }

        let mut results = Vec::with_capacity(specs.len());
        for spec in specs {
            if let Some(rx) = stop_rx.as_deref_mut()
                && let Some(policy) = requested_stop(rx)
            {
                return Ok((results, Some(policy)));
            }
            if !self.at_stop(stop) {
                break;
            }
            // Engine-level defense-in-depth for Red Line #7:
            // Never read a side-effect or write-only register unless explicitly confirmed by user click.
            if spec.has_side_effect_or_write_only && !spec.explicit_user_confirm {
                results.push((
                    spec.name.clone(),
                    Err(pinara_core::tr!(
                        "engine.debug.svd_side_effect_blocked",
                        name = spec.name.as_str()
                    )),
                ));
                continue;
            }
            let byte_width = match spec.size_bits {
                0..=8 => 1usize,
                9..=16 => 2usize,
                17..=32 => 4usize,
                _ => 8usize,
            };
            let addr_arg = format!("0x{:08x}", spec.address);
            let len_arg = byte_width.to_string();
            let reply = self
                .request("-data-read-memory-bytes", &[&addr_arg, &len_arg])
                .await?;
            let val = match parse_memory_page_reply(spec.address, spec.address, byte_width, reply) {
                Ok(page) if page.unreadable_ranges.is_empty() => {
                    let mut acc = 0u64;
                    for i in 0..byte_width {
                        if let Some(b) = page.byte_at(i) {
                            acc |= u64::from(b) << (i * 8);
                        }
                    }
                    Ok(acc)
                }
                Ok(_) => Err(pinara_core::tr!(
                    "engine.debug.memory_unreadable_range",
                    start = spec.address,
                    end = spec.address + byte_width as u64
                )),
                Err(e) => Err(e),
            };
            results.push((spec.name.clone(), val));
        }
        Ok((results, None))
    }

    async fn read_u32_le(&mut self, stop: StopId, address: u64) -> Result<Option<u32>, String> {
        if !self.at_stop(stop) {
            return Ok(None);
        }
        let addr_arg = format!("0x{address:08x}");
        let reply = self
            .request("-data-read-memory-bytes", &[&addr_arg, "4"])
            .await?;
        let Ok(page) = parse_memory_page_reply(address, address, 4, reply) else {
            return Ok(None);
        };
        Ok(page.word32_le_at(0))
    }

    pub(super) async fn inspect_fault(
        &mut self,
        stop: StopId,
    ) -> Result<Result<FaultInspectionSnapshot, String>, String> {
        if !self.at_stop(stop) {
            return Ok(Err(pinara_core::tr!("engine.debug.stop_expired").into()));
        }

        let all_regs = all_named_registers(self.request("-data-list-register-names", &[]).await?);
        let reg_map = match all_regs {
            Ok(names) => {
                let wanted: Vec<(usize, String)> = names
                    .into_iter()
                    .filter(|(_, n)| {
                        matches!(
                            n.to_ascii_lowercase().as_str(),
                            "xpsr" | "lr" | "sp" | "msp" | "psp" | "pc"
                        )
                    })
                    .collect();
                if wanted.is_empty() {
                    std::collections::BTreeMap::new()
                } else {
                    let ids: Vec<String> = wanted.iter().map(|(n, _)| n.to_string()).collect();
                    let mut args = vec!["x"];
                    args.extend(ids.iter().map(String::as_str));
                    let reply = self.request("-data-list-register-values", &args).await?;
                    register_values(reply, &wanted)
                        .unwrap_or_default()
                        .into_iter()
                        .filter_map(|(k, v)| {
                            parse_gdb_integer_output(&v)
                                .map(|num| (k.to_ascii_lowercase(), num as u32))
                        })
                        .collect()
                }
            }
            Err(e) => return Ok(Err(e)),
        };

        // Check top stack frames in case a non-naked C Fault_Handler pushed registers before breaking.
        let stack_reply = self.request("-stack-list-frames", &["0", "5"]).await?;
        let unwound_frames = self.stack_frames(stack_reply).await.ok();
        let mut lr = reg_map.get("lr").copied();
        let mut msp = reg_map.get("msp").copied();
        let sp = reg_map.get("sp").copied();
        let psp = reg_map.get("psp").copied();
        let xpsr = reg_map.get("xpsr").copied();

        let mut unwound_caller_frame: Option<StackFrame> = None;
        if let Some(frames) = &unwound_frames
            && let Some(sig_pos) = frames
                .iter()
                .position(|f| f.function.as_deref() == Some("<signal handler called>"))
        {
            unwound_caller_frame = frames.get(sig_pos + 1).cloned();
            if let Some(sig_addr) = frames[sig_pos]
                .address
                .as_deref()
                .and_then(parse_gdb_integer_output)
                && pinara_core::ExcReturnInfo::parse(sig_addr as u32).is_some()
            {
                lr = Some(sig_addr as u32);
            }
            if let Some(thread) = self.stopped_thread.clone()
                && let Some(caller) = &unwound_caller_frame
            {
                // If EXC_RETURN used MSP and handler prologue pushed words, caller frame's `$sp - 32`
                // or `--frame sig_pos` `$sp` recovers the pre-prologue exception frame pointer.
                if lr
                    .and_then(pinara_core::ExcReturnInfo::parse)
                    .is_some_and(|e| !e.uses_psp)
                    && let Ok(Ok(val)) = self
                        .evaluate_raw_in_frame(
                            FrameContext {
                                stop,
                                level: sig_pos as u32,
                            },
                            &thread,
                            "(unsigned long long)$sp",
                        )
                        .await
                    && let Some(sig_sp) = parse_gdb_integer_output(&val)
                {
                    let _ = caller;
                    msp = Some(sig_sp as u32);
                }
            }
        }

        let icsr = self.read_u32_le(stop, SCB_ICSR_ADDR).await?;
        let shcsr = self.read_u32_le(stop, SCB_SHCSR_ADDR).await?;
        let cfsr = self.read_u32_le(stop, SCB_CFSR_ADDR).await?;
        let hfsr = self.read_u32_le(stop, SCB_HFSR_ADDR).await?;
        let mmfar = self.read_u32_le(stop, SCB_MMFAR_ADDR).await?;
        let bfar = self.read_u32_le(stop, SCB_BFAR_ADDR).await?;

        let active_vec = icsr
            .map(|v| v & 0x1FF)
            .filter(|&v| v != 0)
            .or_else(|| xpsr.map(|v| v & 0x1FF).filter(|&v| v != 0));
        let confirmed_thread_mode = (icsr.is_some() || xpsr.is_some()) && active_vec.is_none();

        let (selected_stack, stacked_words) = if confirmed_thread_mode {
            (
                None,
                Err(pinara_core::tr!("core.fault.err_no_exception_frame").into()),
            )
        } else {
            match select_exception_stack_pointer(lr, sp, msp, psp) {
                Ok((kind, frame_sp, _)) => {
                    let addr_arg = format!("0x{frame_sp:08x}");
                    let reply = self
                        .request("-data-read-memory-bytes", &[&addr_arg, "32"])
                        .await?;
                    let words_res = match parse_memory_page_reply(
                        u64::from(frame_sp),
                        u64::from(frame_sp),
                        32,
                        reply,
                    ) {
                        Ok(page) if page.unreadable_ranges.is_empty() => {
                            let mut words = [0u32; 8];
                            for (i, slot) in words.iter_mut().enumerate() {
                                *slot = page.word32_le_at(i * 4).unwrap_or(0);
                            }
                            Ok(words)
                        }
                        Ok(_) => Err(pinara_core::tr!(
                            "engine.debug.fault_stack_read_failed",
                            sp = frame_sp,
                            err = "unmapped SRAM"
                        )),
                        Err(err) => Err(pinara_core::tr!(
                            "engine.debug.fault_stack_read_failed",
                            sp = frame_sp,
                            err = err
                        )),
                    };
                    (Some((kind, frame_sp)), words_res)
                }
                Err(err) => (None, Err(err)),
            }
        };

        let report = decode_cortex_m_fault(&FaultRawInputs {
            xpsr,
            lr,
            sp,
            msp,
            psp,
            icsr,
            shcsr,
            cfsr,
            hfsr,
            mmfar,
            bfar,
            selected_stack,
            stacked_words,
        });

        let mut pc_location = None;
        let mut lr_location = None;
        if let Ok(frame) = &report.stacked_frame
            && self.at_stop(stop)
        {
            let pc_addr = frame.pc_instruction_addr();
            pc_location = self.resolve_code_address(stop, pc_addr).await?;
            if let Some(caller) = unwound_caller_frame {
                match &mut pc_location {
                    Some(loc) => {
                        if loc.source.is_none() {
                            loc.source = caller.source;
                        }
                        if loc.function.is_none() {
                            loc.function = caller.function;
                        }
                    }
                    None => {
                        pc_location = Some(FaultSourceResolution {
                            address: pc_addr,
                            function: caller.function,
                            instruction: None,
                            source: caller.source,
                        });
                    }
                }
            }
            if let Some(lr_addr) = frame.lr_call_site_addr()
                && self.at_stop(stop)
            {
                lr_location = self.resolve_code_address(stop, lr_addr).await?;
            }
        }

        Ok(Ok(FaultInspectionSnapshot {
            report,
            pc_location,
            lr_location,
        }))
    }

    async fn resolve_code_address(
        &mut self,
        stop: StopId,
        addr: u32,
    ) -> Result<Option<FaultSourceResolution>, String> {
        if !self.at_stop(stop) || addr == 0 {
            return Ok(None);
        }
        let start = format!("0x{addr:08x}");
        let end = format!("0x{:08x}", addr.saturating_add(4));
        let reply = self
            .request("-data-disassemble", &["-s", &start, "-e", &end, "--", "1"])
            .await?;
        if let Some(found) = parse_disassemble_location(addr, reply) {
            return Ok(Some(found));
        }

        // GDB 15/16 `-data-disassemble -- 1` returns `asm_insns=[]` when `[start, end)` falls in
        // the middle of a multi-instruction C statement whose `.debug_line` entry started earlier,
        // or when `addr` is `(lr & !1) - 2` pointing to the second halfword of a 32-bit Thumb-2 `bl`.
        if !self.at_stop(stop) {
            return Ok(None);
        }
        let wide_start = format!("0x{:08x}", addr.saturating_sub(64));
        let wide_end = format!("0x{:08x}", addr.saturating_add(8));
        let wide_reply = self
            .request(
                "-data-disassemble",
                &["-s", &wide_start, "-e", &wide_end, "--", "1"],
            )
            .await?;
        if let Some(found) = parse_disassemble_location(addr, wide_reply) {
            return Ok(Some(found));
        }

        // Fallback to pure instruction disassembly (`-- 0`) for assembly handlers without `.debug_line`.
        if !self.at_stop(stop) {
            return Ok(None);
        }
        let raw_start = format!("0x{:08x}", addr.saturating_sub(2));
        let raw_reply = self
            .request(
                "-data-disassemble",
                &["-s", &raw_start, "-e", &end, "--", "0"],
            )
            .await?;
        Ok(parse_disassemble_location(addr, raw_reply))
    }
}
