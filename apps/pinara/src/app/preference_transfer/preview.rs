use gpui_kit::base::Disableable as _;
use gpui_kit::component::{
    ActiveTheme as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex, v_flex,
};
use gpui_kit::{
    AnyElement, Context, InteractiveElement as _, IntoElement as _, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, div, px,
};
use pinara_core::tr;

use super::PinaraWorkbench;

fn field_label(field: &str) -> &'static str {
    match field {
        "theme" => tr!("settings.transfer.field_theme"),
        "light_scheme" => tr!("settings.transfer.field_light_scheme"),
        "dark_scheme" => tr!("settings.transfer.field_dark_scheme"),
        "ui_zoom_percent" => tr!("settings.transfer.field_ui_zoom_percent"),
        "animations" => tr!("settings.transfer.field_animations"),
        "ui_font_family" => tr!("settings.transfer.field_ui_font_family"),
        "ui_font_size" => tr!("settings.transfer.field_ui_font_size"),
        "ui_font_weight" => tr!("settings.transfer.field_ui_font_weight"),
        "show_status_bar" => tr!("settings.transfer.field_show_status_bar"),
        "editor_font_family" => tr!("settings.transfer.field_editor_font_family"),
        "editor_font_size" => tr!("settings.transfer.field_editor_font_size"),
        "editor_font_weight" => tr!("settings.transfer.field_editor_font_weight"),
        "editor_font_ligatures" => tr!("settings.transfer.field_editor_font_ligatures"),
        "editor_italic_comments" => tr!("settings.transfer.field_editor_italic_comments"),
        "editor_line_height_percent" => tr!("settings.transfer.field_editor_line_height_percent"),
        "wheel_zoom" => tr!("settings.transfer.field_wheel_zoom"),
        "tab_width" => tr!("settings.transfer.field_tab_width"),
        "insert_spaces" => tr!("settings.transfer.field_insert_spaces"),
        "smart_indent" => tr!("settings.transfer.field_smart_indent"),
        "pair_brackets" => tr!("settings.transfer.field_pair_brackets"),
        "pair_quotes" => tr!("settings.transfer.field_pair_quotes"),
        "pair_cjk" => tr!("settings.transfer.field_pair_cjk"),
        "line_numbers" => tr!("settings.transfer.field_line_numbers"),
        "relative_line_numbers" => tr!("settings.preferences.relative_numbers"),
        "indent_guides" => tr!("settings.transfer.field_indent_guides"),
        "code_folding" => tr!("settings.transfer.field_code_folding"),
        "word_wrap" => tr!("settings.transfer.field_word_wrap"),
        "render_whitespace" => tr!("settings.transfer.field_render_whitespace"),
        "whitespace_mode" => tr!("settings.transfer.field_whitespace_mode"),
        "render_line_endings" => tr!("settings.transfer.field_render_line_endings"),
        "editor_rulers" => tr!("settings.transfer.field_editor_rulers"),
        "minimap" => tr!("settings.transfer.field_minimap"),
        "bracket_guides" => tr!("settings.transfer.field_bracket_guides"),
        "all_bracket_guides" => tr!("settings.preferences.all_bracket_guides"),
        "horizontal_bracket_guides" => tr!("settings.preferences.horizontal_bracket_guides"),
        "highlight_brackets" => tr!("settings.transfer.field_highlight_brackets"),
        "sticky_scroll" => tr!("settings.transfer.field_sticky_scroll"),
        "color_preview" => tr!("settings.transfer.field_color_preview"),
        "inline_diagnostics" => tr!("settings.transfer.field_inline_diagnostics"),
        "show_dirty_indicator" => tr!("settings.transfer.field_show_dirty_indicator"),
        "scroll_beyond_last_line" => tr!("settings.transfer.field_scroll_beyond_last_line"),
        "smooth_scroll" => tr!("settings.preferences.smooth_scroll"),
        "cursor_blinking" => tr!("settings.transfer.field_cursor_blinking"),
        "editor_cursor_style" => tr!("settings.transfer.field_editor_cursor_style"),
        "cursor_motion" => tr!("settings.preferences.cursor_motion"),
        "full_tab_names" => tr!("settings.transfer.field_full_tab_names"),
        _ => "",
    }
}

impl PinaraWorkbench {
    #[inline(never)]
    pub(crate) fn render_preference_transfer_preview(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let state = &self.preference_transfer;
        if !state.busy() && state.preview.is_none() && state.notice.is_none() {
            return None;
        }
        let mut content = v_flex().w_full().gap(px(8.)).p(px(12.)).text_sm();
        if state.busy() {
            content = content.child(tr!("settings.transfer.busy"));
        }
        if let Some(preview) = &state.preview {
            content = content.child(tr!("settings.transfer.preview")).child(
                div()
                    .text_color(cx.theme().muted_foreground)
                    .child(tr!("settings.transfer.description")),
            );
            let mut rows = v_flex()
                .id("preference-transfer-changes")
                .w_full()
                .max_h(px(240.))
                .overflow_y_scroll()
                .gap(px(8.));
            for change in &preview.changes {
                rows = rows.child(
                    v_flex()
                        .gap(px(2.))
                        .child(field_label(&change.field))
                        .child(div().text_color(cx.theme().muted_foreground).child(tr!(
                            "settings.transfer.from_to",
                            before = &change.before,
                            after = &change.after
                        ))),
                );
            }
            if preview.changes.is_empty() {
                rows = rows.child(tr!("settings.transfer.no_changes"));
            }
            content = content.child(rows);
            if preview.import.skipped_fields > 0 {
                content = content.child(tr!(
                    "settings.transfer.skipped",
                    count = preview.import.skipped_fields
                ));
            }
        }
        if let Some(notice) = &state.notice {
            content = content.child(
                div()
                    .text_color(cx.theme().muted_foreground)
                    .child(notice.clone()),
            );
        }
        if state.busy() || state.preview.is_some() {
            let mut buttons = h_flex().gap(px(8.)).child(
                Button::new("cancel-preference-transfer")
                    .small()
                    .ghost()
                    .label(tr!("settings.transfer.cancel"))
                    .on_click(cx.listener(|wb, _, _, cx| {
                        wb.preference_transfer.cancel();
                        cx.notify();
                    })),
            );
            if let Some(preview) = &state.preview {
                buttons = buttons.child(
                    Button::new("confirm-preference-transfer")
                        .small()
                        .primary()
                        .label(tr!("settings.transfer.confirm"))
                        .disabled(
                            preview.changes.is_empty()
                                || state.busy()
                                || !self.settings_ui.config_loaded
                                || self.settings_ui.config_load_error.is_some(),
                        )
                        .on_click(cx.listener(|wb, _, window, cx| {
                            wb.confirm_preference_import(window, cx)
                        })),
                );
            }
            content = content.child(buttons);
        }
        Some(content.into_any_element())
    }
}
