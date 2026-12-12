use super::*;

use gpui_kit::component::{Theme, input::Undo};
use gpui_kit::{
    Context, EntityInputHandler as _, FontWeight, IntoElement, Render, TestAppContext,
    VisualTestContext,
};
use pinara_core::AppSettings;

struct TypographyHarness {
    editor: EditorAdapter,
}

impl Render for TypographyHarness {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.editor.render_element(false, cx)
    }
}

#[test]
fn typography_disables_all_default_ligature_features_and_keeps_font_identity() {
    let font = typography::configured_font("Code 字体".into(), 600, false);
    assert_eq!(font.family.as_ref(), "Code 字体");
    assert_eq!(font.weight, FontWeight(600.0));
    assert_eq!(
        font.features.tag_value_list(),
        &[
            ("calt".to_owned(), 0),
            ("liga".to_owned(), 0),
            ("clig".to_owned(), 0)
        ]
    );
    let enabled = typography::configured_font(font.family.clone(), 600, true);
    assert!(enabled.features.tag_value_list().is_empty());
    assert_eq!(enabled.family, font.family);
    assert_eq!(enabled.weight, font.weight);
}

#[gpui_kit::test]
fn typography_relayout_keeps_unicode_selection_undo_and_readonly(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    cx.update(|cx| {
        gpui_kit::init(cx);
        Theme::update(cx, |theme| theme.mono_font_size = px(16.));
    });
    let original = "// 测量 🚀\nint count = 1;\n";
    let (view, vcx) = cx.add_window_view(|window, cx| TypographyHarness {
        editor: EditorAdapter::new_with_text(original.into(), None, window, cx),
    });
    let state = view.read_with(vcx, |view, _| view.editor.entity().clone());
    VisualTestContext::update(vcx, |window, cx| {
        state.update(cx, |state, cx| {
            state.focus(window, cx);
            let start = original.find("count").unwrap();
            state.set_selected_range(start..start + "count".len(), cx);
            state.replace_text_in_range(None, "total", window, cx);
        });
        let changed = state.read(cx).text().to_string();
        assert_eq!(changed, original.replace("count", "total"));
        let selection = "// ".len().."// 测量 🚀".len();
        state.update(cx, |state, cx| {
            state.set_selected_range(selection.clone(), cx)
        });
        let settings = AppSettings {
            editor_font_family: Some("Cascadia Code".into()),
            editor_font_weight: 700,
            editor_line_height_percent: 200,
            editor_font_ligatures: false,
            ..AppSettings::default()
        };
        view.update(cx, |view, cx| {
            view.editor.apply_settings(&settings, window, cx);
            assert_eq!(view.editor.typography.font.family.as_ref(), "Cascadia Code");
            assert_eq!(view.editor.typography.font.weight, FontWeight::BOLD);
            cx.notify();
        });
        window.draw(cx).clear(cx);
        let editor = state.read(cx);
        assert_eq!(editor.text().to_string(), changed);
        assert_eq!(editor.selected_range(), selection);
        assert_eq!(
            editor.prepaint_caret_geometry().unwrap().line_height(),
            px(32.)
        );
        window.dispatch_action(Box::new(Undo), cx);
    });
    vcx.run_until_parked();
    assert_eq!(
        state.read_with(vcx, |state, _| state.text().to_string()),
        original
    );

    VisualTestContext::update(vcx, |window, cx| {
        view.update(cx, |view, cx| {
            view.editor.set_manual_readonly(true, cx);
            view.editor
                .apply_settings(&AppSettings::default(), window, cx);
            cx.notify();
        });
        window.draw(cx).clear(cx);
        state.update(cx, |state, cx| {
            assert!(!state.is_editable());
            state.replace_text_in_range(None, "blocked", window, cx);
        });
        assert_eq!(state.read(cx).text().to_string(), original);
    });
}

#[gpui_kit::test]
fn typography_changes_preserve_uncommitted_ime_text(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    cx.update(gpui_kit::init);
    let original = "// 编辑 🚀\n";
    let (view, vcx) = cx.add_window_view(|window, cx| TypographyHarness {
        editor: EditorAdapter::new_with_text(original.into(), None, window, cx),
    });
    VisualTestContext::update(vcx, |window, cx| {
        let state = view.read(cx).editor.entity().clone();
        state.update(cx, |state, cx| {
            state.focus(window, cx);
            state.set_selected_range(original.len()..original.len(), cx);
            state.replace_and_mark_text_in_range(None, "zhongwen", None, window, cx);
        });
        let composing_text = state.read(cx).text().to_string();
        let composing_selection = state.read(cx).selected_range();
        let settings = AppSettings {
            editor_font_family: Some("Consolas".into()),
            editor_font_weight: 300,
            editor_line_height_percent: 250,
            ..AppSettings::default()
        };
        view.update(cx, |view, cx| {
            view.editor.apply_settings(&settings, window, cx);
            cx.notify();
        });
        window.draw(cx).clear(cx);
        assert!(state.read(cx).is_composing());
        assert_eq!(state.read(cx).text().to_string(), composing_text);
        assert_eq!(state.read(cx).selected_range(), composing_selection);
        state.update(cx, |state, cx| {
            state.replace_text_in_range(None, "中文", window, cx)
        });
        assert!(!state.read(cx).is_composing());
        assert_eq!(state.read(cx).text().to_string(), format!("{original}中文"));
        window.dispatch_action(Box::new(Undo), cx);
    });
    vcx.run_until_parked();
    assert_eq!(
        view.read_with(vcx, |view, cx| view.editor.snapshot_text(cx)),
        original
    );
}
