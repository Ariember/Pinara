use super::*;
use pinara_core::settings::NetworkProxy;

pub(super) struct ProxyForm {
    host: Entity<InputState>,
    port: Entity<InputState>,
    pending: bool,
}

impl ProxyForm {
    pub(super) fn new(window: &mut Window, cx: &mut Context<PinaraWorkbench>) -> Self {
        Self {
            host: cx.new(|cx| InputState::new(window, cx).placeholder("127.0.0.1")),
            port: cx.new(|cx| InputState::new(window, cx).placeholder("7890")),
            pending: false,
        }
    }

    fn values(&self, cx: &App) -> Result<NetworkProxy, &'static str> {
        let host = self.host.read(cx).value();
        let host = host.trim();
        let host = host.strip_prefix("http://").unwrap_or(host);
        let host = host.strip_suffix('/').unwrap_or(host);
        let host = host
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .filter(|s| s.contains(':'))
            .unwrap_or(host);
        let port = self
            .port
            .read(cx)
            .value()
            .trim()
            .parse::<u16>()
            .map_err(|_| tr!("settings.general.proxy_invalid_port"))?;
        let proxy = NetworkProxy::Custom {
            host: host.into(),
            port,
        };
        proxy.validate()?;
        Ok(proxy)
    }
}

impl SettingsModalState {
    pub(crate) fn sync_proxy(&mut self, window: &mut Window, cx: &mut Context<PinaraWorkbench>) {
        self.proxy.pending = false;
        if let NetworkProxy::Custom { host, port } = &self.config.network_proxy {
            self.proxy
                .host
                .update(cx, |i, cx| i.set_value(host.clone(), window, cx));
            self.proxy
                .port
                .update(cx, |i, cx| i.set_value(port.to_string(), window, cx));
        }
    }
}

impl PinaraWorkbench {
    fn choose_proxy(&mut self, mode: NetworkProxy, window: &mut Window, cx: &mut Context<Self>) {
        self.settings_ui.proxy.pending = false;
        self.update_app_settings(|s| s.network_proxy = mode, window, cx);
    }
}

#[inline(never)]
pub(super) fn render(wb: &PinaraWorkbench, cx: &mut Context<PinaraWorkbench>) -> AnyElement {
    let form = &wb.settings_ui.proxy;
    let current = &wb.settings_ui.config.network_proxy;
    let custom = form.pending || matches!(current, NetworkProxy::Custom { .. });
    let direct = !custom && *current == NetworkProxy::Direct;
    let label = if custom {
        tr!("settings.general.proxy_custom")
    } else if direct {
        tr!("settings.general.proxy_direct")
    } else {
        tr!("settings.general.proxy_system")
    };
    let view = cx.entity();
    let select = settings_select_trigger("network-proxy", label).dropdown_menu_with_anchor(
        Anchor::TopRight,
        move |menu, _, _| {
            let mut menu = ui::choice_menu(menu);
            for (label, checked, mode) in [
                (
                    tr!("settings.general.proxy_direct"),
                    direct,
                    Some(NetworkProxy::Direct),
                ),
                (
                    tr!("settings.general.proxy_system"),
                    !direct && !custom,
                    Some(NetworkProxy::System),
                ),
                (tr!("settings.general.proxy_custom"), custom, None),
            ] {
                let view = view.clone();
                menu = menu.item(PopupMenuItem::new(label).checked(checked).on_click(
                    move |_, window, cx| {
                        view.update(cx, |wb, cx| {
                            if let Some(mode) = mode.clone() {
                                wb.choose_proxy(mode, window, cx);
                            } else if !custom {
                                wb.settings_ui.proxy.pending = true;
                                cx.notify();
                            }
                        });
                    },
                ));
            }
            menu
        },
    );
    let reset = (direct || custom).then(|| {
        render_reset_link("reset-proxy", cx, |wb, window, cx| {
            wb.choose_proxy(NetworkProxy::default(), window, cx);
        })
    });
    let item = SettingItem::NetworkProxy;
    let description = if form.pending {
        Some(tr!("settings.general.proxy_pending"))
    } else {
        item.description()
    };
    let row = render_setting_row(
        "row-network-proxy",
        item.label(),
        description,
        reset,
        select.into_any_element(),
        cx,
    );
    if !custom {
        return row;
    }
    v_flex()
        .w_full()
        .child(row)
        .child(
            h_flex()
                .w_full()
                .items_center()
                .gap_2()
                .px(px(14.))
                .pb(px(12.))
                .text_sm()
                .child(tr!("settings.general.proxy_host"))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(Input::new(&form.host).small()),
                )
                .child(tr!("settings.general.proxy_port"))
                .child(div().w(px(78.)).child(Input::new(&form.port).small()))
                .child(
                    Button::new("proxy-apply")
                        .primary()
                        .small()
                        .label(tr!("settings.general.proxy_apply"))
                        .on_click(cx.listener(|wb, _, window, cx| {
                            match wb.settings_ui.proxy.values(cx) {
                                Ok(proxy) => wb.choose_proxy(proxy, window, cx),
                                Err(message) => {
                                    wb.report_error(message.to_owned());
                                    cx.notify();
                                }
                            }
                        })),
                ),
        )
        .into_any_element()
}
