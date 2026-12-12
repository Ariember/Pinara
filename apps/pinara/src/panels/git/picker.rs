//! Winc-exact Branch Picker popover (`view/git/picker.rs`):
//! - Embedded top search bar (`搜索或新建分支`)
//! - Quick actions section (`拉取 ↓N`, `推送 ↑M`, `获取`, `新建分支`, `新建工作树`) + divider
//! - Collapsible grouped `/` hierarchical tree: `本地` (open by default), `远程` (collapsed),
//!   `标签` (collapsed), with count pills, current checkmark, tracking counts, row `⋯` menu,
//!   and `新建分支「{query}」` creation row when typing a new branch name.

use gpui_kit::base::Disableable as _;
use gpui_kit::component::{
    ActiveTheme as _, Selectable, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::Input,
    menu::{DropdownMenu as _, PopupMenuItem},
    popover::Popover,
    scroll::ScrollableElement as _,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Anchor, AnyElement, Context, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    px,
};
use pinara_core::{GitBranchInfo, GitBranchTreeRow, GitRepoSnapshot, build_branch_tree_rows, tr};

use crate::app::PinaraWorkbench;
use crate::icons::PinaraIcon;
use crate::panels::git::{GitModalDialog, render_count_pill, render_tracking_counts};

/// Renders a trigger element wrapped in the branch picker Popover.
#[inline(never)]
pub fn render_git_branch_picker_popover(
    id: &'static str,
    anchor: Anchor,
    trigger: impl Selectable + IntoElement + 'static,
    wb: &PinaraWorkbench,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let view = cx.entity();
    let busy = wb.git_panel.loading || wb.git_panel.busy_label.is_some();
    let _ = busy;

    Popover::new(id)
        .anchor(anchor)
        .appearance(true)
        .trigger(trigger)
        .content(move |_, window, cx| {
            let v = view.clone();
            v.update(cx, |this, cx| render_branch_picker_body(this, window, cx))
        })
        .into_any_element()
}

#[inline(never)]
fn render_branch_picker_body(
    wb: &PinaraWorkbench,
    _window: &mut Window,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let ui_font_family = cx.theme().font_family.clone();
    let ui_font_weight = crate::ui::resolved_ui_font_weight(&wb.settings_ui.config);
    let Some(snap) = wb.git_panel.snapshot.as_ref() else {
        return div()
            .p_3()
            .text_xs()
            .font_family(ui_font_family)
            .font_weight(ui_font_weight)
            .child(tr!("git.picker.no_repo"))
            .into_any_element();
    };
    let theme = cx.theme();
    let border_color = theme.border;
    let muted_fg = theme.muted_foreground;
    let accent_bg = theme.sidebar_accent;
    let primary_fg = theme.primary;
    let busy = wb.git_panel.loading || wb.git_panel.busy_label.is_some();
    let has_remote = !snap.remotes.is_empty();
    let has_upstream = snap.upstream.is_some();

    let query = wb
        .git_panel
        .branch_picker_search
        .read(cx)
        .value()
        .to_string();
    let q_lower = query.trim().to_ascii_lowercase();
    let searching = !q_lower.is_empty();

    // Quick actions (matching Winc `GIT_PICKER_ACTION_LIST`)
    let mut actions = v_flex().w_full().gap(px(1.)).py_1();
    actions = actions
        .child(render_picker_action_row(
            "picker-act-pull",
            PinaraIcon::ArrowDown,
            tr!("git.picker.pull"),
            has_upstream && !busy,
            render_tracking_counts(snap.behind, 0, cx),
            cx.listener(|this, _, window, cx| {
                this.git_pull_repo(window, cx);
            }),
            cx,
        ))
        .child(render_picker_action_row(
            "picker-act-push",
            PinaraIcon::ArrowUp,
            if has_upstream {
                tr!("git.picker.push")
            } else {
                tr!("git.picker.publish_branch")
            },
            has_remote && !snap.detached && !busy,
            render_tracking_counts(0, snap.ahead, cx),
            cx.listener(|this, _, window, cx| {
                this.git_push_or_publish_repo(window, cx);
            }),
            cx,
        ))
        .child(render_picker_action_row(
            "picker-act-fetch",
            PinaraIcon::GitSync,
            tr!("git.picker.fetch"),
            has_remote && !busy,
            None,
            cx.listener(|this, _, window, cx| {
                this.git_fetch_repo(window, cx);
            }),
            cx,
        ))
        .child(render_picker_action_row(
            "picker-act-new-branch",
            PinaraIcon::Plus,
            tr!("git.picker.new_branch"),
            !busy,
            None,
            cx.listener(|this, _, window, cx| {
                this.git_open_modal(GitModalDialog::NewBranch { base: None }, window, cx);
            }),
            cx,
        ))
        .child(render_picker_action_row(
            "picker-act-new-worktree",
            PinaraIcon::Worktree,
            tr!("git.picker.new_worktree"),
            !busy,
            None,
            cx.listener(|this, _, window, cx| {
                this.git_open_modal(GitModalDialog::NewWorktree { branch: None }, window, cx);
            }),
            cx,
        ));

    // Filter local / remote branches and tags
    let local_items: Vec<(usize, &str)> = snap
        .branches
        .iter()
        .enumerate()
        .filter(|(_, b)| !b.is_remote)
        .filter(|(_, b)| !searching || b.name.to_ascii_lowercase().contains(&q_lower))
        .map(|(i, b)| (i, b.name.as_str()))
        .collect();

    let single_remote_prefix = if snap.remotes.len() == 1 {
        Some(format!("{}/", snap.remotes[0].name))
    } else {
        None
    };
    let remote_items: Vec<(usize, &str)> = snap
        .branches
        .iter()
        .enumerate()
        .filter(|(_, b)| b.is_remote)
        .filter(|(_, b)| !searching || b.name.to_ascii_lowercase().contains(&q_lower))
        .map(|(i, b)| {
            let disp = single_remote_prefix
                .as_deref()
                .and_then(|pfx| b.name.strip_prefix(pfx))
                .unwrap_or(b.name.as_str());
            (i, disp)
        })
        .collect();

    let tag_items: Vec<(usize, &pinara_core::GitTagInfo)> = snap
        .tags
        .iter()
        .enumerate()
        .filter(|(_, t)| !searching || t.name.to_ascii_lowercase().contains(&q_lower))
        .collect();

    let mut list = v_flex().w_full().gap(px(1.)).py_1();

    // Local group
    if !local_items.is_empty() {
        let local_open = searching || !wb.git_panel.picker_collapsed_groups.contains("local");
        list = list.child(render_picker_group_header(
            "picker-grp-local",
            tr!("git.picker.group_local"),
            local_items.len(),
            local_open,
            "local",
            cx,
        ));
        if local_open {
            let rows = build_branch_tree_rows(
                &local_items,
                "picker-local",
                searching,
                &wb.git_panel.picker_collapsed_folders,
            );
            for (ridx, row) in rows.into_iter().enumerate() {
                list = list.child(render_picker_branch_tree_row(
                    row, snap, ridx, "loc", busy, cx,
                ));
            }
        }
    }

    // Remote group
    if !remote_items.is_empty() {
        let remote_open = searching || !wb.git_panel.picker_collapsed_groups.contains("remote");
        list = list.child(render_picker_group_header(
            "picker-grp-remote",
            tr!("git.picker.group_remote"),
            remote_items.len(),
            remote_open,
            "remote",
            cx,
        ));
        if remote_open {
            let rows = build_branch_tree_rows(
                &remote_items,
                "picker-remote",
                searching,
                &wb.git_panel.picker_collapsed_folders,
            );
            for (ridx, row) in rows.into_iter().enumerate() {
                list = list.child(render_picker_branch_tree_row(
                    row, snap, ridx, "rem", busy, cx,
                ));
            }
        }
    }

    // Tags group
    if !tag_items.is_empty() {
        let tags_open = searching || !wb.git_panel.picker_collapsed_groups.contains("tags");
        list = list.child(render_picker_group_header(
            "picker-grp-tags",
            tr!("git.picker.group_tags"),
            tag_items.len(),
            tags_open,
            "tags",
            cx,
        ));
        if tags_open {
            for &(tidx, tag) in &tag_items {
                let tag_name = tag.name.clone();
                let tag_for_checkout = tag_name.clone();
                let tag_for_menu = tag_name.clone();
                let view = cx.entity();
                list = list.child(
                    h_flex()
                        .id(SharedString::from(format!("picker-tag-{tidx}")))
                        .group(SharedString::from(format!("ptag-{tidx}")))
                        .w_full()
                        .h(px(24.))
                        .pl(px(22.))
                        .pr_1p5()
                        .rounded(px(5.))
                        .gap_1p5()
                        .items_center()
                        .cursor_pointer()
                        .hover(move |s| s.bg(accent_bg))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.git_switch_branch(tag_for_checkout.clone(), window, cx);
                        }))
                        .child(PinaraIcon::Tag.sized(12.).text_color(muted_fg))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(12.))
                                .truncate()
                                .child(tag_name),
                        )
                        .child(
                            div()
                                .text_size(px(10.5))
                                .text_color(muted_fg)
                                .child(tag.relative_date.clone()),
                        )
                        .child(
                            Button::new(SharedString::from(format!("picker-tag-more-{tidx}")))
                                .ghost()
                                .with_size(px(20.))
                                .icon(PinaraIcon::More)
                                .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                                    let v1 = view.clone();
                                    let v2 = view.clone();
                                    let v3 = view.clone();
                                    let t1 = tag_for_menu.clone();
                                    let t2 = tag_for_menu.clone();
                                    let t3 = tag_for_menu.clone();
                                    menu.item(
                                        PopupMenuItem::new(tr!("git.picker.new_branch_from_tag"))
                                            .on_click(move |_, window, cx| {
                                                v1.update(cx, |this, cx| {
                                                    this.git_open_modal(
                                                        GitModalDialog::NewBranch {
                                                            base: Some(t1.clone()),
                                                        },
                                                        window,
                                                        cx,
                                                    );
                                                });
                                            }),
                                    )
                                    .item(
                                        PopupMenuItem::new(tr!("git.picker.copy_tag_name"))
                                            .on_click(move |_, _, cx| {
                                                v2.update(cx, |this, cx| {
                                                    let notice = tr!(
                                                        "git.picker.copied_tag_name",
                                                        tag = t2.as_str()
                                                    );
                                                    this.copy_text_to_clipboard(
                                                        t2.clone(),
                                                        &notice,
                                                        cx,
                                                    );
                                                });
                                            }),
                                    )
                                    .separator()
                                    .item(
                                        PopupMenuItem::new(tr!("git.picker.delete_tag")).on_click(
                                            move |_, window, cx| {
                                                v3.update(cx, |this, cx| {
                                                    this.git_delete_tag_action(
                                                        t3.clone(),
                                                        window,
                                                        cx,
                                                    );
                                                });
                                            },
                                        ),
                                    )
                                }),
                        ),
                );
            }
        }
    }

    // Create branch row when typing a non-existent branch name
    let trimmed_query = query.trim().to_string();
    let exact_exists = snap.branches.iter().any(|b| b.name == trimmed_query);
    if !trimmed_query.is_empty() && !exact_exists && !trimmed_query.starts_with('-') {
        let create_name = trimmed_query.clone();
        list = list.child(
            h_flex()
                .id("picker-create-typed-branch")
                .w_full()
                .h(px(26.))
                .px_2()
                .mt_1()
                .rounded(px(5.))
                .gap_1p5()
                .items_center()
                .cursor_pointer()
                .hover(move |s| s.bg(accent_bg))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.git_create_branch_direct(create_name.clone(), None, window, cx);
                }))
                .child(PinaraIcon::Plus.sized(13.).text_color(primary_fg))
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(primary_fg)
                        .truncate()
                        .child(tr!("git.picker.create_typed_branch", name = trimmed_query)),
                ),
        );
    } else if local_items.is_empty() && remote_items.is_empty() && tag_items.is_empty() {
        list = list.child(
            div()
                .w_full()
                .py_3()
                .px_2()
                .text_xs()
                .text_color(muted_fg)
                .child(tr!("git.picker.no_matching_branches")),
        );
    }

    v_flex()
        .w(px(284.))
        .max_h(px(440.))
        .p(px(6.))
        .font_family(ui_font_family)
        .font_weight(ui_font_weight)
        .child(
            div()
                .w_full()
                .pb_1()
                .child(Input::new(&wb.git_panel.branch_picker_search).xsmall()),
        )
        .when(!searching, |col| {
            col.child(actions)
                .child(div().w_full().h(px(1.)).my(px(2.)).bg(border_color))
        })
        .child(
            v_flex()
                .id("git-branch-picker-scroll")
                .w_full()
                .max_h(px(270.))
                .overflow_y_scrollbar()
                .child(list),
        )
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_picker_action_row(
    id: &'static str,
    icon: PinaraIcon,
    label: &'static str,
    enabled: bool,
    right_extra: Option<AnyElement>,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut gpui_kit::App) + 'static,
    cx: &Context<PinaraWorkbench>,
) -> AnyElement {
    let theme = cx.theme();
    let fg = if enabled {
        theme.foreground
    } else {
        theme.muted_foreground.opacity(0.55)
    };
    let icon_fg = if enabled {
        theme.muted_foreground
    } else {
        theme.muted_foreground.opacity(0.45)
    };
    let accent_bg = theme.sidebar_accent;

    h_flex()
        .id(id)
        .w_full()
        .h(px(24.))
        .px_2()
        .rounded(px(5.))
        .gap_2()
        .items_center()
        .when(enabled, |row| {
            row.cursor_pointer()
                .hover(move |s| s.bg(accent_bg))
                .on_click(on_click)
        })
        .child(icon.sized(13.).text_color(icon_fg))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(12.))
                .text_color(fg)
                .child(label),
        )
        .children(right_extra)
        .into_any_element()
}

fn render_picker_group_header(
    id: &'static str,
    title: &'static str,
    count: usize,
    open: bool,
    group_key: &'static str,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let muted_fg = cx.theme().muted_foreground;
    let accent_bg = cx.theme().sidebar_accent;
    h_flex()
        .id(id)
        .w_full()
        .h(px(24.))
        .px_1p5()
        .rounded(px(5.))
        .gap_1()
        .items_center()
        .cursor_pointer()
        .hover(move |s| s.bg(accent_bg.opacity(0.7)))
        .on_click(cx.listener(move |this, _, _, cx| {
            if !this.git_panel.picker_collapsed_groups.remove(group_key) {
                this.git_panel.picker_collapsed_groups.insert(group_key);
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

#[inline(never)]
fn render_picker_branch_tree_row(
    row: GitBranchTreeRow,
    snap: &GitRepoSnapshot,
    ridx: usize,
    tag: &'static str,
    busy: bool,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let theme = cx.theme();
    let muted_fg = theme.muted_foreground;
    let accent_bg = theme.sidebar_accent;
    let primary_fg = theme.primary;

    match row {
        GitBranchTreeRow::Folder {
            key,
            label,
            depth,
            collapsed,
        } => {
            let indent = px(14. + depth as f32 * 14.);
            let toggle_key = key.clone();
            h_flex()
                .id(SharedString::from(format!("picker-dir-{tag}-{ridx}")))
                .w_full()
                .h(px(24.))
                .pl(indent)
                .pr_1p5()
                .rounded(px(5.))
                .gap_1()
                .items_center()
                .cursor_pointer()
                .hover(move |s| s.bg(accent_bg))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !this.git_panel.picker_collapsed_folders.remove(&toggle_key) {
                        this.git_panel
                            .picker_collapsed_folders
                            .insert(toggle_key.clone());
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
                    .sized(13.)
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
        GitBranchTreeRow::Branch {
            index,
            label,
            depth,
        } => {
            let Some(branch) = snap.branches.get(index) else {
                return div().into_any_element();
            };
            render_picker_branch_leaf(branch, label, depth, ridx, tag, busy, primary_fg, cx)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_picker_branch_leaf(
    branch: &GitBranchInfo,
    label: String,
    depth: usize,
    ridx: usize,
    tag: &'static str,
    busy: bool,
    primary_fg: gpui_kit::Hsla,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let muted_fg = cx.theme().muted_foreground;
    let accent_bg = cx.theme().sidebar_accent;
    let indent = px(14. + depth as f32 * 14.);
    let full_name = branch.name.clone();
    let is_current = branch.is_current;
    let is_remote = branch.is_remote;
    let tracking = render_tracking_counts(branch.behind, branch.ahead, cx);
    let meta_text = if is_current {
        tr!("git.picker.current").to_string()
    } else if !branch.relative_date.is_empty() {
        branch.relative_date.clone()
    } else {
        branch.upstream.clone().unwrap_or_default()
    };

    let name_switch = full_name.clone();
    let name_menu = full_name.clone();
    let view = cx.entity();

    h_flex()
        .id(SharedString::from(format!("picker-br-{tag}-{ridx}")))
        .w_full()
        .h(px(24.))
        .pl(indent)
        .pr_1()
        .rounded(px(5.))
        .gap_1p5()
        .items_center()
        .cursor_pointer()
        .hover(move |s| s.bg(accent_bg))
        .on_click(cx.listener(move |this, _, window, cx| {
            if !is_current {
                this.git_switch_branch(name_switch.clone(), window, cx);
            }
        }))
        .child(if is_current {
            PinaraIcon::Check.sized(12.).text_color(primary_fg)
        } else {
            PinaraIcon::GitBranch.sized(12.).text_color(muted_fg)
        })
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(12.))
                .when(is_current, |d| d.font_weight(FontWeight::MEDIUM))
                .truncate()
                .child(label),
        )
        .children(tracking)
        .when(!meta_text.is_empty(), |row| {
            row.child(
                div()
                    .text_size(px(10.5))
                    .text_color(if is_current { primary_fg } else { muted_fg })
                    .child(meta_text),
            )
        })
        .child(
            Button::new(SharedString::from(format!("picker-br-more-{tag}-{ridx}")))
                .ghost()
                .with_size(px(20.))
                .disabled(busy)
                .icon(PinaraIcon::More)
                .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                    let v = view.clone();
                    let n = name_menu.clone();
                    if !is_current {
                        let v_co = v.clone();
                        let n_co = n.clone();
                        menu = menu.item(PopupMenuItem::new(tr!("git.picker.checkout")).on_click(
                            move |_, window, cx| {
                                v_co.update(cx, |this, cx| {
                                    this.git_switch_branch(n_co.clone(), window, cx);
                                });
                            },
                        ));
                    }
                    let v_wt = v.clone();
                    let n_wt = n.clone();
                    let v_new = v.clone();
                    let n_new = n.clone();
                    menu = menu
                        .item(
                            PopupMenuItem::new(tr!("git.picker.checkout_in_worktree")).on_click(
                                move |_, window, cx| {
                                    v_wt.update(cx, |this, cx| {
                                        this.git_open_modal(
                                            GitModalDialog::NewWorktree {
                                                branch: Some(n_wt.clone()),
                                            },
                                            window,
                                            cx,
                                        );
                                    });
                                },
                            ),
                        )
                        .item(
                            PopupMenuItem::new(tr!("git.picker.new_branch_from_branch")).on_click(
                                move |_, window, cx| {
                                    v_new.update(cx, |this, cx| {
                                        this.git_open_modal(
                                            GitModalDialog::NewBranch {
                                                base: Some(n_new.clone()),
                                            },
                                            window,
                                            cx,
                                        );
                                    });
                                },
                            ),
                        );
                    if !is_current {
                        let v_merge = v.clone();
                        let n_merge = n.clone();
                        let v_rebase = v.clone();
                        let n_rebase = n.clone();
                        menu =
                            menu.separator()
                                .item(
                                    PopupMenuItem::new(tr!("git.picker.merge_into_current"))
                                        .on_click(move |_, window, cx| {
                                            v_merge.update(cx, |this, cx| {
                                                this.git_merge_branch_action(
                                                    n_merge.clone(),
                                                    window,
                                                    cx,
                                                );
                                            });
                                        }),
                                )
                                .item(
                                    PopupMenuItem::new(tr!("git.picker.rebase_current_onto"))
                                        .on_click(move |_, window, cx| {
                                            v_rebase.update(cx, |this, cx| {
                                                this.git_rebase_onto_action(
                                                    n_rebase.clone(),
                                                    window,
                                                    cx,
                                                );
                                            });
                                        }),
                                );
                    }
                    menu = menu.separator();
                    if !is_remote {
                        let v_ren = v.clone();
                        let n_ren = n.clone();
                        menu = menu.item(
                            PopupMenuItem::new(tr!("git.picker.rename_branch_ellipsis")).on_click(
                                move |_, window, cx| {
                                    v_ren.update(cx, |this, cx| {
                                        this.git_open_modal(
                                            GitModalDialog::RenameBranch {
                                                old_name: n_ren.clone(),
                                            },
                                            window,
                                            cx,
                                        );
                                    });
                                },
                            ),
                        );
                    }
                    let v_cp = v.clone();
                    let n_cp = n.clone();
                    menu = menu.item(
                        PopupMenuItem::new(tr!("git.picker.copy_branch_name")).on_click(
                            move |_, _, cx| {
                                v_cp.update(cx, |this, cx| {
                                    let notice = tr!(
                                        "git.picker.copied_branch_name",
                                        branch = n_cp.as_str()
                                    );
                                    this.copy_text_to_clipboard(n_cp.clone(), &notice, cx);
                                });
                            },
                        ),
                    );
                    if !is_current && !is_remote {
                        let v_del = v.clone();
                        let n_del = n.clone();
                        menu = menu.separator().item(
                            PopupMenuItem::new(tr!("git.picker.delete_branch")).on_click(
                                move |_, window, cx| {
                                    v_del.update(cx, |this, cx| {
                                        this.git_open_modal(
                                            GitModalDialog::ConfirmDeleteBranch {
                                                branch: n_del.clone(),
                                                force: false,
                                            },
                                            window,
                                            cx,
                                        );
                                    });
                                },
                            ),
                        );
                    }
                    menu
                }),
        )
        .into_any_element()
}
