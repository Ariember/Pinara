//! Standalone GPUI [`MathView`] element for rendering inline or display LaTeX anywhere.

use std::cell::RefCell;
use std::rc::Rc;

use gpui_kit::{
    App, Bounds, Element, ElementId, GlobalElementId, InspectorElementId, LayoutId, Pixels, Style,
    Window, point, px, size,
};

use super::ast::MathNode;
use super::layout::{MathBox, MathStyle, layout_math, paint_math_box};
use super::parser::parse_latex;
use crate::theme::MathTheme;

/// Standalone reusable GPUI LaTeX math component.
///
/// Can be dropped directly into any GPUI `div()` via `MathView::display(latex, theme)` or
/// `MathView::inline(latex, theme)`.
pub struct MathView {
    ast: MathNode,
    theme: MathTheme,
    style: MathStyle,
    font_size: f32,
    pad_y: f32,
    measured: Rc<RefCell<Option<MathBox>>>,
}

impl MathView {
    /// Creates a centered display-style equation (`$$...$$`).
    pub fn display(latex: &str, theme: MathTheme) -> Self {
        let font_size = theme.display_font_size;
        Self {
            ast: parse_latex(latex),
            theme,
            style: MathStyle::Display,
            font_size,
            pad_y: 4.0,
            measured: Rc::new(RefCell::new(None)),
        }
    }

    /// Creates an inline-style equation (`$...$`) at the specified font size.
    pub fn inline(latex: &str, font_size: f32, theme: MathTheme) -> Self {
        Self {
            ast: parse_latex(latex),
            theme,
            style: MathStyle::Text,
            font_size,
            pad_y: 1.0,
            measured: Rc::new(RefCell::new(None)),
        }
    }

    /// Creates a [`MathView`] from an already-parsed [`MathNode`].
    pub fn from_ast(ast: MathNode, font_size: f32, style: MathStyle, theme: MathTheme) -> Self {
        Self {
            ast,
            theme,
            style,
            font_size,
            pad_y: if style == MathStyle::Display {
                4.0
            } else {
                1.0
            },
            measured: Rc::new(RefCell::new(None)),
        }
    }

    pub fn with_font_size(mut self, font_size: f32) -> Self {
        self.font_size = font_size;
        self
    }
}

impl Element for MathView {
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
        let mbox = layout_math(&self.ast, self.font_size, self.style, &self.theme, window);
        let measured_size = size(
            px(mbox.width.ceil() + 2.0),
            px(mbox.total_height().ceil() + self.pad_y * 2.0),
        );
        *self.measured.borrow_mut() = Some(mbox);

        let layout_id = window
            .request_measured_layout(Style::default(), move |_known, _available, _window, _cx| {
                measured_size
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
        let borrowed = self.measured.borrow();
        let Some(mbox) = borrowed.as_ref() else {
            return;
        };
        let origin_x = bounds.origin.x + px(1.0);
        let baseline_y = bounds.origin.y + px(self.pad_y + mbox.ascent);
        let _ = point(origin_x, baseline_y);
        paint_math_box(mbox, origin_x, baseline_y, window, cx);
    }
}
