use std::path::Path;

use gpui_kit::{
    App, AppContext as _, Entity, FontWeight, MouseButton,
    component::{
        checkbox::Checkbox,
        input::{Input, InputEvent, InputState},
        select::{SearchableVec, Select, SelectState},
    },
    rems,
};
use pinara_core::{FlashImageFormat, ProjectConfig, ProjectDeviceConfig, ProjectFlashConfig};

use super::*;

pub(super) struct FlashConfigDialog {
    pub(super) chip: Entity<InputState>,
    pub(super) script: Entity<SelectState<SearchableVec<String>>>,
    pub(super) backend: DeviceBackendPreference,
    pub(super) speed: Entity<InputState>,
    pack: Entity<InputState>,
    loader: Entity<InputState>,
    pub(super) timeout: Entity<InputState>,
    pub(super) image: Entity<InputState>,
    pub(super) address: Entity<InputState>,
    verify: bool,
    reset: bool,
    download_tab: bool,
}

fn text(input: &Entity<InputState>, cx: &App) -> Option<String> {
    let value = input.read(cx).value();
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_owned())
}

fn is_bin_image(image: Option<&str>, saved: Option<&ProjectFlashConfig>) -> bool {
    let Some(path) = image else {
        return false;
    };
    saved
        .filter(|f| f.image_path.as_deref() == image)
        .and_then(|f| f.image_format)
        .or_else(|| FlashImageFormat::infer_from_path(Path::new(path)))
        == Some(FlashImageFormat::RawBin)
}

fn configured_part(device: &ProjectDeviceConfig) -> String {
    let Some(part) = device.effective_chip_or_profile() else {
        return String::new();
    };
    pinara_core::find_target_chip(part)
        .map(|chip| chip.chip_name)
        .unwrap_or_else(|| part.to_owned())
}

impl FlashConfigDialog {
    fn new(wb: &PinaraWorkbench, window: &mut Window, cx: &mut Context<PinaraWorkbench>) -> Self {
        let project = &wb.cmake_project.project_config;
        let device = project.device.clone().unwrap_or_default();
        let flash = project.flash.clone().unwrap_or_default();
        let mut scripts = wb.installed_openocd_targets().unwrap_or_default().to_vec();
        // Keep an unavailable saved script visible so an unrelated edit cannot silently
        // switch the project back to automatic target selection.
        if let Some(current) = &device.openocd_target
            && !scripts.contains(current)
        {
            scripts.push(current.clone());
        }
        let script = cx.new(|cx| {
            let mut select =
                SelectState::new(SearchableVec::new(scripts), None, window, cx).searchable(true);
            if let Some(current) = &device.openocd_target {
                select.set_selected_value(current, window, cx);
            }
            select
        });
        let mut input = |value: String, placeholder: String| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(placeholder)
                    .default_value(value)
            })
        };
        let path = |p: &Option<PathBuf>| {
            p.as_deref()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default()
        };
        let part_hint = wb
            .inferred_chip_name()
            .map(|chip| tr!("devices.flash.inferred_part", chip = chip))
            .or_else(|| wb.detected_target_chip().map(|chip| chip.chip_name))
            .unwrap_or_else(|| tr!("devices.flash.part_hint").to_owned());
        let form = Self {
            chip: input(configured_part(&device), part_hint),
            script,
            backend: wb.effective_backend_preference(),
            speed: input(
                device
                    .adapter_speed_khz
                    .map(|s| s.to_string())
                    .unwrap_or_default(),
                tr!("devices.flash.default_speed").into(),
            ),
            pack: input(path(&device.pack), tr!("devices.flash.pack_hint").into()),
            loader: input(
                path(&device.external_loader),
                tr!("devices.flash.loader_hint").into(),
            ),
            timeout: input(flash.timeout_secs.to_string(), String::new()),
            image: input(
                flash.image_path.unwrap_or_default(),
                tr!("devices.flash.image_hint").into(),
            ),
            address: input(
                flash
                    .image_base_address
                    .map(|a| format!("0x{a:08X}"))
                    .unwrap_or_default(),
                "0x08000000".into(),
            ),
            verify: flash.verify,
            reset: flash.run_after_flash,
            download_tab: false,
        };
        for input in [&form.chip, &form.pack, &form.image] {
            cx.subscribe(input, |_, _, event, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            })
            .detach();
        }
        form
    }

    fn script_placeholder(&self, wb: &PinaraWorkbench, scripts: &[String], cx: &App) -> String {
        let part = text(&self.chip, cx);
        let target = match part.as_deref().or_else(|| wb.inferred_chip_name()) {
            Some(name) => pinara_core::flash::resolve_toolchain_target(
                name,
                text(&self.pack, cx).map(PathBuf::from),
                None,
                None,
                scripts,
            ),
            None => wb.detected_target_chip(),
        };
        match target {
            Some(chip) if scripts.contains(&chip.target_script) => {
                tr!("devices.flash.matched_script", script = chip.target_script)
            }
            Some(_) if !scripts.is_empty() => tr!("devices.flash.find_script").into(),
            _ => tr!("devices.flash.auto_script").into(),
        }
    }

    fn project_config(&self, current: &ProjectConfig, cx: &App) -> Result<ProjectConfig, String> {
        let mut project = current.clone();
        let mut device = current.device.clone().unwrap_or_default();
        device.openocd_target = self.script.read(cx).selected_value().cloned();
        let part = text(&self.chip, cx);
        if part.as_deref().unwrap_or_default() != configured_part(&device) {
            if let Some(name) = &part
                && (name.chars().any(char::is_control)
                    || ((device.openocd_target.is_none()
                        || self.backend == DeviceBackendPreference::PyOcdPack)
                        && pinara_core::normalize_pyocd_pack_target(name).is_none()))
            {
                return Err(tr!("devices.flash.invalid_part").into());
            }
            device.chip = part;
            device.profile = None;
        }
        device.adapter_speed_khz = text(&self.speed, cx)
            .map(|value| value.parse::<u32>())
            .transpose()
            .map_err(|_| tr!("core.project.err_adapter_speed"))?;
        device.pack = text(&self.pack, cx).map(PathBuf::from);
        device.external_loader = text(&self.loader, cx).map(PathBuf::from);
        if current.device.is_some() || device != ProjectDeviceConfig::default() {
            project.device = Some(device);
        }

        let mut flash = current.flash.clone().unwrap_or_default();
        flash.verify = self.verify;
        flash.run_after_flash = self.reset;
        flash.timeout_secs = self
            .timeout
            .read(cx)
            .value()
            .trim()
            .parse()
            .map_err(|_| tr!("core.project.err_flash_timeout"))?;
        let image = text(&self.image, cx);
        let image_changed = image != flash.image_path;
        if image_changed {
            flash.image_path = image;
            flash.image_format = None;
        }
        if is_bin_image(flash.image_path.as_deref(), current.flash.as_ref()) {
            flash.image_base_address = text(&self.address, cx)
                .map(|raw| {
                    match raw.strip_prefix("0x").or_else(|| raw.strip_prefix("0X")) {
                        Some(hex) => u32::from_str_radix(hex, 16),
                        None => raw.parse::<u32>(),
                    }
                    .map(u64::from)
                })
                .transpose()
                .map_err(|_| tr!("devices.flash.invalid_address"))?;
        } else if image_changed {
            flash.image_base_address = None;
        }
        if current.flash.is_some() || flash != ProjectFlashConfig::default() {
            project.flash = Some(flash);
        }
        project.validate().map_err(|err| err.to_string())?;
        Ok(project)
    }
}

impl PinaraWorkbench {
    pub(crate) fn can_configure_flash(&self) -> bool {
        let project = &self.cmake_project;
        self.workspace.is_some()
            && !project.project_config.build.is_esp_idf()
            && !project.inspecting
            && !project.configuring
            && !project.saving_project_config
            && self.flash_panel.probes.local_config_loaded
            && !self.flash_panel.is_running()
            && self.flash_panel.probe_check.cancel.is_none()
            && !self.is_workflow_running()
            && !self.is_building()
            && !self.debug_panel.has_active_session()
    }

    pub(crate) fn open_flash_config(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_configure_flash() {
            return;
        }
        self.flash_panel.config = Some(FlashConfigDialog::new(self, window, cx));
        cx.notify();
    }

    pub(in crate::app) fn is_flash_config_open(&self) -> bool {
        self.flash_panel.config.is_some()
    }

    pub(in crate::app) fn close_flash_config(&mut self, cx: &mut Context<Self>) {
        self.flash_panel.config = None;
        cx.notify();
    }

    fn save_flash_config(&mut self, cx: &mut Context<Self>) {
        let Some(form) = &self.flash_panel.config else {
            return;
        };
        if !self.can_configure_flash() {
            return;
        }
        let current = &self.cmake_project.project_config;
        let project = match form.project_config(current, cx) {
            Ok(project) => project,
            Err(message) => {
                self.notices.error(message);
                cx.notify();
                return;
            }
        };
        let backend = form.backend;
        let backend_changed = backend != self.effective_backend_preference();
        let project_changed = project != *current;
        if project_changed && let Some(message) = &self.cmake_project.project_config_error {
            self.notices.error(message.clone());
            cx.notify();
            return;
        }
        if backend_changed
            && let Some(message) = &self.flash_panel.probes.local_config_blocked_error
        {
            self.notices.error(message.clone());
            cx.notify();
            return;
        }
        if project_changed {
            let before = current.flash.clone().unwrap_or_default();
            let after = project.flash.clone().unwrap_or_default();
            if (
                before.image_path,
                before.image_format,
                before.image_base_address,
            ) != (
                after.image_path,
                after.image_format,
                after.image_base_address,
            ) && let Some(run) = &mut self.build_panel.last_run
            {
                // A new image must be captured together with its symbols at build time.
                run.artifact = None;
            }
            self.cmake_project.project_config = project;
            self.cmake_project.recompute_dirty();
            self.save_project_config_headless(cx);
        }
        if backend_changed {
            self.set_local_backend_preference(backend, cx);
        }
        if project_changed || backend_changed {
            self.invalidate_device_inspection();
        }
        self.close_flash_config(cx);
    }

    #[inline(never)]
    fn render_target_options(
        &self,
        form: &FlashConfigDialog,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let view = cx.entity();
        let backend = form.backend;
        let picker = ui::select_button("flash-backend-pref")
            .small()
            .label(backend.label())
            .dropdown_menu_with_anchor(Anchor::BottomLeft, move |mut menu, _, _| {
                menu = ui::choice_menu(menu);
                for &pref in DeviceBackendPreference::ALL {
                    let view = view.clone();
                    menu = menu.item(
                        PopupMenuItem::new(pref.label())
                            .checked(pref == backend)
                            .on_click(move |_, _, cx| {
                                view.update(cx, |wb, cx| {
                                    if let Some(form) = &mut wb.flash_panel.config {
                                        form.backend = pref;
                                        cx.notify();
                                    }
                                })
                            }),
                    );
                }
                menu
            });
        let scripts = self.installed_openocd_targets().unwrap_or_default();

        let show = |pref| backend == DeviceBackendPreference::Auto || backend == pref;
        let mut fields = v_flex()
            .gap_3()
            .child(field(
                tr!("devices.flash.part"),
                Input::new(&form.chip).small().cleanable(true),
            ))
            .child(field(tr!("devices.flash.local_backend"), picker))
            .child(field(
                tr!("devices.flash.speed"),
                Input::new(&form.speed).small(),
            ));
        if show(DeviceBackendPreference::OpenOcd) {
            let select = Select::new(&form.script)
                .id("flash-target-script")
                .w_full()
                .small()
                .cleanable(true)
                .disabled(scripts.is_empty() && form.script.read(cx).selected_value().is_none())
                .placeholder(form.script_placeholder(self, scripts, cx))
                .search_placeholder(tr!("devices.flash.find_script"))
                .menu_max_h(px(220.));
            fields = fields.child(field(tr!("devices.flash.openocd_target"), select));
        }
        if show(DeviceBackendPreference::PyOcdPack) {
            fields = fields.child(field(
                "CMSIS-Pack",
                Input::new(&form.pack).small().cleanable(true),
            ));
        }
        if show(DeviceBackendPreference::CubeProgrammerCli) {
            fields = fields.child(field(
                tr!("devices.flash.loader"),
                Input::new(&form.loader).small().cleanable(true),
            ));
        }
        let note = match backend {
            DeviceBackendPreference::PyOcdPack => tr!("devices.flash.pyocd_hint").to_owned(),
            DeviceBackendPreference::CubeProgrammerCli => tr!("devices.flash.cube_hint").to_owned(),
            _ if scripts.is_empty() => tr!("devices.flash.no_scripts").to_owned(),
            _ => tr!("devices.flash.target_hint", count = scripts.len()),
        };
        fields
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(note),
            )
            .into_any_element()
    }

    #[inline(never)]
    fn render_download_options(
        &self,
        form: &FlashConfigDialog,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let bin = is_bin_image(
            text(&form.image, cx).as_deref(),
            self.cmake_project.project_config.flash.as_ref(),
        );
        let verify = Checkbox::new("flash-config-verify")
            .small()
            .checked(form.verify)
            .label(tr!("devices.flash.verify"))
            .on_change(cx.listener(|this, value, _, cx| {
                if let Some(form) = &mut this.flash_panel.config {
                    form.verify = *value;
                    cx.notify();
                }
            }));
        let reset = Checkbox::new("flash-config-reset")
            .small()
            .checked(form.reset)
            .label(tr!("devices.flash.reset"))
            .on_change(cx.listener(|this, value, _, cx| {
                if let Some(form) = &mut this.flash_panel.config {
                    form.reset = *value;
                    cx.notify();
                }
            }));
        v_flex()
            .gap_3()
            .child(field(
                tr!("devices.flash.image"),
                Input::new(&form.image).small().cleanable(true),
            ))
            .child(field(
                tr!("devices.flash.address"),
                Input::new(&form.address)
                    .small()
                    .cleanable(true)
                    .disabled(!bin),
            ))
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(tr!("devices.flash.image_note")),
            )
            .child(div().h(px(1.)).bg(cx.theme().border))
            .child(field(
                tr!("devices.flash.timeout"),
                Input::new(&form.timeout).small(),
            ))
            .child(field(
                tr!("devices.flash.after_write"),
                v_flex().gap_2().child(verify).child(reset),
            ))
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(tr!("devices.flash.reset_note")),
            )
            .into_any_element()
    }

    #[inline(never)]
    pub(in crate::app) fn render_flash_config(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let form = self.flash_panel.config.as_ref()?;
        let mut tabs = h_flex()
            .gap_1()
            .pb_2()
            .border_b_1()
            .border_color(cx.theme().border);
        for (download, id, title) in [
            (false, "flash-tab-target", tr!("devices.flash.tab_target")),
            (
                true,
                "flash-tab-download",
                tr!("devices.flash.tab_download"),
            ),
        ] {
            let button = Button::new(id)
                .ghost()
                .small()
                .label(title)
                .on_click(cx.listener(move |wb, _, _, cx| {
                    if let Some(form) = &mut wb.flash_panel.config {
                        form.download_tab = download;
                        cx.notify();
                    }
                }));
            tabs = tabs.child(ui::panel_tab(button, form.download_tab == download, cx));
        }
        let body = if form.download_tab {
            self.render_download_options(form, cx)
        } else {
            self.render_target_options(form, cx)
        };
        let theme = cx.theme();
        let card = v_flex()
            .id("flash-config-dialog")
            .w(px(548.))
            .max_w(gpui_kit::relative(1.))
            .h(px(466.))
            .max_h(gpui_kit::relative(1.))
            .rounded(px(12.))
            .border_1()
            .border_color(theme.border)
            .bg(theme.popover)
            .shadow_lg()
            .p_4()
            .gap_3()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(PinaraIcon::Sliders.sized(16.).text_color(theme.primary))
                    .child(
                        div()
                            .flex_1()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_size(rems(15. / 16.))
                            .child(tr!("devices.flash.config_title")),
                    )
                    .child(
                        Button::new("flash-config-close")
                            .ghost()
                            .with_size(px(24.))
                            .icon(PinaraIcon::Close)
                            .on_click(cx.listener(|wb, _, _, cx| wb.close_flash_config(cx))),
                    ),
            )
            .child(tabs)
            .child(
                div()
                    .id("flash-config-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .p_1()
                    .child(body),
            )
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .pt_3()
                    .border_t_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(tr!("devices.flash.save_hint")),
                    )
                    .child(
                        Button::new("flash-config-cancel")
                            .outline()
                            .small()
                            .label(tr!("devices.flash.probe_modal_cancel"))
                            .on_click(cx.listener(|wb, _, _, cx| wb.close_flash_config(cx))),
                    )
                    .child(
                        Button::new("flash-config-save")
                            .primary()
                            .small()
                            .label(tr!("devices.flash.save"))
                            .disabled(!self.can_configure_flash())
                            .on_click(cx.listener(|wb, _, _, cx| wb.save_flash_config(cx))),
                    ),
            );
        Some(
            div()
                .id("flash-config-backdrop")
                .absolute()
                .inset_0()
                .bg(theme.background.opacity(0.55))
                .flex()
                .p_4()
                .items_center()
                .justify_center()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|wb, _, _, cx| wb.close_flash_config(cx)),
                )
                .child(card)
                .into_any_element(),
        )
    }
}

fn field(label: &'static str, control: impl IntoElement) -> AnyElement {
    h_flex()
        .items_center()
        .gap_3()
        .child(
            div()
                .w(px(138.))
                .flex_shrink_0()
                .text_size(rems(12.5 / 16.))
                .child(label),
        )
        .child(div().flex_1().min_w_0().child(control))
        .into_any_element()
}
