use super::*;

use gpui_kit::{
    FontId, FontStyle, FontWeight, GlyphId, LineLayout, Pixels, ShapedGlyph, ShapedGlyphs,
    ShapedRun, point, px,
};
use pinara_core::{AppSettings, CellFlags, TerminalPoint};

use crate::panels::terminal::typography::{TerminalTypography, align_ascii_clusters, styled_font};

#[test]
fn typography_terminal_font_inherits_only_family_and_preserves_ansi_styles() {
    let mut settings = AppSettings {
        editor_font_family: Some("Code Font".into()),
        editor_font_weight: 300,
        terminal_font_weight: 600,
        terminal_font_size: 20,
        ui_zoom_percent: 150,
        terminal_line_height_percent: 160,
        terminal_font_ligatures: false,
        ..AppSettings::default()
    };
    let typography = TerminalTypography::from_settings(&settings);
    assert_eq!(typography.font.family.as_ref(), "Code Font");
    assert_eq!(typography.font.weight, FontWeight(600.0));
    assert_eq!(typography.font_size, px(30.));
    assert_eq!(typography.line_height, px(48.));
    assert_eq!(typography.font.features.is_calt_enabled(), Some(false));

    let normal = styled_font(&typography.font, CellFlags::NONE);
    let mut flags = CellFlags::BOLD;
    flags.insert(CellFlags::ITALIC);
    let bold_italic = styled_font(&typography.font, flags);
    assert_eq!(normal.weight, FontWeight(600.0));
    assert_eq!(normal.style, FontStyle::Normal);
    assert_eq!(bold_italic.weight, FontWeight::BOLD);
    assert_eq!(bold_italic.style, FontStyle::Italic);
    assert_eq!(bold_italic.features, typography.font.features);

    settings.terminal_font_family = Some("Console Font".into());
    settings.terminal_font_weight = 900;
    settings.terminal_font_ligatures = true;
    let independent = TerminalTypography::from_settings(&settings);
    assert_eq!(independent.font.family.as_ref(), "Console Font");
    assert_eq!(
        styled_font(&independent.font, CellFlags::BOLD).weight,
        FontWeight(900.)
    );
    assert!(independent.font.features.tag_value_list().is_empty());

    settings.terminal_font_size = pinara_core::MIN_TERMINAL_FONT_SIZE;
    settings.ui_zoom_percent = pinara_core::settings::MIN_UI_ZOOM;
    settings.terminal_line_height_percent = pinara_core::settings::MIN_TERMINAL_LINE_HEIGHT_PERCENT;
    let compact = TerminalTypography::from_settings(&settings);
    assert_eq!(compact.font_size, px(5.6));
    assert_eq!(compact.line_height, px(7.));
}

#[test]
fn typography_terminal_ligatures_keep_source_columns_and_internal_glyph_offsets() {
    let glyph = |index, x| ShapedGlyph {
        id: GlyphId(1),
        position: point(px(x), px(0.)),
        index,
        is_emoji: false,
    };
    let layout = LineLayout {
        font_size: px(16.),
        width: px(42.),
        ascent: px(12.),
        descent: px(4.),
        len: 5,
        runs: vec![ShapedRun {
            font_id: FontId(1),
            glyphs: ShapedGlyphs::from_vec(vec![
                glyph(0, 0.),
                glyph(0, 2.),
                glyph(2, 19.),
                glyph(4, 34.),
            ]),
        }],
    };
    let aligned = align_ascii_clusters(&layout, px(8.));
    let positions: Vec<_> = aligned.runs[0]
        .glyphs
        .iter()
        .map(|glyph| (glyph.index, glyph.position.x))
        .collect();
    assert_eq!(
        positions,
        vec![(0, px(0.)), (0, px(2.)), (2, px(16.)), (4, px(32.))]
    );
    assert_eq!(aligned.width, px(40.));
    assert_eq!(aligned.len, 5);
    assert_eq!(layout.runs[0].glyphs[2].position.x, px(19.));
    let empty = align_ascii_clusters(&LineLayout::default(), px(8.));
    assert!(empty.runs.is_empty());
    assert_eq!(empty.width, px(0.));
}

#[gpui_kit::test]
fn typography_terminal_zoom_remeasures_grid_and_keeps_mouse_cell_mapping(cx: &mut TestAppContext) {
    let (workbench, vcx, root_dir) = mount_terminal_test_workbench("typography", None, cx);
    let surface = VisualTestContext::update(vcx, |window, cx| {
        let surface = workbench.update(cx, |wb, cx| {
            let id = push_synthetic_tab(
                wb,
                cx,
                ShellChoice::new("PowerShell 7", "pwsh.exe"),
                TerminalSize::new(80, 16),
                "字形🚀 test\r\nnext row".as_bytes(),
            );
            wb.settings_ui.config.terminal_font_size = 12;
            wb.settings_ui.config.terminal_line_height_percent = 125;
            wb.settings_ui.config.ui_zoom_percent = 100;
            cx.notify();
            wb.terminal_panel.tab(id).unwrap().surface.clone()
        });
        window.refresh();
        window.draw(cx).clear(cx);
        surface
    });
    vcx.run_until_parked();
    let measure = |vcx: &mut VisualTestContext| -> (Pixels, Pixels) {
        VisualTestContext::update(vcx, |window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
            let surface = surface.read(cx);
            let p0 = surface.cell_center_pixel(0, 0);
            let p1 = surface.cell_center_pixel(1, 1);
            let position = surface.cell_center_pixel(1, 5);
            let wb = workbench.read(cx);
            let top = wb.terminal_panel.active_tab().unwrap().top_visible_line();
            assert_eq!(
                surface.point_to_terminal_cell(position, wb, true),
                Some(TerminalPoint {
                    line: top + 1,
                    col: 5
                })
            );
            (p1.x - p0.x, p1.y - p0.y)
        })
    };
    let before = measure(vcx);
    assert_eq!(before.1, px(15.));
    VisualTestContext::update(vcx, |_, cx| {
        workbench.update(cx, |wb, cx| {
            wb.settings_ui.config.terminal_font_family = Some("Cascadia Code".into());
            wb.settings_ui.config.terminal_font_weight = 600;
            wb.settings_ui.config.terminal_font_size = 20;
            wb.settings_ui.config.terminal_font_ligatures = true;
            wb.settings_ui.config.terminal_line_height_percent = 180;
            wb.settings_ui.config.ui_zoom_percent = 150;
            cx.notify();
        });
    });
    let after = measure(vcx);
    assert_eq!(after.1, px(54.));
    assert!(after.0 > before.0);
    let _ = std::fs::remove_dir_all(root_dir);
}
