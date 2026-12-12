//! Application-owned editor decoration and overview rendering.

mod brackets;
mod caret;
mod markers;
mod minimap;
mod reading;
mod relative;
mod scroll;

#[cfg(test)]
mod tests;

use std::{cell::RefCell, rc::Rc};

use gpui_kit::component::input::EditorState;
use gpui_kit::{
    AnyElement, App, Bounds, Element, ElementId, Entity, GlobalElementId, InspectorElementId,
    IntoElement as _, LayoutId, ParentElement as _, Pixels, Styled as _, Window, div,
};
use pinara_core::settings::{CursorMotion, TerminalCursorStyle, WhitespaceMode};

#[derive(Clone)]
struct GuideSettings {
    relative_line_numbers: bool,
    relative_font: gpui_kit::Font,
    minimap: bool,
    rulers: Vec<u16>,
    whitespace: Option<WhitespaceMode>,
    line_endings: bool,
    cursor_style: TerminalCursorStyle,
    cursor_motion: CursorMotion,
    font_weight: u16,
    font_ligatures: bool,
    tab_width: usize,
    bracket_guides: bool,
    horizontal_bracket_guides: bool,
    all_bracket_guides: bool,
    highlight_brackets: bool,
    sticky_scroll: bool,
    smooth_scroll: bool,
    color_preview: bool,
    inline_diagnostics: bool,
}

pub(super) struct EditorGuides {
    settings: GuideSettings,
    minimap: Rc<RefCell<minimap::MinimapState>>,
    markers: Rc<RefCell<markers::MarkerCache>>,
    caret: Rc<RefCell<caret::CaretClock>>,
    brackets: Rc<RefCell<brackets::BracketCache>>,
    scroll: Rc<RefCell<scroll::ScrollState>>,
}

impl EditorGuides {
    pub(super) fn gutter_style(&self) -> gpui_kit::component::input::GutterStyle {
        relative::gutter_style(self.settings.relative_line_numbers)
    }

    pub(super) fn new() -> Self {
        let settings = pinara_core::AppSettings::default();
        Self {
            settings: GuideSettings::from(&settings),
            minimap: Rc::default(),
            markers: Rc::default(),
            caret: Rc::default(),
            brackets: Rc::default(),
            scroll: Rc::default(),
        }
    }

    pub(super) fn apply_settings(&mut self, settings: &pinara_core::AppSettings) {
        let old_caret = (self.settings.cursor_style, self.settings.cursor_motion);
        self.settings = GuideSettings::from(settings);
        if !self.settings.highlight_brackets && !self.settings.bracket_guides {
            *self.brackets.borrow_mut() = brackets::BracketCache::default();
        }
        if !self.settings.minimap {
            *self.minimap.borrow_mut() = minimap::MinimapState::default();
        }
        if old_caret != (self.settings.cursor_style, self.settings.cursor_motion) {
            *self.caret.borrow_mut() = caret::CaretClock::default();
        }
    }

    pub(super) fn set_tab_width(&mut self, width: u8) {
        self.settings.tab_width = width as usize;
    }

    pub(super) fn wrap(
        &self,
        state: &Entity<EditorState>,
        editor: AnyElement,
        cx: &App,
    ) -> AnyElement {
        let editor = scroll::wrap(
            editor,
            state,
            self.scroll.clone(),
            self.settings.smooth_scroll,
            cx,
        );
        if !self.settings.minimap
            && self.settings.whitespace.is_none()
            && !self.settings.line_endings
            && self.settings.rulers.is_empty()
            && self.settings.cursor_style == TerminalCursorStyle::Bar
            && self.settings.cursor_motion == CursorMotion::Off
            && !self.settings.highlight_brackets
            && !self.settings.bracket_guides
            && !self.settings.sticky_scroll
            && !self.settings.color_preview
            && !self.settings.inline_diagnostics
            && !self.settings.relative_line_numbers
        {
            return editor;
        }
        let editor = GuidedEditor {
            editor,
            state: state.clone(),
            settings: self.settings.clone(),
            markers: self.markers.clone(),
            caret: self.caret.clone(),
            brackets: self.brackets.clone(),
        }
        .into_any_element();
        if !self.settings.minimap {
            return editor;
        }
        div()
            .flex()
            .size_full()
            .min_w_0()
            .min_h_0()
            .child(div().flex_1().min_w_0().h_full().child(editor))
            .child(minimap::element(
                state,
                self.minimap.clone(),
                self.settings.tab_width,
            ))
            .into_any_element()
    }
}

impl From<&pinara_core::AppSettings> for GuideSettings {
    fn from(settings: &pinara_core::AppSettings) -> Self {
        Self {
            relative_line_numbers: settings.line_numbers && settings.relative_line_numbers,
            relative_font: super::typography::EditorTypography::from_settings(settings).font,
            minimap: settings.minimap,
            rulers: settings.editor_rulers.clone(),
            // All uses GPUI's native markers, enabled by EditorAdapter::apply_settings.
            whitespace: (settings.render_whitespace
                && settings.whitespace_mode != WhitespaceMode::All)
                .then_some(settings.whitespace_mode),
            line_endings: settings.render_line_endings,
            cursor_style: settings.editor_cursor_style,
            cursor_motion: if settings.animations {
                settings.cursor_motion
            } else {
                CursorMotion::Off
            },
            font_weight: settings.editor_font_weight,
            font_ligatures: settings.editor_font_ligatures,
            tab_width: settings.tab_width as usize,
            bracket_guides: settings.bracket_guides,
            horizontal_bracket_guides: settings.horizontal_bracket_guides,
            all_bracket_guides: settings.all_bracket_guides,
            highlight_brackets: settings.highlight_brackets,
            sticky_scroll: settings.sticky_scroll,
            smooth_scroll: settings.animations && settings.smooth_scroll,
            color_preview: settings.color_preview,
            inline_diagnostics: settings.inline_diagnostics,
        }
    }
}

struct GuidedEditor {
    editor: AnyElement,
    state: Entity<EditorState>,
    settings: GuideSettings,
    markers: Rc<RefCell<markers::MarkerCache>>,
    caret: Rc<RefCell<caret::CaretClock>>,
    brackets: Rc<RefCell<brackets::BracketCache>>,
}

struct GuidePaint {
    relative: Option<relative::RelativePaint>,
    markers: Option<markers::MarkerPaint>,
    caret: Option<caret::CaretPaint>,
    reading: Option<reading::ReadingPaint>,
}

impl Element for GuidedEditor {
    type RequestLayoutState = ();
    type PrepaintState = GuidePaint;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        (self.editor.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        self.editor.prepaint(window, cx);
        brackets::refresh(&self.state, &self.settings, &self.brackets, window, cx);
        let mut reading = reading::prepare(
            &self.state,
            &self.settings,
            &self.brackets.borrow(),
            window,
            cx,
        );
        if let Some(reading) = &mut reading {
            reading.prepaint(window);
        }
        GuidePaint {
            relative: relative::prepare(self.state.read(cx), &self.settings, window, cx),
            markers: markers::prepare(
                self.state.read(cx),
                &self.settings,
                &mut self.markers.borrow_mut(),
                window,
                cx,
            ),
            caret: caret::prepare(&self.state, &self.settings, &self.caret, window, cx),
            reading,
        }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        data: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let native_style = (self.settings.cursor_style != TerminalCursorStyle::Bar
            || data.caret.is_some())
        .then(|| caret::suppress_native(&self.state, cx));
        self.editor.paint(window, cx);
        if let Some(style) = native_style {
            self.state
                .update(cx, |state, _| state.set_editor_style(style));
        }
        if let Some(markers) = &data.markers {
            markers.paint(window, cx);
        }
        if let Some(relative) = &data.relative {
            relative.paint(window, cx);
        }
        if let Some(caret) = &data.caret {
            caret.paint(window);
        }
        if let Some(reading) = &data.reading {
            reading.paint(&self.state, window, cx);
        }
    }
}

fn intersect(a: Bounds<Pixels>, b: Bounds<Pixels>) -> Option<Bounds<Pixels>> {
    let left = a.left().max(b.left());
    let right = a.right().min(b.right());
    let top = a.top().max(b.top());
    let bottom = a.bottom().min(b.bottom());
    (right > left && bottom > top)
        .then(|| Bounds::from_corners(gpui_kit::point(left, top), gpui_kit::point(right, bottom)))
}
