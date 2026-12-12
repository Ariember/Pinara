use std::time::Duration;

use gpui_kit::base::Disableable as _;
use gpui_kit::component::{
    Sizable as _,
    button::{Button, ButtonVariants as _},
};
use gpui_kit::{Context, Task, Window};
use pinara_core::{GitRepoSnapshot, tr};
use pinara_engine::git::ai_commit::{CommitScope, generate};
use pinara_engine::process::CancelToken;

use super::GitPanelState;
use crate::app::PinaraWorkbench;
use crate::panels::settings::SettingsPage;

impl GitPanelState {
    pub(crate) fn cancel_ai(&mut self) {
        if let Some(cancel) = self.ai_cancel.take() {
            cancel.cancel();
            self.ai_task = Task::ready(());
        }
    }

    fn ai_scope(&self, snap: &GitRepoSnapshot, staging: bool) -> CommitScope {
        if staging && snap.entries.iter().any(|e| e.is_staged()) {
            CommitScope::Index
        } else {
            let paths = if staging {
                snap.entries.iter().map(|e| e.rel_path.clone()).collect()
            } else {
                self.selected_commit_paths(snap)
            };
            CommitScope::WorkingTree {
                paths,
                unborn: snap.head_oid.is_empty(),
            }
        }
    }
}

pub(super) fn button(
    wb: &PinaraWorkbench,
    snap: &GitRepoSnapshot,
    busy: bool,
    cx: &mut Context<PinaraWorkbench>,
) -> Button {
    let git = &wb.git_panel;
    let config = &wb.settings_ui.config;
    let running = git.ai_cancel.is_some();
    let setup = config.commit_ai.model.is_empty() || config.commit_ai.base_url.is_empty();
    let blocker = if running || setup {
        None
    } else if !git.commit_input.read(cx).value().is_empty() {
        Some(tr!("git.panel.ai_draft"))
    } else if snap.conflicted_count() > 0 {
        Some(tr!("git.panel.blocker_conflicts"))
    } else if !config.git_staging_area && git.selected_commit_paths(snap).is_empty() {
        Some(tr!("git.panel.blocker_no_checked"))
    } else {
        None
    };
    let tip = if running {
        tr!("git.panel.ai_cancel").to_owned()
    } else if setup {
        tr!("git.panel.ai_setup").to_owned()
    } else if let Some(reason) = blocker {
        reason.to_owned()
    } else {
        tr!("git.panel.ai_tip", url = config.commit_ai.base_url)
    };
    Button::new("git-ai-generate")
        .ghost()
        .xsmall()
        .label(if running {
            tr!("git.panel.ai_cancel")
        } else {
            tr!("git.panel.ai_generate")
        })
        .tooltip(tip)
        .disabled(!running && (busy || blocker.is_some()))
        .on_click(cx.listener(move |wb, _, window, cx| {
            if running {
                wb.git_panel.cancel_ai();
                cx.notify();
            } else if setup {
                wb.open_settings_modal(Some(SettingsPage::Git), window, cx);
            } else {
                wb.generate_commit_message(window, cx);
            }
        }))
}

impl PinaraWorkbench {
    fn generate_commit_message(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.workspace_git_enabled() {
            return;
        }
        let git = &mut self.git_panel;
        let Some(snap) = git.snapshot.as_ref() else {
            return;
        };
        let settings = &self.settings_ui.config;
        let staging = settings.git_staging_area;
        let scope = git.ai_scope(snap, staging);
        let config = settings.commit_ai.clone();
        let configured_git = settings.git_path.clone();
        let root = snap.repo_root.clone();
        let head = snap.head_oid.clone();
        let entries = snap.entries.clone();
        let credentials = cx.read_credentials(&config.credential_target());
        let timeout = cx.background_executor().timer(Duration::from_secs(15));
        let runtime = self.runtime.handle().clone();
        let cancel = CancelToken::new();
        git.ai_cancel = Some(cancel.clone());
        git.ai_task = cx.spawn_in(window, async move |this, window| {
            let credentials = tokio::select! {
                result = credentials => result.ok(),
                _ = timeout => None,
            };
            let result = if let Some(credentials) = credentials {
                let key = credentials.map(|(_, key)| key).unwrap_or_default();
                let request = config.clone();
                let repo = root.clone();
                let changes = scope.clone();
                let token = cancel.clone();
                runtime
                    .spawn(async move {
                        generate(
                            &repo,
                            configured_git.as_deref(),
                            changes,
                            &request,
                            &key,
                            &token,
                        )
                        .await
                    })
                    .await
                    .unwrap_or_else(|_| Err(tr!("git.panel.ai_network_error").to_owned()))
            } else {
                Err(tr!("git.panel.ai_key_error").to_owned())
            };
            let _ = this.update_in(window, |wb, window, cx| {
                if cancel.is_cancelled() {
                    return;
                }
                let git = &mut wb.git_panel;
                git.ai_cancel = None;
                cx.notify();
                let Some(current) = git.snapshot.as_ref() else {
                    return;
                };
                if git.amend
                    || git.busy_label.is_some()
                    || current.operation.is_some()
                    || current.repo_root != root
                    || current.head_oid != head
                    || current.entries != entries
                    || wb.settings_ui.config.commit_ai != config
                    || wb.settings_ui.config.git_staging_area != staging
                    || git.ai_scope(current, staging) != scope
                    || !git.commit_input.read(cx).value().is_empty()
                {
                    return;
                }
                match result {
                    Ok(message) => git
                        .commit_input
                        .update(cx, |input, cx| input.set_value(message, window, cx)),
                    Err(error) => wb.report_error(error),
                }
            });
        });
        cx.notify();
    }
}
