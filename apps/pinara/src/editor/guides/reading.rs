use std::collections::BTreeMap;

use gpui_kit::base::input::{DiagnosticSeverity, FoldRange, Rope, RopeExt as _};
use gpui_kit::component::{ActiveTheme as _, input::EditorState};
use gpui_kit::{
    App, Bounds, ContentMask, Entity, Hitbox, HitboxBehavior, Hsla, MouseButton, MouseDownEvent,
    Pixels, Point, ShapedLine, TextAlign, TextRun, Window, fill, point, px, rgba, size,
};

use super::{
    GuideSettings,
    brackets::{BracketCache, Pair},
    intersect, markers,
};

pub(super) struct ReadingPaint {
    clip: Bounds<Pixels>,
    pub(super) quads: Vec<(Bounds<Pixels>, Hsla)>,
    pub(super) labels: Vec<(Point<Pixels>, ShapedLine)>,
    pub(super) sticky: Option<StickyHeader>,
    line_height: Pixels,
}

pub(super) struct StickyHeader {
    pub(super) row: usize,
    bounds: Bounds<Pixels>,
    text_origin: Point<Pixels>,
    line: ShapedLine,
    background: Hsla,
    border: Hsla,
    hitbox: Option<Hitbox>,
}

pub(super) fn prepare(
    entity: &Entity<EditorState>,
    settings: &GuideSettings,
    brackets: &BracketCache,
    window: &Window,
    cx: &App,
) -> Option<ReadingPaint> {
    let state = entity.read(cx);
    let clip = markers::text_clip(state, window)?;
    let line_height = state.line_height()?;
    if line_height <= px(0.) {
        return None;
    }
    let ranges = if settings.color_preview || settings.sticky_scroll || settings.bracket_guides {
        markers::visible_ranges(state, clip, line_height)
    } else {
        Vec::new()
    };
    let mut paint = ReadingPaint {
        clip,
        quads: Vec::new(),
        labels: Vec::new(),
        sticky: None,
        line_height,
    };
    if !state.is_composing() {
        let adjacent = brackets.adjacent(state.cursor());
        if settings.highlight_brackets
            && let Some(pair) = adjacent
        {
            for offset in [pair.open, pair.close] {
                if let Some(bounds) = glyph_bounds(state, offset, 1) {
                    paint.quads.push((bounds, cx.theme().primary.opacity(0.24)));
                }
            }
        }
        if settings.bracket_guides {
            let current = adjacent.or_else(|| brackets.enclosing(state.cursor()));
            let space = markers::shape(
                " ",
                &markers::editor_font(settings, cx),
                cx.theme().mono_font_size,
                cx.theme().foreground,
                window,
            )
            .width
            .max(px(1.));
            let mut budget = 16_384;
            let mut active = Vec::new();
            for pair in brackets.visible_scopes(&ranges, current, settings.all_bracket_guides) {
                let color = if Some(pair) == current {
                    cx.theme().primary.opacity(0.45)
                } else {
                    cx.theme().muted_foreground.opacity(0.25)
                };
                let quads = scope_guide_bounds(state, pair, settings, clip, space, &mut budget)
                    .into_iter()
                    .map(|bounds| (bounds, color));
                if Some(pair) == current {
                    active.extend(quads);
                } else {
                    paint.quads.extend(quads);
                }
            }
            paint.quads.extend(active);
        }
    }
    if settings.color_preview {
        let mut scanned = 0;
        for range in &ranges {
            let mut start = range.start.saturating_sub(9);
            while start > 0 && !state.text().is_char_boundary(start) {
                start -= 1;
            }
            let mut end = range.end.min(start.saturating_add(16384 - scanned));
            while end > start && !state.text().is_char_boundary(end) {
                end -= 1;
            }
            for (offset, byte) in (start..end).zip(state.text().slice(start..end).bytes()) {
                scanned += 1;
                if byte == b'#'
                    && let Some((length, value)) = hex_color(state.text(), offset)
                    && offset + length > range.start
                    && let Some(bounds) = glyph_bounds(state, offset, length)
                {
                    paint.quads.push((
                        Bounds::new(
                            point(bounds.left(), bounds.bottom() - px(3.)),
                            size(bounds.size.width, px(3.)),
                        ),
                        rgba(value).into(),
                    ));
                }
            }
            if scanned >= 16384 {
                break;
            }
        }
    }
    let font = markers::editor_font(settings, cx);
    let shape = |text: String, color: Hsla| {
        let len = text.len();
        window.text_system().shape_line(
            text.into(),
            cx.theme().mono_font_size,
            &[TextRun {
                len,
                font: font.clone(),
                color,
                background_color: None,
                underline: None,
                strikethrough: None,
            }],
            None,
        )
    };
    if settings.inline_diagnostics
        && let Some(diagnostics) = state.diagnostics()
    {
        let mut rows = BTreeMap::new();
        for diagnostic in diagnostics.iter().take(4096) {
            let offset = diagnostic.range.start;
            if offset > state.text().len() {
                continue;
            }
            let row = state.text().offset_to_point(offset).row;
            if state
                .row_bounds(row)
                .is_none_or(|bounds| bounds.bottom() <= clip.top() || bounds.top() >= clip.bottom())
            {
                continue;
            }
            let previous = rows.entry(row).or_insert(diagnostic);
            if severity_rank(diagnostic.severity) < severity_rank(previous.severity) {
                *previous = diagnostic;
            }
        }
        for (row, diagnostic) in rows {
            if state.display_map().is_buffer_line_hidden(row) {
                continue;
            }
            let end = state.text().line_end_offset(row);
            let Some(bounds) = state.range_to_bounds(&(end..end)) else {
                continue;
            };
            let origin = point(bounds.left() + px(16.), bounds.top());
            if origin.x >= clip.right()
                || bounds.bottom() <= clip.top()
                || bounds.top() >= clip.bottom()
            {
                continue;
            }
            let color = match diagnostic.severity {
                DiagnosticSeverity::Error => cx.theme().highlight_theme.style.status.error(cx),
                DiagnosticSeverity::Warning => cx.theme().highlight_theme.style.status.warning(cx),
                DiagnosticSeverity::Info => cx.theme().highlight_theme.style.status.info(cx),
                DiagnosticSeverity::Hint => cx.theme().highlight_theme.style.status.hint(cx),
            };
            let message = diagnostic
                .message
                .chars()
                .take(240)
                .map(|ch| if ch.is_control() { ' ' } else { ch })
                .collect();
            paint.labels.push((origin, shape(message, color)));
        }
    }
    if settings.sticky_scroll
        && let Some(range) = ranges.first()
    {
        let top_row = state.text().offset_to_point(range.start).row;
        if let Some(row) = scope_header(state.fold_candidates(), top_row)
            && !state.display_map().is_buffer_line_hidden(row)
            && state
                .row_bounds(row)
                .is_none_or(|bounds| bounds.bottom() <= clip.top())
        {
            let text: String = state
                .text()
                .slice_line(row)
                .chars()
                .take(240)
                .take_while(|ch| *ch != '\r' && *ch != '\n')
                .collect();
            paint.sticky = Some(StickyHeader {
                row,
                bounds: Bounds::new(
                    point(state.input_bounds().left(), clip.top()),
                    size(state.input_bounds().size.width, line_height),
                ),
                text_origin: clip.origin + point(px(4.), px(0.)),
                line: shape(text, cx.theme().foreground),
                background: cx
                    .theme()
                    .highlight_theme
                    .style
                    .editor_background
                    .unwrap_or_else(|| cx.theme().input_background()),
                border: cx.theme().border,
                hitbox: None,
            });
        }
    }
    Some(paint)
}

fn indentation(
    text: &Rope,
    row: usize,
    tab_width: usize,
    budget: &mut usize,
) -> Option<(usize, usize)> {
    let mut offset = text.line_start_offset(row);
    let mut column = 0;
    for ch in text.slice_line(row).chars().take(4096) {
        if *budget == 0 {
            return None;
        }
        *budget -= 1;
        match ch {
            ' ' => column += 1,
            '\t' => column += tab_width.max(1) - column % tab_width.max(1),
            _ => return Some((offset, column)),
        }
        offset += ch.len_utf8();
    }
    (offset == text.line_end_offset(row)).then_some((offset, column))
}

pub(super) fn scope_guide_bounds(
    state: &EditorState,
    pair: Pair,
    settings: &GuideSettings,
    clip: Bounds<Pixels>,
    space: Pixels,
    budget: &mut usize,
) -> Vec<Bounds<Pixels>> {
    let mut bounds = Vec::new();
    let open_row = state.text().offset_to_point(pair.open).row;
    let close_row = state.text().offset_to_point(pair.close).row;
    if open_row == close_row
        || state.display_map().is_buffer_line_hidden(open_row)
        || state.display_map().is_buffer_line_hidden(close_row)
    {
        return bounds;
    }
    let Some((indent, column)) = indentation(state.text(), open_row, settings.tab_width, budget)
    else {
        return bounds;
    };
    let Some(origin) = markers::text_origin(state) else {
        return bounds;
    };
    let x = state
        .range_to_bounds(&(indent..indent))
        .map_or(origin + space * column as f32, |bounds| bounds.left());
    let open = glyph_bounds(state, pair.open, 1);
    let close = glyph_bounds(state, pair.close, 1);
    let top = open
        .map_or(clip.top(), |bounds| bounds.bottom())
        .max(clip.top());
    let bottom = close
        .map_or(clip.bottom(), |bounds| bounds.top())
        .min(clip.bottom());
    if bottom <= top {
        return bounds;
    }
    if let Some(line) = intersect(Bounds::new(point(x, top), size(px(1.), bottom - top)), clip) {
        bounds.push(line);
    }
    if settings.horizontal_bracket_guides {
        for (row, edge) in [
            (open_row + 1, open.map(|bounds| bounds.bottom())),
            (close_row - 1, close.map(|bounds| bounds.top() - px(1.))),
        ] {
            if let Some(y) = edge
                && let Some(cap) = whitespace_cap(state, row, point(x, y), space, budget)
                && let Some(cap) = intersect(cap, clip)
            {
                bounds.push(cap);
            }
        }
    }
    bounds
}

fn whitespace_cap(
    state: &EditorState,
    row: usize,
    origin: Point<Pixels>,
    space: Pixels,
    budget: &mut usize,
) -> Option<Bounds<Pixels>> {
    if state.display_map().is_buffer_line_hidden(row) {
        return None;
    }
    let (end, _) = indentation(state.text(), row, 1, budget)?;
    let whitespace = state.range_to_bounds(&(end..end))?;
    // Wrapped continuations and non-indented text have no verified blank span here.
    if origin.y < whitespace.top() || origin.y + px(1.) > whitespace.bottom() {
        return None;
    }
    let start = markers::text_origin(state)?;
    let end = whitespace.left() - px(1.);
    let (left, right) = if end > origin.x + px(1.) {
        (origin.x.max(start), end.min(origin.x + space * 2.))
    } else if origin.x <= whitespace.left() {
        ((origin.x - space * 2.).max(start), origin.x - px(1.))
    } else {
        return None;
    };
    (right > left).then(|| Bounds::new(point(left, origin.y), size(right - left, px(1.))))
}

fn severity_rank(severity: DiagnosticSeverity) -> u8 {
    match severity {
        DiagnosticSeverity::Error => 0,
        DiagnosticSeverity::Warning => 1,
        DiagnosticSeverity::Info => 2,
        DiagnosticSeverity::Hint => 3,
    }
}

fn glyph_bounds(state: &EditorState, offset: usize, length: usize) -> Option<Bounds<Pixels>> {
    let row = state.text().offset_to_point(offset).row;
    if state.display_map().is_buffer_line_hidden(row) {
        return None;
    }
    let bounds = state.range_to_bounds(&(offset..offset + length))?;
    (bounds.size.height <= state.line_height()? + px(0.5) && bounds.size.width > px(0.))
        .then_some(bounds)
}

pub(super) fn scope_header(folds: &[FoldRange], top_row: usize) -> Option<usize> {
    let end = folds.partition_point(|fold| fold.start_line < top_row);
    // shortcut: bound scope lookup across distant siblings, add a cached interval index if needed.
    folds[..end]
        .iter()
        .rev()
        .take(1024)
        .find(|fold| top_row < fold.end_line)
        .map(|fold| fold.start_line)
}

pub(super) fn hex_color(text: &Rope, offset: usize) -> Option<(usize, u32)> {
    if offset >= text.len()
        || text.byte(offset) != b'#'
        || (offset > 0 && identifier_byte(text.byte(offset - 1)))
    {
        return None;
    }
    let mut digits = [0u8; 8];
    let mut length = 0;
    for byte in text.slice(offset + 1..text.len()).bytes().take(9) {
        let digit = match byte {
            b'0'..=b'9' => byte - b'0',
            b'a'..=b'f' => byte - b'a' + 10,
            b'A'..=b'F' => byte - b'A' + 10,
            _ => break,
        };
        if length == digits.len() {
            return None;
        }
        digits[length] = digit;
        length += 1;
    }
    if offset + length + 1 < text.len() && identifier_byte(text.byte(offset + length + 1)) {
        return None;
    }
    let byte = |index| (digits[index] as u32) * 16 + digits[index + 1] as u32;
    let value = match length {
        3 | 4 => {
            (digits[0] as u32 * 17) << 24
                | (digits[1] as u32 * 17) << 16
                | (digits[2] as u32 * 17) << 8
                | if length == 4 {
                    digits[3] as u32 * 17
                } else {
                    255
                }
        }
        6 | 8 => {
            byte(0) << 24 | byte(2) << 16 | byte(4) << 8 | if length == 8 { byte(6) } else { 255 }
        }
        _ => return None,
    };
    Some((length + 1, value))
}

fn identifier_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte >= 128
}

impl ReadingPaint {
    pub(super) fn prepaint(&mut self, window: &mut Window) {
        if let Some(header) = &mut self.sticky {
            header.hitbox =
                Some(window.insert_hitbox(header.bounds, HitboxBehavior::BlockMouseExceptScroll));
        }
    }

    pub(super) fn paint(&self, editor: &Entity<EditorState>, window: &mut Window, cx: &mut App) {
        window.with_content_mask(Some(ContentMask { bounds: self.clip }), |window| {
            for (bounds, color) in &self.quads {
                window.paint_quad(fill(*bounds, *color));
            }
            for (origin, line) in &self.labels {
                let _ = line.paint(*origin, self.line_height, TextAlign::Left, None, window, cx);
            }
        });
        if let Some(header) = &self.sticky {
            window.with_content_mask(
                Some(ContentMask {
                    bounds: header.bounds,
                }),
                |window| {
                    window.paint_quad(fill(header.bounds, header.background));
                    window.paint_quad(fill(
                        Bounds::new(
                            point(header.bounds.left(), header.bounds.bottom() - px(1.)),
                            size(header.bounds.size.width, px(1.)),
                        ),
                        header.border,
                    ));
                    let _ = header.line.paint(
                        header.text_origin,
                        self.line_height,
                        TextAlign::Left,
                        None,
                        window,
                        cx,
                    );
                },
            );
        }
        if let Some(header) = &self.sticky
            && let Some(hitbox) = header.hitbox.clone()
        {
            let row = header.row;
            let editor = editor.downgrade();
            window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                if phase.bubble() && event.button == MouseButton::Left && hitbox.is_hovered(window)
                {
                    let _ = editor.update(cx, |state, cx| {
                        let display_row = state.display_map().buffer_line_to_display_row(row);
                        if let Some(height) = state.line_height() {
                            state.set_scroll_y_f64(
                                -(display_row as f64 * f32::from(height) as f64),
                                cx,
                            );
                        }
                    });
                    cx.stop_propagation();
                }
            });
        }
    }
}
