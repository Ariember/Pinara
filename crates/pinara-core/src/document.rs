use std::fmt;
use std::path::PathBuf;

use encoding_rs::{EncoderResult, GB18030, GBK, UTF_16BE, UTF_16LE};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::PinaraError;
use crate::workspace::{FilePathKey, strip_windows_verbatim_prefix};

/// Describes an external filesystem change detected on an open document.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ExternalChangeKind {
    #[default]
    None,
    /// File bytes on disk differ from the document's last loaded/saved fingerprint.
    Modified,
    /// File was deleted, moved, or renamed away from its watched path.
    DeletedOrRenamed,
}

impl ExternalChangeKind {
    pub fn is_active(self) -> bool {
        !matches!(self, Self::None)
    }
}

const UTF8_BOM: &[u8] = &[0xEF, 0xBB, 0xBF];
const UTF16_LE_BOM: &[u8] = &[0xFF, 0xFE];
const UTF16_BE_BOM: &[u8] = &[0xFE, 0xFF];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DocumentId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TextEncoding {
    Utf8 { bom: bool },
    Gbk,
    Gb18030,
    Utf16Le { bom: bool },
    Utf16Be { bom: bool },
}

impl TextEncoding {
    /// Encodings offered in UI pickers for explicit reopen/conversion.
    pub const ALL_SUPPORTED: &'static [TextEncoding] = &[
        Self::Utf8 { bom: false },
        Self::Utf8 { bom: true },
        Self::Gbk,
        Self::Gb18030,
        Self::Utf16Le { bom: true },
        Self::Utf16Be { bom: true },
    ];

    /// New files always default to UTF-8 without BOM.
    pub fn default_new_file() -> Self {
        Self::Utf8 { bom: false }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Utf8 { bom: false } => "UTF-8",
            Self::Utf8 { bom: true } => "UTF-8 (BOM)",
            Self::Gbk => "GBK",
            Self::Gb18030 => "GB18030",
            Self::Utf16Le { bom: true } => "UTF-16 LE (BOM)",
            Self::Utf16Le { bom: false } => "UTF-16 LE",
            Self::Utf16Be { bom: true } => "UTF-16 BE (BOM)",
            Self::Utf16Be { bom: false } => "UTF-16 BE",
        }
    }

    pub fn has_bom(self) -> bool {
        matches!(
            self,
            Self::Utf8 { bom: true } | Self::Utf16Le { bom: true } | Self::Utf16Be { bom: true }
        )
    }

    /// Language service (clangd) guarantee is scoped primarily to UTF-8 projects.
    pub fn is_utf8(self) -> bool {
        matches!(self, Self::Utf8 { .. })
    }

    pub fn lsp_compatibility_note(self) -> Option<&'static str> {
        if self.is_utf8() {
            None
        } else {
            Some(crate::tr!("core.document.lsp_non_utf8_note"))
        }
    }
}

impl fmt::Display for TextEncoding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LineEnding {
    Lf,
    CrLf,
    Mixed,
}

impl LineEnding {
    /// Default line ending for newly created untitled documents on the current platform.
    pub fn default_for_platform() -> Self {
        if cfg!(windows) { Self::CrLf } else { Self::Lf }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Lf => "LF",
            Self::CrLf => "CRLF",
            Self::Mixed => crate::tr!("core.document.mixed"),
        }
    }
}

impl fmt::Display for LineEnding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskFingerprint {
    pub byte_len: u64,
    pub sha256_hex: String,
}

impl DiskFingerprint {
    pub fn from_bytes(bytes: &[u8]) -> Self {
        Self {
            byte_len: bytes.len() as u64,
            sha256_hex: sha256_hex(bytes),
        }
    }
}

/// Non-content disk file state summary (permissions & modification timestamp).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskFileMetadata {
    pub read_only: bool,
    pub modified_unix_ms: Option<u64>,
}

/// Language service association state preserved on document metadata for LSP integration (L-02).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentLspBinding {
    pub synced_version: Option<u64>,
    pub utf8_compatible: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentMeta {
    pub id: DocumentId,
    pub path: PathBuf,
    pub path_key: FilePathKey,
    #[serde(default)]
    pub is_untitled: bool,
    pub encoding: TextEncoding,
    pub line_ending: LineEnding,
    pub version: u64,
    pub saved_version: u64,
    pub disk_fingerprint: DiskFingerprint,
    pub disk_metadata: DiskFileMetadata,
    pub external_change_detected: bool,
    #[serde(default)]
    pub external_change_kind: ExternalChangeKind,
    pub lsp_binding: DocumentLspBinding,
}

impl DocumentMeta {
    /// Constructs metadata for a newly created UTF-8 document before its first save.
    pub fn new_utf8(id: DocumentId, path: PathBuf, line_ending: LineEnding) -> Self {
        let cleaned = strip_windows_verbatim_prefix(&path);
        let path_key = FilePathKey::from_path(&cleaned);
        let encoding = TextEncoding::default_new_file();
        Self {
            id,
            path: cleaned,
            path_key,
            is_untitled: false,
            encoding,
            line_ending,
            version: 0,
            saved_version: 0,
            disk_fingerprint: DiskFingerprint::from_bytes(&[]),
            disk_metadata: DiskFileMetadata::default(),
            external_change_detected: false,
            external_change_kind: ExternalChangeKind::None,
            lsp_binding: DocumentLspBinding {
                synced_version: None,
                utf8_compatible: encoding.is_utf8(),
            },
        }
    }

    /// Constructs metadata for an in-memory untitled temporary document not yet saved to disk.
    pub fn new_untitled(id: DocumentId, display_name: String, line_ending: LineEnding) -> Self {
        let encoding = TextEncoding::default_new_file();
        Self {
            id,
            path: PathBuf::from(&display_name),
            path_key: FilePathKey::for_untitled(id),
            is_untitled: true,
            encoding,
            line_ending,
            version: 0,
            saved_version: 0,
            disk_fingerprint: DiskFingerprint::from_bytes(&[]),
            disk_metadata: DiskFileMetadata::default(),
            external_change_detected: false,
            external_change_kind: ExternalChangeKind::None,
            lsp_binding: DocumentLspBinding {
                synced_version: None,
                utf8_compatible: encoding.is_utf8(),
            },
        }
    }

    /// Returns a human-readable short file name (e.g. `main.c` or `Untitled-1`).
    pub fn display_name(&self) -> String {
        self.path
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| self.path.display().to_string())
    }

    pub fn is_dirty(&self) -> bool {
        self.version != self.saved_version
    }

    pub fn mark_edited(&mut self) -> u64 {
        self.version = self.version.saturating_add(1);
        self.version
    }

    pub fn mark_external_change(&mut self, kind: ExternalChangeKind) {
        self.external_change_kind = kind;
        self.external_change_detected = kind.is_active();
    }

    pub fn clear_external_change(&mut self) {
        self.external_change_kind = ExternalChangeKind::None;
        self.external_change_detected = false;
    }

    /// Apply completion of an asynchronous save for `saved_version`.
    /// Returns `true` if the document is now completely clean, `false` if newer edits exist.
    pub fn record_save_completed(
        &mut self,
        saved_version: u64,
        new_fingerprint: DiskFingerprint,
    ) -> bool {
        self.record_save_completed_with_metadata(
            saved_version,
            new_fingerprint,
            self.disk_metadata.clone(),
        )
    }

    /// Apply completion of an asynchronous save along with updated disk file metadata.
    pub fn record_save_completed_with_metadata(
        &mut self,
        saved_version: u64,
        new_fingerprint: DiskFingerprint,
        disk_metadata: DiskFileMetadata,
    ) -> bool {
        if saved_version >= self.saved_version && saved_version <= self.version {
            self.saved_version = saved_version;
            self.disk_fingerprint = new_fingerprint;
            self.disk_metadata = disk_metadata;
            self.clear_external_change();
        }
        !self.is_dirty()
    }

    /// Apply completion of an asynchronous Save As operation while preserving stable `DocumentId`.
    ///
    /// If the user kept editing after the Save As snapshot was captured (`self.version > saved_version`),
    /// the document keeps its new path/encoding/fingerprint but remains dirty so newer edits are never lost.
    pub fn record_save_as_completed(
        &mut self,
        saved_version: u64,
        new_path: PathBuf,
        new_encoding: TextEncoding,
        new_line_ending: LineEnding,
        new_fingerprint: DiskFingerprint,
        disk_metadata: DiskFileMetadata,
    ) -> bool {
        let cleaned = strip_windows_verbatim_prefix(&new_path);
        self.path_key = FilePathKey::from_path(&cleaned);
        self.path = cleaned;
        self.is_untitled = false;
        self.encoding = new_encoding;
        self.line_ending = new_line_ending;
        self.disk_fingerprint = new_fingerprint;
        self.disk_metadata = disk_metadata;
        self.clear_external_change();
        self.lsp_binding.utf8_compatible = new_encoding.is_utf8();
        self.lsp_binding.synced_version = None;

        if saved_version >= self.saved_version && saved_version <= self.version {
            self.saved_version = saved_version;
        }
        !self.is_dirty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedDocument {
    pub meta: DocumentMeta,
    /// LF-normalized text loaded into the live editor buffer.
    pub normalized_text: String,
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Detects a leading Byte Order Mark (BOM) and returns `(encoding, bom_byte_len)`.
pub fn detect_bom(raw_bytes: &[u8]) -> Option<(TextEncoding, usize)> {
    if raw_bytes.starts_with(UTF8_BOM) {
        Some((TextEncoding::Utf8 { bom: true }, UTF8_BOM.len()))
    } else if raw_bytes.starts_with(UTF16_LE_BOM) {
        Some((TextEncoding::Utf16Le { bom: true }, UTF16_LE_BOM.len()))
    } else if raw_bytes.starts_with(UTF16_BE_BOM) {
        Some((TextEncoding::Utf16Be { bom: true }, UTF16_BE_BOM.len()))
    } else {
        None
    }
}

pub fn detect_line_ending(text: &str) -> LineEnding {
    let mut crlf_count = 0usize;
    let mut lf_only_count = 0usize;
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\r' && i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
            crlf_count += 1;
            i += 2;
        } else if bytes[i] == b'\n' {
            lf_only_count += 1;
            i += 1;
        } else {
            i += 1;
        }
    }

    match (crlf_count, lf_only_count) {
        (0, 0) => LineEnding::Lf,
        (_, 0) => LineEnding::CrLf,
        (0, _) => LineEnding::Lf,
        (_, _) => LineEnding::Mixed,
    }
}

pub fn normalize_to_lf(text: &str) -> String {
    if !text.contains("\r\n") {
        return text.to_string();
    }
    text.replace("\r\n", "\n")
}

/// Decodes raw file bytes with BOM priority, falling back to strict UTF-8.
///
/// If no BOM is present and UTF-8 decoding fails, returns `PinaraError::InvalidUtf8` so the
/// caller/UI can let the user explicitly pick GBK / GB18030 / UTF-16 instead of guessing.
pub fn decode_document_auto(
    id: DocumentId,
    path: PathBuf,
    raw_bytes: &[u8],
) -> Result<LoadedDocument, PinaraError> {
    if let Some((bom_encoding, _)) = detect_bom(raw_bytes) {
        return decode_document_with_encoding(id, path, raw_bytes, bom_encoding);
    }
    decode_utf8_document(id, path, raw_bytes)
}

/// Decodes raw file bytes strictly as UTF-8 (with optional UTF-8 BOM).
pub fn decode_utf8_document(
    id: DocumentId,
    path: PathBuf,
    raw_bytes: &[u8],
) -> Result<LoadedDocument, PinaraError> {
    let cleaned_path = strip_windows_verbatim_prefix(&path);
    let (bom, content_bytes) = if let Some(rest) = raw_bytes.strip_prefix(UTF8_BOM) {
        (true, rest)
    } else {
        (false, raw_bytes)
    };

    let text = std::str::from_utf8(content_bytes).map_err(|err| PinaraError::InvalidUtf8 {
        path: cleaned_path.clone(),
        message: err.to_string(),
    })?;

    Ok(build_loaded_document(
        id,
        cleaned_path,
        raw_bytes,
        TextEncoding::Utf8 { bom },
        text,
    ))
}

/// Decodes raw file bytes strictly using the user-selected or BOM-detected `encoding`.
///
/// Never performs silent replacement with `U+FFFD`; malformed byte sequences return an error.
pub fn decode_document_with_encoding(
    id: DocumentId,
    path: PathBuf,
    raw_bytes: &[u8],
    encoding: TextEncoding,
) -> Result<LoadedDocument, PinaraError> {
    let cleaned_path = strip_windows_verbatim_prefix(&path);
    match encoding {
        TextEncoding::Utf8 { .. } => decode_utf8_document(id, cleaned_path, raw_bytes),
        TextEncoding::Gbk => {
            let decoded = GBK
                .decode_without_bom_handling_and_without_replacement(raw_bytes)
                .ok_or_else(|| PinaraError::DecodeFailed {
                    path: cleaned_path.clone(),
                    encoding: encoding.label().to_string(),
                    message: crate::tr!("core.document.invalid_gbk_bytes").to_string(),
                })?;
            Ok(build_loaded_document(
                id,
                cleaned_path,
                raw_bytes,
                TextEncoding::Gbk,
                &decoded,
            ))
        }
        TextEncoding::Gb18030 => {
            let decoded = GB18030
                .decode_without_bom_handling_and_without_replacement(raw_bytes)
                .ok_or_else(|| PinaraError::DecodeFailed {
                    path: cleaned_path.clone(),
                    encoding: encoding.label().to_string(),
                    message: crate::tr!("core.document.invalid_gb18030_bytes").to_string(),
                })?;
            Ok(build_loaded_document(
                id,
                cleaned_path,
                raw_bytes,
                TextEncoding::Gb18030,
                &decoded,
            ))
        }
        TextEncoding::Utf16Le { .. } => {
            let (bom, content_bytes) = if let Some(rest) = raw_bytes.strip_prefix(UTF16_LE_BOM) {
                (true, rest)
            } else {
                (false, raw_bytes)
            };
            if !content_bytes.len().is_multiple_of(2) {
                return Err(PinaraError::DecodeFailed {
                    path: cleaned_path,
                    encoding: TextEncoding::Utf16Le { bom }.label().to_string(),
                    message: crate::tr!(
                        "core.document.invalid_utf16le_odd_length",
                        len = content_bytes.len()
                    ),
                });
            }
            let decoded = UTF_16LE
                .decode_without_bom_handling_and_without_replacement(content_bytes)
                .ok_or_else(|| PinaraError::DecodeFailed {
                    path: cleaned_path.clone(),
                    encoding: TextEncoding::Utf16Le { bom }.label().to_string(),
                    message: crate::tr!("core.document.unpaired_utf16_surrogate").to_string(),
                })?;
            Ok(build_loaded_document(
                id,
                cleaned_path,
                raw_bytes,
                TextEncoding::Utf16Le { bom },
                &decoded,
            ))
        }
        TextEncoding::Utf16Be { .. } => {
            let (bom, content_bytes) = if let Some(rest) = raw_bytes.strip_prefix(UTF16_BE_BOM) {
                (true, rest)
            } else {
                (false, raw_bytes)
            };
            if !content_bytes.len().is_multiple_of(2) {
                return Err(PinaraError::DecodeFailed {
                    path: cleaned_path,
                    encoding: TextEncoding::Utf16Be { bom }.label().to_string(),
                    message: crate::tr!(
                        "core.document.invalid_utf16be_odd_length",
                        len = content_bytes.len()
                    ),
                });
            }
            let decoded = UTF_16BE
                .decode_without_bom_handling_and_without_replacement(content_bytes)
                .ok_or_else(|| PinaraError::DecodeFailed {
                    path: cleaned_path.clone(),
                    encoding: TextEncoding::Utf16Be { bom }.label().to_string(),
                    message: crate::tr!("core.document.unpaired_utf16_surrogate").to_string(),
                })?;
            Ok(build_loaded_document(
                id,
                cleaned_path,
                raw_bytes,
                TextEncoding::Utf16Be { bom },
                &decoded,
            ))
        }
    }
}

fn build_loaded_document(
    id: DocumentId,
    cleaned_path: PathBuf,
    raw_bytes: &[u8],
    encoding: TextEncoding,
    decoded_text: &str,
) -> LoadedDocument {
    let line_ending = detect_line_ending(decoded_text);
    let normalized_text = normalize_to_lf(decoded_text);
    let disk_fingerprint = DiskFingerprint::from_bytes(raw_bytes);
    let path_key = FilePathKey::from_path(&cleaned_path);

    LoadedDocument {
        meta: DocumentMeta {
            id,
            path: cleaned_path,
            path_key,
            is_untitled: false,
            encoding,
            line_ending,
            version: 0,
            saved_version: 0,
            disk_fingerprint,
            disk_metadata: DiskFileMetadata::default(),
            external_change_detected: false,
            external_change_kind: ExternalChangeKind::None,
            lsp_binding: DocumentLspBinding {
                synced_version: None,
                utf8_compatible: encoding.is_utf8(),
            },
        },
        normalized_text,
    }
}

/// Checks whether `editor_text` can be losslessly represented in `encoding` without writing to disk.
pub fn check_lossless_encoding(
    editor_text: &str,
    encoding: TextEncoding,
) -> Result<(), PinaraError> {
    let lf_text = normalize_to_lf(editor_text);
    match encoding {
        TextEncoding::Utf8 { .. } | TextEncoding::Utf16Le { .. } | TextEncoding::Utf16Be { .. } => {
            Ok(())
        }
        TextEncoding::Gbk => encode_with_encoding_rs(&lf_text, GBK, encoding).map(|_| ()),
        TextEncoding::Gb18030 => encode_with_encoding_rs(&lf_text, GB18030, encoding).map(|_| ()),
    }
}

/// Encodes `editor_text` into exact on-disk bytes for `encoding` and `line_ending`.
///
/// - Rejects `LineEnding::Mixed` to prevent silent line-ending rewrites.
/// - Performs strict lossless encoding for GBK / GB18030 (never silently substitutes `?` or HTML entities).
pub fn encode_document_bytes(
    editor_text: &str,
    encoding: TextEncoding,
    line_ending: LineEnding,
) -> Result<Vec<u8>, PinaraError> {
    if line_ending == LineEnding::Mixed {
        return Err(PinaraError::MixedLineEndingsRequiresChoice);
    }

    let lf_text = normalize_to_lf(editor_text);
    let converted = match line_ending {
        LineEnding::Lf => lf_text,
        LineEnding::CrLf => lf_text.replace('\n', "\r\n"),
        LineEnding::Mixed => unreachable!(),
    };

    match encoding {
        TextEncoding::Utf8 { bom } => {
            let mut out =
                Vec::with_capacity(converted.len() + if bom { UTF8_BOM.len() } else { 0 });
            if bom {
                out.extend_from_slice(UTF8_BOM);
            }
            out.extend_from_slice(converted.as_bytes());
            Ok(out)
        }
        TextEncoding::Utf16Le { bom } => {
            let mut out = Vec::with_capacity(
                converted.len().saturating_mul(2) + if bom { UTF16_LE_BOM.len() } else { 0 },
            );
            if bom {
                out.extend_from_slice(UTF16_LE_BOM);
            }
            for unit in converted.encode_utf16() {
                out.extend_from_slice(&unit.to_le_bytes());
            }
            Ok(out)
        }
        TextEncoding::Utf16Be { bom } => {
            let mut out = Vec::with_capacity(
                converted.len().saturating_mul(2) + if bom { UTF16_BE_BOM.len() } else { 0 },
            );
            if bom {
                out.extend_from_slice(UTF16_BE_BOM);
            }
            for unit in converted.encode_utf16() {
                out.extend_from_slice(&unit.to_be_bytes());
            }
            Ok(out)
        }
        TextEncoding::Gbk => encode_with_encoding_rs(&converted, GBK, encoding),
        TextEncoding::Gb18030 => encode_with_encoding_rs(&converted, GB18030, encoding),
    }
}

fn encode_with_encoding_rs(
    text: &str,
    rs_encoding: &'static encoding_rs::Encoding,
    encoding: TextEncoding,
) -> Result<Vec<u8>, PinaraError> {
    let mut encoder = rs_encoding.new_encoder();
    let initial_cap = encoder
        .max_buffer_length_from_utf8_without_replacement(text.len())
        .unwrap_or_else(|| text.len().saturating_mul(4).saturating_add(16));
    let mut out = Vec::with_capacity(initial_cap);
    let mut offset = 0usize;

    loop {
        let slice = &text[offset..];
        let needed = encoder
            .max_buffer_length_from_utf8_without_replacement(slice.len())
            .unwrap_or(16);
        out.reserve(needed);

        let (result, read) =
            encoder.encode_from_utf8_to_vec_without_replacement(slice, &mut out, true);
        offset += read;

        match result {
            EncoderResult::InputEmpty => return Ok(out),
            EncoderResult::OutputFull => continue,
            EncoderResult::Unmappable(ch) => {
                let char_byte_offset = offset.saturating_sub(ch.len_utf8());
                let (line, column) = line_and_column_at_byte_offset(text, char_byte_offset);
                return Err(PinaraError::LossyEncoding {
                    encoding: encoding.label().to_string(),
                    offending_char: ch,
                    line,
                    column,
                });
            }
        }
    }
}

fn line_and_column_at_byte_offset(text: &str, byte_offset: usize) -> (usize, usize) {
    let clamped = byte_offset.min(text.len());
    let prefix = &text[..clamped];
    let mut line = 1usize;
    let mut col = 1usize;
    for ch in prefix.chars() {
        if ch == '\n' {
            line += 1;
            col = 1;
        } else if ch != '\r' {
            col += 1;
        }
    }
    (line, col)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crlf_utf8_chinese_roundtrip_is_lossless() {
        let raw = "/* 中文注释 🚀 */\r\nint main(void) {\r\n    return 0;\r\n}\r\n".as_bytes();
        let loaded = decode_utf8_document(DocumentId(1), PathBuf::from("main.c"), raw)
            .expect("decode UTF-8 CRLF");

        assert_eq!(loaded.meta.line_ending, LineEnding::CrLf);
        assert_eq!(loaded.meta.encoding, TextEncoding::Utf8 { bom: false });
        assert!(loaded.meta.lsp_binding.utf8_compatible);
        assert!(!loaded.normalized_text.contains("\r\n"));
        assert!(!loaded.meta.is_dirty());

        let encoded = encode_document_bytes(
            &loaded.normalized_text,
            loaded.meta.encoding,
            loaded.meta.line_ending,
        )
        .expect("encode UTF-8 CRLF");

        assert_eq!(encoded, raw);
    }

    #[test]
    fn utf8_bom_and_lf_preserved() {
        let mut raw = vec![0xEF, 0xBB, 0xBF];
        raw.extend_from_slice("/* 字符编码 */\nint x = 1;\n".as_bytes());

        let loaded =
            decode_document_auto(DocumentId(2), PathBuf::from("bom.c"), &raw).expect("decode BOM");
        assert_eq!(loaded.meta.encoding, TextEncoding::Utf8 { bom: true });
        assert_eq!(loaded.meta.line_ending, LineEnding::Lf);

        let encoded = encode_document_bytes(
            &loaded.normalized_text,
            loaded.meta.encoding,
            loaded.meta.line_ending,
        )
        .expect("encode BOM");
        assert_eq!(encoded, raw);
    }

    #[test]
    fn utf16_le_and_be_bom_auto_detected_and_roundtripped() {
        let text = "/* 固件 STM32 🚀 */\r\nint led = 1;\r\n";

        let le_bytes =
            encode_document_bytes(text, TextEncoding::Utf16Le { bom: true }, LineEnding::CrLf)
                .expect("encode UTF-16 LE");
        assert!(le_bytes.starts_with(&[0xFF, 0xFE]));
        let loaded_le = decode_document_auto(DocumentId(10), PathBuf::from("le.c"), &le_bytes)
            .expect("auto decode UTF-16 LE BOM");
        assert_eq!(loaded_le.meta.encoding, TextEncoding::Utf16Le { bom: true });
        assert_eq!(loaded_le.meta.line_ending, LineEnding::CrLf);
        assert!(!loaded_le.meta.lsp_binding.utf8_compatible);
        assert_eq!(
            encode_document_bytes(
                &loaded_le.normalized_text,
                loaded_le.meta.encoding,
                loaded_le.meta.line_ending,
            )
            .expect("re-encode UTF-16 LE"),
            le_bytes
        );

        let be_bytes =
            encode_document_bytes(text, TextEncoding::Utf16Be { bom: true }, LineEnding::Lf)
                .expect("encode UTF-16 BE");
        assert!(be_bytes.starts_with(&[0xFE, 0xFF]));
        let loaded_be = decode_document_auto(DocumentId(11), PathBuf::from("be.c"), &be_bytes)
            .expect("auto decode UTF-16 BE BOM");
        assert_eq!(loaded_be.meta.encoding, TextEncoding::Utf16Be { bom: true });
        assert_eq!(loaded_be.meta.line_ending, LineEnding::Lf);
        assert_eq!(
            encode_document_bytes(
                &loaded_be.normalized_text,
                loaded_be.meta.encoding,
                loaded_be.meta.line_ending,
            )
            .expect("re-encode UTF-16 BE"),
            be_bytes
        );
    }

    #[test]
    fn explicit_gbk_roundtrip_and_lossy_rejection() {
        let gbk_source = "/* 串口初始化：中文注释 */\r\nint uart_init(void) { return 0; }\r\n";
        let gbk_bytes = encode_document_bytes(gbk_source, TextEncoding::Gbk, LineEnding::CrLf)
            .expect("encode valid GBK");

        // Auto-decode must NOT guess GBK silently; it fails with InvalidUtf8 so UI asks user
        let auto_err = decode_document_auto(DocumentId(20), PathBuf::from("gbk.c"), &gbk_bytes)
            .expect_err("auto decode must require explicit GBK selection");
        assert!(matches!(auto_err, PinaraError::InvalidUtf8 { .. }));

        // Explicit GBK decode succeeds losslessly and marks LSP compatibility note
        let loaded = decode_document_with_encoding(
            DocumentId(20),
            PathBuf::from("gbk.c"),
            &gbk_bytes,
            TextEncoding::Gbk,
        )
        .expect("explicit GBK decode");
        assert_eq!(loaded.meta.encoding, TextEncoding::Gbk);
        assert_eq!(loaded.meta.line_ending, LineEnding::CrLf);
        assert!(!loaded.meta.lsp_binding.utf8_compatible);
        assert!(loaded.meta.encoding.lsp_compatibility_note().is_some());
        assert_eq!(loaded.normalized_text, gbk_source.replace("\r\n", "\n"));

        // Re-encoding unmodified GBK text matches exact original bytes
        let reencoded = encode_document_bytes(
            &loaded.normalized_text,
            loaded.meta.encoding,
            loaded.meta.line_ending,
        )
        .expect("lossless GBK re-encode");
        assert_eq!(reencoded, gbk_bytes);

        // Adding an emoji unmappable in GBK MUST fail loudly instead of silently substituting
        let with_emoji = format!("{}// 新增火箭 🚀\n", loaded.normalized_text);
        let lossy_err = encode_document_bytes(&with_emoji, TextEncoding::Gbk, LineEnding::CrLf)
            .expect_err("GBK must reject unmappable emoji");
        match lossy_err {
            PinaraError::LossyEncoding {
                encoding,
                offending_char,
                line,
                column,
            } => {
                assert_eq!(encoding, "GBK");
                assert_eq!(offending_char, '🚀');
                assert_eq!(line, 3);
                assert_eq!(column, 9);
            }
            other => panic!("expected LossyEncoding, got {other:?}"),
        }

        // Converting to UTF-8 or GB18030 succeeds losslessly
        assert!(check_lossless_encoding(&with_emoji, TextEncoding::Utf8 { bom: false }).is_ok());
        assert!(check_lossless_encoding(&with_emoji, TextEncoding::Gb18030).is_ok());
    }

    #[test]
    fn mixed_line_endings_refuse_silent_rewrite() {
        let raw = b"line1\r\nline2\nline3\r\n";
        let loaded = decode_utf8_document(DocumentId(3), PathBuf::from("mixed.c"), raw)
            .expect("decode mixed");
        assert_eq!(loaded.meta.line_ending, LineEnding::Mixed);

        let err = encode_document_bytes(
            &loaded.normalized_text,
            loaded.meta.encoding,
            loaded.meta.line_ending,
        )
        .expect_err("mixed line endings must require explicit choice");
        assert!(matches!(err, PinaraError::MixedLineEndingsRequiresChoice));
    }

    #[test]
    fn invalid_utf8_rejected() {
        let raw = &[0xFF, 0xFE, 0x80];
        let err = decode_utf8_document(DocumentId(4), PathBuf::from("bad.c"), raw)
            .expect_err("invalid utf8 must fail");
        assert!(matches!(err, PinaraError::InvalidUtf8 { .. }));

        // Odd-length UTF-16 LE after BOM must also fail cleanly instead of panicking or substituting
        let err_utf16 = decode_document_auto(DocumentId(4), PathBuf::from("bad16.c"), raw)
            .expect_err("odd-length UTF-16 LE must fail");
        assert!(matches!(err_utf16, PinaraError::DecodeFailed { .. }));
    }

    #[test]
    fn late_save_completion_never_clears_newer_edits() {
        let raw = b"int a = 1;\r\n";
        let mut doc = decode_utf8_document(DocumentId(5), PathBuf::from("ver.c"), raw)
            .expect("decode")
            .meta;

        let v1 = doc.mark_edited();
        assert_eq!(v1, 1);
        assert!(doc.is_dirty());

        // User keeps typing while v1 save is in flight
        let v2 = doc.mark_edited();
        assert_eq!(v2, 2);

        let clean = doc.record_save_completed(v1, DiskFingerprint::from_bytes(b"int a = 2;\r\n"));
        assert!(!clean, "document must stay dirty because v2 > v1");
        assert!(doc.is_dirty());
        assert_eq!(doc.saved_version, v1);

        let clean_after_v2 =
            doc.record_save_completed(v2, DiskFingerprint::from_bytes(b"int a = 3;\r\n"));
        assert!(clean_after_v2);
        assert!(!doc.is_dirty());
    }

    #[test]
    fn save_as_preserves_document_id_and_handles_concurrent_edits() {
        let mut doc =
            decode_utf8_document(DocumentId(77), PathBuf::from(r"E:\p\old.c"), b"int x;\n")
                .expect("decode")
                .meta;
        let v1 = doc.mark_edited();
        let v2 = doc.mark_edited();

        // Save As captured v1, while user already made v2 before write completed
        let clean = doc.record_save_as_completed(
            v1,
            PathBuf::from(r"E:\p\new_utf8.c"),
            TextEncoding::Utf8 { bom: true },
            LineEnding::CrLf,
            DiskFingerprint::from_bytes(b"\xEF\xBB\xBFint x = 1;\r\n"),
            DiskFileMetadata {
                read_only: false,
                modified_unix_ms: Some(1_700_000_000_000),
            },
        );
        assert_eq!(doc.id, DocumentId(77), "DocumentId must stay stable");
        assert_eq!(doc.path, PathBuf::from(r"E:\p\new_utf8.c"));
        assert_eq!(doc.encoding, TextEncoding::Utf8 { bom: true });
        assert_eq!(doc.line_ending, LineEnding::CrLf);
        assert!(!clean, "newer v2 edit must keep document dirty");
        assert!(doc.is_dirty());
        assert_eq!(doc.saved_version, v1);
        assert_eq!(doc.version, v2);
    }
}
