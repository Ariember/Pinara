//! Git auxiliary modal dialogs and safety confirmations:
//! New Branch, Rename Branch, New Worktree, New Tag, Clone Repository, Stash Changes,
//! Add Remote, Log Path Filter, Delete Branch, Hard Reset, Abort Operation, Discard Changes,
//! Drop Stash / Drop All Stashes, Undo Last Commit.

use gpui_kit::component::{
    ActiveTheme as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::Input,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, Context, FontWeight, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, Styled as _, Window, div, px, rems,
};

use pinara_core::tr;

use crate::app::PinaraWorkbench;
use crate::icons::PinaraIcon;
use crate::panels::git::GitModalDialog;

#[inline(never)]
pub fn render_git_modal_dialog(
    wb: &PinaraWorkbench,
    _window: &mut Window,
    cx: &mut Context<PinaraWorkbench>,
) -> Option<AnyElement> {
    if let Some(diff) = &wb.git_panel.comparison {
        let index = tr!("workbench.actions.git_staged_label");
        let left = if diff.from_index { index } else { "Git HEAD" };
        let right = if diff.staged {
            index
        } else {
            tr!("workbench.window.workspace")
        };
        let (left, right) = diff
            .revisions
            .as_ref()
            .map(|(left, right)| (left.clone(), right.clone()))
            .unwrap_or_else(|| (left.to_string(), right.to_string()));
        let pane = |label, editor: &crate::editor::EditorAdapter| {
            v_flex().flex_1().min_w_0().h_full().child(label).child(
                div()
                    .flex_1()
                    .min_h_0()
                    .child(editor.render_element(true, cx)),
            )
        };
        return Some(
            v_flex()
                .id("git-file-comparison")
                .absolute()
                .inset_0()
                .occlude()
                .bg(cx.theme().background)
                .p_3()
                .gap_2()
                .child(
                    h_flex().justify_between().child(diff.path.clone()).child(
                        Button::new("git-comparison-close")
                            .ghost()
                            .icon(PinaraIcon::Close)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.git_panel.cancel_comparison();
                                cx.notify();
                            })),
                    ),
                )
                .child(
                    h_flex()
                        .flex_1()
                        .min_h_0()
                        .gap_2()
                        .child(pane(left, &diff.left))
                        .child(pane(right, &diff.right)),
                )
                .into_any_element(),
        );
    }
    let modal = wb.git_panel.modal.as_ref()?;
    let theme = cx.theme();
    let bg = theme.popover;
    let border_color = theme.border;
    let muted_fg = theme.muted_foreground;
    let danger_fg = theme.danger;

    let (title, subtitle, primary_label, secondary_label, confirm_label, is_danger): (
        String,
        Option<String>,
        Option<&'static str>,
        Option<&'static str>,
        &'static str,
        bool,
    ) = match modal {
        GitModalDialog::NewBranch { base } => (
            tr!("git.dialogs.new_branch_title").to_string(),
            Some(match base {
                Some(b) => tr!("git.dialogs.new_branch_sub_base", base = b),
                None => tr!("git.dialogs.new_branch_sub_head").to_string(),
            }),
            Some(tr!("git.dialogs.branch_name")),
            None,
            tr!("git.dialogs.create"),
            false,
        ),
        GitModalDialog::RenameBranch { old_name } => (
            tr!("git.dialogs.rename_branch_title").to_string(),
            Some(tr!("git.dialogs.rename_branch_sub", old_name = old_name)),
            Some(tr!("git.dialogs.new_branch_name")),
            None,
            tr!("git.dialogs.rename"),
            false,
        ),
        GitModalDialog::NewWorktree { branch } => (
            tr!("git.dialogs.new_worktree_title").to_string(),
            Some(match branch {
                Some(b) => tr!("git.dialogs.new_worktree_sub_branch", branch = b),
                None => tr!("git.dialogs.new_worktree_sub_default").to_string(),
            }),
            Some(tr!("git.dialogs.worktree_target_dir")),
            if branch.is_none() {
                Some(tr!("git.dialogs.branch_name"))
            } else {
                None
            },
            tr!("git.dialogs.create"),
            false,
        ),
        GitModalDialog::NewTag { target_oid } => (
            tr!("git.dialogs.new_tag_title").to_string(),
            Some(match target_oid {
                Some(oid) => tr!(
                    "git.dialogs.new_tag_sub_oid",
                    oid = &oid[..oid.len().min(7)]
                ),
                None => tr!("git.dialogs.new_tag_sub_head").to_string(),
            }),
            Some(tr!("git.dialogs.tag_name")),
            None,
            tr!("git.dialogs.create"),
            false,
        ),
        GitModalDialog::CloneRepo => (
            tr!("git.dialogs.clone_repo_title").to_string(),
            Some(tr!("git.dialogs.clone_repo_sub").to_string()),
            Some(tr!("git.dialogs.repo_url")),
            Some(tr!("git.dialogs.clone_target_dir")),
            tr!("git.dialogs.clone"),
            false,
        ),
        GitModalDialog::StashPush { paths } => (
            tr!("git.dialogs.stash_push_title").to_string(),
            Some(match paths {
                Some(ps) => tr!("git.dialogs.stash_push_sub_paths", count = ps.len()),
                None => tr!("git.dialogs.stash_push_sub_all").to_string(),
            }),
            Some(tr!("git.dialogs.stash_message_optional")),
            None,
            tr!("git.dialogs.stash"),
            false,
        ),
        GitModalDialog::AddRemote => (
            tr!("git.dialogs.add_remote_title").to_string(),
            Some(tr!("git.dialogs.add_remote_sub").to_string()),
            Some(tr!("git.dialogs.remote_name_example")),
            Some(tr!("git.dialogs.remote_url")),
            tr!("git.dialogs.add"),
            false,
        ),
        GitModalDialog::LogPathFilter => (
            tr!("git.dialogs.log_path_filter_title").to_string(),
            Some(tr!("git.dialogs.log_path_filter_sub").to_string()),
            Some(tr!("git.dialogs.path")),
            None,
            tr!("git.dialogs.filter"),
            false,
        ),
        GitModalDialog::ConfirmDeleteBranch { branch, force } => (
            if *force {
                tr!(
                    "git.dialogs.confirm_force_delete_branch_title",
                    branch = branch
                )
            } else {
                tr!("git.dialogs.confirm_delete_branch_title", branch = branch)
            },
            Some(if *force {
                tr!("git.dialogs.confirm_force_delete_branch_sub").to_string()
            } else {
                tr!("git.dialogs.confirm_delete_branch_sub").to_string()
            }),
            None,
            None,
            if *force {
                tr!("git.dialogs.delete_anyway")
            } else {
                tr!("git.dialogs.delete")
            },
            true,
        ),
        GitModalDialog::ConfirmHardReset {
            short_hash, branch, ..
        } => (
            tr!(
                "git.dialogs.confirm_hard_reset_title",
                branch = branch,
                short_hash = short_hash
            ),
            Some(tr!("git.dialogs.confirm_hard_reset_sub").to_string()),
            None,
            None,
            tr!("git.dialogs.hard_reset"),
            true,
        ),
        GitModalDialog::ConfirmAbortOperation { operation } => (
            tr!(
                "git.dialogs.confirm_abort_title",
                op = operation.short_name()
            ),
            Some(tr!("git.dialogs.confirm_abort_sub").to_string()),
            None,
            None,
            tr!("git.dialogs.abort"),
            true,
        ),
        GitModalDialog::ConfirmDiscardPaths {
            title,
            detail,
            items,
        } => {
            let all_untracked = !items.is_empty() && items.iter().all(|(_, u)| *u);
            let confirm_lbl = if all_untracked && items.len() > 1 {
                tr!("git.dialogs.delete_all_files")
            } else if all_untracked {
                tr!("git.dialogs.delete")
            } else {
                tr!("git.dialogs.rollback")
            };
            (
                title.clone(),
                Some(detail.clone()),
                None,
                None,
                confirm_lbl,
                true,
            )
        }
        GitModalDialog::ConfirmDropStash { title, .. } => (
            tr!("git.dialogs.confirm_drop_stash_title", title = title),
            Some(tr!("git.dialogs.confirm_drop_stash_sub").to_string()),
            None,
            None,
            tr!("git.dialogs.delete"),
            true,
        ),
        GitModalDialog::ConfirmDropAllStashes { oids } => (
            tr!(
                "git.dialogs.confirm_drop_all_stashes_title",
                count = oids.len()
            ),
            Some(tr!("git.dialogs.confirm_drop_all_stashes_sub").to_string()),
            None,
            None,
            tr!("git.dialogs.delete_all"),
            true,
        ),
        GitModalDialog::ConfirmUndoCommit { subject } => (
            tr!("git.dialogs.confirm_undo_commit_title").to_string(),
            Some(tr!(
                "git.dialogs.confirm_undo_commit_sub",
                subject = subject
            )),
            None,
            None,
            tr!("git.dialogs.undo_commit"),
            false,
        ),
    };

    let card = v_flex()
        .id("git-modal-card")
        .w(px(420.))
        .max_w(px(460.))
        .rounded(px(12.))
        .border_1()
        .border_color(border_color)
        .bg(bg)
        .shadow_lg()
        .p_4()
        .gap_3()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .when(is_danger, |row| {
                            row.child(PinaraIcon::Warning.sized(16.).text_color(danger_fg))
                        })
                        .child(
                            div()
                                .text_size(rems(14. / 16.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(title),
                        ),
                )
                .child(
                    Button::new("git-modal-close")
                        .ghost()
                        .with_size(px(24.))
                        .icon(PinaraIcon::Close)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.git_panel.modal = None;
                            cx.notify();
                        })),
                ),
        )
        .when_some(subtitle, |col, sub| {
            col.child(
                div()
                    .text_size(rems(12. / 16.))
                    .text_color(muted_fg)
                    .child(sub),
            )
        })
        .when_some(primary_label, |col, lbl| {
            col.child(
                v_flex()
                    .w_full()
                    .gap_1()
                    .child(
                        div()
                            .text_size(rems(11.5 / 16.))
                            .text_color(muted_fg)
                            .child(lbl),
                    )
                    .child(Input::new(&wb.git_panel.modal_input_primary).small()),
            )
        })
        .when_some(secondary_label, |col, lbl| {
            col.child(
                v_flex()
                    .w_full()
                    .gap_1()
                    .child(
                        div()
                            .text_size(rems(11.5 / 16.))
                            .text_color(muted_fg)
                            .child(lbl),
                    )
                    .child(Input::new(&wb.git_panel.modal_input_secondary).small()),
            )
        })
        .child(
            h_flex()
                .w_full()
                .pt_1()
                .gap_2()
                .justify_end()
                .child(
                    Button::new("git-modal-cancel")
                        .ghost()
                        .small()
                        .label(tr!("git.dialogs.cancel"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.git_panel.modal = None;
                            cx.notify();
                        })),
                )
                .child({
                    let mut btn = Button::new("git-modal-submit")
                        .small()
                        .label(confirm_label)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.git_submit_modal_dialog(window, cx);
                        }));
                    if is_danger {
                        btn = btn.danger();
                    } else {
                        btn = btn.primary();
                    }
                    btn
                }),
        );

    Some(
        div()
            .id("git-modal-backdrop")
            .absolute()
            .inset_0()
            .bg(theme.background.opacity(0.55))
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.git_panel.modal = None;
                    cx.notify();
                }),
            )
            .child(card)
            .into_any_element(),
    )
}
