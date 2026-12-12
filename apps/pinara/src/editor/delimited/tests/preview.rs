use super::*;
use gpui_kit::{
    EntityInputHandler as _, ParentElement as _, Render, Styled as _, TestAppContext,
    VisualTestContext, div,
};

struct Harness {
    editor: EditorAdapter,
    body: Entity<PreviewBody>,
}

impl Render for Harness {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl gpui_kit::IntoElement {
        div()
            .flex()
            .size_full()
            .child(
                div()
                    .w(gpui_kit::relative(0.5))
                    .h_full()
                    .child(self.editor.render_element(false, cx)),
            )
            .child(
                div()
                    .w(gpui_kit::relative(0.5))
                    .h_full()
                    .child(self.body.clone()),
            )
    }
}

#[test]
fn extension_matching_is_explicit_and_case_insensitive() {
    for path in ["sample.csv", "采样.CSV", "sample.TsV"] {
        assert!(supports(Path::new(path)));
    }
    for path in ["sample.txt", "sample.csv.bak", "sample", ""] {
        assert!(!supports(Path::new(path)));
    }
}

#[test]
fn cells_show_breaks_and_bound_unicode_text_shaping() {
    assert_eq!(view::cell_text("甲\r\n乙\t🚀"), "甲 ↵ 乙 ⇥ 🚀");
    assert_eq!(
        view::cell_text(&"🚀".repeat(65)),
        format!("{}…", "🚀".repeat(64))
    );
}

#[gpui_kit::test]
fn preview_reads_unsaved_buffer_and_navigation_keeps_text_and_undo(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    cx.update(gpui_kit::init);
    let original = "时刻,值\r\n\"甲\r\n乙🚀\",2\r\n尾,3";
    let (view, vcx) = cx.add_window_view(|window, cx| {
        let editor =
            EditorAdapter::new_with_text(original.into(), Some(Path::new("data.csv")), window, cx);
        let state = editor.entity().clone();
        let body = cx.new(|cx| {
            PreviewBody::new(
                state,
                WeakEntity::new_invalid(),
                (DocumentId(1), 0, ','),
                cx,
            )
        });
        Harness { editor, body }
    });
    vcx.run_until_parked();
    vcx.executor().advance_clock(Duration::from_millis(150));
    vcx.run_until_parked();
    let body = view.read_with(vcx, |view, _| view.body.clone());
    VisualTestContext::update(vcx, |window, cx| {
        body.update(cx, |body, cx| {
            let table = body.table.as_ref().expect("background preview parsed");
            assert_eq!(table.rows[1].fields, ["甲\r\n乙🚀", "2"]);
            body.navigate(body.generation, 2, window, cx);
            assert_eq!(body.editor.read(cx).cursor_position(), Position::new(3, 0));
            assert_eq!(body.editor.read(cx).text().to_string(), original);
        });
        view.update(cx, |view, cx| {
            view.editor.replace_selected_text("新".into(), window, cx);
        });
    });
    vcx.run_until_parked();
    vcx.executor().advance_clock(Duration::from_millis(150));
    vcx.run_until_parked();
    VisualTestContext::update(vcx, |window, cx| {
        view.update(cx, |view, cx| {
            assert_eq!(
                view.editor.snapshot_text(cx),
                original.replace("尾", "新尾")
            );
            view.editor.set_manual_readonly(true, cx);
        });
        body.update(cx, |body, cx| {
            assert_eq!(body.table.as_ref().unwrap().rows[2].fields[0], "新尾");
            body.navigate(body.generation, 1, window, cx);
            assert_eq!(body.editor.read(cx).cursor_position(), Position::new(1, 0));
        });
        view.update(cx, |view, cx| view.editor.set_manual_readonly(false, cx));
        window.dispatch_action(Box::new(gpui_kit::component::input::Undo), cx);
    });
    vcx.run_until_parked();
    view.read_with(vcx, |view, cx| {
        assert_eq!(view.editor.snapshot_text(cx), original)
    });
}

#[gpui_kit::test]
fn stale_rows_and_ime_composition_cannot_move_the_source_cursor(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    cx.update(gpui_kit::init);
    let (view, vcx) = cx.add_window_view(|window, cx| {
        let editor = EditorAdapter::new_with_text("a,b\nc,d".into(), None, window, cx);
        let state = editor.entity().clone();
        let body = cx.new(|cx| {
            PreviewBody::new(
                state,
                WeakEntity::new_invalid(),
                (DocumentId(1), 0, ','),
                cx,
            )
        });
        Harness { editor, body }
    });
    vcx.run_until_parked();
    vcx.executor().advance_clock(Duration::from_millis(150));
    vcx.run_until_parked();
    VisualTestContext::update(vcx, |window, cx| {
        view.update(cx, |view, cx| {
            view.body.update(cx, |body, cx| {
                let old = body.generation;
                body.invalidate(cx);
                body.navigate(old, 1, window, cx);
                assert_eq!(body.editor.read(cx).cursor_position(), Position::new(0, 0));
                body.start_parse(cx);
                let cancellation = body.parsing.as_ref().unwrap().cancelled.clone();
                body.invalidate(cx);
                assert!(cancellation.load(Ordering::Relaxed));
                body.table = Some(Arc::new(parser::parse(
                    "a,b\nc,d".chars(),
                    ',',
                    &AtomicBool::new(false),
                    Instant::now() + Duration::from_secs(1),
                )));
                body.editor.update(cx, |editor, cx| {
                    editor.replace_and_mark_text_in_range(None, "拼", None, window, cx);
                });
                assert!(body.editor.read(cx).is_composing());
                let before = body.editor.read(cx).cursor_position();
                body.navigate(body.generation, 1, window, cx);
                assert_eq!(body.editor.read(cx).cursor_position(), before);
            });
        });
    });
    vcx.run_until_parked();
    vcx.executor().advance_clock(Duration::from_millis(150));
    vcx.run_until_parked();
    view.read_with(vcx, |view, cx| {
        assert!(view.body.read(cx).parsing.is_none())
    });
}
