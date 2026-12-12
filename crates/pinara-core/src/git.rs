use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::FilePathKey;

/// Semantic change status of a path in Git index or worktree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum GitChangeKind {
    Conflicted,
    Modified,
    Added,
    Deleted,
    Renamed,
    Copied,
    Untracked,
}

impl GitChangeKind {
    pub const fn badge(self) -> &'static str {
        match self {
            Self::Modified => "M",
            Self::Added => "A",
            Self::Deleted => "D",
            Self::Renamed => "R",
            Self::Copied => "C",
            Self::Untracked => "U",
            Self::Conflicted => "!",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Modified => crate::tr!("core.git.change_modified"),
            Self::Added => crate::tr!("core.git.change_added"),
            Self::Deleted => crate::tr!("core.git.change_deleted"),
            Self::Renamed => crate::tr!("core.git.change_renamed"),
            Self::Copied => crate::tr!("core.git.change_copied"),
            Self::Untracked => crate::tr!("core.git.change_untracked"),
            Self::Conflicted => crate::tr!("core.git.change_conflicted"),
        }
    }

    pub fn from_porcelain_byte(b: u8) -> Option<Self> {
        match b {
            b'M' | b'T' => Some(Self::Modified),
            b'A' => Some(Self::Added),
            b'D' => Some(Self::Deleted),
            b'R' => Some(Self::Renamed),
            b'C' => Some(Self::Copied),
            b'?' => Some(Self::Untracked),
            b'U' => Some(Self::Conflicted),
            _ => None,
        }
    }
}

/// Line insertion / deletion counts for a file diff (`+N −M`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GitLineStat {
    pub added: usize,
    pub removed: usize,
    pub binary: bool,
}

impl GitLineStat {
    pub fn is_empty(self) -> bool {
        !self.binary && self.added == 0 && self.removed == 0
    }
}

/// A single changed path reported by `git status --porcelain=v2`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitFileEntry {
    /// Repository-relative path using `/` separators.
    pub rel_path: String,
    /// Original path when renamed/copied.
    pub orig_path: Option<String>,
    pub index_status: Option<GitChangeKind>,
    pub worktree_status: Option<GitChangeKind>,
    /// Line stats for staged (`HEAD..index`), unstaged (`index..worktree`), and whole (`HEAD..worktree`).
    pub staged_stat: Option<GitLineStat>,
    pub unstaged_stat: Option<GitLineStat>,
    pub whole_stat: Option<GitLineStat>,
}

impl GitFileEntry {
    pub fn is_conflicted(&self) -> bool {
        self.index_status == Some(GitChangeKind::Conflicted)
            || self.worktree_status == Some(GitChangeKind::Conflicted)
    }

    pub fn is_staged(&self) -> bool {
        self.index_status.is_some() && !self.is_conflicted()
    }

    pub fn is_unstaged(&self) -> bool {
        self.worktree_status.is_some() && !self.is_conflicted()
    }

    pub fn is_untracked(&self) -> bool {
        self.worktree_status == Some(GitChangeKind::Untracked) && self.index_status.is_none()
    }

    pub fn primary_status(&self) -> GitChangeKind {
        if self.is_conflicted() {
            return GitChangeKind::Conflicted;
        }
        self.worktree_status
            .or(self.index_status)
            .unwrap_or(GitChangeKind::Modified)
    }

    pub fn status_for_group(&self, group: GitCommitGroup) -> GitChangeKind {
        match group {
            GitCommitGroup::Conflicts => GitChangeKind::Conflicted,
            GitCommitGroup::Staged => self.index_status.unwrap_or_else(|| self.primary_status()),
            GitCommitGroup::Changes => self
                .worktree_status
                .or(self.index_status)
                .unwrap_or(GitChangeKind::Modified),
            GitCommitGroup::Untracked => GitChangeKind::Untracked,
        }
    }

    pub fn line_stat_for(&self, staging_mode: bool, group: GitCommitGroup) -> Option<GitLineStat> {
        if self.is_conflicted() {
            return None;
        }
        let stat = match (staging_mode, group) {
            (true, GitCommitGroup::Staged) => self.staged_stat,
            (true, _) => self.unstaged_stat.or(self.whole_stat),
            (false, _) => self.whole_stat.or(self.unstaged_stat).or(self.staged_stat),
        }?;
        if stat.binary || stat.is_empty() {
            None
        } else {
            Some(stat)
        }
    }

    pub fn abs_path(&self, repo_root: &Path) -> PathBuf {
        let mut path = repo_root.to_path_buf();
        for seg in self.rel_path.split('/') {
            if !seg.is_empty() {
                path.push(seg);
            }
        }
        path
    }
}

/// Active multi-step Git operation detected from `.git/` state files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitOperationKind {
    Merge,
    Rebase {
        current: Option<u32>,
        total: Option<u32>,
    },
    CherryPick,
    Revert,
}

impl GitOperationKind {
    pub fn label(self) -> String {
        match self {
            Self::Merge => crate::tr!("core.git.op_merge").to_string(),
            Self::Rebase {
                current: Some(cur),
                total: Some(tot),
            } => crate::tr!("core.git.op_rebase_progress", current = cur, total = tot),
            Self::Rebase { .. } => crate::tr!("core.git.op_rebase").to_string(),
            Self::CherryPick => crate::tr!("core.git.op_cherry_pick").to_string(),
            Self::Revert => crate::tr!("core.git.op_revert").to_string(),
        }
    }

    pub fn short_name(self) -> &'static str {
        match self {
            Self::Merge => crate::tr!("core.git.op_merge"),
            Self::Rebase { .. } => crate::tr!("core.git.op_rebase"),
            Self::CherryPick => crate::tr!("core.git.op_cherry_pick"),
            Self::Revert => crate::tr!("core.git.op_revert"),
        }
    }

    pub fn continue_button_label(self) -> &'static str {
        match self {
            Self::Merge => crate::tr!("core.git.op_continue_merge"),
            Self::Rebase { .. } => crate::tr!("core.git.op_continue_rebase"),
            Self::CherryPick => crate::tr!("core.git.op_continue_cherry_pick"),
            Self::Revert => crate::tr!("core.git.op_continue_revert"),
        }
    }

    pub fn banner_text(self, unresolved_conflicts: usize, has_conflicted_entries: bool) -> String {
        let op = self.label();
        if unresolved_conflicts > 0 {
            crate::tr!(
                "core.git.op_banner_conflicts",
                op = op,
                count = unresolved_conflicts
            )
        } else if has_conflicted_entries {
            crate::tr!("core.git.op_banner_resolved", op = op)
        } else {
            crate::tr!("core.git.op_banner_active", op = op)
        }
    }
}

/// Synchronized state between HEAD and upstream/remote (matches Winc `SyncState`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitSyncState {
    NoRemote,
    Publish,
    InSync,
    Push(u32),
    Pull(u32),
    Both { ahead: u32, behind: u32 },
}

/// Branch entry listed by `git for-each-ref`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitBranchInfo {
    pub name: String,
    pub is_current: bool,
    pub is_remote: bool,
    pub upstream: Option<String>,
    pub ahead: u32,
    pub behind: u32,
    pub relative_date: String,
    pub subject: String,
}

/// Tag entry listed by `git for-each-ref refs/tags`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitTagInfo {
    pub name: String,
    pub oid: String,
    pub relative_date: String,
}

/// Remote entry parsed from `git remote -v`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitRemoteInfo {
    pub name: String,
    pub url: String,
}

/// Stash entry parsed from `git stash list`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitStashInfo {
    pub index: usize,
    pub oid: String,
    pub message: String,
    pub branch: Option<String>,
    pub relative_date: String,
    pub timestamp: i64,
}

impl GitStashInfo {
    /// Display title stripping Git's `WIP on <branch>:` / `On <branch>:` boilerplate.
    pub fn display_title(&self) -> String {
        let raw = self.message.trim();
        for prefix in ["WIP on ", "On "] {
            if let Some(rest) = raw.strip_prefix(prefix)
                && let Some((_, after)) = rest.split_once(':')
            {
                let cleaned = after.trim();
                if !cleaned.is_empty() {
                    return cleaned.to_string();
                }
            }
        }
        if raw.is_empty() {
            format!("stash@{{{}}}", self.index)
        } else {
            raw.to_string()
        }
    }
}

/// Worktree entry listed by `git worktree list --porcelain`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitWorktreeInfo {
    pub path: PathBuf,
    pub name: String,
    pub branch: Option<String>,
    pub head_short: String,
    pub is_main: bool,
    pub is_current: bool,
    pub locked: bool,
    pub missing: bool,
}

/// Classification of a ref decoration badge attached to a commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitRefKind {
    Head,
    LocalBranch,
    RemoteBranch,
    Tag,
}

/// Single ref badge attached to a commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitCommitRef {
    pub name: String,
    pub kind: GitRefKind,
}

/// Relative position of a commit vs upstream (`@{upstream}`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum GitCommitSide {
    #[default]
    Both,
    Outgoing,
    Incoming,
}

/// Commit entry parsed from `git log`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitCommitInfo {
    pub short_hash: String,
    pub full_hash: String,
    pub parents: Vec<String>,
    pub author: String,
    pub email: String,
    pub relative_date: String,
    pub local_date: String,
    pub timestamp: i64,
    pub subject: String,
    pub refs: String,
    pub parsed_refs: Vec<GitCommitRef>,
    pub side: GitCommitSide,
}

impl GitCommitInfo {
    pub fn is_merge(&self) -> bool {
        self.parents.len() > 1
    }

    pub fn is_head(&self) -> bool {
        self.parsed_refs.iter().any(|r| r.kind == GitRefKind::Head)
    }
}

/// Single changed file in a historical commit or stash peek.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitCommitFileChange {
    pub rel_path: String,
    pub orig_path: Option<String>,
    pub status: GitChangeKind,
    pub added: usize,
    pub removed: usize,
    pub binary: bool,
}

/// Detailed view of a single commit (full message, changed files, containing branches).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitCommitDetail {
    pub full_hash: String,
    pub message: String,
    pub files: Vec<GitCommitFileChange>,
    pub branches: Vec<String>,
}

/// Branch scope filter in Git Log.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum GitLogBranchScope {
    #[default]
    All,
    Local,
    Remote,
}

impl GitLogBranchScope {
    pub fn label(self) -> &'static str {
        match self {
            Self::All => crate::tr!("core.git.log_scope_all"),
            Self::Local => crate::tr!("core.git.log_scope_local"),
            Self::Remote => crate::tr!("core.git.log_scope_remote"),
        }
    }
}

/// Date preset filter in Git Log.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum GitLogDateFilter {
    #[default]
    All,
    Last24Hours,
    Last7Days,
    Last30Days,
    LastYear,
}

impl GitLogDateFilter {
    pub const ALL: [Self; 5] = [
        Self::All,
        Self::Last24Hours,
        Self::Last7Days,
        Self::Last30Days,
        Self::LastYear,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::All => crate::tr!("core.git.log_date_all"),
            Self::Last24Hours => crate::tr!("core.git.log_date_24h"),
            Self::Last7Days => crate::tr!("core.git.log_date_7d"),
            Self::Last30Days => crate::tr!("core.git.log_date_30d"),
            Self::LastYear => crate::tr!("core.git.log_date_year"),
        }
    }

    pub const fn git_since_arg(self) -> Option<&'static str> {
        match self {
            Self::All => None,
            Self::Last24Hours => Some("24 hours ago"),
            Self::Last7Days => Some("7 days ago"),
            Self::Last30Days => Some("30 days ago"),
            Self::LastYear => Some("1 year ago"),
        }
    }
}

/// Query parameters for loading the 3-pane Git Log view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitLogQuery {
    pub search: String,
    pub branch_scope: GitLogBranchScope,
    pub branches: Vec<String>,
    pub author: Option<String>,
    pub date: GitLogDateFilter,
    pub path: Option<String>,
    pub skip: usize,
    pub limit: usize,
}

impl Default for GitLogQuery {
    fn default() -> Self {
        Self {
            search: String::new(),
            branch_scope: GitLogBranchScope::All,
            branches: Vec::new(),
            author: None,
            date: GitLogDateFilter::All,
            path: None,
            skip: 0,
            limit: 120,
        }
    }
}

impl GitLogQuery {
    pub fn has_active_filter(&self) -> bool {
        !self.search.trim().is_empty()
            || self.branch_scope != GitLogBranchScope::All
            || !self.branches.is_empty()
            || self.author.as_deref().is_some_and(|a| !a.is_empty())
            || self.date != GitLogDateFilter::All
            || self.path.as_deref().is_some_and(|p| !p.is_empty())
    }
}

/// Complete repository state snapshot refreshed asynchronously by `pinara-engine::git`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitRepoSnapshot {
    pub repo_root: PathBuf,
    pub head_branch: String,
    pub head_oid: String,
    pub detached: bool,
    pub upstream: Option<String>,
    pub ahead: u32,
    pub behind: u32,
    pub remotes: Vec<GitRemoteInfo>,
    pub operation: Option<GitOperationKind>,
    pub entries: Vec<GitFileEntry>,
    pub worktrees: Vec<GitWorktreeInfo>,
    pub branches: Vec<GitBranchInfo>,
    pub tags: Vec<GitTagInfo>,
    pub stashes: Vec<GitStashInfo>,
    pub recent_commits: Vec<GitCommitInfo>,
    pub recent_graph: Vec<GitGraphRow>,
    pub head_is_unpushed: bool,
}

impl GitRepoSnapshot {
    pub fn branch_display(&self) -> String {
        if self.detached {
            let short = &self.head_oid[..self.head_oid.len().min(7)];
            if short.is_empty() {
                crate::tr!("core.git.detached_head").to_string()
            } else {
                format!("({short})")
            }
        } else if self.head_branch.is_empty() {
            "HEAD".to_string()
        } else {
            self.head_branch.clone()
        }
    }

    pub fn sync_state(&self) -> GitSyncState {
        if self.remotes.is_empty() {
            return GitSyncState::NoRemote;
        }
        if self.detached {
            return GitSyncState::InSync;
        }
        if self.upstream.is_none() {
            return GitSyncState::Publish;
        }
        match (self.ahead, self.behind) {
            (0, 0) => GitSyncState::InSync,
            (a, 0) => GitSyncState::Push(a),
            (0, b) => GitSyncState::Pull(b),
            (ahead, behind) => GitSyncState::Both { ahead, behind },
        }
    }

    pub fn current_worktree_label(&self) -> Option<String> {
        if self.worktrees.len() <= 1 {
            return None;
        }
        self.worktrees.iter().find(|wt| wt.is_current).map(|wt| {
            if wt.is_main {
                crate::tr!("core.git.main_worktree").to_string()
            } else {
                wt.name.clone()
            }
        })
    }

    pub fn staged_entries(&self) -> Vec<&GitFileEntry> {
        self.entries.iter().filter(|e| e.is_staged()).collect()
    }

    pub fn unstaged_entries(&self) -> Vec<&GitFileEntry> {
        self.entries.iter().filter(|e| e.is_unstaged()).collect()
    }

    pub fn conflicted_count(&self) -> usize {
        self.entries.iter().filter(|e| e.is_conflicted()).count()
    }

    pub fn total_change_count(&self) -> usize {
        self.entries.len()
    }

    pub fn last_commit(&self) -> Option<&GitCommitInfo> {
        self.recent_commits
            .iter()
            .find(|c| c.side != GitCommitSide::Incoming)
    }

    pub fn undoable_last_commit(&self) -> Option<&GitCommitInfo> {
        if !self.head_is_unpushed || self.operation.is_some() {
            return None;
        }
        let last = self.last_commit()?;
        // A root commit has no HEAD~1 for a soft reset.
        if last.parents.is_empty() {
            return None;
        }
        Some(last)
    }

    /// Builds fast lookup maps keyed by normalized `FilePathKey` strings for file-tree rendering.
    pub fn build_tree_decorations(&self) -> (HashMap<String, GitChangeKind>, HashSet<String>) {
        let mut files = HashMap::new();
        let mut dirty_dirs = HashSet::new();
        let root_key = FilePathKey::from_path(&self.repo_root).as_str().to_string();

        for entry in &self.entries {
            let abs = entry.abs_path(&self.repo_root);
            let key = FilePathKey::from_path(&abs).as_str().to_string();
            files.insert(key, entry.primary_status());

            let mut cur = abs.parent();
            while let Some(dir) = cur {
                let dkey = FilePathKey::from_path(dir).as_str().to_string();
                dirty_dirs.insert(dkey.clone());
                if dkey == root_key {
                    break;
                }
                cur = dir.parent();
            }
        }
        (files, dirty_dirs)
    }
}

/// Palette cycle length for commit graph lanes.
pub const GIT_GRAPH_COLORS: u8 = 8;

/// A single lane transition segment inside the upper or lower half of a commit row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GitGraphSegment {
    pub from: usize,
    pub to: usize,
    pub color: u8,
    pub line: u32,
    pub skips: bool,
}

/// Computed graph geometry for one commit row.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GitGraphRow {
    pub lane: usize,
    pub color: u8,
    pub line: u32,
    pub up: Vec<GitGraphSegment>,
    pub down: Vec<GitGraphSegment>,
    pub width: usize,
}

mod graph;
pub use graph::{GitGraph, build_commit_graph, build_filtered_commit_graph};

// ---------------------------------------------------------------------------
// Commit Sidebar Grouping, Sorting & Tree/Flat Row Builder
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GitCommitGroup {
    Conflicts,
    Staged,
    Changes,
    Untracked,
}

impl GitCommitGroup {
    pub fn title(self) -> &'static str {
        match self {
            Self::Conflicts => crate::tr!("core.git.group_conflicts"),
            Self::Staged => crate::tr!("core.git.group_staged"),
            Self::Changes => crate::tr!("core.git.group_changes"),
            Self::Untracked => crate::tr!("core.git.group_untracked"),
        }
    }

    pub fn ordered_for_mode(staging_area: bool) -> &'static [Self] {
        if staging_area {
            &[Self::Conflicts, Self::Staged, Self::Changes]
        } else {
            &[Self::Conflicts, Self::Changes, Self::Untracked]
        }
    }

    pub fn holds(self, entry: &GitFileEntry, staging_area: bool) -> bool {
        match (staging_area, self) {
            (_, Self::Conflicts) => entry.is_conflicted(),
            (true, Self::Staged) => entry.is_staged(),
            (true, Self::Changes) => entry.is_unstaged(),
            (true, Self::Untracked) => false,
            (false, Self::Changes) => !entry.is_conflicted() && !entry.is_untracked(),
            (false, Self::Untracked) => entry.is_untracked(),
            (false, Self::Staged) => false,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum GitCommitSort {
    #[default]
    Path,
    Name,
    Status,
}

impl GitCommitSort {
    pub const ALL: [Self; 3] = [Self::Path, Self::Name, Self::Status];

    pub fn label(self) -> &'static str {
        match self {
            Self::Path => crate::tr!("core.git.sort_path"),
            Self::Name => crate::tr!("core.git.sort_name"),
            Self::Status => crate::tr!("core.git.sort_status"),
        }
    }
}

/// Flattened render row for the Git sidebar change list (Group / File).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitCommitTreeRow {
    Group {
        group: GitCommitGroup,
        member_indices: Vec<usize>,
        collapsed: bool,
        added: usize,
        removed: usize,
    },
    File {
        group: GitCommitGroup,
        entry_index: usize,
    },
}

fn sort_entry_indices(
    indices: &mut [usize],
    entries: &[GitFileEntry],
    group: GitCommitGroup,
    sort: GitCommitSort,
) {
    indices.sort_by(|&a, &b| {
        let ea = &entries[a];
        let eb = &entries[b];
        match sort {
            GitCommitSort::Path => ea
                .rel_path
                .to_ascii_lowercase()
                .cmp(&eb.rel_path.to_ascii_lowercase()),
            GitCommitSort::Name => {
                let na = ea.rel_path.rsplit('/').next().unwrap_or(&ea.rel_path);
                let nb = eb.rel_path.rsplit('/').next().unwrap_or(&eb.rel_path);
                na.to_ascii_lowercase()
                    .cmp(&nb.to_ascii_lowercase())
                    .then_with(|| ea.rel_path.cmp(&eb.rel_path))
            }
            GitCommitSort::Status => ea
                .status_for_group(group)
                .cmp(&eb.status_for_group(group))
                .then_with(|| {
                    ea.rel_path
                        .to_ascii_lowercase()
                        .cmp(&eb.rel_path.to_ascii_lowercase())
                }),
        }
    });
}

/// Projects repository status entries into grouped flat commit rows (no directory hierarchy).
pub fn build_commit_rows(
    entries: &[GitFileEntry],
    staging_area: bool,
    sort: GitCommitSort,
    collapsed_groups: &HashSet<GitCommitGroup>,
) -> Vec<GitCommitTreeRow> {
    let mut rows = Vec::new();
    for &group in GitCommitGroup::ordered_for_mode(staging_area) {
        let mut members: Vec<usize> = entries
            .iter()
            .enumerate()
            .filter_map(|(idx, e)| group.holds(e, staging_area).then_some(idx))
            .collect();
        if members.is_empty() {
            continue;
        }
        let (mut added, mut removed) = (0usize, 0usize);
        for &idx in &members {
            if let Some(st) = entries[idx].line_stat_for(staging_area, group) {
                added += st.added;
                removed += st.removed;
            }
        }
        let collapsed = collapsed_groups.contains(&group);
        rows.push(GitCommitTreeRow::Group {
            group,
            member_indices: members.clone(),
            collapsed,
            added,
            removed,
        });
        if collapsed {
            continue;
        }
        sort_entry_indices(&mut members, entries, group, sort);
        for entry_index in members {
            rows.push(GitCommitTreeRow::File { group, entry_index });
        }
    }
    rows
}

/// Returns the commit message formatting lint hint (`首行 N/72` or `首行后应空一行`).
pub fn commit_message_hint(message: &str) -> Option<String> {
    let mut lines = message.lines();
    let first = lines.next()?;
    let subject_cols: usize = first
        .chars()
        .map(|c| if c.is_ascii() { 1 } else { 2 })
        .sum();
    if subject_cols > 72 {
        return Some(crate::tr!(
            "core.git.commit_hint_first_line_len",
            cols = subject_cols
        ));
    }
    if let Some(second) = lines.next()
        && !second.trim().is_empty()
    {
        return Some(crate::tr!("core.git.commit_hint_blank_line").to_string());
    }
    None
}

/// Deterministic djb2 hash bucket for commit author avatars.
pub fn author_avatar_index(author: &str, palette_len: usize) -> usize {
    if palette_len == 0 {
        return 0;
    }
    let mut hash: u32 = 5381;
    for b in author.bytes() {
        hash = hash.wrapping_mul(33).wrapping_add(u32::from(b));
    }
    (hash as usize) % palette_len
}

// ---------------------------------------------------------------------------
// Hierarchical Branch Tree Projection (for Branch Picker & Git Log Branches Pane)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitBranchTreeRow {
    Folder {
        key: String,
        label: String,
        depth: usize,
        collapsed: bool,
    },
    Branch {
        index: usize,
        label: String,
        depth: usize,
    },
}

#[derive(Default)]
struct BranchDirNode {
    dirs: BTreeMap<String, BranchDirNode>,
    leaves: Vec<(String, usize)>,
}

impl BranchDirNode {
    fn insert(&mut self, display_name: &str, index: usize) {
        let mut parts = display_name.split('/').peekable();
        let mut node = self;
        while let Some(seg) = parts.next() {
            if parts.peek().is_none() {
                node.leaves.push((seg.to_string(), index));
            } else if !seg.is_empty() {
                node = node.dirs.entry(seg.to_string()).or_default();
            }
        }
    }
}

fn emit_branch_node(
    node: &BranchDirNode,
    group_prefix: &str,
    prefix: &str,
    depth: usize,
    expand_all: bool,
    collapsed_folders: &HashSet<String>,
    out: &mut Vec<GitBranchTreeRow>,
) {
    for (name, child) in &node.dirs {
        let mut label = name.clone();
        let mut full_path = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}/{name}")
        };
        let mut cur = child;
        while cur.leaves.is_empty() && cur.dirs.len() == 1 {
            let (next_name, next_node) = cur.dirs.iter().next().unwrap();
            label.push('/');
            label.push_str(next_name);
            full_path.push('/');
            full_path.push_str(next_name);
            cur = next_node;
        }
        let key = format!("{group_prefix}:{full_path}");
        let collapsed = !expand_all && collapsed_folders.contains(&key);
        out.push(GitBranchTreeRow::Folder {
            key,
            label,
            depth,
            collapsed,
        });
        if !collapsed {
            emit_branch_node(
                cur,
                group_prefix,
                &full_path,
                depth + 1,
                expand_all,
                collapsed_folders,
                out,
            );
        }
    }
    for (label, index) in &node.leaves {
        out.push(GitBranchTreeRow::Branch {
            index: *index,
            label: label.clone(),
            depth,
        });
    }
}

/// Builds a hierarchical `/` folder tree for a list of `(branch_index, display_name)` pairs.
pub fn build_branch_tree_rows(
    items: &[(usize, &str)],
    group_prefix: &str,
    expand_all: bool,
    collapsed_folders: &HashSet<String>,
) -> Vec<GitBranchTreeRow> {
    let mut root = BranchDirNode::default();
    for &(idx, name) in items {
        root.insert(name, idx);
    }
    let mut out = Vec::new();
    emit_branch_node(
        &root,
        group_prefix,
        "",
        0,
        expand_all,
        collapsed_folders,
        &mut out,
    );
    out
}

// ---------------------------------------------------------------------------
// Parsers
// ---------------------------------------------------------------------------

/// Parsed branch header + file statuses from `git status --porcelain=v2 --branch -z`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedGitStatus {
    pub head_oid: String,
    pub head_branch: String,
    pub detached: bool,
    pub upstream: Option<String>,
    pub ahead: u32,
    pub behind: u32,
    pub entries: Vec<GitFileEntry>,
}

/// Parses `git status --porcelain=v2 --branch -z` raw NUL-delimited output losslessly.
pub fn parse_git_status_porcelain_v2_z(bytes: &[u8]) -> ParsedGitStatus {
    let mut parsed = ParsedGitStatus::default();
    let records: Vec<&[u8]> = bytes.split(|&b| b == 0).collect();
    let mut i = 0;

    while i < records.len() {
        let rec = records[i];
        i += 1;
        if rec.is_empty() {
            continue;
        }
        let text = String::from_utf8_lossy(rec);
        if let Some(rest) = text.strip_prefix("# ") {
            if let Some(oid) = rest.strip_prefix("branch.oid ") {
                parsed.head_oid = if oid == "(initial)" {
                    String::new()
                } else {
                    oid.trim().to_string()
                };
            } else if let Some(head) = rest.strip_prefix("branch.head ") {
                let head = head.trim();
                if head == "(detached)" {
                    parsed.detached = true;
                    parsed.head_branch.clear();
                } else {
                    parsed.detached = false;
                    parsed.head_branch = head.to_string();
                }
            } else if let Some(up) = rest.strip_prefix("branch.upstream ") {
                parsed.upstream = Some(up.trim().to_string());
            } else if let Some(ab) = rest.strip_prefix("branch.ab ") {
                for part in ab.split_whitespace() {
                    if let Some(a) = part.strip_prefix('+') {
                        parsed.ahead = a.parse().unwrap_or(0);
                    } else if let Some(b) = part.strip_prefix('-') {
                        parsed.behind = b.parse().unwrap_or(0);
                    }
                }
            }
        } else if text.starts_with("1 ") {
            if let Some((xy, path)) = parse_v2_xy_and_path(&text, 8) {
                parsed.entries.push(GitFileEntry {
                    rel_path: path.to_string(),
                    orig_path: None,
                    index_status: GitChangeKind::from_porcelain_byte(xy.0),
                    worktree_status: GitChangeKind::from_porcelain_byte(xy.1),
                    staged_stat: None,
                    unstaged_stat: None,
                    whole_stat: None,
                });
            }
        } else if text.starts_with("2 ") {
            let orig_path = records
                .get(i)
                .map(|r| String::from_utf8_lossy(r).into_owned());
            if orig_path.is_some() {
                i += 1;
            }
            if let Some((xy, path)) = parse_v2_xy_and_path(&text, 9) {
                parsed.entries.push(GitFileEntry {
                    rel_path: path.to_string(),
                    orig_path,
                    index_status: GitChangeKind::from_porcelain_byte(xy.0),
                    worktree_status: GitChangeKind::from_porcelain_byte(xy.1),
                    staged_stat: None,
                    unstaged_stat: None,
                    whole_stat: None,
                });
            }
        } else if text.starts_with("u ") {
            if let Some((_xy, path)) = parse_v2_xy_and_path(&text, 10) {
                parsed.entries.push(GitFileEntry {
                    rel_path: path.to_string(),
                    orig_path: None,
                    index_status: Some(GitChangeKind::Conflicted),
                    worktree_status: Some(GitChangeKind::Conflicted),
                    staged_stat: None,
                    unstaged_stat: None,
                    whole_stat: None,
                });
            }
        } else if let Some(path) = text.strip_prefix("? ") {
            parsed.entries.push(GitFileEntry {
                rel_path: path.to_string(),
                orig_path: None,
                index_status: None,
                worktree_status: Some(GitChangeKind::Untracked),
                staged_stat: None,
                unstaged_stat: None,
                whole_stat: None,
            });
        }
    }

    parsed
}

fn parse_v2_xy_and_path(record: &str, fields_before_path: usize) -> Option<((u8, u8), &str)> {
    let bytes = record.as_bytes();
    if bytes.len() < 4 {
        return None;
    }
    let xy = (bytes[2], bytes[3]);
    let mut spaces = 0usize;
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b' ' {
            spaces += 1;
            if spaces == fields_before_path {
                return Some((xy, &record[idx + 1..]));
            }
        }
    }
    None
}

/// Parses `git diff --numstat -z` output into a map from repository-relative path to `GitLineStat`.
pub fn parse_git_numstat_z(bytes: &[u8]) -> HashMap<String, GitLineStat> {
    let mut map = HashMap::new();
    let records: Vec<&[u8]> = bytes.split(|&b| b == 0).collect();
    let mut i = 0;
    while i < records.len() {
        let rec = records[i];
        i += 1;
        if rec.is_empty() {
            continue;
        }
        let text = String::from_utf8_lossy(rec);
        let mut parts = text.splitn(3, '\t');
        let added_s = parts.next().unwrap_or_default().trim();
        let removed_s = parts.next().unwrap_or_default().trim();
        let path_s = parts.next().unwrap_or_default();
        let stat = if added_s == "-" || removed_s == "-" {
            GitLineStat {
                added: 0,
                removed: 0,
                binary: true,
            }
        } else {
            GitLineStat {
                added: added_s.parse().unwrap_or(0),
                removed: removed_s.parse().unwrap_or(0),
                binary: false,
            }
        };
        if path_s.is_empty() {
            // Rename format in `-z`: `<add>\t<del>\t\0<old>\0<new>\0`
            let _old = records.get(i);
            let new = records.get(i + 1);
            if let Some(new_bytes) = new {
                let new_path = String::from_utf8_lossy(new_bytes).into_owned();
                if !new_path.is_empty() {
                    map.insert(new_path, stat);
                }
                i += 2;
            }
        } else {
            map.insert(path_s.to_string(), stat);
        }
    }
    map
}

/// Parses `git worktree list --porcelain` output.
pub fn parse_git_worktree_list_porcelain(text: &str, current_root: &Path) -> Vec<GitWorktreeInfo> {
    let current_key = FilePathKey::from_path(current_root);
    let mut out = Vec::new();
    let mut path: Option<PathBuf> = None;
    let mut head = String::new();
    let mut branch: Option<String> = None;
    let mut locked = false;
    let mut missing = false;

    let flush = |out: &mut Vec<GitWorktreeInfo>,
                 path: &mut Option<PathBuf>,
                 head: &mut String,
                 branch: &mut Option<String>,
                 locked: &mut bool,
                 missing: &mut bool| {
        if let Some(p) = path.take() {
            let is_main = out.is_empty();
            let is_current = FilePathKey::from_path(&p) == current_key;
            let name = p
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| p.display().to_string());
            let head_short = head[..head.len().min(7)].to_string();
            out.push(GitWorktreeInfo {
                path: p,
                name,
                branch: branch.take(),
                head_short,
                is_main,
                is_current,
                locked: *locked,
                missing: *missing,
            });
            head.clear();
            *locked = false;
            *missing = false;
        }
    };

    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            flush(
                &mut out,
                &mut path,
                &mut head,
                &mut branch,
                &mut locked,
                &mut missing,
            );
            continue;
        }
        if let Some(p) = trimmed.strip_prefix("worktree ") {
            flush(
                &mut out,
                &mut path,
                &mut head,
                &mut branch,
                &mut locked,
                &mut missing,
            );
            path = Some(PathBuf::from(p));
        } else if let Some(h) = trimmed.strip_prefix("HEAD ") {
            head = h.to_string();
        } else if let Some(b) = trimmed.strip_prefix("branch ") {
            branch = Some(b.strip_prefix("refs/heads/").unwrap_or(b).to_string());
        } else if trimmed == "locked" || trimmed.starts_with("locked ") {
            locked = true;
        } else if trimmed == "prunable" || trimmed.starts_with("prunable ") {
            missing = true;
        }
    }
    flush(
        &mut out,
        &mut path,
        &mut head,
        &mut branch,
        &mut locked,
        &mut missing,
    );
    out
}

/// Parses `git for-each-ref` branch output.
/// Supports both legacy 5-column format and enriched 7-column format:
/// `%(HEAD)\t%(refname:short)\t%(refname)\t%(upstream:short)\t%(upstream:track)\t%(committerdate:relative)\t%(contents:subject)`
pub fn parse_git_branches(text: &str) -> Vec<GitBranchInfo> {
    let mut branches = Vec::new();
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let cols: Vec<&str> = line.split('\t').collect();
        let head = cols.first().copied().unwrap_or_default().trim();
        let short = cols.get(1).copied().unwrap_or_default().trim();
        let full = cols.get(2).copied().unwrap_or_default().trim();
        let upstream = cols.get(3).copied().unwrap_or_default().trim();
        if short.is_empty() || short.ends_with("/HEAD") {
            continue;
        }
        let (ahead, behind, relative_date, subject) = if cols.len() >= 7 {
            let track = cols.get(4).copied().unwrap_or_default().trim();
            let (a, b) = parse_upstream_track(track);
            let rel = cols.get(5).copied().unwrap_or_default().trim().to_string();
            let subj = cols[6..].join("\t").trim().to_string();
            (a, b, rel, subj)
        } else {
            let subj = cols.get(4).copied().unwrap_or_default().trim().to_string();
            (0, 0, String::new(), subj)
        };
        branches.push(GitBranchInfo {
            name: short.to_string(),
            is_current: head == "*",
            is_remote: full.starts_with("refs/remotes/"),
            upstream: (!upstream.is_empty()).then(|| upstream.to_string()),
            ahead,
            behind,
            relative_date,
            subject,
        });
    }
    branches
}

fn parse_upstream_track(track: &str) -> (u32, u32) {
    let inner = track.trim().trim_start_matches('[').trim_end_matches(']');
    let mut ahead = 0u32;
    let mut behind = 0u32;
    for part in inner.split(',') {
        let part = part.trim();
        if let Some(n) = part.strip_prefix("ahead ") {
            ahead = n.trim().parse().unwrap_or(0);
        } else if let Some(n) = part.strip_prefix("behind ") {
            behind = n.trim().parse().unwrap_or(0);
        }
    }
    (ahead, behind)
}

/// Parses `git for-each-ref --format=%(refname:short)\t%(objectname:short)\t%(creatordate:relative) refs/tags`.
pub fn parse_git_tags(text: &str) -> Vec<GitTagInfo> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.splitn(3, '\t');
        let name = parts.next().unwrap_or_default().trim();
        let oid = parts.next().unwrap_or_default().trim();
        let relative_date = parts.next().unwrap_or_default().trim();
        if !name.is_empty() {
            out.push(GitTagInfo {
                name: name.to_string(),
                oid: oid.to_string(),
                relative_date: relative_date.to_string(),
            });
        }
    }
    out
}

/// Parses `git remote -v` output (deduplicating fetch/push lines per remote).
pub fn parse_git_remotes(text: &str) -> Vec<GitRemoteInfo> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let Some(name) = parts.next() else {
            continue;
        };
        let Some(url) = parts.next() else {
            continue;
        };
        if seen.insert(name.to_string()) {
            out.push(GitRemoteInfo {
                name: name.to_string(),
                url: url.to_string(),
            });
        }
    }
    out
}

/// Parses `git stash list --format=%H%x1f%gs%x1f%ar%x1f%at%x1e` output.
pub fn parse_git_stash_list(text: &str) -> Vec<GitStashInfo> {
    let mut stashes = Vec::new();
    for (index, rec) in text.split('\x1e').enumerate() {
        let rec = rec.trim();
        if rec.is_empty() {
            continue;
        }
        let mut parts = rec.split('\x1f');
        let oid = parts.next().unwrap_or_default().trim().to_string();
        let message = parts.next().unwrap_or_default().trim().to_string();
        let relative_date = parts.next().unwrap_or_default().trim().to_string();
        let timestamp = parts
            .next()
            .unwrap_or_default()
            .trim()
            .parse::<i64>()
            .unwrap_or(0);
        if oid.is_empty() {
            continue;
        }
        let branch = extract_stash_branch(&message);
        stashes.push(GitStashInfo {
            index,
            oid,
            message,
            branch,
            relative_date,
            timestamp,
        });
    }
    stashes
}

fn extract_stash_branch(msg: &str) -> Option<String> {
    for prefix in ["WIP on ", "On "] {
        if let Some(rest) = msg.strip_prefix(prefix)
            && let Some((br, _)) = rest.split_once(':')
        {
            let br = br.trim();
            if !br.is_empty() && br != "(no branch)" {
                return Some(br.to_string());
            }
        }
    }
    None
}

/// Parses Git `%D` ref decorations into structured badges.
pub fn parse_git_ref_decorations(raw: &str) -> Vec<GitCommitRef> {
    let mut out = Vec::new();
    for part in raw.split(',') {
        let token = part.trim();
        if token.is_empty() {
            continue;
        }
        if let Some(target) = token.strip_prefix("HEAD -> ") {
            out.push(GitCommitRef {
                name: target.trim().to_string(),
                kind: GitRefKind::Head,
            });
        } else if token == "HEAD" {
            out.push(GitCommitRef {
                name: "HEAD".to_string(),
                kind: GitRefKind::Head,
            });
        } else if let Some(tag) = token.strip_prefix("tag: ") {
            out.push(GitCommitRef {
                name: tag.trim().to_string(),
                kind: GitRefKind::Tag,
            });
        } else if token.ends_with("/HEAD") {
            continue;
        } else if token.contains('/') && token.starts_with("origin/") {
            out.push(GitCommitRef {
                name: token.to_string(),
                kind: GitRefKind::RemoteBranch,
            });
        } else {
            out.push(GitCommitRef {
                name: token.to_string(),
                kind: GitRefKind::LocalBranch,
            });
        }
    }
    out
}

/// Parses `git log` records.
/// Supports both legacy 6-field format (`%h\x1f%H\x1f%an\x1f%ar\x1f%s\x1f%D\x1e`)
/// and enriched 10-field format (`%h\x1f%H\x1f%P\x1f%an\x1f%ae\x1f%ar\x1f%ad\x1f%at\x1f%s\x1f%D\x1e`).
pub fn parse_git_log_records(text: &str) -> Vec<GitCommitInfo> {
    let mut commits = Vec::new();
    for rec in text.split('\x1e') {
        let rec = rec.trim();
        if rec.is_empty() {
            continue;
        }
        let cols: Vec<&str> = rec.split('\x1f').collect();
        if cols.len() >= 10 {
            let short_hash = cols[0].trim().to_string();
            let full_hash = cols[1].trim().to_string();
            let parents = cols[2]
                .split_whitespace()
                .map(str::to_string)
                .collect::<Vec<_>>();
            let author = cols[3].trim().to_string();
            let email = cols[4].trim().to_string();
            let relative_date = cols[5].trim().to_string();
            let local_date = cols[6].trim().to_string();
            let timestamp = cols[7].trim().parse::<i64>().unwrap_or(0);
            let subject = cols[8].trim().to_string();
            let refs = cols[9].trim().to_string();
            let parsed_refs = parse_git_ref_decorations(&refs);
            if !short_hash.is_empty() {
                commits.push(GitCommitInfo {
                    short_hash,
                    full_hash,
                    parents,
                    author,
                    email,
                    relative_date,
                    local_date,
                    timestamp,
                    subject,
                    refs,
                    parsed_refs,
                    side: GitCommitSide::Both,
                });
            }
        } else {
            let short_hash = cols.first().copied().unwrap_or_default().trim().to_string();
            let full_hash = cols.get(1).copied().unwrap_or_default().trim().to_string();
            let author = cols.get(2).copied().unwrap_or_default().trim().to_string();
            let relative_date = cols.get(3).copied().unwrap_or_default().trim().to_string();
            let subject = cols.get(4).copied().unwrap_or_default().trim().to_string();
            let refs = cols.get(5).copied().unwrap_or_default().trim().to_string();
            let parsed_refs = parse_git_ref_decorations(&refs);
            if !short_hash.is_empty() {
                commits.push(GitCommitInfo {
                    short_hash,
                    full_hash,
                    parents: Vec::new(),
                    author,
                    email: String::new(),
                    relative_date: relative_date.clone(),
                    local_date: relative_date,
                    timestamp: 0,
                    subject,
                    refs,
                    parsed_refs,
                    side: GitCommitSide::Both,
                });
            }
        }
    }
    commits
}

/// Parses combined `git show --name-status` + `--numstat` output into `Vec<GitCommitFileChange>`.
pub fn parse_git_commit_files(name_status_z: &[u8], numstat_z: &[u8]) -> Vec<GitCommitFileChange> {
    let stats = parse_git_numstat_z(numstat_z);
    let mut out = Vec::new();
    let records: Vec<&[u8]> = name_status_z.split(|&b| b == 0).collect();
    let mut i = 0;
    while i < records.len() {
        let code = String::from_utf8_lossy(records[i]).trim().to_string();
        i += 1;
        if code.is_empty() {
            continue;
        }
        let first_byte = code.as_bytes().first().copied().unwrap_or(b'M');
        let status =
            GitChangeKind::from_porcelain_byte(first_byte).unwrap_or(GitChangeKind::Modified);
        let (rel_path, orig_path) = if matches!(first_byte, b'R' | b'C') {
            let old = records
                .get(i)
                .map(|r| String::from_utf8_lossy(r).into_owned());
            let new = records
                .get(i + 1)
                .map(|r| String::from_utf8_lossy(r).into_owned());
            i += 2;
            match new {
                Some(n) if !n.is_empty() => (n, old),
                _ => continue,
            }
        } else {
            let path = records
                .get(i)
                .map(|r| String::from_utf8_lossy(r).into_owned())
                .unwrap_or_default();
            i += 1;
            if path.is_empty() {
                continue;
            }
            (path, None)
        };
        let stat = stats.get(&rel_path).copied().unwrap_or_default();
        out.push(GitCommitFileChange {
            rel_path,
            orig_path,
            status,
            added: stat.added,
            removed: stat.removed,
            binary: stat.binary,
        });
    }
    out
}

/// A single annotated source line produced by `git blame --porcelain`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitBlameLine {
    /// 1-based line number in the current file.
    pub line_number: u32,
    pub oid: String,
    pub short_hash: String,
    pub is_uncommitted: bool,
    pub author: String,
    pub author_time: i64,
    pub date_short: String,
    pub summary: String,
}

/// A single commit entry produced by `git log -L <start>,<end>:<path>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitSelectionHistoryEntry {
    pub oid: String,
    pub short_hash: String,
    pub author_name: String,
    pub relative_date: String,
    pub date_iso: String,
    pub subject: String,
    pub diff_text: String,
}

#[derive(Default, Clone)]
struct BlameCommitMeta {
    author: String,
    author_time: i64,
    author_tz_offset_secs: i64,
    summary: String,
}

fn parse_git_tz_offset_secs(tz: &str) -> i64 {
    let trimmed = tz.trim();
    if trimmed.len() != 5 {
        return 0;
    }
    let sign = match trimmed.as_bytes()[0] {
        b'+' => 1_i64,
        b'-' => -1_i64,
        _ => return 0,
    };
    let Ok(hours) = trimmed[1..3].parse::<i64>() else {
        return 0;
    };
    let Ok(mins) = trimmed[3..5].parse::<i64>() else {
        return 0;
    };
    sign * (hours * 3600 + mins * 60)
}

/// Formats a Unix epoch timestamp + timezone offset as `YYYY-MM-DD` (Howard Hinnant civil algorithm).
pub fn format_unix_date_ymd(unix_secs: i64, tz_offset_secs: i64) -> String {
    let local_secs = unix_secs.saturating_add(tz_offset_secs);
    let days = local_secs.div_euclid(86_400);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let mut y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    if m <= 2 {
        y += 1;
    }
    format!("{y:04}-{m:02}-{d:02}")
}

/// Parses `git blame --porcelain` output into ordered per-line blame metadata.
pub fn parse_git_blame_porcelain(raw: &str) -> Vec<GitBlameLine> {
    let mut cache: HashMap<String, BlameCommitMeta> = HashMap::new();
    let mut out = Vec::new();
    let mut current_oid: Option<String> = None;
    let mut current_line: u32 = 0;

    for line in raw.lines() {
        if let Some(oid) = current_oid.as_ref() {
            if line.starts_with('\t') {
                let is_uncommitted = oid.bytes().all(|b| b == b'0');
                let meta = cache.get(oid).cloned().unwrap_or_default();
                let short_hash = if is_uncommitted {
                    crate::tr!("core.git.blame_uncommitted_short").to_string()
                } else {
                    oid.chars().take(7).collect()
                };
                let author = if is_uncommitted {
                    crate::tr!("core.git.blame_uncommitted_author").to_string()
                } else if meta.author.is_empty() {
                    crate::tr!("core.git.blame_unknown_author").to_string()
                } else {
                    meta.author
                };
                let date_short = if is_uncommitted || meta.author_time <= 0 {
                    String::new()
                } else {
                    format_unix_date_ymd(meta.author_time, meta.author_tz_offset_secs)
                };
                let summary = if is_uncommitted {
                    crate::tr!("core.git.blame_uncommitted_summary").to_string()
                } else {
                    meta.summary
                };
                out.push(GitBlameLine {
                    line_number: current_line,
                    oid: oid.clone(),
                    short_hash,
                    is_uncommitted,
                    author,
                    author_time: meta.author_time,
                    date_short,
                    summary,
                });
                current_oid = None;
                continue;
            }
            if let Some(rest) = line.strip_prefix("author ") {
                cache.entry(oid.clone()).or_default().author = rest.trim().to_string();
            } else if let Some(rest) = line.strip_prefix("author-time ") {
                if let Ok(ts) = rest.trim().parse::<i64>() {
                    cache.entry(oid.clone()).or_default().author_time = ts;
                }
            } else if let Some(rest) = line.strip_prefix("author-tz ") {
                cache.entry(oid.clone()).or_default().author_tz_offset_secs =
                    parse_git_tz_offset_secs(rest);
            } else if let Some(rest) = line.strip_prefix("summary ") {
                cache.entry(oid.clone()).or_default().summary = rest.trim().to_string();
            }
            continue;
        }

        let mut parts = line.split_whitespace();
        let Some(first) = parts.next() else {
            continue;
        };
        if first.len() == 40 && first.bytes().all(|b| b.is_ascii_hexdigit()) {
            let _orig_line = parts.next();
            if let Some(final_line) = parts.next().and_then(|s| s.parse::<u32>().ok()) {
                current_oid = Some(first.to_string());
                current_line = final_line;
            }
        }
    }

    out.sort_by_key(|item| item.line_number);
    out
}

/// Parses `git log -L <start>,<end>:<path> --date=short --format=%x1e%H%x1f%h%x1f%an%x1f%ar%x1f%ad%x1f%s%x1f` output.
pub fn parse_git_selection_history(raw: &str) -> Vec<GitSelectionHistoryEntry> {
    let mut out = Vec::new();
    for rec in raw.split('\x1e') {
        let trimmed = rec.trim_start_matches(['\r', '\n']);
        if trimmed.is_empty() {
            continue;
        }
        let mut fields = trimmed.splitn(7, '\x1f');
        let Some(oid) = fields.next().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let short_hash = fields.next().unwrap_or("").trim().to_string();
        let author_name = fields.next().unwrap_or("").trim().to_string();
        let relative_date = fields.next().unwrap_or("").trim().to_string();
        let date_iso = fields.next().unwrap_or("").trim().to_string();
        let subject = fields.next().unwrap_or("").trim().to_string();
        let diff_text = fields
            .next()
            .unwrap_or("")
            .trim_start_matches(['\r', '\n'])
            .trim_end_matches(['\r', '\n'])
            .to_string();
        out.push(GitSelectionHistoryEntry {
            oid: oid.to_string(),
            short_hash,
            author_name,
            relative_date,
            date_iso,
            subject,
            diff_text,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_porcelain_v2_status_with_branch_and_chinese_paths() {
        let raw = concat!(
            "# branch.oid 0123456789abcdef\0",
            "# branch.head main\0",
            "# branch.upstream origin/main\0",
            "# branch.ab +2 -1\0",
            "1 MM N... 100644 100644 100644 aaa bbb src/主程序.c\0",
            "2 R. N... 100644 100644 100644 aaa bbb R100 src/new name.c\0src/old name.c\0",
            "? notes/草稿.md\0",
        );
        let parsed = parse_git_status_porcelain_v2_z(raw.as_bytes());
        assert_eq!(parsed.head_branch, "main");
        assert_eq!(parsed.upstream.as_deref(), Some("origin/main"));
        assert_eq!(parsed.ahead, 2);
        assert_eq!(parsed.behind, 1);
        assert_eq!(parsed.entries.len(), 3);
        assert_eq!(parsed.entries[0].rel_path, "src/主程序.c");
        assert_eq!(
            parsed.entries[0].index_status,
            Some(GitChangeKind::Modified)
        );
        assert_eq!(
            parsed.entries[0].worktree_status,
            Some(GitChangeKind::Modified)
        );
        assert_eq!(parsed.entries[1].rel_path, "src/new name.c");
        assert_eq!(
            parsed.entries[1].orig_path.as_deref(),
            Some("src/old name.c")
        );
        assert!(parsed.entries[2].is_untracked());
    }

    #[test]
    fn parses_worktrees_branches_and_commits() {
        let wt_raw = "worktree E:/repo\nHEAD 1111111222\nbranch refs/heads/main\n\nworktree E:/repo-wt\nHEAD 3333333444\nbranch refs/heads/feat\nlocked\n";
        let wts = parse_git_worktree_list_porcelain(wt_raw, Path::new(r"E:\repo-wt"));
        assert_eq!(wts.len(), 2);
        assert!(wts[0].is_main);
        assert!(!wts[0].is_current);
        assert!(wts[1].is_current);
        assert!(wts[1].locked);
        assert_eq!(wts[1].branch.as_deref(), Some("feat"));

        let br_raw = "*\tmain\trefs/heads/main\torigin/main\t[ahead 2, behind 1]\t3 hours ago\tInitial commit\n \tdev\trefs/heads/dev\t\t\t1 day ago\tWork in progress\n";
        let brs = parse_git_branches(br_raw);
        assert_eq!(brs.len(), 2);
        assert!(brs[0].is_current);
        assert_eq!(brs[0].ahead, 2);
        assert_eq!(brs[0].behind, 1);
        assert_eq!(brs[1].name, "dev");

        let log_raw = "abc1234\x1fabc123456789\x1fdef5678\x1fAlice\x1falice@dev\x1f2 hours ago\x1f2026-12-10 10:00\x1f1765332000\x1ffeat: add history\x1fHEAD -> main, tag: v0.1\x1e";
        let logs = parse_git_log_records(log_raw);
        assert_eq!(logs.len(), 1);
        assert_eq!(logs[0].short_hash, "abc1234");
        assert_eq!(logs[0].parents, vec!["def5678"]);
        assert_eq!(logs[0].parsed_refs.len(), 2);
        assert_eq!(logs[0].parsed_refs[0].kind, GitRefKind::Head);
        assert_eq!(logs[0].parsed_refs[1].kind, GitRefKind::Tag);
    }

    #[test]
    fn commit_graph_handles_branch_and_merge_lanes() {
        let mut g = GitGraph::new();
        // Merge commit M has parents A and B; A has parent R; B has parent R; R has no parent.
        let r_m = g.push("M", &["A", "B"]);
        let r_a = g.push("A", &["R"]);
        let r_b = g.push("B", &["R"]);
        let r_r = g.push("R", &[] as &[&str]);

        assert_eq!(r_m.lane, 0);
        assert_eq!(r_m.down.len(), 2);
        assert_eq!(r_a.lane, 0);
        assert_eq!(r_b.lane, 1);
        assert_eq!(r_r.lane, 0);
        assert!(r_r.up.iter().any(|s| s.from == 1 && s.to == 0));
    }

    #[test]
    fn commit_rows_build_grouped_flat_file_list() {
        let entries = vec![
            GitFileEntry {
                rel_path: "apps/pinara/src/a.rs".into(),
                orig_path: None,
                index_status: Some(GitChangeKind::Modified),
                worktree_status: None,
                staged_stat: Some(GitLineStat {
                    added: 5,
                    removed: 2,
                    binary: false,
                }),
                unstaged_stat: None,
                whole_stat: Some(GitLineStat {
                    added: 5,
                    removed: 2,
                    binary: false,
                }),
            },
            GitFileEntry {
                rel_path: "notes/todo.md".into(),
                orig_path: None,
                index_status: None,
                worktree_status: Some(GitChangeKind::Untracked),
                staged_stat: None,
                unstaged_stat: None,
                whole_stat: Some(GitLineStat {
                    added: 3,
                    removed: 0,
                    binary: false,
                }),
            },
        ];

        let rows = build_commit_rows(&entries, false, GitCommitSort::Path, &HashSet::new());
        // Expect flat rows directly under groups: Group(Changes), File(0), Group(Untracked), File(1)
        assert_eq!(rows.len(), 4);
        assert!(matches!(
            &rows[0],
            GitCommitTreeRow::Group {
                group: GitCommitGroup::Changes,
                ..
            }
        ));
        assert_eq!(
            rows[1],
            GitCommitTreeRow::File {
                group: GitCommitGroup::Changes,
                entry_index: 0,
            }
        );
        assert!(matches!(
            &rows[2],
            GitCommitTreeRow::Group {
                group: GitCommitGroup::Untracked,
                ..
            }
        ));
        assert_eq!(
            rows[3],
            GitCommitTreeRow::File {
                group: GitCommitGroup::Untracked,
                entry_index: 1,
            }
        );
    }

    #[test]
    fn commit_message_lint_checks_subject_and_blank_line() {
        assert_eq!(commit_message_hint("feat: short subject"), None);
        assert_eq!(
            commit_message_hint("feat: subject\nbody without blank line"),
            Some("首行后应空一行".to_string())
        );
        let long = "a".repeat(75);
        assert_eq!(commit_message_hint(&long), Some("首行 75/72".to_string()));
    }

    #[test]
    fn parses_numstat_and_stashes() {
        let numstat = b"12\t3\tsrc/main.c\0-\t-\tbin/fw.elf\0";
        let stats = parse_git_numstat_z(numstat);
        assert_eq!(stats["src/main.c"].added, 12);
        assert_eq!(stats["src/main.c"].removed, 3);
        assert!(stats["bin/fw.elf"].binary);

        let stashes = parse_git_stash_list(
            "abc123\x1fWIP on main: 0123 fix\x1f5 minutes ago\x1f1765332000\x1e",
        );
        assert_eq!(stashes.len(), 1);
        assert_eq!(stashes[0].branch.as_deref(), Some("main"));
        assert_eq!(stashes[0].display_title(), "0123 fix");
    }

    #[test]
    fn parses_git_blame_porcelain_and_selection_history() {
        let blame_raw = concat!(
            "1111111111111111111111111111111111111111 1 1 2\n",
            "author Alice\n",
            "author-time 1765332000\n",
            "author-tz +0800\n",
            "summary feat: init main\n",
            "filename src/main.c\n",
            "\tint main(void) {\n",
            "1111111111111111111111111111111111111111 2 2\n",
            "\t    return 0;\n",
            "0000000000000000000000000000000000000000 3 3 1\n",
            "author Not Committed Yet\n",
            "author-time 1765332500\n",
            "author-tz +0800\n",
            "summary Version of src/main.c from index\n",
            "\t}\n"
        );
        let lines = parse_git_blame_porcelain(blame_raw);
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0].line_number, 1);
        assert_eq!(lines[0].short_hash, "1111111");
        assert_eq!(lines[0].author, "Alice");
        assert_eq!(lines[0].summary, "feat: init main");
        assert_eq!(lines[0].date_short, "2025-12-10");
        // Second line reuses cached commit metadata!
        assert_eq!(lines[1].line_number, 2);
        assert_eq!(lines[1].author, "Alice");
        assert_eq!(lines[1].summary, "feat: init main");
        // Third line is uncommitted!
        assert!(lines[2].is_uncommitted);
        assert_eq!(lines[2].short_hash, "未提交");

        let history_raw = "\x1eaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\x1faaaaaaa\x1fBob\x1f2 hours ago\x1f2026-12-10\x1ffix: clock init\x1f\ndiff --git a/main.c b/main.c\n@@ -1,2 +1,2 @@\n-old\n+new\n";
        let hist = parse_git_selection_history(history_raw);
        assert_eq!(hist.len(), 1);
        assert_eq!(hist[0].short_hash, "aaaaaaa");
        assert_eq!(hist[0].author_name, "Bob");
        assert_eq!(hist[0].subject, "fix: clock init");
        assert!(hist[0].diff_text.contains("+new"));
    }
}
