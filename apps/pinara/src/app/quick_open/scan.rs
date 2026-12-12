use std::collections::HashSet;
use std::path::{Path, PathBuf};

use pinara_core::{
    DirectoryFilter, FileEntryKind, FilePathKey, PinaraError, relative_path_components,
};
use pinara_engine::process::CancelToken;
use pinara_engine::workspace::{DirectoryScanOptions, scan_directory_shallow};

pub(super) const MAX_FILES: usize = 50_000;
const MAX_DIRECTORIES: usize = 10_000;

#[derive(Default)]
pub(super) struct ScanResult {
    pub files: Vec<PathBuf>,
    pub truncated: bool,
    pub skipped: usize,
}

pub(super) async fn scan_files(
    root: &Path,
    filter: DirectoryFilter,
    cancel: &CancelToken,
    max_files: usize,
) -> Result<ScanResult, PinaraError> {
    if cancel.is_cancelled() {
        return Err(PinaraError::Cancelled(
            pinara_core::tr!("workbench.quick_open.cancelled").to_string(),
        ));
    }
    let canonical_root =
        tokio::fs::canonicalize(root)
            .await
            .map_err(|source| PinaraError::FileIo {
                path: root.to_path_buf(),
                source,
            })?;
    let mut result = ScanResult::default();
    let mut pending = vec![root.to_path_buf()];
    let mut visited = HashSet::new();
    while let Some(directory) = pending.pop() {
        if cancel.is_cancelled() {
            return Err(PinaraError::Cancelled(
                pinara_core::tr!("workbench.quick_open.cancelled").to_string(),
            ));
        }
        let canonical = match tokio::fs::canonicalize(&directory).await {
            Ok(path) => path,
            Err(error) if directory == root => {
                return Err(PinaraError::FileIo {
                    path: directory,
                    source: error,
                });
            }
            Err(_) => {
                result.skipped += 1;
                continue;
            }
        };
        // Stay inside the workspace and visit directory links only once.
        if relative_path_components(&canonical_root, &canonical).is_none()
            || !visited.insert(FilePathKey::from_path(&canonical))
        {
            continue;
        }
        if visited.len() > MAX_DIRECTORIES {
            result.truncated = true;
            break;
        }
        let listing = match scan_directory_shallow(
            directory.clone(),
            DirectoryScanOptions {
                filter: filter.clone(),
                max_entries: max_files.max(1),
            },
            cancel.clone(),
        )
        .await
        {
            Ok(listing) => listing,
            Err(error) if directory == root || cancel.is_cancelled() => return Err(error),
            Err(_) => {
                result.skipped += 1;
                continue;
            }
        };
        result.truncated |= listing.truncated;
        let mut directories = Vec::new();
        for entry in listing.entries {
            match entry.kind {
                FileEntryKind::Directory => {
                    if visited.len() + pending.len() + directories.len() < MAX_DIRECTORIES {
                        directories.push(entry.path);
                    } else {
                        result.truncated = true;
                    }
                }
                FileEntryKind::File => {
                    if result.files.len() == max_files {
                        result.truncated = true;
                        return Ok(result);
                    }
                    result.files.push(entry.path);
                }
            }
        }
        pending.extend(directories.into_iter().rev());
    }
    Ok(result)
}
