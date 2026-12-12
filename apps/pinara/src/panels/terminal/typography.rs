use gpui_kit::{
    Font, FontStyle, FontWeight, LineLayout, Pixels, ShapedGlyphs, ShapedRun, SharedString, px,
};
use pinara_core::{AppSettings, CellFlags};

use crate::editor::typography::configured_font;
use crate::ui;

pub(crate) struct TerminalTypography {
    pub font: Font,
    pub font_size: Pixels,
    pub line_height: Pixels,
}

impl TerminalTypography {
    pub fn from_settings(settings: &AppSettings) -> Self {
        let family = settings
            .terminal_font_family
            .as_deref()
            .map(|family| SharedString::from(family.to_owned()))
            .unwrap_or_else(|| ui::resolved_editor_font_family(settings));
        let font_size =
            f32::from(settings.terminal_font_size) * f32::from(settings.ui_zoom_percent) / 100.0;
        Self {
            font: configured_font(
                family,
                settings.terminal_font_weight,
                settings.terminal_font_ligatures,
            ),
            font_size: px(font_size),
            line_height: px(
                (font_size * f32::from(settings.terminal_line_height_percent) / 100.0)
                    .round()
                    .max(1.0),
            ),
        }
    }
}

pub(super) fn styled_font(base: &Font, flags: CellFlags) -> Font {
    Font {
        weight: if flags.contains(CellFlags::BOLD) {
            FontWeight(base.weight.0.max(FontWeight::BOLD.0))
        } else {
            base.weight
        },
        style: if flags.contains(CellFlags::ITALIC) {
            FontStyle::Italic
        } else {
            FontStyle::Normal
        },
        ..base.clone()
    }
}

pub(super) fn align_ascii_clusters(layout: &LineLayout, cell_width: Pixels) -> LineLayout {
    // A ligature can consume several columns, so glyph counts cannot position the next cluster.
    let runs = layout
        .runs
        .iter()
        .map(|run| {
            let mut cluster = None;
            let glyphs = run
                .glyphs
                .iter()
                .map(|source| {
                    let (index, shaped_x) = match cluster {
                        Some((index, shaped_x)) if index == source.index => (index, shaped_x),
                        _ => {
                            let value = (source.index, source.position.x);
                            cluster = Some(value);
                            value
                        }
                    };
                    let mut glyph = source.clone();
                    glyph.position.x = cell_width * index as f32 + source.position.x - shaped_x;
                    glyph
                })
                .collect();
            ShapedRun {
                font_id: run.font_id,
                glyphs: ShapedGlyphs::from_vec(glyphs),
            }
        })
        .collect();
    LineLayout {
        font_size: layout.font_size,
        width: cell_width * layout.len as f32,
        ascent: layout.ascent,
        descent: layout.descent,
        runs,
        len: layout.len,
    }
}
