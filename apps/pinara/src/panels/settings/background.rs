use pinara_core::settings::BackgroundFit;

use super::*;

#[inline(never)]
pub(super) fn render_row(
    item: SettingItem,
    wb: &PinaraWorkbench,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    match item {
        SettingItem::BackgroundImage => render_image(wb, cx),
        SettingItem::BackgroundOpacity => {
            let value = wb.settings_ui.config.background_opacity;
            let default = AppSettings::default().background_opacity;
            let reset = (value != default).then(|| {
                render_reset_link("reset-background-opacity", cx, move |wb, window, cx| {
                    wb.update_app_settings(
                        |settings| settings.background_opacity = default,
                        window,
                        cx,
                    );
                })
            });
            let control = render_stepper(
                "background-opacity",
                format!("{value}%"),
                value == 0,
                value >= 100,
                |wb, window, cx| {
                    wb.update_app_settings(
                        |settings| {
                            settings.background_opacity =
                                settings.background_opacity.saturating_sub(1)
                        },
                        window,
                        cx,
                    )
                },
                |wb, window, cx| {
                    wb.update_app_settings(
                        |settings| {
                            settings.background_opacity =
                                settings.background_opacity.saturating_add(1).min(100)
                        },
                        window,
                        cx,
                    )
                },
                cx,
            );
            render_setting_row(
                "row-background-opacity",
                tr!("settings.background.opacity"),
                Some(tr!("settings.background.opacity_description")),
                reset,
                control,
                cx,
            )
        }
        SettingItem::BackgroundFit => {
            let current = wb.settings_ui.config.background_fit;
            let reset = (current != BackgroundFit::Cover).then(|| {
                render_reset_link("reset-background-fit", cx, |wb, window, cx| {
                    wb.update_app_settings(
                        |settings| settings.background_fit = BackgroundFit::Cover,
                        window,
                        cx,
                    );
                })
            });
            let view = cx.entity();
            let control = settings_select_trigger("background-fit", fit_label(current))
                .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                    menu = ui::choice_menu(menu);
                    for fit in [
                        BackgroundFit::Cover,
                        BackgroundFit::Contain,
                        BackgroundFit::Stretch,
                        BackgroundFit::Tile,
                    ] {
                        let view = view.clone();
                        menu = menu.item(
                            PopupMenuItem::new(fit_label(fit))
                                .checked(fit == current)
                                .on_click(move |_, window, cx| {
                                    view.update(cx, |wb, cx| {
                                        wb.update_app_settings(
                                            |settings| settings.background_fit = fit,
                                            window,
                                            cx,
                                        )
                                    });
                                }),
                        );
                    }
                    menu
                })
                .into_any_element();
            render_setting_row(
                "row-background-fit",
                tr!("settings.background.fit"),
                Some(tr!("settings.background.fit_description")),
                reset,
                control,
                cx,
            )
        }
        _ => unreachable!("non-background setting passed to background::render_row"),
    }
}

fn fit_label(fit: BackgroundFit) -> &'static str {
    match fit {
        BackgroundFit::Cover => tr!("settings.background.cover"),
        BackgroundFit::Contain => tr!("settings.background.contain"),
        BackgroundFit::Stretch => tr!("settings.background.stretch"),
        BackgroundFit::Tile => tr!("settings.background.tile"),
    }
}

#[inline(never)]
fn render_image(wb: &PinaraWorkbench, cx: &mut Context<PinaraWorkbench>) -> AnyElement {
    let configured = wb.settings_ui.config.background_image.as_deref();
    let description = configured.unwrap_or(tr!("settings.background.image_description"));
    let control = h_flex()
        .gap_2()
        .child(
            Button::new("choose-background")
                .small()
                .label(tr!("settings.background.choose"))
                .on_click(cx.listener(|wb, _, window, cx| wb.choose_background(window, cx))),
        )
        .child(
            Button::new("clear-background")
                .small()
                .ghost()
                .label(tr!("settings.background.clear"))
                .disabled(configured.is_none() && wb.background_notice().is_none())
                .on_click(cx.listener(|wb, _, window, cx| wb.clear_background(window, cx))),
        )
        .into_any_element();
    v_flex()
        .w_full()
        .child(render_setting_row(
            "row-background-image",
            tr!("settings.background.image"),
            Some(description),
            None,
            control,
            cx,
        ))
        .when_some(wb.background_notice(), |body, notice| {
            body.child(
                div()
                    .px(px(14.))
                    .pb_2()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(notice.to_owned()),
            )
        })
        .into_any_element()
}
