use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Value, json};

use crate::lsp_features::parse_lsp_range;
use crate::{FilePathKey, LspError, LspPosition, LspRange, file_uri_to_path};

use super::CallDirection;

/// Keep the exact item, including arbitrary data, tags and server extensions, for expansion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallItem {
    pub name: String,
    pub kind: u32,
    pub detail: Option<String>,
    pub path: PathBuf,
    /// Full symbol extent when supplied. Index-only neighbors may have just the name.
    pub range: LspRange,
    pub selection: LspRange,
    raw: Value,
}

impl CallItem {
    pub fn params(&self) -> Value {
        json!({"item": self.raw})
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallNeighbor {
    pub item: Arc<CallItem>,
    pub sites: Vec<LspRange>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FunctionPosition {
    pub position: LspPosition,
    pub range: LspRange,
    pub signature: Option<String>,
}

fn invalid(field: &str) -> LspError {
    LspError::InvalidMessage {
        message: format!("CallHierarchyItem.{field}"),
    }
}

fn entries(value: &Value) -> Result<&[Value], LspError> {
    match value {
        Value::Null => Ok(&[]),
        Value::Array(items) => Ok(items),
        _ => Err(invalid("result[]")),
    }
}

fn checked_range(value: &Value) -> Result<LspRange, LspError> {
    // LSP uinteger values are limited to 31 bits, including zero-based columns.
    parse_lsp_range(value)
        .filter(|r| {
            r.start <= r.end
                && r.end.line <= i32::MAX as u32
                && r.start.character.max(r.end.character) <= i32::MAX as u32
        })
        .ok_or_else(|| invalid("range"))
}

fn parse_item(raw: &Value) -> Result<Arc<CallItem>, LspError> {
    let path = raw["uri"]
        .as_str()
        .and_then(file_uri_to_path)
        .filter(|p| {
            super::is_local_graph_path(p) && !p.as_os_str().to_string_lossy().contains('\0')
        })
        .ok_or_else(|| invalid("uri"))?;
    let selection = checked_range(&raw["selectionRange"])?;
    let range = checked_range(&raw["range"])?;
    if selection.start < range.start || selection.end > range.end {
        return Err(invalid("selectionRange"));
    }
    Ok(Arc::new(CallItem {
        name: raw["name"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| invalid("name"))?
            .to_owned(),
        kind: raw["kind"]
            .as_u64()
            .and_then(|kind| u32::try_from(kind).ok())
            .ok_or_else(|| invalid("kind"))?,
        detail: raw["detail"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        path: crate::normalize_lexical_path(&path),
        range,
        selection,
        raw: raw.clone(),
    }))
}

pub fn parse_call_items(value: &Value) -> Result<Vec<Arc<CallItem>>, LspError> {
    entries(value)?.iter().map(parse_item).collect()
}

pub fn parse_call_neighbors(
    value: &Value,
    direction: CallDirection,
) -> Result<Vec<CallNeighbor>, LspError> {
    let field = match direction {
        CallDirection::Incoming => "from",
        CallDirection::Outgoing => "to",
    };
    entries(value)?
        .iter()
        .map(|call| {
            let item = parse_item(&call[field])?;
            let sites = call["fromRanges"]
                .as_array()
                .ok_or_else(|| invalid("fromRanges"))?
                .iter()
                .map(checked_range)
                .collect::<Result<_, _>>()?;
            Ok(CallNeighbor { item, sites })
        })
        .collect()
}

/// Only use documentSymbol for seeds. No edges are inferred from names, nesting or references.
pub fn parse_function_positions(
    value: &Value,
    path: &Path,
) -> Result<Vec<FunctionPosition>, LspError> {
    let mut pending = entries(value)?.iter().rev().collect::<Vec<_>>();
    let mut positions = Vec::new();
    while let Some(symbol) = pending.pop() {
        pending.extend(entries(&symbol["children"])?.iter().rev());
        if !matches!(symbol["kind"].as_u64(), Some(6 | 9 | 12 | 25)) {
            continue;
        }
        // clangd SymbolTag::Declaration (18) without Definition (19) is a prototype.
        if let Some(tags) = symbol["tags"].as_array()
            && tags.contains(&Value::from(18))
            && !tags.contains(&Value::from(19))
        {
            continue;
        }
        let selection = if let Some(location) = symbol.get("location") {
            let file = location["uri"]
                .as_str()
                .and_then(file_uri_to_path)
                .ok_or_else(|| invalid("location.uri"))?;
            if FilePathKey::from_path(&file) != FilePathKey::from_path(path) {
                continue;
            }
            &location["range"]
        } else {
            &symbol["selectionRange"]
        };
        let selection = checked_range(selection)?;
        let range = symbol
            .get("range")
            .map(checked_range)
            .transpose()?
            .unwrap_or(selection);
        if selection.start < range.start || selection.end > range.end {
            return Err(invalid("selectionRange"));
        }
        positions.push(FunctionPosition {
            position: selection.start,
            range,
            signature: symbol["detail"].as_str().map(str::to_owned),
        });
    }
    Ok(positions)
}
