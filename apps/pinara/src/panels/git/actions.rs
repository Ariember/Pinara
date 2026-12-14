//! Workbench controller actions backing the Git Sidebar, Branch Picker,
//! 3-Pane Git Log, and auxiliary modal dialogs.
//!
//! All Git subprocess calls run off the UI thread on `self.runtime`, protected by `CancelToken`,
//! timeouts, Windows Job Objects, and epoch stale-result guards.

use std::path::{Path, PathBuf};

use gpui_kit::{Context, Window};
use pinara_core::{GitCommitGroup, GitLogQuery, GitOperationKind, GitSyncState, PinaraError, tr};
use pinara_engine::git::{
    GitCommitOptions, GitPullMode, GitResetMode, git_append_ignore_pattern, git_cherry_pick,
    git_clone_repo, git_commit_ex, git_create_branch_from, git_create_tag, git_delete_branch,
    git_delete_tag, git_discard_paths, git_fetch, git_head_commit_message, git_init_repo,
    git_load_commit_detail, git_log_commits, git_merge_branch, git_operation_abort,
    git_operation_continue, git_operation_skip, git_publish_branch, git_pull_with_mode, git_push,
    git_rebase_onto, git_remote_add, git_remote_remove, git_rename_branch, git_reset_to,
    git_revert_commit, git_show_commit_file_pair, git_stage_paths, git_stash_apply,
    git_stash_clear, git_stash_drop, git_stash_push, git_stash_show_files, git_sync_pull_and_push,
    git_undo_last_commit, git_unstage_paths, git_worktree_add, git_worktree_prune,
    git_worktree_remove,
};
use pinara_engine::process::CancelToken;

use crate::app::PinaraWorkbench;
use crate::editor::EditorAdapter;
use crate::panels::build_output::ResultsTab;
use crate::panels::git::GitModalDialog;

fn consume_log_boundary(
    expected: Option<&str>,
    commits: &mut Vec<pinara_core::GitCommitInfo>,
) -> bool {
    let Some(expected) = expected else {
        return true;
    };
    if commits.first().map(|commit| commit.full_hash.as_str()) != Some(expected) {
        return false;
    }
    commits.remove(0);
    true
}

impl PinaraWorkbench {
    pub(crate) fn git_set_paths_checked(
        &mut self,
        paths: &[String],
        checked: bool,
        cx: &mut Context<Self>,
    ) {
        if checked {
            for p in paths {
                self.git_panel.checked_paths.insert(p.clone());
            }
        } else {
            for p in paths {
                self.git_panel.checked_paths.remove(p);
            }
        }
        cx.notify();
    }

    pub(crate) fn git_check_all(&mut self, checked: bool, cx: &mut Context<Self>) {
        if let Some(snap) = self.git_panel.snapshot.as_ref() {
            if checked {
                for e in &snap.entries {
                    if !e.is_conflicted() {
                        self.git_panel.checked_paths.insert(e.rel_path.clone());
                    }
                }
            } else {
                self.git_panel.checked_paths.clear();
            }
            cx.notify();
        }
    }

    pub(crate) fn git_collapse_or_expand_all(&mut self, collapse: bool, cx: &mut Context<Self>) {
        if collapse {
            for g in [
                GitCommitGroup::Conflicts,
                GitCommitGroup::Staged,
                GitCommitGroup::Changes,
                GitCommitGroup::Untracked,
            ] {
                self.git_panel.collapsed_groups.insert(g);
            }
        } else {
            self.git_panel.collapsed_groups.clear();
        }
        cx.notify();
    }

    pub(crate) fn git_init_workspace_repo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.workspace_root_path().map(Path::to_path_buf) else {
            return;
        };
        let configured_git = self.settings_ui.config.git_path.clone();
        self.run_git_mutation_logged(
            "git init",
            tr!("git.panel.busy_init_repo").to_string(),
            tr!("git.panel.done_init_repo").to_string(),
            window,
            cx,
            move |cancel| async move { git_init_repo(root, configured_git, cancel).await },
        );
    }

    pub(crate) fn git_stage_paths_action(
        &mut self,
        rel_paths: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repo_root) = self
            .git_panel
            .snapshot
            .as_ref()
            .map(|s| s.repo_root.clone())
        else {
            return;
        };
        let count = rel_paths.len();
        let configured_git = self.settings_ui.config.git_path.clone();
        self.run_git_mutation_logged(
            format!("git add ({})", tr!("git.panel.file_count", count = count)),
            tr!("git.panel.busy_stage").to_string(),
            tr!("git.panel.done_stage_files", count = count),
            window,
            cx,
            move |cancel| async move {
                git_stage_paths(repo_root, rel_paths, configured_git, cancel)
                    .await
                    .map(|()| String::new())
            },
        );
    }

    pub(crate) fn git_unstage_paths_action(
        &mut self,
        rel_paths: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repo_root) = self
            .git_panel
            .snapshot
            .as_ref()
            .map(|s| s.repo_root.clone())
        else {
            return;
        };
        let count = rel_paths.len();
        let configured_git = self.settings_ui.config.git_path.clone();
        self.run_git_mutation_logged(
            format!(
                "git restore --staged ({})",
                tr!("git.panel.file_count", count = count)
            ),
            tr!("git.panel.busy_unstage").to_string(),
            tr!("git.panel.done_unstage_files", count = count),
            window,
            cx,
            move |cancel| async move {
                git_unstage_paths(repo_root, rel_paths, configured_git, cancel)
                    .await
                    .map(|()| String::new())
            },
        );
    }

    pub(crate) fn git_request_discard_paths(
        &mut self,
        title: String,
        items: Vec<(String, bool)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if items.is_empty() {
            return;
        }
        let all_untracked = items.iter().all(|(_, u)| *u);
        let detail = if all_untracked && items.len() > 1 {
            tr!(
                "git.dialogs.delete_all_untracked_detail",
                count = items.len()
            )
        } else if all_untracked {
            tr!("git.dialogs.delete_untracked_detail").to_string()
        } else {
            tr!("git.dialogs.discard_detail").to_string()
        };
        self.git_open_modal(
            GitModalDialog::ConfirmDiscardPaths {
                title,
                detail,
                items,
            },
            window,
            cx,
        );
    }

    pub(crate) fn git_request_delete_all_untracked(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(snap) = self.git_panel.snapshot.as_ref() else {
            return;
        };
        let items: Vec<(String, bool)> = snap
            .entries
            .iter()
            .filter(|e| e.is_untracked())
            .map(|e| (e.rel_path.clone(), true))
            .collect();
        if items.is_empty() {
            return;
        }
        self.git_request_discard_paths(
            tr!(
                "git.panel.confirm_delete_all_untracked",
                count = items.len()
            ),
            items,
            window,
            cx,
        );
    }

    pub(crate) fn git_request_discard_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(snap) = self.git_panel.snapshot.as_ref() else {
            return;
        };
        let items: Vec<(String, bool)> = snap
            .entries
            .iter()
            .filter(|e| !e.is_conflicted())
            .map(|e| (e.rel_path.clone(), e.is_untracked()))
            .collect();
        if items.is_empty() {
            return;
        }
        let title = if items.iter().all(|(_, u)| *u) {
            tr!(
                "git.panel.confirm_delete_all_untracked",
                count = items.len()
            )
        } else {
            tr!("git.dialogs.discard_all_title", count = items.len())
        };
        self.git_request_discard_paths(title, items, window, cx);
    }

    pub(crate) fn git_toggle_amend(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.git_panel.cancel_ai();
        let Some(repo_root) = self
            .git_panel
            .snapshot
            .as_ref()
            .map(|s| s.repo_root.clone())
        else {
            return;
        };
        if self.git_panel.amend {
            self.git_panel.amend = false;
            let draft = self.git_panel.pre_amend_draft.take().unwrap_or_default();
            let input = self.git_panel.commit_input.clone();
            input.update(cx, |i, cx| {
                i.set_placeholder(tr!("git.panel.commit_msg_placeholder"), window, cx);
                i.set_value(draft, window, cx);
            });
            cx.notify();
            return;
        }

        let current_draft = self.git_panel.commit_input.read(cx).value().to_string();
        self.git_panel.pre_amend_draft = Some(current_draft);
        self.git_panel.amend = true;
        let input = self.git_panel.commit_input.clone();
        input.update(cx, |i, cx| {
            i.set_placeholder(tr!("git.panel.amend_msg_placeholder"), window, cx);
        });
        cx.notify();

        let configured_git = self.settings_ui.config.git_path.clone();
        let cancel = self.git_panel.workspace_cancel.clone();
        let workspace_cancel = cancel.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.runtime.handle().spawn(async move {
            let res = git_head_commit_message(repo_root, configured_git, cancel).await;
            let _ = tx.send(res);
        });
        self.git_panel.aux_task = cx.spawn_in(window, async move |this, window| {
            let Ok(Ok(msg)) = rx.await else {
                return;
            };
            let _ = this.update_in(window, |this, window, cx| {
                if workspace_cancel.is_cancelled() {
                    return;
                }
                if this.git_panel.amend {
                    let input = this.git_panel.commit_input.clone();
                    input.update(cx, |i, cx| i.set_value(msg, window, cx));
                    cx.notify();
                }
            });
        });
    }

    pub(crate) fn git_commit_from_sidebar(
        &mut self,
        push_after: bool,
        sync_after: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.workspace_git_enabled() || self.git_panel.busy_label.is_some() {
            return;
        }
        let Some(snap) = self.git_panel.snapshot.as_ref() else {
            return;
        };
        if let Some(op) = snap.operation {
            self.git_operation_continue_action(op, window, cx);
            return;
        }
        let staging_area = self.settings_ui.config.git_staging_area;
        let message = self.git_panel.commit_input.read(cx).value().to_string();
        if let Some(blocker) = self.git_panel.commit_blocker(snap, staging_area, &message) {
            self.git_panel.error = Some(blocker.to_string());
            self.notices.warning(blocker.to_string());
            cx.notify();
            return;
        }

        let repo_root = snap.repo_root.clone();
        let amend = self.git_panel.amend;
        let sign_off = self.git_panel.sign_off;
        let no_verify = self.git_panel.no_verify;
        let has_upstream = snap.upstream.is_some();
        let branch_name = snap.head_branch.clone();
        let default_remote = snap
            .remotes
            .first()
            .map(|r| r.name.clone())
            .unwrap_or_else(|| "origin".to_string());

        let (selected_paths, stage_all_if_none_staged) = if staging_area {
            let has_staged = !snap.staged_entries().is_empty();
            (None, !has_staged)
        } else {
            (Some(self.git_panel.selected_commit_paths(snap)), false)
        };

        // Remember recent commit message (up to 10)
        self.git_panel.cancel_ai();
        let trimmed_msg = message.trim().to_string();
        if !trimmed_msg.is_empty() {
            self.git_panel.recent_messages.retain(|m| m != &trimmed_msg);
            self.git_panel
                .recent_messages
                .insert(0, trimmed_msg.clone());
            self.git_panel.recent_messages.truncate(10);
        }

        self.git_panel.amend = false;
        self.git_panel.no_verify = false;
        self.git_panel.pre_amend_draft = None;
        let commit_input = self.git_panel.commit_input.clone();
        commit_input.update(cx, |i, cx| {
            i.set_placeholder(tr!("git.panel.commit_msg_placeholder"), window, cx);
            i.set_value(String::new(), window, cx);
        });

        let configured_git = self.settings_ui.config.git_path.clone();
        let busy_label = if sync_after {
            tr!("git.panel.busy_commit_sync").to_string()
        } else if push_after {
            tr!("git.panel.busy_commit_push").to_string()
        } else if amend {
            tr!("git.panel.busy_amend").to_string()
        } else {
            tr!("git.panel.busy_commit").to_string()
        };
        let success_label = if sync_after {
            tr!("git.panel.done_commit_sync").to_string()
        } else if push_after {
            tr!("git.panel.done_commit_push").to_string()
        } else if amend {
            tr!("git.panel.done_amend").to_string()
        } else {
            tr!("git.panel.done_commit").to_string()
        };

        self.run_git_mutation_logged(
            if amend {
                "git commit --amend"
            } else {
                "git commit"
            },
            busy_label,
            success_label,
            window,
            cx,
            move |cancel| async move {
                let res = git_commit_ex(
                    repo_root.clone(),
                    GitCommitOptions {
                        message: trimmed_msg,
                        amend,
                        sign_off,
                        no_verify,
                        selected_paths,
                        stage_all_if_none_staged,
                    },
                    configured_git.clone(),
                    cancel.clone(),
                )
                .await?;
                if sync_after {
                    if has_upstream {
                        git_sync_pull_and_push(repo_root, configured_git, cancel).await?;
                    } else if !branch_name.is_empty() {
                        git_publish_branch(
                            repo_root,
                            default_remote,
                            branch_name,
                            configured_git,
                            cancel,
                        )
                        .await?;
                    }
                } else if push_after {
                    if has_upstream {
                        git_push(repo_root, configured_git, cancel).await?;
                    } else if !branch_name.is_empty() {
                        git_publish_branch(
                            repo_root,
                            default_remote,
                            branch_name,
                            configured_git,
                            cancel,
                        )
                        .await?;
                    }
                }
                Ok(res)
            },
        );
    }

    pub(crate) fn git_request_undo_last_commit(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(last) = self
            .git_panel
            .snapshot
            .as_ref()
            .and_then(|s| s.undoable_last_commit())
        else {
            return;
        };
        let subject = last.subject.clone();
        self.git_open_modal(GitModalDialog::ConfirmUndoCommit { subject }, window, cx);
    }

    pub(crate) fn git_fetch_repo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(repo_root) = self
            .git_panel
            .snapshot
            .as_ref()
            .map(|s| s.repo_root.clone())
        else {
            return;
        };
        let configured_git = self.settings_ui.config.git_path.clone();
        self.run_git_mutation_logged(
            "git fetch --prune",
            tr!("git.panel.busy_fetch").to_string(),
            tr!("git.panel.done_fetch").to_string(),
            window,
            cx,
            move |cancel| async move { git_fetch(repo_root, configured_git, cancel).await },
        );
    }

    pub(crate) fn git_pull_with_mode_action(
        &mut self,
        mode: GitPullMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repo_root) = self
            .git_panel
            .snapshot
            .as_ref()
            .map(|s| s.repo_root.clone())
        else {
            return;
        };
        let configured_git = self.settings_ui.config.git_path.clone();
        let cmd_lbl = match mode {
            GitPullMode::FfOnly => "git pull --ff-only",
            GitPullMode::Rebase => "git pull --rebase",
            GitPullMode::Merge => "git pull --no-rebase",
        };
        self.run_git_mutation_logged(
            cmd_lbl,
            tr!("git.panel.busy_pull").to_string(),
            tr!("git.panel.done_pull").to_string(),
            window,
            cx,
            move |cancel| async move {
                git_pull_with_mode(repo_root, mode, configured_git, cancel).await
            },
        );
    }

    pub(crate) fn git_push_or_publish_repo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(snap) = self.git_panel.snapshot.as_ref() else {
            return;
        };
        let repo_root = snap.repo_root.clone();
        let configured_git = self.settings_ui.config.git_path.clone();
        if snap.upstream.is_none() && !snap.detached && !snap.head_branch.is_empty() {
            let remote = snap
                .remotes
                .first()
                .map(|r| r.name.clone())
                .unwrap_or_else(|| "origin".to_string());
            let branch = snap.head_branch.clone();
            self.run_git_mutation_logged(
                format!("git push -u {remote} {branch}"),
                tr!("git.panel.busy_publish_branch").to_string(),
                tr!("git.panel.done_publish_branch", branch = branch.as_str()),
                window,
                cx,
                move |cancel| async move {
                    git_publish_branch(repo_root, remote, branch, configured_git, cancel).await
                },
            );
        } else {
            self.run_git_mutation_logged(
                "git push",
                tr!("git.panel.busy_push").to_string(),
                tr!("git.panel.done_push").to_string(),
                window,
                cx,
                move |cancel| async move { git_push(repo_root, configured_git, cancel).await },
            );
        }
    }

    /// Smart Sync control click handler:
    /// Publish -> `push -u`, Push -> `push`, Pull -> `pull`, Both -> `pull --rebase && push`, InSync -> `fetch --prune`.
    pub(crate) fn git_smart_sync_repo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(snap) = self.git_panel.snapshot.as_ref() else {
            return;
        };
        match snap.sync_state() {
            GitSyncState::Publish | GitSyncState::Push(_) => {
                self.git_push_or_publish_repo(window, cx);
            }
            GitSyncState::Pull(_) => {
                self.git_pull_repo(window, cx);
            }
            GitSyncState::Both { .. } => {
                let repo_root = snap.repo_root.clone();
                let configured_git = self.settings_ui.config.git_path.clone();
                self.run_git_mutation_logged(
                    "git pull --rebase && git push",
                    tr!("git.panel.busy_sync").to_string(),
                    tr!("git.panel.done_sync").to_string(),
                    window,
                    cx,
                    move |cancel| async move {
                        git_sync_pull_and_push(repo_root, configured_git, cancel).await
                    },
                );
            }
            GitSyncState::InSync => {
                self.git_fetch_repo(window, cx);
            }
            GitSyncState::NoRemote => {}
        }
    }

    pub(crate) fn git_create_branch_direct(
        &mut self,
        name: String,
        base: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repo_root) = self
            .git_panel
            .snapshot
            .as_ref()
            .map(|s| s.repo_root.clone())
        else {
            return;
        };
        let configured_git = self.settings_ui.config.git_path.clone();
        let label = name.clone();
        self.run_git_mutation_logged(
            format!("git switch -c {label}"),
            tr!("git.panel.busy_create_branch", branch = label.as_str()),
            tr!("git.panel.done_create_branch", branch = label.as_str()),
            window,
            cx,
            move |cancel| async move {
                git_create_branch_from(repo_root, name, base, configured_git, cancel)
                    .await
                    .map(|()| String::new())
            },
        );
    }

    pub(crate) fn git_merge_branch_action(
        &mut self,
        branch: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repo_root) = self
            .git_panel
            .snapshot
            .as_ref()
            .map(|s| s.repo_root.clone())
        else {
            return;
        };
        let configured_git = self.settings_ui.config.git_path.clone();
        let lbl = branch.clone();
        self.run_git_mutation_logged(
            format!("git merge {lbl}"),
            tr!("git.panel.busy_merge", branch = lbl.as_str()),
            tr!("git.panel.done_merge", branch = lbl.as_str()),
            window,
            cx,
            move |cancel| async move {
                git_merge_branch(repo_root, branch, configured_git, cancel).await
            },
        );
    }

    pub(crate) fn git_rebase_onto_action(
        &mut self,
        target: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repo_root) = self
            .git_panel
            .snapshot
            .as_ref()
            .map(|s| s.repo_root.clone())
        else {
            return;
        };
        let configured_git = self.settings_ui.config.git_path.clone();
        let lbl = target.clone();
        self.run_git_mutation_logged(
            format!("git rebase {lbl}"),
            tr!("git.panel.busy_rebase", target = lbl.as_str()),
            tr!("git.panel.done_rebase", target = lbl.as_str()),
            window,
            cx,
            move |cancel| async move {
                git_rebase_onto(repo_root, target, configured_git, cancel).await
            },
        );
    }

    pub(crate) fn git_operation_continue_action(
        &mut self,
        op: GitOperationKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repo_root) = self
            .git_panel
            .snapshot
            .as_ref()
            .map(|s| s.repo_root.clone())
        else {
            return;
        };
        let configured_git = self.settings_ui.config.git_path.clone();
        self.run_git_mutation_logged(
            format!("git {} --continue", op.short_name()),
            tr!("git.panel.busy_continue_op", op = op.short_name()),
            tr!("git.panel.done_continue_op", op = op.short_name()),
            window,
            cx,
            move |cancel| async move {
                git_operation_continue(repo_root, op, configured_git, cancel).await
            },
        );
    }

    pub(crate) fn git_operation_skip_action(
        &mut self,
        op: GitOperationKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repo_root) = self
            .git_panel
            .snapshot
            .as_ref()
            .map(|s| s.repo_root.clone())
        else {
            return;
        };
        let configured_git = self.settings_ui.config.git_path.clone();
        self.run_git_mutation_logged(
            format!("git {} --skip", op.short_name()),
            tr!("git.panel.busy_skip_commit").to_string(),
            tr!("git.panel.done_skip_commit").to_string(),
            window,
            cx,
            move |cancel| async move {
                git_operation_skip(repo_root, op, configured_git, cancel).await
            },
        );
    }

    pub(crate) fn git_toggle_peek_stash(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.git_panel.peeked_stash_index == Some(index) {
            self.git_panel.peeked_stash_index = None;
            self.git_panel.peeked_stash_files.clear();
            cx.notify();
            return;
        }
        let Some(repo_root) = self
            .git_panel
            .snapshot
            .as_ref()
            .map(|s| s.repo_root.clone())
        else {
            return;
        };
        self.git_panel.peeked_stash_index = Some(index);
        self.git_panel.peeked_stash_files.clear();
        self.git_panel.peeked_stash_loading = true;
        cx.notify();

        let configured_git = self.settings_ui.config.git_path.clone();
        let cancel = self.git_panel.workspace_cancel.clone();
        let workspace_cancel = cancel.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.runtime.handle().spawn(async move {
            let res = git_stash_show_files(repo_root, index, configured_git, cancel).await;
            let _ = tx.send(res);
        });
        self.git_panel.aux_task = cx.spawn_in(window, async move |this, window| {
            let Ok(result) = rx.await else {
                return;
            };
            let _ = this.update_in(window, |this, _, cx| {
                if workspace_cancel.is_cancelled() {
                    return;
                }
                if this.git_panel.peeked_stash_index != Some(index) {
                    return;
                }
                this.git_panel.peeked_stash_loading = false;
                if let Ok(files) = result {
                    this.git_panel.peeked_stash_files = files;
                }
                cx.notify();
            });
        });
    }

    pub(crate) fn git_stash_apply_action(
        &mut self,
        index: usize,
        oid: String,
        pop: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repo_root) = self
            .git_panel
            .snapshot
            .as_ref()
            .map(|s| s.repo_root.clone())
        else {
            return;
        };
        let configured_git = self.settings_ui.config.git_path.clone();
        self.run_git_mutation_logged(
            format!(
                "git stash {} stash@{{{index}}}",
                if pop { "pop" } else { "apply" }
            ),
            if pop {
                tr!("git.panel.busy_stash_pop").to_string()
            } else {
                tr!("git.panel.busy_stash_apply").to_string()
            },
            if pop {
                tr!("git.panel.done_stash_pop").to_string()
            } else {
                tr!("git.panel.done_stash_apply").to_string()
            },
            window,
            cx,
            move |cancel| async move {
                git_stash_apply(repo_root, index, oid, pop, configured_git, cancel).await
            },
        );
    }

    pub(crate) fn git_delete_tag_action(
        &mut self,
        tag: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repo_root) = self
            .git_panel
            .snapshot
            .as_ref()
            .map(|s| s.repo_root.clone())
        else {
            return;
        };
        let configured_git = self.settings_ui.config.git_path.clone();
        let lbl = tag.clone();
        self.run_git_mutation_logged(
            format!("git tag -d {lbl}"),
            tr!("git.panel.busy_delete_tag", tag = lbl.as_str()),
            tr!("git.panel.done_delete_tag", tag = lbl.as_str()),
            window,
            cx,
            move |cancel| async move { git_delete_tag(repo_root, tag, configured_git, cancel).await },
        );
    }

    pub(crate) fn git_remove_worktree_action(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repo_root) = self
            .git_panel
            .snapshot
            .as_ref()
            .map(|s| s.repo_root.clone())
        else {
            return;
        };
        let configured_git = self.settings_ui.config.git_path.clone();
        self.run_git_mutation_logged(
            format!("git worktree remove {}", path.display()),
            tr!("git.panel.busy_remove_worktree").to_string(),
            tr!("git.panel.done_remove_worktree").to_string(),
            window,
            cx,
            move |cancel| async move {
                git_worktree_remove(repo_root, path, false, configured_git, cancel).await
            },
        );
    }

    pub(crate) fn git_prune_worktrees_action(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repo_root) = self
            .git_panel
            .snapshot
            .as_ref()
            .map(|s| s.repo_root.clone())
        else {
            return;
        };
        let configured_git = self.settings_ui.config.git_path.clone();
        self.run_git_mutation_logged(
            "git worktree prune",
            tr!("git.panel.busy_prune_worktrees").to_string(),
            tr!("git.panel.done_prune_worktrees").to_string(),
            window,
            cx,
            move |cancel| async move { git_worktree_prune(repo_root, configured_git, cancel).await },
        );
    }

    pub(crate) fn git_remove_remote_action(
        &mut self,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repo_root) = self
            .git_panel
            .snapshot
            .as_ref()
            .map(|s| s.repo_root.clone())
        else {
            return;
        };
        let configured_git = self.settings_ui.config.git_path.clone();
        let lbl = name.clone();
        self.run_git_mutation_logged(
            format!("git remote remove {lbl}"),
            tr!("git.panel.busy_remove_remote", name = lbl.as_str()),
            tr!("git.panel.done_remove_remote", name = lbl.as_str()),
            window,
            cx,
            move |cancel| async move {
                git_remote_remove(repo_root, name, configured_git, cancel).await
            },
        );
    }

    pub(crate) fn git_ignore_pattern_action(
        &mut self,
        pattern: String,
        local_exclude: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repo_root) = self
            .git_panel
            .snapshot
            .as_ref()
            .map(|s| s.repo_root.clone())
        else {
            return;
        };
        let lbl = pattern.clone();
        let configured_git = self.settings_ui.config.git_path.clone();
        self.run_git_mutation_logged(
            tr!(
                "git.panel.log_ignore",
                pattern = lbl,
                path = if local_exclude {
                    ".git/info/exclude"
                } else {
                    ".gitignore"
                }
            ),
            tr!("git.panel.busy_ignore").to_string(),
            tr!("git.panel.done_ignore", pattern = lbl.as_str()),
            window,
            cx,
            move |cancel| async move {
                git_append_ignore_pattern(repo_root, pattern, local_exclude, configured_git, cancel)
                    .await
            },
        );
    }

    // -----------------------------------------------------------------------
    // 3-Pane Git Log & Output Navigation
    // -----------------------------------------------------------------------

    pub(crate) fn is_git_log_open(&self) -> bool {
        self.settings_ui.config.git_enabled
            && (self.git_panel.log.open_in_editor
                || self.results_tab == Some(ResultsTab::GitHistory))
    }

    pub(crate) fn open_git_log_view(
        &mut self,
        focus_oid: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.settings_ui.config.git_enabled {
            return;
        }
        if self.settings_ui.config.git_log_in_editor {
            self.git_panel.log.open_in_editor = true;
            if self.results_tab == Some(ResultsTab::GitHistory) {
                self.results_tab = None;
            }
        } else {
            self.git_panel.log.open_in_editor = false;
            self.results_tab = Some(ResultsTab::GitHistory);
        }
        if let Some(oid) = focus_oid {
            self.git_select_log_commit(oid, false, window, cx);
        }
        self.ensure_git_log_loaded(window, cx);
        cx.notify();
    }

    pub(crate) fn ensure_git_log_loaded(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.git_panel.log.commits.is_empty() && !self.git_panel.log.loading {
            self.reload_git_log(false, window, cx);
        }
    }

    pub(crate) fn close_git_log_view(&mut self, cx: &mut Context<Self>) {
        self.git_panel.log.open_in_editor = false;
        if self.results_tab == Some(ResultsTab::GitHistory) {
            self.results_tab = None;
        }
        cx.notify();
    }

    pub(crate) fn toggle_git_log_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_git_log_open() {
            self.close_git_log_view(cx);
        } else {
            self.open_git_log_view(None, window, cx);
        }
    }

    pub(crate) fn toggle_git_log_placement(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let next_in_editor = !self.git_panel.log.open_in_editor;
        self.git_panel.log.open_in_editor = next_in_editor;
        self.results_tab = if next_in_editor {
            None
        } else {
            Some(ResultsTab::GitHistory)
        };
        self.update_app_settings(|s| s.git_log_in_editor = next_in_editor, window, cx);
        cx.notify();
    }

    pub(crate) fn open_git_output_tab(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.open_results_tab(ResultsTab::Output, cx);
    }

    pub(crate) fn git_clear_log_filters(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.git_panel.log.query = GitLogQuery::default();
        let search_input = self.git_panel.log.search_input.clone();
        search_input.update(cx, |i, cx| i.set_value(String::new(), window, cx));
        self.reload_git_log(false, window, cx);
    }

    pub(crate) fn reload_git_log(
        &mut self,
        append: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repo_root) = self
            .git_panel
            .snapshot
            .as_ref()
            .map(|s| s.repo_root.clone())
        else {
            return;
        };
        if let Some(c) = self.git_panel.log.log_cancel.take() {
            c.cancel();
        }
        self.git_panel.log.log_epoch = self.git_panel.log.log_epoch.saturating_add(1);
        let epoch = self.git_panel.log.log_epoch;
        let cancel = CancelToken::new();
        self.git_panel.log.log_cancel = Some(cancel.clone());
        self.git_panel.log.loading = true;
        self.git_panel.log.error = None;
        if append {
            self.git_panel.log.query.skip = self.git_panel.log.commits.len();
        } else {
            self.git_panel.log.query.skip = 0;
        }
        let mut query = self.git_panel.log.query.clone();
        let boundary = append
            .then(|| {
                self.git_panel
                    .log
                    .commits
                    .last()
                    .map(|c| c.full_hash.clone())
            })
            .flatten();
        if boundary.is_some() {
            query.skip -= 1;
            query.limit = query.limit.saturating_add(1);
        }
        // Filtered-out parents must not leave an open track across every later page.
        let filtered = query.has_active_filter();
        let previous = if filtered && append {
            self.git_panel
                .log
                .commits
                .iter()
                .map(|c| (c.full_hash.clone(), c.parents.clone()))
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        let mut graph_builder = if append && !filtered {
            self.git_panel.log.graph_builder.clone()
        } else {
            pinara_core::GitGraph::new()
        };
        let configured_git = self.settings_ui.config.git_path.clone();
        cx.notify();

        let (tx, rx) = tokio::sync::oneshot::channel();
        self.runtime.handle().spawn(async move {
            let res = git_log_commits(repo_root, query, configured_git, cancel)
                .await
                .map(|(mut commits, has_more)| {
                    // shortcut: one overlapping OID detects boundary shifts, use pinned refs for snapshot isolation.
                    if !consume_log_boundary(boundary.as_deref(), &mut commits) {
                        return None;
                    }
                    let graph = if filtered {
                        let prefix = previous
                            .iter()
                            .map(|(id, parents)| (id.as_str(), parents.as_slice()));
                        let suffix = commits
                            .iter()
                            .map(|c| (c.full_hash.as_str(), c.parents.as_slice()));
                        pinara_core::git::build_filtered_commit_graph(prefix.chain(suffix))
                    } else {
                        commits
                            .iter()
                            .map(|commit| graph_builder.push(&commit.full_hash, &commit.parents))
                            .collect()
                    };
                    Some((
                        pinara_engine::git::GitLogPage {
                            commits,
                            graph,
                            has_more,
                        },
                        graph_builder,
                    ))
                });
            let _ = tx.send(res);
        });

        self.git_panel.log.log_task = cx.spawn_in(window, async move |this, window| {
            let Ok(result) = rx.await else {
                return;
            };
            let _ = this.update_in(window, |this, window, cx| {
                if this.git_panel.log.log_epoch != epoch {
                    return;
                }
                this.git_panel.log.loading = false;
                this.git_panel.log.log_cancel = None;
                match result {
                    Ok(None) => {
                        this.reload_git_log(false, window, cx);
                        return;
                    }
                    Ok(Some((page, graph_builder))) => {
                        if append {
                            this.git_panel.log.commits.extend(page.commits);
                        } else {
                            this.git_panel.log.commits = page.commits;
                        }
                        if append && !filtered {
                            this.git_panel.log.graph.extend(page.graph);
                        } else {
                            this.git_panel.log.graph = page.graph;
                        }
                        this.git_panel.log.graph_builder = graph_builder;
                        this.git_panel.log.has_more = page.has_more;
                        // Auto-select first commit if none selected
                        if this.git_panel.log.selected_oid.is_none()
                            && let Some(first) = this.git_panel.log.commits.first()
                        {
                            let oid = first.full_hash.clone();
                            this.git_select_log_commit(oid, false, window, cx);
                        }
                    }
                    Err(PinaraError::Cancelled(_)) => {}
                    Err(err) => {
                        this.git_panel.log.error = Some(err.to_string());
                        this.notices.error(err.to_string());
                    }
                }
                cx.notify();
            });
        });
    }

    pub(crate) fn git_select_log_commit(
        &mut self,
        oid: String,
        push_history: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if push_history
            && let Some(prev) = self.git_panel.log.selected_oid.clone()
            && prev != oid
        {
            self.git_panel.log.nav_back_stack.push(prev);
            if self.git_panel.log.nav_back_stack.len() > 30 {
                self.git_panel.log.nav_back_stack.remove(0);
            }
        }
        if self.git_panel.log.selected_oid.as_ref() != Some(&oid) {
            self.git_panel.cancel_comparison();
            self.git_panel.log.detail = None;
        }
        self.git_panel.log.selected_oid = Some(oid.clone());
        let Some(repo_root) = self
            .git_panel
            .snapshot
            .as_ref()
            .map(|s| s.repo_root.clone())
        else {
            cx.notify();
            return;
        };

        if let Some(c) = self.git_panel.log.detail_cancel.take() {
            c.cancel();
        }
        self.git_panel.log.detail_epoch = self.git_panel.log.detail_epoch.saturating_add(1);
        let epoch = self.git_panel.log.detail_epoch;
        let cancel = CancelToken::new();
        self.git_panel.log.detail_cancel = Some(cancel.clone());
        self.git_panel.log.detail_loading = true;
        self.git_panel.log.detail_error = None;
        let configured_git = self.settings_ui.config.git_path.clone();
        cx.notify();

        let (tx, rx) = tokio::sync::oneshot::channel();
        self.runtime.handle().spawn(async move {
            let res = git_load_commit_detail(repo_root, oid, configured_git, cancel).await;
            let _ = tx.send(res);
        });

        self.git_panel.log.detail_task = cx.spawn_in(window, async move |this, window| {
            let Ok(result) = rx.await else {
                return;
            };
            let _ = this.update_in(window, |this, _, cx| {
                if this.git_panel.log.detail_epoch != epoch {
                    return;
                }
                this.git_panel.log.detail_loading = false;
                this.git_panel.log.detail_cancel = None;
                match result {
                    Ok(detail) => {
                        this.git_panel.log.detail = Some(detail);
                    }
                    Err(PinaraError::Cancelled(_)) => {}
                    Err(err) => {
                        this.git_panel.log.detail_error = Some(err.to_string());
                        this.notices.error(err.to_string());
                    }
                }
                cx.notify();
            });
        });
    }

    pub(crate) fn git_log_navigate_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(prev) = self.git_panel.log.nav_back_stack.pop() {
            self.git_select_log_commit(prev, false, window, cx);
        }
    }

    #[cfg(test)]
    pub(crate) fn open_git_commit_file_diff(
        &mut self,
        commit_oid: String,
        parent_oid: Option<String>,
        rel_path: String,
        orig_path: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let preview = self.settings_ui.config.preview_tabs;
        self.open_git_commit_file_diff_with_mode(
            commit_oid, parent_oid, rel_path, orig_path, preview, window, cx,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn open_git_commit_file_diff_with_mode(
        &mut self,
        commit_oid: String,
        parent_oid: Option<String>,
        rel_path: String,
        orig_path: Option<String>,
        preview: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repo_root) = self
            .git_panel
            .snapshot
            .as_ref()
            .map(|s| s.repo_root.clone())
        else {
            return;
        };
        let abs_path = repo_root.join(&rel_path);
        let short_commit = commit_oid.chars().take(7).collect::<String>();
        let short_parent = parent_oid
            .as_deref()
            .map(|p| p.chars().take(7).collect::<String>())
            .unwrap_or_else(|| tr!("git.log.diff_empty_parent").to_string());
        let title = orig_path
            .as_ref()
            .map(|old| format!("{old} → {rel_path}"))
            .unwrap_or_else(|| rel_path.clone());
        let file_name = abs_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(&rel_path)
            .to_string();
        let tab_title = tr!(
            "workbench.window.tab_commit_diff_label",
            label = &file_name,
            rev = &short_commit
        );
        let replacing_preview = preview
            .then(|| self.current_focused_pane_preview())
            .flatten();
        let configured_git = self.settings_ui.config.git_path.clone();
        let (epoch, cancel) = self.git_panel.begin_comparison();
        let workspace_cancel = self.git_panel.workspace_cancel.clone();
        let repo_for_key = repo_root.clone();
        let rel_for_key = rel_path.clone();
        let commit_for_key = commit_oid.clone();
        let parent_for_key = parent_oid.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.runtime.handle().spawn(async move {
            let res = git_show_commit_file_pair(
                repo_root,
                commit_oid,
                parent_oid,
                rel_path,
                orig_path,
                configured_git,
                cancel,
            )
            .await;
            let _ = tx.send(res);
        });
        self.git_panel.comparison_task = cx.spawn_in(window, async move |this, window| {
            let result = rx
                .await
                .unwrap_or_else(|err| Err(PinaraError::GitFailed(err.to_string())));
            let _ = this.update_in(window, |this, window, cx| {
                if workspace_cancel.is_cancelled() || this.git_panel.comparison_epoch != epoch {
                    return;
                }
                this.git_panel.comparison_cancel = None;
                match result {
                    Ok((old_text, new_text)) => {
                        let left_missing = old_text.is_none();
                        let right_missing = new_text.is_none();
                        let old_raw = old_text.unwrap_or_default();
                        let new_raw = new_text.unwrap_or_default();
                        let binary = old_raw.contains('\0') || new_raw.contains('\0');
                        let mut left = EditorAdapter::new_with_text(
                            if binary { String::new() } else { old_raw },
                            Some(&abs_path),
                            window,
                            cx,
                        );
                        left.apply_settings(&this.settings_ui.config, window, cx);
                        let info = crate::workbench::GitDiffTabInfo {
                            key: crate::workbench::GitDiffKey {
                                repo_root: repo_for_key,
                                rel_path: rel_for_key,
                                kind: crate::workbench::GitDiffKind::Commit {
                                    commit_oid: commit_for_key,
                                    parent_oid: parent_for_key,
                                },
                            },
                            abs_path,
                            display_path: title,
                            is_binary: binary,
                        };
                        let doc_id = this.open_or_update_git_snapshot_diff_tab(
                            info,
                            tab_title,
                            left,
                            short_parent,
                            if binary { String::new() } else { new_raw },
                            short_commit,
                            preview,
                            replacing_preview,
                            window,
                            cx,
                        );
                        if let Some(tab) = this.tabs.get_mut(&doc_id) {
                            tab.comparison.left_missing = left_missing;
                            tab.comparison.right_missing = right_missing;
                        }
                        this.status_notice.clear();
                    }
                    Err(PinaraError::Cancelled(_)) => {}
                    Err(err) => {
                        this.report_error(tr!("git.log.read_commit_diff_failed", err = err));
                    }
                }
                cx.notify();
            });
        });
        cx.notify();
    }

    pub(crate) fn git_cherry_pick_action(
        &mut self,
        oid: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repo_root) = self
            .git_panel
            .snapshot
            .as_ref()
            .map(|s| s.repo_root.clone())
        else {
            return;
        };
        let short = oid[..oid.len().min(7)].to_string();
        let configured_git = self.settings_ui.config.git_path.clone();
        self.run_git_mutation_logged(
            format!("git cherry-pick {short}"),
            tr!("git.panel.busy_cherry_pick", short = short.as_str()),
            tr!("git.panel.done_cherry_pick", short = short.as_str()),
            window,
            cx,
            move |cancel| async move { git_cherry_pick(repo_root, oid, configured_git, cancel).await },
        );
    }

    pub(crate) fn git_revert_commit_action(
        &mut self,
        oid: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repo_root) = self
            .git_panel
            .snapshot
            .as_ref()
            .map(|s| s.repo_root.clone())
        else {
            return;
        };
        let short = oid[..oid.len().min(7)].to_string();
        let configured_git = self.settings_ui.config.git_path.clone();
        self.run_git_mutation_logged(
            format!("git revert --no-edit {short}"),
            tr!("git.panel.busy_revert", short = short.as_str()),
            tr!("git.panel.done_revert", short = short.as_str()),
            window,
            cx,
            move |cancel| async move {
                git_revert_commit(repo_root, oid, configured_git, cancel).await
            },
        );
    }

    pub(crate) fn git_reset_to_action(
        &mut self,
        oid: String,
        mode: GitResetMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repo_root) = self
            .git_panel
            .snapshot
            .as_ref()
            .map(|s| s.repo_root.clone())
        else {
            return;
        };
        let short = oid[..oid.len().min(7)].to_string();
        let configured_git = self.settings_ui.config.git_path.clone();
        let (busy_label, done_label) = match mode {
            GitResetMode::Soft => (
                tr!("git.panel.busy_reset_soft").to_string(),
                tr!("git.panel.done_reset_soft", short = short.as_str()),
            ),
            GitResetMode::Mixed => (
                tr!("git.panel.busy_reset_mixed").to_string(),
                tr!("git.panel.done_reset_mixed", short = short.as_str()),
            ),
            GitResetMode::Hard => (
                tr!("git.panel.busy_reset_hard").to_string(),
                tr!("git.panel.done_reset_hard", short = short.as_str()),
            ),
        };
        self.run_git_mutation_logged(
            format!("git reset {} {short}", mode.flag()),
            busy_label,
            done_label,
            window,
            cx,
            move |cancel| async move {
                git_reset_to(repo_root, oid, mode, configured_git, cancel).await
            },
        );
    }

    // -----------------------------------------------------------------------
    // Modal Dialog Lifecycle
    // -----------------------------------------------------------------------

    fn git_modal_fields(
        &self,
        dialog: &GitModalDialog,
    ) -> (String, &'static str, String, &'static str) {
        match dialog {
            GitModalDialog::NewBranch { .. } => (
                String::new(),
                tr!("git.dialogs.ph_new_branch"),
                String::new(),
                "",
            ),
            GitModalDialog::RenameBranch { old_name } => (
                old_name.clone(),
                tr!("git.dialogs.ph_rename_branch"),
                String::new(),
                "",
            ),
            GitModalDialog::NewWorktree { branch } => (
                String::new(),
                tr!("git.dialogs.ph_worktree_path"),
                branch.clone().unwrap_or_default(),
                tr!("git.dialogs.ph_worktree_branch"),
            ),
            GitModalDialog::NewTag { .. } => (
                String::new(),
                tr!("git.dialogs.ph_new_tag"),
                String::new(),
                "",
            ),
            GitModalDialog::CloneRepo => (
                String::new(),
                tr!("git.dialogs.ph_clone_url"),
                String::new(),
                tr!("git.dialogs.ph_clone_dir"),
            ),
            GitModalDialog::StashPush { .. } => (
                String::new(),
                tr!("git.dialogs.ph_stash_msg"),
                String::new(),
                "",
            ),
            GitModalDialog::AddRemote => (
                "origin".to_string(),
                "origin",
                String::new(),
                "https://example.com/repo.git",
            ),
            GitModalDialog::LogPathFilter => (
                self.git_panel.log.query.path.clone().unwrap_or_default(),
                tr!("git.dialogs.ph_log_path_filter"),
                String::new(),
                "",
            ),
            _ => (String::new(), "", String::new(), ""),
        }
    }

    pub(crate) fn refresh_git_placeholders(&self, window: &mut Window, cx: &mut Context<Self>) {
        let commit_hint = if self.git_panel.amend {
            tr!("git.panel.amend_msg_placeholder")
        } else {
            tr!("git.panel.commit_msg_placeholder")
        };
        self.git_panel.commit_input.update(cx, |input, cx| {
            input.set_placeholder(commit_hint, window, cx)
        });
        if let Some(dialog) = &self.git_panel.modal {
            let (_, primary, _, secondary) = self.git_modal_fields(dialog);
            for (input, hint) in [
                (&self.git_panel.modal_input_primary, primary),
                (&self.git_panel.modal_input_secondary, secondary),
            ] {
                input.update(cx, |input, cx| input.set_placeholder(hint, window, cx));
            }
        }
    }

    pub(crate) fn git_open_modal(
        &mut self,
        dialog: GitModalDialog,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (p_val, p_ph, s_val, s_ph) = self.git_modal_fields(&dialog);

        let p_in = self.git_panel.modal_input_primary.clone();
        let s_in = self.git_panel.modal_input_secondary.clone();
        let focus_primary = !p_ph.is_empty();
        p_in.update(cx, |i, cx| {
            i.set_placeholder(p_ph, window, cx);
            i.set_value(p_val, window, cx);
            if focus_primary {
                i.focus(window, cx);
            }
        });
        s_in.update(cx, |i, cx| {
            i.set_placeholder(s_ph, window, cx);
            i.set_value(s_val, window, cx);
        });
        self.git_panel.modal_epoch = self.workspace_epoch;
        self.git_panel.modal = Some(dialog);
        cx.notify();
    }

    pub(crate) fn git_submit_modal_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(modal) = self.git_panel.modal.take() else {
            return;
        };
        if self.git_panel.modal_epoch != self.workspace_epoch || !self.workspace_git_enabled() {
            return;
        }
        let p_val = self
            .git_panel
            .modal_input_primary
            .read(cx)
            .value()
            .trim()
            .to_string();
        let s_val = self
            .git_panel
            .modal_input_secondary
            .read(cx)
            .value()
            .trim()
            .to_string();
        cx.notify();

        let configured_git = self.settings_ui.config.git_path.clone();

        match modal {
            GitModalDialog::NewBranch { base } => {
                if !p_val.is_empty() {
                    self.git_create_branch_direct(p_val, base, window, cx);
                }
            }
            GitModalDialog::RenameBranch { old_name } => {
                let Some(repo_root) = self
                    .git_panel
                    .snapshot
                    .as_ref()
                    .map(|s| s.repo_root.clone())
                else {
                    return;
                };
                if p_val.is_empty() || p_val == old_name {
                    return;
                }
                let lbl = p_val.clone();
                self.run_git_mutation_logged(
                    format!("git branch -m {old_name} {lbl}"),
                    tr!("git.panel.busy_rename_branch", branch = lbl.as_str()),
                    tr!("git.panel.done_rename_branch", branch = lbl.as_str()),
                    window,
                    cx,
                    move |cancel| async move {
                        git_rename_branch(repo_root, old_name, p_val, configured_git, cancel)
                            .await
                            .map(|()| String::new())
                    },
                );
            }
            GitModalDialog::NewWorktree { branch } => {
                let Some(repo_root) = self
                    .git_panel
                    .snapshot
                    .as_ref()
                    .map(|s| s.repo_root.clone())
                else {
                    return;
                };
                if p_val.is_empty() {
                    return;
                }
                let wt_path = {
                    let p = PathBuf::from(&p_val);
                    if p.is_absolute() {
                        p
                    } else {
                        repo_root.join(p)
                    }
                };
                let br_name = branch.unwrap_or_else(|| s_val.clone());
                if br_name.is_empty() {
                    return;
                }
                let branch_exists = self
                    .git_panel
                    .snapshot
                    .as_ref()
                    .is_some_and(|s| s.branches.iter().any(|b| b.name == br_name));
                self.run_git_mutation_logged(
                    format!("git worktree add {} {br_name}", wt_path.display()),
                    tr!("git.panel.busy_new_worktree").to_string(),
                    tr!("git.panel.done_new_worktree", path = wt_path.display()),
                    window,
                    cx,
                    move |cancel| async move {
                        git_worktree_add(
                            repo_root,
                            wt_path,
                            br_name,
                            !branch_exists,
                            configured_git,
                            cancel,
                        )
                        .await
                        .map(|p| p.display().to_string())
                    },
                );
            }
            GitModalDialog::NewTag { target_oid } => {
                let Some(repo_root) = self
                    .git_panel
                    .snapshot
                    .as_ref()
                    .map(|s| s.repo_root.clone())
                else {
                    return;
                };
                if p_val.is_empty() {
                    return;
                }
                let lbl = p_val.clone();
                self.run_git_mutation_logged(
                    format!("git tag {lbl}"),
                    tr!("git.panel.busy_new_tag", tag = lbl.as_str()),
                    tr!("git.panel.done_new_tag", tag = lbl.as_str()),
                    window,
                    cx,
                    move |cancel| async move {
                        git_create_tag(repo_root, p_val, target_oid, configured_git, cancel).await
                    },
                );
            }
            GitModalDialog::CloneRepo => {
                if p_val.is_empty() {
                    return;
                }
                let base_dir = self
                    .workspace_root_path()
                    .and_then(|p| p.parent())
                    .map(Path::to_path_buf)
                    .unwrap_or_else(|| {
                        std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
                    });
                let target_dir = if s_val.is_empty() {
                    let repo_name = p_val
                        .split(['?', '#'])
                        .next()
                        .unwrap_or_default()
                        .trim_end_matches('/')
                        .rsplit(['/', ':'])
                        .next()
                        .unwrap_or("cloned-repo")
                        .trim_end_matches(".git");
                    base_dir.join(if repo_name.is_empty() || repo_name.contains('@') {
                        "cloned-repo"
                    } else {
                        repo_name
                    })
                } else {
                    let p = PathBuf::from(&s_val);
                    if p.is_absolute() { p } else { base_dir.join(p) }
                };
                self.run_git_mutation_logged(
                    "git clone",
                    tr!("git.panel.busy_clone_repo").to_string(),
                    tr!("git.panel.done_clone_repo", path = target_dir.display()),
                    window,
                    cx,
                    move |cancel| async move {
                        git_clone_repo(p_val, target_dir, configured_git, cancel)
                            .await
                            .map(|p| p.display().to_string())
                    },
                );
            }
            GitModalDialog::StashPush { paths } => {
                let Some(repo_root) = self
                    .git_panel
                    .snapshot
                    .as_ref()
                    .map(|s| s.repo_root.clone())
                else {
                    return;
                };
                let msg = (!p_val.is_empty()).then_some(p_val);
                self.run_git_mutation_logged(
                    "git stash push -u",
                    tr!("git.panel.busy_stash_push").to_string(),
                    tr!("git.panel.done_stash_push").to_string(),
                    window,
                    cx,
                    move |cancel| async move {
                        git_stash_push(repo_root, msg, paths, true, configured_git, cancel).await
                    },
                );
            }
            GitModalDialog::AddRemote => {
                let Some(repo_root) = self
                    .git_panel
                    .snapshot
                    .as_ref()
                    .map(|s| s.repo_root.clone())
                else {
                    return;
                };
                if p_val.is_empty() || s_val.is_empty() {
                    return;
                }
                let lbl = p_val.clone();
                self.run_git_mutation_logged(
                    format!("git remote add {lbl}"),
                    tr!("git.panel.busy_add_remote", name = lbl.as_str()),
                    tr!("git.panel.done_add_remote", name = lbl.as_str()),
                    window,
                    cx,
                    move |cancel| async move {
                        git_remote_add(repo_root, p_val, s_val, configured_git, cancel).await
                    },
                );
            }
            GitModalDialog::LogPathFilter => {
                self.git_panel.log.query.path = (!p_val.is_empty()).then_some(p_val);
                self.git_panel.log.query.skip = 0;
                self.reload_git_log(false, window, cx);
            }
            GitModalDialog::ConfirmDeleteBranch { branch, force } => {
                let Some(repo_root) = self
                    .git_panel
                    .snapshot
                    .as_ref()
                    .map(|s| s.repo_root.clone())
                else {
                    return;
                };
                let lbl = branch.clone();
                self.run_git_mutation_logged(
                    format!("git branch {} {lbl}", if force { "-D" } else { "-d" }),
                    tr!("git.panel.busy_delete_branch", branch = lbl.as_str()),
                    tr!("git.panel.done_delete_branch", branch = lbl.as_str()),
                    window,
                    cx,
                    move |cancel| async move {
                        git_delete_branch(repo_root, branch, force, configured_git, cancel)
                            .await
                            .map(|()| String::new())
                    },
                );
            }
            GitModalDialog::ConfirmHardReset { oid, .. } => {
                self.git_reset_to_action(oid, GitResetMode::Hard, window, cx);
            }
            GitModalDialog::ConfirmAbortOperation { operation } => {
                let Some(repo_root) = self
                    .git_panel
                    .snapshot
                    .as_ref()
                    .map(|s| s.repo_root.clone())
                else {
                    return;
                };
                self.run_git_mutation_logged(
                    format!("git {} --abort", operation.short_name()),
                    tr!("git.panel.busy_abort_op", op = operation.short_name()),
                    tr!("git.panel.done_abort_op", op = operation.short_name()),
                    window,
                    cx,
                    move |cancel| async move {
                        git_operation_abort(repo_root, operation, configured_git, cancel).await
                    },
                );
            }
            GitModalDialog::ConfirmDiscardPaths { items, .. } => {
                let Some(repo_root) = self
                    .git_panel
                    .snapshot
                    .as_ref()
                    .map(|s| s.repo_root.clone())
                else {
                    return;
                };
                let count = items.len();
                let all_untracked = !items.is_empty() && items.iter().all(|(_, u)| *u);
                let (cmd_label, busy_label, done_label) = if all_untracked {
                    (
                        tr!("git.panel.log_delete_untracked", count = count),
                        tr!("git.panel.busy_delete_untracked").to_string(),
                        tr!("git.panel.done_delete_untracked_files", count = count),
                    )
                } else {
                    (
                        tr!("git.panel.log_discard", count = count),
                        tr!("git.panel.busy_discard").to_string(),
                        tr!("git.panel.done_discard_files", count = count),
                    )
                };
                self.run_git_mutation_logged(
                    cmd_label,
                    busy_label,
                    done_label,
                    window,
                    cx,
                    move |cancel| async move {
                        git_discard_paths(repo_root, items, configured_git, cancel)
                            .await
                            .map(|n| tr!("git.panel.file_count", count = n))
                    },
                );
            }
            GitModalDialog::ConfirmDropStash { index, oid, .. } => {
                let Some(repo_root) = self
                    .git_panel
                    .snapshot
                    .as_ref()
                    .map(|s| s.repo_root.clone())
                else {
                    return;
                };
                self.run_git_mutation_logged(
                    format!("git stash drop stash@{{{index}}}"),
                    tr!("git.panel.busy_drop_stash").to_string(),
                    tr!("git.panel.done_drop_stash").to_string(),
                    window,
                    cx,
                    move |cancel| async move {
                        git_stash_drop(repo_root, index, oid, configured_git, cancel).await
                    },
                );
            }
            GitModalDialog::ConfirmDropAllStashes { oids } => {
                let Some(repo_root) = self
                    .git_panel
                    .snapshot
                    .as_ref()
                    .map(|s| s.repo_root.clone())
                else {
                    return;
                };
                self.run_git_mutation_logged(
                    "git stash clear",
                    tr!("git.panel.busy_drop_all_stashes").to_string(),
                    tr!("git.panel.done_drop_all_stashes").to_string(),
                    window,
                    cx,
                    move |cancel| async move {
                        git_stash_clear(repo_root, oids, configured_git, cancel).await
                    },
                );
            }
            GitModalDialog::ConfirmUndoCommit { .. } => {
                let Some(repo_root) = self
                    .git_panel
                    .snapshot
                    .as_ref()
                    .map(|s| s.repo_root.clone())
                else {
                    return;
                };
                self.run_git_operation(
                    "git reset --soft HEAD~1".into(),
                    tr!("git.panel.busy_undo_commit").to_string(),
                    window,
                    cx,
                    move |cancel| async move {
                        git_undo_last_commit(repo_root, configured_git, cancel).await
                    },
                    |this, restored_msg, window, cx| {
                        this.git_panel.commit_input.update(cx, |input, cx| {
                            input.set_value(restored_msg, window, cx);
                        });
                        this.push_log(tr!("git.panel.log_undo_commit_done"));
                        this.report_success(tr!("git.panel.done_undo_commit").to_string());
                    },
                );
            }
        }
    }

    pub(crate) fn run_git_mutation_logged<F, Fut>(
        &mut self,
        command_label: impl Into<String>,
        busy_label: String,
        success_notice: String,
        window: &mut Window,
        cx: &mut Context<Self>,
        op: F,
    ) where
        F: FnOnce(CancelToken) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<String, PinaraError>> + Send + 'static,
    {
        let command_label = command_label.into();
        self.run_git_operation(
            command_label.clone(),
            busy_label,
            window,
            cx,
            op,
            move |this, detail, _, _| {
                let summary = if detail.is_empty() {
                    success_notice
                } else {
                    tr!(
                        "git.panel.notice_with_detail",
                        notice = success_notice.as_str(),
                        detail = detail.as_str()
                    )
                };
                this.push_log(format!("[Git] {command_label} · {summary}"));
                this.report_success(summary);
            },
        );
    }

    fn run_git_operation<F, Fut, Done>(
        &mut self,
        command_label: String,
        busy_label: String,
        window: &mut Window,
        cx: &mut Context<Self>,
        op: F,
        on_success: Done,
    ) where
        F: FnOnce(CancelToken) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<String, PinaraError>> + Send + 'static,
        Done: FnOnce(&mut Self, String, &mut Window, &mut Context<Self>) + 'static,
    {
        if !self.workspace_git_enabled() || self.git_panel.busy_label.is_some() {
            return;
        }
        let cmd_str = command_label;
        self.git_panel.cancel();
        let epoch = self.git_panel.epoch;
        let cancel = CancelToken::new();
        self.git_panel.cancel = Some(cancel.clone());
        self.git_panel.busy_label = Some(busy_label);
        self.git_panel.error = None;
        cx.notify();

        let (tx, rx) = tokio::sync::oneshot::channel();
        self.runtime.handle().spawn(async move {
            let res = op(cancel).await;
            let _ = tx.send(res);
        });

        self.git_panel.task = cx.spawn_in(window, async move |this, window| {
            let result = rx
                .await
                .unwrap_or_else(|err| Err(PinaraError::GitFailed(err.to_string())));
            let _ = this.update_in(window, |this, window, cx| {
                if this.git_panel.epoch != epoch {
                    return;
                }
                this.git_panel.busy_label = None;
                this.git_panel.cancel = None;
                this.git_panel.refresh_pending = false;
                match result {
                    Ok(detail) => {
                        this.git_panel.error = None;
                        on_success(this, detail, window, cx);
                    }
                    Err(PinaraError::Cancelled(_)) => {}
                    Err(err) => {
                        let msg = err.to_string();
                        this.push_log(tr!(
                            "git.panel.log_error_line",
                            cmd = cmd_str.as_str(),
                            msg = msg.as_str()
                        ));
                        this.git_panel.error = Some(msg.clone());
                        this.report_error(msg);
                    }
                }
                // Failed multi-step operations can still change HEAD, the index, or conflicts.
                if this.is_git_log_open() {
                    this.reload_git_log(false, window, cx);
                }
                this.refresh_git_status(window, cx);
                cx.notify();
            });
        });
    }
}

#[cfg(test)]
mod log_page_tests {
    use super::consume_log_boundary;
    use pinara_core::{GitCommitInfo, GitCommitSide};

    fn commit(oid: &str) -> GitCommitInfo {
        GitCommitInfo {
            full_hash: oid.into(),
            short_hash: oid.into(),
            parents: Vec::new(),
            author: String::new(),
            email: String::new(),
            relative_date: String::new(),
            local_date: String::new(),
            timestamp: 0,
            subject: String::new(),
            refs: String::new(),
            parsed_refs: Vec::new(),
            side: GitCommitSide::Both,
        }
    }

    #[test]
    fn overlapping_page_appends_each_commit_once() {
        let mut loaded = vec![commit("a"), commit("b")];
        let mut page = vec![commit("b"), commit("c")];
        assert!(consume_log_boundary(Some("b"), &mut page));
        loaded.extend(page);
        assert_eq!(
            loaded
                .iter()
                .map(|c| c.full_hash.as_str())
                .collect::<Vec<_>>(),
            ["a", "b", "c"]
        );
        let mut last = vec![commit("c")];
        assert!(consume_log_boundary(Some("c"), &mut last));
        assert!(last.is_empty());
        assert!(consume_log_boundary(None, &mut last));
    }

    #[test]
    fn shifted_or_missing_boundary_rejects_page_without_mutating_it() {
        for mut page in [
            vec![commit("a"), commit("b")],
            vec![commit("c"), commit("d")],
            Vec::new(),
        ] {
            let original = page.clone();
            assert!(!consume_log_boundary(Some("b"), &mut page));
            assert_eq!(page, original);
        }
    }
}
