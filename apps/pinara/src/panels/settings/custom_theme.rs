use super::*;
use gpui_kit::base::Selectable as _;
use pinara_core::settings::custom_theme::{CustomTheme, CustomThemeAppearance};

mod editor;

#[inline(never)]
pub(super) fn render_row(wb: &PinaraWorkbench, cx: &mut Context<PinaraWorkbench>) -> AnyElement {
    let state = &wb.custom_theme_ui;
    let library = &wb.settings_ui.config.custom_themes;
    let mut content = v_flex()
        .gap(px(10.))
        .p(px(12.))
        .w_full()
        .child(
            div()
                .text_size(settings_row_text_size())
                .child(tr!("settings.custom_theme.title")),
        )
        .child(
            div()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(tr!("settings.custom_theme.description")),
        )
        .child(
            h_flex()
                .flex_wrap()
                .gap(px(8.))
                .child(
                    Button::new("create-local-colors")
                        .small()
                        .label(tr!("settings.custom_theme.create"))
                        .disabled(state.busy() || !wb.settings_ui.config_loaded)
                        .on_click(
                            cx.listener(|wb, _, window, cx| wb.edit_custom_theme(None, window, cx)),
                        ),
                )
                .child(
                    Button::new("import-local-colors")
                        .small()
                        .label(tr!("settings.custom_theme.import"))
                        .disabled(state.busy() || !wb.settings_ui.config_loaded)
                        .on_click(
                            cx.listener(|wb, _, window, cx| wb.browse_custom_theme(window, cx)),
                        ),
                )
                .when(state.busy(), |row| {
                    row.child(
                        Button::new("cancel-local-colors")
                            .small()
                            .ghost()
                            .label(tr!("settings.custom_theme.cancel"))
                            .on_click(cx.listener(|wb, _, _, cx| {
                                wb.custom_theme_ui.cancel();
                                cx.notify();
                            })),
                    )
                })
                .when(library.light.is_some(), |row| {
                    row.child(
                        Button::new("restore-light-colors")
                            .small()
                            .ghost()
                            .label(tr!("settings.custom_theme.restore_light"))
                            .on_click(cx.listener(|wb, _, window, cx| {
                                wb.restore_custom_theme(CustomThemeAppearance::Light, window, cx)
                            })),
                    )
                })
                .when(library.dark.is_some(), |row| {
                    row.child(
                        Button::new("restore-dark-colors")
                            .small()
                            .ghost()
                            .label(tr!("settings.custom_theme.restore_dark"))
                            .on_click(cx.listener(|wb, _, window, cx| {
                                wb.restore_custom_theme(CustomThemeAppearance::Dark, window, cx)
                            })),
                    )
                }),
        );
    for theme in &library.themes {
        let id = theme.id.clone();
        let delete_id = id.clone();
        let edit_id = id.clone();
        let selected = state
            .preview
            .as_ref()
            .is_some_and(|preview| preview.id == id);
        let modes = match (
            library.light.as_ref() == Some(&id),
            library.dark.as_ref() == Some(&id),
        ) {
            (true, true) => format!(
                "{} · {}",
                tr!("settings.custom_theme.mode_light"),
                tr!("settings.custom_theme.mode_dark")
            ),
            (true, false) => tr!("settings.custom_theme.mode_light").to_owned(),
            (false, true) => tr!("settings.custom_theme.mode_dark").to_owned(),
            _ => String::new(),
        };
        content = content.child(
            h_flex()
                .w_full()
                .gap(px(8.))
                .items_center()
                .child(
                    Button::new(SharedString::from(format!("preview-{id}")))
                        .small()
                        .ghost()
                        .label(theme.name.clone())
                        .selected(selected)
                        .on_click(cx.listener(move |wb, _, _, cx| wb.select_custom_theme(&id, cx))),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(modes),
                )
                .child(div().flex_1())
                .child(
                    Button::new(SharedString::from(format!("edit-{}", theme.id)))
                        .small()
                        .ghost()
                        .label(tr!("settings.custom_theme.edit"))
                        .disabled(state.busy() || !wb.settings_ui.config_loaded)
                        .on_click(cx.listener(move |wb, _, window, cx| {
                            wb.edit_custom_theme(Some(&edit_id), window, cx)
                        })),
                )
                .child(
                    Button::new(SharedString::from(format!("remove-{}", theme.id)))
                        .small()
                        .ghost()
                        .label(tr!("settings.custom_theme.delete"))
                        .on_click(cx.listener(move |wb, _, window, cx| {
                            wb.remove_custom_theme(&delete_id, window, cx)
                        })),
                ),
        );
    }
    if let Some(editor) = &state.editor {
        content = content.child(editor::render(&editor.inputs, cx));
    }
    if let Some(preview) = &state.preview {
        let save_label = if preview.id.is_empty() {
            tr!("settings.custom_theme.save_new")
        } else if [library.light.as_deref(), library.dark.as_deref()]
            .contains(&Some(preview.id.as_str()))
        {
            tr!("settings.custom_theme.save_and_apply_edit")
        } else {
            tr!("settings.custom_theme.save_edit")
        };
        content = content
            .child(render_preview(preview, wb, false, cx))
            .child(render_preview(preview, wb, true, cx))
            .child(
                h_flex()
                    .flex_wrap()
                    .gap(px(8.))
                    .when(state.editor.is_some(), |row| {
                        row.child(
                            Button::new("save-edited-colors")
                                .small()
                                .disabled(!wb.settings_ui.config_loaded)
                                .label(save_label)
                                .on_click(cx.listener(|wb, _, window, cx| {
                                    wb.save_custom_theme(None, false, window, cx);
                                })),
                        )
                    })
                    .child(
                        Button::new("use-local-light")
                            .small()
                            .disabled(state.busy() || !wb.settings_ui.config_loaded)
                            .label(tr!("settings.custom_theme.apply_light"))
                            .on_click(cx.listener(|wb, _, window, cx| {
                                wb.save_custom_theme(
                                    Some(CustomThemeAppearance::Light),
                                    false,
                                    window,
                                    cx,
                                )
                            })),
                    )
                    .child(
                        Button::new("use-local-dark")
                            .small()
                            .disabled(state.busy() || !wb.settings_ui.config_loaded)
                            .label(tr!("settings.custom_theme.apply_dark"))
                            .on_click(cx.listener(|wb, _, window, cx| {
                                wb.save_custom_theme(
                                    Some(CustomThemeAppearance::Dark),
                                    false,
                                    window,
                                    cx,
                                )
                            })),
                    )
                    .child(
                        Button::new("copy-local-colors")
                            .small()
                            .ghost()
                            .disabled(state.busy() || !wb.settings_ui.config_loaded)
                            .label(tr!("settings.custom_theme.save_copy"))
                            .on_click(cx.listener(|wb, _, window, cx| {
                                wb.save_custom_theme(None, true, window, cx)
                            })),
                    ),
            );
    }
    if let Some(notice) = &state.notice {
        content = content.child(
            div()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(notice.clone()),
        );
    }
    content.into_any_element()
}

#[inline(never)]
fn render_preview(theme: &CustomTheme, wb: &PinaraWorkbench, dark: bool, cx: &App) -> AnyElement {
    let settings = &wb.settings_ui.config;
    let config = ui::custom_theme::preview_config(theme, settings, dark, cx);
    let highlight = config.highlight.as_ref();
    let background = highlight
        .and_then(|h| h.editor_background)
        .unwrap_or(cx.theme().background);
    let foreground = highlight
        .and_then(|h| h.editor_foreground)
        .unwrap_or(cx.theme().foreground);
    let token = |name: &str| {
        highlight
            .and_then(|h| h.syntax.style(name))
            .and_then(|s| s.color)
            .unwrap_or(foreground)
    };
    let mut swatches = h_flex().gap(px(5.)).flex_wrap();
    for (key, value) in &theme.colors {
        if let Some(color) = ui::custom_theme::color(value) {
            swatches = swatches.child(
                h_flex()
                    .gap(px(4.))
                    .items_center()
                    .child(div().size(px(18.)).rounded(px(3.)).bg(color))
                    .child(div().text_xs().child(format!("{key} {value}"))),
            );
        }
    }
    v_flex()
        .gap(px(8.))
        .child(div().text_sm().child(format!(
            "{} · {} · {}",
            tr!("settings.custom_theme.preview"),
            theme.name,
            if dark {
                tr!("settings.custom_theme.mode_dark")
            } else {
                tr!("settings.custom_theme.mode_light")
            }
        )))
        .child(swatches)
        .child(
            v_flex()
                .gap(px(3.))
                .p(px(12.))
                .rounded(px(6.))
                .bg(background)
                .text_color(foreground)
                .font_family(ui::resolved_editor_font_family(settings))
                .text_size(px(f32::from(settings.editor_font_size)))
                .child(
                    div()
                        .text_color(token("comment"))
                        .when(settings.editor_italic_comments, |row| row.italic())
                        .child(tr!("settings.custom_theme.preview_code")),
                )
                .child(
                    h_flex()
                        .child(div().text_color(token("keyword")).child("const "))
                        .child(div().child("label = "))
                        .child(div().text_color(token("string")).child("\"Pinara\""))
                        .child(div().child(";")),
                ),
        )
        .into_any_element()
}
