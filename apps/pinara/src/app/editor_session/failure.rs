use gpui_kit::component::{
    ActiveTheme as _,
    button::{Button, ButtonVariants as _},
    h_flex, v_flex,
};
use gpui_kit::{IntoElement as _, ParentElement as _, Styled as _};

use super::*;

impl PinaraWorkbench {
    pub(super) fn close_after_session_failure(
        &mut self,
        skip: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.editor_session.close_failed || self.editor_session.closing_write {
            return;
        }
        // Consent applies only to this call through the existing dirty/debug/serial guards.
        self.editor_session.skip_close_save = skip;
        self.finalize_window_close(window, cx);
        self.editor_session.skip_close_save = false;
        cx.notify();
    }

    pub(in crate::app) fn render_session_failure(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.editor_session.close_failed || self.editor_session.closing_write {
            return None;
        }
        Some(
            v_flex()
                .p_2()
                .gap_2()
                .text_sm()
                .bg(cx.theme().popover)
                .text_color(cx.theme().popover_foreground)
                .child(tr!("workbench.editor_session.close_failed"))
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            Button::new("retry-session-close")
                                .label(tr!("workbench.editor_session.retry_close"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.close_after_session_failure(false, window, cx);
                                })),
                        )
                        .child(
                            Button::new("skip-session-close")
                                .ghost()
                                .label(tr!("workbench.editor_session.skip_close"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.close_after_session_failure(true, window, cx);
                                })),
                        ),
                )
                .into_any_element(),
        )
    }
}
