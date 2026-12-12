use super::*;
use pinara_core::tr;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum NoticeAction {
    Diagnostics,
    BuildOutput,
    ReloadTools,
    TerminalSettings,
    RestartTerminal(u64),
}

struct Notice {
    id: usize,
    tone: BannerTone,
    message: String,
    action: Option<NoticeAction>,
    dismiss: Option<Task<()>>,
}

#[derive(Default)]
pub(crate) struct Notices {
    next_id: usize,
    items: VecDeque<Notice>,
}

impl Notices {
    pub(crate) fn error(&mut self, message: String) {
        self.push(BannerTone::Danger, message, None);
    }

    pub(crate) fn success(&mut self, message: String) {
        self.push(BannerTone::Success, message, None);
    }

    pub(crate) fn warning(&mut self, message: String) {
        self.push(BannerTone::Warning, message, None);
    }

    pub(crate) fn push(&mut self, tone: BannerTone, message: String, action: Option<NoticeAction>) {
        if message.is_empty() {
            return;
        }
        // Replacing a notice drops its timer. Keep independent errors when a success arrives.
        self.items
            .retain(|old| !(old.message == message && old.action == action));
        if self.items.len() >= 8 {
            let oldest = self
                .items
                .iter()
                .position(|n| n.tone == BannerTone::Success)
                .unwrap_or(0);
            self.items.remove(oldest);
        }
        self.next_id += 1;
        self.items.push_back(Notice {
            id: self.next_id,
            tone,
            message,
            action,
            dismiss: None,
        });
    }

    pub(crate) fn clear_action(&mut self, action: NoticeAction) {
        self.items.retain(|n| n.action != Some(action));
    }

    #[cfg(test)]
    pub(in crate::app) fn latest_error(&self) -> Option<&str> {
        self.items
            .back()
            .filter(|n| n.tone == BannerTone::Danger)
            .map(|n| n.message.as_str())
    }

    fn remove(&mut self, id: usize) {
        self.items.retain(|n| n.id != id);
    }
}

impl PinaraWorkbench {
    // Keep the latest status for workflow abort details and the public status readers.
    pub(crate) fn report_error(&mut self, message: String) {
        self.notices.error(message.clone());
        self.status_notice = message;
    }

    pub(crate) fn report_warning(&mut self, message: String) {
        self.notices.warning(message.clone());
        self.status_notice = message;
    }

    pub(crate) fn report_success(&mut self, message: String) {
        self.notices.success(message.clone());
        self.status_notice = message;
    }

    pub(crate) fn report_info(&mut self, message: String) {
        self.notices.push(BannerTone::Info, message.clone(), None);
        self.status_notice = message;
    }

    #[inline(never)]
    fn notice_action(action: NoticeAction, id: usize, cx: &mut Context<Self>) -> AnyElement {
        let label = match action {
            NoticeAction::BuildOutput => tr!("panels.diagnostics.btn_open_raw_log"),
            NoticeAction::Diagnostics => tr!("panels.build_output.btn_open_diagnostics"),
            NoticeAction::ReloadTools => tr!("settings.tools.btn_reload"),
            NoticeAction::TerminalSettings => tr!("panels.terminal.btn_terminal_settings"),
            NoticeAction::RestartTerminal(_) => tr!("panels.terminal.btn_restart"),
        };
        Button::new(("notice-action", id))
            .ghost()
            .xsmall()
            .label(label)
            .on_click(cx.listener(move |this, _, window, cx| {
                this.notices.remove(id);
                match action {
                    NoticeAction::BuildOutput => this.open_results_tab(ResultsTab::Output, cx),
                    NoticeAction::Diagnostics => this.open_results_tab(ResultsTab::Problems, cx),
                    NoticeAction::ReloadTools => this.reload_tools_config_from_disk(window, cx),
                    NoticeAction::TerminalSettings => {
                        this.open_settings_modal(Some(SettingsPage::Terminal), window, cx)
                    }
                    NoticeAction::RestartTerminal(tab) => {
                        this.restart_terminal_tab(tab, window, cx)
                    }
                }
                cx.notify();
            }))
            .into_any_element()
    }

    #[inline(never)]
    pub(super) fn render_notices(&mut self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        // Start the lifetime when first displayed, even for events raised before the first frame.
        self.notices
            .items
            .iter_mut()
            .rev()
            .map(|notice| {
                let id = notice.id;
                if matches!(notice.tone, BannerTone::Success | BannerTone::Info)
                    && notice.action.is_none()
                    && notice.dismiss.is_none()
                {
                    let delay = cx.background_executor().timer(Duration::from_secs(4));
                    notice.dismiss = Some(cx.spawn(async move |this, cx| {
                        delay.await;
                        let _ = this.update(cx, |wb, cx| {
                            wb.notices.remove(id);
                            cx.notify();
                        });
                    }));
                }
                let icon = match notice.tone {
                    BannerTone::Info => PinaraIcon::Info,
                    BannerTone::Success => PinaraIcon::Check,
                    BannerTone::Warning | BannerTone::Danger => PinaraIcon::Warning,
                };
                let actions = h_flex()
                    .gap_1()
                    .children(
                        notice
                            .action
                            .map(|action| Self::notice_action(action, id, cx)),
                    )
                    .child(
                        Button::new(SharedString::from(format!("dismiss-notice-{id}")))
                            .ghost()
                            .xsmall()
                            .label(tr!("workbench.window.btn_ignore"))
                            .on_click(cx.listener(move |wb, _, _, cx| {
                                wb.notices.remove(id);
                                cx.notify();
                            })),
                    );
                div()
                    .id(SharedString::from(format!("operation-notice-{id}")))
                    .test_support()
                    .role(gpui_kit::Role::Status)
                    .aria_label(notice.message.clone())
                    .flex_shrink_0()
                    .child(ui::banner(
                        notice.tone,
                        icon,
                        notice.message.clone(),
                        actions,
                        cx,
                    ))
                    .into_any_element()
            })
            .collect()
    }
}
