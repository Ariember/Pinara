use std::{collections::HashMap, ops::Range};

use gpui_kit::base::input::{InputHitArea, Rope, RopeExt as _};
use gpui_kit::component::{ActiveTheme as _, input::EditorState};
use gpui_kit::{
    App, Bounds, ContentMask, Font, Hsla, PathBuilder, Pixels, Point, ShapedLine, TextAlign,
    TextRun, Window, fill, point, px, size,
};
use pinara_core::settings::WhitespaceMode;

use super::{GuideSettings, intersect};

const MAX_MARKERS: usize = 4096;
const MAX_SCANNED_CHARS: usize = 16384;
const MAX_VISIBLE_ROWS: usize = 1024;

#[derive(Default)]
pub(super) struct MarkerCache {
    version: Option<usize>,
    edges: HashMap<usize, Range<usize>>,
}

pub(super) enum Mark {
    Space(Bounds<Pixels>),
    Tab(Bounds<Pixels>),
    Ending(Point<Pixels>, Ending),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Ending {
    Lf,
    CrLf,
    Cr,
}

pub(super) struct MarkerPaint {
    clip: Bounds<Pixels>,
    pub(super) marks: Vec<Mark>,
    pub(super) rulers: Vec<Pixels>,
    color: Hsla,
    rule_color: Hsla,
    endings: [ShapedLine; 3],
    line_height: Pixels,
}

pub(super) fn editor_font(settings: &GuideSettings, cx: &App) -> Font {
    super::super::typography::configured_font(
        cx.theme().mono_font_family.clone(),
        settings.font_weight,
        settings.font_ligatures,
    )
}

pub(super) fn shape(
    value: &'static str,
    font: &Font,
    font_size: Pixels,
    color: Hsla,
    window: &Window,
) -> ShapedLine {
    window.text_system().shape_line(
        value.into(),
        font_size,
        &[TextRun {
            len: value.len(),
            font: font.clone(),
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        }],
        None,
    )
}

pub(super) fn text_clip(state: &EditorState, window: &Window) -> Option<Bounds<Pixels>> {
    let input = state.input_bounds();
    let left = text_origin(state)? - state.scroll_offset().x;
    intersect(
        Bounds::from_corners(
            point(left.max(input.left()), input.top()),
            input.bottom_right(),
        ),
        // with_content_mask intersects the ancestor clip when these marks are painted.
        Bounds::new(point(px(0.), px(0.)), window.viewport_size()),
    )
}

pub(super) fn text_origin(state: &EditorState) -> Option<Pixels> {
    Some(state.input_bounds().left() + state.text_origin_offset()? + state.scroll_offset().x)
}

pub(super) fn prepare(
    state: &EditorState,
    settings: &GuideSettings,
    cache: &mut MarkerCache,
    window: &Window,
    cx: &App,
) -> Option<MarkerPaint> {
    if settings.whitespace.is_none() && !settings.line_endings && settings.rulers.is_empty() {
        return None;
    }
    let clip = text_clip(state, window)?;
    let line_height = state.line_height()?;
    if line_height <= px(0.) {
        return None;
    }
    let font = editor_font(settings, cx);
    let font_size = cx.theme().mono_font_size;
    let color = cx.theme().muted_foreground.opacity(0.65);
    let cell = shape(" ", &font, font_size, color, window)
        .width
        .max(px(1.));
    let origin = text_origin(state)?;
    let rulers = settings
        .rulers
        .iter()
        .filter(|column| **column > 0)
        .map(|column| origin + cell * *column as f32)
        .filter(|x| *x >= clip.left() && *x < clip.right())
        .collect();
    let mut marks = Vec::new();
    if settings.whitespace.is_some() || settings.line_endings {
        let version = state.display_map().version();
        if cache.version != Some(version) || cache.edges.len() > MAX_VISIBLE_ROWS {
            cache.version = Some(version);
            cache.edges.clear();
        }
        let mut selections: Vec<_> = state
            .selections()
            .into_iter()
            .map(|(range, _)| range)
            .filter(|range| !range.is_empty())
            .collect();
        selections.sort_unstable_by_key(|range| range.start);
        let mut scanned = 0;
        for range in visible_ranges(state, clip, line_height) {
            let mut offset = range.start;
            for ch in state.text().slice(range).chars() {
                // shortcut: pathological zero-width text is capped per frame, increase only with profiling.
                if scanned == MAX_SCANNED_CHARS || marks.len() == MAX_MARKERS {
                    break;
                }
                scanned += 1;
                let next = offset + ch.len_utf8();
                let ending = settings
                    .line_endings
                    .then(|| line_ending(state.text(), offset))
                    .flatten();
                let show_space = settings.whitespace.is_some_and(|mode| {
                    show_whitespace(state.text(), offset, ch, mode, &selections, cache)
                });
                if (ending.is_some() || show_space)
                    && let Some(bounds) = state.range_to_bounds(&(offset..offset))
                    && bounds.bottom() > clip.top()
                    && bounds.top() < clip.bottom()
                {
                    if let Some(ending) = ending {
                        marks.push(Mark::Ending(bounds.origin + point(px(2.), px(0.)), ending));
                    } else {
                        let end = state.range_to_bounds(&(next..next));
                        let width = end
                            .filter(|end| (end.top() - bounds.top()).abs() < px(0.5))
                            .map_or(cell, |end| (end.left() - bounds.left()).max(cell));
                        let bounds = Bounds::new(bounds.origin, size(width, line_height));
                        marks.push(if ch == '\t' {
                            Mark::Tab(bounds)
                        } else {
                            Mark::Space(bounds)
                        });
                    }
                }
                offset = next;
            }
            if scanned == MAX_SCANNED_CHARS || marks.len() == MAX_MARKERS {
                break;
            }
        }
    }
    Some(MarkerPaint {
        clip,
        marks,
        rulers,
        color,
        rule_color: cx.theme().border.opacity(0.65),
        endings: ["LF", "CRLF", "CR"]
            .map(|text| shape(text, &font, font_size * 0.65, color, window)),
        line_height,
    })
}

pub(super) fn visible_ranges(
    state: &EditorState,
    clip: Bounds<Pixels>,
    line_height: Pixels,
) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    let rows = ((clip.size.height / line_height).ceil() as usize + 1).min(MAX_VISIBLE_ROWS);
    for row in 0..=rows {
        let y = (clip.top() + line_height * row as f32 + px(0.5)).min(clip.bottom() - px(0.5));
        let left = state.hit_test(point(clip.left() + px(0.5), y));
        let right = state.hit_test(point(clip.right() - px(0.5), y));
        let (Some(left), Some(right)) = (left, right) else {
            continue;
        };
        if left.spacer || right.spacer {
            continue;
        }
        let (InputHitArea::Text { offset: left, .. }, InputHitArea::Text { offset: right, .. }) =
            (left.area, right.area)
        else {
            continue;
        };
        let start = left.min(right);
        let row = state.text().offset_to_point(start).row;
        let end = left.max(right).min(state.text().line_end_offset(row));
        let end = end + state.text().char_at(end).map_or(0, char::len_utf8);
        if start < end {
            ranges.push(start..end);
        }
    }
    ranges.sort_unstable_by_key(|range| range.start);
    let mut merged: Vec<Range<usize>> = Vec::new();
    for range in ranges {
        if let Some(previous) = merged.last_mut()
            && previous.end >= range.start
        {
            previous.end = previous.end.max(range.end);
        } else {
            merged.push(range);
        }
    }
    merged
}

pub(super) fn line_ending(text: &Rope, offset: usize) -> Option<Ending> {
    match text.char_at(offset)? {
        '\r' if offset + 1 < text.len() && text.byte(offset + 1) == b'\n' => Some(Ending::CrLf),
        '\r' => Some(Ending::Cr),
        '\n' if offset == 0 || text.byte(offset - 1) != b'\r' => Some(Ending::Lf),
        _ => None,
    }
}

pub(super) fn show_whitespace(
    text: &Rope,
    offset: usize,
    ch: char,
    mode: WhitespaceMode,
    selections: &[Range<usize>],
    cache: &mut MarkerCache,
) -> bool {
    if ch != ' ' && ch != '\t' {
        return false;
    }
    match mode {
        WhitespaceMode::All => true,
        WhitespaceMode::Selection => {
            let index = selections.partition_point(|range| range.end <= offset);
            selections
                .get(index)
                .is_some_and(|range| range.contains(&offset))
        }
        WhitespaceMode::Boundary => {
            ch == '\t'
                || offset == 0
                || matches!(text.byte(offset - 1), b' ' | b'\t' | b'\n' | b'\r')
                || offset + 1 == text.len()
                || matches!(text.byte(offset + 1), b' ' | b'\t' | b'\n' | b'\r')
        }
        WhitespaceMode::Leading | WhitespaceMode::Trailing => {
            let row = text.offset_to_point(offset).row;
            let edge = cache.edges.entry(row).or_insert_with(|| {
                let start = text.line_start_offset(row);
                let end = text.line_end_offset(row);
                let line = text.slice(start..end);
                // shortcut: only proven edges of pathological long whitespace runs are marked, index them if needed.
                let leading = line
                    .bytes()
                    .take(MAX_SCANNED_CHARS)
                    .take_while(|byte| matches!(byte, b' ' | b'\t'))
                    .count();
                let trailing = line
                    .bytes_at(line.len())
                    .reversed()
                    .take(MAX_SCANNED_CHARS)
                    .take_while(|byte| matches!(byte, b' ' | b'\t' | b'\r'))
                    .count();
                start + leading..end - trailing
            });
            if mode == WhitespaceMode::Leading {
                offset < edge.start
            } else {
                offset >= edge.end
            }
        }
    }
}

impl MarkerPaint {
    pub(super) fn paint(&self, window: &mut Window, cx: &mut App) {
        window.with_content_mask(Some(ContentMask { bounds: self.clip }), |window| {
            for &x in &self.rulers {
                window.paint_quad(fill(
                    Bounds::new(
                        point(x, self.clip.top()),
                        size(px(1.), self.clip.size.height),
                    ),
                    self.rule_color,
                ));
            }
            for mark in &self.marks {
                match mark {
                    Mark::Space(bounds) => {
                        let center = bounds.center();
                        window.paint_quad(
                            fill(
                                Bounds::new(
                                    center - point(px(0.75), px(0.75)),
                                    size(px(1.5), px(1.5)),
                                ),
                                self.color,
                            )
                            .corner_radii(px(1.)),
                        );
                    }
                    Mark::Tab(bounds) => {
                        let y = bounds.center().y;
                        let left = bounds.left() + px(2.);
                        let right = (bounds.right() - px(2.)).max(left + px(2.));
                        let mut path = PathBuilder::stroke(px(1.));
                        path.move_to(point(left, y));
                        path.line_to(point(right, y));
                        path.move_to(point(right - px(2.), y - px(2.)));
                        path.line_to(point(right, y));
                        path.line_to(point(right - px(2.), y + px(2.)));
                        if let Ok(path) = path.build() {
                            window.paint_path(path, self.color);
                        }
                    }
                    Mark::Ending(origin, ending) => {
                        let index = match ending {
                            Ending::Lf => 0,
                            Ending::CrLf => 1,
                            Ending::Cr => 2,
                        };
                        let _ = self.endings[index].paint(
                            *origin,
                            self.line_height,
                            TextAlign::Left,
                            None,
                            window,
                            cx,
                        );
                    }
                }
            }
        });
    }
}
