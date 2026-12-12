//! Focused GPUI terminal canvas surface: capture-phase keyboard/Tab handling, IME preedit/commit,
//! double/triple/shift mouse selection, Ctrl+Click link navigation, search highlights, cursor
//! shapes (`Bar`/`Block`/`Underline`), interactive scrollbar, and floating scroll-to-bottom pill.

use std::ops::Range;

use gpui_kit::component::{ActiveTheme as _, h_flex, menu::ContextMenuExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, BorderStyle, Bounds, ClipboardItem, Context, DecorationRun, ElementInputHandler,
    EntityInputHandler, FocusHandle, Focusable, Font, Global, Hsla, InteractiveElement as _,
    IntoElement, KeyBinding, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, NoAction, ParentElement as _, Pixels, Point, Render, ScrollDelta, ScrollEvent,
    SharedString, StatefulInteractiveElement as _, StrikethroughStyle, Styled as _, TextAlign,
    TextRun, UTF16Selection, UnderlineStyle, WeakEntity, Window, canvas, div, fill, point, px,
    quad, rgb, size, transparent_black,
};
use pinara_core::settings::TerminalCursorStyle;
use pinara_core::{
    CellFlags, TerminalColor, TerminalCursorShape, TerminalDetectedLink, TerminalKey,
    TerminalKeyMods, TerminalModes, TerminalPoint, TerminalSearchMatch, TerminalSelection,
    TerminalSize, encode_terminal_key, tr,
};

use crate::app::PinaraWorkbench;
use crate::panels::terminal::chrome::build_terminal_surface_context_menu;
use crate::panels::terminal::typography::{TerminalTypography, align_ascii_clusters, styled_font};

pub const SURFACE_PAD_X: f32 = 10.0;
pub const SURFACE_PAD_Y: f32 = 6.0;

const SCROLLBAR_THUMB_WIDTH: f32 = 6.0;
const SCROLLBAR_HIT_TRACK_WIDTH: f32 = 10.0;
const SCROLLBAR_MARGIN_Y: f32 = 6.0;
const SCROLLBAR_RIGHT_INSET: f32 = 3.0;

#[derive(Clone, Copy)]
struct ScrollbarMetrics {
    thumb_bounds: Bounds<Pixels>,
    track_top: f32,
    travel: f32,
}

fn compute_scrollbar_metrics(
    bounds: Bounds<Pixels>,
    scrollback_len: usize,
    visible_rows: usize,
    scroll_offset: usize,
) -> Option<ScrollbarMetrics> {
    if scrollback_len == 0 {
        return None;
    }
    let total_lines = (scrollback_len + visible_rows).max(1) as f32;
    let track_h = (f32::from(bounds.size.height) - SCROLLBAR_MARGIN_Y * 2.0).max(18.0);
    let thumb_h = ((visible_rows.max(1) as f32 / total_lines) * track_h)
        .clamp(22.0_f32.min(track_h), track_h);
    let travel = (track_h - thumb_h).max(0.0);
    let clamped_offset = scroll_offset.min(scrollback_len);
    let ratio = 1.0 - (clamped_offset as f32 / scrollback_len.max(1) as f32);
    let track_top = f32::from(bounds.origin.y) + SCROLLBAR_MARGIN_Y;
    let thumb_y = track_top + ratio * travel;
    let thumb_x = f32::from(bounds.right()) - SCROLLBAR_THUMB_WIDTH - SCROLLBAR_RIGHT_INSET;
    Some(ScrollbarMetrics {
        thumb_bounds: Bounds::new(
            point(px(thumb_x), px(thumb_y)),
            size(px(SCROLLBAR_THUMB_WIDTH), px(thumb_h)),
        ),
        track_top,
        travel,
    })
}

fn resolve_effective_cursor_shape(
    modes: TerminalModes,
    configured: TerminalCursorStyle,
) -> TerminalCursorShape {
    if modes.cursor_shape_explicit {
        modes.cursor_shape
    } else {
        match configured {
            TerminalCursorStyle::Bar => TerminalCursorShape::Bar,
            TerminalCursorStyle::Block => TerminalCursorShape::Block,
            TerminalCursorStyle::Underline => TerminalCursorShape::Underline,
        }
    }
}

/// Focused GPUI surface view rendering the active terminal grid and handling keyboard, IME, and mouse.
pub struct TerminalSurfaceView {
    tab_id: u64,
    workbench: WeakEntity<PinaraWorkbench>,
    focus_handle: FocusHandle,
    ime_marked: String,
    last_bounds: Bounds<Pixels>,
    cell_width: Pixels,
    line_height: Pixels,
    /// Painted cursor origin relative to `last_bounds.origin`, in grid coordinates converted to pixels.
    last_cursor_offset: Point<Pixels>,
    dragging_selection: bool,
    dragging_scrollbar: bool,
    scrollbar_grab_offset: f32,
    hovered_scrollbar: bool,
    hovered_link: Option<TerminalDetectedLink>,
    scroll_accum: f32,
    #[cfg(test)]
    pub(crate) sent_inputs: Vec<Vec<u8>>,
}

const TERMINAL_KEY_CONTEXT: &str = "TerminalSurface";

struct TerminalKeymapInstalled;
impl Global for TerminalKeymapInstalled {}

fn ensure_terminal_keymap_installed(cx: &mut App) {
    if cx.has_global::<TerminalKeymapInstalled>() {
        return;
    }
    cx.set_global(TerminalKeymapInstalled);
    // Suppress `gpui_base::Root` (`Tab`, `TabPrev`, `Copy`) and editor-scoped global bindings
    // whenever `TerminalSurfaceView` holds focus so GPUI's pre-capture action phase never steals
    // `Tab`, `Shift+Tab`, `Ctrl+C`, `Ctrl+PageUp/Down`, or shell control keys before
    // `.capture_key_down` runs.
    cx.bind_keys([
        KeyBinding::new("tab", NoAction, Some(TERMINAL_KEY_CONTEXT)),
        KeyBinding::new("shift-tab", NoAction, Some(TERMINAL_KEY_CONTEXT)),
        KeyBinding::new("ctrl-c", NoAction, Some(TERMINAL_KEY_CONTEXT)),
        KeyBinding::new("ctrl-pagedown", NoAction, Some(TERMINAL_KEY_CONTEXT)),
        KeyBinding::new("ctrl-pageup", NoAction, Some(TERMINAL_KEY_CONTEXT)),
        KeyBinding::new("ctrl-w", NoAction, Some(TERMINAL_KEY_CONTEXT)),
        KeyBinding::new("ctrl-n", NoAction, Some(TERMINAL_KEY_CONTEXT)),
        KeyBinding::new("ctrl-o", NoAction, Some(TERMINAL_KEY_CONTEXT)),
        KeyBinding::new("ctrl-s", NoAction, Some(TERMINAL_KEY_CONTEXT)),
        KeyBinding::new("ctrl-b", NoAction, Some(TERMINAL_KEY_CONTEXT)),
        KeyBinding::new("ctrl-f", NoAction, Some(TERMINAL_KEY_CONTEXT)),
        KeyBinding::new("ctrl-h", NoAction, Some(TERMINAL_KEY_CONTEXT)),
        KeyBinding::new("ctrl-g", NoAction, Some(TERMINAL_KEY_CONTEXT)),
        KeyBinding::new("ctrl-shift-r", NoAction, Some(TERMINAL_KEY_CONTEXT)),
        KeyBinding::new("ctrl-shift-s", NoAction, Some(TERMINAL_KEY_CONTEXT)),
        KeyBinding::new("f8", NoAction, Some(TERMINAL_KEY_CONTEXT)),
        KeyBinding::new("shift-f8", NoAction, Some(TERMINAL_KEY_CONTEXT)),
        KeyBinding::new("f9", NoAction, Some(TERMINAL_KEY_CONTEXT)),
        KeyBinding::new("f12", NoAction, Some(TERMINAL_KEY_CONTEXT)),
        KeyBinding::new("shift-f12", NoAction, Some(TERMINAL_KEY_CONTEXT)),
    ]);
}

impl TerminalSurfaceView {
    pub fn new(
        tab_id: u64,
        focus_handle: FocusHandle,
        workbench: WeakEntity<PinaraWorkbench>,
        cx: &mut Context<Self>,
    ) -> Self {
        ensure_terminal_keymap_installed(cx);
        Self {
            workbench,
            tab_id,
            focus_handle,
            ime_marked: String::new(),
            last_bounds: Bounds::default(),
            cell_width: px(7.5),
            line_height: px(19.0),
            last_cursor_offset: point(px(SURFACE_PAD_X), px(SURFACE_PAD_Y)),
            dragging_selection: false,
            dragging_scrollbar: false,
            scrollbar_grab_offset: 0.0,
            hovered_scrollbar: false,
            hovered_link: None,
            scroll_accum: 0.0,
            #[cfg(test)]
            sent_inputs: Vec::new(),
        }
    }

    #[cfg(test)]
    pub fn focus_handle(&self) -> FocusHandle {
        self.focus_handle.clone()
    }

    #[cfg(test)]
    pub(crate) fn cell_center_pixel(&self, visible_row: usize, col: usize) -> Point<Pixels> {
        point(
            self.last_bounds.origin.x + px(SURFACE_PAD_X) + self.cell_width * (col as f32 + 0.5),
            self.last_bounds.origin.y
                + px(SURFACE_PAD_Y)
                + self.line_height * (visible_row as f32 + 0.5),
        )
    }

    /// Maps a window pixel coordinate to a terminal `(abs_line, col)` cell coordinate.
    /// When `clamp_inside_cols` is `true`, clamps `col` to `0..cols - 1` (for link/word lookup);
    /// when `false`, clamps `col` to `0..=cols` (for drag selection past end of row).
    pub(crate) fn point_to_terminal_cell(
        &self,
        pos: Point<Pixels>,
        wb: &PinaraWorkbench,
        clamp_inside_cols: bool,
    ) -> Option<TerminalPoint> {
        let tab = wb.terminal_panel.tab(self.tab_id)?;
        let rel_x = (f32::from(pos.x - self.last_bounds.origin.x) - SURFACE_PAD_X).max(0.0);
        let rel_y = (f32::from(pos.y - self.last_bounds.origin.y) - SURFACE_PAD_Y).max(0.0);
        let cw = f32::from(self.cell_width).max(1.0);
        let lh = f32::from(self.line_height).max(1.0);
        let col = (rel_x / cw).floor() as usize;
        let row = (rel_y / lh).floor() as usize;
        let clamped_row = row.min(tab.screen.rows().saturating_sub(1));
        let max_col = if clamp_inside_cols {
            tab.screen.cols().saturating_sub(1)
        } else {
            tab.screen.cols()
        };
        let clamped_col = col.min(max_col);
        let line = tab.top_visible_line() + clamped_row;
        Some(TerminalPoint {
            line,
            col: clamped_col,
        })
    }

    fn is_in_scrollbar_track(&self, pos: Point<Pixels>, scrollback_len: usize) -> bool {
        if scrollback_len == 0 || self.last_bounds.size.width <= px(0.0) {
            return false;
        }
        pos.x >= self.last_bounds.right() - px(SCROLLBAR_HIT_TRACK_WIDTH)
            && pos.x <= self.last_bounds.right()
            && pos.y >= self.last_bounds.top()
            && pos.y <= self.last_bounds.bottom()
    }

    fn scrub_scrollbar_to_y(&self, mouse_y: Pixels, grab_offset: f32, cx: &mut Context<Self>) {
        let state = self
            .workbench
            .read_with(cx, |wb, _| {
                let tab = wb.terminal_panel.tab(self.tab_id)?;
                Some((
                    tab.screen.scrollback_len(),
                    tab.screen.rows(),
                    tab.scroll_offset,
                ))
            })
            .ok()
            .flatten();
        let Some((scrollback_len, visible_rows, cur_offset)) = state else {
            return;
        };
        let Some(metrics) =
            compute_scrollbar_metrics(self.last_bounds, scrollback_len, visible_rows, cur_offset)
        else {
            return;
        };
        let target_offset = if metrics.travel <= 0.5 {
            0
        } else {
            let desired_thumb_top =
                (f32::from(mouse_y) - grab_offset - metrics.track_top).clamp(0.0, metrics.travel);
            let ratio = desired_thumb_top / metrics.travel;
            (((1.0 - ratio) * scrollback_len as f32).round() as usize).min(scrollback_len)
        };
        let _ = self.workbench.update(cx, |wb, cx| {
            wb.set_active_terminal_scroll_offset(target_offset, cx);
        });
    }

    fn send_input_bytes(&mut self, bytes: Vec<u8>, cx: &mut Context<Self>) {
        if bytes.is_empty() {
            return;
        }
        #[cfg(test)]
        self.sent_inputs.push(bytes.clone());
        let _ = self.workbench.update(cx, |wb, cx| {
            if wb.terminal_panel.active_tab_id == Some(self.tab_id) {
                wb.send_active_terminal_input(bytes, cx);
            }
        });
    }

    /// Capture-phase key handler so `Tab` and `Shift+Tab` (and `Ctrl+C`, `Ctrl+PageUp/Down`, etc.)
    /// are intercepted BEFORE `gpui_base::Root`'s global `Tab` / `TabPrev` / `Copy` actions fire.
    fn handle_capture_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.focus_handle.is_focused(window) {
            return;
        }

        // While IME composition is active, let the OS IME handle navigation/editing keys.
        if !self.ime_marked.is_empty() {
            return;
        }

        let ks = &event.keystroke;
        let mods = TerminalKeyMods {
            shift: ks.modifiers.shift,
            alt: ks.modifiers.alt,
            ctrl: ks.modifiers.control,
        };

        // Keep global terminal toggle / new-tab / settings shortcuts working even when terminal has focus.
        if mods.ctrl
            && !mods.alt
            && (ks.key == "`" || ks.key == "," || (mods.shift && ks.key.eq_ignore_ascii_case("l")))
        {
            return;
        }

        // Let Shift+F10 open the terminal context menu when right-click menu is enabled.
        let right_click_menu_enabled = self
            .workbench
            .read_with(cx, |wb, _| wb.settings_ui.config.terminal_right_click_menu)
            .unwrap_or(true);
        if right_click_menu_enabled && mods.shift && !mods.ctrl && !mods.alt && ks.key == "f10" {
            return;
        }

        if !mods.ctrl && !mods.alt && !mods.shift && ks.key == "enter" {
            let restarted = self
                .workbench
                .update(cx, |wb, cx| {
                    if wb
                        .terminal_panel
                        .tab(self.tab_id)
                        .is_some_and(|t| t.exited_code.is_some() || t.error_message.is_some())
                    {
                        wb.restart_terminal_tab(self.tab_id, window, cx);
                        true
                    } else {
                        false
                    }
                })
                .unwrap_or(false);
            if restarted {
                cx.stop_propagation();
                return;
            }
        }

        // Ctrl+Shift+C or Ctrl+Insert -> Copy selection
        if (mods.ctrl && mods.shift && !mods.alt && ks.key.eq_ignore_ascii_case("c"))
            || (mods.ctrl && !mods.shift && !mods.alt && ks.key == "insert")
        {
            let _ = self.workbench.update(cx, |wb, cx| {
                wb.copy_active_terminal_selection(true, cx);
            });
            cx.stop_propagation();
            return;
        }

        // Ctrl+V / Ctrl+Shift+V / Shift+Insert -> Paste clipboard
        if (mods.ctrl && !mods.alt && ks.key.eq_ignore_ascii_case("v"))
            || (mods.shift && !mods.ctrl && !mods.alt && ks.key == "insert")
        {
            let _ = self.workbench.update(cx, |wb, cx| {
                wb.paste_clipboard_into_active_terminal(cx);
            });
            cx.stop_propagation();
            return;
        }

        // Ctrl+C -> Copy if selection non-empty, else send 0x03 (SIGINT)
        if mods.ctrl && !mods.shift && !mods.alt && ks.key.eq_ignore_ascii_case("c") {
            let copied = self
                .workbench
                .update(cx, |wb, cx| wb.copy_active_terminal_selection(true, cx))
                .unwrap_or(false);
            if !copied {
                self.send_input_bytes(vec![0x03], cx);
            }
            cx.stop_propagation();
            return;
        }

        // Ctrl+Shift+A -> Select all
        if mods.ctrl && mods.shift && !mods.alt && ks.key.eq_ignore_ascii_case("a") {
            let _ = self.workbench.update(cx, |wb, cx| {
                wb.select_all_active_terminal(cx);
            });
            cx.stop_propagation();
            return;
        }

        // Ctrl+Shift+F -> Open & focus inline Terminal Find bar
        if mods.ctrl && mods.shift && !mods.alt && ks.key.eq_ignore_ascii_case("f") {
            let _ = self.workbench.update(cx, |wb, cx| {
                wb.open_terminal_find_bar(window, cx);
            });
            cx.stop_propagation();
            return;
        }

        // Ctrl+K -> Clear active terminal
        if mods.ctrl && !mods.shift && !mods.alt && ks.key.eq_ignore_ascii_case("k") {
            let _ = self.workbench.update(cx, |wb, cx| {
                wb.clear_active_terminal(cx);
            });
            cx.stop_propagation();
            return;
        }

        // Ctrl+Shift+W -> Close active terminal tab
        if mods.ctrl && mods.shift && !mods.alt && ks.key.eq_ignore_ascii_case("w") {
            let _ = self.workbench.update(cx, |wb, cx| {
                wb.close_active_terminal_tab(window, cx);
            });
            cx.stop_propagation();
            return;
        }

        // Ctrl+PageUp / Ctrl+PageDown -> Switch to previous / next terminal tab
        if mods.ctrl && !mods.shift && !mods.alt && (ks.key == "pageup" || ks.key == "pagedown") {
            let is_prev = ks.key == "pageup";
            let _ = self.workbench.update(cx, |wb, cx| {
                if is_prev {
                    wb.select_prev_terminal_tab(window, cx);
                } else {
                    wb.select_next_terminal_tab(window, cx);
                }
            });
            cx.stop_propagation();
            return;
        }

        // Shift+PageUp / Shift+PageDown / Shift+Home / Shift+End -> Scroll scrollback locally
        if mods.shift && !mods.ctrl && !mods.alt {
            match ks.key.as_str() {
                "pageup" | "pagedown" => {
                    let page_rows = self
                        .workbench
                        .read_with(cx, |wb, _| {
                            wb.terminal_panel
                                .active_tab()
                                .map(|t| t.screen.rows().saturating_sub(1).max(1) as isize)
                                .unwrap_or(10)
                        })
                        .unwrap_or(10);
                    let delta = if ks.key == "pageup" {
                        page_rows
                    } else {
                        -page_rows
                    };
                    let _ = self.workbench.update(cx, |wb, cx| {
                        wb.scroll_active_terminal(delta, cx);
                    });
                    cx.stop_propagation();
                    return;
                }
                "home" => {
                    let _ = self.workbench.update(cx, |wb, cx| {
                        wb.scroll_active_terminal_to_top(cx);
                    });
                    cx.stop_propagation();
                    return;
                }
                "end" => {
                    let _ = self.workbench.update(cx, |wb, cx| {
                        wb.scroll_active_terminal_to_bottom(cx);
                    });
                    cx.stop_propagation();
                    return;
                }
                _ => {}
            }
        }

        // Escape -> If selection is non-empty, clear selection; else send 0x1b to PTY.
        if !mods.ctrl && !mods.shift && !mods.alt && ks.key == "escape" {
            let cleared = self
                .workbench
                .update(cx, |wb, cx| wb.clear_active_terminal_selection(cx))
                .unwrap_or(false);
            if !cleared {
                self.send_input_bytes(vec![0x1b], cx);
            }
            cx.stop_propagation();
            return;
        }

        let modes = self
            .workbench
            .read_with(cx, |wb, _| {
                wb.terminal_panel
                    .active_tab()
                    .map(|t| t.screen.modes())
                    .unwrap_or_default()
            })
            .unwrap_or_default();

        let special_key = match ks.key.as_str() {
            "enter" => Some(TerminalKey::Enter),
            "tab" => Some(TerminalKey::Tab),
            "backspace" => Some(TerminalKey::Backspace),
            "escape" => Some(TerminalKey::Escape),
            "up" => Some(TerminalKey::Up),
            "down" => Some(TerminalKey::Down),
            "left" => Some(TerminalKey::Left),
            "right" => Some(TerminalKey::Right),
            "home" => Some(TerminalKey::Home),
            "end" => Some(TerminalKey::End),
            "pageup" => Some(TerminalKey::PageUp),
            "pagedown" => Some(TerminalKey::PageDown),
            "insert" => Some(TerminalKey::Insert),
            "delete" => Some(TerminalKey::Delete),
            "f1" => Some(TerminalKey::F(1)),
            "f2" => Some(TerminalKey::F(2)),
            "f3" => Some(TerminalKey::F(3)),
            "f4" => Some(TerminalKey::F(4)),
            "f5" => Some(TerminalKey::F(5)),
            "f6" => Some(TerminalKey::F(6)),
            "f7" => Some(TerminalKey::F(7)),
            "f8" => Some(TerminalKey::F(8)),
            "f9" => Some(TerminalKey::F(9)),
            "f10" => Some(TerminalKey::F(10)),
            "f11" => Some(TerminalKey::F(11)),
            "f12" => Some(TerminalKey::F(12)),
            _ => None,
        };

        if let Some(key) = special_key {
            let bytes = encode_terminal_key(key, mods, modes);
            if !bytes.is_empty() {
                self.send_input_bytes(bytes, cx);
            }
            // Always stop propagation for special keys (especially Tab / Shift+Tab) so focus
            // never escapes TerminalSurfaceView via global focus navigation.
            cx.stop_propagation();
            return;
        }

        // Ctrl+<char> or Alt+<char> combinations
        if mods.ctrl || mods.alt {
            let ch = ks
                .key_char
                .as_deref()
                .and_then(|s| s.chars().next())
                .or_else(|| {
                    (ks.key.chars().count() == 1)
                        .then(|| ks.key.chars().next())
                        .flatten()
                });
            if let Some(c) = ch {
                let bytes = encode_terminal_key(TerminalKey::Char(c), mods, modes);
                if !bytes.is_empty() {
                    self.send_input_bytes(bytes, cx);
                    cx.stop_propagation();
                }
            }
        }
        // Plain printable keys (no Ctrl/Alt) fall through to `EntityInputHandler::replace_text_in_range`
        // so both ASCII typing and Chinese/CJK IME composition work seamlessly without double-input.
    }
}

impl Focusable for TerminalSurfaceView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EntityInputHandler for TerminalSurfaceView {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let units: Vec<u16> = self.ime_marked.encode_utf16().collect();
        let len = units.len();
        let start = range_utf16.start.min(len);
        let end = range_utf16.end.min(len);
        *adjusted_range = Some(start..end);
        Some(String::from_utf16_lossy(&units[start..end]))
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let len = self.ime_marked.encode_utf16().count();
        Some(UTF16Selection {
            range: len..len,
            reversed: false,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        if self.ime_marked.is_empty() {
            None
        } else {
            Some(0..self.ime_marked.encode_utf16().count())
        }
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if !self.ime_marked.is_empty() {
            self.ime_marked.clear();
            cx.notify();
        }
    }

    fn replace_text_in_range(
        &mut self,
        _range_utf16: Option<Range<usize>>,
        text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ime_marked.clear();
        if !text.is_empty() {
            let normalized = text.replace("\r\n", "\r").replace('\n', "\r");
            self.send_input_bytes(normalized.into_bytes(), cx);
        }
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _range_utf16: Option<Range<usize>>,
        new_text: &str,
        _new_selected_range: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ime_marked = new_text.to_string();
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        _range_utf16: Range<usize>,
        element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let x = element_bounds.origin.x + self.last_cursor_offset.x;
        let y = element_bounds.origin.y + self.last_cursor_offset.y;
        Some(Bounds {
            origin: point(x, y),
            size: size(self.cell_width.max(px(2.0)), self.line_height),
        })
    }

    fn character_index_for_point(
        &mut self,
        _point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        Some(self.ime_marked.encode_utf16().count())
    }

    fn paste(&mut self, item: ClipboardItem, _window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = item.text() {
            let _ = self.workbench.update(cx, |wb, cx| {
                wb.paste_text_into_active_terminal(&text, cx);
            });
        }
    }
}

impl Render for TerminalSurfaceView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tab_id = self.tab_id;
        let is_focused = self.focus_handle.is_focused(window);
        let theme = cx.theme();
        let is_dark = theme.is_dark();
        let bg_color = theme.background;
        let default_fg = theme.foreground;
        let selection_bg: Hsla = if is_dark {
            rgb(0x264f78).into()
        } else {
            rgb(0xc8e1ff).into()
        };
        let match_bg: Hsla = if is_dark {
            Hsla::from(rgb(0xd29922)).opacity(0.28)
        } else {
            Hsla::from(rgb(0xf59e0b)).opacity(0.24)
        };
        let active_match_bg: Hsla = if is_dark {
            Hsla::from(rgb(0xe3b341)).opacity(0.46)
        } else {
            Hsla::from(rgb(0xfbbf24)).opacity(0.48)
        };
        let active_match_border: Hsla = if is_dark {
            rgb(0xf0b72f).into()
        } else {
            rgb(0xd97706).into()
        };
        let cursor_color = default_fg;
        let popover_bg: Hsla = theme.popover;
        let border_color: Hsla = theme.border;
        let fg_color: Hsla = theme.foreground;
        let accent_hover_bg: Hsla = theme.accent;
        let (typography, cursor_style_setting, right_click_menu_enabled, active_scroll_offset) =
            self.workbench
                .read_with(cx, |wb, _| {
                    let cfg = &wb.settings_ui.config;
                    let scroll_offset = wb
                        .terminal_panel
                        .tab(tab_id)
                        .map(|t| t.scroll_offset)
                        .unwrap_or(0);
                    (
                        TerminalTypography::from_settings(cfg),
                        cfg.terminal_cursor_style,
                        cfg.terminal_right_click_menu,
                        scroll_offset,
                    )
                })
                .unwrap_or_else(|_| {
                    (
                        TerminalTypography::from_settings(&pinara_core::AppSettings::default()),
                        TerminalCursorStyle::Bar,
                        true,
                        0,
                    )
                });

        let ime_marked = self.ime_marked.clone();
        let hovered_link = self.hovered_link.clone();
        let scrollbar_lit = self.hovered_scrollbar || self.dragging_scrollbar;
        let focus_handle = self.focus_handle.clone();
        let surface_entity = cx.entity();
        let wb_weak = self.workbench.clone();
        let wb_for_menu = self.workbench.clone();
        let wb_for_pill = self.workbench.clone();

        let root = div()
            .id("pinara-terminal-surface")
            .relative()
            .overflow_hidden()
            .size_full()
            .bg(bg_color)
            .when(self.hovered_link.is_some() || self.hovered_scrollbar, |d| {
                d.cursor_pointer()
            })
            .when(
                self.hovered_link.is_none() && !self.hovered_scrollbar,
                |d| d.cursor_text(),
            )
            .key_context(TERMINAL_KEY_CONTEXT)
            .track_focus(&self.focus_handle)
            .capture_key_down(cx.listener(Self::handle_capture_key_down))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    let _ = this
                        .workbench
                        .update(cx, |wb, cx| wb.select_terminal_tab(tab_id, window, cx));
                    let pos = event.position;

                    // 1. Check right-edge interactive scrollbar hit track first.
                    let sb_info = this
                        .workbench
                        .read_with(cx, |wb, _| {
                            let tab = wb.terminal_panel.tab(tab_id)?;
                            Some((
                                tab.screen.scrollback_len(),
                                tab.screen.rows(),
                                tab.scroll_offset,
                            ))
                        })
                        .ok()
                        .flatten();
                    if let Some((sb_len, vis_rows, cur_off)) = sb_info
                        && this.is_in_scrollbar_track(pos, sb_len)
                        && let Some(metrics) =
                            compute_scrollbar_metrics(this.last_bounds, sb_len, vis_rows, cur_off)
                    {
                        this.dragging_selection = false;
                        this.dragging_scrollbar = true;
                        let thumb_top = f32::from(metrics.thumb_bounds.top());
                        let thumb_bottom = f32::from(metrics.thumb_bounds.bottom());
                        let py = f32::from(pos.y);
                        let grab = if py >= thumb_top && py <= thumb_bottom {
                            py - thumb_top
                        } else {
                            f32::from(metrics.thumb_bounds.size.height) * 0.5
                        };
                        this.scrollbar_grab_offset = grab;
                        this.scrub_scrollbar_to_y(pos.y, grab, cx);
                        cx.stop_propagation();
                        cx.notify();
                        return;
                    }

                    // 2. Ctrl+Left Click on a detected file path or URL link.
                    if event.modifiers.control && event.click_count == 1 {
                        let detected = this
                            .workbench
                            .read_with(cx, |wb, _| {
                                let pt = this.point_to_terminal_cell(pos, wb, true)?;
                                wb.terminal_panel.tab(tab_id)?.screen.link_at(pt)
                            })
                            .ok()
                            .flatten();
                        if let Some(link) = detected {
                            this.dragging_selection = false;
                            let _ = this.workbench.update(cx, |wb, cx| {
                                wb.activate_terminal_link(link.target, window, cx);
                            });
                            cx.stop_propagation();
                            cx.notify();
                            return;
                        }
                    }

                    // 3. Triple-click (wrapped logical line), Double-click (word), Shift+Click (extend), or Single-click.
                    if event.click_count >= 3 {
                        this.dragging_selection = false;
                        let _ = this.workbench.update(cx, |wb, cx| {
                            let pt = this.point_to_terminal_cell(pos, wb, true);
                            let copy_on_sel = wb.settings_ui.config.terminal_copy_on_select;
                            if let (Some(pt), Some(tab)) = (pt, wb.terminal_panel.tab_mut(tab_id)) {
                                tab.selection = tab.screen.line_selection_at(pt.line);
                                cx.notify();
                            }
                            if copy_on_sel {
                                wb.copy_active_terminal_selection(false, cx);
                            }
                        });
                        cx.notify();
                        return;
                    }

                    if event.click_count == 2 {
                        this.dragging_selection = false;
                        let _ = this.workbench.update(cx, |wb, cx| {
                            let pt = this.point_to_terminal_cell(pos, wb, true);
                            let copy_on_sel = wb.settings_ui.config.terminal_copy_on_select;
                            if let (Some(pt), Some(tab)) = (pt, wb.terminal_panel.tab_mut(tab_id)) {
                                tab.selection = tab.screen.word_selection_at(pt);
                                cx.notify();
                            }
                            if copy_on_sel {
                                wb.copy_active_terminal_selection(false, cx);
                            }
                        });
                        cx.notify();
                        return;
                    }

                    let cell = this
                        .workbench
                        .read_with(cx, |wb, _| this.point_to_terminal_cell(pos, wb, false))
                        .ok()
                        .flatten();
                    if let Some(pt) = cell {
                        this.dragging_selection = true;
                        let shift = event.modifiers.shift;
                        let _ = this.workbench.update(cx, |wb, cx| {
                            if let Some(tab) = wb.terminal_panel.tab_mut(tab_id) {
                                if shift {
                                    if let Some(existing) = tab.selection.as_mut() {
                                        existing.head = pt;
                                    } else {
                                        let cur = tab.screen.cursor();
                                        let anchor = TerminalPoint {
                                            line: tab.top_visible_line() + cur.row,
                                            col: cur.col,
                                        };
                                        tab.selection =
                                            Some(TerminalSelection { anchor, head: pt });
                                    }
                                } else {
                                    tab.selection = Some(TerminalSelection {
                                        anchor: pt,
                                        head: pt,
                                    });
                                }
                                cx.notify();
                            }
                        });
                    }
                    cx.notify();
                }),
            )
            .on_mouse_move(
                cx.listener(move |this, event: &MouseMoveEvent, _window, cx| {
                    let pos = event.position;
                    if this.dragging_scrollbar {
                        this.scrub_scrollbar_to_y(pos.y, this.scrollbar_grab_offset, cx);
                        return;
                    }

                    let sb_len = this
                        .workbench
                        .read_with(cx, |wb, _| {
                            wb.terminal_panel
                                .tab(tab_id)
                                .map(|t| t.screen.scrollback_len())
                                .unwrap_or(0)
                        })
                        .unwrap_or(0);
                    let in_sb = this.is_in_scrollbar_track(pos, sb_len);
                    if in_sb != this.hovered_scrollbar {
                        this.hovered_scrollbar = in_sb;
                        cx.notify();
                    }

                    if this.dragging_selection {
                        let cell = this
                            .workbench
                            .read_with(cx, |wb, _| this.point_to_terminal_cell(pos, wb, false))
                            .ok()
                            .flatten();
                        if let Some(pt) = cell {
                            let _ = this.workbench.update(cx, |wb, cx| {
                                if let Some(tab) = wb.terminal_panel.tab_mut(tab_id)
                                    && let Some(sel) = tab.selection.as_mut()
                                    && sel.head != pt
                                {
                                    sel.head = pt;
                                    cx.notify();
                                }
                            });
                        }
                        return;
                    }

                    // Ctrl + Hover link detection & underline preview.
                    let next_link = if event.modifiers.control && !in_sb {
                        this.workbench
                            .read_with(cx, |wb, _| {
                                let pt = this.point_to_terminal_cell(pos, wb, true)?;
                                wb.terminal_panel.tab(tab_id)?.screen.link_at(pt)
                            })
                            .ok()
                            .flatten()
                    } else {
                        None
                    };
                    if next_link != this.hovered_link {
                        this.hovered_link = next_link;
                        cx.notify();
                    }
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |this, _event: &MouseUpEvent, _window, cx| {
                    if this.dragging_scrollbar {
                        this.dragging_scrollbar = false;
                        cx.notify();
                        return;
                    }
                    if !this.dragging_selection {
                        return;
                    }
                    this.dragging_selection = false;
                    let _ = this.workbench.update(cx, |wb, cx| {
                        if let Some(tab) = wb.terminal_panel.tab_mut(tab_id) {
                            if tab.selection.is_some_and(TerminalSelection::is_empty) {
                                tab.selection = None;
                                cx.notify();
                            } else if wb.settings_ui.config.terminal_copy_on_select {
                                wb.copy_active_terminal_selection(false, cx);
                            }
                        }
                    });
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, _event: &MouseDownEvent, window, cx| {
                    let _ = this
                        .workbench
                        .update(cx, |wb, cx| wb.select_terminal_tab(tab_id, window, cx));
                    // Only swallow right-click into direct copy/paste when context menu is disabled!
                    // When `right_click_menu_enabled` is true, do NOT stop propagation so
                    // `.context_menu(...)` opens the rich terminal context menu cleanly.
                    if !right_click_menu_enabled {
                        let _ = this.workbench.update(cx, |wb, cx| {
                            let copied = wb.copy_active_terminal_selection(true, cx);
                            if !copied {
                                wb.paste_clipboard_into_active_terminal(cx);
                            }
                        });
                    }
                }),
            )
            .on_scroll(cx.listener(move |this, event: &ScrollEvent, _window, cx| {
                let lh = f32::from(this.line_height).max(12.0);
                let delta_lines = match event.delta {
                    ScrollDelta::Lines(pt) => pt.y * 3.0,
                    ScrollDelta::Pixels(pt) => f32::from(pt.y) / lh,
                };
                this.scroll_accum += delta_lines;
                let whole = this.scroll_accum.trunc() as isize;
                if whole != 0 {
                    this.scroll_accum -= whole as f32;
                    let _ = this.workbench.update(cx, |wb, cx| {
                        wb.scroll_terminal(tab_id, whole, cx);
                    });
                }
            }))
            .child(
                canvas(
                    |_bounds, _window, _cx| {},
                    move |bounds, _, window, cx| {
                        // Register IME / text input handler while painted.
                        window.handle_input(
                            &focus_handle,
                            ElementInputHandler::new(bounds, surface_entity.clone()),
                            cx,
                        );

                        let font_size = typography.font_size;
                        let line_height = typography.line_height;
                        let base_font = typography.font.clone();
                        let probe_run = TextRun {
                            len: 10,
                            font: base_font.clone(),
                            color: default_fg,
                            background_color: None,
                            underline: None,
                            strikethrough: None,
                        };
                        let probe_10_w = window
                            .text_system()
                            .shape_line("MMMMMMMMMM".into(), font_size, &[probe_run], None)
                            .width();
                        let cell_width = px((f32::from(probe_10_w) / 10.0).max(1.0));

                        let avail_w = (f32::from(bounds.size.width) - SURFACE_PAD_X * 2.0).max(0.0);
                        let avail_h =
                            (f32::from(bounds.size.height) - SURFACE_PAD_Y * 2.0).max(0.0);
                        let cols = ((avail_w / f32::from(cell_width)).floor() as u16)
                            .max(pinara_core::MIN_TERMINAL_COLS);
                        let rows = ((avail_h / f32::from(line_height)).floor() as u16)
                            .max(pinara_core::MIN_TERMINAL_ROWS);
                        let measured_size = TerminalSize::new(cols, rows);

                        // Paint terminal background.
                        window.paint_quad(fill(bounds, bg_color));

                        let snapshot = wb_weak
                            .read_with(cx, |wb, _| {
                                let tp = &wb.terminal_panel;
                                let tab = tp.tab(tab_id)?;
                                let top_line = tab.top_visible_line();
                                let visible_rows = tab.screen.rows();
                                let bottom_excl = top_line + visible_rows;
                                let mut row_clones = Vec::with_capacity(visible_rows);
                                for r in 0..visible_rows {
                                    if let Some(row) = tab.screen.line(top_line + r) {
                                        row_clones.push(row.clone());
                                    }
                                }
                                let visible_matches: Vec<(usize, TerminalSearchMatch)> =
                                    if tp.active_tab_id == Some(tab_id)
                                        && tp.find_open
                                        && !tp.find_matches.is_empty()
                                    {
                                        tp.find_matches
                                            .iter()
                                            .copied()
                                            .enumerate()
                                            .filter(|(_, m)| {
                                                m.end.line >= top_line && m.start.line < bottom_excl
                                            })
                                            .collect()
                                    } else {
                                        Vec::new()
                                    };
                                Some((
                                    row_clones,
                                    top_line,
                                    tab.screen.scrollback_len(),
                                    tab.scroll_offset,
                                    tab.screen.cursor(),
                                    tab.screen.modes(),
                                    tab.selection,
                                    tab.exited_code.is_some(),
                                    visible_matches,
                                    tp.find_active_ix,
                                ))
                            })
                            .ok()
                            .flatten();

                        let Some((
                            rows_data,
                            top_line,
                            scrollback_len,
                            scroll_offset,
                            cursor,
                            modes,
                            selection,
                            exited,
                            visible_matches,
                            find_active_ix,
                        )) = snapshot
                        else {
                            let surface_for_defer = surface_entity.clone();
                            let wb_for_defer = wb_weak.clone();
                            window.defer(cx, move |_window, cx| {
                                surface_for_defer.update(cx, |view, _| {
                                    view.last_bounds = bounds;
                                    view.cell_width = cell_width;
                                    view.line_height = line_height;
                                });
                                let _ = wb_for_defer.update(cx, |wb, cx| {
                                    wb.sync_terminal_viewport_size(tab_id, measured_size, cx);
                                });
                            });
                            return;
                        };

                        let origin_x = bounds.origin.x + px(SURFACE_PAD_X);
                        let origin_y = bounds.origin.y + px(SURFACE_PAD_Y);
                        let sel_ordered = selection
                            .filter(|s| !s.is_empty())
                            .map(TerminalSelection::ordered);
                        let link_ordered = hovered_link.as_ref().map(|l| l.selection.ordered());

                        let exact_cursor_x = origin_x + cell_width * cursor.col as f32;
                        let exact_cursor_y = origin_y + line_height * cursor.row as f32;
                        let mut cursor_cell_px_w = cell_width;

                        for (r_idx, row) in rows_data.iter().enumerate() {
                            let y = origin_y + line_height * r_idx as f32;
                            if y >= bounds.bottom() {
                                break;
                            }
                            let abs_line = top_line + r_idx;
                            let is_cursor_row =
                                !exited && scroll_offset == 0 && r_idx == cursor.row;

                            let col_x = |col: usize| origin_x + cell_width * col as f32;
                            if is_cursor_row && let Some(cell) = row.cells.get(cursor.col) {
                                cursor_cell_px_w = cell_width * cell.width.max(1) as f32;
                            }

                            // 2. Paint non-default cell backgrounds & selection highlights.
                            for (c_idx, cell) in row.cells.iter().enumerate() {
                                if cell.width == 0 {
                                    continue;
                                }
                                let selected = sel_ordered.is_some_and(|(s, e)| {
                                    let pt = TerminalPoint {
                                        line: abs_line,
                                        col: c_idx,
                                    };
                                    pt >= s && pt < e
                                });

                                let inv = cell.style.flags.contains(CellFlags::INVERSE);
                                let bg_opt = if selected {
                                    Some(selection_bg)
                                } else if inv {
                                    Some(resolve_ansi_color(cell.style.fg, default_fg, is_dark))
                                } else {
                                    match cell.style.bg {
                                        TerminalColor::Default => None,
                                        other => Some(resolve_ansi_color(other, bg_color, is_dark)),
                                    }
                                };

                                if let Some(cell_bg) = bg_opt {
                                    let x0 = col_x(c_idx);
                                    let next_col = c_idx + cell.width.max(1) as usize;
                                    let x1 = col_x(next_col);
                                    let w = (x1 - x0).max(cell_width * (cell.width.max(1) as f32));
                                    window.paint_quad(fill(
                                        Bounds::new(point(x0, y), size(w, line_height)),
                                        cell_bg,
                                    ));
                                }
                            }

                            // 2b. Paint Find match highlights (soft amber fill, brighter outline for active match).
                            for &(m_ix, m) in &visible_matches {
                                if abs_line < m.start.line || abs_line > m.end.line {
                                    continue;
                                }
                                let start_c = if abs_line == m.start.line {
                                    m.start.col
                                } else {
                                    0
                                };
                                let end_c = if abs_line == m.end.line {
                                    m.end.col
                                } else {
                                    row.cells.len()
                                };
                                if end_c <= start_c {
                                    continue;
                                }
                                let x0 = col_x(start_c);
                                let x1 = col_x(end_c);
                                let w = (x1 - x0).max(cell_width);
                                let rect = Bounds::new(point(x0, y), size(w, line_height));
                                if m_ix == find_active_ix {
                                    window.paint_quad(quad(
                                        rect,
                                        px(2.5),
                                        active_match_bg,
                                        px(1.0),
                                        active_match_border,
                                        BorderStyle::Solid,
                                    ));
                                } else {
                                    window.paint_quad(fill(rect, match_bg).corner_radii(px(2.0)));
                                }
                            }

                            paint_row_text(
                                &row.cells,
                                point(origin_x, y),
                                cell_width,
                                line_height,
                                font_size,
                                &base_font,
                                default_fg,
                                bg_color,
                                is_dark,
                                window,
                                cx,
                            );

                            // 3b. Paint Ctrl+Hover clickable link underline.
                            if let Some((ls, le)) = link_ordered
                                && abs_line >= ls.line
                                && abs_line <= le.line
                            {
                                let start_c = if abs_line == ls.line { ls.col } else { 0 };
                                let end_c = if abs_line == le.line {
                                    le.col
                                } else {
                                    row.cells.len()
                                };
                                if end_c > start_c {
                                    let x0 = col_x(start_c);
                                    let x1 = col_x(end_c);
                                    let w = (x1 - x0).max(cell_width);
                                    window.paint_quad(fill(
                                        Bounds::new(
                                            point(x0, y + line_height - px(2.0)),
                                            size(w, px(1.5)),
                                        ),
                                        cursor_color,
                                    ));
                                }
                            }
                        }

                        // Update cached surface geometry & exact cursor coordinates outside paint.
                        let cursor_offset = point(
                            exact_cursor_x - bounds.origin.x,
                            exact_cursor_y - bounds.origin.y,
                        );
                        let surface_for_defer = surface_entity.clone();
                        let wb_for_defer = wb_weak.clone();
                        window.defer(cx, move |_window, cx| {
                            surface_for_defer.update(cx, |view, _| {
                                view.last_bounds = bounds;
                                view.cell_width = cell_width;
                                view.line_height = line_height;
                                view.last_cursor_offset = cursor_offset;
                            });
                            let _ = wb_for_defer.update(cx, |wb, cx| {
                                wb.sync_terminal_viewport_size(tab_id, measured_size, cx);
                            });
                        });

                        // 4. Paint cursor (`Bar` / `Block` / `Underline`) at glyph-aligned coordinate.
                        if !exited && scroll_offset == 0 && modes.cursor_visible {
                            let cx_pos = exact_cursor_x;
                            let cy_pos = exact_cursor_y;
                            if cy_pos < bounds.bottom() {
                                if is_focused {
                                    let shape =
                                        resolve_effective_cursor_shape(modes, cursor_style_setting);
                                    match shape {
                                        TerminalCursorShape::Bar => {
                                            window.paint_quad(fill(
                                                Bounds::new(
                                                    point(cx_pos, cy_pos + px(1.0)),
                                                    size(
                                                        px(2.0),
                                                        (line_height - px(2.0)).max(px(6.0)),
                                                    ),
                                                ),
                                                cursor_color,
                                            ));
                                        }
                                        TerminalCursorShape::Block => {
                                            // Translucent fill + crisp border so underlying glyph remains 100% readable.
                                            window.paint_quad(quad(
                                                Bounds::new(
                                                    point(cx_pos, cy_pos + px(1.0)),
                                                    size(
                                                        cursor_cell_px_w,
                                                        (line_height - px(2.0)).max(px(6.0)),
                                                    ),
                                                ),
                                                px(1.5),
                                                cursor_color.opacity(0.32),
                                                px(1.0),
                                                cursor_color.opacity(0.72),
                                                BorderStyle::Solid,
                                            ));
                                        }
                                        TerminalCursorShape::Underline => {
                                            window.paint_quad(fill(
                                                Bounds::new(
                                                    point(cx_pos, cy_pos + line_height - px(2.5)),
                                                    size(cursor_cell_px_w, px(2.0)),
                                                ),
                                                cursor_color,
                                            ));
                                        }
                                    }
                                } else {
                                    window.paint_quad(quad(
                                        Bounds::new(
                                            point(cx_pos, cy_pos + px(1.0)),
                                            size(
                                                cursor_cell_px_w,
                                                (line_height - px(2.0)).max(px(6.0)),
                                            ),
                                        ),
                                        px(1.0),
                                        transparent_black(),
                                        px(1.0),
                                        cursor_color.opacity(0.55),
                                        BorderStyle::Solid,
                                    ));
                                }

                                // Paint inline IME preedit composition text at cursor position.
                                if is_focused && !ime_marked.is_empty() {
                                    let run = TextRun {
                                        len: ime_marked.len(),
                                        font: base_font,
                                        color: default_fg,
                                        background_color: None,
                                        underline: Some(UnderlineStyle {
                                            thickness: px(1.5),
                                            color: Some(cursor_color),
                                            wavy: false,
                                        }),
                                        strikethrough: None,
                                    };
                                    let shaped = window.text_system().shape_line(
                                        SharedString::from(ime_marked.clone()),
                                        font_size,
                                        &[run],
                                        None,
                                    );
                                    let preedit_bounds = Bounds::new(
                                        point(cx_pos, cy_pos),
                                        size(shaped.width() + px(4.0), line_height),
                                    );
                                    let preedit_bg: Hsla = if is_dark {
                                        rgb(0x283241).into()
                                    } else {
                                        rgb(0xe8eef6).into()
                                    };
                                    window.paint_quad(fill(preedit_bounds, preedit_bg));
                                    let _ = shaped.paint(
                                        point(cx_pos + px(2.0), cy_pos),
                                        line_height,
                                        TextAlign::Left,
                                        None,
                                        window,
                                        cx,
                                    );
                                }
                            }
                        }

                        // 5. Hover-friendly 6px scrollbar thumb on right edge when scrollback history exists.
                        if let Some(metrics) = compute_scrollbar_metrics(
                            bounds,
                            scrollback_len,
                            rows_data.len(),
                            scroll_offset,
                        ) {
                            let thumb_color = if is_dark {
                                Hsla::from(rgb(0x8b949e)).opacity(if scrollbar_lit {
                                    0.68
                                } else {
                                    0.42
                                })
                            } else {
                                Hsla::from(rgb(0x6e7781)).opacity(if scrollbar_lit {
                                    0.58
                                } else {
                                    0.35
                                })
                            };
                            window.paint_quad(
                                fill(metrics.thumb_bounds, thumb_color).corner_radii(px(3.0)),
                            );
                        }
                    },
                )
                .size_full(),
            )
            // Floating "↓ Scroll to bottom" pill button whenever scrolled into history.
            .when(active_scroll_offset > 0, |surface| {
                surface.child(
                    h_flex()
                        .id("terminal-scroll-to-bottom-pill")
                        .absolute()
                        .bottom(px(12.0))
                        .right(px(18.0))
                        .h(px(26.0))
                        .px_2p5()
                        .rounded_full()
                        .bg(popover_bg)
                        .border_1()
                        .border_color(border_color)
                        .shadow_sm()
                        .items_center()
                        .cursor_pointer()
                        .text_xs()
                        .text_color(fg_color)
                        .hover(move |s| s.bg(accent_hover_bg))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .on_click(move |_, window, cx| {
                            let _ = wb_for_pill.update(cx, |wb, cx| {
                                wb.select_terminal_tab(tab_id, window, cx);
                                wb.scroll_active_terminal_to_bottom(cx);
                            });
                        })
                        .child(tr!("panels.terminal.scroll_to_bottom_pill")),
                )
            });

        if right_click_menu_enabled {
            root.context_menu(move |menu, window, cx| {
                if let Some(wb_entity) = wb_for_menu.upgrade() {
                    build_terminal_surface_context_menu(wb_entity, menu, window, cx)
                } else {
                    menu
                }
            })
            .into_any_element()
        } else {
            root.into_any_element()
        }
    }
}

/// ASCII runs share a shaping call. Fallback glyphs start at the column assigned by the PTY,
/// so their font advances cannot move the cursor, the next run, or mouse hit targets.
#[allow(clippy::too_many_arguments)]
fn paint_row_text(
    cells: &[pinara_core::TerminalCell],
    origin: Point<Pixels>,
    cell_width: Pixels,
    line_height: Pixels,
    font_size: Pixels,
    font: &Font,
    default_fg: Hsla,
    default_bg: Hsla,
    is_dark: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let mut col = 0;
    while col < cells.len() {
        let first = cells[col];
        let flags = first.style.flags;
        let decorated =
            flags.contains(CellFlags::UNDERLINE) || flags.contains(CellFlags::STRIKETHROUGH);
        if first.width == 0 || flags.contains(CellFlags::HIDDEN) || (first.ch == ' ' && !decorated)
        {
            col += 1;
            continue;
        }
        let start = col;
        col += usize::from(first.width);
        let mut text = first.ch.to_string();
        if first.ch.is_ascii() {
            while let Some(cell) = cells.get(col) {
                if cell.width != 1 || !cell.ch.is_ascii() || cell.style != first.style {
                    break;
                }
                text.push(cell.ch);
                col += 1;
            }
            if !decorated {
                text.truncate(text.trim_end_matches(' ').len());
            }
        }
        let mut fg = resolve_ansi_color(first.style.fg, default_fg, is_dark);
        let mut bg = resolve_ansi_color(first.style.bg, default_bg, is_dark);
        if flags.contains(CellFlags::INVERSE) {
            std::mem::swap(&mut fg, &mut bg);
        }
        if flags.contains(CellFlags::DIM) {
            fg = fg.opacity(0.62);
        } else if !matches!(first.ch, '\u{2500}'..='\u{259f}' | '\u{e0b0}'..='\u{e0d7}') {
            fg = readable_foreground(fg, bg);
        }

        let run = TextRun {
            len: text.len(),
            font: styled_font(font, flags),
            color: fg,
            background_color: None,
            underline: flags
                .contains(CellFlags::UNDERLINE)
                .then_some(UnderlineStyle {
                    thickness: px(1.),
                    color: Some(fg),
                    wavy: false,
                }),
            strikethrough: flags
                .contains(CellFlags::STRIKETHROUGH)
                .then_some(StrikethroughStyle {
                    thickness: px(1.),
                    color: Some(fg),
                }),
        };
        let origin = point(origin.x + cell_width * start as f32, origin.y);
        if first.ch.is_ascii() && font.features.is_calt_enabled() != Some(false) {
            let decorations = [DecorationRun {
                len: run.len as u32,
                color: run.color,
                background_color: run.background_color,
                underline: run.underline,
                strikethrough: run.strikethrough,
            }];
            let line = window
                .text_system()
                .shape_line(text.into(), font_size, &[run], None);
            let layout = align_ascii_clusters(&line, cell_width);
            let _ = layout.paint(
                origin,
                line_height,
                TextAlign::Left,
                None,
                &decorations,
                window,
                cx,
            );
        } else {
            let line =
                window
                    .text_system()
                    .shape_line(text.into(), font_size, &[run], Some(cell_width));
            let _ = line.paint(origin, line_height, TextAlign::Left, None, window, cx);
        }
    }
}

// Shell profiles often choose truecolor text for a dark console even on a light IDE theme.
fn readable_foreground(fg: Hsla, bg: Hsla) -> Hsla {
    fn luminance(color: Hsla) -> f32 {
        let rgb = gpui_kit::Rgba::from(color);
        let linear = |v: f32| {
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * linear(rgb.r) + 0.7152 * linear(rgb.g) + 0.0722 * linear(rgb.b)
    }
    let under = luminance(bg);
    let contrast = |color| {
        let y = luminance(color);
        (y.max(under) + 0.05) / (y.min(under) + 0.05)
    };
    if fg == bg || contrast(fg) >= 3.0 {
        return fg;
    }
    let endpoint = if under > 0.18 { 0.0 } else { 1.0 };
    for i in 1..=8 {
        let adjusted = Hsla {
            l: fg.l + (endpoint - fg.l) * i as f32 / 8.,
            ..fg
        };
        if contrast(adjusted) >= 3.0 {
            return adjusted;
        }
    }
    Hsla { l: endpoint, ..fg }
}

/// Resolves ANSI 16-color, xterm 256-color, or 24-bit RGB into GPUI `Hsla`.
pub(crate) fn resolve_ansi_color(color: TerminalColor, fallback: Hsla, is_dark: bool) -> Hsla {
    match color {
        TerminalColor::Default => fallback,
        TerminalColor::Rgb(r, g, b) => {
            let packed = ((r as u32) << 16) | ((g as u32) << 8) | (b as u32);
            rgb(packed).into()
        }
        TerminalColor::Indexed(idx) => {
            const DARK_16: [u32; 16] = [
                0x484f58, 0xff7b72, 0x3fb950, 0xd29922, 0x58a6ff, 0xbc8cff, 0x39c5cf, 0xb1bac4,
                0x6e7681, 0xffa198, 0x56d364, 0xe3b341, 0x79c0ff, 0xd2a8ff, 0x56d4dd, 0xf0f6fc,
            ];
            // High-legibility Light ANSI-16 colors calibrated against `#f9fafb` paper background.
            const LIGHT_16: [u32; 16] = [
                0x1f2328, 0xcf222e, 0x116329, 0x825600, 0x0550ae, 0x6e40c9, 0x0e7490, 0x57606a,
                0x424a53, 0xa40e26, 0x1a7f37, 0x9a6700, 0x0969da, 0x8250df, 0x1b7c83, 0x24292f,
            ];
            let packed = if idx < 16 {
                if is_dark {
                    DARK_16[idx as usize]
                } else {
                    LIGHT_16[idx as usize]
                }
            } else if idx < 232 {
                let n = idx - 16;
                let r = (n / 36) % 6;
                let g = (n / 6) % 6;
                let b = n % 6;
                let level = |v: u8| if v == 0 { 0u32 } else { 55 + 40 * v as u32 };
                (level(r) << 16) | (level(g) << 8) | level(b)
            } else {
                let gray = 8u32 + (idx - 232) as u32 * 10;
                (gray << 16) | (gray << 8) | gray
            };
            rgb(packed).into()
        }
    }
}
