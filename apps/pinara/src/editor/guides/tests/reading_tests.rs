use super::*;
use crate::editor::guides::{brackets, reading};

#[test]
fn all_whitespace_uses_native_markers_without_a_second_overlay() {
    let settings = AppSettings {
        render_whitespace: true,
        whitespace_mode: WhitespaceMode::All,
        ..AppSettings::default()
    };
    assert_eq!(GuideSettings::from(&settings).whitespace, None);
    for mode in [
        WhitespaceMode::Boundary,
        WhitespaceMode::Selection,
        WhitespaceMode::Leading,
        WhitespaceMode::Trailing,
    ] {
        let settings = AppSettings {
            whitespace_mode: mode,
            ..settings.clone()
        };
        assert_eq!(GuideSettings::from(&settings).whitespace, Some(mode));
        assert_eq!(
            GuideSettings::from(&AppSettings {
                render_whitespace: false,
                ..settings
            })
            .whitespace,
            None
        );
    }
}

#[test]
fn brackets_preserve_byte_offsets_and_skip_c_strings_comments_and_raw_strings() {
    use brackets::{BracketCache, scan};
    let source = "中😀 fn([x]) { \"}\\\"[\"; '\\''; /* ) */ // }\\\r\n] still comment\n R\"tag(\" } ] )tag\"; }";
    let pairs = scan(source, || false).unwrap();
    assert_eq!(pairs.len(), 3);
    let mut cache = BracketCache::default();
    cache.install(pairs.clone());
    for pair in pairs {
        assert!(matches!(
            (
                &source[pair.open..pair.open + 1],
                &source[pair.close..pair.close + 1]
            ),
            ("(", ")") | ("[", "]") | ("{", "}")
        ));
        assert_eq!(cache.adjacent(pair.open), Some(pair));
        assert_eq!(cache.adjacent(pair.close), Some(pair));
    }
    let inside = source.find('x').unwrap();
    assert_eq!(
        cache.enclosing(inside).unwrap().open,
        source.find('[').unwrap()
    );
    assert!(scan("([)]", || false).unwrap().is_empty());
    assert!(scan("{ /* unterminated }", || false).unwrap().is_empty());
    assert!(scan("{ R\"tag( }", || false).unwrap().is_empty());
    assert_eq!(scan("{}", || true), None);
    let mut checks = 0;
    let source = format!("/*{}*/()", " ".repeat(16_384));
    assert_eq!(
        scan(&source, || {
            checks += 1;
            checks > 1
        }),
        None
    );
    assert!(
        scan("\"😀\" ()", || false)
            .unwrap()
            .iter()
            .all(|pair| pair.open >= 7)
    );
    let siblings = format!("{{{} tail }}", "();".repeat(2000));
    cache.install(scan(&siblings, || false).unwrap());
    assert_eq!(cache.enclosing(siblings.len() - 2).unwrap().open, 0);
    assert_eq!(cache.enclosing(siblings.len()), None);
}

#[test]
fn color_literals_require_exact_lengths_and_preserve_alpha() {
    for (literal, value) in [
        ("#123", 0x112233ff),
        ("#1234", 0x11223344),
        ("#1A2b3C", 0x1a2b3cff),
        ("#1A2b3C80", 0x1a2b3c80),
    ] {
        let text = Rope::from(format!("中😀 {literal};"));
        assert_eq!(reading::hex_color(&text, 8), Some((literal.len(), value)));
    }
    for invalid in [
        "#",
        "#12",
        "#12345",
        "#1234567",
        "#123456789",
        "#123456g",
        "#123_",
        "#fff中",
    ] {
        assert_eq!(
            reading::hex_color(&Rope::from(invalid), 0),
            None,
            "{invalid}"
        );
    }
    assert_eq!(reading::hex_color(&Rope::from("x#fff"), 1), None);
    assert_eq!(reading::hex_color(&Rope::new(), 0), None);
}

#[test]
fn sticky_scope_uses_real_enclosing_folds_and_drops_at_closing_row() {
    let folds = [
        FoldRange::new(0, 40),
        FoldRange::new(2, 10),
        FoldRange::new(12, 20),
    ];
    assert_eq!(reading::scope_header(&folds, 0), None);
    assert_eq!(reading::scope_header(&folds, 5), Some(2));
    assert_eq!(reading::scope_header(&folds, 10), Some(0));
    assert_eq!(reading::scope_header(&folds, 15), Some(12));
    assert_eq!(reading::scope_header(&folds, 40), None);
}

#[gpui_kit::test]
fn reading_markers_use_real_layout_and_real_diagnostics_without_editing(cx: &mut TestAppContext) {
    use gpui_kit::base::input::{Diagnostic, DiagnosticSeverity, Position};
    let settings = AppSettings {
        color_preview: true,
        inline_diagnostics: true,
        highlight_brackets: true,
        ..AppSettings::default()
    };
    let text = "中😀 { #123456 }\n".to_owned();
    let (view, cx) = mount(cx, text.clone(), &settings, false);
    let editor = view.read_with(cx, |view, _| view.state.clone());
    let mut brackets = brackets::BracketCache::default();
    brackets.install(brackets::scan(&text, || false).unwrap());
    cx.update(|window, cx| {
        editor.update(cx, |state, cx| {
            state.set_selected_range(8..8, cx);
            let rope = state.text().clone();
            let diagnostics = state.diagnostics_mut().unwrap();
            diagnostics.reset(&rope);
            diagnostics.push(
                Diagnostic::new(Position::new(0, 3)..Position::new(0, 4), "warning")
                    .with_severity(DiagnosticSeverity::Warning),
            );
            diagnostics.push(
                Diagnostic::new(
                    Position::new(0, 3)..Position::new(0, 4),
                    "actual failure\nmore",
                )
                .with_severity(DiagnosticSeverity::Error),
            );
        });
        window.draw(cx).clear(cx);
        let paint = reading::prepare(
            &editor,
            &GuideSettings::from(&settings),
            &brackets,
            window,
            cx,
        )
        .unwrap();
        assert_eq!(paint.quads.len(), 3);
        assert_eq!(paint.labels.len(), 1);
        assert_eq!(paint.labels[0].1.text.as_ref(), "actual failure more");
        let state = editor.read(cx);
        let source_bounds = state.range_to_bounds(&(10..17)).unwrap();
        assert_eq!(paint.quads[2].0.left(), source_bounds.left());
        assert_eq!(paint.quads[2].0.size.width, source_bounds.size.width);
        assert_eq!(paint.labels[0].0.y, source_bounds.top());
        assert_eq!(state.selected_range(), 8..8);
        assert_eq!(state.text().to_string(), text);
        assert!(state.presentation().is_readonly());
        editor.update(cx, |state, _| state.diagnostics_mut().unwrap().clear());
        assert!(
            reading::prepare(
                &editor,
                &GuideSettings::from(&settings),
                &brackets,
                window,
                cx
            )
            .unwrap()
            .labels
            .is_empty()
        );
    });
}

#[gpui_kit::test]
fn sticky_header_click_scrolls_to_real_scope_without_selecting_hidden_text(
    cx: &mut TestAppContext,
) {
    let settings = AppSettings {
        sticky_scroll: true,
        highlight_brackets: false,
        ..AppSettings::default()
    };
    let text = format!("scope {{\n{}}}\n", "  body\n".repeat(200));
    let (view, cx) = mount(cx, text.clone(), &settings, false);
    let editor = view.read_with(cx, |view, _| view.state.clone());
    let click = cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        editor.update(cx, |state, cx| {
            state.apply_highlighter_fold_candidates(vec![FoldRange::new(0, 201)], cx);
            state.set_scroll_y_f64(-300., cx);
        });
        window.draw(cx).clear(cx);
        let paint = reading::prepare(
            &editor,
            &GuideSettings::from(&settings),
            &brackets::BracketCache::default(),
            window,
            cx,
        )
        .unwrap();
        assert_eq!(paint.sticky.as_ref().map(|header| header.row), Some(0));
        let clip = markers::text_clip(editor.read(cx), window).unwrap();
        point(clip.left() + px(10.), clip.top() + px(4.))
    });
    cx.simulate_mouse_down(click, MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_up(click, MouseButton::Left, Modifiers::default());
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        let state = editor.read(cx);
        assert_eq!(state.scroll_y_f64(), 0.);
        assert_eq!(state.selected_range(), 0..0);
        assert_eq!(state.text().to_string(), text);
    });
}

#[gpui_kit::test]
fn decorations_remain_visible_in_scrolled_soft_wrapped_rows(cx: &mut TestAppContext) {
    let settings = AppSettings {
        render_whitespace: true,
        whitespace_mode: WhitespaceMode::Boundary,
        editor_rulers: vec![8],
        ..AppSettings::default()
    };
    let (view, cx) = mount(cx, "中😀  x  ".repeat(4000), &settings, true);
    let editor = view.read_with(cx, |view, _| view.state.clone());
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        editor.update(cx, |state, cx| state.set_scroll_y_f64(-2000., cx));
        window.draw(cx).clear(cx);
        let state = editor.read(cx);
        assert!(state.scroll_y_f64() < -100.);
        let paint = markers::prepare(
            state,
            &GuideSettings::from(&settings),
            &mut MarkerCache::default(),
            window,
            cx,
        )
        .unwrap();
        assert_eq!(paint.rulers.len(), 1);
        assert!(!paint.marks.is_empty());
    });
}

#[gpui_kit::test]
fn folded_colors_are_not_projected_onto_the_fold_header(cx: &mut TestAppContext) {
    let settings = AppSettings {
        color_preview: true,
        highlight_brackets: false,
        ..AppSettings::default()
    };
    let (view, cx) = mount(cx, "{\n #123\n #abcdef\n}\n#fed\n".into(), &settings, false);
    let editor = view.read_with(cx, |view, _| view.state.clone());
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        let paint = |window: &Window, cx: &gpui_kit::App| {
            reading::prepare(
                &editor,
                &GuideSettings::from(&settings),
                &brackets::BracketCache::default(),
                window,
                cx,
            )
            .unwrap()
        };
        assert_eq!(paint(window, cx).quads.len(), 3);
        editor.update(cx, |state, cx| {
            state.apply_highlighter_fold_candidates(vec![FoldRange::new(0, 3)], cx);
            assert!(state.set_folded(0, true, cx));
        });
        window.draw(cx).clear(cx);
        assert_eq!(paint(window, cx).quads.len(), 1);
    });
}

#[gpui_kit::test]
fn bracket_scan_discards_old_document_results_and_can_be_disabled(cx: &mut TestAppContext) {
    let settings = AppSettings {
        bracket_guides: true,
        ..AppSettings::default()
    };
    let (view, cx) = mount(cx, "{}".into(), &settings, false);
    let (editor, cache) = view.read_with(cx, |view, _| {
        (view.state.clone(), view.guides.brackets.clone())
    });
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        editor.update(cx, |state, cx| state.set_value("x[]", window, cx));
        window.draw(cx).clear(cx);
    });
    cx.run_until_parked();
    assert_eq!(cache.borrow().adjacent(0), None);
    assert_eq!(
        cache.borrow().adjacent(1),
        Some(brackets::Pair { open: 1, close: 2 })
    );
    view.update(cx, |view, cx| {
        view.guides.apply_settings(&AppSettings {
            bracket_guides: false,
            highlight_brackets: false,
            ..settings.clone()
        });
        cx.notify();
    });
    cx.run_until_parked();
    assert_eq!(cache.borrow().adjacent(1), None);
}

#[gpui_kit::test]
fn bracket_guide_uses_scope_indentation_with_both_ends_offscreen(cx: &mut TestAppContext) {
    let settings = AppSettings {
        bracket_guides: true,
        horizontal_bracket_guides: true,
        highlight_brackets: false,
        ..AppSettings::default()
    };
    let text = format!("  scope_name() {{\n{}  }}\n", "    body\n".repeat(200));
    let (view, cx) = mount(cx, text.clone(), &settings, false);
    let editor = view.read_with(cx, |view, _| view.state.clone());
    let mut brackets = brackets::BracketCache::default();
    brackets.install(brackets::scan(&text, || false).unwrap());
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        editor.update(cx, |state, cx| {
            state.set_selected_range(50..50, cx);
            state.set_scroll_y_f64(-500., cx);
        });
        window.draw(cx).clear(cx);
        let paint = reading::prepare(
            &editor,
            &GuideSettings::from(&settings),
            &brackets,
            window,
            cx,
        )
        .unwrap();
        assert_eq!(paint.quads.len(), 1);
        assert!(editor.read(cx).row_bounds(0).is_none());
        assert!(editor.read(cx).row_bounds(201).is_none());
        let font = markers::editor_font(&GuideSettings::from(&settings), cx);
        let space = markers::shape(
            " ",
            &font,
            cx.theme().mono_font_size,
            cx.theme().foreground,
            window,
        )
        .width;
        let expected = markers::text_origin(editor.read(cx)).unwrap() + space * 2.;
        assert_eq!(paint.quads[0].0.left(), expected);
    });
}

#[test]
fn visible_bracket_scopes_include_ancestors_and_respect_disjoint_ranges() {
    let source = "{\n  [\n    中文\n  ]\n}\n{\n  hidden\n}\n{\n  visible\n}\n";
    let pairs = brackets::scan(source, || false).unwrap();
    let mut cache = brackets::BracketCache::default();
    cache.install(pairs.clone());
    let inside = source.find('中').unwrap();
    let visible = source.find("visible").unwrap();
    let ranges = [inside..inside + 3, visible..visible + 1];
    let current = cache.enclosing(inside);
    assert_eq!(
        cache.visible_scopes(&ranges, current, false),
        [current.unwrap()]
    );
    assert!(cache.visible_scopes(&ranges, None, false).is_empty());
    let scopes = cache.visible_scopes(&ranges, current, true);
    assert_eq!(scopes.len(), 3);
    assert_eq!(
        scopes.iter().filter(|pair| Some(**pair) == current).count(),
        1
    );
    let hidden = cache.enclosing(source.find("hidden").unwrap()).unwrap();
    assert!(!scopes.contains(&hidden));
    assert!(cache.visible_scopes(&[], current, true).is_empty());
    assert!(
        cache
            .visible_scopes(std::slice::from_ref(&(inside..inside)), current, true)
            .is_empty()
    );
    assert!(
        cache
            .visible_scopes(
                std::slice::from_ref(&(source.len()..source.len() + 1)),
                current,
                true
            )
            .is_empty()
    );
}

#[test]
fn visible_bracket_scopes_bound_deep_nesting_and_keep_the_current_scope() {
    let source = format!("{}x{}", "{".repeat(4096), "}".repeat(4096));
    let mut cache = brackets::BracketCache::default();
    cache.install(brackets::scan(&source, || false).unwrap());
    let current = cache.enclosing(4096).unwrap();
    let scopes = cache.visible_scopes(std::slice::from_ref(&(4096..4097)), Some(current), true);
    assert_eq!(scopes.len(), 128);
    assert_eq!(scopes[0], current);
    assert_eq!(scopes.iter().filter(|pair| **pair == current).count(), 1);
    assert!(
        scopes
            .iter()
            .all(|pair| pair.open < 4096 && pair.close >= 4097)
    );
}

#[gpui_kit::test]
fn horizontal_bracket_caps_stay_in_real_tab_indentation_and_preserve_text(cx: &mut TestAppContext) {
    use gpui_kit::base::input::TabSize;
    let settings = AppSettings {
        bracket_guides: true,
        horizontal_bracket_guides: true,
        highlight_brackets: false,
        tab_width: 4,
        ..AppSettings::default()
    };
    let text = "\t作用域 {\n\t\t中文();\n\t}\n".to_owned();
    let (view, cx) = mount(cx, text.clone(), &settings, false);
    let editor = view.read_with(cx, |view, _| view.state.clone());
    let mut cache = brackets::BracketCache::default();
    cache.install(brackets::scan(&text, || false).unwrap());
    cx.update(|window, cx| {
        editor.update(cx, |state, cx| {
            state.set_tab_size(
                TabSize {
                    tab_size: 4,
                    hard_tabs: true,
                },
                cx,
            );
            let offset = text.find('中').unwrap();
            state.set_selected_range(offset..offset, cx);
        });
        window.draw(cx).clear(cx);
        let paint =
            reading::prepare(&editor, &GuideSettings::from(&settings), &cache, window, cx).unwrap();
        assert_eq!(paint.quads.len(), 3);
        let state = editor.read(cx);
        let indent = text.find('作').unwrap();
        let body = text.find('中').unwrap();
        let indent = state.range_to_bounds(&(indent..indent)).unwrap();
        let body = state.range_to_bounds(&(body..body)).unwrap();
        assert_eq!(paint.quads[0].0.left(), indent.left());
        for (cap, _) in &paint.quads[1..] {
            assert_eq!(cap.size.height, px(1.));
            assert!(cap.left() >= indent.left());
            assert!(cap.right() <= body.left() - px(1.));
            assert!(cap.top() >= body.top() && cap.bottom() <= body.bottom());
        }
        assert_eq!(paint.quads[1].0.top(), body.top());
        assert_eq!(paint.quads[2].0.bottom(), body.bottom());
        assert_eq!(state.text().to_string(), text);
        assert!(state.presentation().is_readonly());
        assert_eq!(
            state.selected_range(),
            body_offset(&text)..body_offset(&text)
        );
    });

    fn body_offset(text: &str) -> usize {
        text.find('中').unwrap()
    }
}

#[gpui_kit::test]
fn bracket_caps_skip_glyphs_and_geometry_obeys_its_scan_budget(cx: &mut TestAppContext) {
    let settings = AppSettings {
        bracket_guides: true,
        horizontal_bracket_guides: true,
        highlight_brackets: false,
        ..AppSettings::default()
    };
    let text = "{\n中文();\n}\n".to_owned();
    let pair = brackets::scan(&text, || false)
        .unwrap()
        .into_iter()
        .find(|pair| pair.open == 0)
        .unwrap();
    let (view, cx) = mount(cx, text.clone(), &settings, false);
    let editor = view.read_with(cx, |view, _| view.state.clone());
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        let state = editor.read(cx);
        let clip = markers::text_clip(state, window).unwrap();
        let mut budget = 16_384;
        let bounds = reading::scope_guide_bounds(
            state,
            pair,
            &GuideSettings::from(&settings),
            clip,
            px(8.),
            &mut budget,
        );
        assert_eq!(bounds.len(), 1);
        assert!(budget < 16_384);
        assert!(
            reading::scope_guide_bounds(
                state,
                pair,
                &GuideSettings::from(&settings),
                clip,
                px(8.),
                &mut 0,
            )
            .is_empty()
        );
        assert_eq!(state.text().to_string(), text);
    });
}

#[gpui_kit::test]
fn all_bracket_guides_omit_folded_scopes_and_paint_current_last(cx: &mut TestAppContext) {
    let settings = AppSettings {
        bracket_guides: true,
        all_bracket_guides: true,
        highlight_brackets: false,
        ..AppSettings::default()
    };
    let text = "outer {\n  inner {\n    中文\n  }\n}\n".to_owned();
    let (view, cx) = mount(cx, text.clone(), &settings, false);
    let editor = view.read_with(cx, |view, _| view.state.clone());
    let mut cache = brackets::BracketCache::default();
    cache.install(brackets::scan(&text, || false).unwrap());
    cx.update(|window, cx| {
        editor.update(cx, |state, cx| {
            let offset = text.find('中').unwrap();
            state.set_selected_range(offset..offset, cx);
        });
        window.draw(cx).clear(cx);
        let paint =
            reading::prepare(&editor, &GuideSettings::from(&settings), &cache, window, cx).unwrap();
        assert_eq!(paint.quads.len(), 2);
        assert_eq!(paint.quads[1].1, cx.theme().primary.opacity(0.45));
        assert_ne!(paint.quads[0].1, paint.quads[1].1);
        editor.update(cx, |state, cx| {
            state.apply_highlighter_fold_candidates(
                vec![FoldRange::new(0, 4), FoldRange::new(1, 3)],
                cx,
            );
            assert!(state.set_folded(1, true, cx));
        });
        window.draw(cx).clear(cx);
        assert_eq!(
            reading::prepare(&editor, &GuideSettings::from(&settings), &cache, window, cx,)
                .unwrap()
                .quads
                .len(),
            1
        );
        editor.update(cx, |state, cx| {
            assert!(state.set_folded(0, true, cx));
        });
        window.draw(cx).clear(cx);
        assert!(
            reading::prepare(&editor, &GuideSettings::from(&settings), &cache, window, cx,)
                .unwrap()
                .quads
                .is_empty()
        );
        assert_eq!(editor.read(cx).text().to_string(), text);
    });
}
