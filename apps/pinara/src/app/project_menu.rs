use std::collections::HashMap;
use std::path::{Path, PathBuf};

use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::{Context, Entity, PathPromptOptions, Window, px};
use pinara_core::{FilePathKey, WorkspaceEpoch, tr};

use crate::icons::PinaraIcon;

use super::{OpenFolder, PinaraWorkbench, commands::Command};

/// Maximum number of quick-switch recent project folders shown directly at the top of the menu.
pub(crate) const MAX_MENU_RECENT_FOLDERS: usize = 9;

/// Produces display names for folder paths, disambiguating entries that share the same leaf name.
pub(crate) fn disambiguated_folder_labels(paths: &[PathBuf]) -> Vec<String> {
    let cleaned: Vec<PathBuf> = paths
        .iter()
        .map(|p| pinara_core::strip_windows_verbatim_prefix(p))
        .collect();
    let bases: Vec<String> = cleaned
        .iter()
        .map(|p| pinara_core::folder_display_name(p))
        .collect();
    let mut counts: HashMap<String, usize> = HashMap::new();
    for base in &bases {
        *counts.entry(base.to_lowercase()).or_insert(0) += 1;
    }
    cleaned
        .iter()
        .zip(bases)
        .map(|(path, base)| {
            if counts.get(&base.to_lowercase()).copied().unwrap_or(0) > 1 {
                path.parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .map(|parent| format!("{base} — {}", parent.display()))
                    .unwrap_or_else(|| path.display().to_string())
            } else {
                base
            }
        })
        .collect()
}

pub(crate) fn build_project_switcher_menu(
    view: Entity<PinaraWorkbench>,
    mut menu: PopupMenu,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let (has_workspace, primary_root_key, extra_roots, remember_recent, all_recent) = {
        let wb = view.read(cx);
        let has_ws = wb.workspace.is_some();
        let primary_key = wb.workspace.as_ref().map(|w| w.root.key.clone());
        let extras = wb
            .workspace
            .as_ref()
            .map(|w| {
                w.extra_roots
                    .iter()
                    .map(|r| r.path.clone())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let enabled = wb.recent_folders_enabled();
        let recent = wb.recent_folder_paths().to_vec();
        (has_ws, primary_key, extras, enabled, recent)
    };

    menu = menu.min_w(px(236.)).max_w(px(360.));

    // 1. Quick-switch recent folders (excluding currently active primary root)
    let switchable_recent: Vec<PathBuf> = all_recent
        .iter()
        .filter(|path| primary_root_key.as_ref() != Some(&FilePathKey::from_path(path)))
        .take(MAX_MENU_RECENT_FOLDERS)
        .cloned()
        .collect();
    let switchable_labels = disambiguated_folder_labels(&switchable_recent);

    for (path, label) in switchable_recent.into_iter().zip(switchable_labels) {
        let v_switch = view.clone();
        menu = menu.item(PopupMenuItem::new(label).icon(PinaraIcon::Folder).on_click(
            move |_, window, cx| {
                let target = path.clone();
                v_switch.update(cx, |this, cx| {
                    this.open_recent_path(target, true, window, cx);
                });
            },
        ));
    }

    // "更多..." (Ctrl+R) -> full recent folders search & management dialog
    let v_more = view.clone();
    menu = menu.item(
        PopupMenuItem::new(tr!("workbench.window.menu_recent_more"))
            .disabled(!remember_recent)
            .action(Command::RecentFolders.action())
            .on_click(move |_, window, cx| {
                v_more.update(cx, |this, cx| this.open_recent(true, window, cx));
            }),
    );

    // "从最近列表中移除 >" submenu
    if remember_recent && !all_recent.is_empty() {
        let v_remove_recent = view.clone();
        let remove_paths = all_recent;
        let remove_labels = disambiguated_folder_labels(&remove_paths);
        menu = menu.submenu(
            tr!("workbench.window.menu_remove_from_recent"),
            window,
            cx,
            move |mut sub, _, _| {
                sub = sub
                    .min_w(px(220.))
                    .max_w(px(380.))
                    .max_h(px(360.))
                    .scrollable(true);
                for (path, label) in remove_paths
                    .iter()
                    .cloned()
                    .zip(remove_labels.iter().cloned())
                {
                    let v_item = v_remove_recent.clone();
                    sub = sub.item(PopupMenuItem::new(label).icon(PinaraIcon::Folder).on_click(
                        move |_, _, cx| {
                            v_item.update(cx, |this, cx| {
                                this.remove_recent_path(true, &path, cx);
                            });
                        },
                    ));
                }
                let v_clear = v_remove_recent.clone();
                sub.separator().item(
                    PopupMenuItem::new(tr!("workbench.window.menu_clear_recent_list"))
                        .danger()
                        .on_click(move |_, _, cx| {
                            v_clear.update(cx, |this, cx| this.clear_recent(true, cx));
                        }),
                )
            },
        );
    } else {
        let empty_sub = PopupMenu::build(window, cx, |sub, _, _| sub);
        menu = menu.item(
            PopupMenuItem::submenu(tr!("workbench.window.menu_remove_from_recent"), empty_sub)
                .disabled(true),
        );
    }

    // 2. Open Folder / Open Project
    let v_open_dir = view.clone();
    let v_open_proj = view.clone();
    menu = menu
        .separator()
        .item(
            PopupMenuItem::new(tr!("workbench.window.menu_open_folder_ellipsis"))
                .action(Box::new(OpenFolder))
                .on_click(move |_, window, cx| {
                    v_open_dir.update(cx, |this, cx| {
                        this.on_open_folder(&OpenFolder, window, cx);
                    });
                }),
        )
        .item(
            PopupMenuItem::new(tr!("workbench.window.menu_open_project_ellipsis")).on_click(
                move |_, window, cx| {
                    v_open_proj.update(cx, |this, cx| {
                        this.prompt_open_project_file(window, cx);
                    });
                },
            ),
        );

    // 3. Add / Remove Folder in Project
    let v_add_dir = view.clone();
    menu = menu.separator().item(
        PopupMenuItem::new(tr!("workbench.window.menu_add_folder_to_project"))
            .action(Command::AddFolderToProject.action())
            .on_click(move |_, window, cx| {
                v_add_dir.update(cx, |this, cx| {
                    this.prompt_add_folder_to_workspace(window, cx);
                });
            }),
    );

    if !extra_roots.is_empty() {
        let v_rm_extra = view.clone();
        let extra_labels = disambiguated_folder_labels(&extra_roots);
        menu = menu.submenu(
            tr!("workbench.window.menu_remove_folder_from_project"),
            window,
            cx,
            move |mut sub, _, _| {
                sub = sub.min_w(px(200.)).max_w(px(360.));
                for (path, label) in extra_roots
                    .iter()
                    .cloned()
                    .zip(extra_labels.iter().cloned())
                {
                    let v_item = v_rm_extra.clone();
                    sub = sub.item(PopupMenuItem::new(label).icon(PinaraIcon::Folder).on_click(
                        move |_, _, cx| {
                            v_item.update(cx, |this, cx| {
                                this.remove_folder_from_workspace(&path, cx);
                            });
                        },
                    ));
                }
                sub
            },
        );
    }

    // 4. Close Folder
    let v_close_dir = view;
    menu.separator().item(
        PopupMenuItem::new(tr!("workbench.window.menu_close_folder"))
            .disabled(!has_workspace)
            .action(Command::CloseFolder.action())
            .on_click(move |_, window, cx| {
                v_close_dir.update(cx, |this, cx| {
                    this.close_workspace(window, cx);
                });
            }),
    )
}

impl PinaraWorkbench {
    pub fn prompt_add_folder_to_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let prompt = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(tr!("workbench.interaction.prompt_add_folder_to_project").into()),
        });
        let view = cx.entity();
        cx.spawn_in(window, async move |_, window| {
            let path = prompt.await.ok()?.ok()??.into_iter().next()?;
            let _ = window.update(|window, cx| {
                view.update(cx, |this, cx| {
                    this.add_folder_to_workspace(path, window, cx);
                });
            });
            Some(())
        })
        .detach();
    }

    /// Adds an extra directory root into the current project file tree (or opens it directly if no folder is open).
    pub fn add_folder_to_workspace(
        &mut self,
        folder: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.workspace.is_none() {
            self.open_folder(folder, window, cx);
            return;
        }
        let cleaned = pinara_core::strip_windows_verbatim_prefix(&folder);
        let Some((epoch, added_node, extra_paths)) = self.workspace.as_mut().and_then(|ws| {
            if ws.is_any_root_key(&FilePathKey::from_path(&cleaned)) {
                return None;
            }
            let node = ws.add_extra_root(cleaned.clone())?;
            let extras: Vec<PathBuf> = ws.extra_roots.iter().map(|r| r.path.clone()).collect();
            Some((ws.epoch, node, extras))
        }) else {
            self.report_info(tr!(
                "workbench.interaction.status_folder_already_in_project",
                path = cleaned.display()
            ));
            cx.notify();
            return;
        };

        self.sidebar_visible = true;
        if let Some(watcher) = &self.file_watcher {
            watcher.set_extra_workspace_roots(epoch, extra_paths);
        }
        self.sync_tree_state(cx);
        self.load_directory_children(epoch, added_node.path.clone(), added_node.key, window, cx);
        self.report_info(tr!(
            "workbench.interaction.status_added_folder_to_project",
            path = added_node.path.display()
        ));
        cx.notify();
    }

    /// Removes a previously added extra directory root from the current project without deleting disk files.
    pub fn remove_folder_from_workspace(&mut self, folder: &Path, cx: &mut Context<Self>) {
        let key = FilePathKey::from_path(folder);
        let Some((epoch, removed_path, extra_paths)) = self.workspace.as_mut().and_then(|ws| {
            let removed = ws.remove_extra_root(&key)?;
            let extras: Vec<PathBuf> = ws.extra_roots.iter().map(|r| r.path.clone()).collect();
            Some((ws.epoch, removed, extras))
        }) else {
            return;
        };

        if let Some(watcher) = &self.file_watcher {
            watcher.set_extra_workspace_roots(epoch, extra_paths);
        }
        if self
            .pending_reveal_path
            .as_ref()
            .is_some_and(|p| !self.is_path_in_workspace(p))
        {
            self.pending_reveal_path = None;
        }
        self.sync_tree_state(cx);
        self.report_info(tr!(
            "workbench.interaction.status_removed_folder_from_project",
            path = removed_path.display()
        ));
        cx.notify();
    }

    /// Closes the active workspace directory while preserving open editor tabs and unsaved buffers.
    pub fn close_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.workspace.is_none() {
            return;
        }
        self.exit_drafts.cancel();
        self.drag_edit.cancel();
        self.cancel_quick_open(cx);
        self.cancel_workspace_scans();
        self.pending_reveal_path = None;
        self.workspace_trust_modal = None;
        self.workspace_root_ready_epoch = None;
        self.workspace_trust_evaluated_epoch = None;
        self.cmake_project.reset_for_workspace();
        self.workspace_search.cancel();
        self.workspace_search.set_result(None);
        self.workspace_search.error = None;
        self.reset_workspace_git(window, cx);
        self.breadcrumb_picker.reset_for_workspace();
        self.results_tab = None;
        self.new_entry = None;
        self.build_panel.reset_for_workspace();
        self.success_notice = None;
        self.flash_panel = super::flash::FlashPanel::default();
        self.debug_panel = super::debug::DebugPanel::default();
        self.serial_panel.reset_for_workspace();
        self.serial_view.reset_for_workspace(window, cx);
        self.refresh_debug_rows(cx);
        self.lsp_state.reset_for_workspace();
        self.code_graph = None;
        self.cubemx_state.reset_for_workspace();
        self.workflow_state.reset_for_workspace();
        self.clear_all_editor_diagnostics(cx);

        let epoch = WorkspaceEpoch(self.workspace_epoch.0.saturating_add(1));
        self.workspace_epoch = epoch;
        self.workspace = None;
        if let Some(watcher) = &self.file_watcher {
            watcher.set_workspace(epoch, None);
        }
        self.clear_captured_workspace_on_close(cx);
        self.sync_tree_state(cx);
        self.status_notice.clear();
        self.report_info(tr!("workbench.interaction.status_closed_workspace_folder").to_string());
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disambiguates_duplicate_recent_folder_names_while_keeping_unique_names_concise() {
        let paths = vec![
            PathBuf::from(r"E:\code\flash-panel-ui"),
            PathBuf::from(r"E:\code\WeftLeaf"),
            PathBuf::from(r"E:\stm32\f103\firmware"),
            PathBuf::from(r"E:\stm32\g474\firmware"),
        ];
        let labels = disambiguated_folder_labels(&paths);
        assert_eq!(labels[0], "flash-panel-ui");
        assert_eq!(labels[1], "WeftLeaf");
        assert!(labels[2].starts_with("firmware — "));
        assert!(labels[3].starts_with("firmware — "));
        assert_ne!(labels[2], labels[3]);
    }
}
