//! Native GPUI serial monitor view, input controls and virtualized log renderer.
//!
//! All serial port enumeration, I/O lifecycle, recording and export logic lives in sibling
//! `super::serial` (`SerialPanel` + `PinaraWorkbench::serial_*` actions). This module strictly
//! owns UI-only state (inputs, scroll handle, format/filter selections) and renders real data
//! from `self.serial_panel`.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use gpui_kit::base::Disableable as _;
use gpui_kit::component::{
    ActiveTheme as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    menu::{DropdownMenu as _, PopupMenuItem},
    scroll::ScrollableElement as _,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Anchor, AnyElement, AppContext as _, Context, Entity, FontWeight, Hsla,
    InteractiveElement as _, IntoElement, ListHorizontalSizingBehavior, ParentElement as _,
    PathPromptOptions, ScrollStrategy, SharedString, Styled as _, Subscription,
    UniformListScrollHandle, Window, div, px, uniform_list,
};
use pinara_core::serial::SerialPortInfo;
use pinara_core::serial_log::{
    SerialDirection, SerialFormat, SerialLog, SerialLogLine, SerialNewline,
};
use pinara_core::tr;

use super::PinaraWorkbench;
use super::serial::SerialState;
use crate::icons::PinaraIcon;
use crate::panels::build_output::ResultsTab;
use crate::panels::log_highlight::LogPalette;
use crate::ui;

const SERIAL_LOG_ROW_HEIGHT: f32 = 20.0;

const BAUD_RATE_PRESETS: &[u32] = &[
    9_600, 19_200, 38_400, 57_600, 115_200, 230_400, 460_800, 921_600, 1_000_000, 2_000_000,
];

const DATA_BITS_OPTIONS: &[u8] = &[5, 6, 7, 8];

const PARITY_OPTIONS: &[(&str, char)] = &[
    ("none", 'N'),
    ("odd", 'O'),
    ("even", 'E'),
    ("mark", 'M'),
    ("space", 'S'),
];

const STOP_BITS_OPTIONS: &[u8] = &[1, 2];

#[derive(Clone, Debug, PartialEq, Eq)]
struct SerialFilterCacheKey {
    log_revision: u64,
    order_revision: u64,
    evicted_lines: u64,
    line_count: usize,
    open_lines: [Option<usize>; 2],
    rx_format: SerialFormat,
    keyword: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PausedAnchor {
    line_id: u64,
    monotonic: Instant,
}

pub(super) struct SerialViewState {
    pub(super) send_input: Entity<InputState>,
    pub(super) filter_input: Entity<InputState>,
    pub(super) custom_baud_input: Entity<InputState>,
    pub(super) custom_baud_editing: bool,
    pub(super) custom_baud_error: Option<String>,
    pub(super) filter_keyword: String,
    pub(super) rx_format: SerialFormat,
    pub(super) tx_format: SerialFormat,
    pub(super) tx_newline: SerialNewline,
    pub(super) show_timestamps: bool,
    pub(super) follow_scroll: bool,
    pub(super) scroll_handle: UniformListScrollHandle,
    pub(super) initial_refresh_requested: bool,
    filter_cache_key: Option<SerialFilterCacheKey>,
    filtered_indices: Option<Rc<Vec<usize>>>,
    last_seen_revision: Option<u64>,
    paused_anchor: Option<PausedAnchor>,
}

impl SerialViewState {
    pub(super) fn new(
        window: &mut Window,
        cx: &mut Context<PinaraWorkbench>,
    ) -> (Self, Vec<Subscription>) {
        let send_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr!("devices.serial.send_text_placeholder"))
        });
        let filter_input = cx.new(|cx| {
            crate::language::input(window, cx, || tr!("devices.serial.filter_placeholder"))
        });
        let custom_baud_input = cx.new(|cx| {
            crate::language::input(window, cx, || tr!("devices.serial.baud_placeholder"))
        });

        let send_sub = cx.subscribe_in(&send_input, window, |this, _, event, window, cx| {
            if let InputEvent::PressEnter { .. } = event {
                this.submit_serial_send(window, cx);
            }
        });
        let filter_sub = cx.subscribe_in(&filter_input, window, |this, entity, event, _, cx| {
            if matches!(event, InputEvent::Change | InputEvent::PressEnter { .. }) {
                let next = entity.read(cx).value().to_string();
                if this.serial_view.filter_keyword != next {
                    this.serial_view.filter_keyword = next;
                    this.serial_view.invalidate_filter_cache();
                    cx.notify();
                }
            }
        });
        let baud_sub =
            cx.subscribe_in(
                &custom_baud_input,
                window,
                |this, _, event, window, cx| match event {
                    InputEvent::PressEnter { .. } => this.commit_custom_serial_baud(window, cx),
                    InputEvent::Change if this.serial_view.custom_baud_error.is_some() => {
                        this.serial_view.custom_baud_error = None;
                        cx.notify();
                    }
                    _ => {}
                },
            );

        (
            Self {
                send_input,
                filter_input,
                custom_baud_input,
                custom_baud_editing: false,
                custom_baud_error: None,
                filter_keyword: String::new(),
                rx_format: SerialFormat::Text,
                tx_format: SerialFormat::Text,
                tx_newline: SerialNewline::CrLf,
                show_timestamps: true,
                follow_scroll: true,
                scroll_handle: UniformListScrollHandle::new(),
                initial_refresh_requested: false,
                filter_cache_key: None,
                filtered_indices: None,
                last_seen_revision: None,
                paused_anchor: None,
            },
            vec![send_sub, filter_sub, baud_sub],
        )
    }

    fn invalidate_filter_cache(&mut self) {
        self.filter_cache_key = None;
        self.filtered_indices = None;
    }

    pub(super) fn reset_for_workspace(
        &mut self,
        window: &mut Window,
        cx: &mut Context<PinaraWorkbench>,
    ) {
        self.custom_baud_editing = false;
        self.custom_baud_error = None;
        self.filter_keyword.clear();
        self.invalidate_filter_cache();
        self.last_seen_revision = None;
        self.paused_anchor = None;
        self.follow_scroll = true;
        self.initial_refresh_requested = false;
        self.send_input
            .update(cx, |input, cx| input.set_value(String::new(), window, cx));
        self.filter_input
            .update(cx, |input, cx| input.set_value(String::new(), window, cx));
        self.custom_baud_input
            .update(cx, |input, cx| input.set_value(String::new(), window, cx));
    }

    fn visible_row_count(&self, total_lines: usize) -> usize {
        self.filtered_indices
            .as_ref()
            .map_or(total_lines, |indices| indices.len())
    }

    fn current_top_row_index(&self) -> usize {
        let scroll_y = (-self.scroll_handle.0.borrow().base_handle.offset().y).max(px(0.));
        (f32::from(scroll_y) / SERIAL_LOG_ROW_HEIGHT)
            .floor()
            .max(0.) as usize
    }

    fn anchor_at_visible_row(&self, log: &SerialLog, row_ix: usize) -> Option<PausedAnchor> {
        let line_ix = match &self.filtered_indices {
            Some(indices) => *indices.get(row_ix)?,
            None => row_ix,
        };
        log.lines().get(line_ix).map(|line| PausedAnchor {
            line_id: line.id,
            monotonic: line.timestamp.monotonic,
        })
    }

    fn visible_row_for_anchor(&self, log: &SerialLog, anchor: PausedAnchor) -> Option<usize> {
        resolve_paused_anchor_row(
            log.lines(),
            self.filtered_indices.as_deref().map(Vec::as_slice),
            anchor,
        )
    }
}

impl PinaraWorkbench {
    /// Opens the bottom Serial tab and performs at most an initial non-connecting port scan.
    pub(crate) fn open_serial_panel(&mut self, cx: &mut Context<Self>) {
        self.open_results_tab(ResultsTab::Serial, cx);
    }

    pub(super) fn on_serial_tab_opened(&mut self, cx: &mut Context<Self>) {
        if !self.serial_view.initial_refresh_requested
            && self.serial_panel.ports.is_empty()
            && !self.serial_panel.scanning
            && self.serial_panel.state == SerialState::Disconnected
        {
            self.serial_view.initial_refresh_requested = true;
            self.serial_refresh(cx);
        }
    }

    /// Reconciles cached filtered row indices and follow/paused scroll anchoring before draw.
    pub(super) fn sync_serial_view(&mut self) {
        if self.results_tab != Some(ResultsTab::Serial) {
            return;
        }
        let log = &self.serial_panel.log;
        let revision = log.revision();
        let cache_dirty = update_filtered_indices(
            log,
            self.serial_view.rx_format,
            &self.serial_view.filter_keyword,
            &mut self.serial_view.filter_cache_key,
            &mut self.serial_view.filtered_indices,
        );

        let log_changed = self.serial_view.last_seen_revision != Some(revision);
        let visible_count = self.serial_view.visible_row_count(log.lines().len());

        if self.serial_view.follow_scroll {
            if (log_changed || cache_dirty) && visible_count > 0 {
                self.serial_view.scroll_handle.scroll_to_bottom();
            }
            self.serial_view.paused_anchor = None;
        } else if visible_count == 0 {
            self.serial_view.paused_anchor = None;
        } else if log_changed || cache_dirty {
            if let Some(anchor) = self.serial_view.paused_anchor
                && let Some(target_ix) = self.serial_view.visible_row_for_anchor(log, anchor)
            {
                if target_ix != self.serial_view.current_top_row_index() {
                    self.serial_view
                        .scroll_handle
                        .scroll_to_item_strict(target_ix, ScrollStrategy::Top);
                }
                self.serial_view.paused_anchor =
                    self.serial_view.anchor_at_visible_row(log, target_ix);
            } else {
                let top_ix = self
                    .serial_view
                    .current_top_row_index()
                    .min(visible_count.saturating_sub(1));
                self.serial_view.paused_anchor =
                    self.serial_view.anchor_at_visible_row(log, top_ix);
            }
        } else {
            let top_ix = self
                .serial_view
                .current_top_row_index()
                .min(visible_count.saturating_sub(1));
            self.serial_view.paused_anchor = self.serial_view.anchor_at_visible_row(log, top_ix);
        }

        self.serial_view.last_seen_revision = Some(revision);
    }

    pub(crate) fn serial_tab_badge(&self, cx: &Context<Self>) -> Option<(SharedString, Hsla)> {
        let theme = cx.theme();
        if self.serial_panel.recording {
            return Some(("REC".into(), theme.danger));
        }
        match self.serial_panel.state {
            SerialState::Connected => {
                let label = self
                    .serial_panel
                    .selected
                    .as_ref()
                    .map(|p| p.port_name.clone())
                    .unwrap_or_else(|| tr!("devices.serial.badge_connected").to_string());
                Some((label.into(), theme.success))
            }
            SerialState::Connecting => {
                Some((tr!("devices.serial.badge_connecting").into(), theme.info))
            }
            SerialState::Reconnecting => Some((
                tr!("devices.serial.badge_reconnecting").into(),
                theme.warning,
            )),
            SerialState::Closing => {
                Some((tr!("devices.serial.badge_closing").into(), theme.warning))
            }
            SerialState::Disconnected => None,
        }
    }

    pub(crate) fn serial_status_summary(&self) -> (Option<String>, String, bool, bool) {
        let panel = &self.serial_panel;
        let connected = panel.state == SerialState::Connected;
        let warning = matches!(
            panel.state,
            SerialState::Reconnecting | SerialState::Closing
        ) || panel.recording;
        let compact_label = match panel.state {
            SerialState::Connected => panel
                .selected
                .as_ref()
                .map(|p| format!("{} · {}", p.port_name, panel.settings.baud_rate)),
            SerialState::Reconnecting => {
                Some(tr!("devices.serial.summary_reconnecting").to_string())
            }
            SerialState::Connecting => Some(tr!("devices.serial.summary_connecting").to_string()),
            _ if panel.recording => Some(tr!("devices.serial.summary_recording").to_string()),
            _ => None,
        };
        let state_text = serial_state_label(panel.state);
        let tooltip = match &panel.selected {
            Some(port) => tr!(
                "devices.serial.tooltip_status_selected",
                state = state_text,
                port = port_short_label(port),
                baud = panel.settings.baud_rate,
                frame = frame_format_tag(
                    panel.settings.data_bits,
                    &panel.settings.parity,
                    panel.settings.stop_bits
                )
            ),
            None => tr!(
                "devices.serial.tooltip_status_unselected",
                state = state_text
            ),
        };
        (compact_label, tooltip, connected, warning)
    }

    fn set_serial_baud_rate(&mut self, baud_rate: u32, cx: &mut Context<Self>) {
        if self.serial_panel.state != SerialState::Disconnected || baud_rate == 0 {
            return;
        }
        self.serial_panel.settings_mut().baud_rate = baud_rate;
        self.serial_view.custom_baud_editing = false;
        self.serial_view.custom_baud_error = None;
        self.serial_panel.status.clear();
        cx.notify();
    }

    fn open_custom_serial_baud(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.serial_panel.state != SerialState::Disconnected {
            return;
        }
        let current = self.serial_panel.settings.baud_rate.to_string();
        self.serial_view.custom_baud_editing = true;
        self.serial_view.custom_baud_error = None;
        self.serial_view
            .custom_baud_input
            .update(cx, |input, cx| input.set_value(current, window, cx));
        cx.notify();
    }

    fn commit_custom_serial_baud(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.serial_panel.state != SerialState::Disconnected {
            self.serial_view.custom_baud_editing = false;
            self.serial_view.custom_baud_error = None;
            cx.notify();
            return;
        }
        let raw = self
            .serial_view
            .custom_baud_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        match raw.parse::<u32>() {
            Ok(baud) if baud > 0 => {
                self.set_serial_baud_rate(baud, cx);
            }
            _ => {
                self.serial_view.custom_baud_error =
                    Some(tr!("devices.serial.err_invalid_baud").to_string());
                cx.notify();
            }
        }
    }

    fn set_serial_data_bits(&mut self, data_bits: u8, cx: &mut Context<Self>) {
        if self.serial_panel.state != SerialState::Disconnected || !(5..=8).contains(&data_bits) {
            return;
        }
        let settings = self.serial_panel.settings_mut();
        settings.data_bits = data_bits;
        if data_bits == 5 && settings.stop_bits == 2 {
            settings.stop_bits = 1;
        }
        self.serial_panel.status.clear();
        cx.notify();
    }

    fn set_serial_parity(&mut self, parity: &'static str, cx: &mut Context<Self>) {
        if self.serial_panel.state != SerialState::Disconnected {
            return;
        }
        self.serial_panel.settings_mut().parity = parity.to_string();
        self.serial_panel.status.clear();
        cx.notify();
    }

    fn set_serial_stop_bits(&mut self, stop_bits: u8, cx: &mut Context<Self>) {
        if self.serial_panel.state != SerialState::Disconnected {
            return;
        }
        if !matches!(stop_bits, 1 | 2)
            || (self.serial_panel.settings.data_bits == 5 && stop_bits == 2)
        {
            return;
        }
        self.serial_panel.settings_mut().stop_bits = stop_bits;
        self.serial_panel.status.clear();
        cx.notify();
    }

    fn set_serial_rx_format(&mut self, format: SerialFormat, cx: &mut Context<Self>) {
        if self.serial_view.rx_format != format {
            self.serial_view.rx_format = format;
            self.serial_view.invalidate_filter_cache();
            cx.notify();
        }
    }

    fn set_serial_tx_format(
        &mut self,
        format: SerialFormat,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.serial_view.tx_format != format {
            self.serial_view.tx_format = format;
            self.refresh_serial_send_placeholder(window, cx);
            cx.notify();
        }
    }

    pub(super) fn refresh_serial_send_placeholder(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let placeholder = match self.serial_view.tx_format {
            SerialFormat::Text => tr!("devices.serial.send_text_placeholder"),
            SerialFormat::Hex => tr!("devices.serial.send_hex_placeholder"),
        };
        self.serial_view.send_input.update(cx, |input, cx| {
            input.set_placeholder(placeholder, window, cx)
        });
    }

    fn set_serial_tx_newline(&mut self, newline: SerialNewline, cx: &mut Context<Self>) {
        if self.serial_view.tx_newline != newline {
            self.serial_view.tx_newline = newline;
            cx.notify();
        }
    }

    fn toggle_serial_follow_scroll(&mut self, cx: &mut Context<Self>) {
        self.serial_view.follow_scroll = !self.serial_view.follow_scroll;
        if self.serial_view.follow_scroll {
            self.serial_view.paused_anchor = None;
            let count = self
                .serial_view
                .visible_row_count(self.serial_panel.log.lines().len());
            if count > 0 {
                self.serial_view.scroll_handle.scroll_to_bottom();
            }
        } else {
            let count = self
                .serial_view
                .visible_row_count(self.serial_panel.log.lines().len());
            if count > 0 {
                let top_ix = self
                    .serial_view
                    .current_top_row_index()
                    .min(count.saturating_sub(1));
                self.serial_view.paused_anchor = self
                    .serial_view
                    .anchor_at_visible_row(&self.serial_panel.log, top_ix);
            }
        }
        cx.notify();
    }

    fn toggle_serial_timestamps(&mut self, cx: &mut Context<Self>) {
        self.serial_view.show_timestamps = !self.serial_view.show_timestamps;
        cx.notify();
    }

    fn clear_serial_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.serial_view.filter_keyword.clear();
        self.serial_view.invalidate_filter_cache();
        self.serial_view
            .filter_input
            .update(cx, |input, cx| input.set_value(String::new(), window, cx));
        cx.notify();
    }

    fn clear_serial_display_log(&mut self, cx: &mut Context<Self>) {
        self.serial_panel.log.clear();
        self.serial_view.invalidate_filter_cache();
        self.serial_view.last_seen_revision = None;
        self.serial_view.paused_anchor = None;
        cx.notify();
    }

    fn submit_serial_send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.serial_panel.state != SerialState::Connected || self.serial_panel.sending {
            return;
        }
        let text = self.serial_view.send_input.read(cx).value().to_string();
        let mode = self.serial_view.tx_format;
        let newline = self.serial_view.tx_newline;
        if text.is_empty() && newline == SerialNewline::None {
            return;
        }
        self.serial_send(&text, mode, newline, cx);
        if self.serial_panel.sending {
            self.serial_view
                .send_input
                .update(cx, |input, cx| input.set_value(String::new(), window, cx));
        }
    }

    fn suggested_serial_output_dir(&self) -> PathBuf {
        self.workspace_root_path()
            .map(PathBuf::from)
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."))
    }

    fn prompt_serial_start_recording(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.serial_panel.state != SerialState::Connected
            || self.serial_panel.recording
            || self.serial_panel.file_busy
        {
            return;
        }
        let epoch = self.workspace_epoch;
        let generation = self.serial_panel.generation();
        let port_slug = sanitize_port_slug(
            self.serial_panel
                .selected
                .as_ref()
                .map(|p| p.port_name.as_str()),
        );
        let prompt = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(tr!("devices.serial.prompt_record_dir").into()),
        });
        let view = cx.entity();
        cx.spawn_in(window, async move |_, window| {
            let parent_dir = prompt.await.ok()?.ok()??.into_iter().next()?;
            let stamp = current_unix_ms_local();
            let target_dir = parent_dir.join(format!("serial-{port_slug}-{stamp}"));
            let _ = window.update(|_, cx| {
                view.update(cx, |this, cx| {
                    if this.workspace_epoch != epoch
                        || this.serial_panel.generation() != generation
                        || this.serial_panel.state != SerialState::Connected
                    {
                        return;
                    }
                    this.serial_start_recording(target_dir, cx);
                });
            });
            Some(())
        })
        .detach();
    }

    fn prompt_serial_export(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.serial_panel.file_busy || self.serial_panel.log.lines().is_empty() {
            return;
        }
        let epoch = self.workspace_epoch;
        let generation = self.serial_panel.generation();
        let suggested_dir = self.suggested_serial_output_dir();
        let port_slug = sanitize_port_slug(
            self.serial_panel
                .selected
                .as_ref()
                .map(|p| p.port_name.as_str()),
        );
        let mode = self.serial_view.rx_format;
        let filter = self.serial_view.filter_keyword.clone();
        let mode_tag = match mode {
            SerialFormat::Text => "text",
            SerialFormat::Hex => "hex",
        };
        let suggested_name = format!(
            "serial-{port_slug}-{mode_tag}-{}.log",
            current_unix_ms_local()
        );
        let prompt = cx.prompt_for_new_path(&suggested_dir, Some(&suggested_name));
        let view = cx.entity();
        cx.spawn_in(window, async move |_, window| {
            let chosen = prompt.await.ok().and_then(|res| res.ok()).flatten()?;
            let _ = window.update(|_, cx| {
                view.update(cx, |this, cx| {
                    if this.workspace_epoch != epoch
                        || this.serial_panel.generation() != generation
                        || this.serial_panel.log.lines().is_empty()
                    {
                        return;
                    }
                    this.serial_export(chosen, mode, filter, cx);
                });
            });
            Some(())
        })
        .detach();
    }

    #[inline(never)]
    pub(crate) fn render_serial_panel(
        &self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let conn_toolbar = self.render_serial_connection_toolbar(cx);
        let view_toolbar = self.render_serial_view_toolbar(cx);
        let status_strip = self.render_serial_status_strip(cx);
        let log_viewport = self.render_serial_log_viewport(cx);
        let send_bar = self.render_serial_send_bar(cx);

        v_flex()
            .id("pinara-serial-panel")
            .flex_1()
            .min_h_0()
            .w_full()
            .child(conn_toolbar)
            .child(view_toolbar)
            .children(status_strip)
            .child(log_viewport)
            .child(send_bar)
            .into_any_element()
    }

    pub(super) fn serial_port_buttons(&self, cx: &mut Context<Self>) -> (AnyElement, Button) {
        let panel = &self.serial_panel;
        let port_label = match &panel.selected {
            Some(port) => port_short_label(port),
            None if panel.ports.is_empty() => tr!("devices.serial.no_ports_detected").to_string(),
            None => tr!("devices.serial.select_port").to_string(),
        };
        let port_tooltip = match &panel.selected {
            Some(port) => {
                let name = port
                    .friendly_name
                    .as_deref()
                    .unwrap_or(tr!("devices.serial.no_friendly_name"));
                tr!(
                    "devices.serial.tooltip_port_selected",
                    port = port.port_name.as_str(),
                    name = name,
                    device_id = port.device_id.as_str()
                )
            }
            None => tr!("devices.serial.tooltip_port_unselected").to_string(),
        };
        let ports_for_menu = panel.ports.clone();
        let selected_for_menu = panel.selected.clone();
        let view_port = cx.entity();
        let port_picker = Button::new("btn-serial-port")
            .outline()
            .xsmall()
            .compact()
            .dropdown_caret(true)
            .disabled(panel.state != SerialState::Disconnected || self.esp_flash_running())
            .icon(PinaraIcon::Serial.sized(14.))
            .label(port_label)
            .tooltip(port_tooltip)
            .dropdown_menu_with_anchor(Anchor::BottomLeft, move |mut menu, _, _| {
                menu = menu.item(PopupMenuItem::label(tr!("devices.serial.menu_local_ports")));
                if ports_for_menu.is_empty() {
                    menu = menu.item(
                        PopupMenuItem::new(tr!("devices.serial.menu_no_ports")).disabled(true),
                    );
                } else {
                    for port in &ports_for_menu {
                        let v = view_port.clone();
                        let item_port = port.clone();
                        let checked = selected_for_menu.as_ref() == Some(port);
                        menu = menu.item(
                            PopupMenuItem::new(port_menu_label(port))
                                .checked(checked)
                                .on_click(move |_, _, cx| {
                                    v.update(cx, |wb, cx| {
                                        wb.serial_select(item_port.clone(), cx);
                                    });
                                }),
                        );
                    }
                }
                menu
            });

        let refresh_btn = Button::new("btn-serial-refresh")
            .ghost()
            .xsmall()
            .compact()
            .disabled(panel.scanning)
            .loading(panel.scanning)
            .icon(PinaraIcon::Refresh.sized(14.))
            .label(tr!("devices.serial.action_refresh"))
            .tooltip(tr!("devices.serial.tooltip_refresh"))
            .on_click(cx.listener(|this, _, _, cx| {
                this.serial_refresh(cx);
            }));

        (port_picker.into_any_element(), refresh_btn)
    }

    #[inline(never)]
    fn render_serial_connection_toolbar(&self, cx: &mut Context<Self>) -> AnyElement {
        let (port_picker, refresh_btn) = self.serial_port_buttons(cx);
        let theme = cx.theme();
        let panel = &self.serial_panel;
        let sv = &self.serial_view;
        let disconnected = panel.state == SerialState::Disconnected;
        let view = cx.entity();

        let current_baud = panel.settings.baud_rate;
        let view_baud = view.clone();
        let baud_picker = Button::new("btn-serial-baud")
            .outline()
            .xsmall()
            .compact()
            .dropdown_caret(true)
            .disabled(!disconnected)
            .label(format!("{current_baud} bps"))
            .tooltip(tr!("devices.serial.tooltip_baud", baud = current_baud))
            .dropdown_menu_with_anchor(Anchor::BottomLeft, move |mut menu, _, _| {
                menu = menu.item(PopupMenuItem::label(tr!(
                    "devices.serial.menu_common_bauds"
                )));
                for &baud in BAUD_RATE_PRESETS {
                    let v = view_baud.clone();
                    menu = menu.item(
                        PopupMenuItem::new(format!("{baud} bps"))
                            .checked(current_baud == baud)
                            .on_click(move |_, _, cx| {
                                v.update(cx, |wb, cx| wb.set_serial_baud_rate(baud, cx));
                            }),
                    );
                }
                let v_custom = view_baud.clone();
                menu.separator().item(
                    PopupMenuItem::new(tr!("devices.serial.menu_custom_baud")).on_click(
                        move |_, window, cx| {
                            v_custom.update(cx, |wb, cx| wb.open_custom_serial_baud(window, cx));
                        },
                    ),
                )
            });

        let data_bits = panel.settings.data_bits;
        let parity = panel.settings.parity.clone();
        let stop_bits = panel.settings.stop_bits;
        let frame_tag = frame_format_tag(data_bits, &parity, stop_bits);
        let view_frame = view.clone();
        let frame_picker = Button::new("btn-serial-frame")
            .outline()
            .xsmall()
            .compact()
            .dropdown_caret(true)
            .disabled(!disconnected)
            .label(frame_tag.clone())
            .tooltip(tr!(
                "devices.serial.tooltip_frame",
                frame = frame_tag.as_str(),
                data_bits = data_bits,
                parity = parity_display_label(&parity),
                stop_bits = stop_bits
            ))
            .dropdown_menu_with_anchor(Anchor::BottomLeft, move |mut menu, _, _| {
                menu = menu.item(PopupMenuItem::label(tr!("devices.serial.menu_data_bits")));
                for &bits in DATA_BITS_OPTIONS {
                    let v = view_frame.clone();
                    menu = menu.item(
                        PopupMenuItem::new(tr!("devices.serial.data_bits_item", bits = bits))
                            .checked(data_bits == bits)
                            .on_click(move |_, _, cx| {
                                v.update(cx, |wb, cx| wb.set_serial_data_bits(bits, cx));
                            }),
                    );
                }
                menu = menu
                    .separator()
                    .item(PopupMenuItem::label(tr!("devices.serial.menu_parity")));
                for &(key, _) in PARITY_OPTIONS {
                    let v = view_frame.clone();
                    let checked = parity.eq_ignore_ascii_case(key);
                    menu = menu.item(
                        PopupMenuItem::new(parity_display_label(key))
                            .checked(checked)
                            .on_click(move |_, _, cx| {
                                v.update(cx, |wb, cx| wb.set_serial_parity(key, cx));
                            }),
                    );
                }
                menu = menu
                    .separator()
                    .item(PopupMenuItem::label(tr!("devices.serial.menu_stop_bits")));
                for &sb in STOP_BITS_OPTIONS {
                    let v = view_frame.clone();
                    let invalid_combo = data_bits == 5 && sb == 2;
                    let sb_label = if sb == 1 {
                        tr!("devices.serial.stop_bits_1")
                    } else {
                        tr!("devices.serial.stop_bits_2")
                    };
                    menu = menu.item(
                        PopupMenuItem::new(sb_label)
                            .checked(stop_bits == sb)
                            .disabled(invalid_combo)
                            .on_click(move |_, _, cx| {
                                v.update(cx, |wb, cx| wb.set_serial_stop_bits(sb, cx));
                            }),
                    );
                }
                menu
            });

        let primary_action = match panel.state {
            SerialState::Disconnected => Button::new("btn-serial-connect")
                .primary()
                .small()
                .compact()
                .disabled(panel.selected.is_none() || self.esp_flash_running())
                .icon(PinaraIcon::Play)
                .label(tr!("devices.serial.action_connect"))
                .tooltip(tr!("devices.serial.tooltip_connect"))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.serial_connect(cx);
                })),
            SerialState::Connecting | SerialState::Connected | SerialState::Reconnecting => {
                Button::new("btn-serial-close")
                    .danger()
                    .small()
                    .compact()
                    .icon(PinaraIcon::Stop)
                    .label(tr!("devices.serial.action_disconnect"))
                    .tooltip(tr!("devices.serial.tooltip_disconnect"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.serial_close(cx);
                    }))
            }
            SerialState::Closing => Button::new("btn-serial-closing")
                .outline()
                .small()
                .compact()
                .disabled(true)
                .label(tr!("devices.serial.action_disconnecting")),
        };

        let can_reconnect = panel.selected.is_some() && disconnected && !self.esp_flash_running();
        let reconnect_btn = Button::new("btn-serial-reconnect")
            .outline()
            .xsmall()
            .compact()
            .disabled(!can_reconnect)
            .icon(PinaraIcon::Rebuild.sized(14.))
            .label(tr!("devices.serial.action_reconnect"))
            .tooltip(tr!("devices.serial.tooltip_reconnect"))
            .on_click(cx.listener(|this, _, _, cx| {
                this.serial_reconnect(cx);
            }));

        let (state_dot, state_fg) = match panel.state {
            SerialState::Disconnected => (theme.muted_foreground, theme.muted_foreground),
            SerialState::Connecting => (theme.info, theme.info),
            SerialState::Connected => (theme.success, theme.success),
            SerialState::Closing | SerialState::Reconnecting => (theme.warning, theme.warning),
        };
        let state_pill = ui::status_pill(
            serial_state_label(panel.state),
            state_dot,
            state_fg.opacity(0.14),
            state_fg,
        );

        h_flex()
            .w_full()
            .gap_1()
            .px_2()
            .py(px(3.))
            .flex_wrap()
            .items_center()
            .border_b_1()
            .border_color(theme.border.opacity(0.75))
            .child(port_picker)
            .child(refresh_btn)
            .child(ui::vdivider(cx))
            .child(baud_picker)
            .when(sv.custom_baud_editing && disconnected, |row| {
                row.child(
                    div()
                        .w(px(96.))
                        .child(Input::new(&sv.custom_baud_input).xsmall()),
                )
                .child(
                    Button::new("btn-serial-baud-apply")
                        .primary()
                        .xsmall()
                        .compact()
                        .label(tr!("devices.serial.action_apply"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.commit_custom_serial_baud(window, cx);
                        })),
                )
                .child(
                    Button::new("btn-serial-baud-cancel")
                        .ghost()
                        .with_size(px(ui::ICON_BTN_COMPACT))
                        .icon(PinaraIcon::Close)
                        .tooltip(tr!("devices.serial.tooltip_cancel_custom_baud"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.serial_view.custom_baud_editing = false;
                            this.serial_view.custom_baud_error = None;
                            cx.notify();
                        })),
                )
            })
            .child(frame_picker)
            .child(ui::vdivider(cx))
            .child(primary_action)
            .child(reconnect_btn)
            .child(div().flex_1())
            .when(panel.recording, |row| {
                row.child(ui::status_pill(
                    tr!("devices.serial.pill_recording"),
                    theme.danger,
                    theme.danger.opacity(0.16),
                    theme.danger,
                ))
            })
            .child(state_pill)
            .into_any_element()
    }

    #[inline(never)]
    fn render_serial_view_toolbar(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let primary = theme.primary;
        let muted_fg = theme.muted_foreground;
        let panel = &self.serial_panel;
        let sv = &self.serial_view;
        let connected = panel.state == SerialState::Connected;

        let rx_text_active = sv.rx_format == SerialFormat::Text;
        let rx_hex_active = sv.rx_format == SerialFormat::Hex;
        let has_filter = !sv.filter_keyword.is_empty();
        let total_lines = panel.log.lines().len();
        let visible_lines = sv.visible_row_count(total_lines);

        let record_btn = if panel.recording {
            Button::new("btn-serial-record-stop")
                .danger()
                .xsmall()
                .compact()
                .disabled(!connected || panel.file_busy)
                .icon(PinaraIcon::Stop.sized(14.))
                .label(tr!("devices.serial.action_stop_record"))
                .tooltip(tr!("devices.serial.tooltip_stop_record"))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.serial_stop_recording(cx);
                }))
        } else {
            Button::new("btn-serial-record-start")
                .ghost()
                .xsmall()
                .compact()
                .disabled(!connected || panel.file_busy)
                .icon(PinaraIcon::Save.sized(14.).text_color(muted_fg))
                .label(tr!("devices.serial.action_record"))
                .tooltip(if connected {
                    tr!("devices.serial.tooltip_record_connected")
                } else {
                    tr!("devices.serial.tooltip_record_disconnected")
                })
                .on_click(cx.listener(|this, _, window, cx| {
                    this.prompt_serial_start_recording(window, cx);
                }))
        };

        h_flex()
            .w_full()
            .gap_1()
            .px_2()
            .py(px(3.))
            .flex_wrap()
            .items_center()
            .border_b_1()
            .border_color(theme.border.opacity(0.65))
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(muted_fg)
                    .child(tr!("devices.serial.label_rx")),
            )
            .child(
                Button::new("btn-serial-rx-text")
                    .ghost()
                    .xsmall()
                    .compact()
                    .when(rx_text_active, |b| b.bg(primary.opacity(0.14)))
                    .label(tr!("devices.serial.format_text"))
                    .text_color(if rx_text_active { primary } else { muted_fg })
                    .tooltip(tr!("devices.serial.tooltip_rx_text"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.set_serial_rx_format(SerialFormat::Text, cx);
                    })),
            )
            .child(
                Button::new("btn-serial-rx-hex")
                    .ghost()
                    .xsmall()
                    .compact()
                    .when(rx_hex_active, |b| b.bg(primary.opacity(0.14)))
                    .label("HEX")
                    .text_color(if rx_hex_active { primary } else { muted_fg })
                    .tooltip(tr!("devices.serial.tooltip_rx_hex"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.set_serial_rx_format(SerialFormat::Hex, cx);
                    })),
            )
            .child(ui::vdivider(cx))
            .child(
                Button::new("btn-serial-timestamps")
                    .ghost()
                    .xsmall()
                    .compact()
                    .when(sv.show_timestamps, |b| b.bg(primary.opacity(0.12)))
                    .label(tr!("devices.serial.action_timestamps"))
                    .text_color(if sv.show_timestamps {
                        primary
                    } else {
                        muted_fg
                    })
                    .tooltip(tr!("devices.serial.tooltip_timestamps"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.toggle_serial_timestamps(cx);
                    })),
            )
            .child(
                Button::new("btn-serial-follow-scroll")
                    .ghost()
                    .xsmall()
                    .compact()
                    .when(sv.follow_scroll, |b| b.bg(primary.opacity(0.12)))
                    .when(!sv.follow_scroll, |b| b.bg(theme.warning.opacity(0.14)))
                    .icon(
                        PinaraIcon::FollowScroll
                            .sized(14.)
                            .text_color(if sv.follow_scroll {
                                primary
                            } else {
                                theme.warning
                            }),
                    )
                    .label(if sv.follow_scroll {
                        tr!("devices.serial.action_follow")
                    } else {
                        tr!("devices.serial.action_follow_paused")
                    })
                    .text_color(if sv.follow_scroll {
                        primary
                    } else {
                        theme.warning
                    })
                    .tooltip(if sv.follow_scroll {
                        tr!("devices.serial.tooltip_follow_on")
                    } else {
                        tr!("devices.serial.tooltip_follow_off")
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.toggle_serial_follow_scroll(cx);
                    })),
            )
            .child(ui::vdivider(cx))
            .child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .child(PinaraIcon::Filter.sized(13.).text_color(if has_filter {
                        primary
                    } else {
                        muted_fg
                    }))
                    .child(
                        div()
                            .w(px(168.))
                            .child(Input::new(&sv.filter_input).xsmall()),
                    )
                    .when(has_filter, |row| {
                        row.child(
                            Button::new("btn-serial-filter-clear")
                                .ghost()
                                .with_size(px(ui::ICON_BTN_COMPACT))
                                .icon(PinaraIcon::Close)
                                .tooltip(tr!("devices.serial.tooltip_clear_filter"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.clear_serial_filter(window, cx);
                                })),
                        )
                        .child(
                            div()
                                .text_size(px(11.))
                                .text_color(muted_fg)
                                .child(format!("{visible_lines}/{total_lines}")),
                        )
                    }),
            )
            .child(div().flex_1())
            .child(record_btn)
            .child(
                Button::new("btn-serial-export")
                    .ghost()
                    .xsmall()
                    .compact()
                    .disabled(panel.file_busy || total_lines == 0)
                    .icon(PinaraIcon::Download.sized(14.).text_color(muted_fg))
                    .label(tr!("devices.serial.action_export"))
                    .tooltip(tr!("devices.serial.tooltip_export"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.prompt_serial_export(window, cx);
                    })),
            )
            .child(
                Button::new("btn-serial-clear")
                    .ghost()
                    .with_size(px(ui::ICON_BTN_COMPACT))
                    .disabled(total_lines == 0)
                    .icon(PinaraIcon::Trash.sized(15.).text_color(muted_fg))
                    .tooltip(tr!("devices.serial.tooltip_clear_log"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.clear_serial_display_log(cx);
                    })),
            )
            .into_any_element()
    }

    #[inline(never)]
    fn render_serial_status_strip(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let theme = cx.theme();
        let panel = &self.serial_panel;
        let sv = &self.serial_view;
        let log = &panel.log;

        let target_context =
            self.cmake_project.selected_target.as_ref().map(|target| {
                match &self.cmake_project.selected_preset {
                    Some(preset) => tr!(
                        "devices.serial.target_context_preset",
                        preset = preset.as_str(),
                        target = target.as_str()
                    ),
                    None => tr!(
                        "devices.serial.target_context_only",
                        target = target.as_str()
                    ),
                }
            });

        let has_notice = !panel.status.is_empty()
            || !panel.file_status.is_empty()
            || sv.custom_baud_error.is_some()
            || log.missing_bytes > 0
            || panel.recording_dropped > 0
            || log.evicted_lines > 0
            || !log.lines().is_empty()
            || target_context.is_some();

        if !has_notice {
            return None;
        }

        let mut row = h_flex()
            .w_full()
            .px_2p5()
            .py(px(2.))
            .gap_2()
            .flex_wrap()
            .items_center()
            .border_b_1()
            .border_color(theme.border.opacity(0.5))
            .bg(theme.muted.opacity(0.35))
            .text_size(px(11.));

        if let Some(err) = &sv.custom_baud_error {
            row = row.child(div().text_color(theme.danger).child(err.clone()));
        }
        if !panel.status.is_empty() {
            row = row.child(
                div()
                    .text_color(if panel.state == SerialState::Connected {
                        theme.foreground
                    } else {
                        theme.warning
                    })
                    .child(panel.status.clone()),
            );
        }
        if !panel.file_status.is_empty() {
            row = row.child(
                div()
                    .text_color(theme.muted_foreground)
                    .child(panel.file_status.clone()),
            );
        }
        if log.missing_bytes > 0 {
            row = row.child(ui::micro_badge(
                tr!(
                    "devices.serial.badge_display_gap",
                    bytes = log.missing_bytes
                ),
                theme.danger.opacity(0.16),
                theme.danger,
            ));
        }
        if panel.recording_dropped > 0 {
            row = row.child(ui::micro_badge(
                tr!(
                    "devices.serial.badge_recording_gap",
                    bytes = panel.recording_dropped
                ),
                theme.danger.opacity(0.16),
                theme.danger,
            ));
        }
        if log.evicted_lines > 0 {
            row = row.child(ui::micro_badge(
                tr!(
                    "devices.serial.badge_evicted",
                    lines = log.evicted_lines,
                    size = format_byte_size(log.evicted_bytes)
                ),
                theme.warning.opacity(0.14),
                theme.warning,
            ));
        }

        row = row.child(div().flex_1());

        if let Some(ctx_label) = target_context {
            row = row.child(
                div()
                    .text_color(theme.muted_foreground.opacity(0.85))
                    .child(ctx_label),
            );
        }
        if !log.lines().is_empty() {
            row = row.child(
                div()
                    .font_family(theme.mono_font_family.clone())
                    .font_weight(FontWeight::NORMAL)
                    .text_color(theme.muted_foreground)
                    .child(tr!(
                        "devices.serial.buffer_summary",
                        lines = log.lines().len(),
                        size = format_byte_size(log.retained_bytes() as u64)
                    )),
            );
        }

        Some(row.into_any_element())
    }

    #[inline(never)]
    fn render_serial_log_viewport(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let palette = LogPalette::from_theme(theme);
        let mono_font = theme.mono_font_family.clone();
        let panel = &self.serial_panel;
        let sv = &self.serial_view;
        let total_lines = panel.log.lines().len();
        let visible_count = sv.visible_row_count(total_lines);

        if visible_count == 0 {
            let empty_msg = if total_lines > 0 && !sv.filter_keyword.is_empty() {
                tr!("devices.serial.empty_filter_no_match")
            } else if panel.state == SerialState::Connected {
                tr!("devices.serial.empty_connected_waiting")
            } else if panel.scanning {
                tr!("devices.serial.empty_scanning")
            } else if panel.ports.is_empty() {
                tr!("devices.serial.empty_no_ports")
            } else {
                tr!("devices.serial.empty_ready_to_connect")
            };

            return div()
                .flex_1()
                .min_h_0()
                .w_full()
                .bg(palette.surface_bg)
                .px_3()
                .py_2()
                .font_family(mono_font)
                .font_weight(FontWeight::NORMAL)
                .text_size(px(11.5))
                .text_color(palette.muted)
                .child(empty_msg)
                .into_any_element();
        }

        let scroll_handle = sv.scroll_handle.clone();
        let view = cx.entity();
        let filtered_indices = sv.filtered_indices.clone();
        let rx_format = sv.rx_format;
        let show_timestamps = sv.show_timestamps;

        let list = uniform_list(
            "serial-log-virtual-list",
            visible_count,
            move |range, _window, cx| {
                let wb = view.read(cx);
                let lines = wb.serial_panel.log.lines();
                let mut rows = Vec::with_capacity(range.len());
                for row_ix in range {
                    let line = match &filtered_indices {
                        Some(indices) => indices.get(row_ix).and_then(|&ix| lines.get(ix)),
                        None => lines.get(row_ix),
                    };
                    if let Some(line) = line {
                        rows.push(render_serial_log_row(
                            line,
                            rx_format,
                            show_timestamps,
                            &mono_font,
                            palette,
                        ));
                    } else {
                        rows.push(
                            div()
                                .h(px(SERIAL_LOG_ROW_HEIGHT))
                                .w_full()
                                .into_any_element(),
                        );
                    }
                }
                rows
            },
        )
        .size_full()
        .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::FitList)
        .track_scroll(&scroll_handle);

        div()
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .bg(palette.surface_bg)
            .px_1p5()
            .py_1()
            .child(list)
            .vertical_scrollbar(&scroll_handle)
            .into_any_element()
    }

    #[inline(never)]
    fn render_serial_send_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let primary = theme.primary;
        let muted_fg = theme.muted_foreground;
        let panel = &self.serial_panel;
        let sv = &self.serial_view;
        let connected = panel.state == SerialState::Connected;
        let tx_text_active = sv.tx_format == SerialFormat::Text;
        let tx_hex_active = sv.tx_format == SerialFormat::Hex;
        let current_nl = sv.tx_newline;
        let view = cx.entity();

        let newline_picker = Button::new("btn-serial-tx-newline")
            .outline()
            .xsmall()
            .compact()
            .dropdown_caret(true)
            .label(newline_short_label(current_nl))
            .tooltip(tr!(
                "devices.serial.tooltip_tx_newline",
                newline = newline_long_label(current_nl)
            ))
            .dropdown_menu_with_anchor(Anchor::TopLeft, move |mut menu, _, _| {
                menu = menu.item(PopupMenuItem::label(tr!("devices.serial.menu_tx_newline")));
                for nl in [
                    SerialNewline::None,
                    SerialNewline::Lf,
                    SerialNewline::Cr,
                    SerialNewline::CrLf,
                ] {
                    let v = view.clone();
                    menu = menu.item(
                        PopupMenuItem::new(newline_long_label(nl))
                            .checked(current_nl == nl)
                            .on_click(move |_, _, cx| {
                                v.update(cx, |wb, cx| wb.set_serial_tx_newline(nl, cx));
                            }),
                    );
                }
                menu
            });

        h_flex()
            .w_full()
            .gap_1()
            .px_2()
            .py(px(4.))
            .items_center()
            .border_t_1()
            .border_color(theme.border.opacity(0.8))
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(muted_fg)
                    .child(tr!("devices.serial.label_tx")),
            )
            .child(
                Button::new("btn-serial-tx-text")
                    .ghost()
                    .xsmall()
                    .compact()
                    .when(tx_text_active, |b| b.bg(primary.opacity(0.14)))
                    .label(tr!("devices.serial.format_text"))
                    .text_color(if tx_text_active { primary } else { muted_fg })
                    .tooltip(tr!("devices.serial.tooltip_tx_text"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.set_serial_tx_format(SerialFormat::Text, window, cx);
                    })),
            )
            .child(
                Button::new("btn-serial-tx-hex")
                    .ghost()
                    .xsmall()
                    .compact()
                    .when(tx_hex_active, |b| b.bg(primary.opacity(0.14)))
                    .label("HEX")
                    .text_color(if tx_hex_active { primary } else { muted_fg })
                    .tooltip(tr!("devices.serial.tooltip_tx_hex"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.set_serial_tx_format(SerialFormat::Hex, window, cx);
                    })),
            )
            .child(newline_picker)
            .child(
                div()
                    .flex_1()
                    .min_w(px(140.))
                    .child(Input::new(&sv.send_input).xsmall()),
            )
            .child(
                Button::new("btn-serial-send")
                    .primary()
                    .xsmall()
                    .compact()
                    .disabled(!connected || panel.sending)
                    .loading(panel.sending)
                    .label(tr!("devices.serial.action_send"))
                    .tooltip(if connected {
                        tr!("devices.serial.tooltip_send_connected")
                    } else {
                        tr!("devices.serial.tooltip_send_disconnected")
                    })
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.submit_serial_send(window, cx);
                    })),
            )
            .into_any_element()
    }
}

#[inline(never)]
fn render_serial_log_row(
    line: &SerialLogLine,
    format: SerialFormat,
    show_timestamps: bool,
    mono_font: &SharedString,
    palette: LogPalette,
) -> AnyElement {
    let (dir_label, dir_color) = match line.direction {
        SerialDirection::Rx => ("RX", palette.teal),
        SerialDirection::Tx => ("TX", palette.blue),
        SerialDirection::Marker => ("SYS", palette.warning),
    };
    let payload = SharedString::from(line.display(format).into_owned());
    let hover_bg = palette.hover_bg;

    h_flex()
        .w_full()
        .h(px(SERIAL_LOG_ROW_HEIGHT))
        .items_center()
        .gap(px(5.))
        .px_1p5()
        .rounded(px(3.))
        .hover(move |s| s.bg(hover_bg))
        .when(show_timestamps, |row| {
            row.child(
                div()
                    .w(px(88.))
                    .flex_shrink_0()
                    .font_family(mono_font.clone())
                    .font_weight(FontWeight::NORMAL)
                    .text_size(px(10.5))
                    .text_color(palette.muted)
                    .child(format_wall_hms_ms(line.timestamp.wall_time)),
            )
        })
        .child(
            div()
                .h(px(16.))
                .w(px(30.))
                .rounded_full()
                .bg(palette.badge_bg(dir_color))
                .border_1()
                .border_color(dir_color.opacity(0.18))
                .flex()
                .flex_shrink_0()
                .items_center()
                .justify_center()
                .font_family(mono_font.clone())
                .text_size(px(10.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(dir_color)
                .child(dir_label),
        )
        .child(
            div()
                .flex_shrink_0()
                .font_family(mono_font.clone())
                .font_weight(FontWeight::NORMAL)
                .text_size(px(11.))
                .text_color(palette.separator)
                .child("│"),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_size(px(11.5))
                .line_height(px(SERIAL_LOG_ROW_HEIGHT))
                .font_family(mono_font.clone())
                .font_weight(FontWeight::NORMAL)
                .text_color(palette.fg)
                .child(payload),
        )
        .into_any_element()
}

fn serial_state_label(state: SerialState) -> &'static str {
    match state {
        SerialState::Disconnected => tr!("devices.serial.state_disconnected"),
        SerialState::Connecting => tr!("devices.serial.state_connecting"),
        SerialState::Connected => tr!("devices.serial.state_connected"),
        SerialState::Closing => tr!("devices.serial.state_closing"),
        SerialState::Reconnecting => tr!("devices.serial.state_reconnecting"),
    }
}

fn port_short_label(port: &SerialPortInfo) -> String {
    match port.friendly_name.as_deref() {
        Some(name) if !name.is_empty() && !name.eq_ignore_ascii_case(&port.port_name) => {
            if name.contains(&port.port_name) {
                name.to_string()
            } else {
                format!("{} · {name}", port.port_name)
            }
        }
        _ => port.port_name.clone(),
    }
}

fn port_menu_label(port: &SerialPortInfo) -> String {
    let base = port_short_label(port);
    if port.device_id.is_empty() {
        base
    } else {
        format!("{base} ({})", port.device_id)
    }
}

fn parity_short_char(parity: &str) -> char {
    PARITY_OPTIONS
        .iter()
        .find(|&&(key, _)| key.eq_ignore_ascii_case(parity))
        .map_or('?', |&(_, ch)| ch)
}

fn parity_display_label(parity: &str) -> &'static str {
    if parity.eq_ignore_ascii_case("none") {
        tr!("devices.serial.parity_none")
    } else if parity.eq_ignore_ascii_case("odd") {
        tr!("devices.serial.parity_odd")
    } else if parity.eq_ignore_ascii_case("even") {
        tr!("devices.serial.parity_even")
    } else if parity.eq_ignore_ascii_case("mark") {
        tr!("devices.serial.parity_mark")
    } else if parity.eq_ignore_ascii_case("space") {
        tr!("devices.serial.parity_space")
    } else {
        tr!("devices.serial.parity_unknown")
    }
}

fn frame_format_tag(data_bits: u8, parity: &str, stop_bits: u8) -> String {
    format!("{data_bits}{}{stop_bits}", parity_short_char(parity))
}

fn newline_short_label(newline: SerialNewline) -> &'static str {
    match newline {
        SerialNewline::None => tr!("devices.serial.newline_none_short"),
        SerialNewline::Lf => "LF",
        SerialNewline::Cr => "CR",
        SerialNewline::CrLf => "CRLF",
    }
}

fn newline_long_label(newline: SerialNewline) -> &'static str {
    match newline {
        SerialNewline::None => tr!("devices.serial.newline_none_long"),
        SerialNewline::Lf => "LF (\\n)",
        SerialNewline::Cr => "CR (\\r)",
        SerialNewline::CrLf => "CRLF (\\r\\n)",
    }
}

fn format_wall_hms_ms(wall_time: SystemTime) -> String {
    let Ok(delta) = wall_time.duration_since(UNIX_EPOCH) else {
        return "--:--:--.---".to_string();
    };
    let secs = delta.as_secs() % 86_400;
    let hours = secs / 3_600;
    let mins = (secs % 3_600) / 60;
    let rem_secs = secs % 60;
    let millis = delta.subsec_millis();
    format!("{hours:02}:{mins:02}:{rem_secs:02}.{millis:03}Z")
}

fn format_byte_size(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    if bytes < 1024 {
        format!("{bytes} B")
    } else if (bytes as f64) < MIB {
        format!("{:.1} KiB", bytes as f64 / KIB)
    } else {
        format!("{:.2} MiB", bytes as f64 / MIB)
    }
}

fn sanitize_port_slug(port_name: Option<&str>) -> String {
    let Some(name) = port_name else {
        return "port".to_string();
    };
    let slug: String = name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        .collect();
    if slug.is_empty() {
        "port".to_string()
    } else {
        slug
    }
}

fn update_filtered_indices(
    log: &SerialLog,
    format: SerialFormat,
    keyword: &str,
    previous: &mut Option<SerialFilterCacheKey>,
    filtered: &mut Option<Rc<Vec<usize>>>,
) -> bool {
    if previous.as_ref().is_some_and(|key| {
        key.log_revision == log.revision() && key.rx_format == format && key.keyword == keyword
    }) {
        return false;
    }
    let key = SerialFilterCacheKey {
        log_revision: log.revision(),
        order_revision: log.order_revision(),
        evicted_lines: log.evicted_lines,
        line_count: log.lines().len(),
        open_lines: log.open_line_indices(),
        rx_format: format,
        keyword: keyword.to_string(),
    };
    if keyword.is_empty() {
        *filtered = None;
    } else if let Some(old) = previous.as_ref()
        && old.order_revision == key.order_revision
        && old.rx_format == format
        && old.keyword == keyword
        && let Some(indices) = filtered.as_mut()
    {
        let evicted = usize::try_from(key.evicted_lines - old.evicted_lines).unwrap_or(usize::MAX);
        let indices = Rc::make_mut(indices);
        if evicted != 0 {
            indices.retain_mut(|index| {
                if let Some(retained) = index.checked_sub(evicted) {
                    *index = retained;
                    true
                } else {
                    false
                }
            });
        }
        let keyword = match format {
            SerialFormat::Hex => keyword.to_ascii_uppercase(),
            SerialFormat::Text => keyword.to_string(),
        };
        // Sealing a partial UTF-8 suffix also changes its displayed text.
        for index in old
            .open_lines
            .into_iter()
            .flatten()
            .filter_map(|index| index.checked_sub(evicted))
        {
            let matches = log.lines()[index].display(format).contains(&keyword);
            match (indices.binary_search(&index), matches) {
                (Ok(position), false) => {
                    indices.remove(position);
                }
                (Err(position), true) => indices.insert(position, index),
                _ => {}
            }
        }
        let first_new = old.line_count.saturating_sub(evicted);
        indices.extend(
            log.lines()
                .iter()
                .enumerate()
                .skip(first_new)
                .filter_map(|(index, line)| {
                    line.display(format).contains(&keyword).then_some(index)
                }),
        );
    } else {
        *filtered = collect_filtered_indices(log, format, keyword).map(Rc::new);
    }
    *previous = Some(key);
    true
}

fn collect_filtered_indices(
    log: &SerialLog,
    format: SerialFormat,
    keyword: &str,
) -> Option<Vec<usize>> {
    if keyword.is_empty() {
        return None;
    }
    let keyword = match format {
        SerialFormat::Hex => keyword.to_ascii_uppercase(),
        SerialFormat::Text => keyword.to_string(),
    };
    Some(
        log.lines()
            .iter()
            .enumerate()
            .filter_map(|(index, line)| line.display(format).contains(&keyword).then_some(index))
            .collect(),
    )
}

fn resolve_paused_anchor_row(
    lines: &VecDeque<SerialLogLine>,
    filtered_indices: Option<&[usize]>,
    anchor: PausedAnchor,
) -> Option<usize> {
    match filtered_indices {
        Some(indices) => {
            if indices.is_empty() {
                return None;
            }
            if let Some(pos) = indices.iter().position(|&line_ix| {
                lines
                    .get(line_ix)
                    .is_some_and(|line| line.id == anchor.line_id)
            }) {
                return Some(pos);
            }
            let pos = indices.partition_point(|&line_ix| {
                lines
                    .get(line_ix)
                    .is_some_and(|line| line.timestamp.monotonic < anchor.monotonic)
            });
            Some(pos.min(indices.len() - 1))
        }
        None => {
            if lines.is_empty() {
                return None;
            }
            if let Some(pos) = lines.iter().position(|line| line.id == anchor.line_id) {
                return Some(pos);
            }
            let pos = lines.partition_point(|line| line.timestamp.monotonic < anchor.monotonic);
            Some(pos.min(lines.len() - 1))
        }
    }
}

fn current_unix_ms_local() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use pinara_core::serial_log::{MAX_LOG_BYTES, SEGMENT_BYTES, SerialTimestamp};

    use super::*;

    fn ts(base: Instant, ms: u64) -> SerialTimestamp {
        SerialTimestamp {
            monotonic: base + Duration::from_millis(ms),
            wall_time: UNIX_EPOCH + Duration::from_millis(ms),
        }
    }

    #[derive(Default)]
    struct FilterCache {
        key: Option<SerialFilterCacheKey>,
        indices: Option<Rc<Vec<usize>>>,
    }

    impl FilterCache {
        fn check(&mut self, log: &SerialLog, format: SerialFormat, keyword: &str) -> bool {
            let changed =
                update_filtered_indices(log, format, keyword, &mut self.key, &mut self.indices);
            let actual: Vec<_> = match &self.indices {
                Some(indices) => indices.iter().map(|&index| log.lines()[index].id).collect(),
                None => log.lines().iter().map(|line| line.id).collect(),
            };
            let expected: Vec<_> = log.filtered(format, keyword).map(|line| line.id).collect();
            assert_eq!(actual, expected);
            changed
        }
    }

    #[test]
    fn incremental_filter_rechecks_both_open_streams_and_skips_unchanged_history() {
        let base = Instant::now();
        let mut log = SerialLog::default();
        let mut cache = FilterCache::default();
        log.push(SerialDirection::Rx, ts(base, 10), b"hel");
        log.push(SerialDirection::Tx, ts(base, 20), b"hel");
        cache.check(&log, SerialFormat::Text, "hello");
        log.push(SerialDirection::Rx, ts(base, 30), b"lo\n");
        log.push(SerialDirection::Tx, ts(base, 40), b"lo\nhello again\n");
        cache.check(&log, SerialFormat::Text, "hello");
        assert_eq!(cache.indices.as_deref().unwrap().as_slice(), [0, 1, 2]);
        let snapshot = cache.indices.as_ref().unwrap().clone();
        assert!(!cache.check(&log, SerialFormat::Text, "hello"));
        assert!(Rc::ptr_eq(&snapshot, cache.indices.as_ref().unwrap()));
        log.push(SerialDirection::Rx, ts(base, 50), b"ordinary\nhello\n");
        cache.check(&log, SerialFormat::Text, "hello");
        assert_eq!(snapshot.as_slice(), [0, 1, 2]);
        cache.check(&log, SerialFormat::Hex, "6c 6f");
        cache.check(&log, SerialFormat::Text, "");
        assert!(cache.indices.is_none());
    }

    #[test]
    fn incremental_filter_handles_utf8_sealing_gaps_markers_and_clear() {
        let base = Instant::now();
        let mut log = SerialLog::default();
        let mut cache = FilterCache::default();
        log.push(SerialDirection::Rx, ts(base, 10), b"\xe4");
        cache.check(&log, SerialFormat::Text, "�");
        log.finish_stream();
        cache.check(&log, SerialFormat::Text, "�");
        assert_eq!(cache.indices.as_deref().unwrap().as_slice(), [0]);
        log.push(SerialDirection::Rx, ts(base, 20), b"\xe4");
        cache.check(&log, SerialFormat::Text, "�");
        log.record_gap(9);
        cache.check(&log, SerialFormat::Text, "�");
        log.push(SerialDirection::Tx, ts(base, 30), b"\xe4");
        cache.check(&log, SerialFormat::Text, "�");
        log.push_marker(ts(base, 40), "boundary");
        cache.check(&log, SerialFormat::Text, "�");
        log.push_marker(ts(base, 25), "boundary");
        cache.check(&log, SerialFormat::Text, "�");
        assert_eq!(cache.indices.as_deref().unwrap().as_slice(), [0, 1, 3]);
        assert_eq!(log.missing_bytes, 9);
        log.clear();
        log.push(SerialDirection::Rx, ts(base, 40), b"fresh\n");
        cache.check(&log, SerialFormat::Text, "�");
        assert!(cache.indices.as_ref().unwrap().is_empty());
    }

    #[test]
    fn incremental_filter_handles_prefix_eviction_and_late_insertion_at_capacity() {
        let base = Instant::now();
        let mut log = SerialLog::default();
        let mut cache = FilterCache::default();
        let row = [vec![b'a'; SEGMENT_BYTES - 1], vec![b'\n']].concat();
        log.push(SerialDirection::Rx, ts(base, 10), b"a");
        cache.check(&log, SerialFormat::Text, "a");
        for step in 0..MAX_LOG_BYTES / SEGMENT_BYTES {
            log.push(SerialDirection::Tx, ts(base, 20 + step as u64), &row);
        }
        cache.check(&log, SerialFormat::Text, "a");
        let first_retained = log.lines()[0].id;
        log.push_marker(ts(base, 1), "a late boundary");
        assert_eq!(log.lines()[0].id, first_retained);
        assert_eq!(log.evicted_lines, 2);
        cache.check(&log, SerialFormat::Text, "a");
        log.push(SerialDirection::Rx, ts(base, 3000), b"a\n");
        cache.check(&log, SerialFormat::Text, "a");
        log.push(SerialDirection::Tx, ts(base, 1), b"a late\n");
        cache.check(&log, SerialFormat::Text, "a");
        log.push_marker(ts(base, 4000), "boundary");
        cache.check(&log, SerialFormat::Text, "a");
        assert!(log.evicted_lines > 0);
    }

    #[test]
    fn non_tail_rx_continuation_invalidates_filter_cache_via_revision() {
        let base = Instant::now();
        let mut log = SerialLog::default();
        log.push(SerialDirection::Rx, ts(base, 10), b"hel");
        log.push(SerialDirection::Tx, ts(base, 20), b"ping\n");
        let rev_before = log.revision();
        assert_eq!(
            collect_filtered_indices(&log, SerialFormat::Text, "hello"),
            Some(Vec::new())
        );

        // Continue the open RX line at index 0 while TX remains the tail line at index 1.
        log.push(SerialDirection::Rx, ts(base, 30), b"lo\n");
        assert_ne!(log.revision(), rev_before);
        assert_eq!(
            collect_filtered_indices(&log, SerialFormat::Text, "hello"),
            Some(vec![0])
        );
        // HEX matching delegates to SerialLog::filtered (case-insensitive hex).
        assert_eq!(
            collect_filtered_indices(&log, SerialFormat::Hex, "6c 6f"),
            Some(vec![0])
        );
    }

    #[test]
    fn paused_anchor_tracks_exact_id_across_out_of_order_monotonic_insertions() {
        let base = Instant::now();
        let mut log = SerialLog::default();
        log.push(SerialDirection::Rx, ts(base, 10), b"first\n");
        log.push(SerialDirection::Rx, ts(base, 30), b"target\n");

        let target_line = &log.lines()[1];
        let anchor = PausedAnchor {
            line_id: target_line.id,
            monotonic: target_line.timestamp.monotonic,
        };

        // Insert an out-of-order late TX row before the paused anchor so IDs become [0, 2, 1].
        log.push(SerialDirection::Tx, ts(base, 20), b"late-target\n");
        let ids: Vec<u64> = log.lines().iter().map(|line| line.id).collect();
        assert_eq!(ids, vec![0, 2, 1]);

        assert_eq!(
            resolve_paused_anchor_row(log.lines(), None, anchor),
            Some(2)
        );

        let filtered = collect_filtered_indices(&log, SerialFormat::Text, "target")
            .expect("non-empty keyword produces filtered indices");
        assert_eq!(filtered, vec![1, 2]);
        assert_eq!(
            resolve_paused_anchor_row(log.lines(), Some(&filtered), anchor),
            Some(1)
        );
    }

    #[test]
    fn paused_anchor_survives_prefix_eviction_and_falls_back_when_anchor_evicted() {
        let base = Instant::now();
        let mut log = SerialLog::default();
        let mut early = vec![b'E'; SEGMENT_BYTES - 1];
        early.push(b'\n');
        let mut filler = vec![b'A'; SEGMENT_BYTES - 1];
        filler.push(b'\n');

        // Seed a full-segment early row plus an out-of-order late row before our anchor.
        log.push(SerialDirection::Rx, ts(base, 10), &early);
        log.push(SerialDirection::Rx, ts(base, 30), b"anchor-row\n");
        log.push(SerialDirection::Tx, ts(base, 20), b"late-before-anchor\n");
        let anchor_line = log
            .lines()
            .iter()
            .find(|line| line.display(SerialFormat::Text) == "anchor-row")
            .expect("anchor row present");
        let anchor = PausedAnchor {
            line_id: anchor_line.id,
            monotonic: anchor_line.timestamp.monotonic,
        };

        // Push (cap - 1) full segments so only the 4096-byte prefix row is evicted while
        // `late-before-anchor` (id=2) and `anchor-row` (id=1) survive out of ID order.
        let prefix_evict_pushes = (MAX_LOG_BYTES / SEGMENT_BYTES) - 1;
        for step in 0..prefix_evict_pushes {
            log.push(SerialDirection::Rx, ts(base, 100 + step as u64), &filler);
        }
        assert_eq!(log.evicted_lines, 1);
        assert_eq!(log.lines()[0].id, 2);
        assert_eq!(log.lines()[1].id, 1);
        assert_eq!(
            resolve_paused_anchor_row(log.lines(), None, anchor),
            Some(1)
        );

        // Push 4 more full segments so the anchor row itself is evicted.
        for step in 0..4u64 {
            log.push(
                SerialDirection::Rx,
                ts(base, 100 + prefix_evict_pushes as u64 + step),
                &filler,
            );
        }
        assert!(log.lines().iter().all(|line| line.id != anchor.line_id));
        // Fallback lands cleanly on index 0 (earliest surviving row after anchor.monotonic).
        assert_eq!(
            resolve_paused_anchor_row(log.lines(), None, anchor),
            Some(0)
        );
    }
}
