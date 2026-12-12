use std::path::{Path, PathBuf};
use std::sync::Arc;

use pinara_core::{
    DocumentId, FilePathKey, SvdAssetRef, SvdDeviceCatalog, SvdSourceOrigin, decode_document_auto,
    decode_document_with_encoding, strip_windows_verbatim_prefix,
};

use crate::process::CancelToken;

/// Maximum `.svd` file size loaded into memory (64 MiB covers the largest multi-core H7/U5 SVDs).
const MAX_SVD_FILE_BYTES: u64 = 64 * 1024 * 1024;
/// Maximum candidate `.svd` files collected during local read-only discovery.
const MAX_DISCOVERED_SVD_FILES: usize = 128;

#[derive(Debug, Clone)]
pub struct LoadedSvdCatalog {
    pub asset: SvdAssetRef,
    pub catalog: Arc<SvdDeviceCatalog>,
}

/// Asynchronously reads and indexes a local `.svd` XML file off the UI thread.
pub async fn load_svd_catalog(mut asset: SvdAssetRef) -> Result<LoadedSvdCatalog, String> {
    let clean_path = strip_windows_verbatim_prefix(&asset.path);
    let meta = tokio::fs::metadata(&clean_path)
        .await
        .map_err(|e| pinara_core::tr!("engine.debug.svd_read_failed", err = e))?;
    if !meta.is_file() {
        return Err(pinara_core::tr!(
            "engine.debug.svd_not_a_file",
            path = clean_path.display()
        ));
    }
    if meta.len() > MAX_SVD_FILE_BYTES {
        return Err(pinara_core::tr!(
            "engine.debug.svd_file_too_large",
            bytes = meta.len()
        ));
    }
    let raw_bytes = tokio::fs::read(&clean_path)
        .await
        .map_err(|e| pinara_core::tr!("engine.debug.svd_read_failed", err = e))?;

    let path_for_decode = clean_path.clone();
    let catalog = tokio::task::spawn_blocking(move || -> Result<SvdDeviceCatalog, String> {
        let text = match decode_document_auto(DocumentId(0), path_for_decode.clone(), &raw_bytes) {
            Ok(doc) => doc.normalized_text,
            Err(_) => decode_document_with_encoding(
                DocumentId(0),
                path_for_decode,
                &raw_bytes,
                pinara_core::TextEncoding::Gbk,
            )
            .map(|d| d.normalized_text)
            .unwrap_or_else(|_| String::from_utf8_lossy(&raw_bytes).into_owned()),
        };
        SvdDeviceCatalog::from_xml(&text).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())??;

    asset.path = clean_path;
    if !catalog.device_name.is_empty() {
        asset.device_name = Some(catalog.device_name.clone());
    }
    Ok(LoadedSvdCatalog {
        asset,
        catalog: Arc::new(catalog),
    })
}

/// Resolves a **confirmed** SVD source across:
/// 1. User's explicit workspace local override (`workspace_override`),
/// 2. T2 `TargetChipSpec` / CMSIS-Pack confirmed asset (`t2_pack_asset`).
///
/// Unconfirmed / fuzzy host `.svd` files (such as `STM32F100xx.svd` when targeting `STM32F103`)
/// are intentionally NOT auto-adopted here so mismatched peripherals never enter automatic MMIO reads;
/// use [`discover_local_svd_candidates`] to list ranked candidates for explicit user selection.
pub async fn resolve_preferred_svd_asset(
    workspace_override: Option<PathBuf>,
    t2_pack_asset: Option<SvdAssetRef>,
    _mcu_hint: Option<String>,
    _workspace_root: Option<PathBuf>,
    _extra_search_dirs: Vec<PathBuf>,
    cancel: CancelToken,
) -> Option<SvdAssetRef> {
    if cancel.is_cancelled() {
        return None;
    }
    if let Some(path) = workspace_override {
        let clean = strip_windows_verbatim_prefix(&path);
        if tokio::fs::metadata(&clean).await.is_ok_and(|m| m.is_file()) {
            return Some(SvdAssetRef::local_file(clean));
        }
    }
    if let Some(mut asset) = t2_pack_asset {
        let clean = strip_windows_verbatim_prefix(&asset.path);
        if tokio::fs::metadata(&clean).await.is_ok_and(|m| m.is_file()) {
            asset.path = clean;
            return Some(asset);
        }
    }
    None
}

/// Read-only scan of workspace, local Keil CMSIS-Pack roots, and ST toolchain folders for `.svd` files.
/// Never writes files or invokes external executables; respects `cancel`.
pub async fn discover_local_svd_candidates(
    mcu_hint: Option<&str>,
    workspace_root: Option<&Path>,
    extra_search_dirs: &[PathBuf],
    cancel: CancelToken,
) -> Vec<SvdAssetRef> {
    let hint = mcu_hint.map(normalize_chip_token).unwrap_or_default();
    let ws = workspace_root.map(strip_windows_verbatim_prefix);
    let extras: Vec<PathBuf> = extra_search_dirs
        .iter()
        .map(|p| strip_windows_verbatim_prefix(p))
        .collect();

    tokio::task::spawn_blocking(move || {
        let mut seen = std::collections::HashSet::new();
        let mut results = Vec::new();

        // 1. Workspace root & immediate subdirectories (e.g. `svd/`, `CMSIS/`, `Debug/`)
        if let Some(ws_dir) = &ws {
            scan_dir_bounded(ws_dir, 3, &cancel, &mut |p| {
                push_svd_candidate(
                    &mut results,
                    &mut seen,
                    p,
                    SvdSourceOrigin::WorkspaceRelative,
                    None,
                )
            });
        }

        // 2. Extra caller / user configured directories
        for dir in &extras {
            if cancel.is_cancelled() || results.len() >= MAX_DISCOVERED_SVD_FILES {
                break;
            }
            scan_dir_bounded(dir, 4, &cancel, &mut |p| {
                push_svd_candidate(
                    &mut results,
                    &mut seen,
                    p,
                    SvdSourceOrigin::LocalSelection,
                    None,
                )
            });
        }

        // 3. Local CMSIS-Pack roots (`<Vendor>/<Pack>/<Version>/.../SVD/*.svd`)
        for pack_root in default_cmsis_pack_roots() {
            if cancel.is_cancelled() || results.len() >= MAX_DISCOVERED_SVD_FILES {
                break;
            }
            scan_cmsis_pack_root(&pack_root, &cancel, &mut |p, pack_id| {
                push_svd_candidate(
                    &mut results,
                    &mut seen,
                    p,
                    SvdSourceOrigin::CmsisPack,
                    Some(pack_id),
                )
            });
        }

        // 4. Local ST vendor directories (`STM32CubeCLT`, `STM32CubeIDE`, `STM32CubeProgrammer`)
        for vendor_root in default_vendor_svd_roots() {
            if cancel.is_cancelled() || results.len() >= MAX_DISCOVERED_SVD_FILES {
                break;
            }
            scan_dir_bounded(&vendor_root, 5, &cancel, &mut |p| {
                push_svd_candidate(
                    &mut results,
                    &mut seen,
                    p,
                    SvdSourceOrigin::VendorToolchain,
                    None,
                )
            });
        }

        results.sort_by(|a, b| {
            let sa = candidate_score(a, &hint);
            let sb = candidate_score(b, &hint);
            sb.cmp(&sa)
                .then_with(|| a.display_title().cmp(&b.display_title()))
        });
        results
    })
    .await
    .unwrap_or_default()
}

fn push_svd_candidate(
    results: &mut Vec<SvdAssetRef>,
    seen: &mut std::collections::HashSet<FilePathKey>,
    path: PathBuf,
    origin: SvdSourceOrigin,
    pack_id: Option<String>,
) {
    if results.len() >= MAX_DISCOVERED_SVD_FILES {
        return;
    }
    let clean = strip_windows_verbatim_prefix(&path);
    let key = FilePathKey::from_path(&clean);
    if seen.insert(key) {
        let device_name = clean
            .file_stem()
            .and_then(|s| s.to_str())
            .map(str::to_owned);
        results.push(SvdAssetRef {
            path: clean,
            origin,
            device_name,
            pack_id,
        });
    }
}

fn default_cmsis_pack_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(env_root) = std::env::var_os("CMSIS_PACK_ROOT").filter(|s| !s.is_empty()) {
        roots.push(PathBuf::from(env_root));
    }
    if let Some(local_data) = dirs::data_local_dir() {
        roots.push(local_data.join("Arm").join("Packs"));
        roots.push(local_data.join("Keil_v5").join("ARM").join("PACK"));
    }
    for candidate in [
        r"C:\Keil_v5\ARM\PACK",
        r"D:\Keil_v5\ARM\PACK",
        r"E:\Keil_v5\ARM\PACK",
    ] {
        roots.push(PathBuf::from(candidate));
    }
    roots
}

fn default_vendor_svd_roots() -> Vec<PathBuf> {
    vec![
        PathBuf::from(r"C:\ST"),
        PathBuf::from(r"C:\Program Files\STMicroelectronics\STM32Cube\STM32CubeProgrammer\bin\SVD"),
    ]
}

fn scan_cmsis_pack_root(root: &Path, cancel: &CancelToken, emit: &mut impl FnMut(PathBuf, String)) {
    let Ok(vendors) = std::fs::read_dir(root) else {
        return;
    };
    for vendor_entry in vendors.flatten() {
        if cancel.is_cancelled() {
            return;
        }
        let vendor_path = vendor_entry.path();
        if !vendor_path.is_dir() {
            continue;
        }
        let vendor_name = vendor_entry.file_name().to_string_lossy().into_owned();
        let Ok(packs) = std::fs::read_dir(&vendor_path) else {
            continue;
        };
        for pack_entry in packs.flatten() {
            let pack_path = pack_entry.path();
            if !pack_path.is_dir() {
                continue;
            }
            let pack_name = pack_entry.file_name().to_string_lossy().into_owned();
            let Ok(versions) = std::fs::read_dir(&pack_path) else {
                continue;
            };
            let mut ver_dirs: Vec<PathBuf> = versions
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect();
            ver_dirs.sort();
            // Prefer latest pack version directory first.
            ver_dirs.reverse();
            if let Some(latest_ver_dir) = ver_dirs.into_iter().next() {
                let ver_name = latest_ver_dir
                    .file_name()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let pack_id = format!("{vendor_name}.{pack_name}.{ver_name}");
                for sub in [
                    latest_ver_dir.join("SVD"),
                    latest_ver_dir.join("CMSIS").join("SVD"),
                ] {
                    scan_dir_bounded(&sub, 2, cancel, &mut |svd_path| {
                        emit(svd_path, pack_id.clone());
                    });
                }
            }
        }
    }
}

fn scan_dir_bounded(
    dir: &Path,
    max_depth: usize,
    cancel: &CancelToken,
    emit: &mut impl FnMut(PathBuf),
) {
    if cancel.is_cancelled() {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        if cancel.is_cancelled() {
            return;
        }
        let path = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if path.is_dir() {
            if max_depth > 0
                && !matches!(
                    name_str.as_ref(),
                    ".git" | "target" | "build" | "node_modules" | "CMakeFiles"
                )
            {
                scan_dir_bounded(&path, max_depth - 1, cancel, emit);
            }
        } else if path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("svd"))
        {
            emit(path);
        }
    }
}

fn normalize_chip_token(raw: &str) -> String {
    let mut s: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .collect();
    for suffix in ["STLINK", "CMSISDAP", "JLINK", "MD", "EXPERIMENTAL"] {
        if s.ends_with(suffix) && s.len() > suffix.len() + 4 {
            s.truncate(s.len() - suffix.len());
        }
    }
    s
}

fn candidate_score(candidate: &SvdAssetRef, hint_upper: &str) -> u32 {
    if hint_upper.is_empty() {
        return 1;
    }
    let stem: String = candidate
        .display_title()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .collect();
    let stem_base = stem.trim_end_matches('X');
    let hint_has_wildcard = hint_upper.ends_with('X');
    let hint_base = hint_upper.trim_end_matches('X');

    if stem == hint_upper {
        100
    } else if !hint_has_wildcard
        && hint_base.len() >= 8
        && (stem_base == hint_base || (stem_base.len() >= 8 && hint_base.starts_with(stem_base)))
    {
        90
    } else if !hint_has_wildcard && hint_base.len() >= 8 && stem_base.starts_with(hint_base) {
        80
    } else if hint_base.len() >= 7 && stem_base.starts_with(&hint_base[..7]) {
        30
    } else if hint_base.len() >= 6 && stem_base.starts_with(&hint_base[..6]) {
        15
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[tokio::test]
    async fn discovers_and_ranks_pack_and_workspace_svd_files_by_mcu_hint() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "pinara-svd-discover-{}-{nanos}",
            std::process::id()
        ));
        let pack_svd_dir = root
            .join("packs")
            .join("Keil")
            .join("STM32F1xx_DFP")
            .join("2.4.1")
            .join("SVD");
        std::fs::create_dir_all(&pack_svd_dir).unwrap();
        let f103 = pack_svd_dir.join("STM32F103xx.svd");
        let f107 = pack_svd_dir.join("STM32F107xx.svd");
        for path in [&f103, &f107] {
            std::fs::write(
                path,
                "<device><name>STM32F103xx</name><peripherals></peripherals></device>",
            )
            .unwrap();
        }

        let found = discover_local_svd_candidates(
            Some("stm32f103_md_stlink"),
            None,
            std::slice::from_ref(&pack_svd_dir),
            CancelToken::new(),
        )
        .await;
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].display_title(), "STM32F103xx");

        let confirmed = resolve_preferred_svd_asset(
            None,
            None,
            Some("STM32F103".into()),
            Some(root.clone()),
            vec![pack_svd_dir.clone()],
            CancelToken::new(),
        )
        .await;
        assert!(
            confirmed.is_none(),
            "ranked filenames are not a confirmed chip binding"
        );
        let loaded = load_svd_catalog(found[0].clone()).await.expect("load svd");
        assert_eq!(loaded.catalog.device_name, "STM32F103xx");

        let _ = std::fs::remove_dir_all(&root);
    }
}
