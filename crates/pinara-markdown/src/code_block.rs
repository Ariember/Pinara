//! Standalone syntax-highlighted [`CodeBlockView`] GPUI component.
//!
//! Can be embedded independently inside any GPUI application without pulling in the full
//! Markdown parser or Weftleaf workspace.

use std::cell::RefCell;
use std::rc::Rc;

use gpui_kit::{
    App, BorderStyle, Bounds, ClipboardItem, Corners, CursorStyle, Edges, Element, ElementId,
    FontWeight, GlobalElementId, Hitbox, HitboxBehavior, Hsla, InspectorElementId,
    InteractiveElement as _, IntoElement, LayoutId, MouseButton, ParentElement as _, Pixels,
    ShapedLine, SharedString, StatefulInteractiveElement as _, Style, Styled as _, StyledText,
    TextAlign, Window, div, point, px, quad, relative, size, transparent_black,
};

use crate::hscroll::HorizontalScrollBox;
use crate::icons::MdIcon;
use crate::inline_flow::mono_font_spec;
use crate::selection::{
    MarkdownSelectionController, SelectableLine, SelectableSegment, SelectableSegmentKind,
};
use crate::syntax::{HighlightedLine, Language, highlight_code};
use crate::text_shaper::{GpuiTextShaper, TextRunSpec, TextShaper};
use crate::theme::{MarkdownTheme, radius};

pub type CodeCopyCallback = Rc<dyn Fn(String, &mut Window, &mut App) + 'static>;
pub type CodeClickCallback = Rc<dyn Fn(&mut Window, &mut App) + 'static>;

/// Standalone syntax-highlighted code block card with language badge, optional line numbers,
/// horizontal overflow scrolling, and one-click copy button.
pub struct CodeBlockView {
    id: ElementId,
    language: Option<String>,
    code: String,
    notice: Option<String>,
    theme: MarkdownTheme,
    show_line_numbers: bool,
    on_copy: Option<CodeCopyCallback>,
    on_click: Option<CodeClickCallback>,
    selection: Option<MarkdownSelectionController>,
}

impl CodeBlockView {
    pub fn new(
        id: impl Into<ElementId>,
        language: Option<String>,
        code: impl Into<String>,
        theme: &MarkdownTheme,
    ) -> Self {
        Self {
            id: id.into(),
            language,
            code: code.into(),
            notice: None,
            theme: theme.clone(),
            show_line_numbers: theme.show_code_line_numbers,
            on_copy: None,
            on_click: None,
            selection: None,
        }
    }

    pub fn notice(mut self, notice: Option<String>) -> Self {
        self.notice = notice;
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

    pub fn selection_controller(mut self, selection: Option<MarkdownSelectionController>) -> Self {
        self.selection = selection;
        self
    }
}

impl IntoElement for CodeBlockView {
    type Element = gpui_kit::AnyElement;

    fn into_element(self) -> Self::Element {
        let t = &self.theme;
        let lines = highlight_code(self.language.as_deref(), &self.code);
        let line_count = lines.len();
        let lang_label = Language::display_label(self.language.as_deref());
        let show_gutter = self.show_line_numbers && line_count > 1;
        let gutter_digits = line_count.to_string().len().max(2);
        let gutter_width = (gutter_digits as f32 * 8.2) + 14.0;

        let copy_payload = self.code.trim_end_matches(['\r', '\n']).to_string();
        let copy_cb = self.on_copy.clone();
        let copy_btn_id = ElementId::Name(SharedString::from(format!("{}-copy", self.id)));
        let scroll_id = ElementId::Name(SharedString::from(format!("{}-scroll", self.id)));
        let hover_bg = t.code_copy_hover_bg;

        use gpui_kit::base::TestSupportExt as _;
        let copy_button = div()
            .id(copy_btn_id)
            .test_support()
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
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                cx.write_to_clipboard(ClipboardItem::new_string(copy_payload.clone()));
                if let Some(cb) = &copy_cb {
                    cb(copy_payload.clone(), window, cx);
                }
            })
            .child(MdIcon::Copy.render(16.0, t.text_secondary))
            .child(pinara_core::tr!("editor.markdown.copy"));

        let header = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .px(px(12.0))
            .py(px(7.0))
            .bg(t.code_header_bg)
            .border_b_1()
            .border_color(t.code_border)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(MdIcon::Code.render(16.5, t.code_lang_badge_text))
                    .child(
                        div()
                            .px(px(7.0))
                            .py(px(1.5))
                            .rounded(radius::XS)
                            .bg(t.code_lang_badge_bg)
                            .text_size(px(11.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.code_lang_badge_text)
                            .child(lang_label),
                    )
                    .child(div().text_size(px(11.0)).text_color(t.text_muted).child(
                        if line_count == 1 {
                            pinara_core::tr!("editor.markdown.line_count_one").to_string()
                        } else {
                            pinara_core::tr!("editor.markdown.line_count_many", count = line_count)
                        },
                    )),
            )
            .child(copy_button);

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

        let code_font_size = (t.base_font_size - 2.0).max(12.5);
        let code_line_height = code_font_size * 1.58;
        let sel_bg = t.link.opacity(if t.is_dark { 0.34 } else { 0.22 });
        let code_block_sel_id = self.selection.as_ref().map(|s| s.next_block_id());

        for (idx, hl_line) in lines.iter().enumerate() {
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
            if let (Some(sel), Some(block_id)) = (&self.selection, code_block_sel_id) {
                row = row.child(div().flex_shrink_0().child(SelectableCodeLine::new(
                    ElementId::Name(SharedString::from(format!("{}-ln-{}", self.id, idx))),
                    hl_line,
                    t,
                    code_font_size,
                    code_line_height,
                    sel_bg,
                    block_id,
                    sel.clone(),
                )));
            } else {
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
                row = row.child(div().flex_shrink_0().child(styled));
            }
            code_rows = code_rows.child(row);
        }

        let mut card = div()
            .id(self.id)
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

        if let Some(notice) = self.notice {
            card = card.child(
                div()
                    .px(px(12.0))
                    .py(px(6.0))
                    .bg(t.warn_bg)
                    .border_b_1()
                    .border_color(t.warn_border)
                    .text_size(px(12.0))
                    .text_color(t.warn_text)
                    .child(notice),
            );
        }

        card = card
            .child(HorizontalScrollBox::new(scroll_id, code_rows, t.is_dark).pad_bottom(px(6.0)));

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

struct SelectableCodeLine {
    id: ElementId,
    text: String,
    runs: Vec<TextRunSpec>,
    font_size: f32,
    line_height: f32,
    selection_bg: Hsla,
    block_id: usize,
    selection: MarkdownSelectionController,
    shaped: Rc<RefCell<Option<Box<ShapedLine>>>>,
}

impl SelectableCodeLine {
    #[allow(clippy::too_many_arguments)]
    fn new(
        id: ElementId,
        hl: &HighlightedLine,
        theme: &MarkdownTheme,
        font_size: f32,
        line_height: f32,
        selection_bg: Hsla,
        block_id: usize,
        selection: MarkdownSelectionController,
    ) -> Self {
        let base_font = mono_font_spec(theme);
        let mut runs = Vec::new();
        let text = hl.text.clone();
        if !text.is_empty() {
            let mut cursor = 0usize;
            for (range, kind) in &hl.spans {
                let start = range.start.min(text.len());
                let end = range.end.min(text.len());
                if start > cursor && text.is_char_boundary(cursor) && text.is_char_boundary(start) {
                    runs.push(TextRunSpec {
                        text: text[cursor..start].to_string(),
                        font: base_font.clone(),
                        color: theme.syntax.plain,
                        background: None,
                        underline: None,
                        strikethrough: None,
                    });
                }
                if end > start && text.is_char_boundary(start) && text.is_char_boundary(end) {
                    let style = kind.highlight_style(&theme.syntax);
                    let mut font = base_font.clone();
                    if let Some(w) = style.font_weight {
                        font.weight = w;
                    }
                    if matches!(style.font_style, Some(gpui_kit::FontStyle::Italic)) {
                        font.italic = true;
                    }
                    runs.push(TextRunSpec {
                        text: text[start..end].to_string(),
                        font,
                        color: style.color.unwrap_or(theme.syntax.plain),
                        background: style.background_color,
                        underline: style.underline,
                        strikethrough: style.strikethrough,
                    });
                    cursor = end;
                }
            }
            if cursor < text.len() && text.is_char_boundary(cursor) {
                runs.push(TextRunSpec {
                    text: text[cursor..].to_string(),
                    font: base_font,
                    color: theme.syntax.plain,
                    background: None,
                    underline: None,
                    strikethrough: None,
                });
            }
        }
        Self {
            id,
            text,
            runs,
            font_size,
            line_height,
            selection_bg,
            block_id,
            selection,
            shaped: Rc::new(RefCell::new(None)),
        }
    }
}

struct SelectableCodeLinePrepaint {
    hitbox: Hitbox,
    line_idx: usize,
}

impl Element for SelectableCodeLine {
    type RequestLayoutState = ();
    type PrepaintState = SelectableCodeLinePrepaint;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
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
        let shaped = GpuiTextShaper(window).shape_runs(&self.runs, self.font_size);
        let width = f32::from(shaped.width).max(4.0);
        *self.shaped.borrow_mut() = Some(shaped);

        let mut style = Style::default();
        style.size.width = px(width).into();
        style.size.height = px(self.line_height).into();
        (window.request_layout(style, [], _cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        _cx: &mut App,
    ) -> Self::PrepaintState {
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        let ox = f32::from(bounds.origin.x);
        let oy = f32::from(bounds.origin.y);
        let oh = f32::from(bounds.size.height);

        let mut segments = Vec::new();
        if let Some(shaped) = self.shaped.borrow().as_ref() {
            if self.text.is_empty() {
                segments.push(SelectableSegment {
                    x_left: ox,
                    x_right: ox + 4.0,
                    byte_start: 0,
                    byte_end: 0,
                    kind: SelectableSegmentKind::Atomic,
                });
            } else {
                let mut stops = Vec::with_capacity(self.text.len() + 1);
                for (b, _) in self.text.char_indices() {
                    stops.push((b, ox + f32::from(shaped.x_for_index(b))));
                }
                let end_x = ox + f32::from(shaped.x_for_index(self.text.len()));
                stops.push((self.text.len(), end_x));
                segments.push(SelectableSegment {
                    x_left: ox,
                    x_right: end_x.max(ox + 4.0),
                    byte_start: 0,
                    byte_end: self.text.len(),
                    kind: SelectableSegmentKind::Shaped(stops),
                });
            }
        }

        let line_idx = self.selection.push_line(SelectableLine {
            block_id: self.block_id,
            y_top: oy,
            y_bottom: oy + oh,
            plain_text: self.text.clone(),
            separator_after: "\n",
            segments,
        });
        SelectableCodeLinePrepaint { hitbox, line_idx }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        if prepaint.hitbox.is_hovered(window) {
            window.set_cursor_style(CursorStyle::IBeam, &prepaint.hitbox);
        }
        if let Some((sx1, sx2)) = self.selection.highlight_x_range(prepaint.line_idx) {
            let sel_rect = Bounds::new(
                point(px(sx1), bounds.origin.y),
                size(px((sx2 - sx1).max(2.0)), bounds.size.height),
            );
            window.paint_quad(quad(
                sel_rect,
                Corners::all(px(2.0)),
                self.selection_bg,
                Edges::all(px(0.0)),
                transparent_black(),
                BorderStyle::Solid,
            ));
        }
        if let Some(shaped) = self.shaped.borrow().as_ref() {
            let lh = px(self.line_height);
            let _ = shaped.paint(bounds.origin, lh, TextAlign::Left, None, window, cx);
        }
    }
}
