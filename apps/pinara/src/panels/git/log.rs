//! Winc-exact 3-Pane Git Log view (`view/git/log/*`).
//! Works seamlessly both docked inside the results panel and moved to the
//! main Editor area (`移至编辑区` / `移至面板`).

use std::collections::BTreeSet;

use gpui_kit::base::Disableable as _;
use gpui_kit::component::{
    ActiveTheme as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::Input,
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
    GitBranchTreeRow, GitCommitDetail, GitCommitFileChange, GitCommitInfo, GitLogBranchScope,
    GitLogDateFilter, GitRefKind, GitRepoSnapshot, author_avatar_index, build_branch_tree_rows, tr,
};
use pinara_engine::git::GitResetMode;

use crate::app::PinaraWorkbench;
use crate::icons::PinaraIcon;
use crate::panels::git::graph::{CommitGraphStyle, avatar_color, render_commit_graph_cell};
use crate::panels::git::{
    GitModalDialog, git_status_color, render_count_pill, render_tracking_counts,
};
use crate::ui;

const LOG_ROW_H: f32 = 24.0;
const BRANCHES_W: f32 = 200.0;
const DETAILS_W: f32 = 340.0;

#[inline(never)]
pub fn render_git_log_view(
    wb: &PinaraWorkbench,
    _window: &mut Window,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let Some(snap) = wb.git_panel.snapshot.as_ref() else {
        return ui::empty_state(
            tr!("git.log.not_git_repo_title"),
            tr!("git.log.not_git_repo_desc"),
            Button::new("git-log-empty-refresh")
                .small()
                .label(tr!("git.log.redetect"))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.refresh_git_status(window, cx);
                })),
            cx,
        );
    };

    let header = render_log_header(wb, snap, cx);
    let branches_pane = wb
        .git_panel
        .log
        .branches_visible
        .then(|| render_log_branches_pane(wb, snap, cx));
    let commit_list = render_log_commit_list(wb, snap, cx);
    let details_pane = wb
        .git_panel
        .log
        .details_visible
        .then(|| render_log_details_pane(wb, snap, cx));

    v_flex()
        .id("pinara-git-log-view")
        .size_full()
        .min_h_0()
        .bg(cx.theme().background)
        .child(header)
        .child(
            h_flex()
                .w_full()
                .flex_1()
                .min_h_0()
                .children(branches_pane)
                .child(commit_list)
                .children(details_pane),
        )
        .into_any_element()
}

#[inline(never)]
fn render_log_header(
    wb: &PinaraWorkbench,
    snap: &GitRepoSnapshot,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let theme = cx.theme();
    let border_color = theme.border;
    let muted_fg = theme.muted_foreground;
    let primary_fg = theme.primary;
    let accent_bg = theme.sidebar_accent;
    let log = &wb.git_panel.log;
    let branches_open = log.branches_visible;
    let details_open = log.details_visible;
    let in_editor = log.open_in_editor;
    let show_author = log.show_author_col;
    let show_date = log.show_date_col;
    let show_hash = log.show_hash_col;
    let view = cx.entity();

    let make_branches_toggle = |id: &'static str, cx: &mut Context<PinaraWorkbench>| {
        Button::new(id)
            .ghost()
            .with_size(px(24.))
            .icon(if branches_open {
                PinaraIcon::SidebarOpen
            } else {
                PinaraIcon::SidebarClosed
            })
            .when(branches_open, |b| b.bg(accent_bg))
            .tooltip(if branches_open {
                tr!("git.log.hide_branches")
            } else {
                tr!("git.log.show_branches")
            })
            .on_click(cx.listener(|this, _, _, cx| {
                this.git_panel.log.branches_visible = !this.git_panel.log.branches_visible;
                cx.notify();
            }))
    };

    // Left segment aligned with Branches sidebar
    let left_seg = branches_open.then(|| {
        h_flex()
            .w(px(BRANCHES_W))
            .h_full()
            .flex_shrink_0()
            .px_2()
            .gap_1p5()
            .items_center()
            .border_r_1()
            .border_color(border_color)
            .child(make_branches_toggle("git-log-toggle-branches-l", cx))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(Input::new(&log.branch_search_input).xsmall()),
            )
    });

    // Branch filter pill
    let branch_active =
        log.query.branch_scope != GitLogBranchScope::All || !log.query.branches.is_empty();
    let branch_val = if !log.query.branches.is_empty() {
        if log.query.branches.len() == 1 {
            log.query.branches[0].clone()
        } else {
            tr!("git.log.n_branches", count = log.query.branches.len())
        }
    } else {
        log.query.branch_scope.label().to_string()
    };
    let branches_for_menu = snap.branches.clone();
    let v_br = view.clone();
    let cur_scope = log.query.branch_scope;
    let cur_branches = log.query.branches.clone();
    let branch_pill = render_filter_pill_button(
        "git-log-pill-branch",
        tr!("git.log.pill_branch"),
        branch_val,
        branch_active,
    )
    .dropdown_caret(true)
    .dropdown_menu_with_anchor(Anchor::TopLeft, move |mut menu, _, _| {
        menu = ui::choice_menu(menu);
        let v_all = v_br.clone();
        let v_loc = v_br.clone();
        let v_rem = v_br.clone();
        menu = menu
            .item(
                PopupMenuItem::new(tr!("git.log.scope_all"))
                    .checked(cur_branches.is_empty() && cur_scope == GitLogBranchScope::All)
                    .on_click(move |_, window, cx| {
                        v_all.update(cx, |this, cx| {
                            this.git_panel.log.query.branches.clear();
                            this.git_panel.log.query.branch_scope = GitLogBranchScope::All;
                            this.git_panel.log.query.skip = 0;
                            this.reload_git_log(false, window, cx);
                        });
                    }),
            )
            .item(
                PopupMenuItem::new(tr!("git.log.scope_local"))
                    .checked(cur_branches.is_empty() && cur_scope == GitLogBranchScope::Local)
                    .on_click(move |_, window, cx| {
                        v_loc.update(cx, |this, cx| {
                            this.git_panel.log.query.branches.clear();
                            this.git_panel.log.query.branch_scope = GitLogBranchScope::Local;
                            this.git_panel.log.query.skip = 0;
                            this.reload_git_log(false, window, cx);
                        });
                    }),
            )
            .item(
                PopupMenuItem::new(tr!("git.log.scope_remote"))
                    .checked(cur_branches.is_empty() && cur_scope == GitLogBranchScope::Remote)
                    .on_click(move |_, window, cx| {
                        v_rem.update(cx, |this, cx| {
                            this.git_panel.log.query.branches.clear();
                            this.git_panel.log.query.branch_scope = GitLogBranchScope::Remote;
                            this.git_panel.log.query.skip = 0;
                            this.reload_git_log(false, window, cx);
                        });
                    }),
            )
            .separator();
        for br in branches_for_menu.iter().take(20) {
            let vb = v_br.clone();
            let name = br.name.clone();
            let checked = cur_branches.contains(&name);
            menu = menu.item(PopupMenuItem::new(name.clone()).checked(checked).on_click(
                move |_, window, cx| {
                    vb.update(cx, |this, cx| {
                        this.git_panel.log.query.branches = vec![name.clone()];
                        this.git_panel.log.query.skip = 0;
                        this.reload_git_log(false, window, cx);
                    });
                },
            ));
        }
        menu
    });

    // Author filter pill
    let authors: Vec<String> = log
        .commits
        .iter()
        .map(|c| c.author.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let cur_author = log.query.author.clone();
    let author_active = cur_author.is_some();
    let author_val = cur_author
        .clone()
        .unwrap_or_else(|| tr!("git.log.all").to_string());
    let v_au = view.clone();
    let author_pill = render_filter_pill_button(
        "git-log-pill-author",
        tr!("git.log.pill_author"),
        author_val,
        author_active,
    )
    .dropdown_caret(true)
    .dropdown_menu_with_anchor(Anchor::TopLeft, move |mut menu, _, _| {
        menu = ui::choice_menu(menu);
        let v_clear = v_au.clone();
        menu = menu.item(
            PopupMenuItem::new(tr!("git.log.all_authors"))
                .checked(cur_author.is_none())
                .on_click(move |_, window, cx| {
                    v_clear.update(cx, |this, cx| {
                        this.git_panel.log.query.author = None;
                        this.git_panel.log.query.skip = 0;
                        this.reload_git_log(false, window, cx);
                    });
                }),
        );
        if !authors.is_empty() {
            menu = menu.separator();
            for a in authors.iter().take(20) {
                let va = v_au.clone();
                let name = a.clone();
                let checked = cur_author.as_deref() == Some(name.as_str());
                menu = menu.item(PopupMenuItem::new(name.clone()).checked(checked).on_click(
                    move |_, window, cx| {
                        va.update(cx, |this, cx| {
                            this.git_panel.log.query.author = Some(name.clone());
                            this.git_panel.log.query.skip = 0;
                            this.reload_git_log(false, window, cx);
                        });
                    },
                ));
            }
        }
        menu
    });

    // Date filter pill
    let cur_date = log.query.date;
    let date_active = cur_date != GitLogDateFilter::All;
    let v_dt = view.clone();
    let date_pill = render_filter_pill_button(
        "git-log-pill-date",
        tr!("git.log.pill_date"),
        cur_date.label().to_string(),
        date_active,
    )
    .dropdown_caret(true)
    .dropdown_menu_with_anchor(Anchor::TopLeft, move |mut menu, _, _| {
        menu = ui::choice_menu(menu);
        for preset in GitLogDateFilter::ALL {
            let vd = v_dt.clone();
            menu = menu.item(
                PopupMenuItem::new(preset.label())
                    .checked(cur_date == preset)
                    .on_click(move |_, window, cx| {
                        vd.update(cx, |this, cx| {
                            this.git_panel.log.query.date = preset;
                            this.git_panel.log.query.skip = 0;
                            this.reload_git_log(false, window, cx);
                        });
                    }),
            );
        }
        menu
    });

    // Path filter pill
    let path_active = log.query.path.as_deref().is_some_and(|p| !p.is_empty());
    let path_val = log
        .query
        .path
        .clone()
        .filter(|p| !p.is_empty())
        .unwrap_or_else(|| tr!("git.log.all").to_string());
    let path_pill = render_filter_pill_button(
        "git-log-pill-path",
        tr!("git.log.pill_path"),
        path_val,
        path_active,
    )
    .on_click(cx.listener(|this, _, window, cx| {
        this.git_open_modal(GitModalDialog::LogPathFilter, window, cx);
    }));

    let has_filter = log.query.has_active_filter();
    let count_text = if log.loading {
        tr!("git.log.loading").to_string()
    } else if log.has_more {
        tr!("git.log.commit_count_more", count = log.commits.len())
    } else {
        tr!("git.log.commit_count", count = log.commits.len())
    };

    let v_col = view.clone();
    let cols_btn = Button::new("git-log-columns-more")
        .ghost()
        .with_size(px(24.))
        .icon(PinaraIcon::More)
        .tooltip(tr!("git.log.columns_settings"))
        .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
            let menu = ui::choice_menu(menu);
            let v1 = v_col.clone();
            let v2 = v_col.clone();
            let v3 = v_col.clone();
            menu.item(PopupMenuItem::label(tr!("git.log.visible_columns")))
                .item(
                    PopupMenuItem::new(tr!("git.log.col_author"))
                        .checked(show_author)
                        .on_click(move |_, _, cx| {
                            v1.update(cx, |this, cx| {
                                this.git_panel.log.show_author_col =
                                    !this.git_panel.log.show_author_col;
                                cx.notify();
                            });
                        }),
                )
                .item(
                    PopupMenuItem::new(tr!("git.log.col_date"))
                        .checked(show_date)
                        .on_click(move |_, _, cx| {
                            v2.update(cx, |this, cx| {
                                this.git_panel.log.show_date_col =
                                    !this.git_panel.log.show_date_col;
                                cx.notify();
                            });
                        }),
                )
                .item(
                    PopupMenuItem::new(tr!("git.log.col_hash"))
                        .checked(show_hash)
                        .on_click(move |_, _, cx| {
                            v3.update(cx, |this, cx| {
                                this.git_panel.log.show_hash_col =
                                    !this.git_panel.log.show_hash_col;
                                cx.notify();
                            });
                        }),
                )
        });

    let make_details_toggle = |id: &'static str, cx: &mut Context<PinaraWorkbench>| {
        Button::new(id)
            .ghost()
            .with_size(px(24.))
            .icon(PinaraIcon::SplitView)
            .when(details_open, |b| b.bg(accent_bg))
            .tooltip(if details_open {
                tr!("git.log.hide_details")
            } else {
                tr!("git.log.show_details")
            })
            .on_click(cx.listener(|this, _, _, cx| {
                this.git_panel.log.details_visible = !this.git_panel.log.details_visible;
                cx.notify();
            }))
    };

    let placement_btn = in_editor.then(|| {
        Button::new("git-log-placement-toggle")
            .ghost()
            .with_size(px(24.))
            .icon(PinaraIcon::PanelBottom)
            .tooltip(tr!("git.log.dock_to_bottom"))
            .on_click(cx.listener(|this, _, window, cx| {
                this.toggle_git_log_placement(window, cx);
            }))
    });

    let center_seg = h_flex()
        .flex_1()
        .min_w_0()
        .h_full()
        .px_2()
        .gap_1p5()
        .items_center()
        .justify_between()
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .gap_1p5()
                .items_center()
                .overflow_hidden()
                .when(!branches_open, |row| {
                    row.child(make_branches_toggle("git-log-toggle-branches-c", cx))
                })
                .child(
                    div()
                        .w(px(176.))
                        .flex_shrink_0()
                        .child(Input::new(&log.search_input).xsmall()),
                )
                .child(branch_pill)
                .child(author_pill)
                .child(date_pill)
                .child(path_pill)
                .when(has_filter, |row| {
                    row.child(
                        div()
                            .id("git-log-clear-filter")
                            .px_1p5()
                            .py_0p5()
                            .rounded(px(4.))
                            .text_size(px(11.5))
                            .text_color(primary_fg)
                            .cursor_pointer()
                            .hover(move |s| s.bg(primary_fg.opacity(0.12)))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.git_clear_log_filters(window, cx);
                            }))
                            .child(tr!("git.log.clear_filters")),
                    )
                }),
        )
        .child(
            h_flex()
                .gap_1()
                .items_center()
                .flex_shrink_0()
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(muted_fg)
                        .mr_1()
                        .child(count_text),
                )
                .child(cols_btn)
                .child(
                    Button::new("git-log-refresh-btn")
                        .ghost()
                        .with_size(px(24.))
                        .disabled(log.loading)
                        .icon(PinaraIcon::Refresh)
                        .tooltip(tr!("git.log.refresh_log"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.git_panel.log.query.skip = 0;
                            this.reload_git_log(false, window, cx);
                        })),
                )
                .children(placement_btn)
                .when(!details_open, |row| {
                    row.child(make_details_toggle("git-log-toggle-details-c", cx))
                })
                .when(in_editor && !details_open, |row| {
                    row.child(
                        Button::new("git-log-close-editor-a")
                            .ghost()
                            .with_size(px(24.))
                            .icon(PinaraIcon::Close)
                            .tooltip(tr!("git.log.close_log_view"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.close_git_log_view(cx);
                            })),
                    )
                }),
        );

    let right_seg = details_open.then(|| {
        h_flex()
            .w(px(DETAILS_W))
            .h_full()
            .flex_shrink_0()
            .px_2()
            .gap_1()
            .items_center()
            .justify_between()
            .border_l_1()
            .border_color(border_color)
            .child(
                div()
                    .text_size(px(11.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(muted_fg)
                    .child(tr!("git.log.commit_details")),
            )
            .child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .child(make_details_toggle("git-log-toggle-details-r", cx))
                    .when(in_editor, |row| {
                        row.child(
                            Button::new("git-log-close-editor-b")
                                .ghost()
                                .with_size(px(24.))
                                .icon(PinaraIcon::Close)
                                .tooltip(tr!("git.log.close_log_view"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.close_git_log_view(cx);
                                })),
                        )
                    }),
            )
    });

    h_flex()
        .w_full()
        .h(px(36.))
        .flex_shrink_0()
        .border_b_1()
        .border_color(border_color)
        .children(left_seg)
        .child(center_seg)
        .children(right_seg)
        .into_any_element()
}

fn render_filter_pill_button(
    id: &'static str,
    name: &'static str,
    value: String,
    active: bool,
) -> Button {
    let label = format!("{name}: {value}");
    let btn = Button::new(id).xsmall().label(label);
    if active { btn.primary() } else { btn }
}

// ---------------------------------------------------------------------------
// Left Pane: Collapsible Branches & Tags Tree
// ---------------------------------------------------------------------------

#[inline(never)]
fn render_log_branches_pane(
    wb: &PinaraWorkbench,
    snap: &GitRepoSnapshot,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let theme = cx.theme();
    let border_color = theme.border;
    let muted_fg = theme.muted_foreground;
    let accent_bg = theme.sidebar_accent;
    let primary_fg = theme.primary;
    let log = &wb.git_panel.log;
    let q = log
        .branch_search_input
        .read(cx)
        .value()
        .trim()
        .to_ascii_lowercase();
    let searching = !q.is_empty();

    let scope = log.query.branch_scope;
    let sel_branches = &log.query.branches;

    let mut list = v_flex().w_full().py_1().px_1p5().gap(px(1.));

    // Top 3 scope rows: 全部分支 / 本地分支 / 远程分支
    for (id, title, target_scope) in [
        (
            "log-scope-all",
            tr!("git.log.scope_all"),
            GitLogBranchScope::All,
        ),
        (
            "log-scope-local",
            tr!("git.log.scope_local"),
            GitLogBranchScope::Local,
        ),
        (
            "log-scope-remote",
            tr!("git.log.scope_remote"),
            GitLogBranchScope::Remote,
        ),
    ] {
        let active = sel_branches.is_empty() && scope == target_scope;
        list = list.child(
            h_flex()
                .id(id)
                .w_full()
                .h(px(LOG_ROW_H))
                .px_2()
                .rounded(px(5.))
                .items_center()
                .cursor_pointer()
                .when(active, |r| r.bg(primary_fg.opacity(0.14)))
                .hover(move |s| s.bg(accent_bg))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.git_panel.log.query.branches.clear();
                    this.git_panel.log.query.branch_scope = target_scope;
                    this.git_panel.log.query.skip = 0;
                    this.reload_git_log(false, window, cx);
                }))
                .child(
                    div()
                        .text_size(px(12.))
                        .when(active, |d| {
                            d.font_weight(FontWeight::MEDIUM).text_color(primary_fg)
                        })
                        .child(title),
                ),
        );
    }

    let local_items: Vec<(usize, &str)> = snap
        .branches
        .iter()
        .enumerate()
        .filter(|(_, b)| !b.is_remote)
        .filter(|(_, b)| !searching || b.name.to_ascii_lowercase().contains(&q))
        .map(|(i, b)| (i, b.name.as_str()))
        .collect();
    let remote_items: Vec<(usize, &str)> = snap
        .branches
        .iter()
        .enumerate()
        .filter(|(_, b)| b.is_remote)
        .filter(|(_, b)| !searching || b.name.to_ascii_lowercase().contains(&q))
        .map(|(i, b)| (i, b.name.as_str()))
        .collect();
    let tag_items: Vec<&pinara_core::GitTagInfo> = snap
        .tags
        .iter()
        .filter(|t| !searching || t.name.to_ascii_lowercase().contains(&q))
        .collect();

    if !local_items.is_empty() {
        let open = searching || !log.collapsed_branch_groups.contains("local");
        list = list.child(render_log_branch_group_hdr(
            "log-br-grp-local",
            tr!("git.log.group_local"),
            local_items.len(),
            open,
            "local",
            cx,
        ));
        if open {
            let rows = build_branch_tree_rows(
                &local_items,
                "log-local",
                searching,
                &log.collapsed_branch_folders,
            );
            for (ridx, row) in rows.into_iter().enumerate() {
                list = list.child(render_log_branch_row(wb, snap, row, ridx, "loc", cx));
            }
        }
    }

    if !remote_items.is_empty() {
        let open = searching || !log.collapsed_branch_groups.contains("remote");
        list = list.child(render_log_branch_group_hdr(
            "log-br-grp-remote",
            tr!("git.log.group_remote"),
            remote_items.len(),
            open,
            "remote",
            cx,
        ));
        if open {
            let rows = build_branch_tree_rows(
                &remote_items,
                "log-remote",
                searching,
                &log.collapsed_branch_folders,
            );
            for (ridx, row) in rows.into_iter().enumerate() {
                list = list.child(render_log_branch_row(wb, snap, row, ridx, "rem", cx));
            }
        }
    }

    if !tag_items.is_empty() {
        let open = searching || !log.collapsed_branch_groups.contains("tags");
        list = list.child(render_log_branch_group_hdr(
            "log-br-grp-tags",
            tr!("git.log.group_tags"),
            tag_items.len(),
            open,
            "tags",
            cx,
        ));
        if open {
            for (tidx, tag) in tag_items.into_iter().enumerate() {
                let name = tag.name.clone();
                let active = sel_branches.contains(&name);
                let name_click = name.clone();
                list = list.child(
                    h_flex()
                        .id(SharedString::from(format!("log-br-tag-{tidx}")))
                        .w_full()
                        .h(px(LOG_ROW_H))
                        .pl(px(18.))
                        .pr_1p5()
                        .rounded(px(5.))
                        .gap_1p5()
                        .items_center()
                        .cursor_pointer()
                        .when(active, |r| r.bg(primary_fg.opacity(0.14)))
                        .hover(move |s| s.bg(accent_bg))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.git_panel.log.query.branches = vec![name_click.clone()];
                            this.git_panel.log.query.skip = 0;
                            this.reload_git_log(false, window, cx);
                        }))
                        .child(PinaraIcon::Tag.sized(11.5).text_color(muted_fg))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(12.))
                                .truncate()
                                .child(name),
                        ),
                );
            }
        }
    }

    v_flex()
        .id("git-log-branches-scroll")
        .w(px(BRANCHES_W))
        .h_full()
        .flex_shrink_0()
        .border_r_1()
        .border_color(border_color)
        .overflow_y_scrollbar()
        .child(list)
        .into_any_element()
}

fn render_log_branch_group_hdr(
    id: &'static str,
    title: &'static str,
    count: usize,
    open: bool,
    key: &'static str,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let muted_fg = cx.theme().muted_foreground;
    let accent_bg = cx.theme().sidebar_accent;
    h_flex()
        .id(id)
        .w_full()
        .h(px(LOG_ROW_H))
        .px_1()
        .mt_1()
        .rounded(px(5.))
        .gap_1()
        .items_center()
        .cursor_pointer()
        .hover(move |s| s.bg(accent_bg.opacity(0.7)))
        .on_click(cx.listener(move |this, _, _, cx| {
            if !this.git_panel.log.collapsed_branch_groups.remove(key) {
                this.git_panel.log.collapsed_branch_groups.insert(key);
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

fn render_log_branch_row(
    wb: &PinaraWorkbench,
    snap: &GitRepoSnapshot,
    row: GitBranchTreeRow,
    ridx: usize,
    tag: &'static str,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let muted_fg = cx.theme().muted_foreground;
    let accent_bg = cx.theme().sidebar_accent;
    let primary_fg = cx.theme().primary;

    match row {
        GitBranchTreeRow::Folder {
            key,
            label,
            depth,
            collapsed,
        } => {
            let toggle_key = key.clone();
            h_flex()
                .id(SharedString::from(format!("log-br-dir-{tag}-{ridx}")))
                .w_full()
                .h(px(LOG_ROW_H))
                .pl(px(14. + depth as f32 * 14.))
                .pr_1p5()
                .rounded(px(5.))
                .gap_1()
                .items_center()
                .cursor_pointer()
                .hover(move |s| s.bg(accent_bg))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !this
                        .git_panel
                        .log
                        .collapsed_branch_folders
                        .remove(&toggle_key)
                    {
                        this.git_panel
                            .log
                            .collapsed_branch_folders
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
                    .sized(12.5)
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
            let Some(br) = snap.branches.get(index) else {
                return div().into_any_element();
            };
            let full_name = br.name.clone();
            let active = wb.git_panel.log.query.branches.contains(&full_name);
            let tracking = render_tracking_counts(br.behind, br.ahead, cx);
            let name_click = full_name.clone();
            let name_menu = full_name.clone();
            let is_current = br.is_current;
            let view = cx.entity();

            h_flex()
                .id(SharedString::from(format!("log-br-leaf-{tag}-{ridx}")))
                .w_full()
                .h(px(LOG_ROW_H))
                .pl(px(14. + depth as f32 * 14.))
                .pr_1p5()
                .rounded(px(5.))
                .gap_1()
                .items_center()
                .cursor_pointer()
                .when(active, |r| r.bg(primary_fg.opacity(0.14)))
                .hover(move |s| s.bg(accent_bg))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.git_panel.log.query.branches = vec![name_click.clone()];
                    this.git_panel.log.query.skip = 0;
                    this.reload_git_log(false, window, cx);
                }))
                .context_menu(move |mut menu, _, _| {
                    let v1 = view.clone();
                    let v2 = view.clone();
                    let v3 = view.clone();
                    let n1 = name_menu.clone();
                    let n2 = name_menu.clone();
                    let n3 = name_menu.clone();
                    if !is_current {
                        menu = menu.item(
                            PopupMenuItem::new(tr!(
                                "git.log.checkout_branch",
                                branch = n1.as_str()
                            ))
                            .on_click(move |_, window, cx| {
                                v1.update(cx, |this, cx| {
                                    this.git_switch_branch(n1.clone(), window, cx);
                                });
                            }),
                        );
                    }
                    menu.item(
                        PopupMenuItem::new(tr!("git.log.new_branch_from_branch")).on_click(
                            move |_, window, cx| {
                                v2.update(cx, |this, cx| {
                                    this.git_open_modal(
                                        GitModalDialog::NewBranch {
                                            base: Some(n2.clone()),
                                        },
                                        window,
                                        cx,
                                    );
                                });
                            },
                        ),
                    )
                    .item(
                        PopupMenuItem::new(tr!("git.log.copy_branch_name")).on_click(
                            move |_, _, cx| {
                                v3.update(cx, |this, cx| {
                                    let notice =
                                        tr!("git.log.copied_branch_name", branch = n3.as_str());
                                    this.copy_text_to_clipboard(n3.clone(), &notice, cx);
                                });
                            },
                        ),
                    )
                })
                .child(if is_current {
                    PinaraIcon::Check.sized(11.5).text_color(primary_fg)
                } else {
                    PinaraIcon::GitBranch.sized(11.5).text_color(muted_fg)
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(12.))
                        .when(active || is_current, |d| d.font_weight(FontWeight::MEDIUM))
                        .truncate()
                        .child(label),
                )
                .children(tracking)
                .into_any_element()
        }
    }
}

// ---------------------------------------------------------------------------
// Center Pane: Commit Graph & Configurable Table
// ---------------------------------------------------------------------------

#[inline(never)]
fn render_log_commit_list(
    wb: &PinaraWorkbench,
    snap: &GitRepoSnapshot,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let theme = cx.theme();
    let muted_fg = theme.muted_foreground;
    let accent_bg = theme.sidebar_accent;
    let primary_fg = theme.primary;
    let is_dark = theme.is_dark();
    let bg = theme.background;
    let log = &wb.git_panel.log;

    if let Some(ref err) = log.error {
        return v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .items_center()
            .justify_center()
            .p_4()
            .gap_1()
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .child(tr!("git.log.load_failed")),
            )
            .child(div().text_xs().text_color(muted_fg).child(err.clone()))
            .into_any_element();
    }

    if log.commits.is_empty() {
        let (title, detail) = if log.loading {
            (tr!("git.log.loading_commits"), "")
        } else if log.query.has_active_filter() {
            (
                tr!("git.log.no_matching_commits_title"),
                tr!("git.log.no_matching_commits_desc"),
            )
        } else {
            (
                tr!("git.log.no_commits_title"),
                tr!("git.log.no_commits_desc"),
            )
        };
        return v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .items_center()
            .justify_center()
            .p_4()
            .gap_1()
            .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(title))
            .when(!detail.is_empty(), |col| {
                col.child(div().text_xs().text_color(muted_fg).child(detail))
            })
            .into_any_element();
    }

    let focused_line = log.selected_oid.as_deref().and_then(|oid| {
        log.commits
            .iter()
            .position(|c| c.full_hash == oid)
            .and_then(|i| log.graph.get(i).map(|g| g.line))
    });
    let max_lanes_in_view = log.graph.iter().map(|g| g.width).max().unwrap_or(1).max(1);

    let graph_style = CommitGraphStyle {
        row_height: LOG_ROW_H,
        lane_step: 12.0,
        max_lanes: 10,
        is_dark,
        bg,
    };

    let mut list = v_flex().w_full().py_1();

    // Optional top "未提交的更改" row
    let dirty_count = snap.total_change_count();
    if dirty_count > 0 && !log.query.has_active_filter() {
        list = list.child(
            h_flex()
                .id("git-log-uncommitted-row")
                .w_full()
                .h(px(LOG_ROW_H))
                .px_2()
                .gap_2()
                .items_center()
                .cursor_pointer()
                .hover(move |s| s.bg(accent_bg))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.open_git_sidebar(window, cx);
                }))
                .child(
                    div()
                        .w(px(max_lanes_in_view.min(10) as f32 * 12.0 + 4.0))
                        .flex()
                        .items_center()
                        .pl(px(4.))
                        .child(
                            div()
                                .size(px(8.))
                                .rounded(px(999.))
                                .border_1()
                                .border_color(primary_fg),
                        ),
                )
                .child(
                    div()
                        .text_size(px(12.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(primary_fg)
                        .child(tr!("git.log.uncommitted_changes")),
                )
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(muted_fg)
                        .child(tr!("git.log.uncommitted_file_count", count = dirty_count)),
                ),
        );
    }

    let current_branch = snap.branch_display();
    for (idx, commit) in log.commits.iter().enumerate() {
        let graph_row = log.graph.get(idx);
        let selected = log.selected_oid.as_deref() == Some(commit.full_hash.as_str());
        list = list.child(render_log_commit_row(
            commit,
            graph_row,
            idx,
            selected,
            focused_line,
            max_lanes_in_view,
            graph_style,
            (log.show_author_col, log.show_date_col, log.show_hash_col),
            &current_branch,
            cx,
        ));
    }

    if log.has_more {
        list = list.child(
            h_flex().w_full().py_2().justify_center().child(
                Button::new("git-log-load-more")
                    .ghost()
                    .xsmall()
                    .disabled(log.loading)
                    .label(if log.loading {
                        tr!("git.log.loading_more")
                    } else {
                        tr!("git.log.load_more")
                    })
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.reload_git_log(true, window, cx);
                    })),
            ),
        );
    }

    v_flex()
        .id("git-log-list-scroll")
        .flex_1()
        .min_w(px(280.))
        .h_full()
        .overflow_y_scrollbar()
        .child(list)
        .into_any_element()
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn render_log_commit_row(
    commit: &GitCommitInfo,
    graph_row: Option<&pinara_core::GitGraphRow>,
    idx: usize,
    selected: bool,
    focused_line: Option<u32>,
    fixed_lanes: usize,
    style: CommitGraphStyle,
    (show_author, show_date, show_hash): (bool, bool, bool),
    current_branch: &str,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let theme = cx.theme();
    let muted_fg = theme.muted_foreground;
    let accent_bg = theme.sidebar_accent;
    let primary_fg = theme.primary;
    let mono_font = theme.mono_font_family.clone();
    let is_dark = theme.is_dark();

    let oid = commit.full_hash.clone();
    let short_oid = commit.short_hash.clone();
    let subject = commit.subject.clone();
    let subj_color = if commit.is_merge() {
        muted_fg
    } else {
        theme.foreground
    };

    let graph_el = graph_row.map(|g| {
        render_commit_graph_cell(
            g,
            commit,
            focused_line,
            CommitGraphStyle {
                bg: if selected { accent_bg } else { style.bg },
                ..style
            },
            fixed_lanes,
        )
    });

    // Inline ref badges (up to 2 shown + "+N" overflow pill)
    let mut ref_badges = Vec::new();
    for r in commit.parsed_refs.iter().take(2) {
        let is_head = r.kind == GitRefKind::Head;
        let (bg_c, border_c, fg_c) = match r.kind {
            GitRefKind::Head => {
                let (_, _, fg) = ui::resolve_tag_colors(ui::TagTone::Primary, theme);
                let bg = fg.opacity(if is_dark { 0.20 } else { 0.15 });
                (bg, fg.opacity(0.32), fg)
            }
            GitRefKind::LocalBranch => ui::resolve_tag_colors(ui::TagTone::Info, theme),
            GitRefKind::RemoteBranch => ui::resolve_tag_colors(ui::TagTone::Secondary, theme),
            GitRefKind::Tag => ui::resolve_tag_colors(ui::TagTone::Warning, theme),
        };
        ref_badges.push(
            div()
                .max_w(px(116.))
                .px(px(7.))
                .py(px(1.))
                .rounded_full()
                .bg(bg_c)
                .border_1()
                .border_color(border_c)
                .text_size(px(10.5))
                .font_weight(if is_head {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
                .text_color(fg_c)
                .truncate()
                .flex_shrink_0()
                .child(r.name.clone())
                .into_any_element(),
        );
    }
    if commit.parsed_refs.len() > 2 {
        let (over_bg, over_border, over_fg) = ui::resolve_tag_colors(ui::TagTone::Secondary, theme);
        ref_badges.push(
            div()
                .px(px(6.))
                .py(px(1.))
                .rounded_full()
                .bg(over_bg)
                .border_1()
                .border_color(over_border)
                .text_size(px(10.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(over_fg)
                .flex_shrink_0()
                .child(format!("+{}", commit.parsed_refs.len() - 2))
                .into_any_element(),
        );
    }

    let avatar_bg = avatar_color(author_avatar_index(&commit.author, 8), is_dark);
    let initial: String = commit
        .author
        .chars()
        .next()
        .map(|c| c.to_uppercase().to_string())
        .unwrap_or_else(|| "?".to_string());

    let oid_click = oid.clone();
    let oid_menu = oid.clone();
    let short_menu = short_oid.clone();
    let subj_menu = subject.clone();
    let br_menu = current_branch.to_string();
    let view = cx.entity();

    h_flex()
        .id(SharedString::from(format!("git-log-row-{idx}")))
        .w_full()
        .h(px(LOG_ROW_H))
        .px_2()
        .gap_2()
        .items_center()
        .cursor_pointer()
        .when(selected, |r| r.bg(primary_fg.opacity(0.14)))
        .hover(move |s| s.bg(accent_bg))
        .on_click(cx.listener(move |this, _, window, cx| {
            this.git_select_log_commit(oid_click.clone(), true, window, cx);
        }))
        .context_menu(move |menu, window, cx| {
            let v1 = view.clone();
            let v2 = view.clone();
            let v3 = view.clone();
            let v4 = view.clone();
            let v5 = view.clone();
            let v6 = view.clone();
            let v7 = view.clone();
            let v8 = view.clone();
            let v9 = view.clone();
            let o1 = oid_menu.clone();
            let s1 = short_menu.clone();
            let s2 = short_menu.clone();
            let m3 = subj_menu.clone();
            let o4 = oid_menu.clone();
            let o5 = oid_menu.clone();
            let o6 = oid_menu.clone();
            let s6 = short_menu.clone();
            let br6 = br_menu.clone();
            let o7 = oid_menu.clone();
            let o8 = oid_menu.clone();
            let o9 = oid_menu.clone();

            menu.item(
                PopupMenuItem::new(tr!("git.log.copy_hash")).on_click(move |_, _, cx| {
                    v1.update(cx, |this, cx| {
                        let notice = tr!("git.log.copied_hash", hash = s1.as_str());
                        this.copy_text_to_clipboard(o1.clone(), &notice, cx);
                    });
                }),
            )
            .item(
                PopupMenuItem::new(tr!("git.log.copy_short_hash")).on_click(move |_, _, cx| {
                    v2.update(cx, |this, cx| {
                        let notice = tr!("git.log.copied_short_hash", hash = s2.as_str());
                        this.copy_text_to_clipboard(s2.clone(), &notice, cx);
                    });
                }),
            )
            .item(
                PopupMenuItem::new(tr!("git.log.copy_message")).on_click(move |_, _, cx| {
                    v3.update(cx, |this, cx| {
                        this.copy_text_to_clipboard(m3.clone(), tr!("git.log.copied_message"), cx);
                    });
                }),
            )
            .separator()
            .item(
                PopupMenuItem::new(tr!("git.log.cherry_pick")).on_click(move |_, window, cx| {
                    v4.update(cx, |this, cx| {
                        this.git_cherry_pick_action(o4.clone(), window, cx)
                    });
                }),
            )
            .item(
                PopupMenuItem::new(tr!("git.log.checkout_detached")).on_click(
                    move |_, window, cx| {
                        v5.update(cx, |this, cx| {
                            this.git_switch_branch(o5.clone(), window, cx)
                        });
                    },
                ),
            )
            .submenu(
                tr!("git.log.reset_branch_to_here", branch = br6.as_str()),
                window,
                cx,
                move |sub, _, _| {
                    let vr1 = v6.clone();
                    let vr2 = v6.clone();
                    let vr3 = v6.clone();
                    let or1 = o6.clone();
                    let or2 = o6.clone();
                    let or3 = o6.clone();
                    let sr3 = s6.clone();
                    let br3 = br6.clone();
                    sub.item(PopupMenuItem::new(tr!("git.log.reset_soft")).on_click(
                        move |_, window, cx| {
                            vr1.update(cx, |this, cx| {
                                this.git_reset_to_action(
                                    or1.clone(),
                                    GitResetMode::Soft,
                                    window,
                                    cx,
                                );
                            });
                        },
                    ))
                    .item(PopupMenuItem::new(tr!("git.log.reset_mixed")).on_click(
                        move |_, window, cx| {
                            vr2.update(cx, |this, cx| {
                                this.git_reset_to_action(
                                    or2.clone(),
                                    GitResetMode::Mixed,
                                    window,
                                    cx,
                                );
                            });
                        },
                    ))
                    .separator()
                    .item(
                        PopupMenuItem::new(tr!("git.log.reset_hard_ellipsis")).on_click(
                            move |_, window, cx| {
                                vr3.update(cx, |this, cx| {
                                    this.git_open_modal(
                                        GitModalDialog::ConfirmHardReset {
                                            oid: or3.clone(),
                                            short_hash: sr3.clone(),
                                            branch: br3.clone(),
                                        },
                                        window,
                                        cx,
                                    );
                                });
                            },
                        ),
                    )
                },
            )
            .item(PopupMenuItem::new(tr!("git.log.revert_commit")).on_click(
                move |_, window, cx| {
                    v7.update(cx, |this, cx| {
                        this.git_revert_commit_action(o7.clone(), window, cx)
                    });
                },
            ))
            .separator()
            .item(
                PopupMenuItem::new(tr!("git.log.new_branch_from_commit")).on_click(
                    move |_, window, cx| {
                        v8.update(cx, |this, cx| {
                            this.git_open_modal(
                                GitModalDialog::NewBranch {
                                    base: Some(o8.clone()),
                                },
                                window,
                                cx,
                            );
                        });
                    },
                ),
            )
            .item(
                PopupMenuItem::new(tr!("git.log.new_tag_ellipsis")).on_click(
                    move |_, window, cx| {
                        v9.update(cx, |this, cx| {
                            this.git_open_modal(
                                GitModalDialog::NewTag {
                                    target_oid: Some(o9.clone()),
                                },
                                window,
                                cx,
                            );
                        });
                    },
                ),
            )
        })
        .children(graph_el)
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .gap_1p5()
                .items_center()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(12.))
                        .text_color(subj_color)
                        .truncate()
                        .child(subject),
                )
                .children(ref_badges),
        )
        .when(show_author, |row| {
            row.child(
                h_flex()
                    .w(px(120.))
                    .flex_shrink_0()
                    .gap_1p5()
                    .items_center()
                    .child(
                        div()
                            .size(px(15.))
                            .rounded(px(999.))
                            .bg(avatar_bg.opacity(0.22))
                            .flex()
                            .items_center()
                            .justify_center()
                            .flex_shrink_0()
                            .text_size(px(9.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(avatar_bg)
                            .child(initial),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(11.5))
                            .text_color(muted_fg)
                            .truncate()
                            .child(commit.author.clone()),
                    ),
            )
        })
        .when(show_date, |row| {
            row.child(
                div()
                    .w(px(112.))
                    .flex_shrink_0()
                    .text_right()
                    .font_family(mono_font.clone())
                    .text_size(px(11.))
                    .text_color(muted_fg)
                    .truncate()
                    .child(commit.local_date.clone()),
            )
        })
        .when(show_hash, |row| {
            row.child(
                div()
                    .w(px(58.))
                    .flex_shrink_0()
                    .text_right()
                    .font_family(mono_font)
                    .text_size(px(11.))
                    .text_color(muted_fg)
                    .child(short_oid),
            )
        })
        .into_any_element()
}

// ---------------------------------------------------------------------------
// Right Pane: Commit Details & Changed Files
// ---------------------------------------------------------------------------

#[inline(never)]
fn render_log_details_pane(
    wb: &PinaraWorkbench,
    _snap: &GitRepoSnapshot,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let theme = cx.theme();
    let border_color = theme.border;
    let muted_fg = theme.muted_foreground;
    let primary_fg = theme.primary;
    let log = &wb.git_panel.log;

    let body = if let Some(commit) = log.selected_commit() {
        render_selected_commit_details(wb, commit, log.detail.as_ref(), cx)
    } else {
        v_flex()
            .flex_1()
            .items_center()
            .justify_center()
            .p_4()
            .gap_1()
            .child(
                div()
                    .text_size(px(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .child(tr!("git.log.select_commit_title")),
            )
            .child(
                div()
                    .text_size(px(11.5))
                    .text_color(muted_fg)
                    .text_center()
                    .child(tr!("git.log.select_commit_desc")),
            )
            .into_any_element()
    };

    let can_go_back = !log.nav_back_stack.is_empty();
    let footer = h_flex()
        .w_full()
        .h(px(30.))
        .px_3()
        .flex_shrink_0()
        .border_t_1()
        .border_color(border_color)
        .items_center()
        .justify_between()
        .child(
            div()
                .text_size(px(11.))
                .text_color(muted_fg)
                .child(tr!("git.log.details_footer_hint")),
        )
        .when(can_go_back, |row| {
            row.child(
                div()
                    .id("git-log-nav-back")
                    .px_1p5()
                    .py(px(1.))
                    .rounded(px(4.))
                    .text_size(px(11.))
                    .text_color(primary_fg)
                    .cursor_pointer()
                    .hover(move |s| s.bg(primary_fg.opacity(0.12)))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.git_log_navigate_back(window, cx);
                    }))
                    .child(tr!("git.log.nav_back")),
            )
        });

    v_flex()
        .w(px(DETAILS_W))
        .h_full()
        .flex_shrink_0()
        .border_l_1()
        .border_color(border_color)
        .child(body)
        .child(footer)
        .into_any_element()
}

#[inline(never)]
fn render_selected_commit_details(
    wb: &PinaraWorkbench,
    commit: &GitCommitInfo,
    detail: Option<&GitCommitDetail>,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let theme = cx.theme();
    let muted_fg = theme.muted_foreground;
    let primary_fg = theme.primary;
    let border_color = theme.border;
    let mono_font = theme.mono_font_family.clone();
    let is_dark = theme.is_dark();
    let log = &wb.git_panel.log;

    let matching_detail = detail.filter(|d| d.full_hash == commit.full_hash);
    let full_msg = matching_detail
        .map(|d| d.message.as_str())
        .filter(|m| !m.is_empty())
        .unwrap_or(commit.subject.as_str());
    let (subject, body_text) = full_msg.split_once('\n').unwrap_or((full_msg, ""));
    let subject = subject.trim().to_string();
    let body_lines: Vec<String> = body_text.trim().lines().map(str::to_string).collect();
    let expanded = log.expanded_message_oid.as_deref() == Some(commit.full_hash.as_str());
    let foldable = body_lines.len() > 7;
    let shown_lines = if foldable && !expanded {
        6
    } else {
        body_lines.len()
    };
    let toggle_oid = commit.full_hash.clone();

    let avatar_bg = avatar_color(author_avatar_index(&commit.author, 8), is_dark);
    let initial: String = commit
        .author
        .chars()
        .next()
        .map(|c| c.to_uppercase().to_string())
        .unwrap_or_else(|| "?".to_string());

    let oid_copy = commit.full_hash.clone();
    let short_copy = commit.short_hash.clone();
    let first_parent = commit.parents.first().cloned();

    let mut content = v_flex()
        .w_full()
        .p_3()
        .gap_2()
        // Subject
        .child(
            div()
                .w_full()
                .text_size(px(13.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(subject),
        )
        // Body
        .when(!body_lines.is_empty(), |col| {
            let mut bcol = v_flex().w_full().gap(px(2.));
            for line in body_lines.iter().take(shown_lines) {
                bcol = bcol.child(div().text_size(px(11.5)).text_color(muted_fg).child(
                    if line.is_empty() {
                        " ".to_string()
                    } else {
                        line.clone()
                    },
                ));
            }
            if foldable {
                let lbl = if expanded {
                    tr!("git.log.collapse").to_string()
                } else {
                    tr!(
                        "git.log.expand_remaining_lines",
                        count = body_lines.len() - shown_lines
                    )
                };
                bcol = bcol.child(
                    div()
                        .id("git-log-detail-toggle-msg")
                        .pt(px(2.))
                        .text_size(px(11.5))
                        .text_color(primary_fg)
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if this.git_panel.log.expanded_message_oid.as_deref()
                                == Some(toggle_oid.as_str())
                            {
                                this.git_panel.log.expanded_message_oid = None;
                            } else {
                                this.git_panel.log.expanded_message_oid = Some(toggle_oid.clone());
                            }
                            cx.notify();
                        }))
                        .child(lbl),
                );
            }
            col.child(bcol)
        })
        // Wrapping Ref Badges
        .when(!commit.parsed_refs.is_empty(), |col| {
            let mut wrap = h_flex().w_full().flex_wrap().gap_1();
            for (ridx, r) in commit.parsed_refs.iter().enumerate() {
                let is_head = r.kind == GitRefKind::Head;
                let (bg_c, border_c, fg_c) = match r.kind {
                    GitRefKind::Head => {
                        let (_, _, fg) = ui::resolve_tag_colors(ui::TagTone::Primary, theme);
                        let bg = fg.opacity(if theme.is_dark() { 0.20 } else { 0.15 });
                        (bg, fg.opacity(0.32), fg)
                    }
                    GitRefKind::LocalBranch => ui::resolve_tag_colors(ui::TagTone::Info, theme),
                    GitRefKind::RemoteBranch => {
                        ui::resolve_tag_colors(ui::TagTone::Secondary, theme)
                    }
                    GitRefKind::Tag => ui::resolve_tag_colors(ui::TagTone::Warning, theme),
                };
                let rname = r.name.clone();
                wrap = wrap.child(
                    div()
                        .id(SharedString::from(format!("git-detail-ref-{ridx}")))
                        .px(px(8.))
                        .py(px(1.5))
                        .rounded_full()
                        .bg(bg_c)
                        .border_1()
                        .border_color(border_c)
                        .text_size(px(11.))
                        .font_weight(if is_head {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::MEDIUM
                        })
                        .text_color(fg_c)
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let notice = tr!("git.log.copied_ref", name = rname.as_str());
                            this.copy_text_to_clipboard(rname.clone(), &notice, cx);
                        }))
                        .child(r.name.clone()),
                );
            }
            col.child(wrap)
        })
        // Author + Email + Date
        .child(
            v_flex()
                .w_full()
                .gap(px(3.))
                .child(
                    h_flex()
                        .w_full()
                        .gap_1p5()
                        .items_center()
                        .child(
                            div()
                                .size(px(16.))
                                .rounded(px(999.))
                                .bg(avatar_bg.opacity(0.22))
                                .flex()
                                .items_center()
                                .justify_center()
                                .flex_shrink_0()
                                .text_size(px(10.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(avatar_bg)
                                .child(initial),
                        )
                        .child(
                            div()
                                .text_size(px(12.))
                                .font_weight(FontWeight::MEDIUM)
                                .child(commit.author.clone()),
                        )
                        .when(!commit.email.is_empty(), |row| {
                            row.child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(11.))
                                    .text_color(muted_fg)
                                    .truncate()
                                    .child(commit.email.clone()),
                            )
                        }),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(muted_fg)
                                .child(commit.local_date.clone()),
                        )
                        .child(
                            div()
                                .text_size(px(11.))
                                .text_color(muted_fg.opacity(0.8))
                                .child(commit.relative_date.clone()),
                        ),
                ),
        )
        // Hash + Parents
        .child(
            h_flex()
                .w_full()
                .flex_wrap()
                .gap_x_3()
                .gap_y_1()
                .items_center()
                .child(
                    h_flex()
                        .gap_1p5()
                        .items_center()
                        .child(
                            div()
                                .text_size(px(11.))
                                .text_color(muted_fg)
                                .child(tr!("git.log.label_commit")),
                        )
                        .child(
                            div()
                                .id("git-detail-copy-oid")
                                .font_family(mono_font.clone())
                                .text_size(px(11.5))
                                .text_color(primary_fg)
                                .cursor_pointer()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let notice =
                                        tr!("git.log.copied_hash", hash = short_copy.as_str());
                                    this.copy_text_to_clipboard(oid_copy.clone(), &notice, cx);
                                }))
                                .child(commit.short_hash.clone()),
                        ),
                )
                .when(!commit.parents.is_empty(), |row| {
                    let mut p_row = h_flex().gap_1p5().items_center().child(
                        div()
                            .text_size(px(11.))
                            .text_color(muted_fg)
                            .child(tr!("git.log.label_parents")),
                    );
                    for (pidx, parent) in commit.parents.iter().enumerate() {
                        let p_full = parent.clone();
                        let p_short = parent[..parent.len().min(7)].to_string();
                        p_row = p_row.child(
                            div()
                                .id(SharedString::from(format!("git-detail-parent-{pidx}")))
                                .font_family(mono_font.clone())
                                .text_size(px(11.5))
                                .text_color(primary_fg)
                                .cursor_pointer()
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.git_select_log_commit(p_full.clone(), true, window, cx);
                                }))
                                .child(p_short),
                        );
                    }
                    row.child(p_row)
                }),
        );

    // Containing branches
    if let Some(d) = matching_detail
        && !d.branches.is_empty()
    {
        let preview: Vec<&str> = d.branches.iter().take(4).map(String::as_str).collect();
        let extra = d.branches.len().saturating_sub(4);
        let mut br_text = preview.join(" · ");
        if extra > 0 {
            br_text.push_str(&tr!("git.log.more_branches_suffix", count = extra));
        }
        content = content.child(
            h_flex()
                .w_full()
                .gap_1p5()
                .items_start()
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(muted_fg)
                        .flex_shrink_0()
                        .child(tr!("git.log.label_branches")),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(11.))
                        .text_color(theme.foreground.opacity(0.85))
                        .child(br_text),
                ),
        );
    }

    content = content.child(div().w_full().h(px(1.)).my_1().bg(border_color));

    // Changed files section
    if let Some(ref err) = log.detail_error {
        content = content.child(div().text_xs().text_color(theme.warning).child(err.clone()));
    } else if log.detail_loading && matching_detail.is_none() {
        content = content.child(
            div()
                .text_xs()
                .text_color(muted_fg)
                .child(tr!("git.log.loading_changed_files")),
        );
    } else if let Some(d) = matching_detail {
        let total_added: usize = d.files.iter().map(|f| f.added).sum();
        let total_removed: usize = d.files.iter().map(|f| f.removed).sum();

        content = content.child(
            h_flex().w_full().items_center().justify_between().child(
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .child(
                        div()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(muted_fg)
                            .child(tr!("git.log.changed_files_count", count = d.files.len())),
                    )
                    .when(total_added > 0, |r| {
                        r.child(
                            div()
                                .text_size(px(11.))
                                .text_color(theme.success)
                                .child(format!("+{total_added}")),
                        )
                    })
                    .when(total_removed > 0, |r| {
                        r.child(
                            div()
                                .text_size(px(11.))
                                .text_color(theme.danger)
                                .child(format!("−{total_removed}")),
                        )
                    }),
            ),
        );

        let mut file_col = v_flex().w_full().gap(px(1.));
        for (fidx, file) in d.files.iter().enumerate() {
            file_col = file_col.child(render_commit_detail_file_row(
                file,
                fidx,
                &commit.full_hash,
                first_parent.as_deref(),
                cx,
            ));
        }
        content = content.child(file_col);
    }

    v_flex()
        .id("git-log-details-scroll")
        .w_full()
        .flex_1()
        .min_h_0()
        .overflow_y_scrollbar()
        .child(content)
        .into_any_element()
}

#[inline(never)]
fn render_commit_detail_file_row(
    file: &GitCommitFileChange,
    idx: usize,
    commit_oid: &str,
    parent_oid: Option<&str>,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let theme = cx.theme();
    let muted_fg = theme.muted_foreground;
    let accent_bg = theme.sidebar_accent;
    let status_color = git_status_color(file.status, cx);
    let (file_name, parent_dir) = match file.rel_path.rsplit_once('/') {
        Some((dir, name)) => (name.to_string(), Some(dir.to_string())),
        None => (file.rel_path.clone(), None),
    };

    // Five-square proportional diff stat bar
    let total = file.added + file.removed;
    let (green_sq, red_sq) = if file.binary || total == 0 {
        (0usize, 0usize)
    } else {
        let g = ((file.added * 5) as f32 / total as f32).round() as usize;
        let r = ((file.removed * 5) as f32 / total as f32).round() as usize;
        let g = if file.added > 0 && g == 0 {
            1
        } else {
            g.min(5)
        };
        let r = if file.removed > 0 && r == 0 {
            1
        } else {
            r.min(5usize.saturating_sub(g))
        };
        (g, r)
    };
    let mut blocks = h_flex().gap(px(1.5)).items_center().flex_shrink_0();
    for b in 0..5 {
        let color = if b < green_sq {
            theme.success
        } else if b < green_sq + red_sq {
            theme.danger
        } else {
            theme.muted
        };
        blocks = blocks.child(div().size(px(5.)).rounded(px(1.)).bg(color));
    }

    let c_oid = commit_oid.to_string();
    let p_oid = parent_oid.map(str::to_string);
    let rel = file.rel_path.clone();
    let rel_tooltip = rel.clone();
    let orig = file.orig_path.clone();

    h_flex()
        .id(SharedString::from(format!("git-detail-file-{idx}")))
        .w_full()
        .h(px(25.))
        .pl(px(6.))
        .pr_1p5()
        .rounded(px(5.))
        .gap_1p5()
        .items_center()
        .cursor_pointer()
        .hover(move |s| s.bg(accent_bg))
        .tooltip(move |window, cx| {
            gpui_kit::component::tooltip::Tooltip::new(rel_tooltip.clone()).build(window, cx)
        })
        .on_click(cx.listener(move |this, _, window, cx| {
            this.open_git_commit_file_diff(
                c_oid.clone(),
                p_oid.clone(),
                rel.clone(),
                orig.clone(),
                window,
                cx,
            );
        }))
        .child(ui::file_type_icon(&file_name, cx))
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .gap_1()
                .items_center()
                .child(div().text_size(px(12.)).truncate().child(file_name))
                .when_some(parent_dir, |row, d| {
                    row.child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(10.5))
                            .text_color(muted_fg)
                            .truncate()
                            .child(d),
                    )
                }),
        )
        .child(if file.binary {
            div()
                .text_size(px(10.5))
                .text_color(muted_fg)
                .child(tr!("git.log.binary"))
                .into_any_element()
        } else {
            h_flex()
                .gap_1()
                .items_center()
                .flex_shrink_0()
                .when(file.added > 0, |r| {
                    r.child(
                        div()
                            .text_size(px(10.5))
                            .text_color(theme.success.opacity(0.8))
                            .child(format!("+{}", file.added)),
                    )
                })
                .when(file.removed > 0, |r| {
                    r.child(
                        div()
                            .text_size(px(10.5))
                            .text_color(theme.danger.opacity(0.8))
                            .child(format!("−{}", file.removed)),
                    )
                })
                .child(blocks)
                .into_any_element()
        })
        .child(
            div()
                .w(px(12.))
                .text_center()
                .text_size(px(10.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(status_color)
                .flex_shrink_0()
                .child(file.status.badge()),
        )
        .into_any_element()
}
