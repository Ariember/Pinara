use super::*;
use gpui_kit::{FontWeight, MouseButton};

pub(in crate::app) struct ConnectionDialog {
    pub(super) secret: Entity<InputState>,
    pub(super) prompt: Option<HostKeyPrompt>,
    _enter: Subscription,
}

impl SshPanel {
    fn has_key(&self, cx: &App) -> bool {
        !self.key.read(cx).value().trim().is_empty()
    }

    pub(super) fn reset_secret(&mut self, window: &mut Window, cx: &mut Context<PinaraWorkbench>) {
        if self.dialog.is_some() {
            self.dialog = Some(self.new_dialog(window, cx));
        }
    }

    fn new_dialog(
        &self,
        window: &mut Window,
        cx: &mut Context<PinaraWorkbench>,
    ) -> ConnectionDialog {
        let key = self.has_key(cx);
        let secret = cx.new(|cx| {
            crate::language::input(window, cx, move || {
                if key {
                    tr!("workbench.window.ssh_passphrase_hint")
                } else {
                    tr!("workbench.window.ssh_password_hint")
                }
            })
            .masked(true)
        });
        let enter = cx.subscribe_in(&secret, window, |wb, field, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) && !field.read(cx).is_composing() {
                wb.connect_ssh(window, cx);
            }
        });
        ConnectionDialog {
            secret,
            prompt: None,
            _enter: enter,
        }
    }
}

impl PinaraWorkbench {
    pub(super) fn open_ssh_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ssh.dialog = Some(self.ssh.new_dialog(window, cx));
        self.ssh.address.update(cx, |i, cx| i.focus(window, cx));
        cx.notify();
    }

    pub(in crate::app) fn dismiss_ssh_dialog(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ssh.cancel();
        self.ssh.dialog = None;
        window.focus(&self.workbench_focus, cx);
        cx.notify();
    }

    fn pick_ssh_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = &self.ssh.dialog else {
            return;
        };
        let origin = dialog.secret.entity_id();
        let prompt = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(tr!("workbench.window.ssh_pick_key").into()),
        });
        cx.spawn_in(window, async move |this, window| {
            let path = prompt.await.ok()?.ok()??.into_iter().next()?;
            let _ = this.update_in(window, |wb, window, cx| {
                if wb.ssh.pending.is_some()
                    || wb
                        .ssh
                        .dialog
                        .as_ref()
                        .is_none_or(|d| d.secret.entity_id() != origin)
                {
                    return;
                }
                wb.ssh.key.update(cx, |i, cx| {
                    i.set_value(path.to_string_lossy().into_owned(), window, cx)
                });
                wb.ssh.reset_secret(window, cx);
                if let Some(dialog) = &wb.ssh.dialog {
                    dialog.secret.update(cx, |i, cx| i.focus(window, cx));
                }
                cx.notify();
            });
            Some(())
        })
        .detach();
    }

    #[inline(never)]
    pub(in crate::app) fn render_ssh_dialog(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let st = &self.ssh;
        let dialog = st.dialog.as_ref()?;
        let busy = st.pending.is_some();
        let verify = dialog.prompt.is_some();
        let empty = st.address.read(cx).value().trim().is_empty();
        let muted = cx.theme().muted_foreground;
        let row = |label: SharedString, input: Input| {
            h_flex()
                .w_full()
                .gap_3()
                .child(
                    div()
                        .w(px(92.))
                        .text_right()
                        .text_sm()
                        .text_color(muted)
                        .child(label),
                )
                .child(div().flex_1().min_w_0().child(input.disabled(busy)))
                .into_any_element()
        };
        let body = if let Some(prompt) = &dialog.prompt {
            v_flex()
                .gap_2()
                .text_sm()
                .child(tr!("workbench.window.ssh_verify"))
                .child(div().text_color(muted).child(prompt.message.clone()))
                .into_any_element()
        } else {
            let pick = Button::new("ssh-pick-key")
                .ghost()
                .xsmall()
                .icon(PinaraIcon::Folder)
                .tooltip(tr!("workbench.window.ssh_pick_key"))
                .disabled(busy)
                .on_click(cx.listener(|wb, _, window, cx| wb.pick_ssh_key(window, cx)));
            v_flex()
                .gap_3()
                .w_full()
                .child(row(
                    tr!("workbench.window.ssh_host").into(),
                    Input::new(&st.address),
                ))
                .child(row(
                    tr!("workbench.window.ssh_port").into(),
                    Input::new(&st.port),
                ))
                .child(row(
                    tr!("workbench.window.ssh_identity").into(),
                    Input::new(&st.key).suffix(pick),
                ))
                .child(row(
                    if st.has_key(cx) {
                        tr!("workbench.window.ssh_passphrase")
                    } else {
                        tr!("workbench.window.ssh_password")
                    }
                    .into(),
                    Input::new(&dialog.secret),
                ))
                .into_any_element()
        };
        let card = v_flex()
            .id("ssh-connect-dialog")
            .w(px(620.))
            .max_w_full()
            .rounded(px(12.))
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().background)
            .shadow_lg()
            .p_5()
            .gap_4()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                h_flex()
                    .justify_between()
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(tr!("workbench.window.ssh_dialog")),
                    )
                    .child(
                        Button::new("ssh-dialog-close")
                            .ghost()
                            .with_size(px(24.))
                            .icon(PinaraIcon::Close)
                            .on_click(
                                cx.listener(|wb, _, window, cx| wb.dismiss_ssh_dialog(window, cx)),
                            ),
                    ),
            )
            .child(body)
            .child(
                h_flex()
                    .gap_2()
                    .justify_end()
                    .when(!busy && self.settings_ui.config.terminal_enabled, |bar| {
                        bar.child(
                            Button::new("ssh-dialog-terminal")
                                .ghost()
                                .icon(PinaraIcon::Terminal)
                                .tooltip(tr!("workbench.window.ssh_terminal"))
                                .disabled(empty)
                                .on_click(cx.listener(|wb, _, window, cx| match wb.ssh.host(cx) {
                                    Ok(host) => {
                                        wb.dismiss_ssh_dialog(window, cx);
                                        wb.spawn_terminal_tab_with_shell(
                                            host.terminal(None),
                                            true,
                                            window,
                                            cx,
                                        );
                                    }
                                    Err(e) => {
                                        wb.notices.error(e);
                                        cx.notify();
                                    }
                                })),
                        )
                        .child(div().flex_1())
                    })
                    .child(
                        Button::new("ssh-dialog-cancel")
                            .outline()
                            .w(px(88.))
                            .label(tr!("workbench.window.ssh_dismiss"))
                            .on_click(
                                cx.listener(|wb, _, window, cx| wb.dismiss_ssh_dialog(window, cx)),
                            ),
                    )
                    .child(
                        Button::new("ssh-dialog-connect")
                            .primary()
                            .min_w(px(88.))
                            .disabled(empty || (busy && !verify))
                            .label(if verify {
                                tr!("workbench.window.ssh_trust")
                            } else if busy {
                                tr!("workbench.window.ssh_busy")
                            } else {
                                tr!("workbench.window.ssh_connect")
                            })
                            .on_click(cx.listener(|wb, _, window, cx| {
                                if let Some(prompt) =
                                    wb.ssh.dialog.as_mut().and_then(|d| d.prompt.take())
                                {
                                    let _ = prompt.answer.send(true);
                                    cx.notify();
                                } else {
                                    wb.connect_ssh(window, cx);
                                }
                            })),
                    ),
            );
        Some(
            div()
                .id("ssh-dialog-backdrop")
                .absolute()
                .inset_0()
                .occlude()
                .bg(cx.theme().foreground.opacity(0.10))
                .flex()
                .items_center()
                .justify_center()
                .child(card)
                .into_any_element(),
        )
    }
}
