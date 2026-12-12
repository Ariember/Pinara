use super::*;
use crate::editor::EditorAdapter;
use gpui_kit::base::input::FoldRange;
use gpui_kit::component::Theme;
use gpui_kit::{Context, Entity, IntoElement, Render, TestAppContext, VisualTestContext, size};
use pinara_core::AppSettings;

struct Harness {
    editor: EditorAdapter,
}

impl Render for Harness {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.editor.render_element(true, cx)
    }
}

fn settings() -> AppSettings {
    AppSettings {
        relative_line_numbers: true,
        editor_font_family: Some(".SystemUIFont".into()),
        ..AppSettings::default()
    }
}

fn mount<'a>(
    cx: &'a mut TestAppContext,
    text: &str,
    settings: &AppSettings,
) -> (Entity<Harness>, &'a mut VisualTestContext) {
    cx.background_executor.allow_parking();
    cx.update(|cx| {
        gpui_kit::init(cx);
        Theme::update(cx, |theme| theme.mono_font_family = ".SystemUIFont".into());
    });
    cx.add_window_view(|window, cx| {
        let mut editor = EditorAdapter::new_with_text(
            text.into(),
            Some(std::path::Path::new("sample.txt")),
            window,
            cx,
        );
        editor.apply_settings(settings, window, cx);
        Harness { editor }
    })
}

fn labels(paint: &RelativePaint) -> Vec<&str> {
    paint
        .labels
        .iter()
        .map(|(_, line)| line.text.as_ref())
        .collect()
}

#[test]
fn relative_requires_both_switches_and_restores_native_colors() {
    for line_numbers in [false, true] {
        for relative_line_numbers in [false, true] {
            let settings = GuideSettings::from(&AppSettings {
                line_numbers,
                relative_line_numbers,
                ..settings()
            });
            assert_eq!(
                settings.relative_line_numbers,
                line_numbers && relative_line_numbers
            );
            let style = gutter_style(settings.relative_line_numbers);
            assert_eq!(
                style.line_number_color().map(|color| color.a),
                settings.relative_line_numbers.then_some(0.)
            );
            assert_eq!(
                style.active_line_number_color().map(|color| color.a),
                settings.relative_line_numbers.then_some(0.)
            );
        }
    }
}

#[gpui_kit::test]
fn relative_labels_follow_physical_rows_folds_empty_lines_and_active_selection(
    cx: &mut TestAppContext,
) {
    let settings = settings();
    let text = "中😀\r\n\r\n  alpha\r\n  beta\r\nend\r\n";
    let (view, cx) = mount(cx, text, &settings);
    let state = view.read_with(cx, |view, _| view.editor.entity().clone());
    cx.update(|window, cx| {
        state.update(cx, |state, cx| {
            let cursor = text.find("alpha").unwrap();
            state.set_selected_range(cursor..cursor, cx);
        });
        window.draw(cx).clear(cx);
        let paint = prepare(state.read(cx), &GuideSettings::from(&settings), window, cx).unwrap();
        assert_eq!(labels(&paint), ["2", "1", "3", "1", "2", "3"]);
        for (row, (origin, line)) in paint.labels.iter().enumerate() {
            assert_eq!(origin.y, state.read(cx).row_bounds(row).unwrap().top());
            assert!((origin.x + line.width - paint.clip.right()).abs() < px(0.001));
        }
        state.update(cx, |state, cx| {
            state.apply_highlighter_fold_candidates(vec![FoldRange::new(0, 4)], cx);
            assert!(state.set_folded(0, true, cx));
            state.set_selected_range(0..0, cx);
        });
        window.draw(cx).clear(cx);
        let paint = prepare(state.read(cx), &GuideSettings::from(&settings), window, cx).unwrap();
        assert_eq!(labels(&paint), ["1", "4", "5"]);
        assert_eq!(state.read(cx).text().to_string(), text);
        assert!(state.read(cx).presentation().is_readonly());
        state.update(cx, |state, cx| {
            state.unfold_all(cx);
            state.set_selected_range_with_direction(0..text.find("beta").unwrap(), true, cx);
        });
        window.draw(cx).clear(cx);
        assert_eq!(
            labels(&prepare(state.read(cx), &GuideSettings::from(&settings), window, cx).unwrap()),
            ["1", "1", "2", "3", "4", "5"]
        );
    });
}

#[gpui_kit::test]
fn relative_column_preserves_icons_and_tracks_scrolling_font_and_resize(cx: &mut TestAppContext) {
    let mut settings = settings();
    let text = format!("{}\n", "中😀text ".repeat(100)).repeat(100);
    let (view, cx) = mount(cx, &text, &settings);
    let state = view.read_with(cx, |view, _| view.editor.entity().clone());
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        let before = number_column(state.read(cx)).unwrap();
        view.update(cx, |view, cx| {
            view.editor.set_bookmark_rows(vec![0], cx);
            cx.notify();
        });
        window.draw(cx).clear(cx);
        let with_icons = number_column(state.read(cx)).unwrap();
        assert!(with_icons.left() > before.left());
        assert!((with_icons.size.width - before.size.width).abs() < px(0.001));
        let hit = state
            .read(cx)
            .hit_test(point(with_icons.left() - px(0.1), with_icons.center().y))
            .unwrap();
        assert!(matches!(
            hit.area,
            InputHitArea::Gutter {
                column: Some(GutterColumn::Icons),
                ..
            }
        ));
        let hit = state
            .read(cx)
            .hit_test(point(with_icons.right() + px(0.1), with_icons.center().y))
            .unwrap();
        assert!(matches!(
            hit.area,
            InputHitArea::Gutter {
                column: Some(GutterColumn::FoldIcons),
                ..
            }
        ));
        state.update(cx, |state, cx| {
            state.set_scroll_offset(point(px(-80.), px(-105.)), cx)
        });
        window.draw(cx).clear(cx);
        assert_eq!(number_column(state.read(cx)).unwrap(), with_icons);
        let paint = prepare(state.read(cx), &GuideSettings::from(&settings), window, cx).unwrap();
        assert!(!paint.labels.is_empty());
        for (origin, _) in &paint.labels {
            assert!(
                origin.y < paint.clip.bottom() && origin.y + paint.line_height > paint.clip.top()
            );
        }
        settings.word_wrap = true;
        settings.editor_line_height_percent = 200;
        view.update(cx, |view, cx| {
            view.editor.apply_settings(&settings, window, cx);
            cx.notify();
        });
        Theme::update(cx, |theme| theme.mono_font_size *= 1.5);
        window.refresh();
        window.draw(cx).clear(cx);
        assert!(number_column(state.read(cx)).unwrap().size.width > with_icons.size.width);
    });
    cx.simulate_resize(size(px(320.), px(240.)));
    cx.update(|window, cx| {
        state.update(cx, |state, cx| {
            state.set_scroll_offset(point(px(0.), px(0.)), cx)
        });
        window.draw(cx).clear(cx);
        let paint = prepare(state.read(cx), &GuideSettings::from(&settings), window, cx).unwrap();
        assert_eq!(labels(&paint), ["1"]);
        assert!(state.read(cx).row_bounds(0).unwrap().size.height > paint.line_height);
        assert_eq!(state.read(cx).text().to_string(), text);
        state.update(cx, |state, cx| {
            state.set_scroll_offset(point(px(0.), -paint.line_height * 2.), cx)
        });
        window.draw(cx).clear(cx);
        assert!(
            prepare(state.read(cx), &GuideSettings::from(&settings), window, cx)
                .unwrap()
                .labels
                .is_empty()
        );
        settings.line_numbers = false;
        view.update(cx, |view, cx| {
            view.editor.apply_settings(&settings, window, cx);
            cx.notify();
        });
        window.draw(cx).clear(cx);
        assert!(prepare(state.read(cx), &GuideSettings::from(&settings), window, cx).is_none());
    });
}

#[gpui_kit::test]
fn relative_empty_document_has_one_absolute_label(cx: &mut TestAppContext) {
    let settings = settings();
    let (view, cx) = mount(cx, "", &settings);
    cx.update(|window, cx| {
        let unlaid_out =
            gpui_kit::AppContext::new(cx, |cx| EditorState::new(window, cx).line_number(true));
        assert!(
            prepare(
                unlaid_out.read(cx),
                &GuideSettings::from(&settings),
                window,
                cx
            )
            .is_none()
        );
        window.draw(cx).clear(cx);
        let state = view.read(cx).editor.entity().read(cx);
        assert_eq!(
            labels(&prepare(state, &GuideSettings::from(&settings), window, cx).unwrap()),
            ["1"]
        );
    });
}
