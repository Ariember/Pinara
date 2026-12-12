//! Collapsible Document Outline section docked at the bottom of the File Tree sidebar.

use gpui_kit::component::{ActiveTheme as _, h_flex, scroll::ScrollableElement as _, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, Context, FontWeight, InteractiveElement as _, IntoElement,
    ListHorizontalSizingBehavior, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, UniformListScrollHandle, Window, div, px,
    uniform_list,
};
use pinara_core::{
    ColumnUnit, DocumentId, OutlineSymbol, OutlineSymbolKind, active_outline_index,
    extract_document_outline, tr,
};

use crate::app::PinaraWorkbench;
use crate::motion;

pub struct OutlinePanelState {
    pub expanded: bool,
    cached_doc_id: Option<DocumentId>,
    cached_version: u64,
    cached_lang: &'static str,
    symbols: Vec<OutlineSymbol>,
    scroll: UniformListScrollHandle,
}

impl Default for OutlinePanelState {
    fn default() -> Self {
        Self {
            expanded: false,
            cached_doc_id: None,
            cached_version: u64::MAX,
            cached_lang: "",
            symbols: Vec::new(),
            scroll: UniformListScrollHandle::default(),
        }
    }
}

impl OutlinePanelState {
    pub fn symbols(&self) -> &[OutlineSymbol] {
        &self.symbols
    }

    pub fn invalidate(&mut self) {
        self.cached_doc_id = None;
        self.cached_version = u64::MAX;
    }

    pub fn sync_from_active(&mut self, tab: Option<&crate::workbench::OpenTab>, cx: &App) {
        let doc_id = tab.map(|tab| tab.meta.id);
        let version = tab.map_or(0, |tab| tab.meta.version);
        let lang = tab.map_or("", |tab| tab.editor.language_id());
        if self.cached_doc_id == doc_id
            && self.cached_version == version
            && self.cached_lang == lang
        {
            return;
        }
        if self.cached_doc_id != doc_id {
            self.scroll = UniformListScrollHandle::default();
        }
        self.cached_doc_id = doc_id;
        self.cached_version = version;
        self.cached_lang = lang;
        self.symbols = tab
            .filter(|tab| {
                tab.editor.entity().read(cx).text().len() <= pinara_core::outline::MAX_OUTLINE_BYTES
            })
            .map(|tab| extract_document_outline(&tab.editor.snapshot_text(cx), lang))
            .unwrap_or_default();
    }
}

#[inline(never)]
pub fn render_outline_sidebar_section(
    wb: &PinaraWorkbench,
    window: &mut Window,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let theme = cx.theme();
    let border_color = theme.sidebar_border;
    let muted_fg = theme.muted_foreground;
    let accent_bg = theme.sidebar_accent;
    let primary = theme.primary;
    let success = theme.success;
    let warning = theme.warning;
    let info = theme.info;
    let muted_bg = theme.muted;
    let list_active = theme.list_active;
    let expanded = wb.outline_panel.expanded;
    let count = wb.outline_panel.symbols().len();

    let header = div()
        .id("sidebar-outline-header")
        .w_full()
        .h(px(30.))
        .px_2p5()
        .flex()
        .items_center()
        .justify_between()
        .cursor_pointer()
        .hover(move |s| s.bg(accent_bg.opacity(0.65)))
        .on_click(cx.listener(|this, _, _, cx| {
            this.toggle_outline_expanded(cx);
        }))
        .child(
            h_flex()
                .gap_1p5()
                .items_center()
                .child(motion::animated_chevron(
                    "sidebar-outline",
                    expanded,
                    13.,
                    muted_fg,
                    window,
                    cx,
                ))
                .child(
                    div()
                        .text_size(px(12.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(muted_fg)
                        .child(tr!("panels.outline.title")),
                ),
        )
        .when(count > 0, |row| {
            row.child(
                div()
                    .px(px(6.))
                    .py(px(1.))
                    .rounded(px(999.))
                    .bg(muted_bg)
                    .text_size(px(10.5))
                    .text_color(muted_fg)
                    .child(count.to_string()),
            )
        });

    let body = motion::collapsible_reveal(
        "sidebar-outline-body",
        expanded,
        window,
        cx,
        |_window, cx| {
            let symbols = wb.outline_panel.symbols();
            let cursor_line_1based = wb
                .active_tab_ref()
                .map(|tab| tab.editor.cursor_position(cx).line + 1)
                .unwrap_or(0);
            let active_ix = if cursor_line_1based > 0 {
                active_outline_index(symbols, cursor_line_1based)
            } else {
                None
            };

            if wb.active_tab_ref().is_none() {
                div()
                    .w_full()
                    .px_3()
                    .py_3()
                    .text_xs()
                    .text_color(muted_fg)
                    .child(tr!("panels.outline.empty_no_file"))
                    .into_any_element()
            } else if symbols.is_empty() {
                div()
                    .w_full()
                    .px_3()
                    .py_3()
                    .text_xs()
                    .text_color(muted_fg)
                    .child(tr!("panels.outline.empty_no_symbols"))
                    .into_any_element()
            } else {
                let scroll = &wb.outline_panel.scroll;
                let list = uniform_list(
                    "sidebar-outline-list",
                    count,
                    cx.processor(move |wb, range: std::ops::Range<usize>, _, cx| {
                        let symbols = wb.outline_panel.symbols();
                        let mut rows = Vec::with_capacity(range.len());
                        for idx in range {
                            let sym = &symbols[idx];
                            let is_active = active_ix == Some(idx);
                            let line_no = sym.line_1based;
                            let indent = px(10. + sym.depth as f32 * 12.);
                            let badge_color = match sym.kind {
                                OutlineSymbolKind::Function => primary,
                                OutlineSymbolKind::Struct
                                | OutlineSymbolKind::Class
                                | OutlineSymbolKind::Trait => success,
                                OutlineSymbolKind::Enum
                                | OutlineSymbolKind::Macro
                                | OutlineSymbolKind::Constant => warning,
                                OutlineSymbolKind::Target | OutlineSymbolKind::Impl => info,
                                OutlineSymbolKind::Section | OutlineSymbolKind::Heading => muted_fg,
                            };

                            rows.push(
                                div()
                                    .id(SharedString::from(format!("outline-sym-{idx}")))
                                    .mx(px(6.))
                                    .h(px(23.))
                                    .pl(indent)
                                    .pr_2()
                                    .rounded(px(5.))
                                    .flex()
                                    .items_center()
                                    .gap_1p5()
                                    .cursor_pointer()
                                    .when(is_active, |d| d.bg(list_active))
                                    .hover(move |s| s.bg(accent_bg))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.jump_active_editor_to_line(
                                            line_no,
                                            None,
                                            ColumnUnit::Display,
                                            window,
                                            cx,
                                        );
                                    }))
                                    .child(
                                        div()
                                            .w(px(16.))
                                            .flex_shrink_0()
                                            .text_size(px(10.))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(badge_color)
                                            .child(sym.kind.badge()),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_size(px(12.))
                                            .truncate()
                                            .when(is_active, |d| d.font_weight(FontWeight::MEDIUM))
                                            .child(sym.name.clone()),
                                    )
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .text_size(px(10.5))
                                            .text_color(muted_fg)
                                            .child(format!(":{line_no}")),
                                    ),
                            );
                        }
                        rows
                    }),
                )
                .size_full()
                .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::FitList)
                .track_scroll(scroll);
                div()
                    .relative()
                    .w_full()
                    .h(px((count as f32 * 23. + 8.).min(200.)))
                    .py_1()
                    .child(list)
                    .vertical_scrollbar(scroll)
                    .into_any_element()
            }
        },
    );

    v_flex()
        .w_full()
        .flex_shrink_0()
        .border_t_1()
        .border_color(border_color)
        .child(header)
        .children(body)
        .into_any_element()
}
