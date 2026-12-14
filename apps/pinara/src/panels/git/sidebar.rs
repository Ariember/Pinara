//! Winc-exact Git Sidebar Commit View (`view/git/commit/`).

use gpui_kit::base::Disableable as _;
use gpui_kit::component::{
    ActiveTheme as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    h_flex,
    input::Textarea,
    menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenuItem},
    scroll::ScrollableElement as _,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Anchor, AnyElement, Context, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    px,
};
use pinara_core::{
    GitChangeKind, GitCommitGroup, GitCommitSort, GitCommitTreeRow, GitFileEntry, GitOperationKind,
    GitRepoSnapshot, GitStashInfo, GitSyncState, GitWorktreeInfo, build_commit_rows,
    commit_message_hint, tr,
};
use pinara_engine::git::GitPullMode;

use crate::app::PinaraWorkbench;
use crate::icons::PinaraIcon;
use crate::motion;
use crate::panels::git::picker::render_git_branch_picker_popover;
use crate::panels::git::{
    GitModalDialog, git_status_color, render_count_pill, render_line_stats, render_tracking_counts,
};
use crate::ui;

const ROW_H: f32 = 24.0;

#[inline(never)]
pub fn render_git_sidebar_view(
    wb: &PinaraWorkbench,
    window: &mut Window,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    if !wb.settings_ui.config.git_enabled {
        return render_git_disabled_view(cx);
    }

    if wb.workspace.is_some() && !wb.workspace_git_enabled() {
        return ui::empty_state(
            tr!("panels.trust.tag_restricted"),
            tr!("git.panel.requires_trust"),
            Button::new("git-manage-trust")
                .small()
                .label(tr!("panels.trust.title_manage"))
                .on_click(cx.listener(|wb, _, _, cx| wb.open_workspace_trust_modal(cx))),
            cx,
        );
    }
    let git = &wb.git_panel;
    let header = render_git_header_row(wb, cx);

    let Some(snap) = git.snapshot.as_ref() else {
        let body = render_git_no_repo_body(wb, cx);
        return v_flex()
            .w_full()
            .flex_1()
            .min_h_0()
            .child(header)
            .child(body)
            .into_any_element();
    };

    let busy = git.loading || git.busy_label.is_some();
    let context_row = render_git_context_row(wb, snap, busy, cx);
    let op_banner = render_git_operation_banner(snap, busy, cx);
    let changes_area = render_git_changes_area(wb, snap, busy, cx);
    let worktrees_drawer = render_git_worktrees_drawer(wb, snap, busy, window, cx);
    let stashes_drawer = render_git_stashes_drawer(wb, snap, busy, window, cx);
    let compose_card = render_git_compose_card(wb, snap, busy, cx);
    let undo_bar = render_git_undo_bar(snap, busy, compose_card.is_some(), cx);

    v_flex()
        .w_full()
        .flex_1()
        .min_h_0()
        .child(header)
        .child(context_row)
        .children(op_banner)
        .child(changes_area)
        .children(worktrees_drawer)
        .children(stashes_drawer)
        .children(compose_card)
        .children(undo_bar)
        .into_any_element()
}

#[inline(never)]
fn render_git_disabled_view(cx: &mut Context<PinaraWorkbench>) -> AnyElement {
    ui::empty_state(
        tr!("git.panel.disabled_title"),
        tr!("git.panel.disabled_desc"),
        Button::new("git-open-modules")
            .primary()
            .small()
            .label(tr!("git.panel.open_modules_settings"))
            .on_click(cx.listener(|this, _, window, cx| {
                this.open_settings_modal(
                    Some(crate::panels::settings::SettingsPage::Modules),
                    window,
                    cx,
                );
            })),
        cx,
    )
}

#[inline(never)]
fn render_git_header_row(wb: &PinaraWorkbench, cx: &mut Context<PinaraWorkbench>) -> AnyElement {
    let git = &wb.git_panel;
    let busy = git.loading || git.busy_label.is_some();
    let has_repo = git.snapshot.is_some();
    let project_name = wb
        .workspace
        .as_ref()
        .map(|w| w.root_name.clone())
        .unwrap_or_else(|| tr!("git.panel.no_folder_opened").to_string());
    let has_workspace = wb.workspace.is_some();
    let muted_fg = cx.theme().muted_foreground;
    let staging_area = wb.settings_ui.config.git_staging_area;
    let show_line_counts = wb.settings_ui.config.git_show_line_counts;
    let current_sort = git.sort;
    let active_op = git.snapshot.as_ref().and_then(|s| s.operation);
    let has_remotes = git.snapshot.as_ref().is_some_and(|s| !s.remotes.is_empty());
    let remotes = git
        .snapshot
        .as_ref()
        .map(|s| s.remotes.clone())
        .unwrap_or_default();
    let has_changes = git
        .snapshot
        .as_ref()
        .is_some_and(|s| s.total_change_count() > 0);
    let has_untracked = git
        .snapshot
        .as_ref()
        .is_some_and(|s| s.entries.iter().any(GitFileEntry::is_untracked));
    let can_undo = git
        .snapshot
        .as_ref()
        .and_then(|s| s.undoable_last_commit())
        .is_some();
    let view = cx.entity();
    let view_project_menu = view.clone();

    let project_btn = div().min_w_0().overflow_hidden().child(
        Button::new("git-header-project")
            .ghost()
            .small()
            .compact()
            .max_w_full()
            .justify_start()
            .child(
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .min_w_0()
                    .max_w_full()
                    .when(has_workspace, |row| {
                        row.child(ui::project_avatar(&project_name, false, cx))
                    })
                    .when(!has_workspace, |row| {
                        row.child(
                            PinaraIcon::FolderOpen
                                .sized(15.)
                                .text_color(muted_fg)
                                .into_any_element(),
                        )
                    })
                    .child(
                        div()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .truncate()
                            .child(project_name),
                    )
                    .child(PinaraIcon::ChevronDown.sized(11.).text_color(muted_fg)),
            )
            .dropdown_menu_with_anchor(Anchor::TopLeft, move |menu, window, cx| {
                crate::app::project_menu::build_project_switcher_menu(
                    view_project_menu.clone(),
                    menu,
                    window,
                    cx,
                )
            }),
    );

    let more_btn = Button::new("git-header-more")
        .ghost()
        .with_size(px(ui::ICON_BTN_TOOLBAR))
        .icon(PinaraIcon::More)
        .tooltip(tr!("git.panel.more_git_actions"))
        .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, window, cx| {
            let v = view.clone();
            if let Some(op) = active_op {
                let v_cont = v.clone();
                let v_skip = v.clone();
                let v_abort = v.clone();
                menu = menu
                    .item(
                        PopupMenuItem::new(op.continue_button_label())
                            .disabled(busy)
                            .on_click(move |_, window, cx| {
                                v_cont.update(cx, |this, cx| {
                                    this.git_operation_continue_action(op, window, cx);
                                });
                            }),
                    )
                    .when(!matches!(op, GitOperationKind::Merge), |m| {
                        m.item(
                            PopupMenuItem::new(tr!("git.panel.skip_commit"))
                                .disabled(busy)
                                .on_click(move |_, window, cx| {
                                    v_skip.update(cx, |this, cx| {
                                        this.git_operation_skip_action(op, window, cx);
                                    });
                                }),
                        )
                    })
                    .item(
                        PopupMenuItem::new(tr!("git.panel.abort_op", op = op.short_name()))
                            .disabled(busy)
                            .on_click(move |_, window, cx| {
                                v_abort.update(cx, |this, cx| {
                                    this.git_open_modal(
                                        GitModalDialog::ConfirmAbortOperation { operation: op },
                                        window,
                                        cx,
                                    );
                                });
                            }),
                    )
                    .separator();
            }

            if has_repo {
                let v_pull = v.clone();
                let v_pull_rb = v.clone();
                let v_push = v.clone();
                let v_fetch = v.clone();
                let v_stash = v.clone();
                menu = menu
                    .item(
                        PopupMenuItem::new(tr!("git.panel.pull"))
                            .disabled(busy || !has_remotes)
                            .on_click(move |_, window, cx| {
                                v_pull.update(cx, |this, cx| this.git_pull_repo(window, cx));
                            }),
                    )
                    .item(
                        PopupMenuItem::new(tr!("git.panel.pull_rebase"))
                            .disabled(busy || !has_remotes)
                            .on_click(move |_, window, cx| {
                                v_pull_rb.update(cx, |this, cx| {
                                    this.git_pull_with_mode_action(GitPullMode::Rebase, window, cx);
                                });
                            }),
                    )
                    .item(
                        PopupMenuItem::new(tr!("git.panel.push"))
                            .disabled(busy || !has_remotes)
                            .on_click(move |_, window, cx| {
                                v_push.update(cx, |this, cx| {
                                    this.git_push_or_publish_repo(window, cx)
                                });
                            }),
                    )
                    .item(
                        PopupMenuItem::new(tr!("git.panel.fetch"))
                            .disabled(busy || !has_remotes)
                            .on_click(move |_, window, cx| {
                                v_fetch.update(cx, |this, cx| this.git_fetch_repo(window, cx));
                            }),
                    )
                    .separator()
                    .item(
                        PopupMenuItem::new(tr!("git.panel.stash_changes_ellipsis"))
                            .disabled(busy || !has_changes)
                            .on_click(move |_, window, cx| {
                                v_stash.update(cx, |this, cx| {
                                    this.git_open_modal(
                                        GitModalDialog::StashPush { paths: None },
                                        window,
                                        cx,
                                    );
                                });
                            }),
                    );

                // Remotes submenu
                let v_rem = v.clone();
                let remotes_clone = remotes.clone();
                menu = menu.submenu(
                    tr!("git.panel.remotes"),
                    window,
                    cx,
                    move |mut sub, _, _| {
                        let v_add = v_rem.clone();
                        sub = sub.item(
                            PopupMenuItem::new(tr!("git.panel.add_remote_ellipsis")).on_click(
                                move |_, window, cx| {
                                    v_add.update(cx, |this, cx| {
                                        this.git_open_modal(GitModalDialog::AddRemote, window, cx);
                                    });
                                },
                            ),
                        );
                        if !remotes_clone.is_empty() {
                            sub = sub.separator();
                            for r in &remotes_clone {
                                let name = r.name.clone();
                                let url = r.url.clone();
                                let v_rm = v_rem.clone();
                                let rm_name = name.clone();
                                sub = sub.item(
                                    PopupMenuItem::new(tr!(
                                        "git.panel.remove_remote_item",
                                        name = name.as_str(),
                                        url = url.as_str()
                                    ))
                                    .on_click(
                                        move |_, window, cx| {
                                            v_rm.update(cx, |this, cx| {
                                                this.git_remove_remote_action(
                                                    rm_name.clone(),
                                                    window,
                                                    cx,
                                                );
                                            });
                                        },
                                    ),
                                );
                            }
                        }
                        sub
                    },
                );

                // Submenus: 提交 / 更改 / 分支 / 标签 / 工作树 / 仓库
                let v_commit_sub = v.clone();
                menu = menu.separator().submenu(
                    tr!("git.panel.commit"),
                    window,
                    cx,
                    move |sub, _, _| {
                        let v1 = v_commit_sub.clone();
                        let v2 = v_commit_sub.clone();
                        let v3 = v_commit_sub.clone();
                        let v4 = v_commit_sub.clone();
                        let v5 = v_commit_sub.clone();
                        sub.item(
                            PopupMenuItem::new(tr!("git.panel.commit"))
                                .disabled(busy)
                                .on_click(move |_, window, cx| {
                                    v1.update(cx, |this, cx| {
                                        this.git_commit_from_sidebar(false, false, window, cx);
                                    });
                                }),
                        )
                        .item(
                            PopupMenuItem::new(tr!("git.panel.commit_and_push_ellipsis"))
                                .disabled(busy || !has_remotes)
                                .on_click(move |_, window, cx| {
                                    v2.update(cx, |this, cx| {
                                        this.git_commit_from_sidebar(true, false, window, cx);
                                    });
                                }),
                        )
                        .item(
                            PopupMenuItem::new(tr!("git.panel.commit_and_sync_ellipsis"))
                                .disabled(busy || !has_remotes)
                                .on_click(move |_, window, cx| {
                                    v3.update(cx, |this, cx| {
                                        this.git_commit_from_sidebar(true, true, window, cx);
                                    });
                                }),
                        )
                        .separator()
                        .item(
                            PopupMenuItem::new(tr!("git.panel.amend_last_commit"))
                                .disabled(busy)
                                .on_click(move |_, window, cx| {
                                    v4.update(cx, |this, cx| this.git_toggle_amend(window, cx));
                                }),
                        )
                        .item(
                            PopupMenuItem::new(tr!("git.panel.undo_last_commit_ellipsis"))
                                .disabled(busy || !can_undo)
                                .on_click(move |_, window, cx| {
                                    v5.update(cx, |this, cx| {
                                        this.git_request_undo_last_commit(window, cx);
                                    });
                                }),
                        )
                    },
                );

                let v_changes_sub = v.clone();
                menu = menu.submenu(
                    tr!("git.panel.changes"),
                    window,
                    cx,
                    move |mut sub, _, _| {
                        if staging_area {
                            let v_sa = v_changes_sub.clone();
                            let v_ua = v_changes_sub.clone();
                            sub = sub
                                .item(
                                    PopupMenuItem::new(tr!("git.panel.stage_all"))
                                        .disabled(busy || !has_changes)
                                        .on_click(move |_, window, cx| {
                                            v_sa.update(cx, |this, cx| {
                                                this.git_stage_all_changes(window, cx);
                                            });
                                        }),
                                )
                                .item(
                                    PopupMenuItem::new(tr!("git.panel.unstage_all"))
                                        .disabled(busy || !has_changes)
                                        .on_click(move |_, window, cx| {
                                            v_ua.update(cx, |this, cx| {
                                                this.git_unstage_all_changes(window, cx);
                                            });
                                        }),
                                );
                        } else {
                            let v_ca = v_changes_sub.clone();
                            let v_ua = v_changes_sub.clone();
                            sub = sub
                                .item(
                                    PopupMenuItem::new(tr!("git.panel.check_all"))
                                        .disabled(!has_changes)
                                        .on_click(move |_, _, cx| {
                                            v_ca.update(cx, |this, cx| {
                                                this.git_check_all(true, cx)
                                            });
                                        }),
                                )
                                .item(
                                    PopupMenuItem::new(tr!("git.panel.uncheck_all"))
                                        .disabled(!has_changes)
                                        .on_click(move |_, _, cx| {
                                            v_ua.update(cx, |this, cx| {
                                                this.git_check_all(false, cx)
                                            });
                                        }),
                                );
                        }
                        let v_du = v_changes_sub.clone();
                        let v_da = v_changes_sub.clone();
                        sub.separator()
                            .item(
                                PopupMenuItem::new(tr!("git.panel.delete_all_untracked_ellipsis"))
                                    .disabled(busy || !has_untracked)
                                    .on_click(move |_, window, cx| {
                                        v_du.update(cx, |this, cx| {
                                            this.git_request_delete_all_untracked(window, cx);
                                        });
                                    }),
                            )
                            .item(
                                PopupMenuItem::new(tr!("git.panel.discard_all_ellipsis"))
                                    .disabled(busy || !has_changes)
                                    .on_click(move |_, window, cx| {
                                        v_da.update(cx, |this, cx| {
                                            this.git_request_discard_all(window, cx);
                                        });
                                    }),
                            )
                    },
                );

                let v_br_sub = v.clone();
                menu = menu.submenu(
                    tr!("git.panel.branches_tags_worktrees"),
                    window,
                    cx,
                    move |sub, _, _| {
                        let v1 = v_br_sub.clone();
                        let v2 = v_br_sub.clone();
                        let v3 = v_br_sub.clone();
                        let v4 = v_br_sub.clone();
                        let v5 = v_br_sub.clone();
                        sub.item(
                            PopupMenuItem::new(tr!("git.panel.new_branch_ellipsis")).on_click(
                                move |_, window, cx| {
                                    v1.update(cx, |this, cx| {
                                        this.git_open_modal(
                                            GitModalDialog::NewBranch { base: None },
                                            window,
                                            cx,
                                        );
                                    });
                                },
                            ),
                        )
                        .item(
                            PopupMenuItem::new(tr!("git.panel.new_tag_ellipsis")).on_click(
                                move |_, window, cx| {
                                    v2.update(cx, |this, cx| {
                                        this.git_open_modal(
                                            GitModalDialog::NewTag { target_oid: None },
                                            window,
                                            cx,
                                        );
                                    });
                                },
                            ),
                        )
                        .separator()
                        .item(
                            PopupMenuItem::new(tr!("git.panel.new_worktree_ellipsis")).on_click(
                                move |_, window, cx| {
                                    v3.update(cx, |this, cx| {
                                        this.git_open_modal(
                                            GitModalDialog::NewWorktree { branch: None },
                                            window,
                                            cx,
                                        );
                                    });
                                },
                            ),
                        )
                        .item(
                            PopupMenuItem::new(tr!("git.panel.prune_worktrees")).on_click(
                                move |_, window, cx| {
                                    v4.update(cx, |this, cx| {
                                        this.git_prune_worktrees_action(window, cx)
                                    });
                                },
                            ),
                        )
                        .separator()
                        .item(
                            PopupMenuItem::new(tr!("git.panel.clone_repo_ellipsis")).on_click(
                                move |_, window, cx| {
                                    v5.update(cx, |this, cx| {
                                        this.git_open_modal(GitModalDialog::CloneRepo, window, cx);
                                    });
                                },
                            ),
                        )
                    },
                );

                // 显示与排序 submenu
                let v_view = v.clone();
                menu = menu.separator().submenu(
                    tr!("git.panel.view_and_sort"),
                    window,
                    cx,
                    move |mut sub, _, _| {
                        let v_cl = v_view.clone();
                        let v_st = v_view.clone();
                        let v_lc = v_view.clone();
                        let v_exp = v_view.clone();
                        let v_col = v_view.clone();
                        sub = ui::choice_menu(sub)
                            .item(
                                PopupMenuItem::new(tr!("git.panel.mode_changelist"))
                                    .checked(!staging_area)
                                    .on_click(move |_, window, cx| {
                                        v_cl.update(cx, |this, cx| {
                                            this.update_app_settings(
                                                |s| s.git_staging_area = false,
                                                window,
                                                cx,
                                            );
                                        });
                                    }),
                            )
                            .item(
                                PopupMenuItem::new(tr!("git.panel.mode_staging_area"))
                                    .checked(staging_area)
                                    .on_click(move |_, window, cx| {
                                        v_st.update(cx, |this, cx| {
                                            this.update_app_settings(
                                                |s| s.git_staging_area = true,
                                                window,
                                                cx,
                                            );
                                        });
                                    }),
                            )
                            .separator();

                        for s in GitCommitSort::ALL {
                            let vs = v_view.clone();
                            sub = sub.item(
                                PopupMenuItem::new(s.label())
                                    .checked(current_sort == s)
                                    .on_click(move |_, _, cx| {
                                        vs.update(cx, |this, cx| {
                                            this.git_panel.sort = s;
                                            cx.notify();
                                        });
                                    }),
                            );
                        }

                        sub.separator()
                            .item(
                                PopupMenuItem::new(tr!("git.panel.show_line_counts"))
                                    .checked(show_line_counts)
                                    .on_click(move |_, window, cx| {
                                        v_lc.update(cx, |this, cx| {
                                            this.update_app_settings(
                                                |s| {
                                                    s.git_show_line_counts = !s.git_show_line_counts
                                                },
                                                window,
                                                cx,
                                            );
                                        });
                                    }),
                            )
                            .separator()
                            .item(PopupMenuItem::new(tr!("git.panel.expand_all")).on_click(
                                move |_, _, cx| {
                                    v_exp.update(cx, |this, cx| {
                                        this.git_collapse_or_expand_all(false, cx)
                                    });
                                },
                            ))
                            .item(PopupMenuItem::new(tr!("git.panel.collapse_all")).on_click(
                                move |_, _, cx| {
                                    v_col.update(cx, |this, cx| {
                                        this.git_collapse_or_expand_all(true, cx)
                                    });
                                },
                            ))
                    },
                );

                let v_log = v.clone();
                let v_out = v.clone();
                menu = menu
                    .separator()
                    .item(PopupMenuItem::new(tr!("git.panel.show_git_log")).on_click(
                        move |_, window, cx| {
                            v_log.update(cx, |this, cx| this.open_git_log_view(None, window, cx));
                        },
                    ))
                    .item(PopupMenuItem::new(tr!("git.panel.show_output")).on_click(
                        move |_, window, cx| {
                            v_out.update(cx, |this, cx| this.open_git_output_tab(window, cx));
                        },
                    ));
            } else {
                let v_init = v.clone();
                let v_clone = v.clone();
                menu = menu
                    .item(
                        PopupMenuItem::new(tr!("git.panel.init_repo"))
                            .disabled(busy || !has_workspace)
                            .on_click(move |_, window, cx| {
                                v_init.update(cx, |this, cx| {
                                    this.git_init_workspace_repo(window, cx)
                                });
                            }),
                    )
                    .item(
                        PopupMenuItem::new(tr!("git.panel.clone_repo_ellipsis"))
                            .disabled(busy)
                            .on_click(move |_, window, cx| {
                                v_clone.update(cx, |this, cx| {
                                    this.git_open_modal(GitModalDialog::CloneRepo, window, cx);
                                });
                            }),
                    );
            }
            menu
        });

    h_flex()
        .w_full()
        .h(px(32.))
        .px_2()
        .gap_1()
        .items_center()
        .justify_between()
        .flex_shrink_0()
        .child(project_btn)
        .child(
            h_flex()
                .gap(px(1.))
                .items_center()
                .flex_shrink_0()
                .child(
                    Button::new("git-header-log")
                        .ghost()
                        .with_size(px(ui::ICON_BTN_TOOLBAR))
                        .disabled(!has_repo)
                        .icon(PinaraIcon::History)
                        .tooltip(tr!("git.panel.show_git_log"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.toggle_git_log_view(window, cx);
                        })),
                )
                .child(
                    Button::new("git-header-refresh")
                        .ghost()
                        .with_size(px(ui::ICON_BTN_TOOLBAR))
                        .disabled(busy)
                        .icon(PinaraIcon::Refresh)
                        .tooltip(tr!("git.panel.refresh_git_status"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.refresh_git_status(window, cx);
                        })),
                )
                .child(
                    Button::new("git-header-collapse-all")
                        .ghost()
                        .with_size(px(ui::ICON_BTN_TOOLBAR))
                        .disabled(!has_repo)
                        .icon(PinaraIcon::CollapseAll)
                        .tooltip(tr!("git.panel.collapse_all"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.git_collapse_or_expand_all(true, cx);
                        })),
                )
                .child(more_btn),
        )
        .into_any_element()
}

#[inline(never)]
fn render_git_context_row(
    wb: &PinaraWorkbench,
    snap: &GitRepoSnapshot,
    busy: bool,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let theme = cx.theme();
    let muted_fg = theme.muted_foreground;
    let primary_fg = theme.primary;
    let accent_bg = theme.sidebar_accent;
    let branch_label = snap.branch_display();
    let sync_state = snap.sync_state();
    let clean = snap.total_change_count() == 0;

    let branch_trigger = Button::new("git-context-branch-btn")
        .ghost()
        .xsmall()
        .compact()
        .child(
            h_flex()
                .min_w_0()
                .gap_1()
                .items_center()
                .child(PinaraIcon::GitBranch.sized(12.5).text_color(muted_fg))
                .child(
                    div()
                        .text_size(px(12.))
                        .font_weight(FontWeight::MEDIUM)
                        .truncate()
                        .child(branch_label),
                )
                .child(PinaraIcon::ChevronDown.sized(10.).text_color(muted_fg)),
        );

    let branch_picker = render_git_branch_picker_popover(
        "git-sidebar-branch-picker",
        Anchor::TopLeft,
        branch_trigger,
        wb,
        cx,
    );

    // Right-aligned smart Sync Control
    let sync_control = if sync_state != GitSyncState::NoRemote || busy {
        let (action_label, icon, pending, tooltip): (
            Option<&'static str>,
            PinaraIcon,
            bool,
            String,
        ) = match sync_state {
            GitSyncState::Publish => (
                (!clean).then_some(tr!("git.panel.publish_branch")),
                PinaraIcon::ArrowUp,
                true,
                tr!("git.panel.tooltip_publish_branch").to_string(),
            ),
            GitSyncState::Push(a) => (
                (!clean).then_some(tr!("git.panel.push")),
                PinaraIcon::ArrowUp,
                true,
                tr!("git.panel.tooltip_push_commits", count = a),
            ),
            GitSyncState::Pull(b) => (
                (!clean).then_some(tr!("git.panel.pull")),
                PinaraIcon::ArrowDown,
                true,
                tr!("git.panel.tooltip_pull_commits", count = b),
            ),
            GitSyncState::Both { ahead, behind } => (
                (!clean).then_some(tr!("git.panel.sync")),
                PinaraIcon::GitSync,
                true,
                tr!(
                    "git.panel.tooltip_sync_commits",
                    behind = behind,
                    ahead = ahead
                ),
            ),
            GitSyncState::InSync => (
                None,
                PinaraIcon::GitSync,
                false,
                match snap.upstream.as_deref() {
                    Some(up) => tr!("git.panel.tooltip_fetch_in_sync", upstream = up),
                    None => tr!("git.panel.tooltip_fetch").to_string(),
                },
            ),
            GitSyncState::NoRemote => (
                None,
                PinaraIcon::GitSync,
                false,
                tr!("git.panel.busy_sync").to_string(),
            ),
        };
        let ink = if busy {
            muted_fg
        } else if pending {
            primary_fg
        } else {
            muted_fg
        };
        let counts = render_tracking_counts(snap.behind, snap.ahead, cx);

        Some(
            h_flex()
                .id("git-context-sync-btn")
                .h(px(24.))
                .px_1p5()
                .rounded(px(5.))
                .gap_1()
                .items_center()
                .flex_shrink_0()
                .when(!busy, |row| {
                    row.cursor_pointer()
                        .hover(move |s| s.bg(accent_bg))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.git_smart_sync_repo(window, cx);
                        }))
                })
                .tooltip(move |window, cx| {
                    gpui_kit::component::tooltip::Tooltip::new(tooltip.clone()).build(window, cx)
                })
                .children(counts)
                .when_some(action_label, |row, lbl| {
                    row.child(div().text_size(px(11.5)).text_color(ink).child(lbl))
                })
                .child(icon.sized(13.).text_color(ink)),
        )
    } else {
        None
    };

    h_flex()
        .w_full()
        .h(px(26.))
        .px_2()
        .gap_1()
        .items_center()
        .justify_between()
        .flex_shrink_0()
        .child(div().flex_1().min_w_0().child(branch_picker))
        .children(sync_control)
        .into_any_element()
}

#[inline(never)]
fn render_git_operation_banner(
    snap: &GitRepoSnapshot,
    busy: bool,
    cx: &mut Context<PinaraWorkbench>,
) -> Option<AnyElement> {
    let op = snap.operation?;
    let unresolved = snap.conflicted_count();
    let tint = if unresolved > 0 {
        cx.theme().danger
    } else {
        cx.theme().primary
    };
    let text = op.banner_text(unresolved, unresolved > 0);

    Some(
        h_flex()
            .w_full()
            .px_2()
            .pt_1()
            .flex_shrink_0()
            .child(
                h_flex()
                    .w_full()
                    .h(px(28.))
                    .px_2()
                    .rounded(px(6.))
                    .bg(tint.opacity(0.12))
                    .gap_1p5()
                    .items_center()
                    .justify_between()
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1p5()
                            .items_center()
                            .when(unresolved > 0, |row| {
                                row.child(PinaraIcon::Warning.sized(13.).text_color(tint))
                            })
                            .child(div().text_size(px(11.5)).truncate().child(text)),
                    )
                    .child(
                        Button::new("git-op-abort-btn")
                            .ghost()
                            .xsmall()
                            .disabled(busy)
                            .label(tr!("git.panel.abort"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.git_open_modal(
                                    GitModalDialog::ConfirmAbortOperation { operation: op },
                                    window,
                                    cx,
                                );
                            })),
                    ),
            )
            .into_any_element(),
    )
}

#[inline(never)]
fn render_git_no_repo_body(wb: &PinaraWorkbench, cx: &mut Context<PinaraWorkbench>) -> AnyElement {
    let git = &wb.git_panel;
    let muted_fg = cx.theme().muted_foreground;
    let busy = git.loading || git.busy_label.is_some();
    let has_workspace = wb.workspace.is_some();

    if git.loading {
        return div()
            .w_full()
            .flex_1()
            .px_4()
            .py_6()
            .text_xs()
            .text_color(muted_fg)
            .child(tr!("git.panel.loading_repo_status"))
            .into_any_element();
    }

    if git.error.is_some() {
        return div().flex_1().into_any_element();
    }

    // No-repository empty state: stacked Primary "初始化仓库" + Normal "克隆仓库…"
    v_flex()
        .w_full()
        .flex_1()
        .items_center()
        .justify_center()
        .px_5()
        .gap_2()
        .child(
            PinaraIcon::GitBranch
                .sized(24.)
                .text_color(muted_fg.opacity(0.6)),
        )
        .child(
            div()
                .text_size(px(13.))
                .font_weight(FontWeight::MEDIUM)
                .child(tr!("git.panel.not_git_repo_title")),
        )
        .child(
            div()
                .text_size(px(11.5))
                .text_color(muted_fg)
                .text_center()
                .child(tr!("git.panel.not_git_repo_desc")),
        )
        .child(
            v_flex()
                .w(px(164.))
                .pt_2()
                .gap_1p5()
                .child(
                    Button::new("git-init-repo-btn")
                        .primary()
                        .small()
                        .w_full()
                        .disabled(busy || !has_workspace)
                        .label(tr!("git.panel.init_repo"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.git_init_workspace_repo(window, cx);
                        })),
                )
                .child(
                    Button::new("git-clone-repo-btn")
                        .small()
                        .w_full()
                        .disabled(busy)
                        .label(tr!("git.panel.clone_repo_ellipsis"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.git_open_modal(GitModalDialog::CloneRepo, window, cx);
                        })),
                ),
        )
        .into_any_element()
}

#[inline(never)]
fn render_git_changes_area(
    wb: &PinaraWorkbench,
    snap: &GitRepoSnapshot,
    busy: bool,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    if snap.total_change_count() == 0 {
        return render_git_clean_empty_state(snap, busy, cx);
    }

    let git = &wb.git_panel;
    let staging_area = wb.settings_ui.config.git_staging_area;
    let show_stats = wb.settings_ui.config.git_show_line_counts;

    let rows = build_commit_rows(&snap.entries, staging_area, git.sort, &git.collapsed_groups);

    let mut list = v_flex().w_full().py_1().gap(px(1.));
    for (ridx, row) in rows.into_iter().enumerate() {
        list = list.child(match row {
            GitCommitTreeRow::Group {
                group,
                member_indices,
                collapsed,
                added,
                removed,
            } => render_commit_group_row(
                wb,
                snap,
                group,
                member_indices,
                collapsed,
                (added, removed),
                staging_area,
                show_stats,
                busy,
                cx,
            ),
            GitCommitTreeRow::File { group, entry_index } => {
                if let Some(entry) = snap.entries.get(entry_index) {
                    render_commit_file_row(
                        wb,
                        snap,
                        entry,
                        group,
                        ridx,
                        staging_area,
                        show_stats,
                        busy,
                        cx,
                    )
                } else {
                    div().into_any_element()
                }
            }
        });
    }

    v_flex()
        .id("git-changes-scroll")
        .w_full()
        .flex_1()
        .min_h(px(72.))
        .overflow_y_scrollbar()
        .child(list)
        .into_any_element()
}

/// Clean-repo empty state: "暂无待提交的更改" + upstream relation + upstream name + CTA button.
#[inline(never)]
fn render_git_clean_empty_state(
    snap: &GitRepoSnapshot,
    busy: bool,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let muted_fg = cx.theme().muted_foreground;
    let (relation, cta_label): (Option<String>, Option<&'static str>) = match snap.sync_state() {
        GitSyncState::Push(n) => (
            Some(tr!("git.panel.ahead_of_upstream", count = n)),
            Some(tr!("git.panel.push")),
        ),
        GitSyncState::Pull(n) => (
            Some(tr!("git.panel.behind_upstream", count = n)),
            Some(tr!("git.panel.pull")),
        ),
        GitSyncState::Both { ahead, behind } => (
            Some(tr!(
                "git.panel.diverged_upstream",
                ahead = ahead,
                behind = behind
            )),
            Some(tr!("git.panel.sync")),
        ),
        GitSyncState::Publish => (
            Some(tr!("git.panel.branch_unpublished").to_string()),
            Some(tr!("git.panel.publish_branch")),
        ),
        GitSyncState::InSync => (Some(tr!("git.panel.branch_in_sync").to_string()), None),
        GitSyncState::NoRemote => (None, None),
    };

    v_flex()
        .w_full()
        .flex_1()
        .min_h(px(72.))
        .items_center()
        .justify_center()
        .px_4()
        .gap_1()
        .child(
            div()
                .text_size(px(12.5))
                .font_weight(FontWeight::MEDIUM)
                .child(tr!("git.panel.no_changes")),
        )
        .when_some(relation, |col, rel| {
            col.child(
                div()
                    .text_size(px(11.5))
                    .text_color(muted_fg)
                    .text_center()
                    .child(rel),
            )
        })
        .when_some(snap.upstream.clone(), |col, up| {
            col.child(
                div()
                    .max_w_full()
                    .text_size(px(11.))
                    .text_color(muted_fg.opacity(0.75))
                    .truncate()
                    .child(up),
            )
        })
        .when_some(cta_label, |col, lbl| {
            col.child(
                div().pt_2().child(
                    Button::new("git-clean-next-step-btn")
                        .primary()
                        .small()
                        .disabled(busy)
                        .label(lbl)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.git_smart_sync_repo(window, cx);
                        })),
                ),
            )
        })
        .into_any_element()
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn render_commit_group_row(
    wb: &PinaraWorkbench,
    snap: &GitRepoSnapshot,
    group: GitCommitGroup,
    members: Vec<usize>,
    collapsed: bool,
    (added, removed): (usize, usize),
    staging_area: bool,
    show_stats: bool,
    busy: bool,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let muted_fg = cx.theme().muted_foreground;
    let accent_bg = cx.theme().sidebar_accent;
    let group_id = SharedString::from(format!("git-grp-{group:?}"));
    let count = members.len();
    let (checked, indeterminate) = wb.git_panel.checked_member_state(snap, &members);

    let member_paths: Vec<String> = members
        .iter()
        .filter_map(|&idx| snap.entries.get(idx).map(|e| e.rel_path.clone()))
        .collect();
    let member_discard: Vec<(String, bool)> = members
        .iter()
        .filter_map(|&idx| {
            snap.entries
                .get(idx)
                .map(|e| (e.rel_path.clone(), e.is_untracked()))
        })
        .collect();
    let paths_for_check = member_paths.clone();
    let paths_for_stage = member_paths.clone();

    let stats_el = (show_stats && group != GitCommitGroup::Conflicts)
        .then(|| render_line_stats(added, removed, cx))
        .flatten();

    let can_act = group != GitCommitGroup::Conflicts;
    let is_untracked_group = group == GitCommitGroup::Untracked;
    let show_revert = can_act && !(staging_area && group == GitCommitGroup::Staged);
    let title_group = group.title();

    h_flex()
        .id(group_id)
        .mx(px(8.))
        .h(px(ROW_H))
        .px_1()
        .rounded(px(5.))
        .gap_1()
        .items_center()
        .cursor_pointer()
        .hover(move |s| s.bg(accent_bg))
        .on_click(cx.listener(move |this, _, _, cx| {
            if !this.git_panel.collapsed_groups.remove(&group) {
                this.git_panel.collapsed_groups.insert(group);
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
        .when(!staging_area && group != GitCommitGroup::Conflicts, |row| {
            row.child(
                div()
                    .on_mouse_down(gpui_kit::MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation()
                    })
                    .child(
                        Checkbox::new(SharedString::from(format!("git-grp-chk-{group:?}")))
                            .xsmall()
                            .checked(checked)
                            .indeterminate(indeterminate)
                            .on_click(cx.listener(move |this, val: &bool, _, cx| {
                                cx.stop_propagation();
                                this.git_set_paths_checked(&paths_for_check, *val, cx);
                            })),
                    ),
            )
        })
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(muted_fg)
                .truncate()
                .child(title_group),
        )
        .when_some(stats_el, |row, st| row.child(st))
        .when(can_act, |row| {
            row.child(
                h_flex()
                    .flex_shrink_0()
                    .gap(px(1.))
                    .items_center()
                    .on_mouse_down(gpui_kit::MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation()
                    })
                    .when(show_revert, |acts| {
                        let disc = member_discard.clone();
                        acts.child(
                            Button::new(SharedString::from(format!("git-grp-rev-{group:?}")))
                                .ghost()
                                .with_size(px(20.))
                                .disabled(busy)
                                .icon(if is_untracked_group {
                                    PinaraIcon::Trash
                                } else {
                                    PinaraIcon::Undo
                                })
                                .tooltip(if is_untracked_group {
                                    tr!("git.panel.tooltip_delete_all_untracked").to_string()
                                } else {
                                    tr!("git.panel.tooltip_rollback_group", group = title_group)
                                })
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    let title = if is_untracked_group {
                                        tr!(
                                            "git.panel.confirm_delete_all_untracked",
                                            count = disc.len()
                                        )
                                    } else {
                                        tr!(
                                            "git.panel.confirm_rollback_group",
                                            group = title_group,
                                            count = disc.len()
                                        )
                                    };
                                    this.git_request_discard_paths(title, disc.clone(), window, cx);
                                })),
                        )
                    })
                    .when(staging_area, |acts| {
                        let is_staged_grp = group == GitCommitGroup::Staged;
                        acts.child(
                            Button::new(SharedString::from(format!("git-grp-stg-{group:?}")))
                                .ghost()
                                .with_size(px(20.))
                                .disabled(busy)
                                .icon(if is_staged_grp {
                                    PinaraIcon::Minus
                                } else {
                                    PinaraIcon::Plus
                                })
                                .tooltip(if is_staged_grp {
                                    tr!("git.panel.tooltip_unstage_all_changes")
                                } else {
                                    tr!("git.panel.tooltip_stage_all_changes")
                                })
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    if is_staged_grp {
                                        this.git_unstage_paths_action(
                                            paths_for_stage.clone(),
                                            window,
                                            cx,
                                        );
                                    } else {
                                        this.git_stage_paths_action(
                                            paths_for_stage.clone(),
                                            window,
                                            cx,
                                        );
                                    }
                                })),
                        )
                    }),
            )
        })
        .child(render_count_pill(count, cx))
        .into_any_element()
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn render_commit_file_row(
    wb: &PinaraWorkbench,
    snap: &GitRepoSnapshot,
    entry: &GitFileEntry,
    group: GitCommitGroup,
    ridx: usize,
    staging_area: bool,
    show_stats: bool,
    busy: bool,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let theme = cx.theme();
    let accent_bg = theme.sidebar_accent;
    let muted_fg = theme.muted_foreground;
    let fg = theme.foreground;
    let hover_group = SharedString::from(format!("git-file-h-{ridx}"));

    let status = entry.status_for_group(group);
    let status_color = git_status_color(status, cx);
    let (file_name, parent_dir) = match entry.rel_path.rsplit_once('/') {
        Some((dir, name)) => (name.to_string(), Some(dir.to_string())),
        None => (entry.rel_path.clone(), None),
    };
    let name_color = if status == GitChangeKind::Deleted {
        muted_fg
    } else {
        fg
    };
    let is_checked = wb.git_panel.checked_paths.contains(&entry.rel_path);
    let is_selected = wb.git_panel.last_selected_file.as_deref() == Some(entry.rel_path.as_str());
    let is_staged_group = staging_area && group == GitCommitGroup::Staged;
    let is_untracked = entry.is_untracked();
    let is_conflicted = entry.is_conflicted();

    let stats_el = show_stats
        .then(|| entry.line_stat_for(staging_area, group))
        .flatten()
        .and_then(|st| render_line_stats(st.added, st.removed, cx));

    let rel = entry.rel_path.clone();
    let abs = entry.abs_path(&snap.repo_root);
    let rel_diff = rel.clone();
    let rel_tooltip = rel.clone();
    let rel_open = abs.clone();
    let rel_check = rel.clone();
    let rel_stage = rel.clone();
    let rel_discard = rel.clone();
    let file_name_discard = file_name.clone();

    // Context menu data
    let view_ctx = cx.entity();
    let ctx_rel = rel.clone();
    let ctx_abs = abs.clone();
    let ctx_name = file_name.clone();
    let ctx_parent = parent_dir.clone();

    h_flex()
        .id(SharedString::from(format!("git-file-row-{ridx}")))
        .group(hover_group.clone())
        .relative()
        .mx(px(8.))
        .h(px(ROW_H))
        .px_1()
        .rounded(px(5.))
        .gap_1()
        .items_center()
        .cursor_pointer()
        .when(is_selected, |row| row.bg(accent_bg.opacity(0.85)))
        .hover(move |s| s.bg(accent_bg))
        .on_click(
            cx.listener(move |this, event: &gpui_kit::ClickEvent, window, cx| {
                let preview = matches!(
                    event,
                    gpui_kit::ClickEvent::Mouse(click) if click.down.click_count == 1
                ) && this.settings_ui.config.preview_tabs;
                this.git_panel.last_selected_file = Some(rel_diff.clone());
                this.open_git_file_diff_with_mode(
                    rel_diff.clone(),
                    staging_area.then_some(group),
                    preview,
                    window,
                    cx,
                );
            }),
        )
        .context_menu(move |mut menu, window, cx| {
            let v1 = view_ctx.clone();
            let v2 = view_ctx.clone();
            let v3 = view_ctx.clone();
            let v4 = view_ctx.clone();
            let v5 = view_ctx.clone();
            let v6 = view_ctx.clone();
            let v7 = view_ctx.clone();
            let r1 = ctx_rel.clone();
            let a2 = ctx_abs.clone();
            let r3 = ctx_rel.clone();
            let n3 = ctx_name.clone();
            let r4 = ctx_rel.clone();
            let r5 = ctx_rel.clone();
            let a6 = ctx_abs.clone();
            let n7 = ctx_name.clone();
            menu = menu
                .item(PopupMenuItem::new(tr!("git.panel.show_diff")).on_click(
                    move |_, window, cx| {
                        v1.update(cx, |this, cx| {
                            this.open_git_file_diff_with_mode(
                                r1.clone(),
                                staging_area.then_some(group),
                                false,
                                window,
                                cx,
                            );
                        });
                    },
                ))
                .item(
                    PopupMenuItem::new(tr!("git.panel.open_file"))
                        .disabled(status == GitChangeKind::Deleted)
                        .on_click(move |_, window, cx| {
                            v2.update(cx, |this, cx| {
                                this.open_path(a2.clone(), window, cx);
                            });
                        }),
                )
                .separator()
                .item(
                    PopupMenuItem::new(if is_untracked {
                        tr!("git.panel.delete_untracked_ellipsis")
                    } else {
                        tr!("git.panel.rollback")
                    })
                    .disabled(busy)
                    .on_click(move |_, window, cx| {
                        v3.update(cx, |this, cx| {
                            let title = if is_untracked {
                                tr!(
                                    "git.panel.confirm_delete_untracked_file",
                                    file = n3.as_str()
                                )
                            } else {
                                tr!("git.panel.confirm_rollback_file", file = n3.as_str())
                            };
                            this.git_request_discard_paths(
                                title,
                                vec![(r3.clone(), is_untracked)],
                                window,
                                cx,
                            );
                        });
                    }),
                )
                .item(
                    PopupMenuItem::new(tr!("git.panel.stash_changes_ellipsis"))
                        .disabled(busy)
                        .on_click(move |_, window, cx| {
                            v4.update(cx, |this, cx| {
                                this.git_open_modal(
                                    GitModalDialog::StashPush {
                                        paths: Some(vec![r4.clone()]),
                                    },
                                    window,
                                    cx,
                                );
                            });
                        }),
                );

            if is_untracked {
                let v_ig = view_ctx.clone();
                let ig_rel = pinara_engine::git::git_ignore_exact_path(&ctx_rel);
                let ig_parent = ctx_parent.clone();
                let ig_ext = ctx_name.rsplit_once('.').map(|(_, e)| format!("*.{e}"));
                menu = menu
                    .submenu(
                        tr!("git.panel.add_to_gitignore"),
                        window,
                        cx,
                        move |mut sub, _, _| {
                            let v_a = v_ig.clone();
                            let p_a = ig_rel.clone();
                            sub = sub.item(
                                PopupMenuItem::new(tr!("git.panel.ignore_this_file")).on_click(
                                    move |_, window, cx| {
                                        v_a.update(cx, |this, cx| {
                                            this.git_ignore_pattern_action(
                                                p_a.clone(),
                                                false,
                                                window,
                                                cx,
                                            );
                                        });
                                    },
                                ),
                            );
                            if let Some(ref ext) = ig_ext {
                                let v_e = v_ig.clone();
                                let p_e = ext.clone();
                                sub = sub.item(
                                    PopupMenuItem::new(tr!(
                                        "git.panel.ignore_all_ext",
                                        ext = ext.as_str()
                                    ))
                                    .on_click(
                                        move |_, window, cx| {
                                            v_e.update(cx, |this, cx| {
                                                this.git_ignore_pattern_action(
                                                    p_e.clone(),
                                                    false,
                                                    window,
                                                    cx,
                                                );
                                            });
                                        },
                                    ),
                                );
                            }
                            if let Some(ref dir) = ig_parent {
                                let v_d = v_ig.clone();
                                let p_d =
                                    pinara_engine::git::git_ignore_exact_path(&format!("{dir}/"));
                                sub = sub.item(
                                    PopupMenuItem::new(tr!("git.panel.ignore_parent_dir"))
                                        .on_click(move |_, window, cx| {
                                            v_d.update(cx, |this, cx| {
                                                this.git_ignore_pattern_action(
                                                    p_d.clone(),
                                                    false,
                                                    window,
                                                    cx,
                                                );
                                            });
                                        }),
                                );
                            }
                            sub
                        },
                    )
                    .submenu(tr!("git.panel.add_to_git_exclude"), window, cx, {
                        let v_ex = view_ctx.clone();
                        let ex_rel = pinara_engine::git::git_ignore_exact_path(&ctx_rel);
                        move |sub, _, _| {
                            let v_a = v_ex.clone();
                            let p_a = ex_rel.clone();
                            sub.item(
                                PopupMenuItem::new(tr!("git.panel.ignore_this_file")).on_click(
                                    move |_, window, cx| {
                                        v_a.update(cx, |this, cx| {
                                            this.git_ignore_pattern_action(
                                                p_a.clone(),
                                                true,
                                                window,
                                                cx,
                                            );
                                        });
                                    },
                                ),
                            )
                        }
                    });
            }

            menu.separator()
                .item(PopupMenuItem::new(tr!("git.panel.copy_rel_path")).on_click(
                    move |_, _, cx| {
                        v5.update(cx, |this, cx| {
                            this.copy_text_to_clipboard(
                                r5.clone(),
                                tr!("git.panel.copied_rel_path"),
                                cx,
                            );
                        });
                    },
                ))
                .item(PopupMenuItem::new(tr!("git.panel.copy_abs_path")).on_click(
                    move |_, _, cx| {
                        v6.update(cx, |this, cx| {
                            this.copy_text_to_clipboard(
                                a6.display().to_string(),
                                tr!("git.panel.copied_abs_path"),
                                cx,
                            );
                        });
                    },
                ))
                .item(
                    PopupMenuItem::new(tr!("git.panel.copy_file_name")).on_click(
                        move |_, _, cx| {
                            v7.update(cx, |this, cx| {
                                this.copy_text_to_clipboard(
                                    n7.clone(),
                                    tr!("git.panel.copied_file_name"),
                                    cx,
                                );
                            });
                        },
                    ),
                )
        })
        .child(div().w(px(11.)).flex_shrink_0())
        .when(!staging_area && !is_conflicted, |row| {
            row.child(
                div()
                    .on_mouse_down(gpui_kit::MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation()
                    })
                    .child(
                        Checkbox::new(SharedString::from(format!("git-file-chk-{ridx}")))
                            .xsmall()
                            .checked(is_checked)
                            .on_click(cx.listener(move |this, val: &bool, _, cx| {
                                cx.stop_propagation();
                                this.git_set_paths_checked(
                                    std::slice::from_ref(&rel_check),
                                    *val,
                                    cx,
                                );
                            })),
                    ),
            )
        })
        .child(ui::file_type_icon(&file_name, cx))
        .child(
            h_flex()
                .id(SharedString::from(format!("git-file-path-{ridx}")))
                .flex_1()
                .min_w_0()
                .gap_1p5()
                .items_center()
                .tooltip(move |window, cx| {
                    gpui_kit::component::tooltip::Tooltip::new(rel_tooltip.clone())
                        .build(window, cx)
                })
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(name_color)
                        .truncate()
                        .child(file_name),
                )
                .when_some(parent_dir, |row, dir| {
                    row.child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(11.))
                            .text_color(muted_fg)
                            .truncate()
                            .child(dir),
                    )
                }),
        )
        .when_some(stats_el, |row, st| {
            let hg = hover_group.clone();
            row.child(div().group_hover(hg, |s| s.invisible()).child(st))
        })
        .child(
            h_flex()
                .absolute()
                .right(px(22.))
                .top_0()
                .bottom_0()
                .pl_1()
                .rounded(px(4.))
                .bg(accent_bg)
                .invisible()
                .group_hover(hover_group, |s| s.visible())
                .gap(px(1.))
                .items_center()
                .when(!is_conflicted && !is_staged_group, |acts| {
                    acts.child(
                        Button::new(SharedString::from(format!("git-file-rev-{ridx}")))
                            .ghost()
                            .with_size(px(20.))
                            .disabled(busy)
                            .icon(if is_untracked {
                                PinaraIcon::Trash
                            } else {
                                PinaraIcon::Undo
                            })
                            .tooltip(if is_untracked {
                                tr!("git.panel.tooltip_delete_untracked")
                            } else {
                                tr!("git.panel.tooltip_rollback_changes")
                            })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                let title = if is_untracked {
                                    tr!(
                                        "git.panel.confirm_delete_untracked_file",
                                        file = file_name_discard.as_str()
                                    )
                                } else {
                                    tr!(
                                        "git.panel.confirm_rollback_file",
                                        file = file_name_discard.as_str()
                                    )
                                };
                                this.git_request_discard_paths(
                                    title,
                                    vec![(rel_discard.clone(), is_untracked)],
                                    window,
                                    cx,
                                );
                            })),
                    )
                })
                .when(status != GitChangeKind::Deleted, |acts| {
                    acts.child(
                        Button::new(SharedString::from(format!("git-file-open-{ridx}")))
                            .ghost()
                            .with_size(px(20.))
                            .icon(PinaraIcon::External)
                            .tooltip(tr!("git.panel.open_file"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.open_path(rel_open.clone(), window, cx);
                            })),
                    )
                })
                .when(staging_area && !is_conflicted, |acts| {
                    acts.child(
                        Button::new(SharedString::from(format!("git-file-stg-{ridx}")))
                            .ghost()
                            .with_size(px(20.))
                            .disabled(busy)
                            .icon(if is_staged_group {
                                PinaraIcon::Minus
                            } else {
                                PinaraIcon::Plus
                            })
                            .tooltip(if is_staged_group {
                                tr!("git.panel.tooltip_unstage_file")
                            } else {
                                tr!("git.panel.tooltip_stage_file")
                            })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                if is_staged_group {
                                    this.git_unstage_single_file(rel_stage.clone(), window, cx);
                                } else {
                                    this.git_stage_single_file(rel_stage.clone(), window, cx);
                                }
                            })),
                    )
                }),
        )
        .child(
            div()
                .w(px(14.))
                .text_center()
                .text_size(px(11.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(status_color)
                .flex_shrink_0()
                .child(status.badge()),
        )
        .into_any_element()
}

// ---------------------------------------------------------------------------
// Collapsible Bottom Drawers: Worktrees, Stashes
// ---------------------------------------------------------------------------

#[inline(never)]
fn render_git_worktrees_drawer(
    wb: &PinaraWorkbench,
    snap: &GitRepoSnapshot,
    busy: bool,
    window: &mut Window,
    cx: &mut Context<PinaraWorkbench>,
) -> Option<AnyElement> {
    if snap.worktrees.len() <= 1 {
        return None;
    }
    let theme = cx.theme();
    let muted_fg = theme.muted_foreground;
    let border_color = theme.sidebar_border;
    let accent_bg = theme.sidebar_accent;
    let expanded = wb.git_panel.worktrees_expanded;
    let count = snap.worktrees.len();

    let header = h_flex()
        .id("git-drawer-wt-hdr")
        .group("git-wt-hdr")
        .w_full()
        .h(px(28.))
        .px_2p5()
        .border_t_1()
        .border_color(border_color)
        .items_center()
        .justify_between()
        .cursor_pointer()
        .hover(move |s| s.bg(accent_bg.opacity(0.65)))
        .on_click(cx.listener(|this, _, _, cx| {
            this.git_panel.worktrees_expanded = !this.git_panel.worktrees_expanded;
            cx.notify();
        }))
        .child(
            h_flex()
                .gap_1p5()
                .items_center()
                .child(motion::animated_chevron(
                    "git-drawer-wt",
                    expanded,
                    12.,
                    muted_fg,
                    window,
                    cx,
                ))
                .child(
                    div()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(muted_fg)
                        .child(tr!("git.panel.worktrees")),
                ),
        )
        .child(
            h_flex()
                .relative()
                .items_center()
                .justify_end()
                .min_w(px(20.))
                .child(
                    div()
                        .group_hover("git-wt-hdr", |s| s.invisible())
                        .child(render_count_pill(count, cx)),
                )
                .child(
                    h_flex()
                        .absolute()
                        .right_0()
                        .top_0()
                        .bottom_0()
                        .items_center()
                        .invisible()
                        .group_hover("git-wt-hdr", |s| s.visible())
                        .child(
                            Button::new("git-drawer-wt-add")
                                .ghost()
                                .with_size(px(20.))
                                .disabled(busy)
                                .icon(PinaraIcon::Plus)
                                .tooltip(tr!("git.panel.new_worktree"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.git_open_modal(
                                        GitModalDialog::NewWorktree { branch: None },
                                        window,
                                        cx,
                                    );
                                })),
                        ),
                ),
        );

    let body =
        motion::collapsible_reveal("git-drawer-wt-body", expanded, window, cx, |_window, cx| {
            let mut list = v_flex().w_full().pb_1();
            for (idx, wt) in snap.worktrees.iter().take(6).enumerate() {
                list = list.child(render_worktree_row(wt, idx, busy, cx));
            }
            list.into_any_element()
        });

    Some(
        v_flex()
            .w_full()
            .flex_shrink_0()
            .child(header)
            .children(body)
            .into_any_element(),
    )
}

#[inline(never)]
fn render_worktree_row(
    wt: &GitWorktreeInfo,
    idx: usize,
    busy: bool,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let theme = cx.theme();
    let muted_fg = theme.muted_foreground;
    let primary_fg = theme.primary;
    let accent_bg = theme.sidebar_accent;
    let path_open = wt.path.clone();
    let path_menu = wt.path.clone();
    let is_current = wt.is_current;
    let is_main = wt.is_main;
    let view = cx.entity();
    let label = if wt.is_main {
        tr!("git.panel.main_worktree").to_string()
    } else {
        wt.name.clone()
    };
    let hover_group = SharedString::from(format!("git-wt-row-{idx}"));

    h_flex()
        .id(SharedString::from(format!("git-wt-item-{idx}")))
        .group(hover_group.clone())
        .relative()
        .mx(px(8.))
        .h(px(ROW_H))
        .px_2()
        .rounded(px(5.))
        .gap_1p5()
        .items_center()
        .cursor_pointer()
        .hover(move |s| s.bg(accent_bg))
        .on_click(cx.listener(move |this, _, window, cx| {
            if !is_current {
                this.open_folder(path_open.clone(), window, cx);
            }
        }))
        .child(PinaraIcon::Worktree.sized(12.5).text_color(if is_current {
            primary_fg
        } else {
            muted_fg
        }))
        .child(div().text_size(px(12.)).truncate().child(label))
        .when(is_current, |row| {
            row.child(
                div()
                    .text_size(px(10.5))
                    .text_color(primary_fg)
                    .child(tr!("git.panel.current_badge")),
            )
        })
        .when(!is_current, |row| {
            row.when_some(wt.branch.clone(), |row, br| {
                row.child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_1()
                        .items_center()
                        .child(PinaraIcon::GitBranch.sized(10.5).text_color(muted_fg))
                        .child(
                            div()
                                .text_size(px(11.))
                                .text_color(muted_fg)
                                .truncate()
                                .child(br),
                        ),
                )
            })
        })
        .when(wt.locked, |row| {
            row.child(PinaraIcon::Lock.sized(11.).text_color(muted_fg))
        })
        .when(wt.missing, |row| {
            row.child(
                div()
                    .text_size(px(10.5))
                    .text_color(muted_fg)
                    .child(tr!("git.panel.dir_missing")),
            )
        })
        .child(
            h_flex()
                .absolute()
                .right_1()
                .top_0()
                .bottom_0()
                .pl_1()
                .rounded(px(4.))
                .bg(accent_bg)
                .items_center()
                .invisible()
                .group_hover(hover_group, |s| s.visible())
                .child(
                    Button::new(SharedString::from(format!("git-wt-more-{idx}")))
                        .ghost()
                        .with_size(px(20.))
                        .disabled(busy)
                        .icon(PinaraIcon::More)
                        .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                            if !is_current {
                                let v_o = view.clone();
                                let p_o = path_menu.clone();
                                menu = menu.item(
                                    PopupMenuItem::new(tr!("git.panel.open_in_this_window"))
                                        .on_click(move |_, window, cx| {
                                            v_o.update(cx, |this, cx| {
                                                this.open_folder(p_o.clone(), window, cx);
                                            });
                                        }),
                                );
                            }
                            if !is_main && !is_current {
                                let v_r = view.clone();
                                let p_r = path_menu.clone();
                                menu = menu.item(
                                    PopupMenuItem::new(tr!("git.panel.remove_worktree")).on_click(
                                        move |_, window, cx| {
                                            v_r.update(cx, |this, cx| {
                                                this.git_remove_worktree_action(
                                                    p_r.clone(),
                                                    window,
                                                    cx,
                                                );
                                            });
                                        },
                                    ),
                                );
                            }
                            let v_p = view.clone();
                            menu.separator().item(
                                PopupMenuItem::new(tr!("git.panel.prune_worktrees")).on_click(
                                    move |_, window, cx| {
                                        v_p.update(cx, |this, cx| {
                                            this.git_prune_worktrees_action(window, cx);
                                        });
                                    },
                                ),
                            )
                        }),
                ),
        )
        .into_any_element()
}

#[inline(never)]
fn render_git_stashes_drawer(
    wb: &PinaraWorkbench,
    snap: &GitRepoSnapshot,
    busy: bool,
    window: &mut Window,
    cx: &mut Context<PinaraWorkbench>,
) -> Option<AnyElement> {
    if snap.stashes.is_empty() {
        return None;
    }
    let theme = cx.theme();
    let muted_fg = theme.muted_foreground;
    let border_color = theme.sidebar_border;
    let accent_bg = theme.sidebar_accent;
    let expanded = wb.git_panel.stashes_expanded;
    let count = snap.stashes.len();
    let oids: Vec<_> = snap.stashes.iter().map(|s| s.oid.clone()).collect();

    let header = h_flex()
        .id("git-drawer-stash-hdr")
        .group("git-stash-hdr")
        .w_full()
        .h(px(28.))
        .px_2p5()
        .border_t_1()
        .border_color(border_color)
        .items_center()
        .justify_between()
        .cursor_pointer()
        .hover(move |s| s.bg(accent_bg.opacity(0.65)))
        .on_click(cx.listener(|this, _, _, cx| {
            this.git_panel.stashes_expanded = !this.git_panel.stashes_expanded;
            cx.notify();
        }))
        .child(
            h_flex()
                .gap_1p5()
                .items_center()
                .child(motion::animated_chevron(
                    "git-drawer-stash",
                    expanded,
                    12.,
                    muted_fg,
                    window,
                    cx,
                ))
                .child(
                    div()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(muted_fg)
                        .child(tr!("git.panel.stashes")),
                ),
        )
        .child(
            h_flex()
                .relative()
                .items_center()
                .justify_end()
                .min_w(px(20.))
                .child(
                    div()
                        .group_hover("git-stash-hdr", |s| s.invisible())
                        .child(render_count_pill(count, cx)),
                )
                .child(
                    h_flex()
                        .absolute()
                        .right_0()
                        .top_0()
                        .bottom_0()
                        .items_center()
                        .invisible()
                        .group_hover("git-stash-hdr", |s| s.visible())
                        .child(
                            Button::new("git-drawer-stash-clear")
                                .ghost()
                                .with_size(px(20.))
                                .disabled(busy)
                                .icon(PinaraIcon::Trash)
                                .tooltip(tr!("git.panel.drop_all_stashes"))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.git_open_modal(
                                        GitModalDialog::ConfirmDropAllStashes {
                                            oids: oids.clone(),
                                        },
                                        window,
                                        cx,
                                    );
                                })),
                        ),
                ),
        );

    let body = motion::collapsible_reveal(
        "git-drawer-stash-body",
        expanded,
        window,
        cx,
        |_window, cx| {
            let mut list = v_flex().w_full().pb_1();
            for stash in snap.stashes.iter().take(6) {
                list = list.child(render_stash_row(wb, stash, busy, cx));
                if wb.git_panel.peeked_stash_index == Some(stash.index) {
                    if wb.git_panel.peeked_stash_loading {
                        list = list.child(
                            div()
                                .pl(px(28.))
                                .py_0p5()
                                .text_size(px(11.))
                                .text_color(muted_fg)
                                .child(tr!("git.panel.loading_stash_files")),
                        );
                    } else {
                        for (fidx, f) in wb.git_panel.peeked_stash_files.iter().take(8).enumerate()
                        {
                            let (fname, parent_dir) = match f.rel_path.rsplit_once('/') {
                                Some((dir, name)) => (name, Some(dir.to_string())),
                                None => (f.rel_path.as_str(), None),
                            };
                            let rel_tooltip = f.rel_path.clone();
                            let sc = git_status_color(f.status, cx);
                            list = list.child(
                                h_flex()
                                    .id(SharedString::from(format!(
                                        "git-stash-file-{}-{fidx}",
                                        stash.index
                                    )))
                                    .mx(px(8.))
                                    .h(px(22.))
                                    .pl(px(22.))
                                    .pr_1p5()
                                    .gap_1()
                                    .items_center()
                                    .tooltip(move |window, cx| {
                                        gpui_kit::component::tooltip::Tooltip::new(
                                            rel_tooltip.clone(),
                                        )
                                        .build(window, cx)
                                    })
                                    .child(ui::file_type_icon(fname, cx))
                                    .child(
                                        h_flex()
                                            .flex_1()
                                            .min_w_0()
                                            .gap_1()
                                            .items_center()
                                            .child(
                                                div()
                                                    .text_size(px(11.5))
                                                    .truncate()
                                                    .child(fname.to_string()),
                                            )
                                            .when_some(parent_dir, |row, dir| {
                                                row.child(
                                                    div()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .text_size(px(10.5))
                                                        .text_color(muted_fg)
                                                        .truncate()
                                                        .child(dir),
                                                )
                                            }),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(10.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(sc)
                                            .flex_shrink_0()
                                            .child(f.status.badge()),
                                    ),
                            );
                        }
                    }
                }
            }
            list.into_any_element()
        },
    );

    Some(
        v_flex()
            .w_full()
            .flex_shrink_0()
            .child(header)
            .children(body)
            .into_any_element(),
    )
}

#[inline(never)]
fn render_stash_row(
    wb: &PinaraWorkbench,
    stash: &GitStashInfo,
    busy: bool,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let theme = cx.theme();
    let muted_fg = theme.muted_foreground;
    let primary_fg = theme.primary;
    let accent_bg = theme.sidebar_accent;
    let idx = stash.index;
    let oid = stash.oid.clone();
    let quick_oid = oid.clone();
    let title = stash.display_title();
    let title_drop = title.clone();
    let meta = match &stash.branch {
        Some(br) => format!("{br} · {}", stash.relative_date),
        None => stash.relative_date.clone(),
    };
    let selected = wb.git_panel.peeked_stash_index == Some(idx);
    let hover_group = SharedString::from(format!("git-stash-r-{idx}"));
    let view = cx.entity();

    h_flex()
        .id(SharedString::from(format!("git-stash-row-{idx}")))
        .group(hover_group.clone())
        .relative()
        .mx(px(8.))
        .h(px(ROW_H))
        .px_2()
        .rounded(px(5.))
        .gap_1p5()
        .items_center()
        .cursor_pointer()
        .when(selected, |row| row.bg(accent_bg.opacity(0.85)))
        .hover(move |s| s.bg(accent_bg))
        .on_click(cx.listener(move |this, _, window, cx| {
            this.git_toggle_peek_stash(idx, window, cx);
        }))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(12.))
                .truncate()
                .child(title),
        )
        .child(
            div()
                .group_hover(hover_group.clone(), |s| s.invisible())
                .text_size(px(10.5))
                .text_color(muted_fg)
                .truncate()
                .max_w(px(100.))
                .flex_shrink_0()
                .child(meta),
        )
        .child(
            h_flex()
                .absolute()
                .right_1()
                .top_0()
                .bottom_0()
                .pl_1()
                .rounded(px(4.))
                .bg(accent_bg)
                .invisible()
                .group_hover(hover_group, |s| s.visible())
                .gap(px(2.))
                .items_center()
                .child(
                    div()
                        .id(SharedString::from(format!("git-stash-apply-{idx}")))
                        .px_1p5()
                        .py(px(1.))
                        .rounded(px(4.))
                        .text_size(px(11.))
                        .text_color(primary_fg)
                        .cursor_pointer()
                        .hover(move |s| s.bg(primary_fg.opacity(0.12)))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            if !busy {
                                this.git_stash_apply_action(
                                    idx,
                                    quick_oid.clone(),
                                    false,
                                    window,
                                    cx,
                                );
                            }
                        }))
                        .child(tr!("git.panel.apply")),
                )
                .child(
                    Button::new(SharedString::from(format!("git-stash-more-{idx}")))
                        .ghost()
                        .with_size(px(20.))
                        .disabled(busy)
                        .icon(PinaraIcon::More)
                        .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                            let v1 = view.clone();
                            let v2 = view.clone();
                            let v3 = view.clone();
                            let td = title_drop.clone();
                            let apply_oid = oid.clone();
                            let pop_oid = oid.clone();
                            let drop_oid = oid.clone();
                            menu.item(PopupMenuItem::new(tr!("git.panel.apply")).on_click(
                                move |_, window, cx| {
                                    v1.update(cx, |this, cx| {
                                        this.git_stash_apply_action(
                                            idx,
                                            apply_oid.clone(),
                                            false,
                                            window,
                                            cx,
                                        );
                                    });
                                },
                            ))
                            .item(
                                PopupMenuItem::new(tr!("git.panel.apply_and_drop")).on_click(
                                    move |_, window, cx| {
                                        v2.update(cx, |this, cx| {
                                            this.git_stash_apply_action(
                                                idx,
                                                pop_oid.clone(),
                                                true,
                                                window,
                                                cx,
                                            );
                                        });
                                    },
                                ),
                            )
                            .separator()
                            .item(
                                PopupMenuItem::new(tr!("git.panel.delete")).on_click(
                                    move |_, window, cx| {
                                        v3.update(cx, |this, cx| {
                                            this.git_open_modal(
                                                GitModalDialog::ConfirmDropStash {
                                                    index: idx,
                                                    oid: drop_oid.clone(),
                                                    title: td.clone(),
                                                },
                                                window,
                                                cx,
                                            );
                                        });
                                    },
                                ),
                            )
                        }),
                ),
        )
        .into_any_element()
}

// ---------------------------------------------------------------------------
// Bottom Commit Compose Card & Last Commit Undo Bar
// ---------------------------------------------------------------------------

#[inline(never)]
fn render_git_compose_card(
    wb: &PinaraWorkbench,
    snap: &GitRepoSnapshot,
    busy: bool,
    cx: &mut Context<PinaraWorkbench>,
) -> Option<AnyElement> {
    let git = &wb.git_panel;
    let show_card = snap.total_change_count() > 0 || git.amend || snap.operation.is_some();
    if !show_card {
        return None;
    }

    let theme = cx.theme();
    let border_color = theme.border;
    let card_bg = theme.muted.opacity(0.55);
    let primary = theme.button_primary;
    let primary_fg = theme.button_primary_foreground;
    let primary_hover = theme.button_primary_hover;
    let muted_fg = theme.muted_foreground;
    let warning_fg = theme.warning;

    let staging_area = wb.settings_ui.config.git_staging_area;
    let message = git.commit_input.read(cx).value().to_string();
    let hint = commit_message_hint(&message);
    let blocker = git.commit_blocker(snap, staging_area, &message);
    let ready = !busy && blocker.is_none();

    // Dynamic commit button label
    let commit_label: String = if let Some(ref b) = git.busy_label {
        b.clone()
    } else if let Some(op) = snap.operation {
        op.continue_button_label().to_string()
    } else if git.amend {
        tr!("git.panel.amend_commit").to_string()
    } else if staging_area {
        let staged = snap.staged_entries().len();
        if staged > 0 {
            tr!("git.panel.commit_n_files", count = staged)
        } else if snap.total_change_count() > 0 {
            tr!("git.panel.commit_all").to_string()
        } else {
            tr!("git.panel.commit").to_string()
        }
    } else {
        let checked = git.selected_commit_paths(snap).len();
        if checked > 0 {
            tr!("git.panel.commit_n_files", count = checked)
        } else {
            tr!("git.panel.commit").to_string()
        }
    };

    let show_amend_row = snap.operation.is_none() && snap.last_commit().is_some();
    let show_push_beside = !git.amend && snap.operation.is_none() && !snap.remotes.is_empty();
    let sign_off = git.sign_off;
    let no_verify = git.no_verify;
    let recent_msgs = git.recent_messages.clone();
    let has_remotes = !snap.remotes.is_empty();
    let view = cx.entity();

    let (btn_bg, btn_fg) = if ready || busy {
        (primary, primary_fg)
    } else {
        (theme.muted, muted_fg.opacity(0.65))
    };

    let commit_main_btn = div()
        .id("git-commit-submit")
        .h(px(24.))
        .px_2p5()
        .rounded(px(5.))
        .bg(btn_bg)
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(11.5))
        .font_weight(FontWeight::MEDIUM)
        .text_color(btn_fg)
        .when(ready, |b| {
            b.cursor_pointer()
                .hover(move |s| s.bg(primary_hover))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.git_commit_from_sidebar(false, false, window, cx);
                }))
        })
        .when_some(blocker, |b, reason| {
            b.tooltip(move |window, cx| {
                gpui_kit::component::tooltip::Tooltip::new(reason).build(window, cx)
            })
        })
        .child(commit_label);

    let push_beside_btn = show_push_beside.then(|| {
        let secondary_bg = theme.sidebar_accent;
        let secondary_fg = if ready {
            theme.foreground
        } else {
            muted_fg.opacity(0.65)
        };
        div()
            .id("git-commit-push-beside")
            .h(px(24.))
            .px_2()
            .rounded(px(5.))
            .bg(secondary_bg.opacity(0.85))
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(11.5))
            .text_color(secondary_fg)
            .when(ready, |b| {
                b.cursor_pointer()
                    .hover(move |s| s.bg(secondary_bg))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.git_commit_from_sidebar(true, false, window, cx);
                    }))
            })
            .child(tr!("git.panel.commit_and_push_ellipsis"))
    });

    let commit_menu_btn = Button::new("git-commit-dropdown")
        .ghost()
        .with_size(px(24.))
        .icon(PinaraIcon::ChevronDown)
        .tooltip(tr!("git.panel.commit_options"))
        .dropdown_menu_with_anchor(Anchor::BottomRight, move |mut menu, window, cx| {
            menu = ui::choice_menu(menu);
            let v1 = view.clone();
            let v2 = view.clone();
            let v3 = view.clone();
            let v4 = view.clone();
            let v5 = view.clone();
            if !show_push_beside {
                menu = menu.item(
                    PopupMenuItem::new(tr!("git.panel.commit_and_push_ellipsis"))
                        .disabled(!ready || !has_remotes)
                        .on_click(move |_, window, cx| {
                            v1.update(cx, |this, cx| {
                                this.git_commit_from_sidebar(true, false, window, cx);
                            });
                        }),
                );
            }
            menu = menu
                .item(
                    PopupMenuItem::new(tr!("git.panel.commit_and_sync_ellipsis"))
                        .disabled(!ready || !has_remotes)
                        .on_click(move |_, window, cx| {
                            v2.update(cx, |this, cx| {
                                this.git_commit_from_sidebar(true, true, window, cx);
                            });
                        }),
                )
                .separator()
                .item(
                    PopupMenuItem::new(tr!("git.panel.sign_off"))
                        .checked(sign_off)
                        .on_click(move |_, _, cx| {
                            v3.update(cx, |this, cx| {
                                this.git_panel.sign_off = !this.git_panel.sign_off;
                                cx.notify();
                            });
                        }),
                )
                .item(
                    PopupMenuItem::new(tr!("git.panel.no_verify"))
                        .checked(no_verify)
                        .on_click(move |_, _, cx| {
                            v4.update(cx, |this, cx| {
                                this.git_panel.no_verify = !this.git_panel.no_verify;
                                cx.notify();
                            });
                        }),
                )
                .separator()
                .item(
                    PopupMenuItem::new(tr!("git.panel.stash_changes_ellipsis"))
                        .disabled(busy)
                        .on_click(move |_, window, cx| {
                            v5.update(cx, |this, cx| {
                                this.git_open_modal(
                                    GitModalDialog::StashPush { paths: None },
                                    window,
                                    cx,
                                );
                            });
                        }),
                );

            if !recent_msgs.is_empty() {
                let v_hist = view.clone();
                let msgs = recent_msgs.clone();
                menu = menu.separator().submenu(
                    tr!("git.panel.recent_commit_messages"),
                    window,
                    cx,
                    move |mut sub, _, _| {
                        for msg in &msgs {
                            let m = msg.clone();
                            let label = m.lines().next().unwrap_or(&m).to_string();
                            let vm = v_hist.clone();
                            sub = sub.item(PopupMenuItem::new(label).on_click(
                                move |_, window, cx| {
                                    vm.update(cx, |this, cx| {
                                        let input = this.git_panel.commit_input.clone();
                                        input
                                            .update(cx, |i, cx| i.set_value(m.clone(), window, cx));
                                        cx.notify();
                                    });
                                },
                            ));
                        }
                        sub
                    },
                );
            }
            menu
        });

    Some(
        v_flex()
            .w_full()
            .px_2()
            .pt_1p5()
            .pb_2()
            .gap_1p5()
            .flex_shrink_0()
            .child(
                v_flex()
                    .w_full()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(border_color)
                    .bg(card_bg)
                    .p(px(6.))
                    .gap(px(4.))
                    .when(show_amend_row, |card| {
                        card.child(
                            h_flex()
                                .w_full()
                                .h(px(20.))
                                .items_center()
                                .justify_between()
                                .child(
                                    Checkbox::new("git-commit-amend-chk")
                                        .xsmall()
                                        .checked(git.amend)
                                        .label(tr!("git.panel.amend_last_commit"))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.git_toggle_amend(window, cx);
                                        })),
                                )
                                .when_some(hint, |row, h| {
                                    row.child(
                                        div().text_size(px(10.5)).text_color(warning_fg).child(h),
                                    )
                                }),
                        )
                    })
                    .child(
                        Textarea::new(&git.commit_input)
                            .appearance(false)
                            .bordered(false)
                            .small(),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .pt(px(2.))
                            .gap_1p5()
                            .items_center()
                            .justify_between()
                            .child(
                                h_flex()
                                    .gap_1p5()
                                    .items_center()
                                    .child(commit_main_btn)
                                    .children(push_beside_btn),
                            )
                            .child(
                                h_flex()
                                    .items_center()
                                    .when(snap.operation.is_none() && !git.amend, |row| {
                                        row.child(super::ai_commit::button(wb, snap, busy, cx))
                                    })
                                    .child(commit_menu_btn),
                            ),
                    ),
            )
            .into_any_element(),
    )
}

#[inline(never)]
fn render_git_undo_bar(
    snap: &GitRepoSnapshot,
    busy: bool,
    has_card_above: bool,
    cx: &mut Context<PinaraWorkbench>,
) -> Option<AnyElement> {
    let last = snap.undoable_last_commit()?;
    let theme = cx.theme();
    let muted_fg = theme.muted_foreground;
    let primary_fg = theme.primary;
    let border_color = theme.sidebar_border;
    let accent_bg = theme.sidebar_accent;
    let subject = last.subject.clone();
    let short_oid = last.short_hash.clone();
    let full_oid = last.full_hash.clone();
    let rel_date = last.relative_date.clone();
    let view = cx.entity();

    Some(
        h_flex()
            .w_full()
            .h(px(28.))
            .px_2()
            .gap_1()
            .items_center()
            .flex_shrink_0()
            .when(!has_card_above, |row| {
                row.border_t_1().border_color(border_color)
            })
            .child(PinaraIcon::GitCommit.sized(12.5).text_color(muted_fg))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(11.5))
                    .text_color(muted_fg)
                    .truncate()
                    .child(subject),
            )
            .child(
                div()
                    .text_size(px(10.5))
                    .text_color(muted_fg.opacity(0.8))
                    .flex_shrink_0()
                    .child(rel_date),
            )
            .child(
                div()
                    .id("git-last-commit-undo")
                    .px_1p5()
                    .py(px(1.))
                    .rounded(px(4.))
                    .text_size(px(11.5))
                    .text_color(muted_fg)
                    .flex_shrink_0()
                    .when(!busy, |b| {
                        b.cursor_pointer()
                            .hover(move |s| s.bg(accent_bg).text_color(primary_fg))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.git_request_undo_last_commit(window, cx);
                            }))
                    })
                    .child(tr!("git.panel.undo")),
            )
            .child(
                Button::new("git-last-commit-more")
                    .ghost()
                    .with_size(px(20.))
                    .disabled(busy)
                    .icon(PinaraIcon::More)
                    .dropdown_menu_with_anchor(Anchor::BottomRight, move |menu, _, _| {
                        let v1 = view.clone();
                        let v2 = view.clone();
                        let v3 = view.clone();
                        let oid_cp = full_oid.clone();
                        let short_cp = short_oid.clone();
                        menu.item(
                            PopupMenuItem::new(tr!("git.panel.undo_commit_ellipsis")).on_click(
                                move |_, window, cx| {
                                    v1.update(cx, |this, cx| {
                                        this.git_request_undo_last_commit(window, cx);
                                    });
                                },
                            ),
                        )
                        .item(
                            PopupMenuItem::new(tr!("git.panel.amend_last_commit")).on_click(
                                move |_, window, cx| {
                                    v2.update(cx, |this, cx| this.git_toggle_amend(window, cx));
                                },
                            ),
                        )
                        .separator()
                        .item(
                            PopupMenuItem::new(tr!("git.panel.copy_commit_hash")).on_click(
                                move |_, _, cx| {
                                    v3.update(cx, |this, cx| {
                                        let notice = tr!(
                                            "git.panel.copied_commit_hash",
                                            hash = short_cp.as_str()
                                        );
                                        this.copy_text_to_clipboard(oid_cp.clone(), &notice, cx);
                                    });
                                },
                            ),
                        )
                    }),
            )
            .into_any_element(),
    )
}
