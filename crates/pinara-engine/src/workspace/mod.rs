use std::path::{Path, PathBuf};

use pinara_core::{
    BuildProviderKind, DEFAULT_IGNORED_DIRS, DirectoryFilter, DirectoryListing,
    DiscoveredProjectEntry, FileEntryKind, FilePathKey, FileTreeEntry, PinaraError,
    WorkspaceMarkers, WorkspaceTree, normalize_relative_project_file,
    strip_windows_verbatim_prefix,
};

use crate::process::CancelToken;

pub mod search;

pub const DEFAULT_MAX_DIR_ENTRIES: usize = 2_000;

/// Creates a new empty file or directory named `name` inside `parent`.
/// Never overwrites: fails if the entry already exists. `name` must be a single path segment.
pub async fn create_workspace_entry(
    parent: PathBuf,
    name: String,
    is_dir: bool,
) -> Result<PathBuf, PinaraError> {
    let trimmed = name.trim();
    let invalid = trimmed.is_empty()
        || trimmed == "."
        || trimmed == ".."
        || trimmed.ends_with('.')
        || trimmed.chars().any(|c| {
            matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control()
        });
    if invalid {
        return Err(PinaraError::FileIo {
            path: parent.join(trimmed),
            source: std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                pinara_core::tr!("engine.io.workspace_invalid_name"),
            ),
        });
    }
    let path = parent.join(trimmed);
    let res = if is_dir {
        tokio::fs::create_dir(&path).await
    } else {
        tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .await
            .map(drop)
    };
    res.map_err(|source| PinaraError::FileIo {
        path: path.clone(),
        source,
    })?;
    Ok(path)
}

/// Renames an existing file or directory inside its parent folder to `new_name`.
/// Rejects path separators, empty names, and colliding targets without overwriting.
pub async fn rename_workspace_entry(
    from: PathBuf,
    new_name: String,
) -> Result<PathBuf, PinaraError> {
    let trimmed = new_name.trim();
    let invalid = trimmed.is_empty()
        || trimmed == "."
        || trimmed == ".."
        || trimmed.ends_with('.')
        || trimmed.chars().any(|c| {
            matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control()
        });
    if invalid {
        return Err(PinaraError::FileIo {
            path: from,
            source: std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                pinara_core::tr!("engine.io.workspace_invalid_name"),
            ),
        });
    }
    let Some(parent) = from.parent() else {
        return Err(PinaraError::FileIo {
            path: from,
            source: std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                pinara_core::tr!("engine.io.workspace_cannot_rename_root"),
            ),
        });
    };
    let to = parent.join(trimmed);
    if from == to {
        return Ok(to);
    }
    if to.exists() {
        return Err(PinaraError::FileIo {
            path: to,
            source: std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                pinara_core::tr!("engine.io.workspace_target_exists"),
            ),
        });
    }
    tokio::fs::rename(&from, &to)
        .await
        .map_err(|source| PinaraError::FileIo {
            path: to.clone(),
            source,
        })?;
    Ok(to)
}

/// Deletes an existing workspace file or directory cleanly.
pub async fn delete_workspace_entry(target: PathBuf) -> Result<(), PinaraError> {
    let meta = tokio::fs::symlink_metadata(&target)
        .await
        .map_err(|source| PinaraError::FileIo {
            path: target.clone(),
            source,
        })?;
    let res = if meta.is_dir() {
        tokio::fs::remove_dir_all(&target).await
    } else {
        tokio::fs::remove_file(&target).await
    };
    res.map_err(|source| PinaraError::FileIo {
        path: target,
        source,
    })
}

/// Reveals a file or folder in Windows Explorer (non-blocking).
pub fn reveal_in_file_manager(path: &Path) -> Result<(), PinaraError> {
    #[cfg(windows)]
    {
        let mut cmd = std::process::Command::new("explorer.exe");
        if path.is_file() {
            cmd.arg(format!("/select,{}", path.display()));
        } else {
            cmd.arg(path);
        }
        cmd.spawn().map_err(|source| PinaraError::FileIo {
            path: path.to_path_buf(),
            source,
        })?;
    }
    #[cfg(not(windows))]
    {
        let _ = path;
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct DirectoryScanOptions {
    pub filter: DirectoryFilter,
    pub max_entries: usize,
}

impl DirectoryScanOptions {
    /// Preset options for the status-bar upward breadcrumb directory picker:
    /// includes hidden files/folders (`.worktrees`, `.gitignore`) and build/ignored folders
    /// (`target`) while excluding `.git`, sorted folders-first case-insensitively.
    pub fn for_breadcrumb_picker() -> Self {
        Self {
            filter: DirectoryFilter::for_breadcrumb_picker(),
            max_entries: DEFAULT_MAX_DIR_ENTRIES,
        }
    }
}

impl Default for DirectoryScanOptions {
    fn default() -> Self {
        Self {
            filter: DirectoryFilter::default(),
            max_entries: DEFAULT_MAX_DIR_ENTRIES,
        }
    }
}

/// Resolves `path` to an absolute clean path (without Windows `\\?\` verbatim prefix),
/// falling back gracefully if canonicalization fails.
pub async fn normalize_existing_path(path: &Path) -> PathBuf {
    match tokio::fs::canonicalize(path).await {
        Ok(canon) => strip_windows_verbatim_prefix(&canon),
        Err(_) => strip_windows_verbatim_prefix(path),
    }
}

#[cfg(windows)]
fn is_hidden_metadata(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt as _;
    const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
    (meta.file_attributes() & FILE_ATTRIBUTE_HIDDEN) != 0
}

#[cfg(not(windows))]
fn is_hidden_metadata(_meta: &std::fs::Metadata) -> bool {
    false
}

/// Performs an asynchronous, shallow (single-directory) listing for on-demand tree expansion.
///
/// Supports cancellation and enforces an upper entry bound to prevent UI/memory stalls on
/// very large directories.
pub async fn scan_directory_shallow(
    directory: PathBuf,
    options: DirectoryScanOptions,
    cancel: CancelToken,
) -> Result<DirectoryListing, PinaraError> {
    if cancel.is_cancelled() {
        return Err(PinaraError::Cancelled(
            pinara_core::tr!("engine.io.workspace_scan_cancelled").to_string(),
        ));
    }

    let cleaned_dir = strip_windows_verbatim_prefix(&directory);
    let mut read_dir =
        tokio::fs::read_dir(&cleaned_dir)
            .await
            .map_err(|source| PinaraError::FileIo {
                path: cleaned_dir.clone(),
                source,
            })?;

    let mut entries = Vec::new();
    let mut truncated = false;
    let mut total_seen = 0usize;

    while let Some(dir_entry) =
        read_dir
            .next_entry()
            .await
            .map_err(|source| PinaraError::FileIo {
                path: cleaned_dir.clone(),
                source,
            })?
    {
        if cancel.is_cancelled() {
            return Err(PinaraError::Cancelled(
                pinara_core::tr!("engine.io.workspace_scan_cancelled").to_string(),
            ));
        }

        let name = dir_entry.file_name().to_string_lossy().into_owned();
        let entry_path = dir_entry.path();

        let file_type = match dir_entry.file_type().await {
            Ok(ft) => ft,
            Err(_) => continue,
        };

        let is_dir = if file_type.is_dir() {
            true
        } else if file_type.is_symlink() {
            tokio::fs::metadata(&entry_path)
                .await
                .map(|m| m.is_dir())
                .unwrap_or(false)
        } else {
            false
        };

        let is_hidden_attr = dir_entry
            .metadata()
            .await
            .map(|m| is_hidden_metadata(&m))
            .unwrap_or(false);
        let is_hidden = is_hidden_attr || name.starts_with('.');

        if options.filter.should_skip(&name, is_dir, is_hidden_attr) {
            continue;
        }

        total_seen += 1;
        if entries.len() >= options.max_entries {
            truncated = true;
            continue;
        }

        let kind = if is_dir {
            FileEntryKind::Directory
        } else {
            FileEntryKind::File
        };

        entries.push(FileTreeEntry::new(entry_path, name, kind, is_hidden));
    }

    WorkspaceTree::sort_entries(&mut entries);
    let directory_key = FilePathKey::from_path(&cleaned_dir);

    Ok(DirectoryListing {
        directory: cleaned_dir,
        directory_key,
        entries,
        truncated,
        total_seen,
    })
}

/// Opens a workspace root directory in strictly read-only mode:
/// normalizes the root path, inspects project markers (`CMakeLists.txt`, presets, `.ioc`,
/// `.pinara/project.toml`), and performs a shallow listing of the root directory.
///
/// Never executes CMake, compilers, or any user script.
pub async fn inspect_workspace_root(
    root: PathBuf,
    options: DirectoryScanOptions,
    cancel: CancelToken,
) -> Result<(PathBuf, WorkspaceMarkers, DirectoryListing), PinaraError> {
    if cancel.is_cancelled() {
        return Err(PinaraError::Cancelled(
            pinara_core::tr!("engine.io.workspace_open_cancelled").to_string(),
        ));
    }

    let normalized_root = normalize_existing_path(&root).await;
    let meta = tokio::fs::metadata(&normalized_root)
        .await
        .map_err(|source| PinaraError::FileIo {
            path: normalized_root.clone(),
            source,
        })?;
    if !meta.is_dir() {
        return Err(PinaraError::InvalidState(pinara_core::tr!(
            "engine.io.workspace_not_directory",
            path = normalized_root.display()
        )));
    }

    let listing = scan_directory_shallow(normalized_root.clone(), options, cancel.clone()).await?;
    if cancel.is_cancelled() {
        return Err(PinaraError::Cancelled(
            pinara_core::tr!("engine.io.workspace_open_cancelled").to_string(),
        ));
    }

    let markers = detect_workspace_markers(&normalized_root).await;
    Ok((normalized_root, markers, listing))
}

async fn detect_workspace_markers(root: &Path) -> WorkspaceMarkers {
    let has_makefile = tokio::fs::try_exists(root.join("Makefile"))
        .await
        .unwrap_or(false)
        || tokio::fs::try_exists(root.join("GNUmakefile"))
            .await
            .unwrap_or(false);
    let mut markers = WorkspaceMarkers {
        has_cmake_lists: tokio::fs::try_exists(root.join("CMakeLists.txt"))
            .await
            .unwrap_or(false),
        has_cmake_presets: tokio::fs::try_exists(root.join("CMakePresets.json"))
            .await
            .unwrap_or(false),
        has_cmake_user_presets: tokio::fs::try_exists(root.join("CMakeUserPresets.json"))
            .await
            .unwrap_or(false),
        has_makefile,
        has_pinara_config: tokio::fs::try_exists(root.join(".pinara").join("project.toml"))
            .await
            .unwrap_or(false),
        ioc_files: Vec::new(),
        uvprojx_files: discover_uvprojx_relative_paths(root).await,
    };

    if let Ok(mut rd) = tokio::fs::read_dir(root).await {
        while let Ok(Some(entry)) = rd.next_entry().await {
            let name = entry.file_name().to_string_lossy().into_owned();
            if Path::new(&name)
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("ioc"))
            {
                markers.ioc_files.push(name);
            }
        }
    }
    markers.ioc_files.sort();
    markers
}

/// Read-only bounded scan (depth <= 3, skipping build/git/ignored folders) for `*.uvprojx` files.
pub async fn discover_uvprojx_relative_paths(root: &Path) -> Vec<String> {
    let clean_root = strip_windows_verbatim_prefix(root);
    tokio::task::spawn_blocking(move || discover_uvprojx_relative_paths_sync(&clean_root))
        .await
        .unwrap_or_default()
}

pub fn discover_uvprojx_relative_paths_sync(root: &Path) -> Vec<String> {
    const MAX_DEPTH: usize = 3;
    const SKIP_DIRS: &[&str] = &[
        ".pinara",
        "build",
        "Objects",
        "Listings",
        "RTE",
        "Drivers",
        "Middlewares",
    ];
    let mut found = Vec::new();
    let mut stack: Vec<(PathBuf, usize)> = vec![(root.to_path_buf(), 0)];

    while let Some((dir, depth)) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_dir() {
                if depth < MAX_DEPTH
                    && !name.starts_with('.')
                    && !DEFAULT_IGNORED_DIRS
                        .iter()
                        .any(|d| name.eq_ignore_ascii_case(d))
                    && !SKIP_DIRS.iter().any(|d| name.eq_ignore_ascii_case(d))
                {
                    stack.push((path, depth + 1));
                }
            } else if ft.is_file()
                && Path::new(&name)
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("uvprojx"))
                && let Ok(rel) = path.strip_prefix(root)
            {
                let norm = normalize_relative_project_file(rel);
                found.push(norm.to_string_lossy().replace('\\', "/"));
            }
        }
    }
    found.sort_by(|a, b| {
        let a_depth = a.matches('/').count();
        let b_depth = b.matches('/').count();
        a_depth
            .cmp(&b_depth)
            .then_with(|| a.to_ascii_lowercase().cmp(&b.to_ascii_lowercase()))
    });
    found.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    found
}

/// Discovers all candidate build entries (`CMakeLists.txt` / `ESP-IDF`, `Makefile`, `*.uvprojx`)
/// coexisting inside `workspace_root` in strictly read-only mode (§3.1).
pub async fn discover_workspace_build_entries(
    workspace_root: &Path,
) -> Vec<DiscoveredProjectEntry> {
    let clean = strip_windows_verbatim_prefix(workspace_root);
    let mut entries = Vec::new();

    if tokio::fs::try_exists(clean.join("CMakeLists.txt"))
        .await
        .unwrap_or(false)
    {
        let provider = if crate::cmake::esp_idf::detect(&clean).await {
            BuildProviderKind::EspIdf
        } else {
            BuildProviderKind::Cmake
        };
        entries.push(DiscoveredProjectEntry::new(provider, "CMakeLists.txt"));
    }

    for make_name in ["Makefile", "GNUmakefile"] {
        if tokio::fs::try_exists(clean.join(make_name))
            .await
            .unwrap_or(false)
        {
            entries.push(DiscoveredProjectEntry::new(
                BuildProviderKind::Makefile,
                make_name,
            ));
            break;
        }
    }

    // Also discover Makefiles inside 1st-level CubeMX `.ioc` project subdirectories (e.g. `Board/Makefile`).
    let clean_for_ioc = clean.clone();
    let ioc_roots = tokio::task::spawn_blocking(move || {
        crate::cubemx::discover_cubemx_project_roots_sync(&clean_for_ioc)
    })
    .await
    .unwrap_or_default();
    let ws_key = FilePathKey::from_path(&clean);
    for ioc_root in ioc_roots {
        if FilePathKey::from_path(&ioc_root) == ws_key {
            continue;
        }
        let Ok(rel_dir) = ioc_root.strip_prefix(&clean) else {
            continue;
        };
        for make_name in ["Makefile", "GNUmakefile"] {
            let candidate_abs = ioc_root.join(make_name);
            if tokio::fs::try_exists(&candidate_abs).await.unwrap_or(false) {
                let rel = normalize_relative_project_file(&rel_dir.join(make_name));
                entries.push(DiscoveredProjectEntry::new(
                    BuildProviderKind::Makefile,
                    rel.to_string_lossy().replace('\\', "/"),
                ));
                break;
            }
        }
    }

    for rel_uvprojx in discover_uvprojx_relative_paths(&clean).await {
        entries.push(DiscoveredProjectEntry::new(
            BuildProviderKind::KeilUvprojx,
            rel_uvprojx,
        ));
    }

    entries
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("pinara-ws-{tag}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create temp workspace dir");
        dir
    }

    #[tokio::test]
    async fn create_entry_never_overwrites_and_rejects_path_segments() {
        let root = unique_temp_dir("create");
        let file = create_workspace_entry(root.clone(), "新 文件.c".into(), false)
            .await
            .unwrap();
        std::fs::write(&file, "keep").unwrap();
        assert!(
            create_workspace_entry(root.clone(), "新 文件.c".into(), false)
                .await
                .is_err()
        );
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "keep");
        let dir = create_workspace_entry(root.clone(), "Inc".into(), true)
            .await
            .unwrap();
        assert!(dir.is_dir());
        for bad in ["", "..", "a/b", "a\\b", "c:x", "x."] {
            assert!(
                create_workspace_entry(root.clone(), bad.into(), false)
                    .await
                    .is_err(),
                "{bad}"
            );
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn shallow_scan_handles_chinese_space_paths_filters_ignored_and_detects_markers() {
        let root = unique_temp_dir("中文 工程");
        tokio::fs::create_dir_all(root.join("Core").join("Src"))
            .await
            .unwrap();
        tokio::fs::create_dir_all(root.join(".git")).await.unwrap();
        tokio::fs::create_dir_all(root.join("target"))
            .await
            .unwrap();
        tokio::fs::create_dir_all(root.join(".pinara"))
            .await
            .unwrap();
        tokio::fs::write(
            root.join("CMakeLists.txt"),
            b"cmake_minimum_required(VERSION 3.22)\n",
        )
        .await
        .unwrap();
        tokio::fs::write(root.join("demo.ioc"), b"# CubeMX\n")
            .await
            .unwrap();
        tokio::fs::write(
            root.join(".pinara").join("project.toml"),
            b"schema_version = 1\n",
        )
        .await
        .unwrap();
        tokio::fs::write(
            root.join("Core").join("Src").join("main.c"),
            b"int main(void){}\r\n",
        )
        .await
        .unwrap();

        let (norm_root, markers, listing) = inspect_workspace_root(
            root.clone(),
            DirectoryScanOptions::default(),
            CancelToken::new(),
        )
        .await
        .expect("inspect workspace");

        assert!(norm_root.is_dir());
        assert!(markers.has_cmake_lists);
        assert!(markers.has_pinara_config);
        assert_eq!(markers.ioc_files, vec!["demo.ioc".to_string()]);

        let names: Vec<&str> = listing.entries.iter().map(|e| e.name.as_str()).collect();
        // Directories first (.pinara, Core), then files; .git and target skipped by default
        assert_eq!(names, vec![".pinara", "Core", "CMakeLists.txt", "demo.ioc"]);
        assert!(!listing.truncated);

        // On-demand scan of Core subdirectory
        let core_listing = scan_directory_shallow(
            norm_root.join("Core"),
            DirectoryScanOptions::default(),
            CancelToken::new(),
        )
        .await
        .expect("scan Core");
        assert_eq!(core_listing.entries.len(), 1);
        assert_eq!(core_listing.entries[0].name, "Src");
        assert_eq!(core_listing.entries[0].kind, FileEntryKind::Directory);

        let _ = tokio::fs::remove_dir_all(&root).await;
    }

    #[tokio::test]
    async fn shallow_scan_enforces_entry_cap_and_cancellation() {
        let root = unique_temp_dir("cap-cancel");
        for i in 0..12 {
            tokio::fs::write(root.join(format!("file_{i:02}.c")), b"int x;\n")
                .await
                .unwrap();
        }

        let capped = scan_directory_shallow(
            root.clone(),
            DirectoryScanOptions {
                filter: DirectoryFilter::default(),
                max_entries: 5,
            },
            CancelToken::new(),
        )
        .await
        .expect("capped scan");
        assert_eq!(capped.entries.len(), 5);
        assert!(capped.truncated);
        assert_eq!(capped.total_seen, 12);

        let token = CancelToken::new();
        token.cancel();
        let err = scan_directory_shallow(root.clone(), DirectoryScanOptions::default(), token)
            .await
            .expect_err("cancelled scan must return Cancelled error");
        assert!(matches!(err, PinaraError::Cancelled(_)));

        let _ = tokio::fs::remove_dir_all(&root).await;
    }

    #[tokio::test]
    async fn breadcrumb_picker_scan_includes_hidden_and_target_excludes_git_and_sorts_folders_first()
     {
        let root = unique_temp_dir("breadcrumb-picker");
        for dir in [".git", ".worktrees", "target", "crates", "apps"] {
            tokio::fs::create_dir_all(root.join(dir)).await.unwrap();
        }
        for file in [
            "README.md",
            ".gitignore",
            "Cargo.toml",
            "AGENTS.md",
            "Cargo.lock",
            "rust-toolchain.toml",
        ] {
            tokio::fs::write(root.join(file), b"test\n").await.unwrap();
        }

        let listing = scan_directory_shallow(
            root.clone(),
            DirectoryScanOptions::for_breadcrumb_picker(),
            CancelToken::new(),
        )
        .await
        .expect("breadcrumb picker scan");

        let items: Vec<(&str, FileEntryKind)> = listing
            .entries
            .iter()
            .map(|e| (e.name.as_str(), e.kind))
            .collect();
        assert_eq!(
            items,
            vec![
                (".worktrees", FileEntryKind::Directory),
                ("apps", FileEntryKind::Directory),
                ("crates", FileEntryKind::Directory),
                ("target", FileEntryKind::Directory),
                (".gitignore", FileEntryKind::File),
                ("AGENTS.md", FileEntryKind::File),
                ("Cargo.lock", FileEntryKind::File),
                ("Cargo.toml", FileEntryKind::File),
                ("README.md", FileEntryKind::File),
                ("rust-toolchain.toml", FileEntryKind::File),
            ]
        );

        // Also verify a git worktree where `.git` is a pointer file rather than a directory
        tokio::fs::remove_dir_all(root.join(".git")).await.unwrap();
        tokio::fs::write(root.join(".git"), b"gitdir: ../.git/worktrees/demo\n")
            .await
            .unwrap();
        let wt_listing = scan_directory_shallow(
            root.clone(),
            DirectoryScanOptions::for_breadcrumb_picker(),
            CancelToken::new(),
        )
        .await
        .expect("worktree breadcrumb picker scan");
        assert!(
            wt_listing
                .entries
                .iter()
                .all(|e| !e.name.eq_ignore_ascii_case(".git")),
            ".git pointer file in worktree must also be excluded"
        );

        let _ = tokio::fs::remove_dir_all(&root).await;
    }
}
