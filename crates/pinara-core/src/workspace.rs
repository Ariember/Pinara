use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::document::DocumentId;
use crate::task::{WorkspaceEpoch, WorkspaceId};

/// Canonicalized comparison key for deduplicating paths across tabs and the file tree.
///
/// On Windows, file system paths are compared case-insensitively with normalized separators
/// and without verbatim `\\?\` prefixes.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct FilePathKey(String);

impl FilePathKey {
    pub fn from_path(path: &Path) -> Self {
        Self(normalize_path_for_key(path, cfg!(windows)))
    }

    pub fn from_path_with_case_folding(path: &Path, case_insensitive: bool) -> Self {
        Self(normalize_path_for_key(path, case_insensitive))
    }

    /// Synthetic non-filesystem key for an in-memory untitled document tab.
    pub fn for_untitled(id: DocumentId) -> Self {
        Self(format!("__pinara_untitled__:{}", id.0))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Strips Windows verbatim prefix (`\\?\` / `\\?\UNC\`) for readable UI presentation.
pub fn strip_windows_verbatim_prefix(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    if let Some(rest) = raw
        .strip_prefix(r"\\?\")
        .or_else(|| raw.strip_prefix("//?/"))
    {
        if rest.len() >= 4
            && rest[..3].eq_ignore_ascii_case("UNC")
            && matches!(rest.as_bytes()[3], b'\\' | b'/')
        {
            return PathBuf::from(format!(r"\\{}", &rest[4..]));
        }
        return PathBuf::from(rest);
    }
    path.to_path_buf()
}

/// Strips Windows verbatim prefixes (`\\?\` / `\\?\UNC\`) and trims redundant trailing
/// path separators while preserving drive roots (`E:\`), UNC prefixes (`\\`), and `/`.
pub fn clean_workspace_path(path: &Path) -> PathBuf {
    let stripped = strip_windows_verbatim_prefix(path);
    let raw = stripped.to_string_lossy();
    if raw.is_empty() {
        return stripped;
    }

    let bytes = raw.as_bytes();
    let is_drive_rooted = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/');
    let is_unc = raw.starts_with(r"\\") || raw.starts_with("//");
    let is_single_root = !is_unc && (raw.starts_with('\\') || raw.starts_with('/'));

    let min_len = if is_drive_rooted {
        3
    } else if is_unc {
        2
    } else if is_single_root {
        1
    } else {
        0
    };

    let mut end = raw.len();
    while end > min_len && matches!(bytes[end - 1], b'\\' | b'/') {
        end -= 1;
    }

    if is_drive_rooted && end == 3 {
        return PathBuf::from(format!("{}:\\", bytes[0] as char));
    }
    if end == raw.len() {
        stripped
    } else {
        PathBuf::from(&raw[..end])
    }
}

pub fn folder_display_name(clean_path: &Path) -> String {
    clean_path
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| clean_path.display().to_string())
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum LexicalAnchor {
    Drive { letter: char, rooted: bool },
    Unc { server: String, share: String },
    Root,
    Relative,
}

fn parse_lexical_path(path: &Path, fold_anchor_case: bool) -> (LexicalAnchor, Vec<String>) {
    let stripped = strip_windows_verbatim_prefix(path);
    let raw = stripped.to_string_lossy();
    let bytes = raw.as_bytes();

    let (anchor, rest, rooted) = if raw.starts_with(r"\\") || raw.starts_with("//") {
        let trimmed = raw.trim_start_matches(['\\', '/']);
        let mut parts = trimmed.split(['\\', '/']).filter(|s| !s.is_empty());
        let server_raw = parts.next().unwrap_or("");
        let share_raw = parts.next().unwrap_or("");
        let server = if fold_anchor_case {
            server_raw.to_lowercase()
        } else {
            server_raw.to_string()
        };
        let share = if fold_anchor_case {
            share_raw.to_lowercase()
        } else {
            share_raw.to_string()
        };
        let remaining: Vec<&str> = parts.collect();
        let joined = remaining.join("\\");
        let mut stack = Vec::new();
        for seg in joined.split('\\') {
            if seg.is_empty() || seg == "." {
                continue;
            }
            if seg == ".." {
                stack.pop();
                continue;
            }
            stack.push(seg.to_string());
        }
        return (LexicalAnchor::Unc { server, share }, stack);
    } else if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let letter = if fold_anchor_case {
            (bytes[0] as char).to_ascii_uppercase()
        } else {
            bytes[0] as char
        };
        let after = &raw[2..];
        let rooted = after.starts_with('\\') || after.starts_with('/');
        (LexicalAnchor::Drive { letter, rooted }, after, rooted)
    } else if raw.starts_with('\\') || raw.starts_with('/') {
        (LexicalAnchor::Root, raw.as_ref(), true)
    } else {
        (LexicalAnchor::Relative, raw.as_ref(), false)
    };

    let mut stack: Vec<String> = Vec::new();
    for seg in rest.split(['\\', '/']) {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            if stack.last().is_some_and(|last| last != "..") {
                stack.pop();
            } else if !rooted {
                stack.push("..".to_string());
            }
            continue;
        }
        stack.push(seg.to_string());
    }

    (anchor, stack)
}

fn normalize_clean_display_path(path: &Path) -> PathBuf {
    let (anchor, segs) = parse_lexical_path(path, false);
    let sep = std::path::MAIN_SEPARATOR_STR;
    match anchor {
        LexicalAnchor::Drive { letter, rooted } => {
            let prefix = if rooted {
                format!("{letter}:\\")
            } else {
                format!("{letter}:")
            };
            if segs.is_empty() {
                PathBuf::from(prefix)
            } else {
                PathBuf::from(format!("{prefix}{}", segs.join(r"\")))
            }
        }
        LexicalAnchor::Unc { server, share } => {
            let mut base = format!(r"\\{server}");
            if !share.is_empty() {
                base.push('\\');
                base.push_str(&share);
            }
            if segs.is_empty() {
                PathBuf::from(base)
            } else {
                PathBuf::from(format!(r"{base}\{}", segs.join(r"\")))
            }
        }
        LexicalAnchor::Root => {
            if segs.is_empty() {
                PathBuf::from(sep)
            } else {
                PathBuf::from(format!("{sep}{}", segs.join(sep)))
            }
        }
        LexicalAnchor::Relative => PathBuf::from(segs.join(sep)),
    }
}

fn path_segment_eq(a: &str, b: &str, case_insensitive: bool) -> bool {
    if !case_insensitive {
        return a == b;
    }
    if a.is_ascii() && b.is_ascii() {
        a.eq_ignore_ascii_case(b)
    } else {
        a.to_lowercase() == b.to_lowercase()
    }
}

fn looks_like_windows_path(path: &Path) -> bool {
    let raw = path.to_string_lossy();
    let bytes = raw.as_bytes();
    raw.starts_with(r"\\")
        || raw.starts_with("//")
        || (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
}

/// Computes the relative path segments of `path` inside `root` while preserving `path`'s
/// original segment display casing.
///
/// Strips Windows `\\?\` / `\\?\UNC\` verbatim prefixes, normalizes `/` and `\` separators,
/// enforces strict directory-component boundaries (`E:\code\Pinara` does NOT match
/// `E:\code\Pinara-worktrees`), and compares components case-insensitively on Windows.
pub fn relative_path_components(root: &Path, path: &Path) -> Option<Vec<String>> {
    let case_insensitive =
        cfg!(windows) || looks_like_windows_path(root) || looks_like_windows_path(path);
    relative_path_components_with_case(root, path, case_insensitive)
}

/// Case-configurable variant of [`relative_path_components`] for cross-platform unit tests.
pub fn relative_path_components_with_case(
    root: &Path,
    path: &Path,
    case_insensitive: bool,
) -> Option<Vec<String>> {
    if root.as_os_str().is_empty() || path.as_os_str().is_empty() {
        return None;
    }
    let (root_anchor, root_segs) = parse_lexical_path(root, case_insensitive);
    let (path_anchor, path_segs) = parse_lexical_path(path, case_insensitive);
    if root_anchor != path_anchor || path_segs.len() < root_segs.len() {
        return None;
    }
    for (r, p) in root_segs.iter().zip(path_segs.iter()) {
        if !path_segment_eq(r, p, case_insensitive) {
            return None;
        }
    }
    let rest = &path_segs[root_segs.len()..];
    if rest.iter().any(|seg| seg == "..") {
        return None;
    }
    Some(rest.to_vec())
}

/// If `active_file_path` lies strictly inside `dir_path`, returns the immediate child path of
/// `dir_path` along `active_file_path` (either a direct subdirectory or the file itself) so an
/// upward directory picker showing `dir_path` can mark that entry with `✓`.
pub fn active_child_in_directory(dir_path: &Path, active_file_path: &Path) -> Option<PathBuf> {
    let clean_dir = clean_workspace_path(dir_path);
    let rel = relative_path_components(&clean_dir, active_file_path)?;
    let first = rel.first()?;
    Some(clean_dir.join(first))
}

/// A clickable segment in the bottom status bar's project-rooted breadcrumb trail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BreadcrumbSegment {
    pub label: String,
    /// Directory to list in the upward popover when this segment is clicked.
    /// For a leaf file segment, this points to its parent directory (or the workspace root
    /// when an untitled tab is active inside an open workspace).
    pub dir_path: Option<PathBuf>,
    /// Immediate child inside `dir_path` on the active file's path (a subfolder or the active
    /// file itself), used to render the `✓` active marker in the upward popover.
    pub active_child_path: Option<PathBuf>,
    pub is_file: bool,
}

fn build_standalone_file_segments(file_path: &Path, display_name: &str) -> Vec<BreadcrumbSegment> {
    let clean_file = normalize_clean_display_path(file_path);
    let file_label = clean_file
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| {
            let trimmed = display_name.trim();
            if trimmed.is_empty() {
                clean_file.display().to_string()
            } else {
                trimmed.to_string()
            }
        });

    if let Some(parent) = clean_file.parent()
        && !parent.as_os_str().is_empty()
    {
        let clean_parent = clean_workspace_path(parent);
        let parent_label = folder_display_name(&clean_parent);
        let active_child = clean_parent.join(&file_label);
        return vec![
            BreadcrumbSegment {
                label: parent_label,
                dir_path: Some(clean_parent.clone()),
                active_child_path: Some(active_child.clone()),
                is_file: false,
            },
            BreadcrumbSegment {
                label: file_label,
                dir_path: Some(clean_parent),
                active_child_path: Some(active_child),
                is_file: true,
            },
        ];
    }

    vec![BreadcrumbSegment {
        label: file_label,
        dir_path: None,
        active_child_path: None,
        is_file: true,
    }]
}

/// Builds the ordered clickable breadcrumb segments for Pinara's bottom status bar.
///
/// - `workspace_root`: `Some((root_path, root_name_override))` when a workspace folder (or
///   fallback repository root) is active, or `None` in standalone file mode.
/// - `active_file`: `Some((file_path, is_untitled, display_name))` for the active editor tab,
///   or `None` when no document tab is open.
pub fn build_breadcrumb_segments(
    workspace_root: Option<(&Path, Option<&str>)>,
    active_file: Option<(&Path, bool, &str)>,
) -> Vec<BreadcrumbSegment> {
    match workspace_root {
        Some((root_path, root_name_opt)) => {
            let clean_root = clean_workspace_path(root_path);
            let root_label = root_name_opt
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| folder_display_name(&clean_root));

            let Some((file_path, is_untitled, display_name)) = active_file else {
                return vec![BreadcrumbSegment {
                    label: root_label,
                    dir_path: Some(clean_root),
                    active_child_path: None,
                    is_file: false,
                }];
            };

            if is_untitled {
                let untitled_label = if display_name.trim().is_empty() {
                    folder_display_name(&clean_workspace_path(file_path))
                } else {
                    display_name.to_string()
                };
                return vec![
                    BreadcrumbSegment {
                        label: root_label,
                        dir_path: Some(clean_root.clone()),
                        active_child_path: None,
                        is_file: false,
                    },
                    BreadcrumbSegment {
                        label: untitled_label,
                        dir_path: Some(clean_root),
                        active_child_path: None,
                        is_file: true,
                    },
                ];
            }

            let Some(rel_components) = relative_path_components(&clean_root, file_path) else {
                return build_standalone_file_segments(file_path, display_name);
            };

            if rel_components.is_empty() {
                return vec![BreadcrumbSegment {
                    label: root_label,
                    dir_path: Some(clean_root),
                    active_child_path: None,
                    is_file: false,
                }];
            }

            let mut segments = Vec::with_capacity(rel_components.len() + 1);
            segments.push(BreadcrumbSegment {
                label: root_label,
                dir_path: Some(clean_root.clone()),
                active_child_path: Some(clean_root.join(&rel_components[0])),
                is_file: false,
            });

            let last_ix = rel_components.len() - 1;
            let mut cur_dir = clean_root;
            for ix in 0..last_ix {
                cur_dir = cur_dir.join(&rel_components[ix]);
                segments.push(BreadcrumbSegment {
                    label: rel_components[ix].clone(),
                    dir_path: Some(cur_dir.clone()),
                    active_child_path: Some(cur_dir.join(&rel_components[ix + 1])),
                    is_file: false,
                });
            }
            let leaf_name = &rel_components[last_ix];
            let file_in_parent = cur_dir.join(leaf_name);
            segments.push(BreadcrumbSegment {
                label: leaf_name.clone(),
                dir_path: Some(cur_dir),
                active_child_path: Some(file_in_parent),
                is_file: true,
            });

            segments
        }
        None => {
            let Some((file_path, is_untitled, display_name)) = active_file else {
                return Vec::new();
            };

            if is_untitled {
                let untitled_label = if display_name.trim().is_empty() {
                    folder_display_name(&clean_workspace_path(file_path))
                } else {
                    display_name.to_string()
                };
                return vec![BreadcrumbSegment {
                    label: untitled_label,
                    dir_path: None,
                    active_child_path: None,
                    is_file: true,
                }];
            }

            build_standalone_file_segments(file_path, display_name)
        }
    }
}

fn normalize_path_for_key(path: &Path, case_insensitive: bool) -> String {
    let cleaned = strip_windows_verbatim_prefix(path);
    let mut s = cleaned.to_string_lossy().replace('/', "\\");

    // Collapse repeated separators except a leading UNC `\\`
    let is_unc = s.starts_with(r"\\");
    while s.contains(r"\\") {
        if is_unc {
            let tail = s[2..].replace(r"\\", r"\");
            s = format!(r"\\{tail}");
            break;
        }
        s = s.replace(r"\\", r"\");
    }

    // Trim trailing separator unless it is a root like `\` or `C:\`
    while s.len() > 1 && s.ends_with('\\') {
        let bytes = s.as_bytes();
        if bytes.len() == 3 && bytes[1] == b':' && bytes[2] == b'\\' {
            break;
        }
        s.pop();
    }

    if case_insensitive {
        s.to_lowercase()
    } else {
        s
    }
}

/// Default directory names skipped unless the user explicitly enables showing ignored entries.
pub const DEFAULT_IGNORED_DIRS: &[&str] = &[
    ".git",
    ".hg",
    ".svn",
    "node_modules",
    "target",
    ".vs",
    ".idea",
    ".cache",
];

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectoryFilter {
    pub show_hidden: bool,
    pub show_ignored: bool,
    /// Entry names excluded even when `show_hidden` and `show_ignored` are enabled
    /// (for example `.git` in the bottom-bar breadcrumb directory picker).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub always_exclude_names: Vec<String>,
}

impl DirectoryFilter {
    /// Preset for the status-bar upward breadcrumb picker: includes hidden files/folders
    /// (such as `.worktrees`, `.gitignore`) and build/ignored folders (such as `target`),
    /// while excluding `.git` metadata.
    pub fn for_breadcrumb_picker() -> Self {
        Self {
            show_hidden: true,
            show_ignored: true,
            always_exclude_names: vec![".git".to_string()],
        }
    }

    pub fn should_skip(&self, name: &str, is_dir: bool, is_hidden_attr: bool) -> bool {
        if self
            .always_exclude_names
            .iter()
            .any(|excluded| name.eq_ignore_ascii_case(excluded))
        {
            return true;
        }

        let is_dot_entry = name.starts_with('.');
        let is_pinara_dir = name.eq_ignore_ascii_case(".pinara");

        if is_dir
            && !self.show_ignored
            && DEFAULT_IGNORED_DIRS
                .iter()
                .any(|ignored| name.eq_ignore_ascii_case(ignored))
        {
            return true;
        }

        if !self.show_hidden && !is_pinara_dir && (is_dot_entry || is_hidden_attr) {
            return true;
        }

        false
    }
}

/// Read-only project markers observed when opening a workspace directory.
/// Pinara never executes CMake or arbitrary scripts merely by opening a folder.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceMarkers {
    pub has_cmake_lists: bool,
    pub has_cmake_presets: bool,
    pub has_cmake_user_presets: bool,
    pub has_makefile: bool,
    pub has_pinara_config: bool,
    pub ioc_files: Vec<String>,
    pub uvprojx_files: Vec<String>,
}

impl WorkspaceMarkers {
    pub fn summary_badges(&self) -> Vec<String> {
        let mut badges = Vec::new();
        if self.has_cmake_lists {
            badges.push("CMakeLists.txt".to_string());
        }
        if self.has_cmake_presets || self.has_cmake_user_presets {
            badges.push("CMakePresets".to_string());
        }
        if self.has_makefile {
            badges.push("Makefile".to_string());
        }
        if !self.uvprojx_files.is_empty() {
            badges.push(format!("Keil ({})", self.uvprojx_files.len()));
        }
        if !self.ioc_files.is_empty() {
            badges.push(format!("CubeMX ({})", self.ioc_files.len()));
        }
        if self.has_pinara_config {
            badges.push(".pinara".to_string());
        }
        badges
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FileEntryKind {
    File,
    Directory,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileTreeEntry {
    pub path: PathBuf,
    pub key: FilePathKey,
    pub name: String,
    pub kind: FileEntryKind,
    pub is_hidden: bool,
}

impl FileTreeEntry {
    pub fn new(path: PathBuf, name: String, kind: FileEntryKind, is_hidden: bool) -> Self {
        let cleaned = strip_windows_verbatim_prefix(&path);
        let key = FilePathKey::from_path(&cleaned);
        Self {
            path: cleaned,
            key,
            name,
            kind,
            is_hidden,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectoryListing {
    pub directory: PathBuf,
    pub directory_key: FilePathKey,
    pub entries: Vec<FileTreeEntry>,
    pub truncated: bool,
    pub total_seen: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DirectoryLoadState {
    Unloaded,
    Loading,
    Loaded { truncated: bool },
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileTreeNode {
    pub path: PathBuf,
    pub key: FilePathKey,
    pub name: String,
    pub kind: FileEntryKind,
    pub load_state: DirectoryLoadState,
    pub expanded: bool,
    pub children: Vec<FileTreeNode>,
}

impl FileTreeNode {
    pub fn from_entry(entry: FileTreeEntry) -> Self {
        let load_state = match entry.kind {
            FileEntryKind::Directory => DirectoryLoadState::Unloaded,
            FileEntryKind::File => DirectoryLoadState::Loaded { truncated: false },
        };
        Self {
            path: entry.path,
            key: entry.key,
            name: entry.name,
            kind: entry.kind,
            load_state,
            expanded: false,
            children: Vec::new(),
        }
    }

    pub fn is_dir(&self) -> bool {
        self.kind == FileEntryKind::Directory
    }

    pub fn needs_load(&self) -> bool {
        self.is_dir() && matches!(self.load_state, DirectoryLoadState::Unloaded)
    }

    fn find_node(&self, key: &FilePathKey) -> Option<&FileTreeNode> {
        if &self.key == key {
            return Some(self);
        }
        for child in &self.children {
            if let Some(found) = child.find_node(key) {
                return Some(found);
            }
        }
        None
    }

    fn find_node_mut(&mut self, key: &FilePathKey) -> Option<&mut FileTreeNode> {
        if &self.key == key {
            return Some(self);
        }
        for child in &mut self.children {
            if let Some(found) = child.find_node_mut(key) {
                return Some(found);
            }
        }
        None
    }

    fn collapse_descendants(&mut self) {
        for child in &mut self.children {
            child.expanded = false;
            child.collapse_descendants();
        }
    }

    fn collect_expanded_loaded_dirs(&self, out: &mut Vec<PathBuf>) {
        for child in &self.children {
            if child.is_dir()
                && child.expanded
                && matches!(child.load_state, DirectoryLoadState::Loaded { .. })
            {
                out.push(child.path.clone());
                child.collect_expanded_loaded_dirs(out);
            }
        }
    }
}

/// Pure domain tree state for an opened workspace folder with lazy directory loading.
#[derive(Debug, Clone)]
pub struct WorkspaceTree {
    pub workspace_id: WorkspaceId,
    pub epoch: WorkspaceEpoch,
    pub root_path: PathBuf,
    pub root_name: String,
    pub markers: WorkspaceMarkers,
    pub root: FileTreeNode,
    pub extra_roots: Vec<FileTreeNode>,
}

impl WorkspaceTree {
    pub fn new(
        workspace_id: WorkspaceId,
        epoch: WorkspaceEpoch,
        root_path: PathBuf,
        markers: WorkspaceMarkers,
    ) -> Self {
        let cleaned_root = clean_workspace_path(&root_path);
        let root_name = folder_display_name(&cleaned_root);
        let root_key = FilePathKey::from_path(&cleaned_root);

        let root = FileTreeNode {
            path: cleaned_root.clone(),
            key: root_key,
            name: root_name.clone(),
            kind: FileEntryKind::Directory,
            load_state: DirectoryLoadState::Loading,
            expanded: true,
            children: Vec::new(),
        };

        Self {
            workspace_id,
            epoch,
            root_path: cleaned_root,
            root_name,
            markers,
            root,
            extra_roots: Vec::new(),
        }
    }

    pub fn has_extra_roots(&self) -> bool {
        !self.extra_roots.is_empty()
    }

    pub fn all_roots(&self) -> impl Iterator<Item = &FileTreeNode> {
        std::iter::once(&self.root).chain(self.extra_roots.iter())
    }

    pub fn all_root_paths(&self) -> impl Iterator<Item = &Path> {
        std::iter::once(self.root_path.as_path())
            .chain(self.extra_roots.iter().map(|r| r.path.as_path()))
    }

    pub fn is_extra_root_key(&self, key: &FilePathKey) -> bool {
        self.extra_roots.iter().any(|r| &r.key == key)
    }

    pub fn is_any_root_key(&self, key: &FilePathKey) -> bool {
        &self.root.key == key || self.is_extra_root_key(key)
    }

    /// Tree rows and async listings are keyed by path, so roots must be disjoint.
    pub fn add_extra_root(&mut self, root_path: PathBuf) -> Option<FileTreeNode> {
        let cleaned = clean_workspace_path(&root_path);
        let root_key = FilePathKey::from_path(&cleaned);
        if self.is_any_root_key(&root_key)
            || self.all_root_paths().any(|root| {
                relative_path_components(root, &cleaned).is_some()
                    || relative_path_components(&cleaned, root).is_some()
            })
        {
            return None;
        }
        let root_name = folder_display_name(&cleaned);
        let node = FileTreeNode {
            path: cleaned,
            key: root_key,
            name: root_name,
            kind: FileEntryKind::Directory,
            load_state: DirectoryLoadState::Loading,
            expanded: true,
            children: Vec::new(),
        };
        self.extra_roots.push(node.clone());
        Some(node)
    }

    /// Removes an added extra root folder by key, returning its path if removed.
    pub fn remove_extra_root(&mut self, key: &FilePathKey) -> Option<PathBuf> {
        let pos = self.extra_roots.iter().position(|r| &r.key == key)?;
        Some(self.extra_roots.remove(pos).path)
    }

    /// Returns the most specific workspace root containing `path`.
    pub fn root_for_path(&self, path: &Path) -> Option<&Path> {
        self.all_root_paths()
            .filter_map(|root| {
                let rel = relative_path_components(root, path)?;
                Some((root, rel.len()))
            })
            .min_by_key(|(_, rel_len)| *rel_len)
            .map(|(root, _)| root)
    }

    pub fn sort_entries(entries: &mut [FileTreeEntry]) {
        entries.sort_by(|a, b| {
            let kind_ord = match (a.kind, b.kind) {
                (FileEntryKind::Directory, FileEntryKind::File) => std::cmp::Ordering::Less,
                (FileEntryKind::File, FileEntryKind::Directory) => std::cmp::Ordering::Greater,
                _ => std::cmp::Ordering::Equal,
            };
            kind_ord
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
                .then_with(|| a.name.cmp(&b.name))
        });
    }

    pub fn find_node(&self, key: &FilePathKey) -> Option<&FileTreeNode> {
        self.root
            .find_node(key)
            .or_else(|| self.extra_roots.iter().find_map(|r| r.find_node(key)))
    }

    fn find_node_mut(&mut self, key: &FilePathKey) -> Option<&mut FileTreeNode> {
        if let Some(found) = self.root.find_node_mut(key) {
            return Some(found);
        }
        self.extra_roots
            .iter_mut()
            .find_map(|r| r.find_node_mut(key))
    }

    pub fn mark_loading(&mut self, dir_key: &FilePathKey) -> bool {
        if let Some(node) = self.find_node_mut(dir_key)
            && node.is_dir()
        {
            node.load_state = DirectoryLoadState::Loading;
            return true;
        }
        false
    }

    pub fn mark_failed(&mut self, dir_key: &FilePathKey, error: String) -> bool {
        if let Some(node) = self.find_node_mut(dir_key)
            && node.is_dir()
        {
            node.load_state = DirectoryLoadState::Failed(error);
            return true;
        }
        false
    }

    pub fn set_expanded(&mut self, dir_key: &FilePathKey, expanded: bool) -> bool {
        if let Some(node) = self.find_node_mut(dir_key)
            && node.is_dir()
        {
            node.expanded = expanded;
            return true;
        }
        false
    }

    pub fn collapse_all(&mut self) {
        if self.extra_roots.is_empty() {
            self.root.expanded = true;
            self.root.collapse_descendants();
        } else {
            self.root.expanded = false;
            self.root.collapse_descendants();
            for extra in &mut self.extra_roots {
                extra.expanded = false;
                extra.collapse_descendants();
            }
        }
    }

    /// Returns currently expanded subdirectories so a refresh can re-scan them in background.
    pub fn expanded_subdirectory_paths(&self) -> Vec<PathBuf> {
        let mut dirs = Vec::new();
        self.root.collect_expanded_loaded_dirs(&mut dirs);
        for extra in &self.extra_roots {
            extra.collect_expanded_loaded_dirs(&mut dirs);
        }
        dirs
    }

    /// Applies an async shallow listing to the matching directory node, preserving existing
    /// expanded flags and already-loaded child subtrees for directories that still exist.
    pub fn apply_listing(&mut self, listing: DirectoryListing) -> bool {
        let Some(target) = self.find_node_mut(&listing.directory_key) else {
            return false;
        };
        if !target.is_dir() {
            return false;
        }

        let mut existing_by_key: HashMap<FilePathKey, FileTreeNode> = target
            .children
            .drain(..)
            .map(|child| (child.key.clone(), child))
            .collect();

        let mut entries = listing.entries;
        Self::sort_entries(&mut entries);

        let mut next_children = Vec::with_capacity(entries.len());
        for entry in entries {
            if let Some(mut old) = existing_by_key.remove(&entry.key)
                && old.kind == entry.kind
            {
                old.path = entry.path;
                old.name = entry.name;
                next_children.push(old);
            } else {
                next_children.push(FileTreeNode::from_entry(entry));
            }
        }

        target.children = next_children;
        target.load_state = DirectoryLoadState::Loaded {
            truncated: listing.truncated,
        };
        true
    }

    pub fn contains_path(&self, path: &Path) -> bool {
        self.root_for_path(path).is_some()
    }

    pub fn relative_display(&self, path: &Path) -> String {
        if !self.has_extra_roots() {
            if let Some(rel_parts) = relative_path_components(&self.root_path, path) {
                return rel_parts.join(std::path::MAIN_SEPARATOR_STR);
            }
        } else if let Some(root) = self.root_for_path(path)
            && let Some(rel_parts) = relative_path_components(root, path)
        {
            let root_label = folder_display_name(root);
            if rel_parts.is_empty() {
                return root_label;
            }
            return format!(
                "{root_label}{}{}",
                std::path::MAIN_SEPARATOR_STR,
                rel_parts.join(std::path::MAIN_SEPARATOR_STR)
            );
        }
        clean_workspace_path(path).display().to_string()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabRecord {
    pub doc_id: DocumentId,
    pub path: PathBuf,
    pub key: FilePathKey,
    pub dirty: bool,
    pub is_untitled: bool,
}

/// Pure multi-tab strip model: ordering, path deduplication, active fallback, and
/// disambiguated display labels when multiple tabs share the same filename.
#[derive(Debug, Clone, Default)]
pub struct TabStripModel {
    tabs: Vec<TabRecord>,
    active_id: Option<DocumentId>,
}

impl TabStripModel {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.tabs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tabs.is_empty()
    }

    pub fn tabs(&self) -> &[TabRecord] {
        &self.tabs
    }

    pub fn active_id(&self) -> Option<DocumentId> {
        self.active_id
    }

    pub fn active_index(&self) -> Option<usize> {
        let active = self.active_id?;
        self.tabs.iter().position(|t| t.doc_id == active)
    }

    pub fn index_of(&self, doc_id: DocumentId) -> Option<usize> {
        self.tabs.iter().position(|t| t.doc_id == doc_id)
    }

    pub fn doc_id_at(&self, index: usize) -> Option<DocumentId> {
        self.tabs.get(index).map(|t| t.doc_id)
    }

    pub fn find_by_path(&self, path: &Path) -> Option<DocumentId> {
        let key = FilePathKey::from_path(path);
        self.tabs
            .iter()
            .find(|t| !t.is_untitled && t.key == key)
            .map(|t| t.doc_id)
    }

    /// Allocates the lowest unused untitled tab name (`Untitled-1`, `Untitled-2`, ...).
    pub fn next_untitled_name(&self) -> String {
        let used: HashSet<String> = self
            .tabs
            .iter()
            .filter(|t| t.is_untitled)
            .map(|t| t.path.to_string_lossy().to_lowercase())
            .collect();
        let mut n = 1usize;
        loop {
            let candidate = format!("Untitled-{n}");
            if !used.contains(&candidate.to_lowercase()) {
                return candidate;
            }
            n += 1;
        }
    }

    /// Opens a new in-memory untitled temporary tab and activates it.
    pub fn open_untitled(&mut self, doc_id: DocumentId, name: String) -> DocumentId {
        self.tabs.push(TabRecord {
            doc_id,
            path: PathBuf::from(&name),
            key: FilePathKey::for_untitled(doc_id),
            dirty: false,
            is_untitled: true,
        });
        self.active_id = Some(doc_id);
        doc_id
    }

    /// Inserts a new tab (or activates the existing one if the same normalized path is already open).
    /// Returns `(doc_id, inserted_new)`.
    pub fn open_or_activate(&mut self, doc_id: DocumentId, path: PathBuf) -> (DocumentId, bool) {
        let cleaned = strip_windows_verbatim_prefix(&path);
        let key = FilePathKey::from_path(&cleaned);
        if let Some(existing) = self
            .tabs
            .iter()
            .find(|t| !t.is_untitled && t.key == key)
            .map(|t| t.doc_id)
        {
            self.active_id = Some(existing);
            return (existing, false);
        }

        self.tabs.push(TabRecord {
            doc_id,
            path: cleaned,
            key,
            dirty: false,
            is_untitled: false,
        });
        self.active_id = Some(doc_id);
        (doc_id, true)
    }

    pub fn set_active(&mut self, doc_id: DocumentId) -> bool {
        if self.tabs.iter().any(|t| t.doc_id == doc_id) {
            self.active_id = Some(doc_id);
            true
        } else {
            false
        }
    }

    pub fn set_dirty(&mut self, doc_id: DocumentId, dirty: bool) {
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.doc_id == doc_id) {
            tab.dirty = dirty;
        }
    }

    /// Updates a tab's path and comparison key after Save As while keeping its `DocumentId`
    /// and position stable. Returns `Err(existing_doc_id)` if another open tab already owns
    /// the target path.
    pub fn update_path(&mut self, doc_id: DocumentId, new_path: PathBuf) -> Result<(), DocumentId> {
        let cleaned = strip_windows_verbatim_prefix(&new_path);
        let new_key = FilePathKey::from_path(&cleaned);
        if let Some(conflict) = self
            .tabs
            .iter()
            .find(|t| !t.is_untitled && t.doc_id != doc_id && t.key == new_key)
        {
            return Err(conflict.doc_id);
        }
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.doc_id == doc_id) {
            tab.path = cleaned;
            tab.key = new_key;
            tab.is_untitled = false;
        }
        Ok(())
    }

    pub fn dirty_tab_ids(&self) -> Vec<DocumentId> {
        self.tabs
            .iter()
            .filter(|t| t.dirty)
            .map(|t| t.doc_id)
            .collect()
    }

    pub fn has_dirty_tabs(&self) -> bool {
        self.tabs.iter().any(|t| t.dirty)
    }

    pub fn next_tab_id(&self) -> Option<DocumentId> {
        if self.tabs.is_empty() {
            return None;
        }
        let next_ix = match self.active_index() {
            Some(ix) => (ix + 1) % self.tabs.len(),
            None => 0,
        };
        Some(self.tabs[next_ix].doc_id)
    }

    pub fn prev_tab_id(&self) -> Option<DocumentId> {
        if self.tabs.is_empty() {
            return None;
        }
        let prev_ix = match self.active_index() {
            Some(0) | None => self.tabs.len() - 1,
            Some(ix) => ix - 1,
        };
        Some(self.tabs[prev_ix].doc_id)
    }

    /// Removes `doc_id` from the strip and updates `active_id` cleanly.
    /// Returns the removed record if found.
    pub fn remove(&mut self, doc_id: DocumentId) -> Option<TabRecord> {
        let ix = self.index_of(doc_id)?;
        let removed = self.tabs.remove(ix);
        if self.active_id == Some(doc_id) {
            self.active_id = if self.tabs.is_empty() {
                None
            } else if ix < self.tabs.len() {
                Some(self.tabs[ix].doc_id)
            } else {
                Some(self.tabs[self.tabs.len() - 1].doc_id)
            };
        }
        Some(removed)
    }

    pub fn other_tab_ids(&self, keep: DocumentId) -> Vec<DocumentId> {
        self.tabs
            .iter()
            .filter(|t| t.doc_id != keep)
            .map(|t| t.doc_id)
            .collect()
    }

    pub fn right_tab_ids(&self, from: DocumentId) -> Vec<DocumentId> {
        let Some(ix) = self.index_of(from) else {
            return Vec::new();
        };
        self.tabs[ix + 1..].iter().map(|t| t.doc_id).collect()
    }

    pub fn all_tab_ids(&self) -> Vec<DocumentId> {
        self.tabs.iter().map(|t| t.doc_id).collect()
    }

    /// Returns display labels for every open tab, adding parent directory segments
    /// only when two or more open tabs share the same file name.
    pub fn display_labels(&self) -> Vec<(DocumentId, String)> {
        let base_names: Vec<String> = self
            .tabs
            .iter()
            .map(|tab| {
                tab.path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .map(ToOwned::to_owned)
                    .unwrap_or_else(|| tab.path.display().to_string())
            })
            .collect();

        let mut counts: HashMap<String, usize> = HashMap::new();
        for name in &base_names {
            *counts.entry(name.to_lowercase()).or_insert(0) += 1;
        }

        let mut out = Vec::with_capacity(self.tabs.len());
        for (tab, base) in self.tabs.iter().zip(base_names) {
            let duplicate = counts.get(&base.to_lowercase()).copied().unwrap_or(0) > 1;
            let label = if duplicate && !tab.is_untitled {
                disambiguated_label(&tab.path, &base, &self.tabs)
            } else {
                base
            };
            out.push((tab.doc_id, label));
        }
        out
    }
}

fn disambiguated_label(path: &Path, base: &str, all_tabs: &[TabRecord]) -> String {
    let components: Vec<String> = path
        .parent()
        .map(|p| {
            p.components()
                .filter_map(|c| {
                    let s = c.as_os_str().to_string_lossy();
                    let trimmed = s.trim_matches(['\\', '/']);
                    if trimmed.is_empty() {
                        None
                    } else {
                        Some(trimmed.to_string())
                    }
                })
                .collect()
        })
        .unwrap_or_default();

    for depth in 1..=components.len().min(3) {
        let prefix = components[components.len() - depth..].join("/");
        let candidate = format!("{prefix}/{base}");
        let mut seen: HashSet<String> = HashSet::new();
        let mut collides = false;
        for other in all_tabs {
            let other_base = other
                .path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("");
            if !other_base.eq_ignore_ascii_case(base) {
                continue;
            }
            let other_comps: Vec<String> = other
                .path
                .parent()
                .map(|p| {
                    p.components()
                        .filter_map(|c| {
                            let s = c.as_os_str().to_string_lossy();
                            let trimmed = s.trim_matches(['\\', '/']);
                            if trimmed.is_empty() {
                                None
                            } else {
                                Some(trimmed.to_string())
                            }
                        })
                        .collect()
                })
                .unwrap_or_default();
            let other_depth = depth.min(other_comps.len());
            let other_label = if other_depth == 0 {
                other_base.to_string()
            } else {
                format!(
                    "{}/{other_base}",
                    other_comps[other_comps.len() - other_depth..].join("/")
                )
            };
            if !seen.insert(other_label.to_lowercase()) {
                collides = true;
                break;
            }
        }
        if !collides || depth == components.len().min(3) {
            return candidate;
        }
    }

    base.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_key_deduplicates_separators_verbatim_and_case_on_windows() {
        let a = FilePathKey::from_path_with_case_folding(
            Path::new(r"\\?\E:\code\Pinara\Core\Src\Main.c"),
            true,
        );
        let b = FilePathKey::from_path_with_case_folding(
            Path::new("e:/code/pinara/core/src/main.c"),
            true,
        );
        assert_eq!(a, b);
    }

    #[test]
    fn directory_filter_skips_git_and_target_but_keeps_pinara_dir() {
        let filter = DirectoryFilter::default();
        assert!(filter.should_skip(".git", true, true));
        assert!(filter.should_skip("target", true, false));
        assert!(filter.should_skip(".env", false, true));
        assert!(!filter.should_skip(".pinara", true, false));
        assert!(!filter.should_skip("CMakeLists.txt", false, false));

        let show_all = DirectoryFilter {
            show_hidden: true,
            show_ignored: true,
            always_exclude_names: Vec::new(),
        };
        assert!(!show_all.should_skip(".git", true, true));
        assert!(!show_all.should_skip("target", true, false));

        let picker = DirectoryFilter::for_breadcrumb_picker();
        assert!(picker.should_skip(".git", true, true));
        assert!(picker.should_skip(".GIT", false, true));
        assert!(!picker.should_skip(".worktrees", true, false));
        assert!(!picker.should_skip(".gitignore", false, false));
        assert!(!picker.should_skip("target", true, false));
        assert!(!picker.should_skip(".pinara", true, false));
    }

    #[test]
    fn workspace_tree_strips_verbatim_trailing_slash_and_resolves_case_insensitive_relative_display()
     {
        let tree = WorkspaceTree::new(
            WorkspaceId(1),
            WorkspaceEpoch(1),
            PathBuf::from(r"\\?\E:\code\Pinara\"),
            WorkspaceMarkers::default(),
        );
        assert_eq!(tree.root_path, PathBuf::from(r"E:\code\Pinara"));
        assert_eq!(tree.root_name, "Pinara");

        // Lowercase drive + mixed slashes + verbatim prefix still match and preserve file casing
        assert_eq!(
            tree.relative_display(Path::new(r"e:\code\pinara\README.md")),
            "README.md"
        );
        assert_eq!(
            tree.relative_display(Path::new(r"\\?\e:/Code/PINARA/Core/Src/Main.c")),
            format!(
                "Core{sep}Src{sep}Main.c",
                sep = std::path::MAIN_SEPARATOR_STR
            )
        );
        assert!(tree.contains_path(Path::new("e:/code/pinara/target/d05-final-suite.log")));

        // Sibling prefix directory (`Pinara-worktrees`) must NOT falsely match `Pinara`
        assert!(!tree.contains_path(Path::new(r"E:\code\Pinara-worktrees\kettu-swarm\README.md")));
        assert_eq!(
            tree.relative_display(Path::new(r"\\?\E:\code\Pinara-worktrees\README.md")),
            r"E:\code\Pinara-worktrees\README.md"
        );
    }

    #[test]
    fn breadcrumb_segments_cover_root_file_nested_file_verbatim_and_case_mismatch() {
        let ws_root = Path::new(r"\\?\E:\code\Pinara\");

        // 1) Root-level file: `Pinara > README.md`
        let root_file = Path::new(r"e:\code\pinara\README.md");
        let segs =
            build_breadcrumb_segments(Some((ws_root, None)), Some((root_file, false, "README.md")));
        assert_eq!(
            segs,
            vec![
                BreadcrumbSegment {
                    label: "Pinara".to_string(),
                    dir_path: Some(PathBuf::from(r"E:\code\Pinara")),
                    active_child_path: Some(PathBuf::from(r"E:\code\Pinara").join("README.md")),
                    is_file: false,
                },
                BreadcrumbSegment {
                    label: "README.md".to_string(),
                    dir_path: Some(PathBuf::from(r"E:\code\Pinara")),
                    active_child_path: Some(PathBuf::from(r"E:\code\Pinara").join("README.md")),
                    is_file: true,
                },
            ]
        );

        // 2) Nested file: `Pinara > target > d05-final-suite.log`
        let nested_file = Path::new("e:/CODE/pinara/target/d05-final-suite.log");
        let nested_segs = build_breadcrumb_segments(
            Some((ws_root, Some("Pinara"))),
            Some((nested_file, false, "d05-final-suite.log")),
        );
        let clean_root = PathBuf::from(r"E:\code\Pinara");
        let target_dir = clean_root.join("target");
        let log_file = target_dir.join("d05-final-suite.log");
        assert_eq!(
            nested_segs,
            vec![
                BreadcrumbSegment {
                    label: "Pinara".to_string(),
                    dir_path: Some(clean_root.clone()),
                    active_child_path: Some(target_dir.clone()),
                    is_file: false,
                },
                BreadcrumbSegment {
                    label: "target".to_string(),
                    dir_path: Some(target_dir.clone()),
                    active_child_path: Some(log_file.clone()),
                    is_file: false,
                },
                BreadcrumbSegment {
                    label: "d05-final-suite.log".to_string(),
                    dir_path: Some(target_dir.clone()),
                    active_child_path: Some(log_file.clone()),
                    is_file: true,
                },
            ]
        );

        // Drilling helper resolves active child at every directory level and None for unrelated dirs
        assert_eq!(
            active_child_in_directory(&clean_root, nested_file),
            Some(target_dir.clone())
        );
        assert_eq!(
            active_child_in_directory(&target_dir, nested_file),
            Some(log_file)
        );
        assert_eq!(
            active_child_in_directory(&clean_root.join("docs"), nested_file),
            None
        );
    }

    #[test]
    fn breadcrumb_segments_cover_empty_untitled_external_and_standalone_modes() {
        let ws_root = Path::new(r"E:\code\Pinara");

        // Workspace open with no active tab -> `[Pinara]`
        let only_root = build_breadcrumb_segments(Some((ws_root, Some("Pinara"))), None);
        assert_eq!(
            only_root,
            vec![BreadcrumbSegment {
                label: "Pinara".to_string(),
                dir_path: Some(PathBuf::from(r"E:\code\Pinara")),
                active_child_path: None,
                is_file: false,
            }]
        );

        // Untitled tab inside open workspace -> `[Pinara, Untitled-1]`, untitled clickable at root
        let untitled_ws = build_breadcrumb_segments(
            Some((ws_root, Some("Pinara"))),
            Some((Path::new("Untitled-1"), true, "Untitled-1")),
        );
        assert_eq!(
            untitled_ws,
            vec![
                BreadcrumbSegment {
                    label: "Pinara".to_string(),
                    dir_path: Some(PathBuf::from(r"E:\code\Pinara")),
                    active_child_path: None,
                    is_file: false,
                },
                BreadcrumbSegment {
                    label: "Untitled-1".to_string(),
                    dir_path: Some(PathBuf::from(r"E:\code\Pinara")),
                    active_child_path: None,
                    is_file: true,
                },
            ]
        );

        // Untitled tab without workspace -> `[Untitled-1]` with no directory picker
        let untitled_solo =
            build_breadcrumb_segments(None, Some((Path::new("Untitled-1"), true, "Untitled-1")));
        assert_eq!(
            untitled_solo,
            vec![BreadcrumbSegment {
                label: "Untitled-1".to_string(),
                dir_path: None,
                active_child_path: None,
                is_file: true,
            }]
        );

        // External file outside open workspace -> `[notes, todo.md]`
        let ext_file = Path::new(r"\\?\D:\scratch\notes\todo.md");
        let ext_segs = build_breadcrumb_segments(
            Some((ws_root, Some("Pinara"))),
            Some((ext_file, false, "notes/todo.md")),
        );
        let expected_standalone = vec![
            BreadcrumbSegment {
                label: "notes".to_string(),
                dir_path: Some(PathBuf::from(r"D:\scratch\notes")),
                active_child_path: Some(PathBuf::from(r"D:\scratch\notes").join("todo.md")),
                is_file: false,
            },
            BreadcrumbSegment {
                label: "todo.md".to_string(),
                dir_path: Some(PathBuf::from(r"D:\scratch\notes")),
                active_child_path: Some(PathBuf::from(r"D:\scratch\notes").join("todo.md")),
                is_file: true,
            },
        ];
        assert_eq!(ext_segs, expected_standalone);

        // Standalone saved file with no workspace -> `[notes, todo.md]`
        let solo_segs = build_breadcrumb_segments(None, Some((ext_file, false, "todo.md")));
        assert_eq!(solo_segs, expected_standalone);

        // No workspace and no active file -> `[]`
        assert!(build_breadcrumb_segments(None, None).is_empty());
    }

    #[test]
    fn breadcrumb_segments_handle_unc_unicode_dotdot_and_drive_roots() {
        // UNC verbatim root + mixed-case UNC file path
        let unc_root = Path::new(r"\\?\UNC\BuildSrv\FirmwareShare\PinaraBoard\");
        let unc_file = Path::new(r"\\buildsrv\firmwareshare\pinaraboard\Core\Src\main.c");
        let unc_segs =
            build_breadcrumb_segments(Some((unc_root, None)), Some((unc_file, false, "main.c")));
        let labels: Vec<&str> = unc_segs.iter().map(|s| s.label.as_str()).collect();
        assert_eq!(labels, vec!["PinaraBoard", "Core", "Src", "main.c"]);
        assert_eq!(
            unc_segs[0].dir_path,
            Some(PathBuf::from(r"\\BuildSrv\FirmwareShare\PinaraBoard"))
        );
        assert_eq!(
            unc_segs[3].dir_path,
            Some(PathBuf::from(
                r"\\BuildSrv\FirmwareShare\PinaraBoard\Core\Src"
            ))
        );

        // Unicode folder + internal `..` stays inside workspace; escaping `..` falls back to external
        let uni_root = Path::new(r"E:\中文 工程\PinaraDemo");
        let inside_dotdot = Path::new(r"e:\中文 工程\pinarademo\Core\..\README.md");
        let inside_segs = build_breadcrumb_segments(
            Some((uni_root, None)),
            Some((inside_dotdot, false, "README.md")),
        );
        assert_eq!(
            inside_segs
                .iter()
                .map(|s| s.label.as_str())
                .collect::<Vec<_>>(),
            vec!["PinaraDemo", "README.md"]
        );

        let escaped_dotdot = Path::new(r"e:\中文 工程\pinarademo\..\OtherProj\main.c");
        let escaped_segs = build_breadcrumb_segments(
            Some((uni_root, None)),
            Some((escaped_dotdot, false, "main.c")),
        );
        assert_eq!(
            escaped_segs
                .iter()
                .map(|s| s.label.as_str())
                .collect::<Vec<_>>(),
            vec!["OtherProj", "main.c"]
        );

        // Drive root workspace (`E:\`)
        let drive_segs = build_breadcrumb_segments(
            Some((Path::new(r"\\?\E:\"), None)),
            Some((Path::new(r"e:\boot.ini"), false, "boot.ini")),
        );
        assert_eq!(
            drive_segs
                .iter()
                .map(|s| s.label.as_str())
                .collect::<Vec<_>>(),
            vec![r"E:\", "boot.ini"]
        );
    }

    #[test]
    fn workspace_tree_sorts_dirs_first_and_preserves_expanded_subtrees_on_refresh() {
        let root = PathBuf::from(r"E:\proj");
        let mut tree = WorkspaceTree::new(
            WorkspaceId(1),
            WorkspaceEpoch(1),
            root.clone(),
            WorkspaceMarkers::default(),
        );

        let root_listing = DirectoryListing {
            directory: root.clone(),
            directory_key: FilePathKey::from_path(&root),
            entries: vec![
                FileTreeEntry::new(root.join("z.c"), "z.c".into(), FileEntryKind::File, false),
                FileTreeEntry::new(
                    root.join("Core"),
                    "Core".into(),
                    FileEntryKind::Directory,
                    false,
                ),
                FileTreeEntry::new(
                    root.join("app.h"),
                    "app.h".into(),
                    FileEntryKind::File,
                    false,
                ),
                FileTreeEntry::new(
                    root.join("drivers"),
                    "drivers".into(),
                    FileEntryKind::Directory,
                    false,
                ),
            ],
            truncated: false,
            total_seen: 4,
        };
        assert!(tree.apply_listing(root_listing));
        let names: Vec<&str> = tree.root.children.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, vec!["Core", "drivers", "app.h", "z.c"]);

        // Expand Core and populate its children
        let core_key = FilePathKey::from_path(&root.join("Core"));
        assert!(tree.set_expanded(&core_key, true));
        assert!(tree.apply_listing(DirectoryListing {
            directory: root.join("Core"),
            directory_key: core_key.clone(),
            entries: vec![FileTreeEntry::new(
                root.join("Core").join("main.c"),
                "main.c".into(),
                FileEntryKind::File,
                false,
            )],
            truncated: false,
            total_seen: 1,
        }));

        // Refresh root: Core must remain expanded with its loaded children intact
        assert!(tree.apply_listing(DirectoryListing {
            directory: root.clone(),
            directory_key: FilePathKey::from_path(&root),
            entries: vec![
                FileTreeEntry::new(
                    root.join("Core"),
                    "Core".into(),
                    FileEntryKind::Directory,
                    false,
                ),
                FileTreeEntry::new(
                    root.join("README.md"),
                    "README.md".into(),
                    FileEntryKind::File,
                    false,
                ),
            ],
            truncated: false,
            total_seen: 2,
        }));

        let core_node = tree.find_node(&core_key).expect("Core node preserved");
        assert!(core_node.expanded);
        assert_eq!(core_node.children.len(), 1);
        assert_eq!(core_node.children[0].name, "main.c");
    }

    #[test]
    fn tab_strip_deduplicates_switches_closes_and_disambiguates_duplicate_names() {
        let mut strip = TabStripModel::new();

        let (id1, new1) = strip.open_or_activate(DocumentId(1), PathBuf::from(r"E:\p\app\main.c"));
        assert_eq!(id1, DocumentId(1));
        assert!(new1);

        let (id2, new2) = strip.open_or_activate(DocumentId(2), PathBuf::from(r"E:\p\boot\main.c"));
        assert_eq!(id2, DocumentId(2));
        assert!(new2);

        // Opening the first path again with different slash style activates id1 without duplicating
        let (dup_id, is_new) =
            strip.open_or_activate(DocumentId(3), PathBuf::from("E:/p/app/main.c"));
        assert_eq!(dup_id, DocumentId(1));
        assert!(!is_new);
        assert_eq!(strip.len(), 2);
        assert_eq!(strip.active_id(), Some(DocumentId(1)));

        let (id3, _) = strip.open_or_activate(DocumentId(4), PathBuf::from(r"E:\p\CMakeLists.txt"));
        assert_eq!(id3, DocumentId(4));

        // Disambiguated display labels
        let labels = strip.display_labels();
        assert_eq!(labels[0].1, "app/main.c");
        assert_eq!(labels[1].1, "boot/main.c");
        assert_eq!(labels[2].1, "CMakeLists.txt");

        // Closing active last tab falls back to previous tab
        strip.remove(DocumentId(4));
        assert_eq!(strip.active_id(), Some(DocumentId(2)));

        // Closing middle/first tab while active advances to next remaining tab
        strip.set_active(DocumentId(1));
        strip.remove(DocumentId(1));
        assert_eq!(strip.active_id(), Some(DocumentId(2)));

        // Single main.c left -> no parent prefix needed anymore
        let labels_after = strip.display_labels();
        assert_eq!(labels_after, vec![(DocumentId(2), "main.c".to_string())]);
    }

    #[test]
    fn tab_strip_update_path_preserves_id_updates_disambiguation_and_rejects_conflict() {
        let mut strip = TabStripModel::new();
        strip.open_or_activate(DocumentId(1), PathBuf::from(r"E:\p\src\a.c"));
        strip.open_or_activate(DocumentId(2), PathBuf::from(r"E:\p\boot\main.c"));

        // Renaming a.c to src/main.c must preserve DocumentId(1) and trigger disambiguation
        strip
            .update_path(DocumentId(1), PathBuf::from(r"E:\p\src\main.c"))
            .expect("rename to non-conflicting path");
        assert_eq!(
            strip.find_by_path(Path::new("e:/p/src/main.c")),
            Some(DocumentId(1))
        );
        let labels = strip.display_labels();
        assert_eq!(labels[0], (DocumentId(1), "src/main.c".to_string()));
        assert_eq!(labels[1], (DocumentId(2), "boot/main.c".to_string()));

        // Renaming onto another open tab's path must fail with that tab's DocumentId
        let err = strip
            .update_path(DocumentId(1), PathBuf::from("E:/p/boot/MAIN.C"))
            .expect_err("cannot collide with another open tab");
        assert_eq!(err, DocumentId(2));
    }

    #[test]
    fn tab_strip_untitled_allocation_isolation_and_promotion_on_save_as() {
        let mut strip = TabStripModel::new();

        let name1 = strip.next_untitled_name();
        assert_eq!(name1, "Untitled-1");
        strip.open_untitled(DocumentId(1), name1);

        let name2 = strip.next_untitled_name();
        assert_eq!(name2, "Untitled-2");
        strip.open_untitled(DocumentId(2), name2);

        // Closing Untitled-1 recycles the lowest free index on next creation
        strip.remove(DocumentId(1));
        assert_eq!(strip.next_untitled_name(), "Untitled-1");
        strip.open_untitled(DocumentId(3), "Untitled-1".to_string());

        // Untitled tabs never collide with real filesystem path lookups
        assert_eq!(strip.find_by_path(Path::new("Untitled-1")), None);

        // Promoting Untitled-1 via Save As updates its path, clears is_untitled, and enables path lookup
        strip
            .update_path(DocumentId(3), PathBuf::from(r"E:\proj\src\notes.c"))
            .expect("promote untitled tab to saved file");
        assert_eq!(
            strip.find_by_path(Path::new("e:/proj/src/notes.c")),
            Some(DocumentId(3))
        );
        assert!(
            !strip
                .tabs()
                .iter()
                .find(|t| t.doc_id == DocumentId(3))
                .expect("tab 3")
                .is_untitled
        );
        let labels = strip.display_labels();
        assert_eq!(
            labels,
            vec![
                (DocumentId(2), "Untitled-2".to_string()),
                (DocumentId(3), "notes.c".to_string()),
            ]
        );
    }

    #[test]
    fn workspace_tree_extra_roots_deduplicate_apply_listings_resolve_paths_and_remove() {
        let primary = PathBuf::from(r"E:\work\app_fw");
        let extra = PathBuf::from(r"E:\work\shared_hal");
        let mut tree = WorkspaceTree::new(
            WorkspaceId(1),
            WorkspaceEpoch(1),
            primary.clone(),
            WorkspaceMarkers::default(),
        );
        assert!(!tree.has_extra_roots());

        // Adding primary root again (even with different slashes/case) is rejected
        assert!(
            tree.add_extra_root(PathBuf::from("e:/work/APP_FW/"))
                .is_none()
        );

        let added = tree
            .add_extra_root(extra.clone())
            .expect("distinct extra root added");
        assert_eq!(added.name, "shared_hal");
        assert!(tree.has_extra_roots());
        assert!(
            tree.add_extra_root(PathBuf::from("e:/work/shared_hal"))
                .is_none()
        );
        assert!(tree.add_extra_root(primary.join("src")).is_none());
        assert!(tree.add_extra_root(extra.join("inc")).is_none());
        assert!(tree.add_extra_root(PathBuf::from("e:/WORK")).is_none());
        assert_eq!(tree.all_roots().count(), 2);

        assert!(tree.apply_listing(DirectoryListing {
            directory: extra.clone(),
            directory_key: FilePathKey::from_path(&extra),
            entries: vec![FileTreeEntry::new(
                extra.join("hal_uart.c"),
                "hal_uart.c".into(),
                FileEntryKind::File,
                false,
            )],
            truncated: false,
            total_seen: 1,
        }));

        let extra_file = extra.join("hal_uart.c");
        assert!(tree.contains_path(&extra_file));
        assert_eq!(tree.root_for_path(&extra_file), Some(extra.as_path()));
        assert!(tree.relative_display(&extra_file).contains("shared_hal"));
        assert!(tree.relative_display(&extra_file).ends_with("hal_uart.c"));

        // Removing extra root leaves primary root intact
        let removed = tree.remove_extra_root(&FilePathKey::from_path(&extra));
        assert_eq!(removed, Some(extra));
        assert!(!tree.has_extra_roots());
        assert!(!tree.contains_path(&extra_file));
        assert!(tree.contains_path(&primary.join("main.c")));
    }
}
