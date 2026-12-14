use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use gpui_kit::Subscription;
use gpui_kit::component::tree::TreeItem;
use pinara_core::{
    DirectoryLoadState, DocumentId, DocumentMeta, FilePathKey, FileTreeNode, LineEnding,
    TextEncoding, WorkspaceTree, tr,
};
use pinara_engine::tools::ToolDiscoveryOptions;
use pinara_engine::watcher::WatchConfig;

use crate::editor::EditorAdapter;

/// Configurable background runtime knobs for `PinaraWorkbench` (used by defaults and tests).
#[derive(Debug, Clone)]
pub struct WorkbenchConfig {
    /// Optional explicit cache directory for BuildArtifact ELF snapshots and records.
    /// When `None`, uses `ArtifactStore::default_platform_store()`.
    pub artifact_cache_dir: Option<PathBuf>,
    /// Filesystem watch debounce & self-write suppression settings.
    pub watch_config: WatchConfig,
    /// Optional explicit directory for user-level `tools.toml` configuration.
    /// When `None`, uses `ToolsConfigStore::default_platform_store()`.
    pub config_dir: Option<PathBuf>,
    /// Optional deterministic tool discovery options (used in automated R-02 tests).
    pub tool_discovery_override: Option<ToolDiscoveryOptions>,
    /// Whether to load `tools.toml` and run background toolchain detection on startup.
    pub auto_probe_tools_on_startup: bool,
    /// Bounded deadline for the pre-build `SavingDocuments` workflow stage before fusing.
    pub workflow_save_timeout: Duration,
    /// Bounded deadline waiting for a same-device serial port OS handle to close before device launch.
    pub serial_release_timeout: Duration,
    /// Bounded deadline waiting for an ESP-IDF debug command to reach its initial GDB stop point.
    pub workflow_esp_debug_timeout: Duration,
}

impl Default for WorkbenchConfig {
    fn default() -> Self {
        Self {
            artifact_cache_dir: None,
            watch_config: WatchConfig::default(),
            config_dir: None,
            tool_discovery_override: None,
            auto_probe_tools_on_startup: true,
            workflow_save_timeout: Duration::from_secs(10),
            serial_release_timeout: Duration::from_secs(3),
            workflow_esp_debug_timeout: Duration::from_secs(30),
        }
    }
}

pub const PLACEHOLDER_PREFIX: &str = "__pinara_placeholder__:";

/// Identifies a standalone read-only Git snapshot diff tab so repeated clicks activate
/// or refresh the same tab instead of opening duplicates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitDiffKind {
    Staged,
    DeletedWorktree {
        from_index: bool,
    },
    BinaryWorktree {
        from_index: bool,
    },
    Commit {
        commit_oid: String,
        parent_oid: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitDiffKey {
    pub repo_root: PathBuf,
    pub rel_path: String,
    pub kind: GitDiffKind,
}

#[derive(Debug, Clone)]
pub struct GitDiffTabInfo {
    pub key: GitDiffKey,
    pub abs_path: PathBuf,
    pub display_path: String,
    pub is_binary: bool,
}

/// State owned by a single open editor tab.
///
/// Each tab maintains its own `EditorAdapter` (`Entity<EditorState>`) so switching tabs
/// preserves independent live Rope buffers, undo/redo stacks, selections, and scroll state.
pub struct OpenTab {
    pub meta: DocumentMeta,
    pub editor: EditorAdapter,
    pub markdown_preview: Option<crate::editor::markdown::MarkdownPreview>,
    pub(crate) table: crate::editor::delimited::TablePreview,
    pub disk_snapshot: Option<EditorAdapter>,
    pub comparison_label: Option<String>,
    pub comparison_right_label: Option<String>,
    pub git_diff: Option<GitDiffTabInfo>,
    pub pending_comparison: Option<u64>,
    pub(crate) comparison: crate::app::comparison::ComparisonState,
    pub is_saving: bool,
    pub delayed_save: Option<gpui_kit::Task<()>>,
    pub pending_reload: Option<u64>,
    pub gutter_preview_enabled: bool,
    pub suppress_next_change: bool,
    /// The next change event belongs to the save snapshot, not a later user edit.
    pub normalizing_for_save: bool,
    pub _subscription: Subscription,
    pub _edits_subscription: Subscription,
}

impl OpenTab {
    pub(crate) fn is_readonly(&self) -> bool {
        self.meta.disk_metadata.read_only
            || self.editor.is_manual_readonly()
            || self.git_diff.is_some()
    }

    pub(crate) fn set_comparison(&mut self, snapshot: Option<(EditorAdapter, String)>) {
        self.set_comparison_with_labels(snapshot.map(|(left, label)| (left, label, None)), true);
    }

    pub(crate) fn set_comparison_with_labels(
        &mut self,
        snapshot: Option<(EditorAdapter, String, Option<String>)>,
        show_editor: bool,
    ) {
        self.pending_comparison = None;
        self.comparison.reset_diff();
        self.comparison.set_show_editor(show_editor);
        match snapshot {
            Some((left, left_label, right_label)) => {
                self.disk_snapshot = Some(left);
                self.comparison_label = Some(left_label);
                self.comparison_right_label = right_label;
            }
            None => {
                self.disk_snapshot = None;
                self.comparison_label = None;
                self.comparison_right_label = None;
            }
        }
    }
}

/// Pending close confirmation when one or more target tabs have unsaved modifications.
#[derive(Debug, Clone)]
pub struct PendingCloseConfirm {
    pub tab_ids: Vec<DocumentId>,
    pub dirty_names: Vec<String>,
    /// True when the entire window close triggered this confirmation.
    pub close_window_after: bool,
}

/// Interactive recovery / choice banner for encoding, line-ending, and save-conflict flows (E-03).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DocumentBanner {
    /// UTF-8 auto-decode failed; user may explicitly choose GBK / GB18030 / UTF-16 to open.
    DecodeFailed {
        path: PathBuf,
        reload_target: Option<DocumentId>,
        error_message: String,
    },
    /// Target encoding cannot losslessly represent the current buffer (e.g. emoji in GBK).
    LossyEncoding {
        doc_id: DocumentId,
        target_path: Option<(PathBuf, pinara_engine::document_io::SaveCondition)>,
        encoding: TextEncoding,
        offending_char: char,
        line: usize,
        column: usize,
        close_after_save: bool,
    },
    /// Mixed CRLF + LF file requires explicit normalization choice before saving.
    MixedLineEnding {
        doc_id: DocumentId,
        target_path: Option<(PathBuf, pinara_engine::document_io::SaveCondition)>,
        target_encoding: TextEncoding,
        close_after_save: bool,
    },
    /// Disk file changed externally since load/save; prevent silent overwrite.
    ExternalConflict {
        doc_id: DocumentId,
        path: PathBuf,
        close_after_save: bool,
    },
    /// Reopening a dirty document with another encoding requires confirming discard of unsaved edits.
    DirtyReopenEncoding {
        doc_id: DocumentId,
        path: PathBuf,
        encoding: TextEncoding,
    },
    /// Live filesystem watch detected external modification on a dirty open document (E-04).
    ExternalModified {
        doc_id: DocumentId,
        path: PathBuf,
        diff_headline: Option<String>,
    },
    /// Live filesystem watch detected that an open document was deleted or renamed away (E-04).
    ExternalDeleted { doc_id: DocumentId, path: PathBuf },
}

impl DocumentBanner {
    pub fn belongs_to(&self, id: DocumentId, path: &std::path::Path) -> bool {
        match self {
            Self::DecodeFailed { path: failed, .. } => {
                FilePathKey::from_path(failed) == FilePathKey::from_path(path)
            }
            Self::ExternalModified { doc_id, .. }
            | Self::ExternalConflict { doc_id, .. }
            | Self::ExternalDeleted { doc_id, .. }
            | Self::DirtyReopenEncoding { doc_id, .. }
            | Self::LossyEncoding { doc_id, .. }
            | Self::MixedLineEnding { doc_id, .. } => *doc_id == id,
        }
    }
}

/// Parameters for an atomic Save As operation on an open document tab.
#[derive(Debug, Clone)]
pub struct SaveAsOptions {
    pub target_path: PathBuf,
    pub encoding: Option<TextEncoding>,
    pub line_ending: Option<LineEnding>,
    pub close_after_save: bool,
}

pub fn is_placeholder_tree_id(id: &str) -> bool {
    id.starts_with(PLACEHOLDER_PREFIX)
}

/// Returns true for dot-entries and common build/cache directories rendered in muted style.
pub fn is_muted_tree_entry(name: &str) -> bool {
    name.starts_with('.')
        || matches!(
            name,
            "target" | "build" | "out" | "dist" | "node_modules" | "CMakeFiles"
        )
}

/// Display & interaction metadata for a projected row in the sidebar file tree.
///
/// Supports compacted single-child directory chains (e.g. `apps / pinara`) while preserving
/// exact underlying `WorkspaceTree` keys for lazy loading, expand/collapse, and active-branch
/// indent guide highlighting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeRowMeta {
    pub path: PathBuf,
    pub is_dir: bool,
    /// Display path segments (`["src"]` for normal nodes, `["apps", "pinara"]` for compacted folders).
    pub segments: Vec<String>,
    /// Underlying `WorkspaceTree` directory keys covered by this row (outermost -> leaf).
    pub chain_keys: Vec<FilePathKey>,
    /// Projected `TreeItem` IDs of ancestor rows from depth `0` to `depth - 1`.
    pub ancestor_row_ids: Vec<String>,
    /// True if this node (or any segment of a compacted chain) is hidden/ignored/build output.
    pub is_dimmed: bool,
}

/// Projected `gpui-kit` tree items alongside per-row lookup metadata.
#[derive(Default)]
pub struct TreeViewProjection {
    pub items: Vec<TreeItem>,
    pub rows: HashMap<String, TreeRowMeta>,
}

/// Projects `WorkspaceTree` into GPUI Kit `TreeItem`s and rich row metadata.
///
/// In `gpui-kit 0.13.0`, `TreeItem::is_folder()` is determined by `!children.is_empty()`.
/// Therefore unloaded, loading, empty, or failed directories carry a disabled status placeholder
/// child so GPUI Kit keeps folder expansion/collapse behavior consistent and emits
/// `TreeEvent::Expanded` for lazy loading.
pub fn count_loaded_tree_entries(workspace: &WorkspaceTree) -> (usize, usize) {
    fn walk(node: &FileTreeNode, dirs: &mut usize, files: &mut usize) {
        for child in &node.children {
            if child.is_dir() {
                *dirs += 1;
                walk(child, dirs, files);
            } else {
                *files += 1;
            }
        }
    }
    let mut dirs = 0;
    let mut files = 0;
    for root in workspace.all_roots() {
        walk(root, &mut dirs, &mut files);
    }
    (dirs, files)
}

#[cfg(test)]
pub fn build_tree_projection(workspace: &WorkspaceTree) -> TreeViewProjection {
    build_tree_projection_with_options(workspace, true, pinara_core::TreeSortOrder::NameAsc)
}

pub fn build_tree_projection_with_options(
    workspace: &WorkspaceTree,
    compact_folders: bool,
    sort_order: pinara_core::TreeSortOrder,
) -> TreeViewProjection {
    let mut rows = HashMap::new();
    let ancestors = Vec::new();

    if workspace.has_extra_roots() {
        let roots: Vec<&FileTreeNode> = workspace.all_roots().collect();
        let mut name_counts: HashMap<String, usize> = HashMap::new();
        for root in &roots {
            *name_counts.entry(root.name.to_lowercase()).or_insert(0) += 1;
        }
        let items = roots
            .into_iter()
            .map(|root| {
                let duplicate = name_counts
                    .get(&root.name.to_lowercase())
                    .copied()
                    .unwrap_or(0)
                    > 1;
                let label_override = duplicate.then(|| {
                    root.path
                        .parent()
                        .filter(|p| !p.as_os_str().is_empty())
                        .map(|p| format!("{} ({})", root.name, p.display()))
                        .unwrap_or_else(|| root.path.display().to_string())
                });
                node_to_tree_item_inner(
                    root,
                    &ancestors,
                    false,
                    compact_folders,
                    label_override,
                    sort_order,
                    &mut rows,
                )
            })
            .collect();
        return TreeViewProjection { items, rows };
    }

    if !workspace.root.children.is_empty() {
        let mut children: Vec<&FileTreeNode> = workspace.root.children.iter().collect();
        sort_tree_children(&mut children, sort_order);
        let mut items: Vec<TreeItem> = children
            .into_iter()
            .map(|child| {
                node_to_tree_item(child, &ancestors, compact_folders, sort_order, &mut rows)
            })
            .collect();
        if matches!(
            workspace.root.load_state,
            DirectoryLoadState::Loaded { truncated: true }
        ) {
            let id = format!(
                "{PLACEHOLDER_PREFIX}truncated:{}",
                workspace.root.key.as_str()
            );
            items.push(TreeItem::new(id, tr!("workbench.tree.root_truncated")).disabled(true));
        }
        return TreeViewProjection { items, rows };
    }

    let items = match &workspace.root.load_state {
        DirectoryLoadState::Loading | DirectoryLoadState::Unloaded => vec![
            TreeItem::new(
                format!("{PLACEHOLDER_PREFIX}loading:root"),
                tr!("workbench.tree.scanning_workspace"),
            )
            .disabled(true),
        ],
        DirectoryLoadState::Loaded { .. } => vec![
            TreeItem::new(
                format!("{PLACEHOLDER_PREFIX}empty:root"),
                tr!("workbench.tree.empty_dir"),
            )
            .disabled(true),
        ],
        DirectoryLoadState::Failed(msg) => vec![
            TreeItem::new(
                format!("{PLACEHOLDER_PREFIX}error:root"),
                tr!("workbench.tree.root_read_failed", msg = msg),
            )
            .disabled(true),
        ],
    };

    TreeViewProjection { items, rows }
}

fn can_compact_into_single_child(node: &FileTreeNode) -> Option<&FileTreeNode> {
    if !node.is_dir() {
        return None;
    }
    if !matches!(
        node.load_state,
        DirectoryLoadState::Loaded { truncated: false }
    ) {
        return None;
    }
    if node.children.len() == 1 && node.children[0].is_dir() {
        Some(&node.children[0])
    } else {
        None
    }
}

fn sort_tree_children(children: &mut [&FileTreeNode], sort_order: pinara_core::TreeSortOrder) {
    children.sort_by(|a, b| {
        b.is_dir().cmp(&a.is_dir()).then_with(|| {
            let ord = a.name.to_lowercase().cmp(&b.name.to_lowercase());
            match sort_order {
                pinara_core::TreeSortOrder::NameAsc => ord,
                pinara_core::TreeSortOrder::NameDesc => ord.reverse(),
            }
        })
    });
}

fn node_to_tree_item(
    node: &FileTreeNode,
    ancestors: &[String],
    compact_folders: bool,
    sort_order: pinara_core::TreeSortOrder,
    rows: &mut HashMap<String, TreeRowMeta>,
) -> TreeItem {
    node_to_tree_item_inner(
        node,
        ancestors,
        compact_folders,
        compact_folders,
        None,
        sort_order,
        rows,
    )
}

fn node_to_tree_item_inner(
    node: &FileTreeNode,
    ancestors: &[String],
    compact_self: bool,
    compact_children: bool,
    label_override: Option<String>,
    sort_order: pinara_core::TreeSortOrder,
    rows: &mut HashMap<String, TreeRowMeta>,
) -> TreeItem {
    if !node.is_dir() {
        let id = node.key.as_str().to_string();
        rows.insert(
            id.clone(),
            TreeRowMeta {
                path: node.path.clone(),
                is_dir: false,
                segments: vec![node.name.clone()],
                chain_keys: vec![node.key.clone()],
                ancestor_row_ids: ancestors.to_vec(),
                is_dimmed: is_muted_tree_entry(&node.name),
            },
        );
        return TreeItem::new(id, node.name.clone());
    }

    // Compact consecutive single-directory chains (e.g. `apps` -> `pinara` => `apps / pinara`).
    let mut current = node;
    let mut segments = vec![label_override.unwrap_or_else(|| current.name.clone())];
    let mut chain_keys = vec![current.key.clone()];
    let mut chain_expanded = current.expanded;
    let mut is_dimmed = is_muted_tree_entry(&current.name);

    if compact_self {
        while let Some(only_child_dir) = can_compact_into_single_child(current) {
            current = only_child_dir;
            segments.push(current.name.clone());
            chain_keys.push(current.key.clone());
            chain_expanded = chain_expanded && current.expanded;
            is_dimmed = is_dimmed || is_muted_tree_entry(&current.name);
        }
    }

    let id = current.key.as_str().to_string();
    let label = segments.join(" / ");

    rows.insert(
        id.clone(),
        TreeRowMeta {
            path: current.path.clone(),
            is_dir: true,
            segments,
            chain_keys,
            ancestor_row_ids: ancestors.to_vec(),
            is_dimmed,
        },
    );

    let mut next_ancestors = ancestors.to_vec();
    next_ancestors.push(id.clone());

    let mut children: Vec<TreeItem> = match &current.load_state {
        DirectoryLoadState::Unloaded => {
            let pid = format!("{PLACEHOLDER_PREFIX}unloaded:{id}");
            rows.insert(
                pid.clone(),
                placeholder_meta(&current.path, &next_ancestors),
            );
            vec![TreeItem::new(pid, tr!("workbench.tree.expand_to_load")).disabled(true)]
        }
        DirectoryLoadState::Loading => {
            let pid = format!("{PLACEHOLDER_PREFIX}loading:{id}");
            rows.insert(
                pid.clone(),
                placeholder_meta(&current.path, &next_ancestors),
            );
            vec![TreeItem::new(pid, tr!("workbench.tree.loading")).disabled(true)]
        }
        DirectoryLoadState::Failed(err) => {
            let pid = format!("{PLACEHOLDER_PREFIX}error:{id}");
            rows.insert(
                pid.clone(),
                placeholder_meta(&current.path, &next_ancestors),
            );
            vec![
                TreeItem::new(pid, tr!("workbench.tree.dir_read_failed", err = err)).disabled(true),
            ]
        }
        DirectoryLoadState::Loaded { truncated } => {
            if current.children.is_empty() {
                let pid = format!("{PLACEHOLDER_PREFIX}empty:{id}");
                rows.insert(
                    pid.clone(),
                    placeholder_meta(&current.path, &next_ancestors),
                );
                vec![TreeItem::new(pid, tr!("workbench.tree.empty_dir")).disabled(true)]
            } else {
                let mut sorted: Vec<&FileTreeNode> = current.children.iter().collect();
                sort_tree_children(&mut sorted, sort_order);
                let mut mapped: Vec<TreeItem> = sorted
                    .into_iter()
                    .map(|child| {
                        node_to_tree_item(
                            child,
                            &next_ancestors,
                            compact_children,
                            sort_order,
                            rows,
                        )
                    })
                    .collect();
                if *truncated {
                    let pid = format!("{PLACEHOLDER_PREFIX}truncated:{id}");
                    rows.insert(
                        pid.clone(),
                        placeholder_meta(&current.path, &next_ancestors),
                    );
                    mapped.push(
                        TreeItem::new(pid, tr!("workbench.tree.dir_truncated")).disabled(true),
                    );
                }
                mapped
            }
        }
    };

    TreeItem::new(id, label)
        .expanded(chain_expanded)
        .children(std::mem::take(&mut children))
}

fn placeholder_meta(parent_path: &std::path::Path, ancestors: &[String]) -> TreeRowMeta {
    TreeRowMeta {
        path: parent_path.to_path_buf(),
        is_dir: false,
        segments: Vec::new(),
        chain_keys: Vec::new(),
        ancestor_row_ids: ancestors.to_vec(),
        is_dimmed: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pinara_core::{
        DirectoryListing, FileEntryKind, FileTreeEntry, WorkspaceEpoch, WorkspaceId,
        WorkspaceMarkers,
    };

    fn make_entry(root: &std::path::Path, rel: &str, kind: FileEntryKind) -> FileTreeEntry {
        let path = root.join(rel);
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(rel)
            .to_string();
        FileTreeEntry::new(path, name, kind, false)
    }

    #[test]
    fn compacts_single_child_directory_chains_and_tracks_ancestors() {
        let root = PathBuf::from(r"C:\work\Pinara");
        let mut ws = WorkspaceTree::new(
            WorkspaceId(1),
            WorkspaceEpoch(1),
            root.clone(),
            WorkspaceMarkers::default(),
        );
        ws.apply_listing(DirectoryListing {
            directory: root.clone(),
            directory_key: FilePathKey::from_path(&root),
            entries: vec![
                make_entry(&root, "apps", FileEntryKind::Directory),
                make_entry(&root, "Cargo.toml", FileEntryKind::File),
            ],
            truncated: false,
            total_seen: 2,
        });

        let apps_path = root.join("apps");
        let pinara_path = apps_path.join("pinara");
        let src_path = pinara_path.join("src");

        ws.set_expanded(&FilePathKey::from_path(&apps_path), true);
        ws.apply_listing(DirectoryListing {
            directory: apps_path.clone(),
            directory_key: FilePathKey::from_path(&apps_path),
            entries: vec![make_entry(&apps_path, "pinara", FileEntryKind::Directory)],
            truncated: false,
            total_seen: 1,
        });

        ws.set_expanded(&FilePathKey::from_path(&pinara_path), true);
        ws.apply_listing(DirectoryListing {
            directory: pinara_path.clone(),
            directory_key: FilePathKey::from_path(&pinara_path),
            entries: vec![
                make_entry(&pinara_path, "src", FileEntryKind::Directory),
                make_entry(&pinara_path, "Cargo.toml", FileEntryKind::File),
            ],
            truncated: false,
            total_seen: 2,
        });

        let proj = build_tree_projection(&ws);
        assert_eq!(proj.items.len(), 2);
        assert_eq!(proj.items[0].label.as_ref(), "apps / pinara");
        assert!(proj.items[0].is_expanded());
        assert_eq!(proj.items[0].children.len(), 2);
        assert_eq!(proj.items[0].children[0].label.as_ref(), "src");

        let compact_id = FilePathKey::from_path(&pinara_path).as_str().to_string();
        let compact_meta = proj.rows.get(&compact_id).expect("compact meta");
        assert_eq!(compact_meta.segments, vec!["apps", "pinara"]);
        assert_eq!(compact_meta.chain_keys.len(), 2);
        assert!(compact_meta.ancestor_row_ids.is_empty());

        let src_id = FilePathKey::from_path(&src_path).as_str().to_string();
        let src_meta = proj.rows.get(&src_id).expect("src meta");
        assert_eq!(src_meta.ancestor_row_ids, vec![compact_id]);
    }

    #[test]
    fn multi_root_projection_keeps_distinct_roots_disambiguates_duplicates_and_compacts_children() {
        let root_a = PathBuf::from(r"C:\work\a\drivers");
        let root_b = PathBuf::from(r"C:\work\b\drivers");
        let mut ws = WorkspaceTree::new(
            WorkspaceId(1),
            WorkspaceEpoch(1),
            root_a.clone(),
            WorkspaceMarkers::default(),
        );
        ws.add_extra_root(root_b.clone()).unwrap();

        // Even when a root has a single child directory, the root row itself must NOT compact away.
        ws.apply_listing(DirectoryListing {
            directory: root_a.clone(),
            directory_key: FilePathKey::from_path(&root_a),
            entries: vec![make_entry(&root_a, "inc", FileEntryKind::Directory)],
            truncated: false,
            total_seen: 1,
        });
        let inc_a = root_a.join("inc");
        ws.set_expanded(&FilePathKey::from_path(&inc_a), true);
        ws.apply_listing(DirectoryListing {
            directory: inc_a.clone(),
            directory_key: FilePathKey::from_path(&inc_a),
            entries: vec![make_entry(&inc_a, "stm32", FileEntryKind::Directory)],
            truncated: false,
            total_seen: 1,
        });

        ws.apply_listing(DirectoryListing {
            directory: root_b.clone(),
            directory_key: FilePathKey::from_path(&root_b),
            entries: vec![make_entry(&root_b, "board.c", FileEntryKind::File)],
            truncated: false,
            total_seen: 1,
        });

        let proj = build_tree_projection(&ws);
        assert_eq!(proj.items.len(), 2);
        assert!(proj.items[0].label.as_ref().contains("drivers"));
        assert!(proj.items[1].label.as_ref().contains("drivers"));
        assert_ne!(proj.items[0].label, proj.items[1].label);
        // Inner single-child directory chain `inc / stm32` still compacts cleanly under root_a
        assert_eq!(proj.items[0].children.len(), 1);
        assert_eq!(proj.items[0].children[0].label.as_ref(), "inc / stm32");
    }
}
