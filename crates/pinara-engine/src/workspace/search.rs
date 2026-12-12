//! Workspace full-text search (sidebar search view). Runs on a blocking worker thread,
//! honours `CancelToken`, skips binary/oversized files and respects `DirectoryFilter`.

use std::path::{Path, PathBuf};

use pinara_core::{
    DirectoryFilter, DocumentId, PinaraError, decode_document_auto, detect_bom,
    strip_windows_verbatim_prefix,
};

use crate::platform::decode_host_ansi;
use crate::process::CancelToken;

mod pattern;
pub use pattern::{TextReplacement, TextSearchPattern};
mod replacement;
pub use replacement::{MAX_REPLACEMENT_BYTES, expand_replacement_bounded};

#[derive(Debug, Clone)]
pub struct TextSearchOptions {
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub regular_expression: bool,
    /// Workspace-relative glob patterns. An empty list includes every path.
    pub include_globs: Vec<String>,
    pub exclude_globs: Vec<String>,
    pub filter: DirectoryFilter,
    pub max_matches: usize,
    pub max_file_bytes: u64,
}

impl Default for TextSearchOptions {
    fn default() -> Self {
        Self {
            case_sensitive: false,
            whole_word: false,
            regular_expression: false,
            include_globs: Vec::new(),
            exclude_globs: Vec::new(),
            filter: DirectoryFilter::default(),
            max_matches: 2_000,
            max_file_bytes: 2 * 1024 * 1024,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextSearchMatch {
    pub path: PathBuf,
    /// 1-based line number.
    pub line: u32,
    /// 1-based Unicode scalar (`char`) column of the match start.
    pub column: u32,
    /// Trimmed line text (truncated to a short preview).
    pub preview: String,
}

#[derive(Debug, Clone, Default)]
pub struct TextSearchResult {
    pub matches: Vec<TextSearchMatch>,
    pub files_scanned: usize,
    pub truncated: bool,
}

const PREVIEW_MAX_CHARS: usize = 160;

/// Searches decoded text under `root`, reporting each match at Unicode character positions.
pub async fn search_workspace_text(
    root: PathBuf,
    query: String,
    options: TextSearchOptions,
    cancel: CancelToken,
) -> Result<TextSearchResult, PinaraError> {
    tokio::task::spawn_blocking(move || search_blocking(&root, &query, &options, &cancel))
        .await
        .map_err(|e| {
            PinaraError::Cancelled(pinara_core::tr!("engine.io.search_task_aborted", err = e))
        })?
}

fn search_blocking(
    root: &Path,
    query: &str,
    options: &TextSearchOptions,
    cancel: &CancelToken,
) -> Result<TextSearchResult, PinaraError> {
    let mut result = TextSearchResult::default();
    let pattern = TextSearchPattern::compile(query, options)?;
    if query.is_empty() {
        return Ok(result);
    }

    let root = strip_windows_verbatim_prefix(root);
    let mut stack = vec![root.clone()];
    while let Some(dir) = stack.pop() {
        if cancel.is_cancelled() {
            return Err(PinaraError::Cancelled(
                pinara_core::tr!("engine.io.search_cancelled").to_string(),
            ));
        }
        let Ok(meta) = std::fs::symlink_metadata(&dir) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt as _;
            use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

            if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                continue;
            }
        }
        let Ok(read_dir) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut entries: Vec<_> = read_dir.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        let mut subdirs = Vec::new();
        for entry in entries {
            if cancel.is_cancelled() {
                return Err(PinaraError::Cancelled(
                    pinara_core::tr!("engine.io.search_cancelled").to_string(),
                ));
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let Ok(meta) = std::fs::symlink_metadata(entry.path()) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt as _;
                if meta.file_attributes()
                    & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT
                    != 0
                {
                    continue;
                }
            }
            let is_dir = meta.is_dir();
            if options
                .filter
                .should_skip(&name, is_dir, super::is_hidden_metadata(&meta))
            {
                continue;
            }
            if is_dir {
                subdirs.push(entry.path());
                continue;
            }
            if !meta.is_file()
                || meta.len() > options.max_file_bytes
                || !entry
                    .path()
                    .strip_prefix(&root)
                    .is_ok_and(|path| pattern.accepts_path(path))
            {
                continue;
            }
            let Ok(bytes) = std::fs::read(entry.path()) else {
                continue;
            };
            let text = if detect_bom(&bytes).is_some() {
                let Ok(document) = decode_document_auto(DocumentId(0), entry.path(), &bytes) else {
                    continue;
                };
                document.normalized_text
            } else {
                if bytes[..bytes.len().min(8192)].contains(&0) {
                    continue; // binary
                }
                match std::str::from_utf8(&bytes) {
                    Ok(s) => s.to_owned(),
                    Err(_) => decode_host_ansi(&bytes)
                        .unwrap_or_else(|| String::from_utf8_lossy(&bytes).into_owned()),
                }
            };
            result.files_scanned += 1;
            let mut line_start = 0;
            let mut line_number = 1;
            let mut column = 1;
            let mut scanned_to = 0;
            let mut preview_line = None;
            let mut preview = String::new();
            for range in pattern.matches(&text) {
                if cancel.is_cancelled() {
                    return Err(PinaraError::Cancelled(
                        pinara_core::tr!("engine.io.search_cancelled").to_string(),
                    ));
                }
                if result.matches.len() >= options.max_matches {
                    result.truncated = true;
                    return Ok(result);
                }
                for (offset, character) in text[scanned_to..range.start].char_indices() {
                    if character == '\n' {
                        line_start = scanned_to + offset + 1;
                        line_number += 1;
                        column = 1;
                    } else {
                        column += 1;
                    }
                }
                scanned_to = range.start;
                if preview_line != Some(line_start) {
                    let line_end = text[line_start..]
                        .find('\n')
                        .map_or(text.len(), |offset| line_start + offset);
                    preview = text[line_start..line_end]
                        .trim()
                        .chars()
                        .take(PREVIEW_MAX_CHARS)
                        .collect();
                    preview_line = Some(line_start);
                }
                result.matches.push(TextSearchMatch {
                    path: entry.path(),
                    line: line_number,
                    column,
                    preview: preview.clone(),
                });
            }
        }
        // Reverse so the stack pops subdirectories in name order.
        stack.extend(subdirs.into_iter().rev());
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_search_root(label: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("pinara-search-{label}-{nanos}"));
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    #[tokio::test]
    async fn finds_bom_encoded_text_at_editor_positions() {
        use pinara_core::{LineEnding, TextEncoding, encode_document_bytes};

        let root = temp_search_root("bom");
        let text = "HAL_Init();\n  // 中文😀 HAL_Init();\n";
        for (name, encoding) in [
            ("utf16le.c", TextEncoding::Utf16Le { bom: true }),
            ("utf16be.c", TextEncoding::Utf16Be { bom: true }),
            ("utf8.c", TextEncoding::Utf8 { bom: true }),
        ] {
            let bytes = encode_document_bytes(text, encoding, LineEnding::CrLf).unwrap();
            std::fs::write(root.join(name), bytes).unwrap();
        }
        std::fs::write(root.join("malformed.c"), [0xff, 0xfe, b'x']).unwrap();
        std::fs::write(root.join("binary.c"), b"HAL_Init\0\x01").unwrap();

        let result = search_workspace_text(
            root.clone(),
            "HAL_Init".into(),
            TextSearchOptions::default(),
            CancelToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(result.files_scanned, 3);
        assert_eq!(result.matches.len(), 6);
        for matches in result.matches.as_chunks::<2>().0 {
            assert_eq!(matches[0].line, 1);
            assert_eq!(matches[0].column, 1);
            assert_eq!(matches[0].preview, "HAL_Init();");
            assert_eq!(matches[1].line, 2);
            assert_eq!(matches[1].column, 10);
            assert_eq!(matches[1].preview, "// 中文😀 HAL_Init();");
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn cancellation_is_checked_before_opening_empty_or_missing_directories() {
        let root = temp_search_root("cancel");
        let cancel = CancelToken::new();
        cancel.cancel();
        for path in [root.clone(), root.join("missing")] {
            let result = search_workspace_text(
                path,
                "needle".into(),
                TextSearchOptions::default(),
                cancel.clone(),
            )
            .await;
            assert!(matches!(result, Err(PinaraError::Cancelled(_))));
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(any(windows, unix))]
    #[tokio::test]
    async fn skips_external_and_ancestor_directory_links() {
        let parent = temp_search_root("links");
        let root = parent.join("workspace");
        let external = parent.join("external");
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir(&external).unwrap();
        std::fs::write(root.join("local.c"), "needle").unwrap();
        std::fs::write(external.join("external.c"), "needle").unwrap();
        let links = [
            (root.join("outside"), external),
            (root.join("ancestor"), root.clone()),
        ];
        for (link, target) in &links {
            #[cfg(windows)]
            {
                let output = std::process::Command::new("cmd.exe")
                    .args(["/C", "mklink", "/J"])
                    .arg(link)
                    .arg(target)
                    .output()
                    .unwrap();
                assert!(output.status.success(), "{:?}", output);
            }
            #[cfg(unix)]
            std::os::unix::fs::symlink(target, link).unwrap();
        }

        let result = search_workspace_text(
            root.clone(),
            "needle".into(),
            TextSearchOptions::default(),
            CancelToken::new(),
        )
        .await
        .unwrap();
        for (link, _) in links {
            #[cfg(windows)]
            std::fs::remove_dir(link).unwrap();
            #[cfg(unix)]
            std::fs::remove_file(link).unwrap();
        }
        assert_eq!(result.files_scanned, 1);
        assert_eq!(result.matches.len(), 1);
        assert_eq!(result.matches[0].path, root.join("local.c"));
        std::fs::remove_dir_all(parent).unwrap();
    }

    #[tokio::test]
    async fn finds_case_insensitive_matches_and_skips_ignored_binary_files() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("pinara-search-{nanos}"));
        std::fs::create_dir_all(root.join("Core").join("Src")).unwrap();
        std::fs::create_dir_all(root.join("target")).unwrap();
        std::fs::write(
            root.join("Core").join("Src").join("main.c"),
            "int main(void) {\n  // 中文 HAL_Init();\n  hal_init();\n}\n",
        )
        .unwrap();
        std::fs::write(root.join("target").join("gen.c"), "HAL_Init();\n").unwrap();
        std::fs::write(root.join("fw.bin"), b"HAL_Init\0\x01").unwrap();

        let res = search_workspace_text(
            root.clone(),
            "hal_init".into(),
            TextSearchOptions::default(),
            CancelToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(res.matches.len(), 2, "{:?}", res.matches);
        assert_eq!(res.matches[0].line, 2);
        assert_eq!(res.matches[0].column, 9); // char column after "  // 中文 "
        assert_eq!(res.matches[1].line, 3);
        assert!(res.matches.iter().all(|m| m.path.ends_with("main.c")));

        let cancel = CancelToken::new();
        cancel.cancel();
        let cancelled = search_workspace_text(
            root.clone(),
            "x".into(),
            TextSearchOptions::default(),
            cancel,
        )
        .await;
        assert!(matches!(cancelled, Err(PinaraError::Cancelled(_))));
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn reports_all_unicode_positions_with_globs_and_a_strict_result_limit() {
        let root = temp_search_root("options");
        std::fs::create_dir(root.join("src")).unwrap();
        std::fs::write(root.join("src/main.c"), "😀 É é\r\nÉ\r\nÉ É").unwrap();
        std::fs::write(root.join("skip.c"), "É").unwrap();
        std::fs::write(root.join("notes.txt"), "É").unwrap();
        let mut options = TextSearchOptions {
            include_globs: vec!["**/*.c".into()],
            exclude_globs: vec!["skip.c".into()],
            whole_word: true,
            ..TextSearchOptions::default()
        };
        let result = search_workspace_text(
            root.clone(),
            "é".into(),
            options.clone(),
            CancelToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(result.files_scanned, 1);
        assert_eq!(
            result
                .matches
                .iter()
                .map(|hit| (hit.line, hit.column))
                .collect::<Vec<_>>(),
            vec![(1, 3), (1, 5), (2, 1), (3, 1), (3, 3)]
        );
        assert!(!result.truncated);
        options.max_matches = 2;
        let result = search_workspace_text(
            root.clone(),
            "é".into(),
            options.clone(),
            CancelToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(result.matches.len(), 2);
        assert!(result.truncated);
        options.case_sensitive = true;
        let result = search_workspace_text(root.clone(), "é".into(), options, CancelToken::new())
            .await
            .unwrap();
        assert_eq!(result.matches.len(), 1);
        assert!(!result.truncated);
        let invalid = TextSearchOptions {
            regular_expression: true,
            ..TextSearchOptions::default()
        };
        assert!(
            search_workspace_text(root.clone(), "[".into(), invalid, CancelToken::new())
                .await
                .is_err()
        );
        std::fs::remove_dir_all(root).unwrap();
    }
}
