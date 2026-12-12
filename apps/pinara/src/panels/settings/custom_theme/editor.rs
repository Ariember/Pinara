use super::*;

#[inline(never)]
pub(super) fn render(
    inputs: &[Entity<InputState>; 5],
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let mut form = v_flex().gap(px(8.)).w_full().child(
        div()
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .child(tr!("settings.custom_theme.edit_help")),
    );
    for (label, input) in [
        tr!("settings.custom_theme.name"),
        tr!("settings.custom_theme.background"),
        tr!("settings.custom_theme.foreground"),
        tr!("settings.custom_theme.accent"),
        tr!("settings.custom_theme.comment"),
    ]
    .into_iter()
    .zip(inputs)
    {
        form = form.child(
            h_flex()
                .gap(px(8.))
                .items_center()
                .child(div().w(px(96.)).flex_shrink_0().text_sm().child(label))
                .child(Input::new(input).small().aria_label(label)),
        );
    }
    form.child(
        h_flex()
            .gap(px(8.))
            .child(
                Button::new("preview-edited-colors")
                    .small()
                    .label(tr!("settings.custom_theme.preview_edit"))
                    .on_click(cx.listener(|wb, _, _, cx| wb.preview_custom_theme_edit(cx))),
            )
            .child(
                Button::new("cancel-edited-colors")
                    .small()
                    .ghost()
                    .label(tr!("settings.custom_theme.cancel_edit"))
                    .on_click(cx.listener(|wb, _, window, cx| {
                        wb.custom_theme_ui.cancel();
                        wb.settings_ui
                            .search_input
                            .update(cx, |input, cx| input.focus(window, cx));
                        cx.notify();
                    })),
            ),
    )
    .into_any_element()
}
