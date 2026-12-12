use std::sync::{Arc, LazyLock};

use gpui_kit::{Font, FontFeatures, FontWeight, SharedString, font};
use pinara_core::AppSettings;

use crate::ui;

pub(crate) fn configured_font(family: SharedString, weight: u16, ligatures: bool) -> Font {
    static NO_LIGATURES: LazyLock<FontFeatures> = LazyLock::new(|| {
        // DirectWrite enables all three by default, including standard letter ligatures.
        FontFeatures(Arc::new(vec![
            ("calt".into(), 0),
            ("liga".into(), 0),
            ("clig".into(), 0),
        ]))
    });
    Font {
        weight: FontWeight(f32::from(weight)),
        features: if ligatures {
            FontFeatures::default()
        } else {
            NO_LIGATURES.clone()
        },
        ..font(family)
    }
}

pub(crate) struct EditorTypography {
    pub font: Font,
    pub line_height: f32,
}

impl EditorTypography {
    pub fn from_settings(settings: &AppSettings) -> Self {
        Self {
            font: configured_font(
                ui::resolved_editor_font_family(settings),
                settings.editor_font_weight,
                settings.editor_font_ligatures,
            ),
            line_height: f32::from(settings.editor_line_height_percent) / 100.0,
        }
    }
}
