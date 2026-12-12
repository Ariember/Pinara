//! Optional, document-only Vim subset with local and opt-in system registers.
//! Search, save and close use the existing workbench flows, including unsaved-file protection.
//! Motion/operator/paste counts support 1..=9999. Macros, text objects, marks,
//! block selection and :wq are unsupported.
mod clipboard;
mod editing;
mod motions;
mod state;

#[cfg(test)]
mod tests;

use gpui_kit::{
    AnyElement, App, Context, FocusHandle, Focusable as _, IntoElement as _, ParentElement as _,
    Styled as _, Subscription, Window, div,
};
use pinara_core::tr;

use super::PinaraWorkbench;
use state::{Effect, Session};

#[derive(Default)]
pub(super) struct VimState {
    session: Session,
    subscription: Option<Subscription>,
    focus: Option<FocusHandle>,
    blur: Option<Subscription>,
}

impl PinaraWorkbench {
    pub(super) fn sync_vim_mode(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if !self.settings_ui.config.vim_mode {
            self.vim.subscription = None;
            self.vim.blur = None;
            self.vim.focus = None;
            self.vim.session.reset_context();
            return;
        }
        if self.vim.subscription.is_some() {
            return;
        }
        let weak = cx.entity().downgrade();
        self.vim.subscription = Some(cx.intercept_keystrokes(move |event, window, cx| {
            let Some(workbench) = weak.upgrade() else {
                return;
            };
            let prepared = workbench.update(cx, |this, cx| {
                if !this.settings_ui.config.vim_mode || this.editor_overlay_open(window, cx) {
                    this.vim.session.cancel_pending();
                    return None;
                }
                let tab = this.active_tab()?;
                let editor = tab.editor.entity().clone();
                let focus = editor.read(cx).focus_handle(cx);
                if window.focused(cx).as_ref() != Some(&focus) {
                    this.vim.session.cancel_pending();
                    return None;
                }
                let readonly = tab.is_readonly();
                if this.vim.session.mode != state::Mode::Insert && !editor.read(cx).is_composing() {
                    tab.editor.clear_prediction(cx);
                }
                if this.vim.focus.as_ref() != Some(&focus) {
                    this.vim.blur = Some(cx.on_blur(&focus, window, |this, _, cx| {
                        this.vim.session.cancel_pending();
                        cx.notify();
                    }));
                    this.vim.focus = Some(focus);
                }
                this.vim.session.clipboard = this.settings_ui.config.vim_clipboard;
                Some((std::mem::take(&mut this.vim.session), editor, readonly))
            });
            let Some((mut session, editor, readonly)) = prepared else {
                return;
            };
            // Native motion capture handlers can update the workbench, so release its lease first.
            let mut effect = session.intercept(event, &editor, readonly, window, cx);
            if let Some(Effect::Edit(command)) = &effect
                && let Some(action) = command.native_action()
            {
                motions::native(&editor, action.as_ref(), window, cx);
                session.finish_native_edit(&editor, window, cx);
                effect = Some(Effect::None);
            }
            workbench.update(cx, |this, cx| {
                this.vim.session = session;
                let Some(effect) = effect else { return };
                match effect {
                    Effect::None => {}
                    Effect::Edit(command) => command.run(this, window, cx),
                    Effect::Save => this.save_current(window, cx),
                    Effect::Close => this.close_document(window, cx),
                    Effect::Find => this.open_editor_find_bar(false, window, cx),
                    Effect::NextMatch => this.editor_find_next(window, cx),
                    Effect::PreviousMatch => this.editor_find_previous(window, cx),
                    Effect::ReadOnly => this.status_notice = tr!("editor.vim.readonly").into(),
                    Effect::Unsupported => {
                        this.status_notice = tr!("editor.vim.unsupported").into()
                    }
                    Effect::CountLimit => this.status_notice = tr!("editor.vim.count_limit").into(),
                }
                if this.vim.session.mode != state::Mode::Insert {
                    let id = editor.entity_id();
                    let weak = cx.entity().downgrade();
                    cx.defer(move |cx| {
                        let _ = weak.update(cx, |this, cx| {
                            if this.settings_ui.config.vim_mode
                                && this.vim.session.mode != state::Mode::Insert
                                && let Some(tab) = this.active_tab()
                                && tab.editor.entity().entity_id() == id
                            {
                                tab.editor.clear_prediction(cx);
                            }
                        });
                    });
                }
                cx.stop_propagation();
                cx.notify();
            });
        }));
    }

    pub(crate) fn vim_status(&self, _: &App) -> Option<AnyElement> {
        if !self.settings_ui.config.vim_mode || self.active_tab().is_none() {
            return None;
        }
        let attached = self
            .active_tab()
            .is_some_and(|tab| self.vim.session.editor == Some(tab.editor.entity().entity_id()));
        let label = if attached {
            self.vim.session.label()
        } else {
            tr!("editor.vim.normal")
        };
        let pending = if attached {
            self.vim.session.pending_label()
        } else {
            String::new()
        };
        // The mode remains visible when a find input temporarily owns focus.
        Some(
            div()
                .text_xs()
                .px_2()
                .child(format!("Vim {label}{pending}"))
                .into_any_element(),
        )
    }
}
