use std::{ops::Range, time::Duration};

use gpui_kit::base::input::{CursorBlink, FoldRange, Rope};
use gpui_kit::component::{
    ActiveTheme as _, Theme,
    input::{Editor, EditorState},
};
use gpui_kit::{
    AppContext as _, Bounds, Context, Entity, IntoElement, Modifiers, MouseButton, Render,
    Styled as _, TestAppContext, VisualTestContext, Window, point, px, relative, size,
};
use pinara_core::{
    AppSettings,
    settings::{CursorMotion, TerminalCursorStyle, WhitespaceMode},
};

use super::{
    EditorGuides, GuideSettings, caret,
    markers::{self, Ending, MarkerCache},
    minimap,
};

fn visible_spaces(text: &str, mode: WhitespaceMode, selections: &[Range<usize>]) -> Vec<usize> {
    let rope = Rope::from(text);
    let mut cache = MarkerCache::default();
    text.char_indices()
        .filter_map(|(offset, ch)| {
            markers::show_whitespace(&rope, offset, ch, mode, selections, &mut cache)
                .then_some(offset)
        })
        .collect()
}

#[test]
fn whitespace_modes_preserve_unicode_byte_positions_and_crlf_edges() {
    let text = "  中 文  \t\r\n\tfoo  ";
    assert_eq!(
        visible_spaces(text, WhitespaceMode::All, &[]),
        [0, 1, 5, 9, 10, 11, 14, 18, 19]
    );
    assert_eq!(
        visible_spaces(text, WhitespaceMode::Boundary, &[]),
        [0, 1, 9, 10, 11, 14, 18, 19]
    );
    assert_eq!(
        visible_spaces(text, WhitespaceMode::Leading, &[]),
        [0, 1, 14]
    );
    assert_eq!(
        visible_spaces(text, WhitespaceMode::Trailing, &[]),
        [9, 10, 11, 18, 19]
    );
    assert_eq!(
        visible_spaces(text, WhitespaceMode::Selection, &[5..11, 18..19]),
        [5, 9, 10, 18]
    );
    assert!(visible_spaces(text, WhitespaceMode::Selection, &[]).is_empty());
}

#[test]
fn whitespace_only_lines_and_isolated_spaces_follow_mode_contracts() {
    for mode in [
        WhitespaceMode::Leading,
        WhitespaceMode::Trailing,
        WhitespaceMode::Boundary,
    ] {
        assert_eq!(visible_spaces(" \t\r\n \n", mode, &[]), [0, 1, 4]);
    }
    assert_eq!(
        visible_spaces("a b", WhitespaceMode::Boundary, &[]),
        Vec::<usize>::new()
    );
    assert_eq!(visible_spaces("a\tb", WhitespaceMode::Boundary, &[]), [1]);
    assert_eq!(visible_spaces(" ", WhitespaceMode::Leading, &[]), [0]);
    assert_eq!(visible_spaces(" ", WhitespaceMode::Trailing, &[]), [0]);
}

#[test]
fn newline_markers_are_exact_and_never_mark_crlf_twice_or_invent_eof() {
    let text = "中\r\n文\n末\r";
    let rope = Rope::from(text);
    let found: Vec<_> = text
        .char_indices()
        .filter_map(|(offset, _)| markers::line_ending(&rope, offset).map(|kind| (offset, kind)))
        .collect();
    assert_eq!(
        found,
        [(3, Ending::CrLf), (8, Ending::Lf), (12, Ending::Cr)]
    );
    assert_eq!(markers::line_ending(&rope, text.len()), None);
    assert_eq!(markers::line_ending(&Rope::new(), 0), None);
    assert_eq!(markers::line_ending(&Rope::from("x"), 0), None);
}

#[test]
fn minimap_sampling_is_bounded_and_covers_both_document_ends() {
    for rows in [1, 2, 512, 10_000_000, usize::MAX] {
        let samples = rows.min(512);
        assert_eq!(minimap::sample_row(0, samples, rows), 0);
        assert_eq!(minimap::sample_row(samples - 1, samples, rows), rows - 1);
        let sequence: Vec<_> = (0..samples)
            .map(|index| minimap::sample_row(index, samples, rows))
            .collect();
        assert!(sequence.windows(2).all(|pair| pair[0] < pair[1]));
    }
    assert_eq!(minimap::sample_row(0, 0, 0), 0);
}

#[test]
fn minimap_uses_real_unicode_text_and_tab_stops_without_scanning_long_rows() {
    let text = Rope::from("中 x\tab  z");
    assert_eq!(
        minimap::text_runs(&text, 0..text.len(), 4),
        [0..1, 2..3, 4..6, 8..9]
    );
    assert_eq!(
        minimap::text_runs(&text, 0..text.len(), 8),
        [0..1, 2..3, 8..10, 12..13]
    );
    let long = Rope::from("a".repeat(1_000_000));
    let runs = minimap::text_runs(&long, 0..long.len(), 4);
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0], 0..80);
    assert!(minimap::text_runs(&Rope::from(" \t\ntext"), 0..7, 0).is_empty());
}

#[test]
fn minimap_navigation_clamps_and_keeps_large_document_precision() {
    let geometry =
        minimap::ScrollGeometry::new(600., 2_000_000_000., 400., -1_000_000_000.).unwrap();
    let grab = geometry.thumb_height * 0.5;
    let restored = geometry.scroll_for_pointer(geometry.thumb_top + grab, grab);
    assert!((restored + 1_000_000_000.).abs() < 200.);
    assert_eq!(geometry.scroll_for_pointer(-100., grab), 0.);
    assert_eq!(geometry.scroll_for_pointer(1000., grab), -1_999_999_600.);
    let short = minimap::ScrollGeometry::new(600., 20., 400., -5.).unwrap();
    assert_eq!(short.thumb_height, 600.);
    assert_eq!(short.scroll_for_pointer(300., 0.), 0.);
    assert!(minimap::ScrollGeometry::new(0., 100., 50., 0.).is_none());
    assert!(minimap::ScrollGeometry::new(600., f64::NAN, 50., 0.).is_none());
    assert!(minimap::ScrollGeometry::new(600., 100., 50., f64::INFINITY).is_none());
}

#[test]
fn caret_shapes_snap_to_device_pixels_and_use_character_width() {
    let native = Bounds::new(point(px(10.3), px(20.2)), size(px(1.), px(17.)));
    for scale in [1., 1.5, 2.] {
        let block = caret::cursor_bounds(native, px(18.), TerminalCursorStyle::Block, scale);
        let underline =
            caret::cursor_bounds(native, px(18.), TerminalCursorStyle::Underline, scale);
        let bar = caret::cursor_bounds(native, px(18.), TerminalCursorStyle::Bar, scale);
        assert_eq!(block.size.width, px(18.));
        assert_eq!(underline.size.width, block.size.width);
        assert!((underline.bottom() - block.bottom()).abs() <= px(1. / scale));
        assert_eq!(bar.size.width, px(1. / scale));
        assert!(underline.size.height < block.size.height);
    }
}

#[test]
fn caret_blink_policy_handles_steady_phases_and_idle_timeout() {
    let interval = Some(Duration::from_millis(500));
    assert_eq!(
        caret::blink_phase(None, None, Duration::from_secs(20)),
        (true, None)
    );
    assert_eq!(
        caret::blink_phase(interval, None, Duration::ZERO),
        (true, interval)
    );
    assert_eq!(
        caret::blink_phase(interval, None, Duration::from_millis(500)),
        (false, interval)
    );
    assert_eq!(
        caret::blink_phase(interval, None, Duration::from_millis(1250)),
        (true, Some(Duration::from_millis(250)))
    );
    assert_eq!(
        caret::blink_phase(
            interval,
            Some(Duration::from_millis(600)),
            Duration::from_millis(550)
        ),
        (false, Some(Duration::from_millis(50)))
    );
    assert_eq!(
        caret::blink_phase(
            interval,
            Some(Duration::from_millis(600)),
            Duration::from_millis(600)
        ),
        (true, None)
    );
}

struct Harness {
    state: Entity<EditorState>,
    guides: EditorGuides,
}

fn mount<'a>(
    cx: &'a mut TestAppContext,
    text: String,
    settings: &AppSettings,
    wrap: bool,
) -> (Entity<Harness>, &'a mut VisualTestContext) {
    cx.background_executor.allow_parking();
    cx.update(|cx| {
        gpui_kit::init(cx);
        Theme::update(cx, |theme| {
            theme.mono_font_family = ".SystemUIFont".into();
            theme.cursor_blink = CursorBlink::steady();
        });
    });
    cx.add_window_view(|window, cx| {
        let state = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("text")
                .show_whitespaces(
                    settings.render_whitespace && settings.whitespace_mode == WhitespaceMode::All,
                )
                .line_number(true)
                .folding(true)
                .soft_wrap(wrap)
                .default_value(text)
        });
        let mut guides = EditorGuides::new();
        guides.apply_settings(settings);
        Harness { state, guides }
    })
}

impl Render for Harness {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.guides.wrap(
            &self.state,
            Editor::new(&self.state)
                .readonly(true)
                .bordered(false)
                .p_0()
                .h(relative(1.))
                .into_any_element(),
            cx,
        )
    }
}

#[gpui_kit::test]
fn guides_draw_without_touching_document_selections_or_readonly_state(cx: &mut TestAppContext) {
    let settings = AppSettings {
        minimap: true,
        render_whitespace: true,
        render_line_endings: true,
        editor_rulers: vec![8, 80],
        editor_cursor_style: TerminalCursorStyle::Block,
        ..AppSettings::default()
    };
    let text = "  中文 x\t \r\n".repeat(200);
    let (view, cx) = mount(cx, text.clone(), &settings, true);
    let editor = view.read_with(cx, |view, _| view.state.clone());
    cx.update(|window, cx| {
        editor.update(cx, |state, cx| state.set_selected_range(2..8, cx));
        window.draw(cx).clear(cx);
        window.draw(cx).clear(cx);
        let state = editor.read(cx);
        assert_eq!(state.text().to_string(), text);
        assert_eq!(state.selected_range(), 2..8);
        assert!(state.presentation().is_readonly());
        assert!(state.input_bounds().size.width > px(0.));
        let mut cache = MarkerCache::default();
        let paint = markers::prepare(
            state,
            &GuideSettings::from(&settings),
            &mut cache,
            window,
            cx,
        )
        .unwrap();
        assert!(!paint.marks.is_empty());
        assert!(!paint.rulers.is_empty());
    });
}

#[gpui_kit::test]
fn minimap_click_and_outside_drag_scroll_without_moving_selection(cx: &mut TestAppContext) {
    let settings = AppSettings {
        minimap: true,
        ..AppSettings::default()
    };
    let text = format!("{}\n", "X".repeat(300)).repeat(600);
    let (view, cx) = mount(cx, text.clone(), &settings, false);
    let editor = view.read_with(cx, |view, _| view.state.clone());
    let (target, horizontal, outside) = cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        editor.update(cx, |state, cx| {
            state.set_selected_range(1..4, cx);
            state.set_scroll_offset(point(px(-40.), px(0.)), cx);
        });
        window.draw(cx).clear(cx);
        (
            point(
                window.viewport_size().width - px(44.),
                window.viewport_size().height * 0.5,
            ),
            editor.read(cx).scroll_offset().x,
            point(px(-20.), window.viewport_size().height + px(100.)),
        )
    });
    cx.simulate_mouse_down(target, MouseButton::Left, Modifiers::default());
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        assert!(editor.read(cx).scroll_y_f64() < -100.);
        assert_eq!(editor.read(cx).scroll_offset().x, horizontal);
        assert_eq!(editor.read(cx).selected_range(), 1..4);
    });
    cx.simulate_mouse_move(outside, Some(MouseButton::Left), Modifiers::default());
    cx.simulate_mouse_up(outside, MouseButton::Left, Modifiers::default());
    let bottom = cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        let state = editor.read(cx);
        let expected =
            state.content_height_f64() - f64::from(f32::from(state.input_bounds().size.height));
        assert!((state.scroll_y_f64() + expected).abs() < 1.);
        assert_eq!(state.scroll_offset().x, horizontal);
        assert_eq!(state.selected_range(), 1..4);
        assert_eq!(state.text().to_string(), text);
        state.scroll_y_f64()
    });
    cx.simulate_mouse_move(
        point(px(1.), px(1.)),
        Some(MouseButton::Left),
        Modifiers::default(),
    );
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        assert_eq!(editor.read(cx).scroll_y_f64(), bottom);
    });
}

#[gpui_kit::test]
fn rulers_follow_horizontal_scrolling_and_font_changes(cx: &mut TestAppContext) {
    let settings = AppSettings {
        editor_rulers: vec![20, 40],
        ..AppSettings::default()
    };
    let (view, cx) = mount(cx, "x".repeat(600), &settings, false);
    let editor = view.read_with(cx, |view, _| view.state.clone());
    let rules = |window: &Window, cx: &gpui_kit::App| {
        markers::prepare(
            editor.read(cx),
            &GuideSettings::from(&settings),
            &mut MarkerCache::default(),
            window,
            cx,
        )
        .unwrap()
        .rulers
    };
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        let baseline = rules(window, cx);
        assert_eq!(baseline.len(), 2);
        editor.update(cx, |state, cx| {
            state.set_scroll_offset(point(px(-20.), px(0.)), cx)
        });
        window.draw(cx).clear(cx);
        let moved = rules(window, cx);
        assert!((moved[0] - baseline[0] - editor.read(cx).scroll_offset().x).abs() < px(0.1));
        Theme::update(cx, |theme| theme.mono_font_size *= 1.5);
        window.refresh();
        window.draw(cx).clear(cx);
        let enlarged = rules(window, cx);
        assert!(((enlarged[1] - enlarged[0]) - (baseline[1] - baseline[0]) * 1.5).abs() < px(0.1));
    });
}

#[gpui_kit::test]
fn folding_removes_hidden_line_end_markers(cx: &mut TestAppContext) {
    let settings = AppSettings {
        render_line_endings: true,
        minimap: true,
        ..AppSettings::default()
    };
    let (view, cx) = mount(
        cx,
        "open\n  one\n  two\nclose\nafter\n".into(),
        &settings,
        false,
    );
    let editor = view.read_with(cx, |view, _| view.state.clone());
    let endings = |window: &Window, cx: &gpui_kit::App| {
        markers::prepare(
            editor.read(cx),
            &GuideSettings::from(&settings),
            &mut MarkerCache::default(),
            window,
            cx,
        )
        .unwrap()
        .marks
        .into_iter()
        .filter(|mark| matches!(mark, markers::Mark::Ending(..)))
        .count()
    };
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        assert_eq!(endings(window, cx), 5);
        editor.update(cx, |state, cx| {
            state.apply_highlighter_fold_candidates(vec![FoldRange::new(0, 3)], cx);
            assert!(state.set_folded(0, true, cx));
        });
        window.draw(cx).clear(cx);
        assert_eq!(endings(window, cx), 3);
        editor.update(cx, |state, cx| state.unfold_all(cx));
        window.draw(cx).clear(cx);
        assert_eq!(endings(window, cx), 5);
    });
}

#[gpui_kit::test]
fn shaped_caret_uses_theme_blink_policy_and_disappears_on_blur(cx: &mut TestAppContext) {
    let settings = AppSettings {
        editor_cursor_style: TerminalCursorStyle::Underline,
        ..AppSettings::default()
    };
    let (view, cx) = mount(cx, "A中 \nB".into(), &settings, false);
    let editor = view.read_with(cx, |view, _| view.state.clone());
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    let paint = |cx: &mut VisualTestContext| {
        cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
            let caret_color: gpui_kit::Background = cx.theme().caret.into();
            window
                .painted_quads()
                .into_iter()
                .filter(|quad| quad.background == caret_color)
                .collect::<Vec<_>>()
        })
    };
    cx.update(|window, cx| {
        Theme::update(cx, |theme| theme.caret = gpui_kit::rgb(0xa1b2c3).into());
        editor.update(cx, |state, cx| {
            state.set_selected_range(1..1, cx);
            state.focus(window, cx);
        });
    });
    let steady = paint(cx);
    assert_eq!(steady.len(), 1);
    assert!(steady[0].bounds.size.width > steady[0].bounds.size.height);
    cx.update(|_, cx| {
        Theme::update(cx, |theme| {
            theme.cursor_blink = CursorBlink::blinking(Duration::from_millis(100))
        })
    });
    assert_eq!(paint(cx).len(), 1);
    cx.run_until_parked();
    cx.background_executor
        .advance_clock(Duration::from_millis(100));
    assert!(paint(cx).is_empty());
    cx.background_executor
        .advance_clock(Duration::from_millis(100));
    assert_eq!(paint(cx).len(), 1);
    cx.update(|_, cx| Theme::update(cx, |theme| theme.cursor_blink = CursorBlink::steady()));
    assert_eq!(paint(cx).len(), 1);
    cx.background_executor.advance_clock(Duration::from_secs(3));
    assert_eq!(paint(cx).len(), 1);
    cx.update(|window, cx| window.blur(cx));
    assert!(paint(cx).is_empty());
}

#[gpui_kit::test]
fn sliding_bar_caret_paints_between_native_targets_and_stops(cx: &mut TestAppContext) {
    for mode in [CursorMotion::Quick, CursorMotion::Glide] {
        let settings = AppSettings {
            cursor_motion: mode,
            editor_cursor_style: TerminalCursorStyle::Bar,
            animations: true,
            ..AppSettings::default()
        };
        let (view, cx) = mount(cx, "ABCDE 中\nsecond line".into(), &settings, false);
        let editor = view.read_with(cx, |view, _| view.state.clone());
        cx.update(|window, cx| {
            cx.set_reduce_motion(false);
            Theme::update(cx, |theme| theme.caret = gpui_kit::rgb(0x2ba197).into());
            window.activate_window();
            editor.update(cx, |state, cx| state.focus(window, cx));
        });
        cx.run_until_parked();

        let paint = |cx: &mut VisualTestContext| {
            cx.update(|window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
                let color: gpui_kit::Background = cx.theme().caret.into();
                let painted = window
                    .painted_quads()
                    .into_iter()
                    .filter(|quad| quad.background == color)
                    .map(|quad| quad.bounds)
                    .collect::<Vec<_>>();
                let native = editor
                    .read(cx)
                    .prepaint_caret_geometry()
                    .unwrap()
                    .cursor_bounds();
                let scale = window.scale_factor();
                (painted, native.left().scale(scale).round())
            })
        };

        let (start, start_x) = paint(cx);
        assert_eq!(start.len(), 1);
        assert_eq!(start[0].left(), start_x);
        cx.simulate_keystrokes("right");
        let (first, target_x) = paint(cx);
        assert_eq!(first.len(), 1);
        assert!(first[0].left() < target_x);
        cx.update(|_, cx| assert_eq!(editor.read(cx).selected_range(), 1..1));
        cx.background_executor
            .advance_clock(Duration::from_millis(80));
        let (later, _) = paint(cx);
        assert_eq!(later.len(), 1);
        assert!(later[0].left() > start_x);
        assert_eq!(later[0].left() == target_x, mode == CursorMotion::Quick);
        cx.background_executor
            .advance_clock(Duration::from_millis(80));
        let (end, _) = paint(cx);
        assert_eq!(end.len(), 1);
        assert_eq!(end[0].left(), target_x);

        cx.simulate_keystrokes("right");
        let (moving, target) = paint(cx);
        assert!(moving[0].left() < target);
        cx.update(|_, cx| {
            editor.update(cx, |state, cx| state.set_selected_range(3..3, cx));
        });
        let (jumped, target) = paint(cx);
        assert_eq!(jumped.len(), 1);
        assert_eq!(jumped[0].left(), target);

        cx.simulate_keystrokes("right");
        let (moving, target) = paint(cx);
        assert!(moving[0].left() < target);
        cx.update(|_, cx| cx.set_reduce_motion(true));
        let (reduced, _) = paint(cx);
        assert_eq!(reduced.len(), 1);
        assert_eq!(reduced[0].left(), target);
        cx.update(|_, cx| cx.set_reduce_motion(false));
    }
}

mod reading_tests;
