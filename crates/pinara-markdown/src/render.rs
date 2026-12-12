//! Complete native GPUI [`MarkdownView`] component.
//!
//! Renders a [`MarkdownDocument`] with an Obsidian-inspired scholarly aesthetic:
//! - Crisp paper-white / warm-charcoal reading surface with centered reading measure
//! - Optional top document title & borderless "笔记属性" properties section with soft lavender tag pills
//! - Pastel tinted callout cards with embedded Line-Duotone SVG icons
//! - Native GPU-rendered inline & display LaTeX mathematics
//! - Multi-language syntax-highlighted code block cards with copy button
//! - True CJK + Latin baseline-aligned inline text flow
//! - Host-extensible callbacks for links, wikilinks, tags, images, block clicks, and code copy.

use std::path::{Component, Path};
use std::rc::Rc;

use gpui_kit::{
    AnyElement, App, BorderStyle, Bounds, Corners, DispatchPhase, Edges, ElementId, FontWeight,
    Hsla, InteractiveElement as _, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _,
    StyledImage as _, Window, canvas, div, img, px, quad, relative, transparent_black,
};

use crate::code_block::{CodeBlockView, CodeClickCallback, CodeCopyCallback};
use crate::hscroll::HorizontalScrollBox;
use crate::icons::MdIcon;
use crate::inline_flow::{InlineAction, InlineClickHandler, InlineFlowElement};
use crate::latex::MathView;
use crate::mermaid::{MermaidBlockView, MermaidDisplayMode};
use crate::parser::{
    Block, Frontmatter, FrontmatterValue, Inline, ListItem, MarkdownDocument, SourceSpan,
};
use crate::scroll::MarkdownScrollController;
use crate::selection::{
    MarkdownSelectionController, SelectableLine, SelectableSegment, SelectableSegmentKind,
};
use crate::table::{MarkdownTableView, TableCellSpec};
use crate::theme::{CalloutKind, MarkdownTheme, radius};

/// Request passed to a host application's custom image/embed renderer.
#[derive(Debug, Clone)]
pub struct ImageRenderRequest {
    pub id_index: usize,
    pub target: String,
    pub alt: String,
    pub is_remote: bool,
    pub is_wiki_embed: bool,
}

/// Metadata delivered when the user presses or clicks a top-level rendered block (e.g. to open
/// inline source editing in place).
#[derive(Debug, Clone, PartialEq)]
pub struct BlockActivation {
    pub span: SourceSpan,
    pub line: u32,
    pub is_display_math: bool,
    /// True when activating a single Markdown table cell in place (keeps the rendered table layout
    /// intact instead of expanding the entire table into raw Markdown source).
    pub is_table_cell: bool,
    /// Present when the click landed directly on an inline `$...$` formula inside the block:
    /// `(latex, zero_based_occurrence)`.
    pub clicked_inline_math: Option<(String, usize)>,
    /// Window-space pointer position on mouse-down, used to place the caret at the exact clicked
    /// character and support immediate press-and-drag text selection.
    pub click_position: Option<gpui_kit::Point<gpui_kit::Pixels>>,
}

type BlockPointerCallback =
    Rc<dyn Fn(gpui_kit::Point<gpui_kit::Pixels>, &mut Window, &mut App) + 'static>;

pub type LinkCallback = Rc<dyn Fn(String, bool, &mut Window, &mut App) + 'static>;
pub type WikiLinkCallback = Rc<dyn Fn(String, &mut Window, &mut App) + 'static>;
pub type TagCallback = Rc<dyn Fn(String, &mut Window, &mut App) + 'static>;
pub type TaskToggleCallback = Rc<dyn Fn(SourceSpan, bool, &mut Window, &mut App) + 'static>;
pub type BlockClickCallback = Rc<dyn Fn(u32, &mut Window, &mut App) + 'static>;
pub type BlockActivateCallback = Rc<dyn Fn(BlockActivation, &mut Window, &mut App) + 'static>;
pub type TitleActivateCallback = Rc<dyn Fn(&mut Window, &mut App) + 'static>;
pub type BackgroundMouseDownCallback = Rc<dyn Fn(&mut Window, &mut App) + 'static>;
pub type ImageRenderer = Rc<dyn Fn(ImageRenderRequest, &MarkdownTheme) -> AnyElement + 'static>;

/// Standalone reusable GPUI Markdown + LaTeX + Syntax-Highlighted Code viewer component.
pub struct MarkdownView<'a> {
    id: ElementId,
    document: &'a MarkdownDocument,
    theme: MarkdownTheme,
    document_title: Option<String>,
    document_title_element: Option<AnyElement>,
    on_title_activate: Option<TitleActivateCallback>,
    on_add_property: Option<TitleActivateCallback>,
    show_frontmatter: bool,
    compact_padding: bool,
    mermaid_scope: u64,
    mermaid_default_mode: MermaidDisplayMode,
    mermaid_mode_generation: u64,
    on_link: Option<LinkCallback>,
    on_wikilink: Option<WikiLinkCallback>,
    on_tag: Option<TagCallback>,
    on_task_toggle: Option<TaskToggleCallback>,
    on_block_click: Option<BlockClickCallback>,
    on_block_activate: Option<BlockActivateCallback>,
    on_background_mouse_down: Option<BackgroundMouseDownCallback>,
    active_edit: Option<(SourceSpan, bool, AnyElement)>,
    on_copy_code: Option<CodeCopyCallback>,
    image_renderer: Option<ImageRenderer>,
    image_directory: Option<&'a Path>,
    scroll_controller: Option<MarkdownScrollController>,
    selection_controller: Option<MarkdownSelectionController>,
    on_selection_focus: Option<BackgroundMouseDownCallback>,
}

impl<'a> MarkdownView<'a> {
    pub fn new(
        id: impl Into<ElementId>,
        document: &'a MarkdownDocument,
        theme: &MarkdownTheme,
    ) -> Self {
        Self {
            id: id.into(),
            document,
            theme: theme.clone(),
            document_title: None,
            document_title_element: None,
            on_title_activate: None,
            on_add_property: None,
            show_frontmatter: true,
            compact_padding: false,
            mermaid_scope: 0,
            mermaid_default_mode: MermaidDisplayMode::Diagram,
            mermaid_mode_generation: 0,
            on_link: None,
            on_wikilink: None,
            on_tag: None,
            on_task_toggle: None,
            on_block_click: None,
            on_block_activate: None,
            on_background_mouse_down: None,
            active_edit: None,
            on_copy_code: None,
            image_renderer: None,
            image_directory: None,
            scroll_controller: None,
            selection_controller: None,
            on_selection_focus: None,
        }
    }

    /// Sets an optional top-level note title displayed above the properties section
    /// (matching Obsidian's inline file title layout).
    pub fn document_title(mut self, title: impl Into<String>) -> Self {
        let t = title.into();
        if !t.trim().is_empty() {
            self.document_title = Some(t);
        }
        self
    }

    /// Replaces the rendered top-level note title with a custom element (e.g. inline title editor).
    pub fn document_title_element(mut self, element: AnyElement) -> Self {
        self.document_title_element = Some(element);
        self
    }

    /// Invoked when the user clicks the rendered top-level note title to edit it inline.
    pub fn on_title_activate(mut self, handler: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_title_activate = Some(Rc::new(handler));
        self
    }

    /// Invoked when the user clicks the "+ 添加属性" action on the frontmatter panel header.
    pub fn on_add_property(mut self, handler: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_add_property = Some(Rc::new(handler));
        self
    }

    pub fn show_frontmatter(mut self, show: bool) -> Self {
        self.show_frontmatter = show;
        self
    }

    /// Reduces outer horizontal padding for narrow split panes.
    pub fn compact_padding(mut self, compact: bool) -> Self {
        self.compact_padding = compact;
        self
    }

    /// Scopes per-block Mermaid UI state (diagram/source mode & zoom) to a document ID.
    pub fn mermaid_scope(mut self, scope: u64) -> Self {
        self.mermaid_scope = scope;
        self
    }

    /// Sets the initial or synced display mode (`Diagram` or `Source`) for Mermaid blocks.
    pub fn mermaid_default_mode(mut self, mode: MermaidDisplayMode) -> Self {
        self.mermaid_default_mode = mode;
        self
    }

    /// Incremented by host-level "switch all Mermaid blocks" toggles to synchronize cards.
    pub fn mermaid_mode_generation(mut self, generation: u64) -> Self {
        self.mermaid_mode_generation = generation;
        self
    }

    pub fn on_link(mut self, f: impl Fn(String, bool, &mut Window, &mut App) + 'static) -> Self {
        self.on_link = Some(Rc::new(f));
        self
    }

    pub fn on_wikilink(mut self, f: impl Fn(String, &mut Window, &mut App) + 'static) -> Self {
        self.on_wikilink = Some(Rc::new(f));
        self
    }

    pub fn on_tag(mut self, f: impl Fn(String, &mut Window, &mut App) + 'static) -> Self {
        self.on_tag = Some(Rc::new(f));
        self
    }

    /// Invoked when the user clicks a GFM task list checkbox (`- [ ]` / `- [x]`) to toggle its
    /// checked state directly without entering raw source editing.
    pub fn on_task_toggle(
        mut self,
        f: impl Fn(SourceSpan, bool, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_task_toggle = Some(Rc::new(f));
        self
    }

    pub fn on_block_click(mut self, f: impl Fn(u32, &mut Window, &mut App) + 'static) -> Self {
        self.on_block_click = Some(Rc::new(f));
        self
    }

    /// Invoked when the user single-clicks a top-level rendered block (frontmatter, heading,
    /// paragraph, math, callout, blockquote, list, table, code, mermaid, rule, HTML, or footnote).
    pub fn on_block_activate(
        mut self,
        f: impl Fn(BlockActivation, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_block_activate = Some(Rc::new(f));
        self
    }

    /// Invoked on left mouse-down on the blank preview background outside clickable blocks and the
    /// active inline editor (used to exit inline block editing).
    pub fn on_background_mouse_down(mut self, f: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_background_mouse_down = Some(Rc::new(f));
        self
    }

    /// Replaces the top-level block(s) overlapping `span` with a host-provided inline editor
    /// element (or inserts it at `span.start` when `span` currently matches no parsed block).
    pub fn active_edit_span(mut self, span: SourceSpan, editor: AnyElement) -> Self {
        self.active_edit = Some((span, false, editor));
        self
    }

    /// Splices a host-provided inline cell editor directly into the matching cell of a rendered
    /// Markdown table while keeping the rest of the table rendered as a styled table.
    pub fn active_edit_table_cell(mut self, span: SourceSpan, editor: AnyElement) -> Self {
        self.active_edit = Some((span, true, editor));
        self
    }

    pub fn on_copy_code(mut self, f: impl Fn(String, &mut Window, &mut App) + 'static) -> Self {
        self.on_copy_code = Some(Rc::new(f));
        self
    }

    pub fn image_renderer(
        mut self,
        f: impl Fn(ImageRenderRequest, &MarkdownTheme) -> AnyElement + 'static,
    ) -> Self {
        self.image_renderer = Some(Rc::new(f));
        self
    }

    /// Attaches a [`MarkdownScrollController`] for programmatic heading/line jumps and live active
    /// heading tracking.
    pub fn scroll_controller(mut self, controller: MarkdownScrollController) -> Self {
        self.scroll_controller = Some(controller);
        self
    }

    /// Attaches a [`MarkdownSelectionController`] to enable native read-only rendered text
    /// selection & clipboard copy (used by Reading view).
    pub fn selection_controller(mut self, controller: MarkdownSelectionController) -> Self {
        self.selection_controller = Some(controller);
        self
    }

    /// Invoked on mouse press inside a selectable Reading view so the host can focus its
    /// keybinding target (enabling `Ctrl+C` / `Ctrl+A`) and activate split panes.
    pub fn on_selection_focus(mut self, f: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_selection_focus = Some(Rc::new(f));
        self
    }

    fn inline_click_handler(
        &self,
        block_activation: Option<(SourceSpan, u32, bool, bool)>,
    ) -> Option<InlineClickHandler> {
        let on_link = self.on_link.clone();
        let on_wikilink = self.on_wikilink.clone();
        let on_tag = self.on_tag.clone();
        let on_activate = self.on_block_activate.clone();

        if on_link.is_none()
            && on_wikilink.is_none()
            && on_tag.is_none()
            && (on_activate.is_none() || block_activation.is_none())
        {
            // Still handle external links via default browser in standalone mode!
            return Some(Rc::new(|action, _window, cx| {
                if let InlineAction::Link {
                    url,
                    is_external: true,
                } = action
                {
                    cx.open_url(&url);
                }
            }));
        }

        Some(Rc::new(move |action, window, cx| match action {
            InlineAction::Link { url, is_external } => {
                if let Some(cb) = &on_link {
                    cb(url, is_external, window, cx);
                } else if is_external {
                    cx.open_url(&url);
                }
            }
            InlineAction::WikiLink { raw_target } => {
                if let Some(cb) = &on_wikilink {
                    cb(raw_target, window, cx);
                }
            }
            InlineAction::Tag(tag) => {
                if let Some(cb) = &on_tag {
                    cb(tag, window, cx);
                }
            }
            InlineAction::InlineMath { latex, occurrence } => {
                if let (Some(cb), Some((span, line, is_display_math, is_table_cell))) =
                    (&on_activate, block_activation)
                {
                    cb(
                        BlockActivation {
                            span,
                            line,
                            is_display_math,
                            is_table_cell,
                            clicked_inline_math: Some((latex, occurrence)),
                            click_position: None,
                        },
                        window,
                        cx,
                    );
                }
            }
        }))
    }

    fn top_level_click_callback(
        &self,
        span: SourceSpan,
        line: u32,
        is_display_math: bool,
    ) -> Option<CodeClickCallback> {
        if let Some(cb) = &self.on_block_activate {
            let cb = cb.clone();
            return Some(Rc::new(move |window, cx| {
                cb(
                    BlockActivation {
                        span,
                        line,
                        is_display_math,
                        is_table_cell: false,
                        clicked_inline_math: None,
                        click_position: None,
                    },
                    window,
                    cx,
                );
            }));
        }
        if let Some(cb) = &self.on_block_click
            && line > 0
        {
            let cb = cb.clone();
            return Some(Rc::new(move |window, cx| {
                cb(line, window, cx);
            }));
        }
        None
    }

    fn top_level_pointer_callback(
        &self,
        span: SourceSpan,
        line: u32,
        is_display_math: bool,
    ) -> Option<BlockPointerCallback> {
        if let Some(cb) = &self.on_block_activate {
            let cb = cb.clone();
            return Some(Rc::new(move |position, window, cx| {
                cb(
                    BlockActivation {
                        span,
                        line,
                        is_display_math,
                        is_table_cell: false,
                        clicked_inline_math: None,
                        click_position: Some(position),
                    },
                    window,
                    cx,
                );
            }));
        }
        if let Some(cb) = &self.on_block_click
            && line > 0
        {
            let cb = cb.clone();
            return Some(Rc::new(move |_, window, cx| {
                cb(line, window, cx);
            }));
        }
        None
    }

    fn inline_math_click_enabled(&self) -> bool {
        self.on_block_activate.is_some()
    }

    fn render_frontmatter(&self, fm: &Frontmatter, id_counter: &mut usize) -> AnyElement {
        let t = &self.theme;
        let on_tag = self.on_tag.clone();

        *id_counter += 1;
        let fm_id = *id_counter;
        let on_add_property = self.on_add_property.clone();
        let hover_bg = t.alias_chip_hover;
        let mut header_row = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .mb(px(3.0))
            .child(
                div()
                    .text_size(px(13.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.property_label)
                    .child(pinara_core::tr!("editor.markdown.frontmatter_title")),
            );
        if let Some(cb) = on_add_property {
            header_row = header_row.child(
                div()
                    .id(("md-fm-add-prop", fm_id))
                    .px(px(7.0))
                    .py(px(2.0))
                    .rounded(radius::SM)
                    .text_size(px(12.0))
                    .text_color(t.property_label)
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        cb(window, cx);
                    })
                    .child(pinara_core::tr!("editor.markdown.frontmatter_add_property")),
            );
        }

        let mut panel = div()
            .id(("md-frontmatter", fm_id))
            .flex()
            .flex_col()
            .w_full()
            .gap(px(5.0))
            .pb(px(12.0))
            .mb(px(6.0))
            .border_b_1()
            .border_color(t.border_subtle)
            .child(header_row);

        for prop in &fm.properties {
            let key_lower = prop.key.to_ascii_lowercase();
            // Skip repeating `title` inside properties if it is already shown as the top note title.
            if key_lower == "title" && self.document_title.as_deref() == fm.title.as_deref() {
                continue;
            }

            let icon = match key_lower.as_str() {
                "aliases" | "alias" => MdIcon::Aliases,
                "tags" | "tag" => MdIcon::Tag,
                _ => match &prop.value {
                    FrontmatterValue::List(_) => MdIcon::PropertyList,
                    _ => MdIcon::PropertyText,
                },
            };

            let mut values_wrap = div()
                .flex()
                .flex_row()
                .flex_wrap()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap_x(px(8.0))
                .gap_y(px(5.0));

            match &prop.value {
                FrontmatterValue::List(items) if matches!(key_lower.as_str(), "tags" | "tag") => {
                    for tag in items {
                        *id_counter += 1;
                        let tag_id = *id_counter;
                        let tag_val = tag.clone();
                        let tag_cb = on_tag.clone();
                        let hover_bg = t.tag_hover_bg;
                        let mut pill = div()
                            .id(("md-fm-tag", tag_id))
                            .px(px(10.0))
                            .py(px(2.5))
                            .rounded_full()
                            .bg(t.tag_bg)
                            .border_1()
                            .border_color(t.tag_border)
                            .text_size(px(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.tag_text)
                            .hover(move |s| s.bg(hover_bg))
                            .child(tag.clone());
                        if tag_cb.is_some() {
                            pill = pill
                                .cursor_pointer()
                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .on_click(move |_, window, cx| {
                                    cx.stop_propagation();
                                    if let Some(cb) = &tag_cb {
                                        cb(tag_val.clone(), window, cx);
                                    }
                                });
                        }
                        values_wrap = values_wrap.child(pill);
                    }
                }
                FrontmatterValue::List(items) => {
                    for item in items {
                        let hover_bg = t.alias_chip_hover;
                        values_wrap = values_wrap.child(
                            div()
                                .px(px(6.0))
                                .py(px(2.0))
                                .rounded(radius::SM)
                                .bg(t.alias_chip_bg)
                                .hover(move |s| s.bg(hover_bg))
                                .text_size(px(13.5))
                                .text_color(t.alias_chip_text)
                                .child(item.clone()),
                        );
                    }
                }
                FrontmatterValue::Scalar(s) | FrontmatterValue::Nested(s) => {
                    values_wrap = values_wrap.child(
                        div()
                            .text_size(px(13.5))
                            .text_color(t.alias_chip_text)
                            .child(s.clone()),
                    );
                }
            }

            let row = div()
                .flex()
                .flex_row()
                .items_start()
                .gap(px(12.0))
                .py(px(2.0))
                .child(
                    div()
                        .w(px(128.0))
                        .flex_shrink_0()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .pt(px(2.5))
                        .child(icon.render(17.5, t.property_icon))
                        .child(
                            div()
                                .text_size(px(13.5))
                                .text_color(t.property_label)
                                .truncate()
                                .child(prop.key.clone()),
                        ),
                )
                .child(values_wrap);

            panel = panel.child(row);
        }

        if let Some(cb) = self.top_level_pointer_callback(fm.span, fm.range.start_line, false) {
            panel = panel.on_mouse_down(MouseButton::Left, move |event, window, cx| {
                cx.stop_propagation();
                cb(event.position, window, cx);
            });
        }

        panel.into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_block(
        &self,
        block: &Block,
        list_depth: usize,
        top_level: bool,
        id_counter: &mut usize,
        mut heading_counter: Option<&mut usize>,
        inline_handler: &Option<InlineClickHandler>,
        active_cell_edit: &mut Option<(SourceSpan, AnyElement)>,
    ) -> AnyElement {
        *id_counter += 1;
        let block_id = *id_counter;
        let t = &self.theme;
        let inline_math_click = self.inline_math_click_enabled();
        let top_click = if top_level {
            self.top_level_click_callback(
                block.span(),
                block.range().start_line,
                block.is_display_math(),
            )
        } else {
            None
        };
        let top_pointer = if top_level {
            self.top_level_pointer_callback(
                block.span(),
                block.range().start_line,
                block.is_display_math(),
            )
        } else {
            None
        };

        match block {
            Block::Heading {
                level,
                inlines,
                range,
                ..
            } => {
                let heading_index = heading_counter.as_deref_mut().map(|c| {
                    let idx = *c;
                    *c += 1;
                    idx
                });
                let (font_px, mt_px, mb_px, weight, heading_color) =
                    t.heading_metrics(*level, self.compact_padding);
                let flow = InlineFlowElement::new(
                    ("md-h-flow", block_id),
                    inlines,
                    t,
                    font_px,
                    heading_color,
                    weight,
                    inline_handler.clone(),
                )
                .with_line_height(1.38)
                .with_inline_math_click(inline_math_click)
                .with_selection(self.selection_controller.clone());

                let mut el = div()
                    .id(("md-h", block_id))
                    .relative()
                    .w_full()
                    .mt(px(mt_px))
                    .mb(px(mb_px))
                    .child(flow);

                if let (Some(ctrl), Some(h_idx)) = (&self.scroll_controller, heading_index) {
                    let ctrl = ctrl.clone();
                    let line = range.start_line;
                    el = el.child(
                        canvas(
                            move |bounds, window, _| {
                                let unscrolled_top = bounds.origin.y - window.element_offset().y;
                                ctrl.record_heading(h_idx, line, unscrolled_top);
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_0(),
                    );
                }

                if let Some(cb) = top_pointer {
                    el = el.on_mouse_down(MouseButton::Left, move |event, window, cx| {
                        cx.stop_propagation();
                        cb(event.position, window, cx);
                    });
                }
                el.into_any_element()
            }
            Block::Paragraph { inlines, .. } => {
                let media_items = extract_media_inlines(inlines);
                let has_non_media = has_visible_non_media(inlines);

                let mut col = div()
                    .id(("md-p", block_id))
                    .flex()
                    .flex_col()
                    .w_full()
                    .gap(px(8.0))
                    .my(px(4.0));

                if has_non_media {
                    let flow = InlineFlowElement::new(
                        ("md-p-flow", block_id),
                        inlines,
                        t,
                        t.base_font_size,
                        t.text_primary,
                        FontWeight::NORMAL,
                        inline_handler.clone(),
                    )
                    .with_inline_math_click(inline_math_click)
                    .with_selection(self.selection_controller.clone());
                    col = col.child(flow);
                }

                for (target, alt, is_remote, is_wiki_embed) in media_items {
                    *id_counter += 1;
                    let media_id = *id_counter;
                    col = col.child(self.render_media(ImageRenderRequest {
                        id_index: media_id,
                        target,
                        alt,
                        is_remote,
                        is_wiki_embed,
                    }));
                }

                if let Some(cb) = top_pointer {
                    col = col.on_mouse_down(MouseButton::Left, move |event, window, cx| {
                        cx.stop_propagation();
                        cb(event.position, window, cx);
                    });
                }
                col.into_any_element()
            }
            Block::DisplayMath { latex, .. } => {
                let math_view = MathView::display(latex, t.math.clone());
                let mut scroll_box =
                    HorizontalScrollBox::new(("md-math", block_id), math_view, t.is_dark)
                        .center_when_fits(true)
                        .my(px(8.0))
                        .pad_x(px(12.0))
                        .pad_top(px(8.0))
                        .pad_bottom(px(14.0))
                        .rounded(radius::MD);

                if let Some(cb) = top_pointer {
                    scroll_box = scroll_box
                        .cursor_text()
                        .hover_bg(t.surface_subtle)
                        .on_mouse_down(cb);
                }
                if let Some(sel) = self.selection_controller.clone() {
                    let latex_copy = format!("$$\n{}\n$$", latex.trim());
                    let sel_bg = t.link.opacity(if t.is_dark { 0.34 } else { 0.22 });
                    div()
                        .relative()
                        .w_full()
                        .child(scroll_box)
                        .child(
                            canvas(
                                move |bounds: Bounds<gpui_kit::Pixels>, _, _| {
                                    let bid = sel.next_block_id();
                                    let x_left: f32 = bounds.origin.x.into();
                                    let x_right: f32 = (bounds.origin.x + bounds.size.width).into();
                                    let y_top: f32 = bounds.origin.y.into();
                                    let y_bottom: f32 =
                                        (bounds.origin.y + bounds.size.height).into();
                                    let len = latex_copy.len();
                                    let line_idx = sel.push_line(SelectableLine {
                                        block_id: bid,
                                        y_top,
                                        y_bottom,
                                        plain_text: latex_copy.clone(),
                                        separator_after: "\n",
                                        segments: vec![SelectableSegment {
                                            x_left,
                                            x_right,
                                            byte_start: 0,
                                            byte_end: len,
                                            kind: SelectableSegmentKind::Atomic,
                                        }],
                                    });
                                    (sel.clone(), line_idx)
                                },
                                move |bounds, (sel, line_idx), window, _| {
                                    if sel.highlight_x_range(line_idx).is_some() {
                                        window.paint_quad(quad(
                                            bounds,
                                            Corners::all(radius::MD),
                                            sel_bg,
                                            Edges::all(px(0.0)),
                                            transparent_black(),
                                            BorderStyle::Solid,
                                        ));
                                    }
                                },
                            )
                            .absolute()
                            .inset_0(),
                        )
                        .into_any_element()
                } else {
                    scroll_box.into_any_element()
                }
            }
            Block::Mermaid { code, .. } => {
                let mut view = MermaidBlockView::new(("md-mermaid", block_id), code.clone(), t)
                    .state_scope(self.mermaid_scope)
                    .default_mode(self.mermaid_default_mode)
                    .mode_generation(self.mermaid_mode_generation);

                if let Some(cb) = &self.on_copy_code {
                    view = view.on_copy(cb.clone());
                }
                if let Some(cb) = top_click {
                    view = view.on_click(cb);
                }
                view.into_any_element()
            }
            Block::CodeBlock {
                language,
                code,
                indented,
                notice,
                ..
            } => {
                if *indented {
                    return self.render_indented_code_block(block_id, code, top_pointer);
                }

                let mut view =
                    CodeBlockView::new(("md-code", block_id), language.clone(), code.clone(), t)
                        .notice(notice.clone())
                        .selection_controller(self.selection_controller.clone());

                if let Some(cb) = &self.on_copy_code {
                    view = view.on_copy(cb.clone());
                }
                if let Some(cb) = top_click {
                    view = view.on_click(cb);
                }
                view.into_element()
            }
            Block::Callout {
                kind,
                title,
                blocks,
                ..
            } => {
                let colors = t.callout_colors(*kind);
                let icon = callout_icon(*kind);

                let title_flow = InlineFlowElement::new(
                    ("md-co-title", block_id),
                    title,
                    t,
                    t.base_font_size * 0.96,
                    colors.title,
                    FontWeight::SEMIBOLD,
                    inline_handler.clone(),
                )
                .with_line_height(1.4)
                .with_inline_math_click(inline_math_click)
                .with_selection(self.selection_controller.clone());

                let header = div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(icon.render(20.0, colors.icon))
                    .child(div().flex_1().min_w_0().child(title_flow));

                let mut card = div()
                    .id(("md-callout", block_id))
                    .flex()
                    .flex_col()
                    .w_full()
                    .my(px(8.0))
                    .px(px(18.0))
                    .py(px(12.0))
                    .gap(px(5.0))
                    .rounded(radius::LG)
                    .bg(colors.bg)
                    .border_1()
                    .border_color(colors.border)
                    .child(header);

                if !blocks.is_empty() {
                    let mut body = div().flex().flex_col().w_full().gap(px(4.0)).pt(px(2.0));
                    let mut no_cell_edit = None;
                    for child in blocks {
                        body = body.child(self.render_block(
                            child,
                            list_depth,
                            false,
                            id_counter,
                            heading_counter.as_deref_mut(),
                            inline_handler,
                            &mut no_cell_edit,
                        ));
                    }
                    card = card.child(body);
                }

                if let Some(cb) = top_pointer {
                    card = card.on_mouse_down(MouseButton::Left, move |event, window, cx| {
                        cx.stop_propagation();
                        cb(event.position, window, cx);
                    });
                }

                card.into_any_element()
            }
            Block::BlockQuote { blocks, .. } => {
                let mut inner = div().flex().flex_col().flex_1().min_w_0().gap(px(4.0));
                for child in blocks {
                    inner = inner.child(self.render_block_tinted(
                        child,
                        t.blockquote_text,
                        list_depth,
                        id_counter,
                        heading_counter.as_deref_mut(),
                        inline_handler,
                    ));
                }

                let mut bq = div()
                    .id(("md-bq", block_id))
                    .flex()
                    .flex_row()
                    .w_full()
                    .my(px(8.0))
                    .py(px(10.0))
                    .pl(px(14.0))
                    .pr(px(14.0))
                    .gap(px(12.0))
                    .rounded_r(radius::LG)
                    .bg(t.blockquote_bg)
                    .border_l_4()
                    .border_color(t.blockquote_bar)
                    .child(inner);

                if let Some(cb) = top_pointer {
                    bq = bq.on_mouse_down(MouseButton::Left, move |event, window, cx| {
                        cx.stop_propagation();
                        cb(event.position, window, cx);
                    });
                }

                bq.into_any_element()
            }
            Block::List {
                ordered_start,
                items,
                ..
            } => {
                let mut list = div()
                    .id(("md-list", block_id))
                    .flex()
                    .flex_col()
                    .w_full()
                    .my(px(4.0))
                    .gap(px(5.0))
                    .pl(px(if list_depth == 0 { 4.0 } else { 14.0 }));
                for (idx, item) in items.iter().enumerate() {
                    list = list.child(self.render_list_item(
                        item,
                        ordered_start.map(|s| s + idx as u64),
                        list_depth,
                        id_counter,
                        heading_counter.as_deref_mut(),
                        inline_handler,
                    ));
                }
                if let Some(cb) = top_pointer {
                    list = list.on_mouse_down(MouseButton::Left, move |event, window, cx| {
                        cx.stop_propagation();
                        cb(event.position, window, cx);
                    });
                }
                list.into_any_element()
            }
            Block::Table {
                alignments,
                headers,
                header_spans,
                rows,
                row_spans,
                range,
                span: table_span,
            } => {
                let table_line = range.start_line;
                let mut header_specs = Vec::with_capacity(headers.len());
                for (c_idx, cell) in headers.iter().enumerate() {
                    *id_counter += 1;
                    let cell_id = *id_counter;
                    let cell_span = header_spans.get(c_idx).copied();
                    let is_active_cell = cell_span.is_some()
                        && active_cell_edit
                            .as_ref()
                            .is_some_and(|(s, _)| Some(*s) == cell_span);
                    let active_editor = if is_active_cell {
                        active_cell_edit.take().map(|(_, el)| el)
                    } else {
                        None
                    };
                    let cell_inline_handler = if top_level {
                        cell_span.and_then(|cs| {
                            self.inline_click_handler(Some((cs, table_line, false, true)))
                        })
                    } else {
                        inline_handler.clone()
                    };
                    header_specs.push(TableCellSpec {
                        cell_id,
                        inlines: cell.clone(),
                        span: cell_span,
                        inline_handler: cell_inline_handler,
                        active_editor,
                    });
                }

                let mut row_specs = Vec::with_capacity(rows.len());
                for (r_idx, row) in rows.iter().enumerate() {
                    let mut cells = Vec::with_capacity(row.len());
                    for (c_idx, cell) in row.iter().enumerate() {
                        *id_counter += 1;
                        let cell_id = *id_counter;
                        let cell_span = row_spans.get(r_idx).and_then(|r| r.get(c_idx)).copied();
                        let is_active_cell = cell_span.is_some()
                            && active_cell_edit
                                .as_ref()
                                .is_some_and(|(s, _)| Some(*s) == cell_span);
                        let active_editor = if is_active_cell {
                            active_cell_edit.take().map(|(_, el)| el)
                        } else {
                            None
                        };
                        let cell_inline_handler = if top_level {
                            cell_span.and_then(|cs| {
                                self.inline_click_handler(Some((cs, table_line, false, true)))
                            })
                        } else {
                            inline_handler.clone()
                        };
                        cells.push(TableCellSpec {
                            cell_id,
                            inlines: cell.clone(),
                            span: cell_span,
                            inline_handler: cell_inline_handler,
                            active_editor,
                        });
                    }
                    row_specs.push(cells);
                }

                MarkdownTableView {
                    block_id,
                    table_line,
                    table_span: *table_span,
                    top_level,
                    theme: t.clone(),
                    alignments: alignments.clone(),
                    headers: header_specs,
                    rows: row_specs,
                    inline_math_click,
                    on_block_activate: self.on_block_activate.clone(),
                    selection: self.selection_controller.clone(),
                }
                .into_any_element()
            }
            Block::ThematicBreak { .. } => {
                let mut hr = div()
                    .id(("md-hr", block_id))
                    .w_full()
                    .my(px(10.0))
                    .py(px(8.0))
                    .child(div().w_full().h(px(1.0)).bg(t.border));
                if let Some(cb) = top_pointer {
                    hr = hr.on_mouse_down(MouseButton::Left, move |event, window, cx| {
                        cx.stop_propagation();
                        cb(event.position, window, cx);
                    });
                }
                hr.into_any_element()
            }
            Block::RawHtml { raw, .. } => {
                let mut html_card = div()
                    .id(("md-raw-html", block_id))
                    .flex()
                    .flex_col()
                    .w_full()
                    .my(px(8.0))
                    .p(px(12.0))
                    .gap(px(4.0))
                    .rounded(radius::LG)
                    .bg(t.surface_subtle)
                    .border_1()
                    .border_color(t.border)
                    .child(
                        div()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.text_muted)
                            .child(pinara_core::tr!("editor.markdown.raw_html_isolated")),
                    )
                    .child(
                        div()
                            .font_family(t.mono_font_family.clone())
                            .text_size(px(12.5))
                            .line_height(relative(1.5))
                            .text_color(t.text_secondary)
                            .child(raw.trim_end().to_string()),
                    );
                if let Some(cb) = top_pointer {
                    html_card =
                        html_card.on_mouse_down(MouseButton::Left, move |event, window, cx| {
                            cx.stop_propagation();
                            cb(event.position, window, cx);
                        });
                }
                html_card.into_any_element()
            }
        }
    }

    fn render_indented_code_block(
        &self,
        block_id: usize,
        code: &str,
        top_pointer: Option<BlockPointerCallback>,
    ) -> AnyElement {
        let t = &self.theme;
        let fs = (t.base_font_size * 0.87).max(11.5);
        let trimmed = code.trim_end_matches(['\r', '\n']);

        let mut lines_col = div()
            .flex()
            .flex_col()
            .items_start()
            .flex_none()
            .min_w_full()
            .gap(px(2.0));

        if trimmed.is_empty() {
            lines_col = lines_col.child(div().h(px(fs * 1.45)));
        } else {
            for raw_line in trimmed.split('\n') {
                let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
                if line.is_empty() {
                    lines_col = lines_col.child(div().h(px(fs * 1.45)));
                } else {
                    let display = if line.contains('\t') {
                        line.replace('\t', "    ")
                    } else {
                        line.to_string()
                    };
                    lines_col = lines_col.child(
                        div()
                            .flex_shrink_0()
                            .whitespace_nowrap()
                            .px(px(6.5))
                            .py(px(2.0))
                            .rounded(px(4.5))
                            .bg(t.inline_code_bg)
                            .font_family(t.mono_font_family.clone())
                            .text_size(px(fs))
                            .line_height(relative(1.5))
                            .text_color(t.inline_code_text)
                            .child(SharedString::from(display)),
                    );
                }
            }
        }

        // Obsidian-style indented code line(s): subtle left indentation guide + compact inline-tinted
        // monospace strip with horizontal scrolling for long lines.
        let scroll_lines =
            HorizontalScrollBox::new(("md-indented-code-scroll", block_id), lines_col, t.is_dark)
                .pad_bottom(px(8.0));

        let mut container = div()
            .id(("md-indented-code", block_id))
            .relative()
            .flex()
            .flex_col()
            .w_full()
            .my(px(4.0))
            .pl(px(28.0))
            .child(
                div()
                    .absolute()
                    .left(px(10.0))
                    .top(px(2.0))
                    .bottom(px(2.0))
                    .w(px(1.0))
                    .bg(t.border),
            )
            .child(scroll_lines);

        if let Some(cb) = top_pointer {
            container = container.cursor_text().on_mouse_down(
                MouseButton::Left,
                move |event, window, cx| {
                    cx.stop_propagation();
                    cb(event.position, window, cx);
                },
            );
        }

        container.into_any_element()
    }

    fn render_block_tinted(
        &self,
        block: &Block,
        tint: Hsla,
        list_depth: usize,
        id_counter: &mut usize,
        heading_counter: Option<&mut usize>,
        inline_handler: &Option<InlineClickHandler>,
    ) -> AnyElement {
        if let Block::Paragraph { inlines, .. } = block {
            *id_counter += 1;
            let pid = *id_counter;
            return InlineFlowElement::new(
                ("md-bq-p", pid),
                inlines,
                &self.theme,
                self.theme.base_font_size,
                tint,
                FontWeight::NORMAL,
                inline_handler.clone(),
            )
            .with_inline_math_click(self.inline_math_click_enabled())
            .with_selection(self.selection_controller.clone())
            .into_any_element();
        }
        let mut no_cell_edit = None;
        self.render_block(
            block,
            list_depth,
            false,
            id_counter,
            heading_counter,
            inline_handler,
            &mut no_cell_edit,
        )
    }

    fn render_list_item(
        &self,
        item: &ListItem,
        ordered_num: Option<u64>,
        list_depth: usize,
        id_counter: &mut usize,
        mut heading_counter: Option<&mut usize>,
        inline_handler: &Option<InlineClickHandler>,
    ) -> AnyElement {
        let t = &self.theme;
        let marker: AnyElement = match item.task_checked {
            Some(checked) => {
                *id_counter += 1;
                let cb_id = *id_counter;
                let mut box_el = if checked {
                    div()
                        .id(("md-task-cb", cb_id))
                        .mt(px(4.0))
                        .size(px(17.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .flex_shrink_0()
                        .rounded(radius::XS)
                        .bg(t.checkbox_checked_bg)
                        .child(MdIcon::Check.render(13.0, t.checkbox_checked_fg))
                } else {
                    div()
                        .id(("md-task-cb", cb_id))
                        .mt(px(4.0))
                        .size(px(17.0))
                        .flex_shrink_0()
                        .rounded(radius::XS)
                        .border_1()
                        .border_color(t.checkbox_border)
                };
                if let (Some(marker_span), Some(on_toggle)) =
                    (item.task_marker_span, self.on_task_toggle.clone())
                {
                    box_el = box_el.cursor_pointer().on_mouse_down(
                        MouseButton::Left,
                        move |_, window, cx| {
                            cx.stop_propagation();
                            on_toggle(marker_span, !checked, window, cx);
                        },
                    );
                }
                box_el.into_any_element()
            }
            None => match ordered_num {
                Some(n) => div()
                    .min_w(px(22.0))
                    .flex_shrink_0()
                    .pt(px(2.5))
                    .text_size(px(t.base_font_size - 1.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.text_secondary)
                    .child(format!("{n}."))
                    .into_any_element(),
                None => {
                    let glyph = match list_depth % 3 {
                        0 => "•",
                        1 => "◦",
                        _ => "▪",
                    };
                    div()
                        .w(px(16.0))
                        .flex_shrink_0()
                        .pt(px(2.0))
                        .text_size(px(t.base_font_size))
                        .text_color(t.text_muted)
                        .child(glyph)
                        .into_any_element()
                }
            },
        };

        let mut content = div().flex().flex_col().flex_1().min_w_0().gap(px(2.0));
        let mut no_cell_edit = None;
        for child in &item.blocks {
            content = content.child(self.render_block(
                child,
                list_depth + 1,
                false,
                id_counter,
                heading_counter.as_deref_mut(),
                inline_handler,
                &mut no_cell_edit,
            ));
        }

        div()
            .flex()
            .flex_row()
            .items_start()
            .w_full()
            .gap(px(8.0))
            .child(marker)
            .child(content)
            .into_any_element()
    }

    /// Resolves relative Markdown image paths against the containing document's directory.
    pub fn image_directory(mut self, directory: Option<&'a Path>) -> Self {
        self.image_directory = directory;
        self
    }

    fn render_media(&self, req: ImageRenderRequest) -> AnyElement {
        if let Some(renderer) = &self.image_renderer {
            return renderer(req, &self.theme);
        }

        let t = &self.theme;
        if let Some(directory) = self.image_directory
            && !req.is_remote
            && !req.is_wiki_embed
            && matches!(
                Path::new(&req.target).components().next(),
                Some(Component::Normal(_) | Component::CurDir | Component::ParentDir)
            )
        {
            let path = directory.join(&req.target);
            let label = if req.alt.is_empty() {
                req.target
            } else {
                req.alt
            };
            return img(path)
                .max_w_full()
                .with_fallback(move || div().child(label.clone()).into_any_element())
                .into_any_element();
        }
        if req.is_remote {
            let url_for_click = req.target.clone();
            let hover_bg = t.code_copy_hover_bg;
            return div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .px(px(14.0))
                .py(px(10.0))
                .my(px(4.0))
                .rounded(radius::LG)
                .bg(t.surface_subtle)
                .border_1()
                .border_color(t.border)
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .flex_1()
                        .min_w_0()
                        .child(MdIcon::Image.render(18.5, t.text_muted))
                        .child(
                            div()
                                .text_size(px(12.5))
                                .text_color(t.text_secondary)
                                .truncate()
                                .child(pinara_core::tr!(
                                    "editor.markdown.remote_image_blocked",
                                    label = if req.alt.is_empty() {
                                        req.target.as_str()
                                    } else {
                                        req.alt.as_str()
                                    }
                                )),
                        ),
                )
                .child(
                    div()
                        .id(("md-remote-img-open", req.id_index))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(4.0))
                        .px(px(9.0))
                        .py(px(4.0))
                        .rounded(radius::SM)
                        .border_1()
                        .border_color(t.border)
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .text_size(px(12.0))
                        .text_color(t.text_primary)
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            cx.open_url(&url_for_click);
                        })
                        .child(MdIcon::ExternalLink.render(15.5, t.text_secondary))
                        .child(pinara_core::tr!("editor.markdown.open_in_browser")),
                )
                .into_any_element();
        }

        div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .px(px(12.0))
            .py(px(8.0))
            .rounded(radius::LG)
            .bg(t.surface_subtle)
            .border_1()
            .border_color(t.border)
            .child(MdIcon::Image.render(18.5, t.text_muted))
            .child(
                div()
                    .text_size(px(12.5))
                    .text_color(t.text_secondary)
                    .child(pinara_core::tr!(
                        "editor.markdown.local_image_label",
                        target = req.target
                    )),
            )
            .into_any_element()
    }
}

impl<'a> IntoElement for MarkdownView<'a> {
    type Element = AnyElement;

    fn into_element(mut self) -> Self::Element {
        let mut active_edit = self.active_edit.take();
        let active_span = active_edit.as_ref().map(|(span, _, _)| *span);
        let active_is_table_cell = active_edit.as_ref().is_some_and(|(_, is_cell, _)| *is_cell);
        let active_targets_footnote = !active_is_table_cell
            && active_span.is_some_and(|span| {
                self.document
                    .footnotes
                    .iter()
                    .any(|def| def.span.overlaps(span))
            });
        let bg_mouse_down = self.on_background_mouse_down.take();

        let t = &self.theme;
        let mut id_counter = 0usize;
        let mut heading_counter = 0usize;

        if let Some(ctrl) = &self.scroll_controller {
            ctrl.prepare_frame(self.document.headings.len(), self.document.blocks.len());
        }
        if let Some(sel) = &self.selection_controller {
            sel.begin_frame();
        }

        let (pad_x, pad_top, pad_bottom) = if self.compact_padding {
            (20.0, 18.0, 36.0)
        } else {
            (40.0, 24.0, 56.0)
        };

        let mut column = div()
            .flex()
            .flex_col()
            .w_full()
            .max_w(px(t.max_reading_width))
            .mx_auto()
            .gap(px(2.0));

        // Optional top note title (matches Obsidian inline title above "笔记属性")
        if let Some(title_el) = self.document_title_element.take() {
            column = column.child(title_el);
        } else if let Some(title) = &self.document_title {
            let title_scale = if self.compact_padding { 1.56 } else { 1.72 };
            if self.selection_controller.is_some() && self.on_title_activate.is_none() {
                let title_inlines = [Inline::Text(title.clone())];
                let title_flow = InlineFlowElement::new(
                    "md-document-title-flow",
                    &title_inlines,
                    t,
                    t.base_font_size * title_scale,
                    t.text_heading,
                    FontWeight::BOLD,
                    None,
                )
                .with_line_height(1.28)
                .with_selection(self.selection_controller.clone());
                column = column.child(
                    div()
                        .id("md-document-title")
                        .w_full()
                        .mb(px(10.0))
                        .child(title_flow),
                );
            } else {
                let mut title_div = div()
                    .id("md-document-title")
                    .w_full()
                    .mb(px(10.0))
                    .font_family(t.body_font_family.clone())
                    .text_size(px(t.base_font_size * title_scale))
                    .line_height(relative(1.28))
                    .font_weight(FontWeight::BOLD)
                    .text_color(t.text_heading)
                    .child(SharedString::from(title.clone()));
                if let Some(on_title_activate) = self.on_title_activate.take() {
                    title_div = title_div.cursor_text().on_mouse_down(
                        MouseButton::Left,
                        move |_, window, cx| {
                            cx.stop_propagation();
                            on_title_activate(window, cx);
                        },
                    );
                }
                column = column.child(title_div);
            }
        }

        // Frontmatter "笔记属性" panel (or inline source editor when active)
        if self.show_frontmatter
            && let Some(fm) = &self.document.frontmatter
        {
            if !active_is_table_cell && active_span.is_some_and(|span| fm.span.overlaps(span)) {
                if let Some((_, _, editor_el)) = active_edit.take() {
                    column = column.child(editor_el);
                }
            } else if !fm.properties.is_empty() {
                column = column.child(self.render_frontmatter(fm, &mut id_counter));
            }
        }

        // Main document blocks (replacing any block(s) overlapping `active_span`, or inserting the
        // inline editor at `active_span.start` if the user cleared a block to empty text; for
        // `active_is_table_cell`, keep the rendered table and splice only the matching cell)
        for (block_idx, block) in self.document.blocks.iter().enumerate() {
            let b_span = block.span();
            let mut table_cell_edit: Option<(SourceSpan, AnyElement)> = None;
            if let Some(span) = active_span
                && !active_targets_footnote
            {
                if active_is_table_cell
                    && matches!(block, Block::Table { .. })
                    && b_span.start <= span.start
                    && span.end <= b_span.end
                {
                    if let Some((s, _, editor_el)) = active_edit.take() {
                        table_cell_edit = Some((s, editor_el));
                    }
                } else if !active_is_table_cell && b_span.overlaps(span) {
                    heading_counter += count_headings_in_block(block);
                    if let Some((_, _, editor_el)) = active_edit.take() {
                        column = column.child(editor_el);
                    }
                    continue;
                } else if !active_is_table_cell
                    && active_edit.is_some()
                    && b_span.start >= span.start
                    && let Some((_, _, editor_el)) = active_edit.take()
                {
                    column = column.child(editor_el);
                }
            }

            let block_inline_handler = self.inline_click_handler(Some((
                b_span,
                block.range().start_line,
                block.is_display_math(),
                false,
            )));
            let rendered_block = self.render_block(
                block,
                0,
                true,
                &mut id_counter,
                Some(&mut heading_counter),
                &block_inline_handler,
                &mut table_cell_edit,
            );
            if let Some(ctrl) = &self.scroll_controller {
                let ctrl = ctrl.clone();
                let line = block.range().start_line;
                column = column.child(
                    div().relative().w_full().child(rendered_block).child(
                        canvas(
                            move |bounds, window, _| {
                                let unscrolled_top = bounds.origin.y - window.element_offset().y;
                                ctrl.record_block(block_idx, line, unscrolled_top);
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_0(),
                    ),
                );
            } else {
                column = column.child(rendered_block);
            }
        }

        // If the inline editor targets a position past all body blocks (or an emptied document),
        // mount it before footnotes so it never disappears mid-edit.
        if !active_targets_footnote
            && !active_is_table_cell
            && let Some((_, _, editor_el)) = active_edit.take()
        {
            column = column.child(editor_el);
        } else if self.document.blocks.is_empty()
            && active_span.is_none()
            && let Some(cb) = self.top_level_click_callback(
                self.document
                    .frontmatter
                    .as_ref()
                    .map_or(SourceSpan::new(0, 0), |fm| {
                        SourceSpan::new(fm.span.end, fm.span.end)
                    }),
                self.document
                    .frontmatter
                    .as_ref()
                    .map_or(1, |fm| fm.range.end_line + 1),
                false,
            )
        {
            column = column.child(
                div()
                    .id("md-empty-note-activate")
                    .w_full()
                    .py(px(12.0))
                    .text_size(px(t.base_font_size))
                    .text_color(t.text_muted)
                    .cursor_text()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        cb(window, cx);
                    })
                    .child(pinara_core::tr!("editor.markdown.empty_editor_placeholder")),
            );
        }

        // Optional Footnotes footer
        if !self.document.footnotes.is_empty() {
            let mut fn_section = div()
                .flex()
                .flex_col()
                .w_full()
                .mt(px(24.0))
                .pt(px(14.0))
                .gap(px(6.0))
                .border_t_1()
                .border_color(t.border)
                .child(
                    div()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.text_muted)
                        .mb(px(2.0))
                        .child(pinara_core::tr!("editor.markdown.footnotes_title")),
                );

            for def in &self.document.footnotes {
                if active_span.is_some_and(|span| def.span.overlaps(span)) {
                    if let Some((_, _, editor_el)) = active_edit.take() {
                        fn_section = fn_section.child(editor_el);
                    }
                    continue;
                }

                id_counter += 1;
                let fn_id = id_counter;
                let fn_inline_handler =
                    self.inline_click_handler(Some((def.span, def.range.start_line, false, false)));
                let mut fn_body = div().flex().flex_col().flex_1().min_w_0().gap(px(2.0));
                let mut no_cell_edit = None;
                for blk in &def.blocks {
                    fn_body = fn_body.child(self.render_block(
                        blk,
                        0,
                        false,
                        &mut id_counter,
                        None,
                        &fn_inline_handler,
                        &mut no_cell_edit,
                    ));
                }
                let mut fn_row = div()
                    .id(("md-footnote", fn_id))
                    .flex()
                    .flex_row()
                    .items_start()
                    .gap(px(8.0))
                    .child(
                        div()
                            .px(px(6.0))
                            .py(px(1.0))
                            .mt(px(4.0))
                            .rounded(radius::XS)
                            .bg(t.tag_bg)
                            .text_size(px(11.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.tag_text)
                            .child(def.label.clone()),
                    )
                    .child(fn_body);
                if let Some(cb) =
                    self.top_level_pointer_callback(def.span, def.range.start_line, false)
                {
                    fn_row = fn_row.on_mouse_down(MouseButton::Left, move |event, window, cx| {
                        cx.stop_propagation();
                        cb(event.position, window, cx);
                    });
                }
                fn_section = fn_section.child(fn_row);
            }
            column = column.child(fn_section);
        }

        if let Some((_, _, editor_el)) = active_edit.take() {
            column = column.child(editor_el);
        }

        if let Some(ctrl) = &self.scroll_controller {
            let ctrl = ctrl.clone();
            column = column.child(
                canvas(
                    move |_, window, _| {
                        if ctrl.resolve_pending_after_prepaint() {
                            window.refresh();
                        }
                    },
                    |_, _, _, _| {},
                )
                .w_full()
                .h(px(0.0)),
            );
        }

        let mut root = div()
            .id(self.id)
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .size_full()
            .overflow_y_scroll()
            .restrict_scroll_to_axis()
            .bg(t.bg)
            .text_color(t.text_primary)
            .font_family(t.body_font_family.clone())
            .px(px(pad_x))
            .pt(px(pad_top))
            .pb(px(pad_bottom))
            .child(column);

        if let Some(ctrl) = &self.scroll_controller {
            root = root.track_scroll(ctrl.scroll_handle());
        }

        if let Some(bg_cb) = bg_mouse_down {
            root = root.on_mouse_down(MouseButton::Left, move |_, window, cx| {
                bg_cb(window, cx);
            });
        }

        if let Some(sel) = self.selection_controller.take() {
            let on_focus = self.on_selection_focus.take();
            let sel_down = sel.clone();
            let sel_move = sel.clone();
            let sel_up = sel.clone();
            root = root.relative().child(
                canvas(
                    |bounds, _, _| bounds,
                    move |bounds: Bounds<gpui_kit::Pixels>, _, window, _cx| {
                        let sel_d = sel_down.clone();
                        let focus_d = on_focus.clone();
                        window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                            if phase == DispatchPhase::Bubble
                                && event.button == MouseButton::Left
                                && bounds.contains(&event.position)
                            {
                                sel_d.on_mouse_down(
                                    event.position,
                                    event.click_count,
                                    event.modifiers.shift,
                                );
                                if let Some(cb) = &focus_d {
                                    cb(window, cx);
                                }
                                window.refresh();
                            }
                        });

                        let sel_m = sel_move.clone();
                        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, _cx| {
                            if phase == DispatchPhase::Bubble
                                && sel_m.is_dragging()
                                && sel_m.on_mouse_move(event.position)
                            {
                                window.refresh();
                            }
                        });

                        let sel_u = sel_up.clone();
                        window.on_mouse_event(move |event: &MouseUpEvent, phase, window, _cx| {
                            if phase == DispatchPhase::Bubble
                                && event.button == MouseButton::Left
                                && sel_u.is_dragging()
                            {
                                sel_u.on_mouse_up(event.position);
                                window.refresh();
                            }
                        });
                    },
                )
                .absolute()
                .inset_0(),
            );
        }

        root.into_any_element()
    }
}

fn count_headings_in_block(block: &Block) -> usize {
    match block {
        Block::Heading { .. } => 1,
        Block::Callout { blocks, .. } | Block::BlockQuote { blocks, .. } => {
            blocks.iter().map(count_headings_in_block).sum()
        }
        Block::List { items, .. } => items
            .iter()
            .flat_map(|item| item.blocks.iter())
            .map(count_headings_in_block)
            .sum(),
        _ => 0,
    }
}

pub(crate) fn callout_icon(kind: CalloutKind) -> MdIcon {
    match kind {
        CalloutKind::Abstract => MdIcon::Abstract,
        CalloutKind::Tip => MdIcon::Tip,
        CalloutKind::Note => MdIcon::Note,
        CalloutKind::Success => MdIcon::Success,
        CalloutKind::Question => MdIcon::Question,
        CalloutKind::Warning => MdIcon::Warning,
        CalloutKind::Danger => MdIcon::Danger,
        CalloutKind::Example => MdIcon::Example,
        CalloutKind::Quote => MdIcon::Quote,
    }
}

pub(crate) fn extract_media_inlines(inlines: &[Inline]) -> Vec<(String, String, bool, bool)> {
    let mut out = Vec::new();
    for item in inlines {
        match item {
            Inline::Image {
                url,
                alt,
                is_remote,
            } => out.push((url.clone(), alt.clone(), *is_remote, false)),
            Inline::WikiEmbed {
                target_path, alt, ..
            } => out.push((
                target_path.clone(),
                alt.clone().unwrap_or_else(|| target_path.clone()),
                false,
                true,
            )),
            Inline::Strong(c)
            | Inline::Emphasis(c)
            | Inline::Strikethrough(c)
            | Inline::Highlight(c)
            | Inline::Superscript(c)
            | Inline::Subscript(c)
            | Inline::Link { inlines: c, .. } => out.extend(extract_media_inlines(c)),
            _ => {}
        }
    }
    out
}

pub(crate) fn has_visible_non_media(inlines: &[Inline]) -> bool {
    inlines.iter().any(|i| match i {
        Inline::Image { .. } | Inline::WikiEmbed { .. } => false,
        Inline::Text(s) => !s.trim().is_empty(),
        Inline::SoftBreak | Inline::HardBreak => false,
        Inline::Strong(c)
        | Inline::Emphasis(c)
        | Inline::Strikethrough(c)
        | Inline::Highlight(c)
        | Inline::Superscript(c)
        | Inline::Subscript(c)
        | Inline::Link { inlines: c, .. } => has_visible_non_media(c),
        _ => true,
    })
}
