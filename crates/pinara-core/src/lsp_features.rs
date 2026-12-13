use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::build::BuildTargetIdentity;
use crate::diagnostics::{
    BuildDiagnostic, ColumnUnit, DiagnosticPhase, DiagnosticSeverity, DiagnosticSource,
    RelatedDiagnosticLocation,
};
use crate::keil::DerivedDatabaseOrigin;
use crate::lsp::{
    ClangdLaunchConfig, LspError, LspPositionEncoding, file_uri_to_path, validate_query_driver_path,
};
use crate::lsp_position::{LineIndex, LspPosition, LspRange};
use crate::project::{CmakeCompileCommandsStatus, CmakeFileApiSnapshot, WorkspaceTrustState};
use crate::workspace::{FilePathKey, strip_windows_verbatim_prefix};

/// Negotiated feature capabilities extracted from LSP `initialize` result.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct LspServerFeatureCapabilities {
    pub completion_supported: bool,
    pub completion_trigger_characters: Vec<String>,
    pub hover_supported: bool,
    pub definition_supported: bool,
    pub references_supported: bool,
    #[serde(default)]
    pub document_symbols_supported: bool,
    #[serde(default)]
    pub call_hierarchy_supported: bool,
    /// A server may advertise call hierarchy but reject one direction with MethodNotFound.
    #[serde(default)]
    pub incoming_calls_supported: bool,
    #[serde(default)]
    pub outgoing_calls_supported: bool,
    /// clangd's range-based textDocument/ast extension.
    #[serde(default)]
    pub ast_supported: bool,
}

/// Extracts the language features used by the workbench from `initialize.capabilities`.
pub fn parse_server_feature_capabilities(capabilities: &Value) -> LspServerFeatureCapabilities {
    let mut out = LspServerFeatureCapabilities::default();

    if let Some(comp) = capabilities.get("completionProvider") {
        if comp.is_object() || comp.as_bool() == Some(true) {
            out.completion_supported = true;
        }
        if let Some(chars) = comp.get("triggerCharacters").and_then(Value::as_array) {
            for ch in chars {
                if let Some(s) = ch.as_str()
                    && !s.is_empty()
                {
                    out.completion_trigger_characters.push(s.to_string());
                }
            }
        }
    }

    let supported = |key: &str| {
        capabilities
            .get(key)
            .is_some_and(|v| v.is_object() || v.as_bool() == Some(true))
    };
    out.hover_supported = supported("hoverProvider");
    out.definition_supported = supported("definitionProvider");
    out.references_supported = supported("referencesProvider");
    out.document_symbols_supported = supported("documentSymbolProvider");
    out.call_hierarchy_supported = supported("callHierarchyProvider");
    out.incoming_calls_supported = out.call_hierarchy_supported;
    out.outgoing_calls_supported = out.call_hierarchy_supported;
    out.ast_supported = capabilities["astProvider"].as_bool() == Some(true);

    out
}

/// LSP 3.17 `CompletionTriggerKind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LspCompletionTriggerKind {
    Invoked = 1,
    TriggerCharacter = 2,
    TriggerForIncompleteCompletions = 3,
}

/// Builds `textDocument/completion` request params.
pub fn build_completion_params(
    uri: &str,
    position: LspPosition,
    trigger_kind: LspCompletionTriggerKind,
    trigger_character: Option<&str>,
) -> Value {
    let mut context = serde_json::Map::new();
    context.insert(
        "triggerKind".to_string(),
        Value::Number((trigger_kind as u64).into()),
    );
    if trigger_kind == LspCompletionTriggerKind::TriggerCharacter
        && let Some(ch) = trigger_character.filter(|s| !s.is_empty())
    {
        context.insert(
            "triggerCharacter".to_string(),
            Value::String(ch.to_string()),
        );
    }

    serde_json::json!({
        "textDocument": { "uri": uri },
        "position": {
            "line": position.line,
            "character": position.character,
        },
        "context": Value::Object(context),
    })
}

/// Builds `textDocument/hover` request params.
pub fn build_hover_params(uri: &str, position: LspPosition) -> Value {
    serde_json::json!({
        "textDocument": { "uri": uri },
        "position": {
            "line": position.line,
            "character": position.character,
        },
    })
}

/// Builds `textDocument/definition` request params.
pub fn build_definition_params(uri: &str, position: LspPosition) -> Value {
    serde_json::json!({
        "textDocument": { "uri": uri },
        "position": {
            "line": position.line,
            "character": position.character,
        },
    })
}

/// Builds `textDocument/references` request params.
pub fn build_references_params(
    uri: &str,
    position: LspPosition,
    include_declaration: bool,
) -> Value {
    serde_json::json!({
        "textDocument": { "uri": uri },
        "position": {
            "line": position.line,
            "character": position.character,
        },
        "context": {
            "includeDeclaration": include_declaration,
        },
    })
}

/// LSP `TextEdit` using server-negotiated `LspPositionEncoding` coordinates.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LspTextEdit {
    pub range: LspRange,
    pub new_text: String,
}

/// LSP `CompletionItem.textEdit` (`TextEdit | InsertReplaceEdit`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum LspCompletionTextEdit {
    Edit(LspTextEdit),
    InsertAndReplace {
        new_text: String,
        insert: LspRange,
        replace: LspRange,
    },
}

/// Domain representation of an LSP `CompletionItem`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LspCompletionItem {
    pub label: String,
    pub kind: Option<u32>,
    pub detail: Option<String>,
    pub documentation: Option<String>,
    pub deprecated: bool,
    pub preselect: bool,
    pub sort_text: Option<String>,
    pub filter_text: Option<String>,
    pub insert_text: Option<String>,
    pub text_edit: Option<LspCompletionTextEdit>,
    pub additional_text_edits: Vec<LspTextEdit>,
}

/// Domain representation of `CompletionItem[] | CompletionList | null`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LspCompletionList {
    pub is_incomplete: bool,
    pub items: Vec<LspCompletionItem>,
}

/// Strips LSP snippet placeholders (`$0`, `$1`, `${1:default}`, `${1|a,b|}`) into clean plain text
/// so editors without snippet tabstop expansion never insert raw `$1` tokens into C/C++ source.
pub fn strip_lsp_snippet_placeholders(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0;

    while i < bytes.len() {
        match bytes[i] {
            b'\\' if i + 1 < bytes.len() => {
                let next = bytes[i + 1];
                if matches!(next, b'$' | b'}' | b'\\' | b',' | b'|') {
                    out.push(next as char);
                    i += 2;
                } else {
                    out.push('\\');
                    i += 1;
                }
            }
            b'$' if i + 1 < bytes.len() => {
                if bytes[i + 1].is_ascii_digit() {
                    i += 2;
                    while i < bytes.len() && bytes[i].is_ascii_digit() {
                        i += 1;
                    }
                } else if bytes[i + 1] == b'{' {
                    if let Some((expanded, end_idx)) = parse_snippet_braced(&raw[i..]) {
                        out.push_str(&expanded);
                        i += end_idx;
                    } else {
                        out.push('$');
                        i += 1;
                    }
                } else {
                    out.push('$');
                    i += 1;
                }
            }
            _ => {
                let ch = raw[i..].chars().next().expect("valid utf8 boundary");
                out.push(ch);
                i += ch.len_utf8();
            }
        }
    }

    out
}

fn parse_snippet_braced(slice: &str) -> Option<(String, usize)> {
    // Expects slice starting with "${"
    let bytes = slice.as_bytes();
    if bytes.len() < 3 || bytes[0] != b'$' || bytes[1] != b'{' {
        return None;
    }

    let mut depth = 1usize;
    let mut i = 2usize;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' if i + 1 < bytes.len() => {
                i += 2;
            }
            b'$' if i + 1 < bytes.len() && bytes[i + 1] == b'{' => {
                depth += 1;
                i += 2;
            }
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    let inner = &slice[2..i];
                    let expanded = expand_snippet_inner(inner);
                    return Some((expanded, i + 1));
                }
                i += 1;
            }
            _ => {
                let ch = slice[i..].chars().next()?;
                i += ch.len_utf8();
            }
        }
    }
    None
}

fn expand_snippet_inner(inner: &str) -> String {
    // Skip leading tabstop digits (`1`, `0`, ...)
    let digit_end = inner.bytes().take_while(|b| b.is_ascii_digit()).count();
    let rest = &inner[digit_end..];
    if let Some(default_val) = rest.strip_prefix(':') {
        return strip_lsp_snippet_placeholders(default_val);
    }
    if let Some(choices) = rest.strip_prefix('|').and_then(|s| s.strip_suffix('|')) {
        return choices.split(',').next().unwrap_or("").to_string();
    }
    String::new()
}

/// Parses an LSP `textDocument/completion` JSON-RPC result.
pub fn parse_completion_response(value: &Value) -> Result<LspCompletionList, LspError> {
    if value.is_null() {
        return Ok(LspCompletionList::default());
    }

    if let Some(arr) = value.as_array() {
        let mut items = Vec::with_capacity(arr.len());
        for entry in arr {
            if let Some(item) = parse_completion_item(entry) {
                items.push(item);
            }
        }
        return Ok(LspCompletionList {
            is_incomplete: false,
            items,
        });
    }

    if let Some(obj) = value.as_object() {
        let is_incomplete = obj
            .get("isIncomplete")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let arr =
            obj.get("items")
                .and_then(Value::as_array)
                .ok_or_else(|| LspError::InvalidMessage {
                    message: crate::tr!("core.lsp.resp_completion_missing_items").to_string(),
                })?;
        let mut items = Vec::with_capacity(arr.len());
        for entry in arr {
            if let Some(item) = parse_completion_item(entry) {
                items.push(item);
            }
        }
        return Ok(LspCompletionList {
            is_incomplete,
            items,
        });
    }

    Err(LspError::InvalidMessage {
        message: crate::tr!("core.lsp.resp_completion_invalid_type").to_string(),
    })
}

fn parse_completion_item(value: &Value) -> Option<LspCompletionItem> {
    let obj = value.as_object()?;
    let label = obj.get("label")?.as_str()?.to_string();
    let is_snippet = obj.get("insertTextFormat").and_then(Value::as_u64) == Some(2);

    let clean_text = |raw: &str| {
        if is_snippet {
            strip_lsp_snippet_placeholders(raw)
        } else {
            raw.to_string()
        }
    };

    let kind = obj.get("kind").and_then(Value::as_u64).map(|k| k as u32);
    let detail = obj
        .get("detail")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let documentation = obj.get("documentation").and_then(parse_documentation_value);

    let mut deprecated = obj
        .get("deprecated")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !deprecated && let Some(tags) = obj.get("tags").and_then(Value::as_array) {
        deprecated = tags.iter().any(|t| t.as_u64() == Some(1));
    }

    let preselect = obj
        .get("preselect")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let sort_text = obj
        .get("sortText")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let filter_text = obj
        .get("filterText")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let insert_text = obj
        .get("insertText")
        .and_then(Value::as_str)
        .map(&clean_text);

    let text_edit = obj.get("textEdit").and_then(|te| {
        let te_obj = te.as_object()?;
        let new_text = clean_text(te_obj.get("newText")?.as_str()?);
        if let Some(range) = te_obj.get("range").and_then(parse_lsp_range) {
            Some(LspCompletionTextEdit::Edit(LspTextEdit { range, new_text }))
        } else {
            let insert = parse_lsp_range(te_obj.get("insert")?)?;
            let replace = parse_lsp_range(te_obj.get("replace")?)?;
            Some(LspCompletionTextEdit::InsertAndReplace {
                new_text,
                insert,
                replace,
            })
        }
    });

    let additional_text_edits = obj
        .get("additionalTextEdits")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|e| {
                    let e_obj = e.as_object()?;
                    let range = parse_lsp_range(e_obj.get("range")?)?;
                    let new_text = e_obj.get("newText")?.as_str()?.to_string();
                    Some(LspTextEdit { range, new_text })
                })
                .collect()
        })
        .unwrap_or_default();

    Some(LspCompletionItem {
        label,
        kind,
        detail,
        documentation,
        deprecated,
        preselect,
        sort_text,
        filter_text,
        insert_text,
        text_edit,
        additional_text_edits,
    })
}

fn parse_documentation_value(value: &Value) -> Option<String> {
    if let Some(s) = value.as_str() {
        return (!s.trim().is_empty()).then(|| s.to_string());
    }
    if let Some(obj) = value.as_object() {
        let text = obj.get("value").and_then(Value::as_str)?;
        return (!text.trim().is_empty()).then(|| text.to_string());
    }
    None
}

/// Domain representation of an LSP `Hover` response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LspHover {
    pub contents_markdown: String,
    pub range: Option<LspRange>,
}

/// Parses an LSP `textDocument/hover` JSON-RPC result.
pub fn parse_hover_response(value: &Value) -> Result<Option<LspHover>, LspError> {
    if value.is_null() {
        return Ok(None);
    }
    let obj = value.as_object().ok_or_else(|| LspError::InvalidMessage {
        message: crate::tr!("core.lsp.resp_hover_invalid_type").to_string(),
    })?;
    let Some(contents_val) = obj.get("contents") else {
        return Ok(None);
    };
    let contents_markdown = parse_hover_contents(contents_val);
    if contents_markdown.trim().is_empty() {
        return Ok(None);
    }
    let range = obj.get("range").and_then(parse_lsp_range);
    Ok(Some(LspHover {
        contents_markdown,
        range,
    }))
}

fn parse_hover_contents(value: &Value) -> String {
    if let Some(s) = value.as_str() {
        return s.to_string();
    }
    if let Some(arr) = value.as_array() {
        let parts: Vec<String> = arr
            .iter()
            .map(parse_hover_contents)
            .filter(|s| !s.trim().is_empty())
            .collect();
        return parts.join("\n\n---\n\n");
    }
    if let Some(obj) = value.as_object() {
        let text = obj.get("value").and_then(Value::as_str).unwrap_or("");
        if let Some(lang) = obj.get("language").and_then(Value::as_str) {
            if !text.trim().is_empty() {
                return format!("```{lang}\n{text}\n```");
            }
            return String::new();
        }
        return text.to_string();
    }
    String::new()
}

/// Normalized target returned by `textDocument/definition` (`Location | Location[] | LocationLink[]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LspLocationLink {
    pub origin_selection_range: Option<LspRange>,
    pub target_uri: String,
    pub target_path: Option<PathBuf>,
    pub target_range: LspRange,
    pub target_selection_range: LspRange,
}

/// Parses an LSP `textDocument/definition` JSON-RPC result.
pub fn parse_definition_response(value: &Value) -> Result<Vec<LspLocationLink>, LspError> {
    if value.is_null() {
        return Ok(Vec::new());
    }
    if let Some(arr) = value.as_array() {
        let mut out = Vec::with_capacity(arr.len());
        for item in arr {
            if let Some(link) = parse_location_or_link(item) {
                out.push(link);
            }
        }
        return Ok(out);
    }
    if value.is_object() {
        if let Some(link) = parse_location_or_link(value) {
            return Ok(vec![link]);
        }
        return Ok(Vec::new());
    }
    Err(LspError::InvalidMessage {
        message: crate::tr!("core.lsp.resp_definition_invalid").to_string(),
    })
}

/// Parses an LSP `textDocument/references` JSON-RPC result (`Location[] | null`).
pub fn parse_references_response(value: &Value) -> Result<Vec<LspLocationLink>, LspError> {
    if value.is_null() {
        return Ok(Vec::new());
    }
    if let Some(arr) = value.as_array() {
        let mut out = Vec::with_capacity(arr.len());
        for item in arr {
            if let Some(link) = parse_location_or_link(item) {
                out.push(link);
            }
        }
        return Ok(out);
    }
    Err(LspError::InvalidMessage {
        message: crate::tr!("core.lsp.resp_references_invalid").to_string(),
    })
}

fn parse_location_or_link(value: &Value) -> Option<LspLocationLink> {
    let obj = value.as_object()?;
    if let Some(target_uri) = obj.get("targetUri").and_then(Value::as_str) {
        let target_range = parse_lsp_range(obj.get("targetRange")?)?;
        let target_selection_range = obj
            .get("targetSelectionRange")
            .and_then(parse_lsp_range)
            .unwrap_or(target_range);
        let origin_selection_range = obj.get("originSelectionRange").and_then(parse_lsp_range);
        return Some(LspLocationLink {
            origin_selection_range,
            target_uri: target_uri.to_string(),
            target_path: file_uri_to_path(target_uri),
            target_range,
            target_selection_range,
        });
    }

    let uri = obj.get("uri")?.as_str()?;
    let range = parse_lsp_range(obj.get("range")?)?;
    Some(LspLocationLink {
        origin_selection_range: None,
        target_uri: uri.to_string(),
        target_path: file_uri_to_path(uri),
        target_range: range,
        target_selection_range: range,
    })
}

/// LSP 3.17 `DiagnosticSeverity`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LspDiagnosticSeverity {
    Error = 1,
    Warning = 2,
    Information = 3,
    Hint = 4,
}

impl LspDiagnosticSeverity {
    pub fn from_lsp_u64(v: u64) -> Self {
        match v {
            1 => Self::Error,
            2 => Self::Warning,
            3 => Self::Information,
            4 => Self::Hint,
            _ => Self::Error,
        }
    }

    pub fn to_diagnostic_severity(self) -> DiagnosticSeverity {
        match self {
            Self::Error => DiagnosticSeverity::Error,
            Self::Warning => DiagnosticSeverity::Warning,
            Self::Information => DiagnosticSeverity::Note,
            Self::Hint => DiagnosticSeverity::Info,
        }
    }
}

/// Related diagnostic location carried by `textDocument/publishDiagnostics`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LspDiagnosticRelatedInfo {
    pub uri: String,
    pub path: Option<PathBuf>,
    pub range: LspRange,
    pub message: String,
}

/// A single diagnostic published by `clangd` via `textDocument/publishDiagnostics`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LspPublishedDiagnostic {
    pub range: LspRange,
    pub severity: LspDiagnosticSeverity,
    pub code: Option<String>,
    pub source: Option<String>,
    pub message: String,
    pub related_information: Vec<LspDiagnosticRelatedInfo>,
    pub unnecessary: bool,
    pub deprecated: bool,
}

/// Parsed payload of `textDocument/publishDiagnostics`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LspPublishDiagnosticsParams {
    pub uri: String,
    pub path: Option<PathBuf>,
    pub version: Option<i32>,
    pub diagnostics: Vec<LspPublishedDiagnostic>,
}

/// Parses a `textDocument/publishDiagnostics` notification params object.
pub fn parse_publish_diagnostics_params(
    params: &Value,
) -> Result<LspPublishDiagnosticsParams, LspError> {
    let obj = params.as_object().ok_or_else(|| LspError::InvalidMessage {
        message: crate::tr!("core.lsp.notif_publish_diagnostics_not_object").to_string(),
    })?;
    let uri = obj
        .get("uri")
        .and_then(Value::as_str)
        .ok_or_else(|| LspError::InvalidMessage {
            message: crate::tr!("core.lsp.notif_publish_diagnostics_missing_uri").to_string(),
        })?
        .to_string();
    let version = obj
        .get("version")
        .and_then(Value::as_i64)
        .and_then(|v| i32::try_from(v).ok());
    let arr = obj
        .get("diagnostics")
        .and_then(Value::as_array)
        .ok_or_else(|| LspError::InvalidMessage {
            message: crate::tr!("core.lsp.notif_publish_diagnostics_missing_array").to_string(),
        })?;

    let mut diagnostics = Vec::with_capacity(arr.len());
    for entry in arr {
        let Some(d_obj) = entry.as_object() else {
            continue;
        };
        let Some(range) = d_obj.get("range").and_then(parse_lsp_range) else {
            continue;
        };
        let Some(message) = d_obj.get("message").and_then(Value::as_str) else {
            continue;
        };
        let severity = d_obj
            .get("severity")
            .and_then(Value::as_u64)
            .map(LspDiagnosticSeverity::from_lsp_u64)
            .unwrap_or(LspDiagnosticSeverity::Error);
        let code = d_obj.get("code").and_then(|c| match c {
            Value::String(s) if !s.is_empty() => Some(s.clone()),
            Value::Number(n) => Some(n.to_string()),
            _ => None,
        });
        let source = d_obj
            .get("source")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);

        let mut unnecessary = false;
        let mut deprecated = false;
        if let Some(tags) = d_obj.get("tags").and_then(Value::as_array) {
            for tag in tags {
                match tag.as_u64() {
                    Some(1) => unnecessary = true,
                    Some(2) => deprecated = true,
                    _ => {}
                }
            }
        }

        let related_information = d_obj
            .get("relatedInformation")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|rel| {
                        let r_obj = rel.as_object()?;
                        let loc = r_obj.get("location")?.as_object()?;
                        let rel_uri = loc.get("uri")?.as_str()?.to_string();
                        let rel_range = parse_lsp_range(loc.get("range")?)?;
                        let rel_msg = r_obj.get("message")?.as_str()?.to_string();
                        Some(LspDiagnosticRelatedInfo {
                            path: file_uri_to_path(&rel_uri),
                            uri: rel_uri,
                            range: rel_range,
                            message: rel_msg,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();

        diagnostics.push(LspPublishedDiagnostic {
            range,
            severity,
            code,
            source,
            message: message.to_string(),
            related_information,
            unnecessary,
            deprecated,
        });
    }

    Ok(LspPublishDiagnosticsParams {
        path: file_uri_to_path(&uri),
        uri,
        version,
        diagnostics,
    })
}

/// Converts `clangd` `publishDiagnostics` into Pinara's unified `BuildDiagnostic` entries tagged
/// with `DiagnosticSource::Clangd`, accurately translating UTF-16/UTF-8/UTF-32 LSP columns into
/// 1-based Unicode `char` columns (`ColumnUnit::Char`) when `document_text` is available.
pub fn lsp_diagnostics_to_build_diagnostics(
    params: &LspPublishDiagnosticsParams,
    document_text: Option<&str>,
    encoding: LspPositionEncoding,
    next_id: &mut u64,
) -> Vec<BuildDiagnostic> {
    let line_index = document_text.map(LineIndex::new);
    let resolved_path = params.path.clone();
    let path_exists = resolved_path.as_deref().is_some_and(Path::exists);
    let raw_path = resolved_path
        .as_ref()
        .map(|p| p.display().to_string())
        .or_else(|| Some(params.uri.clone()));

    let mut out = Vec::with_capacity(params.diagnostics.len());
    for diag in &params.diagnostics {
        let (start_line, start_col, end_line, end_col, col_unit) =
            if let (Some(index), Some(doc_text)) = (line_index.as_ref(), document_text) {
                let (start_char, end_char) =
                    index.lsp_range_to_char_range(doc_text, diag.range, encoding);
                (
                    start_char.line + 1,
                    start_char.character + 1,
                    Some(end_char.line + 1),
                    Some(end_char.character + 1),
                    ColumnUnit::Char,
                )
            } else {
                // Without buffer text we cannot translate surrogate pairs, so preserve 1-based
                // start column safely (or byte unit for UTF-8) and avoid guessing an end column.
                let unit = match encoding {
                    LspPositionEncoding::Utf8 => ColumnUnit::Byte,
                    LspPositionEncoding::Utf16 | LspPositionEncoding::Utf32 => ColumnUnit::Char,
                };
                (
                    diag.range.start.line + 1,
                    diag.range.start.character + 1,
                    Some(diag.range.end.line + 1),
                    Some(diag.range.end.character + 1),
                    unit,
                )
            };

        let related = diag
            .related_information
            .iter()
            .map(|rel| {
                let rel_exists = rel.path.as_deref().is_some_and(Path::exists);
                let rel_col = if let (Some(index), Some(doc_text)) =
                    (line_index.as_ref(), document_text)
                    && rel.uri == params.uri
                {
                    index
                        .lsp_position_to_char_position(doc_text, rel.range.start, encoding)
                        .character
                        + 1
                } else {
                    rel.range.start.character + 1
                };
                RelatedDiagnosticLocation {
                    raw_path: rel
                        .path
                        .as_ref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|| rel.uri.clone()),
                    resolved_path: rel.path.clone(),
                    path_exists: rel_exists,
                    line: Some(rel.range.start.line + 1),
                    column: Some(rel_col),
                    column_unit: ColumnUnit::Char,
                    message: rel.message.clone(),
                }
            })
            .collect();

        let source_tag = diag.source.as_deref().unwrap_or("clangd");
        let code_suffix = diag
            .code
            .as_deref()
            .map(|c| format!(" [{c}]"))
            .unwrap_or_default();
        let raw_line = format!(
            "{}:{}:{}: {source_tag}: {}{code_suffix}",
            raw_path.as_deref().unwrap_or(&params.uri),
            start_line,
            start_col,
            diag.message
        );

        out.push(BuildDiagnostic {
            id: *next_id,
            source: DiagnosticSource::Clangd,
            phase: DiagnosticPhase::Compile,
            severity: diag.severity.to_diagnostic_severity(),
            raw_path: raw_path.clone(),
            resolved_path: resolved_path.clone(),
            path_exists,
            line: Some(start_line),
            column: Some(start_col),
            end_line,
            end_column: end_col,
            column_unit: col_unit,
            code: diag.code.clone(),
            message: diag.message.clone(),
            in_function: None,
            include_stack: Vec::new(),
            related,
            memory_overflow: None,
            raw_lines: vec![raw_line],
        });
        *next_id += 1;
    }

    out
}

/// Parsed LSP `$/progress` WorkDoneProgress payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum LspWorkDoneProgress {
    Begin {
        title: String,
        message: Option<String>,
        percentage: Option<u32>,
    },
    Report {
        message: Option<String>,
        percentage: Option<u32>,
    },
    End {
        message: Option<String>,
    },
}

/// Parses an LSP `$/progress` notification params into `(token, WorkDoneProgress)`.
pub fn parse_work_done_progress(params: &Value) -> Option<(String, LspWorkDoneProgress)> {
    let obj = params.as_object()?;
    let token = match obj.get("token")? {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => return None,
    };
    let val = obj.get("value")?.as_object()?;
    let kind = val.get("kind")?.as_str()?;
    let message = val
        .get("message")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let percentage = val
        .get("percentage")
        .and_then(Value::as_u64)
        .map(|p| (p as u32).min(100));

    let progress = match kind {
        "begin" => LspWorkDoneProgress::Begin {
            title: val
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or_else(|| crate::tr!("core.lsp.status_indexing"))
                .to_string(),
            message,
            percentage,
        },
        "report" => LspWorkDoneProgress::Report {
            message,
            percentage,
        },
        "end" => LspWorkDoneProgress::End { message },
        _ => return None,
    };
    Some((token, progress))
}

fn parse_lsp_position(value: &Value) -> Option<LspPosition> {
    let obj = value.as_object()?;
    let line = u32::try_from(obj.get("line")?.as_u64()?).ok()?;
    let character = u32::try_from(obj.get("character")?.as_u64()?).ok()?;
    Some(LspPosition::new(line, character))
}

pub(crate) fn parse_lsp_range(value: &Value) -> Option<LspRange> {
    let obj = value.as_object()?;
    let start = parse_lsp_position(obj.get("start")?)?;
    let end = parse_lsp_position(obj.get("end")?)?;
    Some(LspRange::new(start, end))
}

/// Verified binding metadata when Pinara is allowed to launch `clangd` for the active workspace.
#[derive(Debug, Clone)]
pub struct LspBindingReady {
    pub config: ClangdLaunchConfig,
    /// Stable key capturing build directory, preset, target, confirmed query-drivers, and binary.
    pub target_key: String,
    pub preset_name: Option<String>,
    pub target_name: Option<String>,
    /// Absent when clangd is providing basic editing without a project database.
    pub compile_commands_dir: Option<PathBuf>,
    pub compile_commands_entry_count: usize,
    pub conflicting_files: Vec<String>,
    pub query_drivers: Vec<PathBuf>,
    /// `Some` when bound to `.pinara/derived/<slug>/compile_commands.json` rather than native CMake (`L2-01`).
    pub derived_origin: Option<DerivedDatabaseOrigin>,
}

/// Verified snapshot of a `.pinara/derived/<slug>/compile_commands.json` database on disk (`L2-01`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DerivedCompileCommandsSnapshot {
    pub target_identity: BuildTargetIdentity,
    pub origin: DerivedDatabaseOrigin,
    pub derived_dir: PathBuf,
    pub compile_commands: CmakeCompileCommandsStatus,
    pub query_drivers: Vec<PathBuf>,
}

/// Why `clangd` is currently not launched (honest `语法高亮可用` fallback with concrete guidance).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LspBindingUnavailable {
    pub reason: String,
    pub actionable_hint: Option<String>,
    pub requires_trust: bool,
    pub missing_clangd: bool,
    pub missing_compile_commands: bool,
}

/// Result of evaluating Pinara Section 6.2 compile-configuration consistency rules before starting
/// or restarting `clangd`.
#[derive(Debug, Clone)]
pub enum LspBindingPlan {
    Ready(Box<LspBindingReady>),
    Unavailable(LspBindingUnavailable),
}

fn checked_clangd(
    trust: WorkspaceTrustState,
    executable: Option<&Path>,
) -> Result<&Path, LspBindingUnavailable> {
    if trust != WorkspaceTrustState::Trusted {
        return Err(LspBindingUnavailable {
            reason: crate::tr!("core.lsp.binding_untrusted_reason").to_string(),
            actionable_hint: Some(crate::tr!("core.lsp.binding_untrusted_hint").to_string()),
            requires_trust: true,
            missing_clangd: false,
            missing_compile_commands: false,
        });
    }

    let Some(clangd_exe) = executable else {
        return Err(LspBindingUnavailable {
            reason: crate::tr!("core.lsp.binding_missing_clangd_reason").to_string(),
            actionable_hint: Some(crate::tr!("core.lsp.binding_missing_clangd_hint").to_string()),
            requires_trust: false,
            missing_clangd: true,
            missing_compile_commands: false,
        });
    };
    Ok(clangd_exe)
}

/// Start without a configured build target. Only locally confirmed SDK drivers may be queried.
/// A missing workspace denotes individually opened local files, never a restricted folder.
pub fn plan_editor_clangd_binding(
    root: &Path,
    workspace: Option<WorkspaceTrustState>,
    executable: Option<&Path>,
    database: Option<&CmakeCompileCommandsStatus>,
) -> LspBindingPlan {
    let exe = match checked_clangd(
        workspace.unwrap_or(WorkspaceTrustState::Trusted),
        executable,
    ) {
        Ok(exe) => exe,
        Err(reason) => return LspBindingPlan::Unavailable(reason),
    };
    let mut config = ClangdLaunchConfig::new(exe, root);
    let db = database.filter(|db| workspace.is_some() && db.is_ready_for_clangd());
    let dir = db
        .and_then(|db| db.path.parent())
        .map(strip_windows_verbatim_prefix);
    config.compile_commands_dir = dir.clone();
    let query_drivers = db.map_or_else(Vec::new, |db| db.editor_query_drivers.clone());
    config.query_drivers.clone_from(&query_drivers);
    if workspace.is_none() {
        // A loose file does not grant trust to neighboring .clangd files or build directories.
        config.extra_args.push("--enable-config=false".into());
        config.background_index = false;
        config.compile_commands_dir = exe.parent().map(strip_windows_verbatim_prefix);
    }
    let target_key = format!(
        "editor|clangd={}|root={}|db={}|drivers={}",
        FilePathKey::from_path(exe).as_str(),
        FilePathKey::from_path(root).as_str(),
        dir.as_deref()
            .map(FilePathKey::from_path)
            .as_ref()
            .map_or("", FilePathKey::as_str),
        driver_signature(&query_drivers),
    );
    LspBindingPlan::Ready(Box::new(LspBindingReady {
        config,
        target_key,
        preset_name: None,
        target_name: None,
        compile_commands_dir: dir,
        compile_commands_entry_count: db.map_or(0, |db| db.entry_count),
        conflicting_files: db.map_or_else(Vec::new, |db| db.conflicting_files.clone()),
        query_drivers,
        derived_origin: None,
    }))
}

/// Evaluates whether the active workspace & CMake File API snapshot satisfy Pinara Section 6.2
/// rules to start/rebind `clangd`:
/// - Never executes `clangd` / `--query-driver` on an untrusted workspace;
/// - Requires a real `clangd` binary and a verified `<build_dir>/compile_commands.json`;
/// - Binds strictly to the active snapshot's `build_dir` and confirmed compiler `--query-driver`
///   paths (never disk-wide `*`);
/// - Surfaces `compile_commands.json` conflicting-entry ambiguity explicitly instead of hiding it.
pub fn plan_clangd_binding(
    workspace_root: &Path,
    trust_state: WorkspaceTrustState,
    clangd_executable: Option<&Path>,
    arm_gcc_executable: Option<&Path>,
    file_api: Option<&CmakeFileApiSnapshot>,
    selected_preset: Option<&str>,
    selected_target: Option<&str>,
) -> LspBindingPlan {
    let clangd_exe = match checked_clangd(trust_state, clangd_executable) {
        Ok(exe) => exe,
        Err(reason) => return LspBindingPlan::Unavailable(reason),
    };

    let Some(snapshot) = file_api else {
        return LspBindingPlan::Unavailable(LspBindingUnavailable {
            reason: crate::tr!("core.lsp.binding_missing_file_api_reason").to_string(),
            actionable_hint: Some(crate::tr!("core.lsp.binding_missing_file_api_hint").to_string()),
            requires_trust: false,
            missing_clangd: false,
            missing_compile_commands: true,
        });
    };

    // Enforce Section 6.2 #3: never bind clangd to a File API snapshot from another preset.
    if let (Some(sel_preset), Some(snap_preset)) =
        (selected_preset, snapshot.configure_preset.as_deref())
        && sel_preset != snap_preset
    {
        return LspBindingPlan::Unavailable(LspBindingUnavailable {
            reason: crate::tr!(
                "core.lsp.binding_preset_mismatch_reason",
                selected = sel_preset,
                snapshot = snap_preset
            ),
            actionable_hint: Some(crate::tr!("core.lsp.binding_preset_mismatch_hint").to_string()),
            requires_trust: false,
            missing_clangd: false,
            missing_compile_commands: true,
        });
    }

    if !snapshot.compile_commands.is_ready_for_clangd() {
        let detail = if let Some(err) = &snapshot.compile_commands.parse_error {
            crate::tr!("core.lsp.binding_compile_commands_parse_err", err = err)
        } else if !snapshot.compile_commands.exists {
            crate::tr!(
                "core.lsp.binding_compile_commands_missing",
                path = snapshot.compile_commands.path.display()
            )
        } else {
            crate::tr!(
                "core.lsp.binding_compile_commands_empty",
                path = snapshot.compile_commands.path.display()
            )
        };
        return LspBindingPlan::Unavailable(LspBindingUnavailable {
            reason: detail,
            actionable_hint: Some(crate::tr!("core.lsp.binding_compile_commands_hint").to_string()),
            requires_trust: false,
            missing_clangd: false,
            missing_compile_commands: true,
        });
    }

    // Collect strictly confirmed compiler absolute paths for `--query-driver` (never `*`).
    let mut seen_drivers: BTreeSet<String> = BTreeSet::new();
    let mut query_drivers: Vec<PathBuf> = Vec::new();
    for tc in &snapshot.toolchains {
        if let Some(compiler) = &tc.compiler_path
            && let Ok(normalized) = validate_query_driver_path(compiler)
        {
            let dedup = normalized.to_ascii_lowercase();
            if seen_drivers.insert(dedup) {
                query_drivers.push(strip_windows_verbatim_prefix(compiler));
            }
        }
    }
    if let Some(arm_gcc) = arm_gcc_executable
        && let Ok(normalized) = validate_query_driver_path(arm_gcc)
    {
        let dedup = normalized.to_ascii_lowercase();
        if seen_drivers.insert(dedup) {
            query_drivers.push(strip_windows_verbatim_prefix(arm_gcc));
        }
    }

    let build_dir = strip_windows_verbatim_prefix(&snapshot.build_dir);
    let mut config = ClangdLaunchConfig::new(clangd_exe, workspace_root);
    config.compile_commands_dir = Some(build_dir.clone());
    config.query_drivers = query_drivers.clone();

    let resolved_target = snapshot
        .resolve_selected_target(selected_target)
        .map(|t| t.name.clone());

    let driver_sig = driver_signature(&query_drivers);
    let target_key = format!(
        "clangd={}|build={}|preset={}|target={}|drivers={}",
        FilePathKey::from_path(clangd_exe).as_str(),
        FilePathKey::from_path(&build_dir).as_str(),
        selected_preset
            .or(snapshot.configure_preset.as_deref())
            .unwrap_or(""),
        resolved_target.as_deref().unwrap_or(""),
        driver_sig
    );

    LspBindingPlan::Ready(Box::new(LspBindingReady {
        config,
        target_key,
        preset_name: selected_preset
            .map(ToOwned::to_owned)
            .or_else(|| snapshot.configure_preset.clone()),
        target_name: resolved_target,
        compile_commands_dir: Some(build_dir),
        compile_commands_entry_count: snapshot.compile_commands.entry_count,
        conflicting_files: snapshot.compile_commands.conflicting_files.clone(),
        query_drivers,
        derived_origin: None,
    }))
}

fn driver_signature(drivers: &[PathBuf]) -> String {
    drivers
        .iter()
        .map(|p| FilePathKey::from_path(p).as_str().to_string())
        .collect::<Vec<_>>()
        .join(",")
}

/// Evaluates `clangd` binding rules for a non-CMake Keil `.uvprojx` or `Makefile` project using
/// its `.pinara/derived/<slug>/compile_commands.json` snapshot (`L2-01` & §4.1):
/// - Never starts `clangd` on an untrusted workspace;
/// - Strictly filters `query_drivers` through `validate_query_driver_path` (forbidding `*` and `armcc.exe`);
/// - Tags `derived_origin` so the UI honestly displays the derived compatibility index badge.
pub fn plan_derived_clangd_binding(
    workspace_root: &Path,
    trust_state: WorkspaceTrustState,
    clangd_executable: Option<&Path>,
    derived: Option<&DerivedCompileCommandsSnapshot>,
    active_identity: Option<&BuildTargetIdentity>,
) -> LspBindingPlan {
    let clangd_exe = match checked_clangd(trust_state, clangd_executable) {
        Ok(exe) => exe,
        Err(reason) => return LspBindingPlan::Unavailable(reason),
    };

    let Some(snap) = derived else {
        return LspBindingPlan::Unavailable(LspBindingUnavailable {
            reason: crate::tr!("core.lsp.binding_missing_derived_db_reason").to_string(),
            actionable_hint: Some(
                crate::tr!("core.lsp.binding_missing_derived_db_hint").to_string(),
            ),
            requires_trust: false,
            missing_clangd: false,
            missing_compile_commands: true,
        });
    };

    if let Some(active) = active_identity
        && !snap.target_identity.matches(active)
    {
        return LspBindingPlan::Unavailable(LspBindingUnavailable {
            reason: crate::tr!("core.lsp.binding_missing_derived_db_reason").to_string(),
            actionable_hint: Some(
                crate::tr!("core.lsp.binding_missing_derived_db_hint").to_string(),
            ),
            requires_trust: false,
            missing_clangd: false,
            missing_compile_commands: true,
        });
    }

    if !snap.compile_commands.is_ready_for_clangd() {
        let detail = if let Some(err) = &snap.compile_commands.parse_error {
            crate::tr!("core.lsp.binding_compile_commands_parse_err", err = err)
        } else if !snap.compile_commands.exists {
            crate::tr!(
                "core.lsp.binding_compile_commands_missing",
                path = snap.compile_commands.path.display()
            )
        } else {
            crate::tr!(
                "core.lsp.binding_compile_commands_empty",
                path = snap.compile_commands.path.display()
            )
        };
        return LspBindingPlan::Unavailable(LspBindingUnavailable {
            reason: detail,
            actionable_hint: Some(
                crate::tr!("core.lsp.binding_missing_derived_db_hint").to_string(),
            ),
            requires_trust: false,
            missing_clangd: false,
            missing_compile_commands: true,
        });
    }

    let mut seen_drivers: BTreeSet<String> = BTreeSet::new();
    let mut query_drivers: Vec<PathBuf> = Vec::new();
    if !snap.origin.is_keil() {
        for drv in &snap.query_drivers {
            if let Ok(normalized) = validate_query_driver_path(drv) {
                let dedup = normalized.to_ascii_lowercase();
                if seen_drivers.insert(dedup) {
                    query_drivers.push(strip_windows_verbatim_prefix(drv));
                }
            }
        }
    }

    let derived_dir = strip_windows_verbatim_prefix(&snap.derived_dir);
    let mut config = ClangdLaunchConfig::new(clangd_exe, workspace_root);
    config.compile_commands_dir = Some(derived_dir.clone());
    config.query_drivers = query_drivers.clone();

    let driver_sig = driver_signature(&query_drivers);
    let target_key = format!(
        "clangd={}|derived={}|id={}|len={}|drivers={}",
        FilePathKey::from_path(clangd_exe).as_str(),
        FilePathKey::from_path(&derived_dir).as_str(),
        snap.target_identity.display_summary(),
        snap.compile_commands.byte_len,
        driver_sig
    );

    LspBindingPlan::Ready(Box::new(LspBindingReady {
        config,
        target_key,
        preset_name: Some(snap.target_identity.provider.short_badge().to_string()),
        target_name: Some(snap.target_identity.target_key.clone()),
        compile_commands_dir: Some(derived_dir),
        compile_commands_entry_count: snap.compile_commands.entry_count,
        conflicting_files: snap.compile_commands.conflicting_files.clone(),
        query_drivers,
        derived_origin: Some(snap.origin),
    }))
}

/// Explains how `clangd` resolves compile flags for an open C/C++ header file (Section 6.2 #6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LspHeaderInferenceNote {
    pub is_header: bool,
    pub summary: String,
}

/// Builds a concise, transparent explanation when the active file is a C/C++ header so users can
/// immediately see which build directory / preset / target `clangd` uses for flag inference.
pub fn describe_header_inference(
    path: &Path,
    preset_name: Option<&str>,
    target_name: Option<&str>,
    compile_commands_dir: Option<&Path>,
    conflicting_files: &[String],
) -> Option<LspHeaderInferenceNote> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    if !matches!(ext.as_str(), "h" | "hh" | "hpp" | "hxx" | "inl" | "inc") {
        return None;
    }

    let dir_desc = compile_commands_dir
        .map(|d| d.display().to_string())
        .unwrap_or_else(|| crate::tr!("core.lsp.header_inference_unbound_dir").to_string());
    let ctx_desc = match (preset_name, target_name) {
        (Some(p), Some(t)) => crate::tr!(
            "core.lsp.header_inference_ctx_preset_target",
            preset = p,
            target = t
        ),
        (Some(p), None) => format!("Preset={p}"),
        (None, Some(t)) => crate::tr!("core.lsp.header_inference_ctx_target", target = t),
        (None, None) => crate::tr!("core.lsp.header_inference_ctx_current_dir").to_string(),
    };
    let conflict_suffix = if conflicting_files.is_empty() {
        String::new()
    } else {
        crate::tr!(
            "core.lsp.header_inference_conflict_suffix",
            count = conflicting_files.len()
        )
    };

    Some(LspHeaderInferenceNote {
        is_header: true,
        summary: crate::tr!(
            "core.lsp.header_inference_summary",
            ctx = ctx_desc,
            dir = dir_desc,
            conflict = conflict_suffix
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::{
        CmakeCompileCommandsStatus, CmakeTargetModel, CmakeTargetType, CmakeToolchainEntry,
        PINARA_FILE_API_CLIENT,
    };

    #[test]
    fn parses_completion_hover_definition_and_strips_snippets() {
        assert_eq!(
            strip_lsp_snippet_placeholders(
                "HAL_GPIO_WritePin(${1:GPIOA}, ${2|GPIO_PIN_0,GPIO_PIN_1|}, ${3:GPIO_PIN_SET})$0"
            ),
            "HAL_GPIO_WritePin(GPIOA, GPIO_PIN_0, GPIO_PIN_SET)"
        );

        let comp_val = serde_json::json!({
            "isIncomplete": true,
            "items": [{
                "label": "HAL_GPIO_TogglePin",
                "kind": 3,
                "detail": "void (GPIO_TypeDef *, uint16_t)",
                "documentation": { "kind": "markdown", "value": "Toggles pin." },
                "insertTextFormat": 2,
                "textEdit": {
                    "range": {
                        "start": { "line": 4, "character": 8 },
                        "end": { "line": 4, "character": 16 }
                    },
                    "newText": "HAL_GPIO_TogglePin(${1:GPIOA}, ${2:pin})$0"
                }
            }]
        });
        let list = parse_completion_response(&comp_val).expect("parse completion");
        assert!(list.is_incomplete);
        assert_eq!(list.items.len(), 1);
        assert_eq!(list.items[0].label, "HAL_GPIO_TogglePin");
        match list.items[0].text_edit.as_ref().expect("textEdit") {
            LspCompletionTextEdit::Edit(edit) => {
                assert_eq!(edit.new_text, "HAL_GPIO_TogglePin(GPIOA, pin)");
                assert_eq!(edit.range.start, LspPosition::new(4, 8));
                assert_eq!(edit.range.end, LspPosition::new(4, 16));
            }
            other => panic!("unexpected edit variant: {other:?}"),
        }

        let hover_val = serde_json::json!({
            "contents": {
                "kind": "markdown",
                "value": "```c\nvolatile uint32_t g_led_ticks\n```"
            },
            "range": {
                "start": { "line": 10, "character": 4 },
                "end": { "line": 10, "character": 15 }
            }
        });
        let hover = parse_hover_response(&hover_val)
            .expect("parse hover")
            .expect("hover some");
        assert!(hover.contents_markdown.contains("g_led_ticks"));
        assert_eq!(
            hover.range,
            Some(LspRange::new(
                LspPosition::new(10, 4),
                LspPosition::new(10, 15)
            ))
        );

        let def_val = serde_json::json!([
            {
                "originSelectionRange": {
                    "start": { "line": 12, "character": 4 },
                    "end": { "line": 12, "character": 12 }
                },
                "targetUri": "file:///E:/code/stm32/Inc/board.h",
                "targetRange": {
                    "start": { "line": 6, "character": 0 },
                    "end": { "line": 6, "character": 32 }
                },
                "targetSelectionRange": {
                    "start": { "line": 6, "character": 8 },
                    "end": { "line": 6, "character": 16 }
                }
            }
        ]);
        let defs = parse_definition_response(&def_val).expect("parse def");
        assert_eq!(defs.len(), 1);
        assert_eq!(
            defs[0].target_path,
            Some(PathBuf::from(r"E:\code\stm32\Inc\board.h"))
        );
        assert_eq!(defs[0].target_selection_range.start, LspPosition::new(6, 8));
    }

    #[test]
    fn converts_utf16_publish_diagnostics_after_cjk_and_emoji_to_exact_char_columns() {
        // Line 0: "// 中文🚀 " -> chars: '/', '/', ' ', '中', '文', '🚀', ' ' (7 chars)
        // UTF-16 code units before "bad_sym": 3 + 2 + 2 + 1 = 8
        let doc = "// 中文🚀 bad_sym();\n";
        let params_json = serde_json::json!({
            "uri": "file:///E:/proj/main.c",
            "version": 3,
            "diagnostics": [{
                "range": {
                    "start": { "line": 0, "character": 8 },
                    "end": { "line": 0, "character": 15 }
                },
                "severity": 1,
                "code": "undeclared_var_use",
                "source": "clang",
                "message": "use of undeclared identifier 'bad_sym'"
            }]
        });

        let parsed = parse_publish_diagnostics_params(&params_json).expect("parse diagnostics");
        assert_eq!(parsed.version, Some(3));
        let mut next_id = 100;
        let converted = lsp_diagnostics_to_build_diagnostics(
            &parsed,
            Some(doc),
            LspPositionEncoding::Utf16,
            &mut next_id,
        );
        assert_eq!(converted.len(), 1);
        let d = &converted[0];
        assert_eq!(d.source, DiagnosticSource::Clangd);
        assert_eq!(d.severity, DiagnosticSeverity::Error);
        assert_eq!(d.column_unit, ColumnUnit::Char);
        // 0-based char index 7 -> 1-based column 8; end char index 14 -> 1-based column 15
        assert_eq!(d.line, Some(1));
        assert_eq!(d.column, Some(8));
        assert_eq!(d.end_line, Some(1));
        assert_eq!(d.end_column, Some(15));
        assert_eq!(d.code.as_deref(), Some("undeclared_var_use"));
    }

    #[test]
    fn parses_work_done_progress_lifecycle() {
        let begin = serde_json::json!({
            "token": "backgroundIndexProgress",
            "value": { "kind": "begin", "title": "indexing", "percentage": 0 }
        });
        let (tok, prog) = parse_work_done_progress(&begin).expect("begin");
        assert_eq!(tok, "backgroundIndexProgress");
        assert_eq!(
            prog,
            LspWorkDoneProgress::Begin {
                title: "indexing".to_string(),
                message: None,
                percentage: Some(0),
            }
        );

        let end = serde_json::json!({
            "token": "backgroundIndexProgress",
            "value": { "kind": "end" }
        });
        let (_, prog_end) = parse_work_done_progress(&end).expect("end");
        assert_eq!(prog_end, LspWorkDoneProgress::End { message: None });
    }

    #[test]
    fn plan_clangd_binding_enforces_trust_gate_compile_commands_and_restricted_query_driver() {
        let ws = PathBuf::from(r"E:\proj");
        let clangd = PathBuf::from(r"C:\LLVM\bin\clangd.exe");
        let gcc = PathBuf::from(r"E:\Toolchains\arm-none-eabi\bin\arm-none-eabi-gcc.exe");

        let snap = CmakeFileApiSnapshot {
            client_name: PINARA_FILE_API_CLIENT.to_string(),
            index_file: "index-1.json".to_string(),
            cmake_version: "4.4.2".to_string(),
            cmake_executable: None,
            generator_name: "Ninja".to_string(),
            generator_multi_config: false,
            source_dir: ws.clone(),
            build_dir: ws.join("build").join("debug"),
            configure_preset: Some("Debug".to_string()),
            configurations: vec!["Debug".to_string()],
            targets: vec![CmakeTargetModel {
                id: "app::@1".to_string(),
                name: "app.elf".to_string(),
                name_on_disk: Some("app.elf".to_string()),
                target_type: CmakeTargetType::Executable,
                configuration: "Debug".to_string(),
                defined_in: None,
                artifacts: Vec::new(),
                primary_artifact: None,
                sources: vec!["main.c".to_string()],
                compile_groups: Vec::new(),
                link_language: Some("C".to_string()),
                link_flags: Vec::new(),
                dependency_ids: Vec::new(),
            }],
            toolchains: vec![CmakeToolchainEntry {
                language: "C".to_string(),
                compiler_path: Some(gcc.clone()),
                compiler_id: Some("GNU".to_string()),
                compiler_version: Some("15.3.1".to_string()),
                implicit_include_dirs: Vec::new(),
            }],
            cache_summary: Default::default(),
            cmake_files: Vec::new(),
            compile_commands: CmakeCompileCommandsStatus {
                path: ws.join("build").join("debug").join("compile_commands.json"),
                exists: true,
                byte_len: 512,
                entry_count: 2,
                conflicting_files: vec!["shared.c".to_string()],
                editor_query_drivers: Vec::new(),
                parse_error: None,
            },
            warnings: Vec::new(),
        };

        // Untrusted workspace must be blocked before launching clangd / query-driver.
        match plan_clangd_binding(
            &ws,
            WorkspaceTrustState::Untrusted,
            Some(&clangd),
            Some(&gcc),
            Some(&snap),
            Some("Debug"),
            Some("app.elf"),
        ) {
            LspBindingPlan::Unavailable(u) => assert!(u.requires_trust),
            LspBindingPlan::Ready(_) => panic!("untrusted workspace must not launch clangd"),
        }

        // Preset mismatch must not falsely claim semantic switch.
        match plan_clangd_binding(
            &ws,
            WorkspaceTrustState::Trusted,
            Some(&clangd),
            Some(&gcc),
            Some(&snap),
            Some("Release"),
            Some("app.elf"),
        ) {
            LspBindingPlan::Unavailable(u) => assert!(u.missing_compile_commands),
            LspBindingPlan::Ready(_) => panic!("mismatched preset snapshot must not bind"),
        }

        // Trusted + matched preset + valid compile_commands.json yields restricted query-driver.
        match plan_clangd_binding(
            &ws,
            WorkspaceTrustState::Trusted,
            Some(&clangd),
            Some(&gcc),
            Some(&snap),
            Some("Debug"),
            Some("app.elf"),
        ) {
            LspBindingPlan::Ready(ready) => {
                assert_eq!(
                    ready.compile_commands_dir,
                    Some(ws.join("build").join("debug"))
                );
                assert_eq!(ready.conflicting_files, vec!["shared.c".to_string()]);
                assert_eq!(ready.query_drivers.len(), 1);
                let proc_cfg = ready
                    .config
                    .into_process_config()
                    .expect("valid clangd cfg");
                assert!(proc_cfg.args.iter().any(|a| {
                    let s = a.to_string_lossy();
                    s.starts_with("--query-driver=") && !s.contains('*')
                }));
            }
            LspBindingPlan::Unavailable(u) => panic!("expected ready plan, got {u:?}"),
        }

        // Header inference note clearly reports bound build dir & conflict warning.
        let note = describe_header_inference(
            Path::new(r"E:\proj\Inc\board.h"),
            Some("Debug"),
            Some("app.elf"),
            Some(&ws.join("build").join("debug")),
            &["shared.c".to_string()],
        )
        .expect("header note");
        assert!(note.summary.contains("Preset=Debug / 目标=app.elf"));
        assert!(note.summary.contains("1 个多命令冲突文件"));
    }

    #[test]
    fn parses_references_capability_and_response() {
        let caps = parse_server_feature_capabilities(&serde_json::json!({
            "definitionProvider": true,
            "referencesProvider": { "workDoneProgress": true }
        }));
        assert!(caps.definition_supported);
        assert!(caps.references_supported);

        let params =
            build_references_params("file:///E:/demo/main.c", LspPosition::new(4, 8), true);
        assert_eq!(params["context"]["includeDeclaration"], Value::Bool(true));

        let parsed = parse_references_response(&serde_json::json!([
            {
                "uri": "file:///E:/demo/main.c",
                "range": {
                    "start": { "line": 4, "character": 8 },
                    "end": { "line": 4, "character": 15 }
                }
            },
            {
                "uri": "file:///E:/demo/board.h",
                "range": {
                    "start": { "line": 10, "character": 2 },
                    "end": { "line": 10, "character": 9 }
                }
            }
        ]))
        .expect("references parsed");
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].target_range.start, LspPosition::new(4, 8));
        assert_eq!(parsed[1].target_range.start, LspPosition::new(10, 2));
        assert!(parse_references_response(&Value::Null).unwrap().is_empty());
    }
}
