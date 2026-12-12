mod clipboard;
mod workbench;

use gpui_kit::base::input::EditorState;
use gpui_kit::component::input::Editor;
use gpui_kit::{
    AppContext as _, Context, Entity, EntityInputHandler as _, IntoElement, ParentElement as _,
    Render, Styled as _, Subscription, TestAppContext, VisualTestContext, Window, div,
};

use super::{
    motions,
    state::{Effect, Mode, Session},
};

struct Fixture {
    editor: Entity<EditorState>,
    other: Entity<EditorState>,
    session: Session,
    readonly: bool,
    native_readonly: bool,
    effects: Vec<Effect>,
    subscription: Option<Subscription>,
}

impl Render for Fixture {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                Editor::new(&self.editor)
                    .readonly(self.native_readonly)
                    .h_full(),
            )
            .child(Editor::new(&self.other).h_10())
    }
}

fn fixture<'a>(
    cx: &'a mut TestAppContext,
    source: &str,
) -> (Entity<Fixture>, &'a mut VisualTestContext) {
    cx.background_executor.allow_parking();
    cx.update(gpui_kit::init);
    let (view, vcx) = cx.add_window_view(|window, cx| {
        let editor = cx.new(|cx| {
            let mut state = EditorState::new(window, cx);
            state.set_value(source.to_string(), window, cx);
            state
        });
        let other = cx.new(|cx| EditorState::new(window, cx));
        let weak = cx.entity().downgrade();
        let subscription = cx.intercept_keystrokes(move |event, window, cx| {
            weak.update(cx, |this: &mut Fixture, cx| {
                if let Some(effect) =
                    this.session
                        .intercept(event, &this.editor, this.readonly, window, cx)
                {
                    if let Effect::Edit(command) = effect
                        && let Some(action) = command.native_action()
                    {
                        motions::native(&this.editor, action.as_ref(), window, cx);
                        this.session.finish_native_edit(&this.editor, window, cx);
                    }
                    this.effects.push(effect);
                    cx.stop_propagation();
                }
            })
            .unwrap();
        });
        Fixture {
            editor,
            other,
            session: Session::default(),
            readonly: false,
            native_readonly: false,
            effects: Vec::new(),
            subscription: Some(subscription),
        }
    });
    vcx.run_until_parked();
    VisualTestContext::update(vcx, |window, cx| {
        view.update(cx, |view, cx| {
            view.editor.update(cx, |state, cx| state.focus(window, cx))
        });
        window.draw(cx).clear(cx);
    });
    (view, vcx)
}

fn text(view: &Entity<Fixture>, cx: &VisualTestContext) -> String {
    view.read_with(cx, |view, cx| view.editor.read(cx).text().to_string())
}

fn cursor(view: &Entity<Fixture>, cx: &VisualTestContext) -> usize {
    view.read_with(cx, |view, cx| view.editor.read(cx).cursor())
}

fn keys(view: &Entity<Fixture>, vcx: &mut VisualTestContext, keys: &str) {
    vcx.simulate_keystrokes(keys);
    vcx.run_until_parked();
    view.read_with(vcx, |view, cx| {
        let source = view.editor.read(cx).text().to_string();
        for (range, _) in view.editor.read(cx).selections() {
            assert!(range.start <= range.end && range.end <= source.len());
            assert!(source.is_char_boundary(range.start) && source.is_char_boundary(range.end));
        }
    });
}

#[gpui_kit::test]
fn insert_append_and_escape_keep_native_input(cx: &mut TestAppContext) {
    let (view, vcx) = fixture(cx, "abc\n  def");
    keys(&view, vcx, "i z escape");
    assert_eq!(text(&view, vcx), "zabc\n  def");
    assert_eq!(cursor(&view, vcx), 0);
    keys(&view, vcx, "a x escape shift-a y escape j shift-i q escape");
    assert_eq!(text(&view, vcx), "zxabcy\n  qdef");
    assert_eq!(
        view.read_with(vcx, |view, _| view.session.mode),
        Mode::Normal
    );
}

#[gpui_kit::test]
fn grapheme_delete_undo_redo_are_native_and_atomic(cx: &mut TestAppContext) {
    let (view, vcx) = fixture(cx, "👩‍💻e\u{301}中文");
    keys(&view, vcx, "x");
    assert_eq!(text(&view, vcx), "e\u{301}中文");
    keys(&view, vcx, "u");
    assert_eq!(text(&view, vcx), "👩‍💻e\u{301}中文");
    keys(&view, vcx, "ctrl-r");
    assert_eq!(text(&view, vcx), "e\u{301}中文");
    keys(&view, vcx, "x");
    assert_eq!(text(&view, vcx), "中文");
}

#[gpui_kit::test]
fn operator_counts_multiply_and_escape_cancels(cx: &mut TestAppContext) {
    let (view, vcx) = fixture(cx, "a b c d e f g");
    keys(&view, vcx, "2 d 3 w");
    assert_eq!(text(&view, vcx), "g");
    keys(&view, vcx, "u 2 d escape w");
    assert_eq!(text(&view, vcx), "a b c d e f g");
    assert_eq!(cursor(&view, vcx), 2);
}

#[gpui_kit::test]
fn line_yank_paste_and_delete_preserve_crlf(cx: &mut TestAppContext) {
    let (view, vcx) = fixture(cx, "一\r\n二\r\n三");
    keys(&view, vcx, "y y p");
    assert_eq!(text(&view, vcx), "一\r\n一\r\n二\r\n三");
    keys(&view, vcx, "2 d d");
    assert_eq!(text(&view, vcx), "一\r\n三");
    keys(&view, vcx, "shift-g d d");
    assert_eq!(text(&view, vcx), "一");
    keys(&view, vcx, "p");
    assert_eq!(text(&view, vcx), "一\r\n三");
}

#[gpui_kit::test]
fn deleting_final_terminated_line_keeps_previous_newline(cx: &mut TestAppContext) {
    let (view, vcx) = fixture(cx, "a\nb\n");
    keys(&view, vcx, "j d d");
    assert_eq!(text(&view, vcx), "a\n");
}

#[gpui_kit::test]
fn character_and_line_visual_selection_are_inclusive(cx: &mut TestAppContext) {
    let (view, vcx) = fixture(cx, "a中😀b\nsecond\nlast");
    keys(&view, vcx, "l v l");
    assert_eq!(
        view.read_with(vcx, |view, cx| view
            .editor
            .read(cx)
            .selected_value()
            .to_string()),
        "中😀"
    );
    keys(&view, vcx, "d");
    assert_eq!(text(&view, vcx), "ab\nsecond\nlast");
    keys(&view, vcx, "shift-v j y shift-g p");
    assert_eq!(text(&view, vcx), "ab\nsecond\nlast\nab\nsecond");
}

#[gpui_kit::test]
fn backward_visual_selection_and_paste_replace_only_selection(cx: &mut TestAppContext) {
    let (view, vcx) = fixture(cx, "abcd");
    keys(&view, vcx, "y l 3 l v h p");
    assert_eq!(text(&view, vcx), "aba");
}

#[gpui_kit::test]
fn line_document_and_word_motions_obey_counts(cx: &mut TestAppContext) {
    let (view, vcx) = fixture(cx, "one two\n  三四\nlast");
    keys(&view, vcx, "w");
    assert_eq!(cursor(&view, vcx), 4);
    keys(&view, vcx, "e");
    assert_eq!(cursor(&view, vcx), 6);
    keys(&view, vcx, "b");
    assert_eq!(cursor(&view, vcx), 4);
    keys(&view, vcx, "2 shift-g");
    assert_eq!(cursor(&view, vcx), 10);
    keys(&view, vcx, "0");
    assert_eq!(cursor(&view, vcx), 8);
    keys(&view, vcx, "shift-6");
    assert_eq!(cursor(&view, vcx), 10);
    keys(&view, vcx, "shift-4");
    assert_eq!(cursor(&view, vcx), 13);
    keys(&view, vcx, "g g");
    assert_eq!(cursor(&view, vcx), 0);
    keys(&view, vcx, "shift-g");
    assert_eq!(cursor(&view, vcx), 17);
}

#[gpui_kit::test]
fn change_word_enters_insert_without_consuming_following_space(cx: &mut TestAppContext) {
    let (view, vcx) = fixture(cx, "hello world");
    keys(&view, vcx, "c w z escape");
    assert_eq!(text(&view, vcx), "z world");
}

#[gpui_kit::test]
fn readonly_rejects_all_editing_paths_but_allows_navigation_and_yank(cx: &mut TestAppContext) {
    let (view, vcx) = fixture(cx, "one\ntwo");
    for native in [false, true] {
        VisualTestContext::update(vcx, |_, cx| {
            view.update(cx, |view, cx| {
                view.readonly = !native;
                view.native_readonly = native;
                view.editor
                    .update(cx, |state, cx| state.set_readonly(native, cx));
                cx.notify();
            })
        });
        keys(
            &view,
            vcx,
            "i a shift-i shift-a o shift-o x d d c w p shift-p u ctrl-r shift-d shift-c",
        );
        assert_eq!(text(&view, vcx), "one\ntwo");
        assert_eq!(
            view.read_with(vcx, |view, _| view.session.mode),
            Mode::Normal
        );
    }
    keys(&view, vcx, "j y y");
    assert_eq!(cursor(&view, vcx), 4);
    assert!(view.read_with(vcx, |view, _| view.effects.contains(&Effect::ReadOnly)));
}

#[gpui_kit::test]
fn other_inputs_and_shortcuts_pass_through_and_cancel_pending_operator(cx: &mut TestAppContext) {
    let (view, vcx) = fixture(cx, "one two");
    keys(&view, vcx, "d");
    VisualTestContext::update(vcx, |window, cx| {
        view.update(cx, |view, cx| {
            view.other.update(cx, |state, cx| state.focus(window, cx));
        });
        window.draw(cx).clear(cx);
    });
    keys(&view, vcx, "i x");
    assert_eq!(
        view.read_with(vcx, |view, cx| view.other.read(cx).text().to_string()),
        "ix"
    );
    assert_eq!(text(&view, vcx), "one two");
    VisualTestContext::update(vcx, |window, cx| {
        view.update(cx, |view, cx| {
            view.editor.update(cx, |state, cx| state.focus(window, cx));
        });
        window.draw(cx).clear(cx);
    });
    keys(&view, vcx, "w");
    assert_eq!(text(&view, vcx), "one two");
    assert_eq!(cursor(&view, vcx), 4);
    keys(&view, vcx, "d ctrl-a");
    assert_eq!(
        view.read_with(vcx, |view, cx| view
            .editor
            .read(cx)
            .selected_value()
            .to_string()),
        "one two"
    );
}

#[gpui_kit::test]
fn ime_composition_is_not_interpreted_as_vim_commands(cx: &mut TestAppContext) {
    let (view, vcx) = fixture(cx, "abc");
    keys(&view, vcx, "i");
    VisualTestContext::update(vcx, |window, cx| {
        view.update(cx, |view, cx| {
            view.editor.update(cx, |state, cx| {
                state.replace_and_mark_text_in_range(None, "zhong", None, window, cx)
            });
            let before = view.effects.len();
            let event = gpui_kit::KeystrokeEvent {
                keystroke: gpui_kit::Keystroke::parse("escape").unwrap(),
                input_preference: gpui_kit::InputPreference::KeyBindings,
                action: None,
                context_stack: Vec::new(),
            };
            assert!(
                view.session
                    .intercept(&event, &view.editor, false, window, cx)
                    .is_none()
            );
            assert_eq!(view.effects.len(), before);
            assert!(view.editor.read(cx).is_composing());
            view.editor.update(cx, |state, cx| {
                state.replace_text_in_range(None, "中", window, cx)
            });
        })
    });
    keys(&view, vcx, "escape");
    assert_eq!(text(&view, vcx), "中abc");
}

#[gpui_kit::test]
fn save_close_search_delegate_and_unknown_commands_do_not_edit(cx: &mut TestAppContext) {
    let (view, vcx) = fixture(cx, "safe");
    keys(
        &view,
        vcx,
        "shift-; w enter shift-; q enter / n shift-n shift-; q ! enter r z",
    );
    assert_eq!(text(&view, vcx), "safe");
    view.read_with(vcx, |view, _| {
        for effect in [
            Effect::Save,
            Effect::Close,
            Effect::Find,
            Effect::NextMatch,
            Effect::PreviousMatch,
            Effect::Unsupported,
        ] {
            assert!(view.effects.contains(&effect), "{effect:?}");
        }
    });
}

#[gpui_kit::test]
fn disabled_subscription_leaves_ordinary_editor_behavior(cx: &mut TestAppContext) {
    let (view, vcx) = fixture(cx, "abc");
    view.update(vcx, |view, _| view.subscription = None);
    keys(&view, vcx, "h j k l");
    assert_eq!(text(&view, vcx), "hjklabc");
}

#[gpui_kit::test]
fn oversized_counts_are_rejected_without_overflow_or_edits(cx: &mut TestAppContext) {
    let (view, vcx) = fixture(cx, "abc");
    keys(&view, vcx, "9 9 9 9 9 x");
    assert!(view.read_with(vcx, |view, _| view.effects.contains(&Effect::CountLimit)));
    assert_eq!(text(&view, vcx), "abc");
    keys(&view, vcx, "escape 2 x");
    assert_eq!(text(&view, vcx), "c");
}

#[gpui_kit::test]
fn empty_document_and_boundary_operations_are_safe(cx: &mut TestAppContext) {
    let (view, vcx) = fixture(cx, "");
    keys(&view, vcx, "h l j k w b e shift-4 g g shift-g x d d u");
    assert_eq!(text(&view, vcx), "");
    assert_eq!(cursor(&view, vcx), 0);
}

#[gpui_kit::test]
fn unsupported_visual_commands_never_fall_back_to_normal_mode_edits(cx: &mut TestAppContext) {
    let (view, vcx) = fixture(cx, "alpha beta");
    keys(
        &view,
        vcx,
        "v l i a shift-i shift-a o shift-o shift-d shift-c shift-y u",
    );
    assert_eq!(text(&view, vcx), "alpha beta");
    assert_eq!(
        view.read_with(vcx, |view, _| view.session.mode),
        Mode::Visual
    );
    keys(&view, vcx, "escape");
    assert_eq!(text(&view, vcx), "alpha beta");
}
