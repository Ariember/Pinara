//! Interactive GPUI components for rendering Mermaid diagrams:
//! - [`MermaidDiagramView`]: standalone frameless diagram canvas element (reusable anywhere)
//! - [`MermaidBlockView`]: renders purely as a frameless diagram in Diagram mode, and
//!   falls back to a syntax-highlighted source card in Source mode or on parse errors.

use std::cell::RefCell;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::{
    App, AvailableSpace, Bounds, ClipboardItem, Element, ElementId, FontWeight, GlobalElementId,
    InspectorElementId, InteractiveElement as _, IntoElement, LayoutId, MouseButton,
    ParentElement as _, Pixels, RenderOnce, SharedString, StatefulInteractiveElement as _, Style,
    Styled as _, StyledText, ViewElement, Window, div, point, px, relative, rgb, size,
    transparent_black,
};

use super::ast::{MermaidDiagram, MermaidParseError};
use super::canvas::{MermaidCanvas, paint_mermaid_canvas};
use super::layout::layout_mermaid;
use super::parser::parse_mermaid;
use crate::code_block::{CodeClickCallback, CodeCopyCallback};
use crate::hscroll::HorizontalScrollBox;
use crate::icons::MdIcon;
use crate::syntax::highlight_code;
use crate::theme::{MarkdownTheme, MermaidTheme, radius};

/// Display mode for a Mermaid block inside Markdown preview.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MermaidDisplayMode {
    /// Render the native GPU Mermaid diagram.
    #[default]
    Diagram,
    /// Show the syntax-highlighted Mermaid source code block.
    Source,
}

impl MermaidDisplayMode {
    pub(super) fn effective(self, can_render: bool) -> Self {
        if can_render { self } else { Self::Source }
    }

    pub fn toggle(self) -> Self {
        match self {
            Self::Diagram => Self::Source,
            Self::Source => Self::Diagram,
        }
    }
}

/// Shared cache entry storing the most recently laid-out canvas for a card/element.
#[derive(Default)]
struct FittedCanvasCache {
    key: Option<(u64, bool, u16)>,
    canvas: Option<Rc<MermaidCanvas>>,
}

/// Low-level GPUI [`Element`] that measures and paints a [`MermaidDiagram`].
///
/// When `auto_fit` is `true`, wide diagrams scale down smoothly (clamped to `[0.55, 1.0]`)
/// inside the available card width with crisp native text shaping at the effective scale,
/// and narrow diagrams render centered at `1.0x`.
struct MermaidCanvasElement {
    source_hash: u64,
    diagram: Arc<MermaidDiagram>,
    theme: MermaidTheme,
    natural_canvas: Rc<MermaidCanvas>,
    auto_fit: bool,
    shared_fit_cache: Rc<RefCell<FittedCanvasCache>>,
    active_canvas: Rc<RefCell<Option<Rc<MermaidCanvas>>>>,
}

impl Element for MermaidCanvasElement {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        _cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let natural = Rc::clone(&self.natural_canvas);
        if !self.auto_fit {
            *self.active_canvas.borrow_mut() = Some(Rc::clone(&natural));
            let measured = size(px(natural.width.max(1.0)), px(natural.height.max(1.0)));
            let layout_id =
                window.request_measured_layout(Style::default(), move |_, _, _, _| measured);
            return (layout_id, ());
        }

        let source_hash = self.source_hash;
        let diagram = Arc::clone(&self.diagram);
        let theme = self.theme.clone();
        let fit_cache = Rc::clone(&self.shared_fit_cache);
        let active_out = Rc::clone(&self.active_canvas);

        let mut style = Style::default();
        style.size.width = gpui_kit::relative(1.0).into();

        let layout_id =
            window.request_measured_layout(style, move |_known, available, window, _cx| {
                let avail_w = match available.width {
                    AvailableSpace::Definite(w) => f32::from(w).max(160.0),
                    AvailableSpace::MinContent | AvailableSpace::MaxContent => natural.width,
                };

                if natural.width <= avail_w + 0.5 {
                    *active_out.borrow_mut() = Some(Rc::clone(&natural));
                    return size(px(avail_w), px(natural.height.max(1.0)));
                }

                let fit_scale = (avail_w / natural.width).clamp(0.55, 1.0);
                let scale_bucket = (fit_scale * 200.0).round() as u16;
                let cache_key = (source_hash, theme.is_dark, scale_bucket);

                let fitted = {
                    let cached = fit_cache.borrow();
                    if cached.key == Some(cache_key) {
                        cached.canvas.clone()
                    } else {
                        None
                    }
                }
                .unwrap_or_else(|| {
                    let c = Rc::new(layout_mermaid(&diagram, &theme, fit_scale, window));
                    let mut guard = fit_cache.borrow_mut();
                    guard.key = Some(cache_key);
                    guard.canvas = Some(Rc::clone(&c));
                    c
                });

                let w = avail_w.max(fitted.width);
                let h = fitted.height.max(1.0);
                *active_out.borrow_mut() = Some(fitted);
                size(px(w), px(h))
            });

        (layout_id, ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _window: &mut Window,
        _cx: &mut App,
    ) {
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let active = self.active_canvas.borrow();
        let canvas = active.as_ref().unwrap_or(&self.natural_canvas);
        let bw: f32 = bounds.size.width.into();
        let pad_x = ((bw - canvas.width) * 0.5).max(0.0);
        let paint_bounds = Bounds::new(
            point(bounds.origin.x + px(pad_x), bounds.origin.y),
            size(px(canvas.width.min(bw)), bounds.size.height),
        );
        paint_mermaid_canvas(canvas, paint_bounds, window, cx);
    }
}

// ============================================================================
// Standalone Pure-Diagram View (e.g. for `.mmd` file preview or embedding)
// ============================================================================

/// Standalone GPUI component that parses and renders a Mermaid diagram directly
/// (or displays an honest error notice if parsing fails).
pub struct MermaidDiagramView {
    id: ElementId,
    code: String,
    theme: MermaidTheme,
    scale: f32,
}

impl MermaidDiagramView {
    pub fn new(id: impl Into<ElementId>, code: impl Into<String>, theme: MermaidTheme) -> Self {
        Self {
            id: id.into(),
            code: code.into(),
            theme,
            scale: 1.0,
        }
    }

    pub fn scale(mut self, scale: f32) -> Self {
        self.scale = scale.clamp(0.5, 2.5);
        self
    }
}

struct StandaloneCanvasCache {
    source_hash: u64,
    is_dark: bool,
    scale_pct: u16,
    result: Result<(Arc<MermaidDiagram>, Rc<MermaidCanvas>), MermaidParseError>,
    fit_cache: Rc<RefCell<FittedCanvasCache>>,
}

impl RenderOnce for MermaidDiagramView {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let source_hash = hash_str(&self.code);
        let scale_pct = (self.scale * 100.0).round().clamp(50.0, 250.0) as u16;
        let is_dark = self.theme.is_dark;
        let state_key = ElementId::Name(SharedString::from(format!("{}-mmd-standalone", self.id)));

        let cache = window.use_keyed_state(state_key, cx, |window, _| {
            let result = parse_mermaid(&self.code).map(|diag| {
                let diag = Arc::new(diag);
                let canvas = Rc::new(layout_mermaid(&diag, &self.theme, self.scale, window));
                (diag, canvas)
            });
            StandaloneCanvasCache {
                source_hash,
                is_dark,
                scale_pct,
                result,
                fit_cache: Rc::new(RefCell::new(FittedCanvasCache::default())),
            }
        });

        let needs_rebuild = {
            let s = cache.read(cx);
            s.source_hash != source_hash || s.is_dark != is_dark || s.scale_pct != scale_pct
        };
        if needs_rebuild {
            let result = parse_mermaid(&self.code).map(|diag| {
                let diag = Arc::new(diag);
                let canvas = Rc::new(layout_mermaid(&diag, &self.theme, self.scale, window));
                (diag, canvas)
            });
            cache.update(cx, |s, _| {
                s.source_hash = source_hash;
                s.is_dark = is_dark;
                s.scale_pct = scale_pct;
                s.result = result;
            });
        }

        let (res, fit_cache) = {
            let s = cache.read(cx);
            (s.result.clone(), Rc::clone(&s.fit_cache))
        };
        match res {
            Ok((diagram, natural_canvas)) => HorizontalScrollBox::new(
                self.id,
                MermaidCanvasElement {
                    source_hash,
                    diagram,
                    theme: self.theme,
                    natural_canvas,
                    auto_fit: false,
                    shared_fit_cache: fit_cache,
                    active_canvas: Rc::new(RefCell::new(None)),
                },
                is_dark,
            )
            .center_when_fits(true)
            .pad_x(px(12.0))
            .pad_top(px(12.0))
            .pad_bottom(px(16.0))
            .into_any_element(),
            Err(err) => div()
                .id(self.id)
                .p(px(16.0))
                .rounded(radius::LG)
                .bg(self.theme.note_bg)
                .border_1()
                .border_color(self.theme.note_border)
                .text_size(px(12.5))
                .text_color(self.theme.note_text)
                .child(err.to_string())
                .into_any_element(),
        }
    }
}

impl IntoElement for MermaidDiagramView {
    type Element = ViewElement<Self>;

    fn into_element(self) -> Self::Element {
        ViewElement::new(self)
    }
}

// ============================================================================
// Interactive Mermaid Card (Diagram <-> Source Toggle + Zoom + Copy)
// ============================================================================

struct MermaidBlockState {
    mode: MermaidDisplayMode,
    synced_generation: u64,
    source_hash: u64,
    parsed: Result<Arc<MermaidDiagram>, MermaidParseError>,
    cached_canvas: Option<(bool, Rc<MermaidCanvas>)>,
    fit_cache: Rc<RefCell<FittedCanvasCache>>,
}

/// GPUI Mermaid block view: renders purely as a frameless diagram in [`MermaidDisplayMode::Diagram`]
/// mode, and renders a syntax-highlighted Mermaid source card in [`MermaidDisplayMode::Source`]
/// mode or when parsing fails.
pub struct MermaidBlockView {
    id: ElementId,
    state_scope: u64,
    code: String,
    theme: MarkdownTheme,
    default_mode: MermaidDisplayMode,
    mode_generation: u64,
    show_line_numbers: bool,
    on_copy: Option<CodeCopyCallback>,
    on_click: Option<CodeClickCallback>,
}

impl MermaidBlockView {
    pub fn new(id: impl Into<ElementId>, code: impl Into<String>, theme: &MarkdownTheme) -> Self {
        Self {
            id: id.into(),
            state_scope: 0,
            code: code.into(),
            theme: theme.clone(),
            default_mode: MermaidDisplayMode::Diagram,
            mode_generation: 0,
            show_line_numbers: theme.show_code_line_numbers,
            on_copy: None,
            on_click: None,
        }
    }

    /// Scopes per-block UI state to a document identifier so switching notes starts fresh
    /// while edits inside the same note preserve the user's chosen mode & zoom.
    pub fn state_scope(mut self, scope: u64) -> Self {
        self.state_scope = scope;
        self
    }

    pub fn default_mode(mut self, mode: MermaidDisplayMode) -> Self {
        self.default_mode = mode;
        self
    }

    /// When incremented by a host-level "switch all Mermaid blocks" action, synchronizes
    /// this card's local mode to [`Self::default_mode`].
    pub fn mode_generation(mut self, generation: u64) -> Self {
        self.mode_generation = generation;
        self
    }

    pub fn show_line_numbers(mut self, show: bool) -> Self {
        self.show_line_numbers = show;
        self
    }

    pub fn on_copy(mut self, f: CodeCopyCallback) -> Self {
        self.on_copy = Some(f);
        self
    }

    pub fn on_click(mut self, f: CodeClickCallback) -> Self {
        self.on_click = Some(f);
        self
    }
}

impl RenderOnce for MermaidBlockView {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = &self.theme;
        let source_hash = hash_str(&self.code);
        let state_key = ElementId::Name(SharedString::from(format!(
            "{}-mmd-s{}",
            self.id, self.state_scope
        )));

        let default_mode = self.default_mode;
        let mode_gen = self.mode_generation;
        let code_for_init = self.code.clone();

        let state = window.use_keyed_state(state_key, cx, |_, _| MermaidBlockState {
            mode: default_mode,
            synced_generation: mode_gen,
            source_hash,
            parsed: parse_mermaid(&code_for_init).map(Arc::new),
            cached_canvas: None,
            fit_cache: Rc::new(RefCell::new(FittedCanvasCache::default())),
        });

        // Synchronize state if source text changed or host triggered a global mode switch.
        let (needs_reparse, needs_gen_sync) = {
            let s = state.read(cx);
            (
                s.source_hash != source_hash,
                s.synced_generation != self.mode_generation,
            )
        };
        if needs_reparse || needs_gen_sync {
            let new_parsed = needs_reparse.then(|| parse_mermaid(&self.code).map(Arc::new));
            state.update(cx, |s, _| {
                if let Some(parsed) = new_parsed {
                    s.source_hash = source_hash;
                    s.parsed = parsed;
                    s.cached_canvas = None;
                    s.fit_cache.borrow_mut().key = None;
                }
                if s.synced_generation != self.mode_generation {
                    s.synced_generation = self.mode_generation;
                    s.mode = self.default_mode;
                }
            });
        }

        let (selected_mode, parsed_res, fit_cache) = {
            let s = state.read(cx);
            (s.mode, s.parsed.clone(), Rc::clone(&s.fit_cache))
        };

        let diagram_kind_label = parsed_res.as_ref().ok().map(|d| d.kind().label_zh());
        let parse_error_msg = parsed_res.as_ref().err().map(ToString::to_string);
        let can_render_diagram = parsed_res.is_ok();
        let effective_mode = selected_mode.effective(can_render_diagram);

        // Diagram mode: render purely as a frameless diagram without code-block chrome.
        if effective_mode == MermaidDisplayMode::Diagram
            && let Ok(ref diag) = parsed_res
        {
            let existing = state.read(cx).cached_canvas.as_ref().and_then(|(d, c)| {
                if *d == t.mermaid.is_dark {
                    Some(Rc::clone(c))
                } else {
                    None
                }
            });
            let natural_canvas = if let Some(c) = existing {
                c
            } else {
                let laid_out = Rc::new(layout_mermaid(diag, &t.mermaid, 1.0, window));
                state.update(cx, |s, _| {
                    s.cached_canvas = Some((t.mermaid.is_dark, Rc::clone(&laid_out)));
                });
                laid_out
            };

            let canvas_el = MermaidCanvasElement {
                source_hash,
                diagram: Arc::clone(diag),
                theme: t.mermaid.clone(),
                natural_canvas,
                auto_fit: false,
                shared_fit_cache: fit_cache,
                active_canvas: Rc::new(RefCell::new(None)),
            };

            let mut scroll_box = HorizontalScrollBox::new(self.id.clone(), canvas_el, t.is_dark)
                .center_when_fits(true)
                .my(px(8.0))
                .pad_x(px(8.0))
                .pad_top(px(6.0))
                .pad_bottom(px(14.0))
                .rounded(radius::MD);

            if let Some(click_cb) = self.on_click {
                scroll_box = scroll_box
                    .cursor_pointer()
                    .hover_bg(t.surface_subtle)
                    .on_click(click_cb);
            }

            return scroll_box.into_any_element();
        }

        let line_count = self
            .code
            .trim_end_matches(['\r', '\n'])
            .split('\n')
            .count()
            .max(1);
        let lines_label = if line_count == 1 {
            pinara_core::tr!("editor.markdown.line_count_one").to_string()
        } else {
            pinara_core::tr!("editor.markdown.line_count_many", count = line_count)
        };
        let subtitle = match diagram_kind_label {
            Some(kind) => format!("{kind} · {lines_label}"),
            None => lines_label,
        };

        let hover_bg = t.code_copy_hover_bg;
        let active_tab_bg = if t.is_dark {
            rgb(0x2F3748).into()
        } else {
            t.bg
        };
        let active_tab_border = if t.is_dark {
            rgb(0x465169).into()
        } else {
            t.code_border
        };
        let active_tab_fg = t.text_heading;
        let inactive_tab_fg = t.text_secondary;
        let muted_fg = t.text_muted;

        // Segmented toggle pill: [ 图表 | 源码 ]
        let diag_btn_id = ElementId::Name(SharedString::from(format!("{}-tab-diag", self.id)));
        let src_btn_id = ElementId::Name(SharedString::from(format!("{}-tab-src", self.id)));
        let state_diag = state.clone();
        let state_src = state.clone();

        let is_diag_active = effective_mode == MermaidDisplayMode::Diagram;
        let diag_tab = {
            let mut btn = div()
                .id(diag_btn_id)
                .flex()
                .flex_row()
                .items_center()
                .gap(px(4.0))
                .px(px(8.0))
                .py(px(2.0))
                .rounded(radius::SM)
                .border_1()
                .border_color(if is_diag_active {
                    active_tab_border
                } else {
                    transparent_black()
                })
                .text_size(px(11.5))
                .font_weight(if is_diag_active {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
                .bg(if is_diag_active {
                    active_tab_bg
                } else {
                    transparent_black()
                })
                .text_color(if !can_render_diagram {
                    muted_fg
                } else if is_diag_active {
                    active_tab_fg
                } else {
                    inactive_tab_fg
                });

            if can_render_diagram {
                btn = btn
                    .cursor_pointer()
                    .hover(move |s| {
                        if is_diag_active {
                            s.bg(active_tab_bg)
                        } else {
                            s.text_color(active_tab_fg)
                        }
                    })
                    .on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        state_diag.update(cx, |s, cx| {
                            if s.mode != MermaidDisplayMode::Diagram {
                                s.mode = MermaidDisplayMode::Diagram;
                                cx.notify();
                            }
                        });
                    });
            }
            btn.child(pinara_core::tr!("editor.markdown.mermaid_tab_diagram"))
        };

        let is_src_active = effective_mode == MermaidDisplayMode::Source;
        let src_tab = div()
            .id(src_btn_id)
            .flex()
            .flex_row()
            .items_center()
            .gap(px(4.0))
            .px(px(8.0))
            .py(px(2.0))
            .rounded(radius::SM)
            .border_1()
            .border_color(if is_src_active {
                active_tab_border
            } else {
                transparent_black()
            })
            .cursor_pointer()
            .text_size(px(11.5))
            .font_weight(if is_src_active {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::MEDIUM
            })
            .bg(if is_src_active {
                active_tab_bg
            } else {
                transparent_black()
            })
            .text_color(if is_src_active {
                active_tab_fg
            } else {
                inactive_tab_fg
            })
            .hover(move |s| {
                if is_src_active {
                    s.bg(active_tab_bg)
                } else {
                    s.text_color(active_tab_fg)
                }
            })
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                state_src.update(cx, |s, cx| {
                    if s.mode != MermaidDisplayMode::Source {
                        s.mode = MermaidDisplayMode::Source;
                        cx.notify();
                    }
                });
            })
            .child(pinara_core::tr!("editor.markdown.mermaid_tab_source"));

        let mode_switcher = div()
            .flex()
            .flex_row()
            .flex_shrink_0()
            .items_center()
            .p(px(2.0))
            .gap(px(2.0))
            .rounded(radius::MD)
            .bg(t.code_lang_badge_bg)
            .whitespace_nowrap()
            .child(diag_tab)
            .child(src_tab);

        // Right-side header actions: [ 图表 | 源码 ] + Copy
        let mut right_actions = div()
            .flex()
            .flex_row()
            .flex_shrink_0()
            .items_center()
            .gap(px(6.0))
            .whitespace_nowrap();

        let copy_payload = self.code.trim_end_matches(['\r', '\n']).to_string();
        let copy_cb = self.on_copy.clone();
        let copy_btn_id = ElementId::Name(SharedString::from(format!("{}-copy", self.id)));
        let copy_button = div()
            .id(copy_btn_id)
            .flex()
            .flex_row()
            .items_center()
            .gap(px(5.0))
            .px(px(8.0))
            .py(px(3.0))
            .rounded(radius::SM)
            .cursor_pointer()
            .text_size(px(11.5))
            .font_weight(FontWeight::MEDIUM)
            .text_color(t.text_secondary)
            .hover(move |s| s.bg(hover_bg))
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                cx.write_to_clipboard(ClipboardItem::new_string(copy_payload.clone()));
                if let Some(cb) = &copy_cb {
                    cb(copy_payload.clone(), window, cx);
                }
            })
            .child(MdIcon::Copy.render(16.0, t.text_secondary))
            .child(pinara_core::tr!("editor.markdown.copy"));

        right_actions = right_actions.child(mode_switcher).child(copy_button);

        let header = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .px(px(12.0))
            .py(px(6.5))
            .bg(t.code_header_bg)
            .border_b_1()
            .border_color(t.code_border)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .min_w_0()
                    .gap(px(8.0))
                    .child(MdIcon::Diagram.render(16.5, t.code_lang_badge_text))
                    .child(
                        div()
                            .flex_shrink_0()
                            .px(px(7.0))
                            .py(px(1.5))
                            .rounded(radius::XS)
                            .bg(t.code_lang_badge_bg)
                            .text_size(px(11.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.code_lang_badge_text)
                            .child("Mermaid"),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(11.0))
                            .text_color(if t.is_dark {
                                t.text_secondary
                            } else {
                                t.text_muted
                            })
                            .child(subtitle),
                    ),
            )
            .child(right_actions);

        let mut card = div()
            .id(self.id.clone())
            .flex()
            .flex_col()
            .w_full()
            .my(px(8.0))
            .rounded(radius::LG)
            .bg(t.code_bg)
            .border_1()
            .border_color(t.code_border)
            .overflow_hidden()
            .child(header);

        // Honest warning banner ONLY when parse failed or diagram type is unsupported
        if let Some(err_msg) = parse_error_msg {
            card = card.child(
                div()
                    .px(px(12.0))
                    .py(px(6.0))
                    .bg(t.warn_bg)
                    .border_b_1()
                    .border_color(t.warn_border)
                    .text_size(px(12.0))
                    .text_color(t.warn_text)
                    .child(err_msg),
            );
        }

        let scroll_id = ElementId::Name(SharedString::from(format!("{}-scroll", self.id)));

        // Syntax-highlighted Mermaid source view
        let lines = highlight_code(Some("mermaid"), &self.code);
        let show_gutter = self.show_line_numbers && lines.len() > 1;
        let gutter_digits = lines.len().to_string().len().max(2);
        let gutter_width = (gutter_digits as f32 * 8.2) + 14.0;

        let mut code_rows = div()
            .flex()
            .flex_col()
            .flex_none()
            .min_w_full()
            .py(px(10.0))
            .px(px(12.0))
            .gap(px(1.0))
            .font_family(t.mono_font_family.clone())
            .text_size(px((t.base_font_size - 2.0).max(12.5)))
            .line_height(relative(1.58))
            .text_color(t.syntax.plain);

        for (idx, hl_line) in lines.iter().enumerate() {
            let line_text = if hl_line.text.is_empty() {
                SharedString::from(" ")
            } else {
                SharedString::from(hl_line.text.clone())
            };
            let gpui_hl = hl_line.to_gpui_highlights(&t.syntax);
            let styled = if gpui_hl.is_empty() {
                StyledText::new(line_text)
            } else {
                StyledText::new(line_text).with_highlights(gpui_hl)
            };

            let mut row = div().flex().flex_row().items_start().whitespace_nowrap();
            if show_gutter {
                row = row.child(
                    div()
                        .w(px(gutter_width))
                        .flex_shrink_0()
                        .pr(px(12.0))
                        .text_right()
                        .text_size(px((t.base_font_size - 3.0).max(11.5)))
                        .text_color(t.code_gutter)
                        .child(format!("{}", idx + 1)),
                );
            }
            row = row.child(div().flex_shrink_0().child(styled));
            code_rows = code_rows.child(row);
        }

        card = card.child(
            HorizontalScrollBox::new(scroll_id, code_rows, t.is_dark)
                .bg(t.code_bg)
                .pad_bottom(px(6.0)),
        );

        if let Some(click_cb) = self.on_click {
            card = card
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    click_cb(window, cx);
                });
        }

        card.into_any_element()
    }
}

impl IntoElement for MermaidBlockView {
    type Element = ViewElement<Self>;

    fn into_element(self) -> Self::Element {
        ViewElement::new(self)
    }
}

fn hash_str(s: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    s.hash(&mut hasher);
    hasher.finish()
}
