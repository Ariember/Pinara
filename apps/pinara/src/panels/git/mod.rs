//! Git UI module:
//! - Sidebar Commit View (`sidebar.rs`): header + context/sync row, in-progress operation banner,
//!   changelist/staging flat change list (filename + path) with `+N −M` line counts and hover actions,
//!   collapsible History (with compact vector commit graph), Worktrees, and Stashes drawers,
//!   bottom Commit Compose Card, and unpushed Last Commit Undo Bar.
//! - Branch Picker Popover (`picker.rs`): embedded search, quick sync/create actions, grouped `/`
//!   branch/tag tree with row `⋯` menus.
//! - 3-Pane Git Log View (`log.rs`): docked in bottom panel or moved to editor area, with
//!   3-segment unified header, collapsible branches tree, vector commit graph + configurable
//!   columns, and commit details + changed files with proportional diff bars.
//! - Auxiliary Modal Dialogs (`dialogs.rs`): new/rename branch, worktree, tag, clone, stash,
//!   remote, path filter, and safety confirmations.

mod actions;
mod ai_commit;
mod dialogs;
mod graph;
mod log;
mod picker;
mod sidebar;

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use gpui_kit::component::{
    ActiveTheme as _, h_flex,
    input::{InputEvent, InputState, TextareaState},
};
use gpui_kit::{
    AnyElement, AppContext as _, Context, Entity, FontWeight, Hsla, InteractiveElement as _,
    IntoElement, ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Task, Window, div, px,
};
use pinara_core::{
    GitChangeKind, GitCommitDetail, GitCommitFileChange, GitCommitGroup, GitCommitInfo,
    GitCommitSort, GitGraphRow, GitLogQuery, GitOperationKind, GitRepoSnapshot, tr,
};
use pinara_engine::process::CancelToken;

use crate::app::PinaraWorkbench;
use crate::icons::PinaraIcon;

pub use dialogs::render_git_modal_dialog;
pub use log::render_git_log_view;
pub use picker::render_git_branch_picker_popover;
pub use sidebar::render_git_sidebar_view;

pub struct GitFileComparison {
    pub path: String,
    pub staged: bool,
    pub from_index: bool,
    pub revisions: Option<(String, String)>,
    pub left: crate::editor::EditorAdapter,
    pub right: crate::editor::EditorAdapter,
}

/// Modal dialogs & confirmations for Git workflows.
#[derive(Debug, Clone)]
pub enum GitModalDialog {
    NewBranch {
        base: Option<String>,
    },
    RenameBranch {
        old_name: String,
    },
    NewWorktree {
        branch: Option<String>,
    },
    NewTag {
        target_oid: Option<String>,
    },
    CloneRepo,
    StashPush {
        paths: Option<Vec<String>>,
    },
    AddRemote,
    LogPathFilter,
    ConfirmDeleteBranch {
        branch: String,
        force: bool,
    },
    ConfirmHardReset {
        oid: String,
        short_hash: String,
        branch: String,
    },
    ConfirmAbortOperation {
        operation: GitOperationKind,
    },
    ConfirmDiscardPaths {
        title: String,
        detail: String,
        items: Vec<(String, bool)>,
    },
    ConfirmDropStash {
        index: usize,
        oid: String,
        title: String,
    },
    ConfirmDropAllStashes {
        oids: Vec<String>,
    },
    ConfirmUndoCommit {
        subject: String,
    },
}

/// State for the 3-Pane Git Log view (shared whether docked in bottom panel or open in editor area).
pub struct GitLogViewState {
    pub open_in_editor: bool,
    pub branches_visible: bool,
    pub details_visible: bool,
    pub show_author_col: bool,
    pub show_date_col: bool,
    pub show_hash_col: bool,

    pub search_input: Entity<InputState>,
    pub branch_search_input: Entity<InputState>,

    pub query: GitLogQuery,
    pub commits: Vec<GitCommitInfo>,
    pub graph: Vec<GitGraphRow>,
    pub graph_builder: pinara_core::GitGraph,
    pub has_more: bool,
    pub loading: bool,
    pub error: Option<String>,
    pub log_epoch: u64,
    pub log_cancel: Option<CancelToken>,
    pub log_task: Task<()>,

    pub selected_oid: Option<String>,
    pub nav_back_stack: Vec<String>,
    pub expanded_message_oid: Option<String>,
    pub detail: Option<GitCommitDetail>,
    pub detail_loading: bool,
    pub detail_error: Option<String>,
    pub detail_epoch: u64,
    pub detail_cancel: Option<CancelToken>,
    pub detail_task: Task<()>,

    pub collapsed_branch_groups: HashSet<&'static str>,
    pub collapsed_branch_folders: HashSet<String>,
}

impl GitLogViewState {
    pub fn new(
        window: &mut Window,
        cx: &mut Context<PinaraWorkbench>,
    ) -> (Self, Vec<Subscription>) {
        let search_input =
            cx.new(|cx| crate::language::input(window, cx, || tr!("git.log.search_placeholder")));
        let branch_search_input = cx.new(|cx| {
            crate::language::input(window, cx, || tr!("git.log.branch_search_placeholder"))
        });

        let sub_search =
            cx.subscribe_in(
                &search_input,
                window,
                |wb, entity, event, window, cx| match event {
                    InputEvent::PressEnter { .. } => {
                        wb.git_panel.log.query.search = entity.read(cx).value().to_string();
                        wb.git_panel.log.query.skip = 0;
                        wb.reload_git_log(false, window, cx);
                    }
                    InputEvent::Change => {
                        let val = entity.read(cx).value().to_string();
                        if val.trim().is_empty() && !wb.git_panel.log.query.search.is_empty() {
                            wb.git_panel.log.query.search.clear();
                            wb.git_panel.log.query.skip = 0;
                            wb.reload_git_log(false, window, cx);
                        }
                    }
                    _ => {}
                },
            );
        let sub_br_search =
            cx.subscribe_in(&branch_search_input, window, |_wb, _, event, _, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            });

        let mut collapsed_branch_groups = HashSet::new();
        collapsed_branch_groups.insert("remote");
        collapsed_branch_groups.insert("tags");

        (
            Self {
                open_in_editor: false,
                branches_visible: true,
                details_visible: true,
                show_author_col: true,
                show_date_col: true,
                show_hash_col: false,
                search_input,
                branch_search_input,
                query: GitLogQuery::default(),
                commits: Vec::new(),
                graph: Vec::new(),
                graph_builder: pinara_core::GitGraph::new(),
                has_more: false,
                loading: false,
                error: None,
                log_epoch: 0,
                log_cancel: None,
                log_task: Task::ready(()),
                selected_oid: None,
                nav_back_stack: Vec::new(),
                expanded_message_oid: None,
                detail: None,
                detail_loading: false,
                detail_error: None,
                detail_epoch: 0,
                detail_cancel: None,
                detail_task: Task::ready(()),
                collapsed_branch_groups,
                collapsed_branch_folders: HashSet::new(),
            },
            vec![sub_search, sub_br_search],
        )
    }

    pub fn cancel_tasks(&mut self) {
        if let Some(c) = self.log_cancel.take() {
            c.cancel();
        }
        if let Some(c) = self.detail_cancel.take() {
            c.cancel();
        }
        self.log_epoch = self.log_epoch.saturating_add(1);
        self.detail_epoch = self.detail_epoch.saturating_add(1);
        self.log_task = Task::ready(());
        self.detail_task = Task::ready(());
        self.loading = false;
        self.detail_loading = false;
    }

    pub fn clear_for_workspace(&mut self) {
        self.cancel_tasks();
        self.commits.clear();
        self.graph.clear();
        self.graph_builder = pinara_core::GitGraph::new();
        self.selected_oid = None;
        self.nav_back_stack.clear();
        self.detail = None;
        self.error = None;
        self.detail_error = None;
        self.has_more = false;
        self.open_in_editor = false;
    }

    pub fn selected_commit(&self) -> Option<&GitCommitInfo> {
        let oid = self.selected_oid.as_deref()?;
        self.commits.iter().find(|c| c.full_hash == oid)
    }
}

/// Complete state owned by `PinaraWorkbench` for the Git experience.
pub struct GitPanelState {
    pub snapshot: Option<GitRepoSnapshot>,
    pub file_statuses: Rc<HashMap<String, GitChangeKind>>,
    pub dirty_dirs: Rc<HashSet<String>>,

    // Commit compose card
    pub commit_input: Entity<TextareaState>,
    ai_cancel: Option<CancelToken>,
    ai_task: Task<()>,
    pub amend: bool,
    pub sign_off: bool,
    pub no_verify: bool,
    pub pre_amend_draft: Option<String>,
    pub recent_messages: Vec<String>,

    // Changelist checkboxes (tracked checked by default, untracked unchecked)
    pub checked_paths: HashSet<String>,
    pub known_paths: HashSet<String>,

    // Sidebar view options & group folds
    pub sort: GitCommitSort,
    pub collapsed_groups: HashSet<GitCommitGroup>,

    // Collapsible bottom drawers (Worktrees / Stashes)
    pub worktrees_expanded: bool,
    pub stashes_expanded: bool,
    pub peeked_stash_index: Option<usize>,
    pub peeked_stash_files: Vec<GitCommitFileChange>,
    pub peeked_stash_loading: bool,

    // Branch picker popover state
    pub branch_picker_search: Entity<InputState>,
    pub picker_collapsed_groups: HashSet<&'static str>,
    pub picker_collapsed_folders: HashSet<String>,

    // Auxiliary modal dialog + inputs
    pub modal: Option<GitModalDialog>,
    pub modal_epoch: pinara_core::WorkspaceEpoch,
    pub workspace_cancel: CancelToken,
    pub comparison: Option<GitFileComparison>,
    pub comparison_task: Task<()>,
    pub comparison_cancel: Option<CancelToken>,
    pub comparison_epoch: u64,
    pub modal_input_primary: Entity<InputState>,
    pub modal_input_secondary: Entity<InputState>,

    // 3-Pane Git Log
    pub log: GitLogViewState,

    // Background task lifecycle
    pub loading: bool,
    pub refresh_pending: bool,
    pub busy_label: Option<String>,
    pub error: Option<String>,
    pub epoch: u64,
    pub cancel: Option<CancelToken>,
    pub task: Task<()>,
    pub aux_task: Task<()>,
    pub last_selected_file: Option<String>,
}

impl GitPanelState {
    pub fn new(
        window: &mut Window,
        cx: &mut Context<PinaraWorkbench>,
    ) -> (Self, Vec<Subscription>) {
        let commit_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 6)
                .placeholder(tr!("git.panel.commit_msg_placeholder"))
        });
        let branch_picker_search = cx
            .new(|cx| crate::language::input(window, cx, || tr!("git.picker.search_placeholder")));
        let modal_input_primary = cx.new(|cx| InputState::new(window, cx));
        let modal_input_secondary = cx.new(|cx| InputState::new(window, cx));

        let sub_commit =
            cx.subscribe_in(
                &commit_input,
                window,
                |wb, _, event, window, cx| match event {
                    InputEvent::PressEnter {
                        secondary: true, ..
                    } => {
                        wb.git_commit_from_sidebar(false, false, window, cx);
                    }
                    InputEvent::Change => {
                        wb.git_panel.cancel_ai();
                        cx.notify();
                    }
                    _ => {}
                },
            );
        let sub_picker = cx.subscribe_in(
            &branch_picker_search,
            window,
            |_wb, _, event, _window, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            },
        );
        let sub_modal_primary =
            cx.subscribe_in(&modal_input_primary, window, |wb, _, event, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    wb.git_submit_modal_dialog(window, cx);
                }
            });
        let sub_modal_secondary = cx.subscribe_in(
            &modal_input_secondary,
            window,
            |wb, _, event, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    wb.git_submit_modal_dialog(window, cx);
                }
            },
        );

        let (log, log_subs) = GitLogViewState::new(window, cx);

        let mut picker_collapsed_groups = HashSet::new();
        picker_collapsed_groups.insert("remote");
        picker_collapsed_groups.insert("tags");

        let mut subs = vec![
            sub_commit,
            sub_picker,
            sub_modal_primary,
            sub_modal_secondary,
        ];
        subs.extend(log_subs);

        (
            Self {
                snapshot: None,
                file_statuses: Rc::new(HashMap::new()),
                dirty_dirs: Rc::new(HashSet::new()),
                commit_input,
                ai_cancel: None,
                ai_task: Task::ready(()),
                amend: false,
                sign_off: false,
                no_verify: false,
                pre_amend_draft: None,
                recent_messages: Vec::new(),
                checked_paths: HashSet::new(),
                known_paths: HashSet::new(),
                sort: GitCommitSort::Path,
                collapsed_groups: HashSet::new(),
                worktrees_expanded: false,
                stashes_expanded: false,
                peeked_stash_index: None,
                peeked_stash_files: Vec::new(),
                peeked_stash_loading: false,
                branch_picker_search,
                picker_collapsed_groups,
                picker_collapsed_folders: HashSet::new(),
                modal: None,
                modal_epoch: pinara_core::WorkspaceEpoch(0),
                workspace_cancel: CancelToken::new(),
                comparison: None,
                comparison_task: Task::ready(()),
                comparison_cancel: None,
                comparison_epoch: 0,
                modal_input_primary,
                modal_input_secondary,
                log,
                loading: false,
                refresh_pending: false,
                busy_label: None,
                error: None,
                epoch: 0,
                cancel: None,
                task: Task::ready(()),
                aux_task: Task::ready(()),
                last_selected_file: None,
            },
            subs,
        )
    }

    pub fn reset_for_workspace(&mut self, window: &mut Window, cx: &mut Context<PinaraWorkbench>) {
        self.cancel();
        self.refresh_pending = false;
        self.workspace_cancel.cancel();
        self.cancel_ai();
        self.workspace_cancel = CancelToken::new();
        self.aux_task = Task::ready(());
        self.cancel_comparison();
        self.apply_snapshot(None);
        self.error = None;
        self.modal = None;
        self.amend = false;
        self.no_verify = false;
        self.sign_off = false;
        self.pre_amend_draft = None;
        self.recent_messages.clear();
        self.log.query = GitLogQuery::default();
        self.log.expanded_message_oid = None;
        self.log.collapsed_branch_folders.clear();
        self.picker_collapsed_folders.clear();
        self.last_selected_file = None;
        self.peeked_stash_loading = false;
        self.commit_input.update(cx, |input, cx| {
            input.set_placeholder(tr!("git.panel.commit_msg_placeholder"), window, cx);
            input.set_value("", window, cx);
        });
        for input in [
            &self.modal_input_primary,
            &self.modal_input_secondary,
            &self.branch_picker_search,
            &self.log.search_input,
            &self.log.branch_search_input,
        ] {
            input.update(cx, |input, cx| input.set_value("", window, cx));
        }
    }

    pub fn cancel(&mut self) {
        if let Some(c) = self.cancel.take() {
            c.cancel();
        }
        self.epoch = self.epoch.saturating_add(1);
        self.task = Task::ready(());
        self.loading = false;
        self.busy_label = None;
    }

    pub fn cancel_comparison(&mut self) {
        if let Some(cancel) = self.comparison_cancel.take() {
            cancel.cancel();
        }
        self.comparison_epoch = self.comparison_epoch.saturating_add(1);
        self.comparison_task = Task::ready(());
        self.comparison = None;
    }

    pub fn begin_comparison(&mut self) -> (u64, CancelToken) {
        self.cancel_comparison();
        let cancel = CancelToken::new();
        self.comparison_cancel = Some(cancel.clone());
        (self.comparison_epoch, cancel)
    }

    pub fn apply_snapshot(&mut self, snapshot: Option<GitRepoSnapshot>) {
        if let Some(ref snap) = snapshot {
            let (files, dirs) = snap.build_tree_decorations();
            self.file_statuses = Rc::new(files);
            self.dirty_dirs = Rc::new(dirs);

            // Sync Changelist checkboxes: newly appearing tracked files default to checked;
            // newly appearing untracked files default to unchecked; disappeared files are pruned.
            let current_set: HashSet<String> =
                snap.entries.iter().map(|e| e.rel_path.clone()).collect();
            self.checked_paths.retain(|p| current_set.contains(p));
            self.known_paths.retain(|p| current_set.contains(p));
            for entry in &snap.entries {
                if self.known_paths.insert(entry.rel_path.clone())
                    && !entry.is_untracked()
                    && !entry.is_conflicted()
                {
                    self.checked_paths.insert(entry.rel_path.clone());
                }
            }
            if snap.stashes.is_empty() {
                self.peeked_stash_index = None;
                self.peeked_stash_files.clear();
            } else if let Some(idx) = self.peeked_stash_index
                && idx >= snap.stashes.len()
            {
                self.peeked_stash_index = None;
                self.peeked_stash_files.clear();
            }
        } else {
            self.file_statuses = Rc::new(HashMap::new());
            self.dirty_dirs = Rc::new(HashSet::new());
            self.checked_paths.clear();
            self.known_paths.clear();
            self.peeked_stash_index = None;
            self.peeked_stash_files.clear();
            self.log.clear_for_workspace();
        }
        self.snapshot = snapshot;
    }

    pub fn checked_member_state(&self, snap: &GitRepoSnapshot, members: &[usize]) -> (bool, bool) {
        let mut checked = 0usize;
        for &idx in members {
            if let Some(e) = snap.entries.get(idx)
                && self.checked_paths.contains(&e.rel_path)
            {
                checked += 1;
            }
        }
        if checked == 0 {
            (false, false)
        } else if checked == members.len() {
            (true, false)
        } else {
            (false, true) // indeterminate
        }
    }

    pub fn selected_commit_paths(&self, snap: &GitRepoSnapshot) -> Vec<String> {
        snap.entries
            .iter()
            .filter(|e| !e.is_conflicted() && self.checked_paths.contains(&e.rel_path))
            .map(|e| e.rel_path.clone())
            .collect()
    }

    /// Returns blocking reason (matching Winc `CommitState::blocker`) when commit cannot run.
    pub fn commit_blocker(
        &self,
        snap: &GitRepoSnapshot,
        staging_area: bool,
        message: &str,
    ) -> Option<&'static str> {
        let rebasing = matches!(snap.operation, Some(GitOperationKind::Rebase { .. }));
        if snap.conflicted_count() > 0 {
            return Some(tr!("git.panel.blocker_conflicts"));
        }
        if staging_area {
            let has_staged = !snap.staged_entries().is_empty();
            let has_any = snap.total_change_count() > 0;
            if !has_staged && !has_any && !self.amend && snap.operation.is_none() {
                return Some(tr!("git.panel.no_changes"));
            }
        } else {
            let checked = self.selected_commit_paths(snap).len();
            if checked == 0 && !self.amend && !rebasing {
                return Some(tr!("git.panel.blocker_no_checked"));
            }
        }
        if message.trim().is_empty() && !rebasing {
            return Some(tr!("git.panel.blocker_no_message"));
        }
        None
    }
}

impl Drop for GitPanelState {
    fn drop(&mut self) {
        self.cancel_ai();
        if let Some(cancel) = &self.comparison_cancel {
            cancel.cancel();
        }
    }
}

pub fn git_status_color(kind: GitChangeKind, cx: &Context<PinaraWorkbench>) -> Hsla {
    let theme = cx.theme();
    match kind {
        GitChangeKind::Added | GitChangeKind::Untracked => theme.success,
        GitChangeKind::Modified | GitChangeKind::Renamed | GitChangeKind::Copied => theme.warning,
        GitChangeKind::Deleted | GitChangeKind::Conflicted => theme.danger,
    }
}

/// Shared tracking counter pills (`↓N` in info/blue, `↑M` in success/green; behind precedes ahead).
pub fn render_tracking_counts(
    behind: u32,
    ahead: u32,
    cx: &Context<PinaraWorkbench>,
) -> Option<AnyElement> {
    if behind == 0 && ahead == 0 {
        return None;
    }
    let info_fg = cx.theme().info;
    let success_fg = cx.theme().success;
    let mut row = h_flex().gap(px(4.)).items_center().flex_shrink_0();
    if behind > 0 {
        row = row.child(
            div()
                .text_size(px(11.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(info_fg)
                .child(format!("↓{behind}")),
        );
    }
    if ahead > 0 {
        row = row.child(
            div()
                .text_size(px(11.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(success_fg)
                .child(format!("↑{ahead}")),
        );
    }
    Some(row.into_any_element())
}

#[derive(Clone, Copy)]
enum BranchTreeView {
    Log,
    Picker,
}

impl BranchTreeView {
    fn render_group(
        self,
        id: &'static str,
        title: &'static str,
        count: usize,
        open: bool,
        key: &'static str,
        cx: &mut Context<PinaraWorkbench>,
    ) -> AnyElement {
        let muted_fg = cx.theme().muted_foreground;
        let accent_bg = cx.theme().sidebar_accent;
        let row = h_flex().id(id).w_full().h(px(24.));
        let row = match self {
            Self::Log => row.px_1().mt_1(),
            Self::Picker => row.px_1p5(),
        };
        row.rounded(px(5.))
            .gap_1()
            .items_center()
            .cursor_pointer()
            .hover(move |s| s.bg(accent_bg.opacity(0.7)))
            .on_click(cx.listener(move |this, _, _, cx| {
                let groups = match self {
                    Self::Log => &mut this.git_panel.log.collapsed_branch_groups,
                    Self::Picker => &mut this.git_panel.picker_collapsed_groups,
                };
                if !groups.remove(key) {
                    groups.insert(key);
                }
                cx.notify();
            }))
            .child(
                (if open {
                    PinaraIcon::ChevronDown
                } else {
                    PinaraIcon::ChevronRight
                })
                .sized(11.)
                .text_color(muted_fg),
            )
            .child(
                div()
                    .flex_1()
                    .text_size(px(11.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(muted_fg)
                    .child(title),
            )
            .child(render_count_pill(count, cx))
            .into_any_element()
    }

    fn render_folder(
        self,
        id: String,
        key: String,
        label: String,
        depth: usize,
        collapsed: bool,
        cx: &mut Context<PinaraWorkbench>,
    ) -> AnyElement {
        let muted_fg = cx.theme().muted_foreground;
        let accent_bg = cx.theme().sidebar_accent;
        let icon_size = match self {
            Self::Log => 12.5,
            Self::Picker => 13.,
        };
        h_flex()
            .id(SharedString::from(id))
            .w_full()
            .h(px(24.))
            .pl(px(14. + depth as f32 * 14.))
            .pr_1p5()
            .rounded(px(5.))
            .gap_1()
            .items_center()
            .cursor_pointer()
            .hover(move |s| s.bg(accent_bg))
            .on_click(cx.listener(move |this, _, _, cx| {
                let folders = match self {
                    Self::Log => &mut this.git_panel.log.collapsed_branch_folders,
                    Self::Picker => &mut this.git_panel.picker_collapsed_folders,
                };
                if !folders.remove(&key) {
                    folders.insert(key.clone());
                }
                cx.notify();
            }))
            .child(
                (if collapsed {
                    PinaraIcon::ChevronRight
                } else {
                    PinaraIcon::ChevronDown
                })
                .sized(11.)
                .text_color(muted_fg),
            )
            .child(
                (if collapsed {
                    PinaraIcon::Folder
                } else {
                    PinaraIcon::FolderOpen
                })
                .sized(icon_size)
                .text_color(muted_fg),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(12.))
                    .truncate()
                    .child(label),
            )
            .into_any_element()
    }
}

/// Shared count pill (`16px` high translucent pill badge aligned to the right end column).
pub fn render_count_pill(count: usize, cx: &Context<PinaraWorkbench>) -> AnyElement {
    let (pill_bg, pill_border, pill_fg) =
        crate::ui::resolve_tag_colors(crate::ui::TagTone::Secondary, cx.theme());
    div()
        .h(px(16.))
        .min_w(px(17.))
        .px(px(6.))
        .rounded_full()
        .bg(pill_bg)
        .border_1()
        .border_color(pill_border)
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .text_size(px(10.5))
        .font_weight(FontWeight::MEDIUM)
        .text_color(pill_fg)
        .child(count.to_string())
        .into_any_element()
}

/// Shared `+N −M` line count indicator (`STAT_INK = 0.72` subtle green/red).
pub fn render_line_stats(
    added: usize,
    removed: usize,
    cx: &Context<PinaraWorkbench>,
) -> Option<AnyElement> {
    if added == 0 && removed == 0 {
        return None;
    }
    let add_fg = cx.theme().success.opacity(0.75);
    let del_fg = cx.theme().danger.opacity(0.75);
    let mut row = h_flex().gap(px(4.)).items_center().flex_shrink_0();
    if added > 0 {
        row = row.child(
            div()
                .text_size(px(10.5))
                .text_color(add_fg)
                .child(format!("+{added}")),
        );
    }
    if removed > 0 {
        row = row.child(
            div()
                .text_size(px(10.5))
                .text_color(del_fg)
                .child(format!("−{removed}")),
        );
    }
    Some(row.into_any_element())
}
