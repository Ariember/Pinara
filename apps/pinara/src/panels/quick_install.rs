use std::collections::{BTreeMap, BTreeSet};

use gpui_kit::base::Disableable as _;
use gpui_kit::component::{
    ActiveTheme as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    menu::{DropdownMenu as _, PopupMenuItem},
    tooltip::Tooltip,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Anchor, AnyElement, Context, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, Task, div, px,
};
use pinara_core::{
    InstallJobId, InstallRecipe, InstallTarget, MAX_INSTALL_RECENT_LINES, PackageManagerKind,
    available_recipes_for_target, recipes_for_target, recommended_recipe_for_target, tr,
};
use pinara_engine::{
    format::FormatterAvailability, install::PackageManagerInventory, process::CancelToken,
};

use crate::app::PinaraWorkbench;
use crate::icons::PinaraIcon;
use crate::ui::{self, Tag};

/// UI lifecycle state of a quick-install job for a given target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallJobUiStatus {
    Installing {
        latest_line: Option<String>,
        recent_lines: Vec<String>,
    },
    Succeeded {
        summary: String,
    },
    Failed {
        summary: String,
        detail: String,
    },
    Cancelled,
}

impl InstallJobUiStatus {
    pub fn is_installing(&self) -> bool {
        matches!(self, InstallJobUiStatus::Installing { .. })
    }

    pub fn is_failed(&self) -> bool {
        matches!(self, InstallJobUiStatus::Failed { .. })
    }
}

/// Active or recently finished quick-install job tracked by [`QuickInstallState`].
pub struct InstallJobEntry {
    pub job_id: InstallJobId,
    pub primary_target: InstallTarget,
    pub recipe: InstallRecipe,
    pub status: InstallJobUiStatus,
    pub cancel: Option<CancelToken>,
    pub _task: Task<()>,
}

impl InstallJobEntry {
    pub fn push_progress_line(&mut self, line: String) {
        if let InstallJobUiStatus::Installing {
            latest_line,
            recent_lines,
        } = &mut self.status
        {
            if recent_lines.last().is_some_and(|prev| prev == &line) {
                return;
            }
            if recent_lines.len() >= MAX_INSTALL_RECENT_LINES {
                recent_lines.remove(0);
            }
            recent_lines.push(line.clone());
            *latest_line = Some(line);
        }
    }
}

/// Workbench-owned state for package manager detection, async formatter probes,
/// and quick-install tasks across Toolchain, Language Server, and Format settings.
pub struct QuickInstallState {
    pub inventory: PackageManagerInventory,
    pub inventory_loaded: bool,
    pub inventory_probing: bool,
    pub inventory_task: Task<()>,

    pub formatter_probes: BTreeMap<String, FormatterAvailability>,
    pub formatter_probes_loaded: bool,
    pub formatter_probing: bool,
    pub formatter_probe_epoch: u64,
    pub formatter_probe_task: Task<()>,

    pub next_job_id: u64,
    pub jobs: BTreeMap<InstallTarget, InstallJobEntry>,

    #[cfg(test)]
    pub test_inventory_override: Option<PackageManagerInventory>,
}

impl Default for QuickInstallState {
    fn default() -> Self {
        Self::new()
    }
}

impl QuickInstallState {
    pub fn new() -> Self {
        Self {
            inventory: PackageManagerInventory::default(),
            inventory_loaded: false,
            inventory_probing: false,
            inventory_task: Task::ready(()),
            formatter_probes: BTreeMap::new(),
            formatter_probes_loaded: false,
            formatter_probing: false,
            formatter_probe_epoch: 0,
            formatter_probe_task: Task::ready(()),
            next_job_id: 1,
            jobs: BTreeMap::new(),
            #[cfg(test)]
            test_inventory_override: None,
        }
    }

    pub fn alloc_job_id(&mut self) -> InstallJobId {
        let id = InstallJobId(self.next_job_id);
        self.next_job_id = self.next_job_id.saturating_add(1);
        id
    }

    pub fn available_managers(&self) -> BTreeSet<PackageManagerKind> {
        self.inventory.available_kinds()
    }

    /// Finds the active or most relevant install job affecting `target`
    /// (including shared-package bundles such as `LLVM.LLVM` covering both `clangd` and `clang-format`).
    pub fn job_for_target(&self, target: InstallTarget) -> Option<&InstallJobEntry> {
        if let Some(direct) = self.jobs.get(&target) {
            return Some(direct);
        }
        // Prefer an actively installing shared job before falling back to any finished shared job.
        self.jobs
            .values()
            .find(|job| job.status.is_installing() && job.recipe.provides.contains(&target))
            .or_else(|| {
                self.jobs
                    .values()
                    .find(|job| job.recipe.provides.contains(&target))
            })
    }

    pub fn is_installing(&self, target: InstallTarget) -> bool {
        self.job_for_target(target)
            .is_some_and(|job| job.status.is_installing())
    }

    pub fn cancel_all(&mut self) {
        self.inventory_probing = false;
        self.inventory_task = Task::ready(());
        self.formatter_probing = false;
        self.formatter_probe_task = Task::ready(());
        for job in self.jobs.values_mut() {
            if let Some(token) = job.cancel.take() {
                token.cancel();
            }
            if job.status.is_installing() {
                job.status = InstallJobUiStatus::Cancelled;
            }
            job._task = Task::ready(());
        }
    }

    pub fn formatter_probe(&self, language_id: &str) -> Option<&FormatterAvailability> {
        self.formatter_probes.get(language_id)
    }
}

/// Renders compact quick-install action controls for a missing tool, language server, or formatter.
#[inline(never)]
pub fn render_quick_install_controls(
    id_prefix: &str,
    target: InstallTarget,
    primary_label: Option<&'static str>,
    emphasize_primary: bool,
    wb: &PinaraWorkbench,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let qi = &wb.quick_install;
    let job = qi.job_for_target(target);
    let is_installing = job.is_some_and(|j| j.status.is_installing());
    let last_failed = job.is_some_and(|j| j.status.is_failed());

    if is_installing {
        let cancel_target = job.map(|j| j.primary_target).unwrap_or(target);
        return h_flex()
            .gap(px(4.))
            .items_center()
            .flex_shrink_0()
            .child(
                Tag::info()
                    .small()
                    .child(tr!("settings.install.status_installing")),
            )
            .child(
                Button::new(SharedString::from(format!("btn-qi-cancel-{id_prefix}")))
                    .danger()
                    .ghost()
                    .small()
                    .compact()
                    .label(tr!("settings.install.cancel"))
                    .tooltip(tr!("settings.install.cancel_tooltip"))
                    .on_click(cx.listener(move |this, _, _window, cx| {
                        this.cancel_quick_install(cancel_target, cx);
                    })),
            )
            .into_any_element();
    }

    if qi.inventory_probing && !qi.inventory_loaded {
        return Button::new(SharedString::from(format!("btn-qi-loading-{id_prefix}")))
            .ghost()
            .small()
            .compact()
            .disabled(true)
            .label(tr!("settings.install.checking_sources"))
            .into_any_element();
    }

    let available_mgrs = qi.available_managers();
    let available_recipes = available_recipes_for_target(target, &available_mgrs);
    let all_recipes = recipes_for_target(target);
    let recommended = recommended_recipe_for_target(target, &available_mgrs);
    let view = cx.entity();

    if let Some(rec) = recommended {
        let rec_id = rec.id;
        let cmd_preview = rec.command_preview();
        let tooltip_text = match rec.note() {
            Some(note) => tr!(
                "settings.install.install_via_tooltip_with_note",
                manager = rec.manager.display_name(),
                command = &cmd_preview,
                note = note
            ),
            None => tr!(
                "settings.install.install_via_tooltip",
                manager = rec.manager.display_name(),
                command = &cmd_preview
            ),
        };
        let label = if last_failed {
            tr!("settings.install.retry_install")
        } else {
            primary_label.unwrap_or(tr!("settings.install.quick_install"))
        };

        let mut run_btn = Button::new(SharedString::from(format!("btn-qi-run-{id_prefix}")))
            .small()
            .compact()
            .icon(PinaraIcon::Download)
            .label(label)
            .tooltip(tooltip_text)
            .on_click(cx.listener(move |this, _, window, cx| {
                this.start_quick_install(target, Some(rec_id), window, cx);
            }));
        run_btn = if emphasize_primary {
            run_btn.primary()
        } else {
            run_btn.outline()
        };

        let avail_for_menu = available_recipes.clone();
        let rec_cmd_for_copy = cmd_preview.clone();
        let url_for_menu = target.official_download_url();
        let view_for_menu = view.clone();

        let more_btn = Button::new(SharedString::from(format!("btn-qi-more-{id_prefix}")))
            .ghost()
            .with_size(px(ui::ICON_BTN_COMPACT))
            .icon(PinaraIcon::ChevronDown)
            .tooltip(tr!("settings.install.more_options_tooltip"))
            .dropdown_menu_with_anchor(Anchor::BottomRight, move |mut menu, _, _| {
                menu = menu.item(PopupMenuItem::label(tr!(
                    "settings.install.menu_install_target",
                    target = target.display_name()
                )));
                for recipe in &avail_for_menu {
                    let v = view_for_menu.clone();
                    let rid = recipe.id;
                    let item_label = match recipe.note() {
                        Some(note) => format!("{} · {}", recipe.label, note),
                        None => recipe.label.to_string(),
                    };
                    menu = menu.item(PopupMenuItem::new(item_label).on_click(
                        move |_, window, cx| {
                            v.update(cx, |this, cx| {
                                this.start_quick_install(target, Some(rid), window, cx);
                            });
                        },
                    ));
                }

                let v_copy = view_for_menu.clone();
                let cmd_copy = rec_cmd_for_copy.clone();
                let v_url = view_for_menu.clone();
                let v_refresh = view_for_menu.clone();
                menu = menu
                    .separator()
                    .item(
                        PopupMenuItem::new(tr!("settings.install.menu_copy_recommended_cmd"))
                            .on_click(move |_, _, cx| {
                                v_copy.update(cx, |this, cx| {
                                    this.copy_text_to_clipboard(
                                        cmd_copy.clone(),
                                        tr!("settings.install.copied_install_cmd"),
                                        cx,
                                    );
                                });
                            }),
                    )
                    .item(
                        PopupMenuItem::new(tr!("settings.install.menu_open_official_download"))
                            .on_click(move |_, _, cx| {
                                v_url.update(cx, |this, cx| {
                                    this.open_external_url(url_for_menu, cx);
                                });
                            }),
                    )
                    .item(
                        PopupMenuItem::new(tr!("settings.install.menu_redetect_managers"))
                            .on_click(move |_, window, cx| {
                                v_refresh.update(cx, |this, cx| {
                                    this.refresh_package_managers(window, cx);
                                });
                            }),
                    );
                menu
            });

        return h_flex()
            .gap(px(2.))
            .items_center()
            .flex_shrink_0()
            .child(run_btn)
            .child(more_btn)
            .into_any_element();
    }

    // Fallback when no matching local package manager is installed
    let url_for_menu = target.official_download_url();
    let required_mgrs: Vec<&'static str> = all_recipes
        .iter()
        .map(|r| r.manager.display_name())
        .collect();
    let missing_hint = tr!(
        "settings.install.missing_managers_hint",
        managers = required_mgrs.join(" / ")
    );

    Button::new(SharedString::from(format!("btn-qi-guide-{id_prefix}")))
        .outline()
        .small()
        .compact()
        .icon(PinaraIcon::Download)
        .label(tr!("settings.install.install_guide"))
        .tooltip(tr!(
            "settings.install.install_guide_tooltip",
            hint = &missing_hint
        ))
        .dropdown_menu_with_anchor(Anchor::BottomRight, move |mut menu, _, _| {
            menu = menu.item(PopupMenuItem::label(missing_hint.clone()));
            for recipe in all_recipes {
                let v_copy = view.clone();
                let cmd = recipe.command_preview();
                let label = tr!("settings.install.menu_copy_cmd", command = &cmd);
                menu = menu.item(PopupMenuItem::new(label).on_click(move |_, _, cx| {
                    v_copy.update(cx, |this, cx| {
                        this.copy_text_to_clipboard(
                            cmd.clone(),
                            tr!("settings.install.copied_install_cmd"),
                            cx,
                        );
                    });
                }));
            }
            let v_url = view.clone();
            let v_refresh = view.clone();
            menu =
                menu.separator()
                    .item(
                        PopupMenuItem::new(tr!("settings.install.menu_open_official_download"))
                            .on_click(move |_, _, cx| {
                                v_url.update(cx, |this, cx| {
                                    this.open_external_url(url_for_menu, cx);
                                });
                            }),
                    )
                    .item(
                        PopupMenuItem::new(tr!("settings.install.menu_redetect_managers"))
                            .on_click(move |_, window, cx| {
                                v_refresh.update(cx, |this, cx| {
                                    this.refresh_package_managers(window, cx);
                                });
                            }),
                    );
            menu
        })
        .into_any_element()
}

/// Renders an inline live progress / completion / error strip for an active or recent install job.
#[inline(never)]
pub fn render_quick_install_feedback(
    id_prefix: &str,
    target: InstallTarget,
    wb: &PinaraWorkbench,
    cx: &mut Context<PinaraWorkbench>,
) -> Option<AnyElement> {
    let job = wb.quick_install.job_for_target(target)?;
    let theme = cx.theme();
    let primary_target = job.primary_target;
    let cmd_preview = job.recipe.command_preview();

    let (text_color, bg_color, border_color, line_text, tooltip_text, can_dismiss) =
        match &job.status {
            InstallJobUiStatus::Installing {
                latest_line,
                recent_lines,
            } => {
                let msg = match latest_line {
                    Some(line) => tr!(
                        "settings.install.progress_with_line",
                        manager = job.recipe.manager.display_name(),
                        package = job.recipe.package_spec,
                        line = line
                    ),
                    None => tr!(
                        "settings.install.progress_starting",
                        manager = job.recipe.manager.display_name(),
                        package = job.recipe.package_spec
                    ),
                };
                let tip = if recent_lines.is_empty() {
                    tr!("settings.install.command_line", command = &cmd_preview)
                } else {
                    tr!(
                        "settings.install.command_with_output",
                        command = &cmd_preview,
                        output = recent_lines.join("\n")
                    )
                };
                (
                    theme.info,
                    theme.info.opacity(0.08),
                    theme.info.opacity(0.32),
                    msg,
                    tip,
                    false,
                )
            }
            InstallJobUiStatus::Succeeded { summary } => (
                theme.success,
                theme.success.opacity(0.08),
                theme.success.opacity(0.32),
                summary.clone(),
                tr!(
                    "settings.install.succeeded_tooltip",
                    summary = summary,
                    command = &cmd_preview
                ),
                true,
            ),
            InstallJobUiStatus::Failed { summary, detail } => (
                theme.danger,
                theme.danger.opacity(0.08),
                theme.danger.opacity(0.35),
                tr!(
                    "settings.install.failed_inline",
                    summary = summary,
                    detail = detail
                ),
                tr!(
                    "settings.install.failed_tooltip",
                    summary = summary,
                    command = &cmd_preview,
                    detail = detail
                ),
                true,
            ),
            InstallJobUiStatus::Cancelled => (
                theme.muted_foreground,
                theme.muted.opacity(0.5),
                theme.border,
                tr!(
                    "settings.install.cancelled_inline",
                    target = target.display_name()
                ),
                tr!("settings.install.cancelled_tooltip", command = &cmd_preview),
                true,
            ),
        };

    Some(
        h_flex()
            .id(SharedString::from(format!("qi-feedback-{id_prefix}")))
            .w_full()
            .min_w_0()
            .px(px(10.))
            .py(px(5.))
            .gap(px(6.))
            .items_center()
            .justify_between()
            .rounded(px(6.))
            .bg(bg_color)
            .border_1()
            .border_color(border_color)
            .child(
                div()
                    .id(SharedString::from(format!("qi-feedback-txt-{id_prefix}")))
                    .flex_1()
                    .min_w_0()
                    .text_xs()
                    .text_color(text_color)
                    .truncate()
                    .tooltip(move |window, cx| Tooltip::new(tooltip_text.clone()).build(window, cx))
                    .child(line_text),
            )
            .when(can_dismiss, |row| {
                row.child(
                    Button::new(SharedString::from(format!("btn-qi-dismiss-{id_prefix}")))
                        .ghost()
                        .with_size(px(ui::ICON_BTN_TINY))
                        .icon(PinaraIcon::Close)
                        .tooltip(tr!("settings.install.dismiss_tooltip"))
                        .on_click(cx.listener(move |this, _, _window, cx| {
                            this.dismiss_quick_install_status(primary_target, cx);
                        })),
                )
            })
            .into_any_element(),
    )
}
