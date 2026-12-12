use gpui_kit::{ClipboardEntry, ClipboardItem, ClipboardString, ExternalPaths};
use pinara_core::VimClipboard;

use super::*;

fn policy(view: &Entity<Fixture>, vcx: &mut VisualTestContext, policy: VimClipboard) {
    view.update(vcx, |view, _| view.session.clipboard = policy);
}

fn clipboard(vcx: &VisualTestContext) -> Option<String> {
    vcx.read_from_clipboard().and_then(|item| item.text())
}

#[gpui_kit::test]
fn explicit_default_keeps_local_yank_delete_and_paste_private(cx: &mut TestAppContext) {
    let (view, vcx) = fixture(cx, "abc");
    vcx.write_to_clipboard(ClipboardItem::new_string("external".into()));
    keys(&view, vcx, "y l p");
    assert_eq!(text(&view, vcx), "aabc");
    keys(&view, vcx, "x");
    assert_eq!(text(&view, vcx), "abc");
    assert_eq!(clipboard(vcx).as_deref(), Some("external"));
}

#[gpui_kit::test]
fn explicit_registers_roundtrip_linewise_crlf_and_counted_paste(cx: &mut TestAppContext) {
    let (view, vcx) = fixture(cx, "一\r\n二");
    keys(&view, vcx, "shift-' shift-= y y");
    assert_eq!(clipboard(vcx).as_deref(), Some("一\r\n"));
    keys(&view, vcx, "j shift-' shift-8 2 p");
    assert_eq!(text(&view, vcx), "一\r\n二\r\n一\r\n一");
    keys(&view, vcx, "u");
    assert_eq!(text(&view, vcx), "一\r\n二");
    keys(&view, vcx, "shift-' shift-= shift-p");
    assert_eq!(text(&view, vcx), "一\r\n一\r\n二");
}

#[gpui_kit::test]
fn explicit_operator_counts_and_unterminated_line_yank_are_linewise(cx: &mut TestAppContext) {
    let (view, vcx) = fixture(cx, "a\r\nb\r\n末");
    keys(&view, vcx, "2 \" + y y");
    assert_eq!(clipboard(vcx).as_deref(), Some("a\r\nb\r\n"));
    keys(&view, vcx, "shift-g \" * shift-y");
    assert_eq!(clipboard(vcx).as_deref(), Some("末\r\n"));
    keys(&view, vcx, "\" + p");
    assert_eq!(text(&view, vcx), "a\r\nb\r\n末\r\n末");
}

#[gpui_kit::test]
fn oversized_system_paste_keeps_document_and_clipboard(cx: &mut TestAppContext) {
    let (view, vcx) = fixture(cx, "safe");
    let payload = "中".repeat(600);
    vcx.write_to_clipboard(ClipboardItem::new_string(payload.clone()));
    keys(&view, vcx, "\" + 9 9 9 9 p");
    assert_eq!(text(&view, vcx), "safe");
    assert_eq!(clipboard(vcx).as_deref(), Some(payload.as_str()));
    assert!(view.read_with(vcx, |view, _| view.effects.contains(&Effect::CountLimit)));
}

#[gpui_kit::test]
fn yank_policy_only_publishes_yank_and_uses_local_paste(cx: &mut TestAppContext) {
    let (view, vcx) = fixture(cx, "abc\ndef");
    policy(&view, vcx, VimClipboard::Yank);
    keys(&view, vcx, "y l");
    assert_eq!(clipboard(vcx).as_deref(), Some("a"));
    vcx.write_to_clipboard(ClipboardItem::new_string("outside".into()));
    keys(&view, vcx, "x p");
    assert_eq!(text(&view, vcx), "bac\ndef");
    assert_eq!(clipboard(vcx).as_deref(), Some("outside"));
    keys(&view, vcx, "shift-y");
    assert_eq!(clipboard(vcx).as_deref(), Some("bac\n"));
}

#[gpui_kit::test]
fn always_reads_fresh_external_text_and_publishes_delete_variants(cx: &mut TestAppContext) {
    let (view, vcx) = fixture(cx, "abc\ndef");
    policy(&view, vcx, VimClipboard::Always);
    vcx.write_to_clipboard(ClipboardItem::new_string("中😀".into()));
    keys(&view, vcx, "p");
    assert_eq!(text(&view, vcx), "a中😀bc\ndef");
    keys(&view, vcx, "x");
    assert_eq!(clipboard(vcx).as_deref(), Some("😀"));
    keys(&view, vcx, "shift-d");
    assert_eq!(clipboard(vcx).as_deref(), Some("bc"));
    keys(&view, vcx, "j d d");
    assert_eq!(clipboard(vcx).as_deref(), Some("def\n"));
    keys(&view, vcx, "0 c l");
    assert_eq!(clipboard(vcx).as_deref(), Some("a"));
}

#[gpui_kit::test]
fn external_line_text_pastes_before_line_without_changing_crlf(cx: &mut TestAppContext) {
    let (view, vcx) = fixture(cx, "head\r\ntail");
    vcx.write_to_clipboard(ClipboardItem::new_string("中\r\n".into()));
    keys(&view, vcx, "j \" + shift-p");
    assert_eq!(text(&view, vcx), "head\r\n中\r\ntail");
    keys(&view, vcx, "u");
    assert_eq!(text(&view, vcx), "head\r\ntail");
}

#[gpui_kit::test]
fn visual_unicode_yank_delete_and_system_paste_keep_selection_boundaries(cx: &mut TestAppContext) {
    let (view, vcx) = fixture(cx, "a中😀b");
    keys(&view, vcx, "l v l \" + y");
    assert_eq!(clipboard(vcx).as_deref(), Some("中😀"));
    assert_eq!(text(&view, vcx), "a中😀b");
    keys(&view, vcx, "v l \" * d");
    assert_eq!(text(&view, vcx), "ab");
    assert_eq!(clipboard(vcx).as_deref(), Some("中😀"));
    keys(&view, vcx, "u 0 v l");
    vcx.write_to_clipboard(ClipboardItem::new_string("e\u{301}".into()));
    keys(&view, vcx, "\" + p");
    assert_eq!(text(&view, vcx), "e\u{301}😀b");
    keys(&view, vcx, "u");
    assert_eq!(text(&view, vcx), "a中😀b");
}

#[gpui_kit::test]
fn visual_line_yank_and_paste_use_system_line_register(cx: &mut TestAppContext) {
    let (view, vcx) = fixture(cx, "a\r\nb\r\nc");
    policy(&view, vcx, VimClipboard::Always);
    keys(&view, vcx, "shift-v j y");
    assert_eq!(clipboard(vcx).as_deref(), Some("a\r\nb\r\n"));
    keys(&view, vcx, "shift-g p");
    assert_eq!(text(&view, vcx), "a\r\nb\r\nc\r\na\r\nb");
}

#[gpui_kit::test]
fn empty_unavailable_and_nontext_clipboards_never_paste_old_register(cx: &mut TestAppContext) {
    let (view, vcx) = fixture(cx, "abc");
    keys(&view, vcx, "y l \" + p");
    assert_eq!(text(&view, vcx), "abc");
    for item in [
        ClipboardItem::new_string(String::new()),
        ClipboardItem {
            entries: Vec::new(),
        },
        ClipboardItem {
            entries: vec![ClipboardEntry::ExternalPaths(ExternalPaths(
                vec!["file.txt".into()].into(),
            ))],
        },
    ] {
        vcx.write_to_clipboard(item);
        keys(&view, vcx, "\" * p");
        assert_eq!(text(&view, vcx), "abc");
        policy(&view, vcx, VimClipboard::Always);
        keys(&view, vcx, "v l p");
        assert_eq!(text(&view, vcx), "abc");
        assert_eq!(
            view.read_with(vcx, |view, _| view.session.mode),
            Mode::Visual
        );
        keys(&view, vcx, "escape 0");
        policy(&view, vcx, VimClipboard::Explicit);
    }
    keys(&view, vcx, "p");
    assert_eq!(text(&view, vcx), "aabc");
}

#[gpui_kit::test]
fn register_prefix_cancels_on_escape_invalid_key_motion_and_readonly(cx: &mut TestAppContext) {
    let (view, vcx) = fixture(cx, "abc");
    vcx.write_to_clipboard(ClipboardItem::new_string("external".into()));
    for command in ["\" + escape", "\" q", "\" + h", "\" + d z"] {
        keys(&view, vcx, command);
        keys(&view, vcx, "y l");
        assert_eq!(clipboard(vcx).as_deref(), Some("external"));
    }
    view.update(vcx, |view, _| view.readonly = true);
    keys(&view, vcx, "\" + d d \" * p");
    assert_eq!(text(&view, vcx), "abc");
    keys(&view, vcx, "y l");
    assert_eq!(clipboard(vcx).as_deref(), Some("external"));
    keys(&view, vcx, "\" + y l");
    assert_eq!(clipboard(vcx).as_deref(), Some("a"));
}

#[gpui_kit::test]
fn native_readonly_allows_system_yank_but_blocks_visual_replace(cx: &mut TestAppContext) {
    let (view, vcx) = fixture(cx, "abc");
    policy(&view, vcx, VimClipboard::Always);
    view.update(vcx, |view, cx| {
        view.native_readonly = true;
        view.editor
            .update(cx, |state, cx| state.set_readonly(true, cx));
        cx.notify();
    });
    keys(&view, vcx, "v l y");
    assert_eq!(clipboard(vcx).as_deref(), Some("ab"));
    vcx.write_to_clipboard(ClipboardItem::new_string("outside".into()));
    keys(&view, vcx, "v l d p shift-p x c");
    assert_eq!(text(&view, vcx), "abc");
    assert_eq!(clipboard(vcx).as_deref(), Some("outside"));
}

#[gpui_kit::test]
fn no_op_delete_does_not_publish_old_register(cx: &mut TestAppContext) {
    let (view, vcx) = fixture(cx, "abc");
    keys(&view, vcx, "y l");
    policy(&view, vcx, VimClipboard::Always);
    vcx.write_to_clipboard(ClipboardItem::new_string("outside".into()));
    keys(&view, vcx, "d h");
    assert_eq!(text(&view, vcx), "abc");
    assert_eq!(clipboard(vcx).as_deref(), Some("outside"));
}

#[gpui_kit::test]
fn composition_cancels_pending_system_register_without_clipboard_access(cx: &mut TestAppContext) {
    let (view, vcx) = fixture(cx, "abc");
    vcx.write_to_clipboard(ClipboardItem::new_string("outside".into()));
    keys(&view, vcx, "\" +");
    vcx.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.editor.update(cx, |state, cx| {
                state.replace_and_mark_text_in_range(None, "zhong", None, window, cx);
            });
            let event = gpui_kit::KeystrokeEvent {
                keystroke: gpui_kit::Keystroke::parse("p").unwrap(),
                input_preference: gpui_kit::InputPreference::KeyBindings,
                action: None,
                context_stack: Vec::new(),
            };
            assert!(
                view.session
                    .intercept(&event, &view.editor, false, window, cx)
                    .is_none()
            );
            assert!(view.editor.read(cx).is_composing());
            view.editor.update(cx, |state, cx| {
                state.replace_text_in_range(None, "中", window, cx)
            });
        })
    });
    keys(&view, vcx, "escape y y");
    assert_eq!(text(&view, vcx), "中abc");
    assert_eq!(clipboard(vcx).as_deref(), Some("outside"));
}

#[gpui_kit::test]
fn clipboard_metadata_preserves_characterwise_newlines_and_rejects_invalid_line_shape(
    cx: &mut TestAppContext,
) {
    let (view, vcx) = fixture(cx, "a\nb");
    keys(&view, vcx, "v l \" + y");
    // Cross-line character selections retain their type even when ending in a separator.
    vcx.update(|_, cx| {
        super::super::clipboard::write(
            &super::super::state::Register {
                text: "中\n".into(),
                linewise: false,
            },
            cx,
        )
    });
    keys(&view, vcx, "\" + p");
    assert_eq!(text(&view, vcx), "a中\n\nb");
    vcx.write_to_clipboard(ClipboardItem::new_string_with_metadata(
        "x".into(),
        "pinara.vim.linewise".into(),
    ));
    keys(&view, vcx, "shift-g \" + p");
    assert_eq!(text(&view, vcx), "a中\n\nbx");
    vcx.write_to_clipboard(ClipboardItem {
        entries: vec![
            ClipboardEntry::String(ClipboardString::new("中".into())),
            ClipboardEntry::String(ClipboardString::new("😀".into())),
        ],
    });
    keys(&view, vcx, "\" + p");
    assert!(text(&view, vcx).ends_with("bx中😀"));
}
