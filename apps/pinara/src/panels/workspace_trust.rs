//! Workspace trust first-open prompt & management modal.
//!
//! Opening an unseen workspace folder performs read-only scans and prompts the user to choose
//! between Trusted mode (enabling CMake configure/build and `clangd` language service) and
//! Restricted mode (read-only code browsing/editing only). The decision is persisted by
//! normalized folder path in user `settings.toml`, so subsequent opens do not prompt again.

use std::path::PathBuf;

use gpui_kit::component::{
    ActiveTheme as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, Context, FontWeight, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, Styled as _, Window, div, px, rems,
};
use pinara_core::{WorkspaceEpoch, WorkspaceTrustState, tr};

use crate::app::PinaraWorkbench;
use crate::icons::PinaraIcon;
use crate::panels::settings::SettingsPage;
use crate::ui::Tag;

/// UI state for the Workspace Trust modal dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceTrustModalState {
    pub workspace_epoch: WorkspaceEpoch,
    pub workspace_root: PathBuf,
    pub auto_trust_checked: bool,
    /// `true` when opened automatically on first-time folder open;
    /// `false` when manually opened from the status bar to inspect or switch trust.
    pub first_open_prompt: bool,
}

#[inline(never)]
pub fn render_workspace_trust_modal(
    wb: &PinaraWorkbench,
    _window: &mut Window,
    cx: &mut Context<PinaraWorkbench>,
) -> Option<AnyElement> {
    let modal = wb.workspace_trust_modal.as_ref()?;
    let theme = cx.theme();
    let bg = theme.popover;
    let border_color = theme.border;
    let muted_fg = theme.muted_foreground;
    let secondary_bg = theme.secondary;
    let warning_fg = theme.warning;
    let success_fg = theme.success;

    let current_trust = wb.workspace_trust_state();
    let is_trusted = current_trust.is_trusted();
    let auto_trust_checked = modal.auto_trust_checked;
    let path_display = modal.workspace_root.display().to_string();

    let title = if modal.first_open_prompt {
        tr!("panels.trust.title_first_open")
    } else {
        tr!("panels.trust.title_manage")
    };

    let restrict_label = if is_trusted {
        tr!("panels.trust.action_switch_restricted")
    } else {
        tr!("panels.trust.action_open_restricted")
    };
    let trust_label = if is_trusted && !modal.first_open_prompt {
        tr!("panels.trust.action_keep_trusted")
    } else {
        tr!("panels.trust.action_trust_workspace")
    };

    let card = v_flex()
        .id("workspace-trust-modal-card")
        .w(px(480.))
        .max_w(px(540.))
        .rounded(px(12.))
        .border_1()
        .border_color(border_color)
        .bg(bg)
        .shadow_lg()
        .p_5()
        .gap_3()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(if is_trusted {
                            PinaraIcon::Unlock.sized(16.).text_color(success_fg)
                        } else {
                            PinaraIcon::Lock.sized(16.).text_color(warning_fg)
                        })
                        .child(
                            div()
                                .text_size(rems(14.5 / 16.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(title),
                        )
                        .when(!modal.first_open_prompt, |row| {
                            row.child(if is_trusted {
                                Tag::success()
                                    .small()
                                    .child(tr!("panels.trust.tag_trusted"))
                            } else {
                                Tag::warning()
                                    .small()
                                    .child(tr!("panels.trust.tag_restricted"))
                            })
                        }),
                )
                .child(
                    Button::new("workspace-trust-modal-close")
                        .ghost()
                        .with_size(px(24.))
                        .icon(PinaraIcon::Close)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.dismiss_workspace_trust_modal(cx);
                        })),
                ),
        )
        .child(
            h_flex()
                .w_full()
                .px_2p5()
                .py_1p5()
                .gap_2()
                .items_center()
                .rounded(px(8.))
                .bg(secondary_bg)
                .border_1()
                .border_color(border_color)
                .child(PinaraIcon::Folder.sized(14.).text_color(muted_fg))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(rems(12. / 16.))
                        .truncate()
                        .child(path_display),
                ),
        )
        .child(
            v_flex()
                .w_full()
                .gap_1p5()
                .text_size(rems(12.5 / 16.))
                .text_color(muted_fg)
                .child(div().child(tr!("panels.trust.desc_intro")))
                .child(div().child(tr!("panels.trust.desc_trusted")))
                .child(div().child(tr!("panels.trust.desc_restricted"))),
        )
        .child(
            h_flex().w_full().pt_1().items_center().child(
                Checkbox::new("workspace-trust-modal-auto-trust")
                    .xsmall()
                    .checked(auto_trust_checked)
                    .label(tr!("panels.trust.checkbox_auto_trust"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.toggle_workspace_trust_modal_auto_trust(cx);
                    })),
            ),
        )
        .child(
            h_flex()
                .w_full()
                .pt_2()
                .gap_2()
                .items_center()
                .justify_between()
                .child(
                    Button::new("workspace-trust-modal-open-settings")
                        .ghost()
                        .xsmall()
                        .icon(PinaraIcon::Settings)
                        .label(tr!("panels.trust.btn_trust_settings"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.dismiss_workspace_trust_modal(cx);
                            this.open_settings_modal(Some(SettingsPage::General), window, cx);
                        })),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(
                            Button::new("workspace-trust-modal-restrict")
                                .outline()
                                .small()
                                .label(restrict_label)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.apply_workspace_trust_choice(
                                        WorkspaceTrustState::Untrusted,
                                        false,
                                        window,
                                        cx,
                                    );
                                })),
                        )
                        .child(
                            Button::new("workspace-trust-modal-trust")
                                .primary()
                                .small()
                                .label(trust_label)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.apply_workspace_trust_choice(
                                        WorkspaceTrustState::Trusted,
                                        auto_trust_checked,
                                        window,
                                        cx,
                                    );
                                })),
                        ),
                ),
        );

    Some(
        div()
            .id("workspace-trust-modal-backdrop")
            .absolute()
            .inset_0()
            .bg(theme.background.opacity(0.55))
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.dismiss_workspace_trust_modal(cx);
                }),
            )
            .child(card)
            .into_any_element(),
    )
}
