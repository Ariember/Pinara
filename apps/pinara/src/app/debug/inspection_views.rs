use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, FontWeight, Pixels, SharedString, component::input::Input, div, px, rems,
};
use pinara_core::{FaultPcPrecision, SvdReadSafety};
use pinara_engine::debug::{
    FaultSourceResolution, FrameContext, MemoryViewMode, RttStatus, WatchChildSegment,
};

use super::*;
use crate::icons::PinaraIcon;
use crate::{motion, ui};

fn register_value(raw: &str) -> String {
    if let Some(hex) = raw.strip_prefix("0x").or_else(|| raw.strip_prefix("0X"))
        && (1..=8).contains(&hex.len())
        && hex.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return format!("0x{:0>8}", hex.to_ascii_uppercase());
    }
    raw.to_owned()
}

#[cfg(test)]
#[test]
fn inspection_sidebar_register_values_preserve_non_hex_and_wide_data() {
    assert_eq!(register_value("0x80000ee"), "0x080000EE");
    assert_eq!(register_value("0x0"), "0x00000000");
    for raw in ["<unavailable>", "0x", "0x123456789", "0x4 <main>"] {
        assert_eq!(register_value(raw), raw);
    }
}

impl PinaraWorkbench {
    fn debug_inspection_available(&self) -> bool {
        self.results_tab == Some(ResultsTab::Debug)
            && !self.cmake_project.project_config.build.is_esp_idf()
    }

    pub(in crate::app) fn debug_inspection_open(&self) -> bool {
        self.debug_inspection_available() && !self.debug_panel.inspection_collapsed
    }

    pub(crate) fn debug_inspection_expand_button(&self, cx: &mut Context<Self>) -> Option<Button> {
        (self.debug_panel.inspection_collapsed && self.debug_inspection_available()).then(|| {
            Button::new("debug-inspection-expand")
                .ghost()
                .xsmall()
                .compact()
                .label(tr!("devices.debug.expand_sidebar"))
                .on_click(cx.listener(|wb, _, _, cx| {
                    wb.debug_panel.inspection_collapsed = false;
                    cx.notify();
                }))
        })
    }

    #[inline(never)]
    pub(in crate::app) fn render_debug_inspection(
        &self,
        width: Pixels,
        header_width: Pixels,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let tab_bar = self.render_inspection_tab_bar(header_width, window, cx);
        let section = self.debug_panel.inspection.section;
        let content = match section {
            InspectionSection::StackWatch => self.render_stack_and_watch_section(width, window, cx),
            InspectionSection::Memory => self.render_memory_section(cx),
            InspectionSection::Peripherals => self.render_svd_section(cx),
            InspectionSection::Fault => self.render_fault_section(cx),
            InspectionSection::LiveRtt => self.render_live_and_rtt_section(cx),
        };

        v_flex()
            .id("debug-inspection")
            .test_support()
            .w(width)
            .h_full()
            .min_h_0()
            .ml(px(crate::app::INSPECTION_GAP))
            .rounded(px(10.))
            .bg(cx.theme().background)
            .border_1()
            .border_color(cx.theme().border)
            .overflow_hidden()
            .text_sm()
            .child(tab_bar)
            .child(motion::tab_body_fade(
                ("debug-inspection-body", section as usize),
                v_flex()
                    .id("debug-inspection-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .p_2()
                    .gap_1p5()
                    .child(content)
                    .into_any_element(),
            ))
            .into_any_element()
    }

    #[inline(never)]
    fn render_inspection_tab_bar(
        &self,
        width: Pixels,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let active_sec = self.debug_panel.inspection.section;
        let has_fault = self.debug_panel.inspection.fault.detected_at_stop.is_some()
            || self
                .debug_panel
                .inspection
                .fault
                .snapshot
                .as_ref()
                .is_some_and(|r| r.as_ref().is_ok_and(|s| !s.report.causes.is_empty()));

        let tabs = [
            (
                "debug-tab-watch",
                InspectionSection::StackWatch,
                tr!("devices.debug.tab_stack_watch"),
            ),
            (
                "debug-tab-memory",
                InspectionSection::Memory,
                tr!("devices.debug.tab_memory"),
            ),
            (
                "debug-tab-svd",
                InspectionSection::Peripherals,
                tr!("devices.debug.tab_peripherals"),
            ),
            (
                "debug-tab-fault",
                InspectionSection::Fault,
                tr!("devices.debug.tab_fault"),
            ),
            (
                "debug-tab-live-rtt",
                InspectionSection::LiveRtt,
                tr!("devices.debug.tab_live_rtt"),
            ),
        ];

        // Match the compact XSmall buttons (text-xs, px-1, min-w-5) at the current UI scale.
        let rem = window.rem_size();
        let style = window.text_style();
        let mut needed = px(2. * (tabs.len() - 1) as f32);
        for (_, _, label) in tabs {
            let line = window.text_system().shape_line(
                label.into(),
                rem * 0.75,
                &[style.to_run(label.len())],
                None,
            );
            needed += (line.width.ceil() + rem * 0.5).max(rem * 1.25);
        }
        // Panel borders, horizontal padding, gap, and the collapse button.
        let available = (width - px(2. + 12. + 4. + ui::ICON_BTN_COMPACT)).max(px(0.));
        let mut bar = h_flex().flex_1().min_w_0().gap(px(2.)).overflow_hidden();
        if needed > available {
            let (_, _, label) = tabs
                .into_iter()
                .find(|(_, section, _)| *section == active_sec)
                .expect("every inspection section has a tab");
            let view = cx.entity();
            let trigger = Button::new("debug-inspection-menu")
                .xsmall()
                .compact()
                .max_w(available)
                .label(label)
                .dropdown_caret(true)
                .map(|btn| {
                    if has_fault && active_sec != InspectionSection::Fault {
                        btn.danger()
                    } else {
                        btn.primary()
                    }
                });
            bar = bar.child(trigger.dropdown_menu(move |mut menu, _, _| {
                menu = ui::choice_menu(menu);
                for (_, section, label) in tabs {
                    let view = view.clone();
                    menu = menu.item(
                        PopupMenuItem::new(label)
                            .checked(section == active_sec)
                            .on_click(move |_, window, cx| {
                                view.update(cx, |wb, cx| {
                                    wb.select_debug_inspection_section(section, window, cx);
                                });
                            }),
                    );
                }
                menu
            }));
        } else {
            for (id, section, label) in tabs {
                let is_active = active_sec == section;
                let mut btn = Button::new(id).xsmall().compact().label(label);
                if is_active {
                    btn = btn.primary();
                } else if section == InspectionSection::Fault && has_fault {
                    btn = btn.danger();
                } else {
                    btn = btn.ghost();
                }
                bar = bar.child(ui::panel_tab(
                    btn.on_click(cx.listener(move |wb, _, window, cx| {
                        wb.select_debug_inspection_section(section, window, cx);
                    })),
                    is_active,
                    cx,
                ));
            }
        }

        h_flex()
            .w_full()
            .h(px(crate::app::TITLEBAR_HEIGHT_PX - 1.))
            .flex_shrink_0()
            .items_center()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .w((width - px(2.)).max(px(0.)))
                    .overflow_hidden()
                    .px(px(6.))
                    .gap(px(4.))
                    .child(bar)
                    .child(
                        Button::new("debug-inspection-collapse")
                            .ghost()
                            .with_size(px(ui::ICON_BTN_COMPACT))
                            .icon(PinaraIcon::ChevronRight)
                            .tooltip(tr!("devices.debug.collapse_sidebar"))
                            .on_click(cx.listener(|wb, _, _, cx| {
                                wb.debug_panel.inspection_collapsed = true;
                                cx.notify();
                            })),
                    ),
            )
            .into_any_element()
    }

    #[inline(never)]
    fn render_stack_and_watch_section(
        &self,
        width: Pixels,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let panel = &self.debug_panel;
        let state = &panel.inspection;
        let mut body = v_flex().gap_1p5();

        // Fault alert quick jump banner whenever a Cortex-M Fault stop is detected
        if state.fault.detected_at_stop.is_some() {
            body = body.child(
                Button::new("debug-fault-alert-jump")
                    .danger()
                    .small()
                    .label(tr!("devices.debug.fault_banner_alert"))
                    .on_click(cx.listener(|wb, _, window, cx| {
                        wb.select_debug_inspection_section(InspectionSection::Fault, window, cx);
                    })),
            );
        }

        body = body
            .child(self.inspection_group(
                "debug-group-watch",
                tr!("devices.debug.section_watch"),
                window,
                cx,
                |cx| self.render_watch_block(cx),
            ))
            .child(self.inspection_group(
                "debug-group-stack",
                tr!("devices.debug.section_call_stack"),
                window,
                cx,
                |cx| self.render_call_stack(cx),
            ));
        if let Some(frame) = state.frame {
            let width_rem = width / window.rem_size();
            body = body
                .child(self.inspection_group(
                    "debug-group-locals",
                    tr!("devices.debug.section_locals", level = frame.level),
                    window,
                    cx,
                    |cx| self.render_frame_locals(frame, cx),
                ))
                .child(self.inspection_group(
                    "debug-group-expression",
                    tr!("devices.debug.section_expressions"),
                    window,
                    cx,
                    |_| self.render_frame_expression(),
                ))
                .child(self.inspection_group(
                    "debug-group-registers",
                    tr!("devices.debug.section_registers"),
                    window,
                    cx,
                    |cx| self.render_cpu_registers(width_rem, cx),
                ));
        }
        body.into_any_element()
    }

    #[inline(never)]
    fn inspection_group(
        &self,
        id: &'static str,
        title: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
        build: impl FnOnce(&mut Context<Self>) -> AnyElement,
    ) -> AnyElement {
        let expanded = !self.debug_panel.inspection.collapsed_groups.contains(id);
        let hover = cx.theme().accent;
        let header = h_flex()
            .id(id)
            .test_support()
            .w_full()
            .gap_1()
            .px_1()
            .py_1()
            .rounded_md()
            .bg(cx.theme().muted.opacity(0.55))
            .hover(move |s| s.bg(hover))
            .cursor_pointer()
            .on_click(cx.listener(move |wb, _, _, cx| {
                let groups = &mut wb.debug_panel.inspection.collapsed_groups;
                if !groups.remove(id) {
                    groups.insert(id);
                }
                cx.notify();
            }))
            .child(motion::animated_chevron(
                id,
                expanded,
                13.,
                cx.theme().muted_foreground,
                window,
                cx,
            ))
            .child(div().font_weight(FontWeight::MEDIUM).child(title.into()));
        let content = motion::collapsible_reveal(id, expanded, window, cx, |_, cx| build(cx));
        v_flex()
            .w_full()
            .flex_shrink_0()
            .gap_1()
            .child(header)
            .children(content)
            .into_any_element()
    }

    #[inline(never)]
    fn render_call_stack(&self, cx: &mut Context<Self>) -> AnyElement {
        let panel = &self.debug_panel;
        let state = &panel.inspection;
        let mut body = v_flex().w_full().text_xs().gap_0p5();
        let Some(frame) = state.frame else {
            let hint = if panel.task.is_some() {
                panel
                    .state
                    .map_or(tr!("devices.debug.waiting_for_session"), DebugState::label)
            } else {
                tr!("devices.debug.waiting_for_session")
            };
            return body
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(hint),
                )
                .into_any_element();
        };

        match state.overview.as_ref().map(|s| &s.frames) {
            None => body.child(tr!("devices.debug.loading_call_stack")),
            Some(Err(e)) => body.child(tr!(
                "devices.debug.unavailable_with_error",
                error = e.as_str()
            )),
            Some(Ok(frames)) if frames.is_empty() => body.child(tr!("devices.debug.no_frames")),
            Some(Ok(frames)) => {
                for f in frames {
                    let level = f.level;
                    let location = f
                        .source
                        .as_ref()
                        .map(|s| {
                            format!(
                                "{}:{}",
                                s.path.file_name().unwrap_or_default().to_string_lossy(),
                                s.line
                            )
                        })
                        .or_else(|| f.address.clone())
                        .unwrap_or_default();
                    let source = f.source.clone();
                    let function = f
                        .function
                        .as_deref()
                        .unwrap_or(tr!("devices.debug.unknown_function"));
                    let active = level == frame.level;
                    let hover = cx.theme().accent;
                    let button = h_flex()
                        .id(SharedString::from(format!("debug-frame-{level}")))
                        .test_support()
                        .w_full()
                        .px_1p5()
                        .py_1()
                        .gap_2()
                        .rounded_md()
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover))
                        .when(active, |row| row.bg(cx.theme().list_active))
                        .child(
                            div()
                                .text_color(cx.theme().muted_foreground)
                                .child(format!("#{level}")),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_family(cx.theme().mono_font_family.clone())
                                .child(function.to_owned()),
                        )
                        .child(
                            div()
                                .max_w(gpui_kit::relative(0.48))
                                .truncate()
                                .text_color(cx.theme().muted_foreground)
                                .child(location),
                        )
                        .when(active, |row| {
                            row.child(
                                Button::new("debug-frame-graph")
                                    .ghost()
                                    .with_size(px(ui::ICON_BTN_COMPACT))
                                    .icon(PinaraIcon::CodeGraph)
                                    .tooltip(tr!("code_graph.debug_show"))
                                    .on_click(cx.listener(|wb, _, window, cx| {
                                        cx.stop_propagation();
                                        wb.show_debug_graph(window, cx);
                                    })),
                            )
                        });
                    body = body.child(button.on_click(cx.listener(move |wb, _, window, cx| {
                        if wb
                            .debug_panel
                            .inspection
                            .frame
                            .is_some_and(|current| current.stop == frame.stop)
                        {
                            wb.debug_panel
                                .inspect_frame(FrameContext { level, ..frame });
                            wb.sync_graph_debug(cx);
                            wb.navigate_debug_source(source.clone(), window, cx);
                            cx.notify();
                        }
                    })));
                }
                if frames.len() == 64 {
                    body = body.child(tr!("devices.debug.max_frames_hint"));
                }
                body
            }
        }
        .into_any_element()
    }

    #[inline(never)]
    fn render_frame_locals(&self, frame: FrameContext, cx: &mut Context<Self>) -> AnyElement {
        let state = &self.debug_panel.inspection;
        let mut body = v_flex().w_full().text_xs().gap_0p5();
        match &state.locals {
            None => body.child(tr!("devices.debug.loading_locals")),
            Some(Err(e)) => body.child(tr!(
                "devices.debug.unavailable_with_error",
                error = e.as_str()
            )),
            Some(Ok(vars)) if vars.is_empty() => body.child(tr!("devices.debug.no_locals")),
            Some(Ok(vars)) => {
                for var in vars {
                    let kind = if var.argument {
                        tr!("devices.debug.arg_prefix")
                    } else {
                        ""
                    };
                    let name = &var.name;
                    let ty = var.type_name.as_deref().unwrap_or("");
                    if let Some(value) = &var.value {
                        let value = display_value(value);
                        body = body.child(
                            h_flex()
                                .w_full()
                                .flex_wrap()
                                .gap_1p5()
                                .px_1()
                                .py_0p5()
                                .child(
                                    div()
                                        .font_weight(FontWeight::MEDIUM)
                                        .child(format!("{kind}{name}")),
                                )
                                .child(
                                    div()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(ty.to_owned()),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .text_right()
                                        .font_family(cx.theme().mono_font_family.clone())
                                        .child(value.to_owned()),
                                ),
                        );
                    } else {
                        let name = name.clone();
                        body = body.child(
                            Button::new(SharedString::from(format!("debug-local-{name}")))
                                .small()
                                .label(tr!(
                                    "devices.debug.local_inspect_button",
                                    kind = kind,
                                    name = name.as_str(),
                                    ty = ty
                                ))
                                .on_click(cx.listener(move |wb, _, window, cx| {
                                    if wb.debug_panel.inspection.frame != Some(frame) {
                                        return;
                                    }
                                    if let Some(input) = &wb.debug_panel.inspection.input {
                                        input.update(cx, |i, cx| {
                                            i.set_value(name.clone(), window, cx)
                                        });
                                    }
                                    wb.debug_panel.evaluate(name.clone());
                                    cx.notify();
                                })),
                        );
                    }
                }
                body
            }
        }
        .into_any_element()
    }

    fn render_frame_expression(&self) -> AnyElement {
        let state = &self.debug_panel.inspection;
        let mut body = v_flex()
            .gap_1()
            .children(state.input.as_ref().map(|i| Input::new(i).small()));
        if !state.expression.is_empty() {
            let value = match &state.value {
                Some(Ok(v)) => display_value(v).to_owned(),
                Some(Err(e)) => tr!("devices.debug.unavailable_with_error", error = e.as_str()),
                None => tr!("devices.debug.loading_value").into(),
            };
            body = body.child(
                div()
                    .text_xs()
                    .child(format!("{} = {value}", state.expression)),
            );
        }

        body.into_any_element()
    }

    #[inline(never)]
    fn render_cpu_registers(&self, width_rem: f32, cx: &mut Context<Self>) -> AnyElement {
        let state = &self.debug_panel.inspection;
        let mut body = v_flex().w_full().text_xs();
        body = match state.overview.as_ref().map(|s| &s.registers) {
            None => body.child(tr!("devices.debug.loading_registers")),
            Some(Err(e)) => body.child(tr!(
                "devices.debug.unavailable_with_error",
                error = e.as_str()
            )),
            Some(Ok(regs)) => {
                // Reserve the sidebar padding and gutter. Special registers also have a caption.
                let available = width_rem - 1.5;
                let general_cols = ((available / 9.) as u16).clamp(1, 4);
                let special_cols = if available >= 31. { 2 } else { 1 };
                let theme = cx.theme();
                let mut general = Vec::new();
                let mut special = Vec::new();
                for (name, raw) in regs {
                    let caption = match name.as_str() {
                        "pc" | "r15" => Some(tr!("devices.debug.register_pc")),
                        "sp" | "r13" => Some(tr!("devices.debug.register_sp")),
                        "lr" | "r14" => Some(tr!("devices.debug.register_lr")),
                        "xpsr" => Some(tr!("devices.debug.register_xpsr")),
                        _ => None,
                    };
                    let cell = h_flex()
                        .id(SharedString::from(format!("debug-register-{name}")))
                        .test_support()
                        .min_w_0()
                        .flex_wrap()
                        .gap_x_2()
                        .px_1p5()
                        .py_0p5()
                        .child(
                            h_flex()
                                .min_w_0()
                                .font_family(theme.mono_font_family.clone())
                                .child(
                                    div()
                                        .w(rems(2.5))
                                        .flex_shrink_0()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(if caption.is_some() {
                                            theme.primary
                                        } else {
                                            theme.muted_foreground
                                        })
                                        .child(name.to_ascii_uppercase()),
                                )
                                .child(div().min_w_0().child(register_value(raw))),
                        );
                    if let Some(label) = caption {
                        special.push(
                            cell.rounded_sm()
                                .bg(theme.primary.opacity(0.06))
                                .child(div().text_color(theme.muted_foreground).child(label)),
                        );
                    } else {
                        let row = general.len() / usize::from(general_cols);
                        general.push(cell.when(row % 2 == 1, |s| s.bg(theme.muted.opacity(0.5))));
                    }
                }
                body.gap_1p5()
                    .when(!special.is_empty(), |body| {
                        body.child(
                            div()
                                .grid()
                                .grid_cols(special_cols)
                                .gap_1()
                                .children(special),
                        )
                    })
                    .when(!general.is_empty(), |body| {
                        body.child(
                            div()
                                .grid()
                                .grid_cols(general_cols)
                                .gap_x_1()
                                .children(general),
                        )
                    })
            }
        };
        body.into_any_element()
    }

    #[inline(never)]
    fn render_watch_block(&self, cx: &mut Context<Self>) -> AnyElement {
        let panel = &self.debug_panel;
        let state = &panel.inspection;
        let is_running_frozen = state.watch_stale || (panel.task.is_some() && !panel.halted());

        let mut input_row = h_flex().gap_1().items_center();
        if let Some(w_input) = &state.watch_input {
            let entity = w_input.clone();
            input_row = input_row
                .child(div().flex_1().min_w_0().child(Input::new(w_input).small()))
                .child(
                    Button::new("debug-watch-add")
                        .small()
                        .label(tr!("devices.debug.watch_add"))
                        .on_click(cx.listener(move |wb, _, window, cx| {
                            let raw = entity.read(cx).value().trim().to_owned();
                            if !raw.is_empty() {
                                entity.update(cx, |i, cx| i.set_value(String::new(), window, cx));
                                wb.add_watch_expression(raw, cx);
                            }
                        })),
                );
        }

        let mut block = v_flex()
            .gap_1p5()
            .when(
                is_running_frozen && !state.watch_entries.is_empty(),
                |block| {
                    block.child(
                        ui::Tag::secondary()
                            .xsmall()
                            .child(tr!("devices.debug.badge_frozen_running")),
                    )
                },
            )
            .child(input_row);

        if state.watch_entries.is_empty() {
            block = block.child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(tr!("devices.debug.watch_empty")),
            );
            return block.into_any_element();
        }

        let fg_normal = cx.theme().foreground;
        let fg_muted = cx.theme().muted_foreground;
        let fg_changed = cx.theme().warning;

        for (ix, entry) in state.watch_entries.iter().enumerate() {
            let root_key = WatchNodeKey::root(&entry.expression);
            let is_expanded = state.watch_expanded.contains_key(&root_key);

            let (val_str, type_label, num_children) = match &entry.last_result {
                Some(Ok(snap)) => (
                    snap.value
                        .as_deref()
                        .map(display_value)
                        .unwrap_or("{…}")
                        .to_owned(),
                    snap.type_name.clone().unwrap_or_default(),
                    snap.num_children,
                ),
                Some(Err(err)) => (
                    tr!("devices.debug.unavailable_with_error", error = err.as_str()),
                    String::new(),
                    0,
                ),
                None if panel.halted() && panel.task.is_some() => {
                    (tr!("devices.debug.loading_value").into(), String::new(), 0)
                }
                None => (
                    tr!("devices.debug.watch_waiting_stop").into(),
                    String::new(),
                    0,
                ),
            };

            let value_color = if is_running_frozen {
                fg_muted.opacity(0.60)
            } else if entry.changed {
                fg_changed
            } else {
                fg_normal
            };

            let mut row = h_flex().gap_1().items_center().flex_wrap();
            if num_children > 0 {
                let key_for_click = root_key.clone();
                row = row.child(
                    Button::new(SharedString::from(format!("debug-watch-expand-{ix}")))
                        .small()
                        .label(if is_expanded {
                            tr!("devices.debug.watch_collapse").to_owned()
                        } else {
                            tr!("devices.debug.watch_expand", count = num_children)
                        })
                        .disabled(!panel.halted() || state.frame.is_none())
                        .on_click(cx.listener(move |wb, _, _, cx| {
                            wb.toggle_watch_node_expansion(key_for_click.clone(), Vec::new(), cx);
                        })),
                );
            }
            row = row.child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if is_running_frozen {
                        fg_muted.opacity(0.65)
                    } else {
                        fg_normal
                    })
                    .child(if type_label.is_empty() {
                        entry.expression.clone()
                    } else {
                        format!("{} ({type_label})", entry.expression)
                    }),
            );
            row = row.child(
                div()
                    .text_xs()
                    .text_color(value_color)
                    .child(format!("= {val_str}")),
            );
            if entry.changed && !is_running_frozen {
                row = row.child(
                    ui::Tag::warning()
                        .xsmall()
                        .child(tr!("devices.debug.watch_changed_badge")),
                );
            }
            row = row.child(
                Button::new(SharedString::from(format!("debug-watch-remove-{ix}")))
                    .small()
                    .label(tr!("devices.debug.action_remove"))
                    .on_click(cx.listener(move |wb, _, _, cx| {
                        wb.remove_watch_expression(ix, cx);
                    })),
            );

            let mut item_box = v_flex().gap_1().child(row);
            if is_expanded {
                item_box = item_box.child(self.render_watch_children_tree(
                    &root_key,
                    &[],
                    1,
                    is_running_frozen,
                    cx,
                ));
            }
            block = block.child(item_box);
        }

        block.into_any_element()
    }

    #[inline(never)]
    fn render_watch_children_tree(
        &self,
        node_key: &WatchNodeKey,
        parent_segments: &[WatchChildSegment],
        depth: usize,
        is_running_frozen: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let state = &self.debug_panel.inspection;
        let halted = self.debug_panel.halted() && state.frame.is_some();
        let mut tree = v_flex()
            .pl(px(12.))
            .gap_1()
            .border_l_1()
            .border_color(cx.theme().border);

        let Some(node) = state.watch_expanded.get(node_key) else {
            return tree.into_any_element();
        };

        match &node.page {
            None => {
                tree = tree.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(tr!("devices.debug.loading_value")),
                );
            }
            Some(Err(err)) => {
                tree = tree.child(div().text_xs().text_color(cx.theme().danger).child(tr!(
                    "devices.debug.unavailable_with_error",
                    error = err.as_str()
                )));
            }
            Some(Ok(page)) => {
                let start = page.offset;
                let end = page.offset + page.children.len();
                let show_pager = page.offset > 0 || page.has_more;
                if show_pager {
                    let range_text = match page.total_children {
                        Some(total) => tr!(
                            "devices.debug.watch_page_range",
                            start = start,
                            end = end,
                            total = total
                        ),
                        None => tr!("devices.debug.watch_page_offset", start = start, end = end),
                    };
                    let dom = node_key.dom_id();
                    let prev_key = node_key.clone();
                    let next_key = node_key.clone();
                    tree = tree.child(
                        h_flex()
                            .gap_1()
                            .items_center()
                            .child(
                                Button::new(SharedString::from(format!("debug-watch-prev-{dom}")))
                                    .small()
                                    .label(tr!("devices.debug.action_prev_page"))
                                    .disabled(!halted || page.offset == 0)
                                    .on_click(cx.listener(move |wb, _, _, cx| {
                                        wb.paginate_watch_node(prev_key.clone(), -1, cx);
                                    })),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(range_text),
                            )
                            .child(
                                Button::new(SharedString::from(format!("debug-watch-next-{dom}")))
                                    .small()
                                    .label(tr!("devices.debug.action_next_page"))
                                    .disabled(!halted || !page.has_more)
                                    .on_click(cx.listener(move |wb, _, _, cx| {
                                        wb.paginate_watch_node(next_key.clone(), 1, cx);
                                    })),
                            ),
                    );
                }

                let fg = if is_running_frozen {
                    cx.theme().muted_foreground.opacity(0.60)
                } else {
                    cx.theme().foreground
                };
                for child in &page.children {
                    let child_key = node_key.child(&child.exp);
                    let child_expanded = state.watch_expanded.contains_key(&child_key);
                    let val_display = child.value.as_deref().map(display_value).unwrap_or("{…}");
                    let ty = child.type_name.as_deref().unwrap_or("");
                    let mut row = h_flex().gap_1().items_center().flex_wrap();
                    if child.num_children > 0 && depth < 4 {
                        let mut next_segs = parent_segments.to_vec();
                        next_segs.push(WatchChildSegment {
                            index: child.index,
                            exp: child.exp.clone(),
                        });
                        let dom = child_key.dom_id();
                        let click_key = child_key.clone();
                        let click_segs = next_segs.clone();
                        row = row.child(
                            Button::new(SharedString::from(format!("debug-watch-child-exp-{dom}")))
                                .small()
                                .label(if child_expanded {
                                    tr!("devices.debug.watch_collapse").to_owned()
                                } else {
                                    tr!("devices.debug.watch_expand", count = child.num_children)
                                })
                                .disabled(!halted)
                                .on_click(cx.listener(move |wb, _, _, cx| {
                                    wb.toggle_watch_node_expansion(
                                        click_key.clone(),
                                        click_segs.clone(),
                                        cx,
                                    );
                                })),
                        );
                    }
                    row = row.child(div().text_xs().text_color(fg).child(if ty.is_empty() {
                        format!("[{}] = {val_display}", child.exp)
                    } else {
                        format!("[{}] ({ty}) = {val_display}", child.exp)
                    }));
                    tree = tree.child(row);
                    if child_expanded && depth < 4 {
                        let mut next_segs = parent_segments.to_vec();
                        next_segs.push(WatchChildSegment {
                            index: child.index,
                            exp: child.exp.clone(),
                        });
                        tree = tree.child(self.render_watch_children_tree(
                            &child_key,
                            &next_segs,
                            depth + 1,
                            is_running_frozen,
                            cx,
                        ));
                    }
                }
            }
        }

        tree.into_any_element()
    }

    #[inline(never)]
    fn render_memory_section(&self, cx: &mut Context<Self>) -> AnyElement {
        let panel = &self.debug_panel;
        let state = &panel.inspection;
        let mem = &state.memory;
        let halted = panel.halted() && state.frame.is_some();
        let is_frozen = mem.stale || (panel.task.is_some() && !panel.halted());

        let mut header = h_flex().items_center().justify_between().gap_1().child(
            div()
                .font_weight(FontWeight::MEDIUM)
                .child(tr!("devices.debug.section_memory")),
        );
        if is_frozen && !mem.pages.is_empty() {
            header = header.child(
                ui::Tag::secondary()
                    .xsmall()
                    .child(tr!("devices.debug.badge_frozen_running")),
            );
        }

        let mut addr_row = h_flex().gap_1().items_center();
        if let Some(m_in) = &state.memory_input {
            let entity = m_in.clone();
            addr_row = addr_row
                .child(div().flex_1().min_w_0().child(Input::new(m_in).small()))
                .child(
                    Button::new("debug-memory-go")
                        .primary()
                        .small()
                        .label(tr!("devices.debug.memory_action_go"))
                        .disabled(!halted)
                        .on_click(cx.listener(move |wb, _, _, cx| {
                            let expr = entity.read(cx).value().trim().to_owned();
                            wb.inspect_memory_at(expr, 0, cx);
                        })),
                );
        }

        let mut mode_row = h_flex().gap_1().flex_wrap();
        for (id, mode, label) in [
            (
                "debug-mem-mode-hex",
                MemoryViewMode::Hex16,
                tr!("devices.debug.memory_view_hex"),
            ),
            (
                "debug-mem-mode-word",
                MemoryViewMode::Word32,
                tr!("devices.debug.memory_view_word"),
            ),
            (
                "debug-mem-mode-ascii",
                MemoryViewMode::Ascii,
                tr!("devices.debug.memory_view_ascii"),
            ),
        ] {
            let mut btn = Button::new(id).small().label(label);
            if mem.view_mode == mode {
                btn = btn.primary();
            }
            mode_row = mode_row.child(btn.on_click(cx.listener(move |wb, _, _, cx| {
                wb.set_memory_view_mode(mode, cx);
            })));
        }
        for size in [256usize, 512, 1024] {
            let mut btn = Button::new(SharedString::from(format!("debug-mem-size-{size}")))
                .small()
                .label(format!("{size}B"));
            if mem.page_size == size {
                btn = btn.primary();
            }
            mode_row = mode_row.child(btn.on_click(cx.listener(move |wb, _, _, cx| {
                wb.set_memory_page_size(size, cx);
            })));
        }

        let nav_row = h_flex()
            .gap_1()
            .flex_wrap()
            .child(
                Button::new("debug-mem-prev")
                    .small()
                    .label(tr!("devices.debug.action_prev_page"))
                    .disabled(!halted)
                    .on_click(cx.listener(|wb, _, _, cx| wb.step_memory_page(-1, cx))),
            )
            .child(
                Button::new("debug-mem-next")
                    .small()
                    .label(tr!("devices.debug.action_next_page"))
                    .disabled(!halted)
                    .on_click(cx.listener(|wb, _, _, cx| wb.step_memory_page(1, cx))),
            )
            .child(
                Button::new("debug-mem-append")
                    .small()
                    .label(tr!("devices.debug.memory_action_append_page"))
                    .disabled(!halted || mem.pages.is_empty())
                    .on_click(cx.listener(|wb, _, _, cx| wb.append_next_memory_page(cx))),
            );

        let mut body = v_flex()
            .gap_1p5()
            .child(header)
            .child(addr_row)
            .child(mode_row)
            .child(nav_row);

        if mem.loading && mem.pages.is_empty() {
            return body
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(tr!("devices.debug.memory_loading")),
                )
                .into_any_element();
        }

        if mem.pages.is_empty() {
            return body
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(tr!("devices.debug.memory_idle_hint")),
                )
                .into_any_element();
        }

        let mut first_base = None;
        let mut min_addr = u64::MAX;
        let mut max_addr = 0u64;
        let mut unreadable = Vec::new();
        let mut rows_view = v_flex()
            .p_1p5()
            .gap_0p5()
            .rounded(px(6.))
            .border_1()
            .border_color(cx.theme().border)
            .font_family(cx.theme().mono_font_family.clone());

        let fg_row = if is_frozen {
            cx.theme().muted_foreground.opacity(0.60)
        } else {
            cx.theme().foreground
        };
        let fg_unreadable = if is_frozen {
            cx.theme().muted_foreground.opacity(0.60)
        } else {
            cx.theme().danger
        };

        for page_res in mem.pages.values() {
            match page_res {
                Err(err) => {
                    rows_view = rows_view.child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().danger)
                            .child(err.clone()),
                    );
                }
                Ok(page) => {
                    first_base.get_or_insert(page.resolved_base_address);
                    min_addr = min_addr.min(page.page_address);
                    max_addr = max_addr.max(page.page_address.saturating_add(page.length as u64));
                    for &(s, e) in &page.unreadable_ranges {
                        unreadable.push(format!("0x{s:08X}..0x{e:08X}"));
                    }
                    for r in page.format_rows(mem.view_mode) {
                        rows_view = rows_view.child(
                            div()
                                .text_size(px(11.))
                                .text_color(if r.has_unreadable {
                                    fg_unreadable
                                } else {
                                    fg_row
                                })
                                .child(format!(
                                    "{:08X} | {} | {}",
                                    r.address, r.data_column, r.ascii_column
                                )),
                        );
                    }
                }
            }
        }

        if let Some(base) = first_base {
            body = body.child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(tr!(
                        "devices.debug.memory_resolved_range",
                        base = base,
                        start = min_addr,
                        end = max_addr
                    )),
            );
        }
        if !unreadable.is_empty() {
            body = body.child(div().text_xs().text_color(cx.theme().warning).child(tr!(
                "devices.debug.memory_unreadable_banner",
                ranges = unreadable.join(", ")
            )));
        }

        body.child(rows_view).into_any_element()
    }

    #[inline(never)]
    fn render_svd_section(&self, cx: &mut Context<Self>) -> AnyElement {
        let panel = &self.debug_panel;
        let state = &panel.inspection;
        let svd = &state.svd;
        let is_frozen = svd.values_stale || (panel.task.is_some() && !panel.halted());

        let mut header = h_flex().items_center().justify_between().gap_1().child(
            div()
                .font_weight(FontWeight::MEDIUM)
                .child(tr!("devices.debug.section_svd")),
        );
        if is_frozen && !svd.register_values.is_empty() {
            header = header.child(
                ui::Tag::secondary()
                    .xsmall()
                    .child(tr!("devices.debug.badge_frozen_running")),
            );
        }

        let mut actions = h_flex()
            .gap_1()
            .flex_wrap()
            .child(
                Button::new("debug-svd-browse")
                    .small()
                    .label(tr!("devices.debug.svd_action_browse"))
                    .on_click(cx.listener(|wb, _, window, cx| {
                        wb.browse_local_svd_file(window, cx);
                    })),
            )
            .child(
                Button::new("debug-svd-discover")
                    .small()
                    .label(tr!("devices.debug.svd_action_discover"))
                    .disabled(svd.discovering)
                    .on_click(cx.listener(|wb, _, window, cx| {
                        wb.discover_workspace_svd_candidates(window, cx);
                    })),
            );
        if svd.loaded_asset.is_some() {
            actions = actions.child(
                Button::new("debug-svd-clear")
                    .small()
                    .label(tr!("devices.debug.svd_action_clear"))
                    .on_click(cx.listener(|wb, _, window, cx| {
                        wb.clear_selected_svd(window, cx);
                    })),
            );
        }

        let mut body = v_flex().gap_1p5().child(header).child(actions);

        if let Some(asset) = &svd.loaded_asset {
            body = body.child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .flex_wrap()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .child(asset.display_title()),
                    )
                    .child(ui::Tag::info().xsmall().child(asset.origin.label()))
                    .when_some(asset.pack_id.as_ref(), |row, pack| {
                        row.child(ui::Tag::secondary().xsmall().child(pack.clone()))
                    }),
            );
        }

        if svd.loading {
            return body
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(tr!("devices.debug.svd_loading")),
                )
                .into_any_element();
        }
        if svd.discovering {
            body = body.child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(tr!("devices.debug.svd_discovering")),
            );
        }

        let Some(catalog) = &svd.catalog else {
            body = body.child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(tr!("devices.debug.svd_empty_hint")),
            );
            if !svd.candidates.is_empty() {
                body = body.child(
                    div()
                        .mt_1()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .child(tr!("devices.debug.svd_candidates_header")),
                );
                for (ix, cand) in svd.candidates.iter().take(12).enumerate() {
                    let asset = cand.clone();
                    body = body.child(
                        Button::new(SharedString::from(format!("debug-svd-cand-{ix}")))
                            .small()
                            .label(format!(
                                "{} · {}",
                                cand.display_title(),
                                cand.origin.label()
                            ))
                            .on_click(cx.listener(move |wb, _, window, cx| {
                                wb.load_svd_asset(asset.clone(), true, window, cx);
                            })),
                    );
                }
            }
            return body.into_any_element();
        };

        if let Some(f_in) = &state.svd_filter_input {
            body = body.child(Input::new(f_in).small());
        }
        body = body.child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(tr!("devices.debug.svd_safety_note")),
        );

        let matching = catalog.filter_peripherals(&svd.filter_query);
        if matching.is_empty() {
            return body
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(tr!("devices.debug.svd_no_matching_peripherals")),
                )
                .into_any_element();
        }

        for summary in matching {
            let p_name = summary.name.clone();
            let expanded = svd.expanded_peripherals.contains(&p_name);
            let mut btn = Button::new(SharedString::from(format!("debug-svd-periph-{p_name}")))
                .small()
                .label(format!(
                    "{} {} @ 0x{:08X}",
                    if expanded { "▾" } else { "▸" },
                    summary.name,
                    summary.base_address
                ));
            if expanded {
                btn = btn.primary();
            }
            let click_name = p_name.clone();
            body = body.child(btn.on_click(cx.listener(move |wb, _, _, cx| {
                wb.toggle_svd_peripheral(click_name.clone(), cx);
            })));

            if expanded {
                body = body.child(self.render_svd_expanded_peripheral(&p_name, is_frozen, cx));
            }
        }

        body.into_any_element()
    }

    #[inline(never)]
    fn render_svd_expanded_peripheral(
        &self,
        peripheral_name: &str,
        is_frozen: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let panel = &self.debug_panel;
        let svd = &panel.inspection.svd;
        let halted = panel.halted() && panel.inspection.frame.is_some();
        let mut box_el = v_flex()
            .pl(px(10.))
            .py_1()
            .gap_1()
            .border_l_1()
            .border_color(cx.theme().border);

        let Some(cached) = svd.cached_peripherals.get(peripheral_name) else {
            return box_el.into_any_element();
        };
        let periph = match cached {
            Ok(p) => p,
            Err(err) => {
                return box_el
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().danger)
                            .child(err.clone()),
                    )
                    .into_any_element();
            }
        };

        let reg_vals = svd.register_values.get(peripheral_name);
        let fg_val = if is_frozen {
            cx.theme().muted_foreground.opacity(0.60)
        } else {
            cx.theme().foreground
        };

        for reg in periph.filter_registers(&svd.filter_query) {
            let safety = reg.read_safety();
            let val_opt = reg_vals.and_then(|m| m.get(&reg.name));
            let val_text = match val_opt {
                Some(Ok(v)) => match reg.byte_width() {
                    1 => format!("0x{v:02X}"),
                    2 => format!("0x{v:04X}"),
                    4 => format!("0x{v:08X}"),
                    _ => format!("0x{v:016X}"),
                },
                Some(Err(e)) => tr!("devices.debug.unavailable_with_error", error = e.as_str()),
                None => tr!("devices.debug.svd_not_read_yet").to_owned(),
            };

            let fields_open = svd
                .expanded_registers
                .contains(&(peripheral_name.to_owned(), reg.name.clone()));

            let mut top_row = h_flex().gap_1().items_center().flex_wrap();
            let p_for_toggle = peripheral_name.to_owned();
            let r_for_toggle = reg.name.clone();
            top_row = top_row.child(
                Button::new(SharedString::from(format!(
                    "debug-svd-reg-{peripheral_name}-{}",
                    reg.name
                )))
                .small()
                .label(format!(
                    "{} {} (+0x{:02X}) = {val_text}",
                    if reg.fields.is_empty() {
                        "·"
                    } else if fields_open {
                        "▾"
                    } else {
                        "▸"
                    },
                    reg.name,
                    reg.address_offset
                ))
                .on_click(cx.listener(move |wb, _, _, cx| {
                    wb.toggle_svd_register_fields(p_for_toggle.clone(), r_for_toggle.clone(), cx);
                })),
            );

            top_row = top_row.child(
                ui::Tag::secondary()
                    .xsmall()
                    .child(reg.access.short_label()),
            );

            match safety {
                SvdReadSafety::SafeAutoRead => {}
                SvdReadSafety::SideEffectGuarded(_) | SvdReadSafety::HeuristicSideEffectGuarded => {
                    top_row =
                        top_row.child(ui::Tag::warning().xsmall().child(safety.badge_label()));
                }
                SvdReadSafety::WriteOnlyGuarded => {
                    top_row =
                        top_row.child(ui::Tag::secondary().xsmall().child(safety.badge_label()));
                }
            }

            if safety != SvdReadSafety::SafeAutoRead || val_opt.is_none() {
                let p_for_read = peripheral_name.to_owned();
                let r_for_read = reg.name.clone();
                top_row = top_row.child(
                    Button::new(SharedString::from(format!(
                        "debug-svd-read-{peripheral_name}-{}",
                        reg.name
                    )))
                    .small()
                    .label(tr!("devices.debug.svd_action_explicit_read"))
                    .disabled(!halted)
                    .on_click(cx.listener(move |wb, _, _, cx| {
                        wb.read_svd_register_explicit(p_for_read.clone(), r_for_read.clone(), cx);
                    })),
                );
            }

            box_el = box_el.child(top_row);

            if fields_open && !reg.fields.is_empty() {
                let mut f_list = v_flex()
                    .pl(px(12.))
                    .gap_0p5()
                    .border_l_1()
                    .border_color(cx.theme().border);
                if let Some(rst) = reg.reset_value {
                    f_list = f_list.child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(tr!("devices.debug.svd_reset_label", val = rst)),
                    );
                }
                let live_u64 = val_opt.and_then(|r| r.as_ref().ok()).copied();
                for field in &reg.fields {
                    let line = if let Some(reg_word) = live_u64 {
                        let raw_f = field.extract(reg_word);
                        if let Some(ev) = field.decode_enum(reg_word) {
                            format!(
                                "{} {} = 0x{:X} ({} · {})",
                                field.bit_range_label(),
                                field.name,
                                raw_f,
                                ev.name,
                                ev.description
                            )
                        } else {
                            format!(
                                "{} {} = 0x{:X} ({})",
                                field.bit_range_label(),
                                field.name,
                                raw_f,
                                field.description
                            )
                        }
                    } else {
                        format!(
                            "{} {} — {}",
                            field.bit_range_label(),
                            field.name,
                            field.description
                        )
                    };
                    f_list = f_list.child(div().text_xs().text_color(fg_val).child(line));
                }
                box_el = box_el.child(f_list);
            }
        }

        box_el.into_any_element()
    }

    #[inline(never)]
    fn render_fault_section(&self, cx: &mut Context<Self>) -> AnyElement {
        let panel = &self.debug_panel;
        let fault = &panel.inspection.fault;
        let halted = panel.halted() && panel.inspection.frame.is_some();
        let is_frozen = fault.stale || (panel.task.is_some() && !panel.halted());

        let mut header = h_flex()
            .items_center()
            .justify_between()
            .gap_1()
            .child(
                div()
                    .font_weight(FontWeight::MEDIUM)
                    .child(tr!("devices.debug.section_fault")),
            )
            .child(
                Button::new("debug-fault-analyze")
                    .primary()
                    .small()
                    .label(tr!("devices.debug.fault_action_analyze"))
                    .disabled(!halted || fault.loading)
                    .on_click(cx.listener(|wb, _, _, cx| {
                        wb.trigger_fault_inspection(cx);
                    })),
            );
        if is_frozen && fault.snapshot.is_some() {
            header = header.child(
                ui::Tag::secondary()
                    .xsmall()
                    .child(tr!("devices.debug.badge_frozen_running")),
            );
        }

        let mut body = v_flex().gap_1p5().child(header);

        if fault.loading {
            return body
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(tr!("devices.debug.fault_loading")),
                )
                .into_any_element();
        }

        let Some(snap_res) = &fault.snapshot else {
            return body
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(tr!("devices.debug.fault_idle_hint")),
                )
                .into_any_element();
        };

        let snap = match snap_res {
            Ok(s) => s,
            Err(err) => {
                return body
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().danger)
                            .child(err.clone()),
                    )
                    .into_any_element();
            }
        };

        let rep = &snap.report;
        if let Some(exc) = rep.exception {
            body = body.child(ui::Tag::danger().small().child(exc.label()));
        }

        // Precision classification
        let prec_tag = match rep.pc_precision {
            FaultPcPrecision::ExactFaultingInstruction => {
                ui::Tag::success().xsmall().child(rep.pc_precision.label())
            }
            FaultPcPrecision::ApproximateAsynchronous => {
                ui::Tag::warning().xsmall().child(rep.pc_precision.label())
            }
            FaultPcPrecision::UnknownOrStackingFailure => {
                ui::Tag::danger().xsmall().child(rep.pc_precision.label())
            }
        };
        body = body.child(prec_tag);

        if let Some(warn) = &rep.stack_integrity_warning {
            body = body.child(
                div()
                    .text_xs()
                    .text_color(cx.theme().warning)
                    .child(warn.clone()),
            );
        }

        // Raw SCB registers card
        let mut scb = v_flex()
            .p_1p5()
            .gap_0p5()
            .rounded(px(6.))
            .border_1()
            .border_color(cx.theme().border)
            .font_family(cx.theme().mono_font_family.clone());
        for (label, val) in [
            ("CFSR ", rep.cfsr),
            ("HFSR ", rep.hfsr),
            ("ICSR ", rep.icsr),
            ("SHCSR", rep.shcsr),
        ] {
            if let Some(v) = val {
                scb = scb.child(div().text_xs().child(format!("{label} = 0x{v:08X}")));
            }
        }
        if let Some(bfar) = rep.raw_bfar {
            let valid_tag = if rep.valid_bfar.is_some() {
                tr!("devices.debug.fault_addr_valid")
            } else {
                tr!("devices.debug.fault_addr_invalid")
            };
            scb = scb.child(
                div()
                    .text_xs()
                    .child(format!("BFAR  = 0x{bfar:08X} ({valid_tag})")),
            );
        }
        if let Some(mmfar) = rep.raw_mmfar {
            let valid_tag = if rep.valid_mmfar.is_some() {
                tr!("devices.debug.fault_addr_valid")
            } else {
                tr!("devices.debug.fault_addr_invalid")
            };
            scb = scb.child(
                div()
                    .text_xs()
                    .child(format!("MMFAR = 0x{mmfar:08X} ({valid_tag})")),
            );
        }
        body = body.child(scb);

        // Decoded fault cause explanations
        if rep.causes.is_empty() {
            body = body.child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(tr!("devices.debug.fault_no_active_flags")),
            );
        } else {
            for cause in &rep.causes {
                body = body.child(
                    v_flex()
                        .p_1p5()
                        .gap_0p5()
                        .rounded(px(6.))
                        .border_1()
                        .border_color(cx.theme().border)
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(cx.theme().danger)
                                .child(cause.summary()),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(cause.detail()),
                        ),
                );
            }
        }

        // Stacked frame + resolved PC & LR source navigation
        match &rep.stacked_frame {
            Err(err) => {
                body = body.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().warning)
                        .child(err.clone()),
                );
            }
            Ok(frame) => {
                let stack_card = v_flex()
                    .p_1p5()
                    .gap_0p5()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(cx.theme().border)
                    .child(div().text_xs().font_weight(FontWeight::MEDIUM).child(tr!(
                        "devices.debug.fault_stacked_frame_header",
                        stack = frame.stack_kind.label(),
                        sp = frame.frame_sp
                    )))
                    .child(div().text_xs().child(format!(
                        "PC=0x{:08X}  LR=0x{:08X}  xPSR=0x{:08X}",
                        frame.pc, frame.lr, frame.xpsr
                    )))
                    .child(div().text_xs().child(format!(
                        "R0=0x{:08X}  R1=0x{:08X}  R2=0x{:08X}  R3=0x{:08X}  R12=0x{:08X}",
                        frame.r0, frame.r1, frame.r2, frame.r3, frame.r12
                    )));
                body = body.child(stack_card);

                if let Some(pc_loc) = &snap.pc_location {
                    body = body.child(self.render_fault_location_card(
                        tr!("devices.debug.fault_pc_location_header"),
                        "debug-fault-jump-pc",
                        tr!("devices.debug.fault_action_jump_pc"),
                        pc_loc,
                        cx,
                    ));
                }
                if let Some(lr_loc) = &snap.lr_location {
                    body = body.child(self.render_fault_location_card(
                        tr!("devices.debug.fault_lr_location_header"),
                        "debug-fault-jump-lr",
                        tr!("devices.debug.fault_action_jump_lr"),
                        lr_loc,
                        cx,
                    ));
                }
            }
        }

        body.into_any_element()
    }

    #[inline(never)]
    fn render_fault_location_card(
        &self,
        heading: &'static str,
        btn_id: &'static str,
        btn_label: &'static str,
        loc: &FaultSourceResolution,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut card = v_flex()
            .p_1p5()
            .gap_1()
            .rounded(px(6.))
            .border_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .child(format!(
                        "{heading} · 0x{:08X} {}",
                        loc.address,
                        loc.function.as_deref().unwrap_or("")
                    )),
            );
        if let Some(inst) = &loc.instruction {
            card = card.child(
                div()
                    .text_xs()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_color(cx.theme().muted_foreground)
                    .child(inst.clone()),
            );
        }
        if let Some(src) = &loc.source {
            let jump_src = src.clone();
            card = card
                .child(
                    div()
                        .text_xs()
                        .child(format!("{}:{}", src.path.display(), src.line)),
                )
                .child(
                    Button::new(btn_id)
                        .small()
                        .label(btn_label)
                        .on_click(cx.listener(move |wb, _, window, cx| {
                            wb.navigate_debug_source(Some(jump_src.clone()), window, cx);
                            cx.notify();
                        })),
                );
        }
        card.into_any_element()
    }

    #[inline(never)]
    fn render_live_and_rtt_section(&self, cx: &mut Context<Self>) -> AnyElement {
        let panel = &self.debug_panel;
        let state = &panel.inspection;
        let live = &state.live_watch;
        let rtt = &state.rtt;
        let session_active = panel.task.is_some();

        // --- Live Watch Card ---
        let mut live_header = h_flex()
            .items_center()
            .justify_between()
            .gap_1()
            .child(
                div()
                    .font_weight(FontWeight::MEDIUM)
                    .child(tr!("devices.debug.section_live_watch")),
            )
            .child(
                Button::new("debug-live-toggle")
                    .small()
                    .when(live.enabled, |b| b.primary())
                    .label(if live.enabled {
                        tr!("devices.debug.live_watch_pause")
                    } else {
                        tr!("devices.debug.live_watch_start")
                    })
                    .on_click(cx.listener(|wb, _, _, cx| {
                        wb.toggle_live_watch_sampling(cx);
                    })),
            );
        if session_active && live.enabled && live.last_timestamp_ms.is_some() {
            live_header = live_header.child(if live.target_running {
                ui::Tag::success()
                    .xsmall()
                    .child(tr!("devices.debug.live_watch_running_tag"))
            } else {
                ui::Tag::info()
                    .xsmall()
                    .child(tr!("devices.debug.live_watch_halted_tag"))
            });
        }

        let mut rate_row = h_flex().gap_1().flex_wrap();
        for ms in [100u64, 250, 500, 1000] {
            let mut btn = Button::new(SharedString::from(format!("debug-live-rate-{ms}")))
                .small()
                .label(format!("{ms}ms"));
            if live.interval_ms == ms {
                btn = btn.primary();
            }
            rate_row = rate_row.child(btn.on_click(cx.listener(move |wb, _, _, cx| {
                wb.set_live_watch_interval_ms(ms, cx);
            })));
        }

        let mut add_live_row = h_flex().gap_1().items_center();
        if let Some(lw_in) = &state.live_watch_input {
            let entity = lw_in.clone();
            add_live_row = add_live_row
                .child(div().flex_1().min_w_0().child(Input::new(lw_in).small()))
                .child(
                    Button::new("debug-live-add")
                        .small()
                        .label(tr!("devices.debug.watch_add"))
                        .on_click(cx.listener(move |wb, _, window, cx| {
                            let raw = entity.read(cx).value().trim().to_owned();
                            if !raw.is_empty() {
                                entity.update(cx, |i, cx| i.set_value(String::new(), window, cx));
                                wb.add_live_watch_expression(raw, cx);
                            }
                        })),
                );
        }

        let mut live_card = v_flex()
            .p_2()
            .gap_1p5()
            .rounded(px(8.))
            .border_1()
            .border_color(cx.theme().border)
            .child(live_header)
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(tr!("devices.debug.live_watch_hint")),
            )
            .child(rate_row)
            .child(add_live_row);

        for (ix, item) in live.entries.iter().enumerate() {
            let addr_note = item
                .address
                .map(|a| format!("@0x{a:08X}"))
                .unwrap_or_default();
            let val_text = match &item.last_value {
                Some(Ok(v)) => v.clone(),
                Some(Err(e)) => e.clone(),
                None => tr!("devices.debug.loading_value").to_owned(),
            };
            let mut row = h_flex()
                .gap_1()
                .items_center()
                .flex_wrap()
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .child(format!("{} {addr_note}", item.expression)),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(if item.changed {
                            cx.theme().warning
                        } else {
                            cx.theme().foreground
                        })
                        .child(format!("= {val_text}")),
                );
            if item.changed {
                row = row.child(
                    ui::Tag::warning()
                        .xsmall()
                        .child(tr!("devices.debug.watch_changed_badge")),
                );
            }
            row = row.child(
                Button::new(SharedString::from(format!("debug-live-remove-{ix}")))
                    .small()
                    .label(tr!("devices.debug.action_remove"))
                    .on_click(cx.listener(move |wb, _, _, cx| {
                        wb.remove_live_watch_expression(ix, cx);
                    })),
            );
            live_card = live_card.child(row);
        }

        // --- SEGGER RTT Card ---
        let rtt_running = matches!(rtt.status, RttStatus::Running { .. } | RttStatus::Starting);
        let rtt_header = h_flex()
            .items_center()
            .justify_between()
            .gap_1()
            .child(
                div()
                    .font_weight(FontWeight::MEDIUM)
                    .child(tr!("devices.debug.section_rtt")),
            )
            .child(
                Button::new("debug-rtt-toggle")
                    .small()
                    .when(rtt_running, |b| b.danger())
                    .when(!rtt_running, |b| b.primary())
                    .label(if rtt_running {
                        tr!("devices.debug.rtt_action_stop")
                    } else {
                        tr!("devices.debug.rtt_action_start")
                    })
                    .disabled(!session_active)
                    .on_click(cx.listener(|wb, _, _, cx| {
                        wb.toggle_debug_rtt(cx);
                    })),
            );

        let sym_note = match &rtt.elf_segger_rtt_symbol {
            Some(sym) => tr!(
                "devices.debug.rtt_auto_symbol_found",
                addr = sym.address,
                size = sym.size
            ),
            None => tr!("devices.debug.rtt_auto_symbol_absent").to_owned(),
        };

        let status_line = match &rtt.status {
            RttStatus::Stopped => tr!("devices.debug.rtt_status_stopped").to_owned(),
            RttStatus::Starting => tr!("devices.debug.rtt_status_starting").to_owned(),
            RttStatus::Running {
                address,
                channel,
                tcp_port,
                ..
            } => tr!(
                "devices.debug.rtt_status_running",
                channel = channel,
                addr = address,
                port = tcp_port
            ),
            RttStatus::Failed(err) => err.clone(),
        };

        let mut rtt_cfg_row = h_flex().gap_1().flex_wrap();
        for (label, kb) in [("4K", 0x1000u32), ("20K", 0x5000), ("64K", 0x1_0000)] {
            let mut btn = Button::new(SharedString::from(format!("debug-rtt-size-{kb}")))
                .small()
                .label(label);
            if rtt.config.search_size_bytes == kb {
                btn = btn.primary();
            }
            rtt_cfg_row = rtt_cfg_row.child(btn.on_click(cx.listener(move |wb, _, _, cx| {
                wb.debug_panel.inspection.edited.rtt = true;
                wb.debug_panel.inspection.rtt.config.search_size_bytes = kb;
                wb.persist_debug_inspection_state();
                cx.notify();
            })));
        }
        for ch in [0u32, 1] {
            let mut btn = Button::new(SharedString::from(format!("debug-rtt-ch-{ch}")))
                .small()
                .label(format!("Ch{ch}"));
            if rtt.config.channel == ch {
                btn = btn.primary();
            }
            rtt_cfg_row = rtt_cfg_row.child(btn.on_click(cx.listener(move |wb, _, _, cx| {
                wb.debug_panel.inspection.edited.rtt = true;
                wb.debug_panel.inspection.rtt.config.channel = ch;
                wb.persist_debug_inspection_state();
                cx.notify();
            })));
        }
        rtt_cfg_row = rtt_cfg_row
            .child(
                Button::new("debug-rtt-follow")
                    .small()
                    .when(rtt.follow_scroll, |b| b.primary())
                    .label(tr!("devices.debug.rtt_action_follow"))
                    .on_click(cx.listener(|wb, _, _, cx| {
                        wb.debug_panel.inspection.rtt.follow_scroll =
                            !wb.debug_panel.inspection.rtt.follow_scroll;
                        cx.notify();
                    })),
            )
            .child(
                Button::new("debug-rtt-format")
                    .small()
                    .label(if rtt.hex_mode {
                        "HEX"
                    } else {
                        tr!("devices.debug.rtt_text")
                    })
                    .on_click(cx.listener(|wb, _, _, cx| {
                        wb.debug_panel.inspection.rtt.hex_mode =
                            !wb.debug_panel.inspection.rtt.hex_mode;
                        cx.notify();
                    })),
            )
            .child(
                Button::new("debug-rtt-clear")
                    .small()
                    .label(tr!("devices.debug.rtt_action_clear"))
                    .on_click(cx.listener(|wb, _, _, cx| {
                        wb.clear_debug_rtt_output(cx);
                    })),
            );

        let mut rtt_log_box = v_flex()
            .id("debug-rtt-log-scroll")
            .max_h(px(120.))
            .overflow_y_scrollbar()
            .p_1p5()
            .gap_0p5()
            .rounded(px(6.))
            .border_1()
            .border_color(cx.theme().border)
            .font_family(cx.theme().mono_font_family.clone());

        if rtt.hex_mode {
            if rtt.raw_tail.is_empty() {
                rtt_log_box = rtt_log_box.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(tr!("devices.debug.rtt_empty_output")),
                );
            } else {
                let slices: Vec<&[u8]> = if rtt.follow_scroll {
                    rtt.raw_tail
                        .chunks(16)
                        .rev()
                        .take(48)
                        .collect::<Vec<_>>()
                        .into_iter()
                        .rev()
                        .collect()
                } else {
                    rtt.raw_tail.chunks(16).take(48).collect()
                };
                for chunk in slices {
                    let hex: Vec<String> = chunk.iter().map(|b| format!("{b:02X}")).collect();
                    rtt_log_box = rtt_log_box.child(div().text_size(px(11.)).child(hex.join(" ")));
                }
            }
        } else {
            let entries = rtt.log_buffer.entries();
            if entries.is_empty() {
                rtt_log_box = rtt_log_box.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(tr!("devices.debug.rtt_empty_output")),
                );
            } else {
                let skip = if rtt.follow_scroll {
                    entries.len().saturating_sub(80)
                } else {
                    0
                };
                for line in entries.iter().skip(skip).take(80) {
                    rtt_log_box = rtt_log_box.child(div().text_xs().child(line.text.clone()));
                }
            }
        }

        let mut rtt_send_row = h_flex().gap_1().items_center();
        if let Some(s_in) = &state.rtt_send_input {
            rtt_send_row = rtt_send_row
                .child(div().flex_1().min_w_0().child(Input::new(s_in).small()))
                .child(
                    Button::new("debug-rtt-newline")
                        .small()
                        .when(rtt.append_newline, |b| b.primary())
                        .label("+LF")
                        .disabled(rtt.hex_mode)
                        .on_click(cx.listener(|wb, _, _, cx| {
                            wb.debug_panel.inspection.rtt.append_newline =
                                !wb.debug_panel.inspection.rtt.append_newline;
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("debug-rtt-send")
                        .small()
                        .label(tr!("devices.debug.rtt_action_send"))
                        .disabled(!matches!(rtt.status, RttStatus::Running { .. }))
                        .on_click(cx.listener(|wb, _, window, cx| {
                            wb.submit_rtt_downlink(window, cx);
                        })),
                );
        }

        let rtt_card = v_flex()
            .p_2()
            .gap_1p5()
            .rounded(px(8.))
            .border_1()
            .border_color(cx.theme().border)
            .child(rtt_header)
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(sym_note),
            )
            .children(state.rtt_addr_input.as_ref().map(|i| Input::new(i).small()))
            .child(rtt_cfg_row)
            .child(div().text_xs().child(status_line))
            .child(rtt_log_box)
            .child(rtt_send_row);

        v_flex()
            .gap_2()
            .child(live_card)
            .child(rtt_card)
            .into_any_element()
    }
}
