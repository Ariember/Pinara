use super::PinaraWorkbench;
use gpui_kit::base::Disableable as _;
use gpui_kit::component::{
    ActiveTheme as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex, v_flex,
};
use gpui_kit::{AnyElement, Context, IntoElement as _, ParentElement as _, Styled as _, px};
use pinara_core::tr;

impl PinaraWorkbench {
    #[inline(never)]
    pub(in crate::app) fn render_exit_drafts(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let state = &self.exit_drafts;
        if !state.visible {
            return None;
        }
        let busy = state.worker.is_some();
        let exists = state
            .presence
            .as_ref()
            .is_some_and(|presence| presence.exists());
        let mut content = v_flex()
            .w_full()
            .gap(px(6.))
            .p(px(10.))
            .text_sm()
            .bg(cx.theme().muted)
            .child(
                if busy {
                    tr!("workbench.drafts.busy")
                } else {
                    state
                        .notice
                        .as_deref()
                        .unwrap_or(tr!("workbench.drafts.available"))
                }
                .to_owned(),
            );
        let mut buttons = h_flex().gap(px(6.));
        if state.confirm_clear {
            content = content.child(tr!("workbench.drafts.clear_confirm"));
            buttons = buttons
                .child(
                    Button::new("exit-drafts-confirm-clear")
                        .small()
                        .label(tr!("workbench.drafts.confirm_clear"))
                        .disabled(busy)
                        .on_click(
                            cx.listener(|wb, _, window, cx| wb.clear_exit_drafts(window, cx)),
                        ),
                )
                .child(
                    Button::new("exit-drafts-cancel-clear")
                        .small()
                        .ghost()
                        .label(tr!("workbench.drafts.cancel"))
                        .on_click(cx.listener(|wb, _, _, cx| {
                            wb.exit_drafts.confirm_clear = false;
                            cx.notify();
                        })),
                );
        } else {
            if exists {
                buttons = buttons
                    .child(
                        Button::new("exit-drafts-restore")
                            .small()
                            .label(tr!("workbench.drafts.restore"))
                            .disabled(busy)
                            .on_click(
                                cx.listener(|wb, _, window, cx| wb.restore_exit_drafts(window, cx)),
                            ),
                    )
                    .child(
                        Button::new("exit-drafts-clear")
                            .small()
                            .ghost()
                            .label(tr!("workbench.drafts.clear"))
                            .disabled(busy)
                            .on_click(cx.listener(|wb, _, _, cx| {
                                wb.exit_drafts.confirm_clear = true;
                                cx.notify();
                            })),
                    );
            }
            buttons = buttons.child(
                Button::new("exit-drafts-later")
                    .small()
                    .ghost()
                    .label(tr!("workbench.drafts.later"))
                    .disabled(busy)
                    .on_click(cx.listener(|wb, _, _, cx| {
                        wb.exit_drafts.visible = false;
                        cx.notify();
                    })),
            );
        }
        Some(content.child(buttons).into_any_element())
    }
}
