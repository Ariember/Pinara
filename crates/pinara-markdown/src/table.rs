//! Measured-column, horizontally-scrollable Markdown table component.
//!
//! Computes readable column widths from each column's actual shaped headers, body prose, inline
//! code pills, and inline LaTeX formulas:
//! - Narrow tables stretch proportionally to 100% of the reading column width with no scrollbar.
//! - Wide tables (many columns or cells with long unbreakable formulas/code) preserve comfortable
//!   column widths instead of crushing text vertically ("截成上下") or clipping right-hand columns,
//!   and scroll smoothly horizontally inside the rounded table card with a bottom pill scrollbar.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenuItem};
use gpui_kit::{
    AnyElement, App, ElementId, FontWeight, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, RenderOnce, SharedString, Styled, ViewElement, Window, div, px,
};

use crate::hscroll::HorizontalScrollBox;
use crate::inline_flow::{
    FlowAlign, InlineClickHandler, InlineFlowElement, InlineWidthMetrics, measure_inline_widths,
};
use crate::parser::{Inline, SourceSpan, TableAlign};
use crate::render::{BlockActivateCallback, BlockActivation};
use crate::selection::MarkdownSelectionController;
use crate::theme::{MarkdownTheme, radius};

/// Horizontal padding inside every table cell (`px(12.0)` left + `px(12.0)` right).
pub(crate) const TABLE_CELL_PAD_X: f32 = 24.0;
/// Small extra breathing room so cell text/formulas never hit a 1px wrap boundary.
const TABLE_CELL_SAFETY_PX: f32 = 4.0;
/// Minimum readable column width (including horizontal cell padding).
pub(crate) const TABLE_MIN_COL_W: f32 = 68.0;
/// Header text up to this width stays on a single line instead of wrapping awkwardly.
pub(crate) const TABLE_MAX_HEADER_PREF_W: f32 = 220.0;
/// Prose descriptions wrap cleanly above this preferred content width while unbreakable inline
/// atoms (like `$...$` math or long code pills) can still widen the column past this cap.
pub(crate) const TABLE_MAX_PROSE_PREF_W: f32 = 280.0;

/// Computes the minimum/preferred pixel width (including cell padding) for a single table column
/// given its optional header metrics and body cell metrics.
pub(crate) fn compute_table_column_width(
    header: Option<InlineWidthMetrics>,
    body: &[InlineWidthMetrics],
) -> f32 {
    let mut pref = 0.0f32;
    let mut unbreakable = 0.0f32;

    if let Some(h) = header {
        pref = pref.max(h.single_line_width.min(TABLE_MAX_HEADER_PREF_W));
        unbreakable = unbreakable.max(h.min_unbreakable_width);
    }
    for cell in body {
        pref = pref.max(cell.single_line_width.min(TABLE_MAX_PROSE_PREF_W));
        unbreakable = unbreakable.max(cell.min_unbreakable_width);
    }

    (pref.max(unbreakable) + TABLE_CELL_PAD_X + TABLE_CELL_SAFETY_PX)
        .ceil()
        .max(TABLE_MIN_COL_W)
}

#[derive(Clone)]
struct CachedColumnWidths {
    key: u64,
    widths: Vec<f32>,
}

/// Pre-built cell descriptor passed from [`crate::MarkdownView`] into [`MarkdownTableView`].
pub(crate) struct TableCellSpec {
    pub cell_id: usize,
    pub inlines: Vec<Inline>,
    pub span: Option<SourceSpan>,
    pub inline_handler: Option<InlineClickHandler>,
    pub active_editor: Option<AnyElement>,
}

/// Native GPUI Markdown table component with intrinsic column measurement and horizontal scroll.
pub(crate) struct MarkdownTableView {
    pub block_id: usize,
    pub table_line: u32,
    pub table_span: SourceSpan,
    pub top_level: bool,
    pub theme: MarkdownTheme,
    pub alignments: Vec<TableAlign>,
    pub headers: Vec<TableCellSpec>,
    pub rows: Vec<Vec<TableCellSpec>>,
    pub inline_math_click: bool,
    pub on_block_activate: Option<BlockActivateCallback>,
    pub selection: Option<MarkdownSelectionController>,
}

impl MarkdownTableView {
    fn compute_cache_key(&self) -> u64 {
        let mut h = DefaultHasher::new();
        self.theme.base_font_size.to_bits().hash(&mut h);
        self.theme.math.inline_scale.to_bits().hash(&mut h);
        self.theme.body_font_family.as_ref().hash(&mut h);
        self.theme.mono_font_family.as_ref().hash(&mut h);
        self.headers.len().hash(&mut h);
        for cell in &self.headers {
            hash_inlines(&cell.inlines, &mut h);
        }
        self.rows.len().hash(&mut h);
        for row in &self.rows {
            row.len().hash(&mut h);
            for cell in row {
                hash_inlines(&cell.inlines, &mut h);
            }
        }
        h.finish()
    }

    fn measure_column_widths(&self, window: &Window) -> Vec<f32> {
        let col_count = self
            .headers
            .len()
            .max(self.rows.iter().map(Vec::len).max().unwrap_or(0));
        if col_count == 0 {
            return Vec::new();
        }

        let cell_fs = self.theme.base_font_size - 1.5;
        let mut widths = Vec::with_capacity(col_count);

        for c in 0..col_count {
            let header_metrics = self.headers.get(c).map(|cell| {
                measure_inline_widths(
                    &cell.inlines,
                    &self.theme,
                    cell_fs,
                    self.theme.text_heading,
                    FontWeight::SEMIBOLD,
                    window,
                )
            });

            let mut body_metrics = Vec::with_capacity(self.rows.len());
            for row in &self.rows {
                if let Some(cell) = row.get(c) {
                    body_metrics.push(measure_inline_widths(
                        &cell.inlines,
                        &self.theme,
                        cell_fs,
                        self.theme.text_primary,
                        FontWeight::NORMAL,
                        window,
                    ));
                }
            }

            widths.push(compute_table_column_width(header_metrics, &body_metrics));
        }

        widths
    }
}

impl RenderOnce for MarkdownTableView {
    fn render(mut self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = &self.theme;
        let cache_key = self.compute_cache_key();
        let state_id = ElementId::Name(SharedString::from(format!(
            "md-table-cols-{}",
            self.block_id
        )));

        let cache = window.use_keyed_state(state_id, cx, |window, _| CachedColumnWidths {
            key: cache_key,
            widths: self.measure_column_widths(window),
        });

        let col_widths = if cache.read(cx).key == cache_key {
            cache.read(cx).widths.clone()
        } else {
            let widths = self.measure_column_widths(window);
            cache.update(cx, |s, _| {
                s.key = cache_key;
                s.widths = widths.clone();
            });
            widths
        };

        let table_line = self.table_line;
        let top_level = self.top_level;
        let inline_math_click = self.inline_math_click;
        let cell_fs = t.base_font_size - 1.5;

        let mut table_rows = div().flex().flex_col().flex_none().min_w_full();

        if !self.headers.is_empty() {
            let is_only_row = self.rows.is_empty();
            let mut hrow = div().flex().flex_row().w_full().bg(t.table_header_bg);
            if !is_only_row {
                hrow = hrow.border_b_1().border_color(t.table_border);
            }

            let mut header_iter = std::mem::take(&mut self.headers).into_iter();
            for (c_idx, &col_w) in col_widths.iter().enumerate() {
                let mut cdiv = div()
                    .min_w(px(col_w))
                    .px(px(12.0))
                    .pt(px(9.0))
                    .pb(px(if is_only_row { 13.0 } else { 9.0 }));
                apply_column_flex(&mut cdiv, col_w);
                if c_idx > 0 {
                    cdiv = cdiv.border_l_1().border_color(t.border_subtle);
                }

                if let Some(cell) = header_iter.next() {
                    let mut cdiv = cdiv.id(("md-th-cell", cell.cell_id));
                    if let Some(editor_el) = cell.active_editor {
                        cdiv = cdiv.child(editor_el);
                    } else {
                        let align =
                            to_flow_align(self.alignments.get(c_idx).copied().unwrap_or_default());
                        let is_last_col = c_idx + 1 == col_widths.len();
                        let flow = InlineFlowElement::new(
                            ("md-th", cell.cell_id),
                            &cell.inlines,
                            t,
                            cell_fs,
                            t.text_heading,
                            FontWeight::SEMIBOLD,
                            cell.inline_handler,
                        )
                        .with_align(align)
                        .with_line_height(1.45)
                        .with_inline_math_click(inline_math_click)
                        .with_selection(self.selection.clone())
                        .with_separator_after(if is_last_col { "\n" } else { "\t" });
                        cdiv = cdiv.child(flow);
                        if top_level
                            && let (Some(cs), Some(on_act)) =
                                (cell.span, self.on_block_activate.clone())
                        {
                            cdiv = cdiv.cursor_text().on_mouse_down(
                                MouseButton::Left,
                                move |event, window, cx| {
                                    cx.stop_propagation();
                                    on_act(
                                        BlockActivation {
                                            span: cs,
                                            line: table_line,
                                            is_display_math: false,
                                            is_table_cell: true,
                                            clicked_inline_math: None,
                                            click_position: Some(event.position),
                                        },
                                        window,
                                        cx,
                                    );
                                },
                            );
                        }
                    }
                    hrow = hrow.child(cdiv);
                } else {
                    hrow = hrow.child(cdiv);
                }
            }
            table_rows = table_rows.child(hrow);
        }

        let row_count = self.rows.len();
        for (r_idx, row) in std::mem::take(&mut self.rows).into_iter().enumerate() {
            let is_last_row = r_idx + 1 == row_count;
            let mut rdiv = div().flex().flex_row().w_full();
            if r_idx % 2 == 1 {
                rdiv = rdiv.bg(t.table_row_alt_bg);
            }
            if !is_last_row {
                rdiv = rdiv.border_b_1().border_color(t.border_subtle);
            }

            let mut cell_iter = row.into_iter();
            for (c_idx, &col_w) in col_widths.iter().enumerate() {
                let mut cdiv = div()
                    .min_w(px(col_w))
                    .px(px(12.0))
                    .pt(px(8.0))
                    .pb(px(if is_last_row { 12.0 } else { 8.0 }));
                apply_column_flex(&mut cdiv, col_w);
                if c_idx > 0 {
                    cdiv = cdiv.border_l_1().border_color(t.border_subtle);
                }

                if let Some(cell) = cell_iter.next() {
                    let mut cdiv = cdiv.id(("md-td-cell", cell.cell_id));
                    if let Some(editor_el) = cell.active_editor {
                        cdiv = cdiv.child(editor_el);
                    } else {
                        let align =
                            to_flow_align(self.alignments.get(c_idx).copied().unwrap_or_default());
                        let is_last_col = c_idx + 1 == col_widths.len();
                        let flow = InlineFlowElement::new(
                            ("md-td", cell.cell_id),
                            &cell.inlines,
                            t,
                            cell_fs,
                            t.text_primary,
                            FontWeight::NORMAL,
                            cell.inline_handler,
                        )
                        .with_align(align)
                        .with_line_height(1.5)
                        .with_inline_math_click(inline_math_click)
                        .with_selection(self.selection.clone())
                        .with_separator_after(if is_last_col { "\n" } else { "\t" });
                        cdiv = cdiv.child(flow);
                        if top_level
                            && let (Some(cs), Some(on_act)) =
                                (cell.span, self.on_block_activate.clone())
                        {
                            cdiv = cdiv.cursor_text().on_mouse_down(
                                MouseButton::Left,
                                move |event, window, cx| {
                                    cx.stop_propagation();
                                    on_act(
                                        BlockActivation {
                                            span: cs,
                                            line: table_line,
                                            is_display_math: false,
                                            is_table_cell: true,
                                            clicked_inline_math: None,
                                            click_position: Some(event.position),
                                        },
                                        window,
                                        cx,
                                    );
                                },
                            );
                        }
                    }
                    rdiv = rdiv.child(cdiv);
                } else {
                    rdiv = rdiv.child(cdiv);
                }
            }
            table_rows = table_rows.child(rdiv);
        }

        let scroll_box =
            HorizontalScrollBox::new(("md-table-scroll", self.block_id), table_rows, t.is_dark);

        let table_card = div()
            .id(("md-table", self.block_id))
            .flex()
            .flex_col()
            .w_full()
            .my(px(10.0))
            .rounded(radius::LG)
            .border_1()
            .border_color(t.table_border)
            .overflow_hidden()
            .child(scroll_box);

        if top_level && let Some(on_act) = self.on_block_activate {
            let span_for_menu = self.table_span;
            return table_card
                .context_menu(move |popup, _window, _cx| {
                    let cb = on_act.clone();
                    popup.item(
                        PopupMenuItem::new(pinara_core::tr!("editor.markdown.edit_table_source"))
                            .on_click(move |_, window, cx| {
                                cb(
                                    BlockActivation {
                                        span: span_for_menu,
                                        line: table_line,
                                        is_display_math: false,
                                        is_table_cell: false,
                                        clicked_inline_math: None,
                                        click_position: None,
                                    },
                                    window,
                                    cx,
                                );
                            }),
                    )
                })
                .into_any_element();
        }

        table_card.into_any_element()
    }
}

impl IntoElement for MarkdownTableView {
    type Element = ViewElement<Self>;

    fn into_element(self) -> Self::Element {
        ViewElement::new(self)
    }
}

fn apply_column_flex<E: Styled>(el: &mut E, col_w: f32) {
    let st = el.style();
    st.flex_grow = Some(col_w);
    st.flex_shrink = Some(0.0);
    st.flex_basis = Some(px(col_w).into());
}

fn to_flow_align(a: TableAlign) -> FlowAlign {
    match a {
        TableAlign::Left => FlowAlign::Left,
        TableAlign::Center => FlowAlign::Center,
        TableAlign::Right => FlowAlign::Right,
    }
}

fn hash_inlines(inlines: &[Inline], h: &mut DefaultHasher) {
    inlines.len().hash(h);
    for inline in inlines {
        std::mem::discriminant(inline).hash(h);
        match inline {
            Inline::Text(s)
            | Inline::InlineCode(s)
            | Inline::Math(s)
            | Inline::Tag(s)
            | Inline::FootnoteRef(s)
            | Inline::RawHtml(s) => s.hash(h),
            Inline::SoftBreak | Inline::HardBreak => {}
            Inline::Strong(c)
            | Inline::Emphasis(c)
            | Inline::Strikethrough(c)
            | Inline::Highlight(c)
            | Inline::Superscript(c)
            | Inline::Subscript(c) => hash_inlines(c, h),
            Inline::Link {
                url,
                inlines,
                is_external,
                ..
            } => {
                url.hash(h);
                is_external.hash(h);
                hash_inlines(inlines, h);
            }
            Inline::WikiLink {
                raw_target,
                display,
                ..
            } => {
                raw_target.hash(h);
                display.hash(h);
            }
            Inline::Image { url, alt, .. } => {
                url.hash(h);
                alt.hash(h);
            }
            Inline::WikiEmbed {
                target_path, alt, ..
            } => {
                target_path.hash(h);
                alt.hash(h);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn column_width_respects_floor_for_tiny_cells() {
        let w = compute_table_column_width(
            Some(InlineWidthMetrics {
                single_line_width: 14.0,
                min_unbreakable_width: 14.0,
            }),
            &[InlineWidthMetrics {
                single_line_width: 10.0,
                min_unbreakable_width: 10.0,
            }],
        );
        assert_eq!(w, TABLE_MIN_COL_W);
    }

    #[test]
    fn column_width_caps_long_prose_but_never_crushes_unbreakable_math() {
        // Long wrappable prose (1200px) should wrap at TABLE_MAX_PROSE_PREF_W instead of
        // stretching a column to 1200px.
        let prose_col = compute_table_column_width(
            Some(InlineWidthMetrics {
                single_line_width: 60.0,
                min_unbreakable_width: 30.0,
            }),
            &[InlineWidthMetrics {
                single_line_width: 1200.0,
                min_unbreakable_width: 48.0,
            }],
        );
        assert_eq!(
            prose_col,
            (TABLE_MAX_PROSE_PREF_W + TABLE_CELL_PAD_X + TABLE_CELL_SAFETY_PX).ceil()
        );

        // An unbreakable inline LaTeX equation (520px) must keep the column wide enough so the
        // formula stays on one line and the table scrolls horizontally instead of clipping.
        let math_col = compute_table_column_width(
            Some(InlineWidthMetrics {
                single_line_width: 48.0,
                min_unbreakable_width: 24.0,
            }),
            &[InlineWidthMetrics {
                single_line_width: 540.0,
                min_unbreakable_width: 520.0,
            }],
        );
        assert!(
            math_col >= 520.0 + TABLE_CELL_PAD_X,
            "expected math column width >= {}, got {math_col}",
            520.0 + TABLE_CELL_PAD_X
        );
    }

    #[test]
    fn column_width_keeps_medium_headers_on_single_line() {
        let w = compute_table_column_width(
            Some(InlineWidthMetrics {
                single_line_width: 160.0,
                min_unbreakable_width: 28.0,
            }),
            &[InlineWidthMetrics {
                single_line_width: 40.0,
                min_unbreakable_width: 20.0,
            }],
        );
        assert_eq!(w, (160.0 + TABLE_CELL_PAD_X + TABLE_CELL_SAFETY_PX).ceil());
    }
}
