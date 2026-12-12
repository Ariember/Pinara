use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::UNIX_EPOCH;

use pinara_core::{
    DiskFileMetadata, DiskFingerprint, DocumentId, FilePathKey, LineEnding, LoadedDocument,
    PinaraError, TextEncoding, decode_document_auto, decode_document_with_encoding,
    encode_document_bytes,
};
use tokio::io::AsyncWriteExt as _;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaveResult {
    pub path: PathBuf,
    pub fingerprint: DiskFingerprint,
    pub disk_metadata: DiskFileMetadata,
}

pub async fn read_disk_metadata(path: &Path) -> DiskFileMetadata {
    let Ok(meta) = tokio::fs::metadata(path).await else {
        return DiskFileMetadata::default();
    };
    let read_only = meta.permissions().readonly();
    let modified_unix_ms = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis().min(u128::from(u64::MAX)) as u64);
    DiskFileMetadata {
        read_only,
        modified_unix_ms,
    }
}

/// Reads and decodes a document on the async runtime (never blocks UI threads).
///
/// - When `explicit_encoding` is `None`: detects BOM first (UTF-8 / UTF-16 LE / UTF-16 BE),
///   then falls back to strict UTF-8. Non-UTF-8 files without BOM return `PinaraError::InvalidUtf8`
///   so the UI can ask the user to explicitly pick GBK / GB18030 / UTF-16.
/// - When `explicit_encoding` is `Some(enc)`: decodes strictly using `enc` without silent replacement.
pub async fn load_document(
    id: DocumentId,
    path: PathBuf,
    explicit_encoding: Option<TextEncoding>,
) -> Result<LoadedDocument, PinaraError> {
    let normalized_path = crate::workspace::normalize_existing_path(&path).await;
    let raw = tokio::fs::read(&normalized_path)
        .await
        .map_err(|source| PinaraError::FileIo {
            path: normalized_path.clone(),
            source,
        })?;
    let disk_metadata = read_disk_metadata(&normalized_path).await;

    let mut loaded = match explicit_encoding {
        Some(enc) => decode_document_with_encoding(id, normalized_path, &raw, enc)?,
        None => decode_document_auto(id, normalized_path, &raw)?,
    };
    loaded.meta.disk_metadata = disk_metadata;
    Ok(loaded)
}

/// Reads and decodes a UTF-8 (or BOM-tagged) document on the async runtime.
pub async fn load_utf8_document(
    id: DocumentId,
    path: PathBuf,
) -> Result<LoadedDocument, PinaraError> {
    load_document(id, path, None).await
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SaveCondition {
    New,
    Unchanged(DiskFingerprint),
    Overwrite,
}

impl SaveCondition {
    pub async fn capture(path: &Path) -> Result<Self, PinaraError> {
        match tokio::fs::read(path).await {
            Ok(bytes) => Ok(Self::Unchanged(DiskFingerprint::from_bytes(&bytes))),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Self::New),
            Err(source) => Err(PinaraError::FileIo {
                path: path.to_owned(),
                source,
            }),
        }
    }
}

/// Atomically writes `editor_text` to `path` via a same-directory temporary file.
///
/// - Validates lossless encoding and rejects `LineEnding::Mixed` BEFORE touching disk.
/// - If `expected_fingerprint` is provided and the file on disk has changed externally,
///   returns `PinaraError::ExternalFileModified` without overwriting.
/// - On any I/O failure (including read-only or locked target files), leaves the original file
///   intact and removes the temporary file.
pub async fn save_document_atomic(
    path: &Path,
    expected_fingerprint: Option<&DiskFingerprint>,
    editor_text: &str,
    encoding: TextEncoding,
    line_ending: LineEnding,
) -> Result<SaveResult, PinaraError> {
    let condition = expected_fingerprint
        .cloned()
        .map_or(SaveCondition::Overwrite, SaveCondition::Unchanged);
    save_document_checked(path, condition, editor_text, encoding, line_ending).await
}

pub async fn save_document_checked(
    path: &Path,
    condition: SaveCondition,
    editor_text: &str,
    encoding: TextEncoding,
    line_ending: LineEnding,
) -> Result<SaveResult, PinaraError> {
    let encoded = encode_document_bytes(editor_text, encoding, line_ending)?;
    write_bytes_checked(path, &encoded, condition).await?;

    let normalized_path = crate::workspace::normalize_existing_path(path).await;
    let disk_metadata = read_disk_metadata(&normalized_path).await;
    Ok(SaveResult {
        path: normalized_path,
        fingerprint: DiskFingerprint::from_bytes(&encoded),
        disk_metadata,
    })
}

pub(crate) async fn create_dir_all(dir: &Path) -> Result<(), PinaraError> {
    tokio::fs::create_dir_all(dir)
        .await
        .map_err(|source| PinaraError::FileIo {
            path: dir.to_owned(),
            source,
        })
}

/// Stage bytes beside the destination. The caller must replace or remove the staged file.
pub(crate) async fn stage_bytes(path: &Path, bytes: &[u8]) -> Result<PathBuf, PinaraError> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("document");
    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent.join(format!(
        ".{file_name}.pinara-tmp-{}-{seq}",
        std::process::id()
    ));

    let mut tmp_file = tokio::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&tmp_path)
        .await
        .map_err(|source| PinaraError::FileIo {
            path: tmp_path.clone(),
            source,
        })?;
    let write_res: Result<(), std::io::Error> = async {
        tmp_file.write_all(bytes).await?;
        tmp_file.flush().await?;
        tmp_file.sync_all().await?;
        drop(tmp_file);
        Ok(())
    }
    .await;

    if let Err(source) = write_res {
        let _ = tokio::fs::remove_file(&tmp_path).await;
        return Err(PinaraError::FileIo {
            path: tmp_path,
            source,
        });
    }
    Ok(tmp_path)
}

pub(crate) async fn write_bytes_atomic(
    path: &Path,
    bytes: &[u8],
    expected: Option<&DiskFingerprint>,
) -> Result<(), PinaraError> {
    write_bytes_checked(
        path,
        bytes,
        expected
            .cloned()
            .map_or(SaveCondition::Overwrite, SaveCondition::Unchanged),
    )
    .await
}

async fn write_bytes_checked(
    path: &Path,
    bytes: &[u8],
    condition: SaveCondition,
) -> Result<(), PinaraError> {
    let tmp_path = stage_bytes(path, bytes).await?;
    let src = tmp_path.clone();
    let dest = path.to_path_buf();
    let replace_res =
        tokio::task::spawn_blocking(move || replace_staged_document(&src, &dest, condition))
            .await
            .map_err(|err| PinaraError::FileIo {
                path: path.to_path_buf(),
                source: std::io::Error::other(err),
            })
            .and_then(|result| result);
    if let Err(err) = replace_res {
        let _ = tokio::fs::remove_file(&tmp_path).await;
        return Err(err);
    }
    Ok(())
}

// Check after the temporary file is synced, without yielding between the check and replace.
// External writers can still race the final OS call.
fn replace_staged_document(
    staged: &Path,
    path: &Path,
    condition: SaveCondition,
) -> Result<(), PinaraError> {
    let io_error = |source| PinaraError::FileIo {
        path: path.to_owned(),
        source,
    };
    if condition == SaveCondition::New {
        #[cfg(windows)]
        let published = crate::platform::windows::move_file_atomic(staged, path, false);
        #[cfg(not(windows))]
        let published = std::fs::hard_link(staged, path).map(|()| {
            let _ = std::fs::remove_file(staged);
        });
        return published.map_err(|err| match err.kind() {
            std::io::ErrorKind::AlreadyExists => PinaraError::ExternalFileModified {
                path: path.to_owned(),
            },
            _ => io_error(err),
        });
    }
    if let SaveCondition::Unchanged(expected) = condition {
        let matches = match std::fs::read(path) {
            Ok(bytes) => DiskFingerprint::from_bytes(&bytes) == expected,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
            Err(err) => return Err(io_error(err)),
        };
        if !matches {
            return Err(PinaraError::ExternalFileModified {
                path: path.to_owned(),
            });
        }
    }
    replace_file(staged, path).map_err(io_error)
}

/// Backward-compatible wrapper returning only the new `DiskFingerprint`.
pub async fn save_utf8_document_atomic(
    path: &Path,
    expected_fingerprint: Option<&DiskFingerprint>,
    editor_text: &str,
    encoding: TextEncoding,
    line_ending: LineEnding,
) -> Result<DiskFingerprint, PinaraError> {
    save_document_atomic(
        path,
        expected_fingerprint,
        editor_text,
        encoding,
        line_ending,
    )
    .await
    .map(|res| res.fingerprint)
}

/// Resolve the destination before reserving it in the tab strip. New files inherit
/// the canonical directory, including when reached through a junction.
pub async fn resolve_save_target(path: &Path) -> Result<PathBuf, PinaraError> {
    let io_error = |source| PinaraError::FileIo {
        path: path.to_owned(),
        source,
    };
    let resolved = match tokio::fs::canonicalize(path).await {
        Ok(path) => path,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            let Some(name) = path.file_name() else {
                return Err(io_error(err));
            };
            let parent = path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            tokio::fs::canonicalize(parent)
                .await
                .map_err(io_error)?
                .join(name)
        }
        Err(err) => return Err(io_error(err)),
    };
    Ok(pinara_core::strip_windows_verbatim_prefix(&resolved))
}

/// Atomically saves a document to `target_path` (Save As), preserving strict lossless encoding
/// and line-ending checks.
///
/// If `target_path` resolves to the same file as `current_path`, `expected_fingerprint_if_same_path`
/// is still verified to prevent silently overwriting external modifications.
pub async fn save_document_as_atomic(
    target_path: &Path,
    current_path: &Path,
    expected_fingerprint_if_same_path: Option<&DiskFingerprint>,
    editor_text: &str,
    encoding: TextEncoding,
    line_ending: LineEnding,
) -> Result<SaveResult, PinaraError> {
    let norm_current = crate::workspace::normalize_existing_path(current_path).await;
    let norm_target = resolve_save_target(target_path).await?;

    let same_file = FilePathKey::from_path(&norm_current) == FilePathKey::from_path(&norm_target);
    let expected = if same_file {
        expected_fingerprint_if_same_path
            .cloned()
            .map_or(SaveCondition::Overwrite, SaveCondition::Unchanged)
    } else {
        SaveCondition::capture(&norm_target).await?
    };

    save_document_checked(&norm_target, expected, editor_text, encoding, line_ending).await
}

#[cfg(windows)]
pub(crate) fn replace_file(src: &Path, dest: &Path) -> std::io::Result<()> {
    crate::platform::windows::replace_file_atomic(src, dest)
}

#[cfg(not(windows))]
pub(crate) fn replace_file(src: &Path, dest: &Path) -> std::io::Result<()> {
    std::fs::rename(src, dest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_test_dir(prefix: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("pinara-{prefix}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    fn count_temp_files(dir: &Path) -> usize {
        std::fs::read_dir(dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().contains(".pinara-tmp-"))
            .count()
    }

    #[test]
    fn external_edit_after_staging_prevents_replacement() {
        let dir = unique_test_dir("late-edit");
        let file = dir.join("main.c");
        let staged = dir.join("staged");
        std::fs::write(&file, "old").unwrap();
        let expected = DiskFingerprint::from_bytes(b"old");
        std::fs::write(&staged, "editor").unwrap();
        std::fs::write(&file, "external").unwrap();
        assert!(matches!(
            replace_staged_document(&staged, &file, SaveCondition::Unchanged(expected)),
            Err(PinaraError::ExternalFileModified { .. })
        ));
        assert_eq!(std::fs::read(&file).unwrap(), b"external");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn save_as_preserves_new_and_modified_destinations() {
        let dir = unique_test_dir("save-as-condition");
        let file = dir.join("dest.c");
        for original in [None, Some("first")] {
            if let Some(text) = original {
                std::fs::write(&file, text).unwrap();
            }
            let condition = SaveCondition::capture(&file).await.unwrap();
            std::fs::write(&file, "external").unwrap();
            let result = save_document_checked(
                &file,
                condition,
                "editor",
                TextEncoding::Utf8 { bom: false },
                LineEnding::Lf,
            )
            .await;
            assert!(matches!(
                result,
                Err(PinaraError::ExternalFileModified { .. })
            ));
            assert_eq!(std::fs::read(&file).unwrap(), b"external");
            assert_eq!(count_temp_files(&dir), 0);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn crlf_chinese_repeated_save_and_reopen_preserves_exact_bytes() {
        let dir = unique_test_dir("doc-io-中文 目录");
        let file = dir.join("stm32_main.c");
        let initial = "/* Pinara测试 */\r\nint main(void) {\r\n    return 0;\r\n}\r\n";
        tokio::fs::write(&file, initial.as_bytes())
            .await
            .expect("seed file");

        let mut loaded = load_utf8_document(DocumentId(1), file.clone())
            .await
            .expect("load initial");
        assert_eq!(loaded.meta.line_ending, LineEnding::CrLf);
        assert!(loaded.meta.disk_metadata.modified_unix_ms.is_some());
        assert!(!loaded.meta.disk_metadata.read_only);

        // First edit & save (simulating Enter inserting \n + Chinese comment)
        let edited_1 = format!("{}\n/* 第一次保存：中文与空格 */\n", loaded.normalized_text);
        let v1 = loaded.meta.mark_edited();
        let fp1 = save_utf8_document_atomic(
            &file,
            Some(&loaded.meta.disk_fingerprint),
            &edited_1,
            loaded.meta.encoding,
            loaded.meta.line_ending,
        )
        .await
        .expect("save #1");
        assert!(loaded.meta.record_save_completed(v1, fp1));

        // Second edit & save (repeated save)
        let edited_2 = format!("{edited_1}/* 第二次保存 */\n");
        let v2 = loaded.meta.mark_edited();
        let fp2 = save_utf8_document_atomic(
            &file,
            Some(&loaded.meta.disk_fingerprint),
            &edited_2,
            loaded.meta.encoding,
            loaded.meta.line_ending,
        )
        .await
        .expect("save #2");
        assert!(loaded.meta.record_save_completed(v2, fp2));

        // Close & reopen from disk
        let raw_on_disk = tokio::fs::read(&file).await.expect("read raw");
        let raw_str = std::str::from_utf8(&raw_on_disk).expect("valid utf8");
        assert!(raw_str.contains("第一次保存：中文与空格"));
        assert!(raw_str.contains("第二次保存"));
        assert!(
            !raw_str.replace("\r\n", "").contains('\n'),
            "saved file must remain pure CRLF with zero bare LF"
        );

        let reopened = load_utf8_document(DocumentId(2), file.clone())
            .await
            .expect("reopen");
        assert_eq!(reopened.meta.line_ending, LineEnding::CrLf);
        assert_eq!(reopened.normalized_text, edited_2);
        assert_eq!(count_temp_files(&dir), 0);

        let _ = tokio::fs::remove_dir_all(&dir).await;
    }

    #[tokio::test]
    async fn external_modification_blocks_silent_overwrite() {
        let dir = unique_test_dir("doc-conflict");
        let file = dir.join("conflict.c");
        tokio::fs::write(&file, b"int x = 1;\r\n")
            .await
            .expect("seed");

        let loaded = load_utf8_document(DocumentId(1), file.clone())
            .await
            .expect("load");

        // External tool modifies file on disk
        tokio::fs::write(&file, b"int x = 999;\r\n")
            .await
            .expect("external modify");

        let err = save_utf8_document_atomic(
            &file,
            Some(&loaded.meta.disk_fingerprint),
            "int x = 2;\n",
            loaded.meta.encoding,
            loaded.meta.line_ending,
        )
        .await
        .expect_err("must detect external modification");
        assert!(matches!(err, PinaraError::ExternalFileModified { .. }));

        // Original external content must remain intact
        let on_disk = tokio::fs::read(&file).await.expect("read");
        assert_eq!(on_disk, b"int x = 999;\r\n");
        tokio::fs::rename(&file, dir.join("renamed.c"))
            .await
            .unwrap();
        assert!(matches!(
            save_document_atomic(
                &file,
                Some(&loaded.meta.disk_fingerprint),
                "restore",
                loaded.meta.encoding,
                loaded.meta.line_ending
            )
            .await,
            Err(PinaraError::ExternalFileModified { .. })
        ));
        assert!(!file.exists());
        save_document_atomic(
            &file,
            None,
            "restore",
            loaded.meta.encoding,
            loaded.meta.line_ending,
        )
        .await
        .unwrap();
        assert_eq!(tokio::fs::read(&file).await.unwrap(), b"restore");
        assert_eq!(count_temp_files(&dir), 0);

        let _ = tokio::fs::remove_dir_all(&dir).await;
    }

    #[tokio::test]
    async fn gbk_open_lossless_save_lossy_rejection_and_save_as_utf8() {
        let dir = unique_test_dir("gbk-save-as");
        let gbk_file = dir.join("legacy_gbk.c");
        let initial_text = "/* Keil 旧工程 GBK 注释 */\r\nint adc_read(void) { return 42; }\r\n";
        let initial_bytes =
            encode_document_bytes(initial_text, TextEncoding::Gbk, LineEnding::CrLf)
                .expect("seed GBK bytes");
        tokio::fs::write(&gbk_file, &initial_bytes)
            .await
            .expect("write GBK file");

        // 1. Default open without explicit encoding fails with InvalidUtf8
        let err = load_document(DocumentId(1), gbk_file.clone(), None)
            .await
            .expect_err("GBK without explicit selection must not silently guess");
        assert!(matches!(err, PinaraError::InvalidUtf8 { .. }));

        // 2. Explicit GBK load succeeds
        let mut loaded = load_document(DocumentId(1), gbk_file.clone(), Some(TextEncoding::Gbk))
            .await
            .expect("explicit GBK load");
        assert_eq!(loaded.meta.encoding, TextEncoding::Gbk);
        assert_eq!(loaded.meta.line_ending, LineEnding::CrLf);

        // 3. Lossless GBK edit & atomic save preserves exact GBK + CRLF bytes
        let edited_gbk = format!("{}// 增加串口发送函数\n", loaded.normalized_text);
        let v1 = loaded.meta.mark_edited();
        let saved = save_document_atomic(
            &loaded.meta.path,
            Some(&loaded.meta.disk_fingerprint),
            &edited_gbk,
            loaded.meta.encoding,
            loaded.meta.line_ending,
        )
        .await
        .expect("lossless GBK save");
        assert!(loaded.meta.record_save_completed_with_metadata(
            v1,
            saved.fingerprint,
            saved.disk_metadata
        ));
        let gbk_disk_after_v1 = tokio::fs::read(&gbk_file).await.unwrap();
        assert_eq!(
            gbk_disk_after_v1,
            encode_document_bytes(&edited_gbk, TextEncoding::Gbk, LineEnding::CrLf).unwrap()
        );

        // 4. Adding an emoji unmappable in GBK must fail BEFORE touching disk, preserving v1 bytes
        let edited_emoji = format!("{edited_gbk}// 火箭标记 🚀\n");
        let lossy_err = save_document_atomic(
            &loaded.meta.path,
            Some(&loaded.meta.disk_fingerprint),
            &edited_emoji,
            TextEncoding::Gbk,
            LineEnding::CrLf,
        )
        .await
        .expect_err("lossy GBK save must fail");
        assert!(matches!(
            lossy_err,
            PinaraError::LossyEncoding {
                offending_char: '🚀',
                ..
            }
        ));
        assert_eq!(
            tokio::fs::read(&gbk_file).await.unwrap(),
            gbk_disk_after_v1,
            "original GBK file must stay byte-for-byte untouched on lossy error"
        );
        assert_eq!(count_temp_files(&dir), 0);

        // 5. Save As UTF-8 to a new path succeeds and leaves original GBK file untouched
        let utf8_file = dir.join("migrated_utf8.c");
        let save_as_res = save_document_as_atomic(
            &utf8_file,
            &loaded.meta.path,
            Some(&loaded.meta.disk_fingerprint),
            &edited_emoji,
            TextEncoding::Utf8 { bom: false },
            LineEnding::Lf,
        )
        .await
        .expect("save as UTF-8");
        assert_eq!(tokio::fs::read(&gbk_file).await.unwrap(), gbk_disk_after_v1);
        let new_raw = tokio::fs::read(&save_as_res.path).await.unwrap();
        assert_eq!(
            std::str::from_utf8(&new_raw).unwrap(),
            edited_emoji.replace("\r\n", "\n")
        );
        assert_eq!(count_temp_files(&dir), 0);

        let _ = tokio::fs::remove_dir_all(&dir).await;
    }

    #[tokio::test]
    async fn readonly_file_failure_preserves_original_and_cleans_temp_file() {
        let dir = unique_test_dir("readonly-fail");
        let file = dir.join("locked_ro.c");
        let original = b"const int VERSION = 1;\r\n";
        tokio::fs::write(&file, original).await.expect("seed");

        let mut perms = tokio::fs::metadata(&file).await.unwrap().permissions();
        perms.set_readonly(true);
        tokio::fs::set_permissions(&file, perms)
            .await
            .expect("mark readonly");

        let loaded = load_document(DocumentId(9), file.clone(), None)
            .await
            .expect("load readonly file");
        assert!(loaded.meta.disk_metadata.read_only);

        let err = save_document_atomic(
            &loaded.meta.path,
            Some(&loaded.meta.disk_fingerprint),
            "const int VERSION = 2;\n",
            loaded.meta.encoding,
            loaded.meta.line_ending,
        )
        .await
        .expect_err("saving over a read-only file on Windows must fail");
        assert!(matches!(err, PinaraError::FileIo { .. }));

        // Original bytes must be completely intact and zero temp files may remain
        assert_eq!(tokio::fs::read(&file).await.unwrap(), original);
        assert_eq!(count_temp_files(&dir), 0);

        // Clear readonly flag before temp dir cleanup
        let mut rw = tokio::fs::metadata(&file).await.unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        rw.set_readonly(false);
        let _ = tokio::fs::set_permissions(&file, rw).await;
        let _ = tokio::fs::remove_dir_all(&dir).await;
    }
}
