use gpui_kit::component::input::InputState;
use gpui_kit::{App, Context, Global, SharedString, Window};
use pinara_core::LanguagePreference;
use pinara_core::i18n::{Language, set_language};

pub(crate) struct DisplayLanguage;
impl Global for DisplayLanguage {}

/// Keep an existing input's translated hint in sync without replacing its text or selection.
pub fn input<S: Into<SharedString>>(
    window: &mut Window,
    cx: &mut Context<InputState>,
    hint: impl Fn() -> S + 'static,
) -> InputState {
    let placeholder = hint();
    cx.observe_global_in::<DisplayLanguage>(window, move |input, window, cx| {
        input.set_placeholder(hint(), window, cx);
    })
    .detach();
    InputState::new(window, cx).placeholder(placeholder)
}

pub fn apply(preference: LanguagePreference, cx: &mut App) -> bool {
    let language = match preference {
        // Workbench tests assert Chinese labels regardless of the runner's display language.
        LanguagePreference::System if cfg!(test) => Language::Chinese,
        LanguagePreference::System => preference.resolve(sys_locale::get_locales()),
        LanguagePreference::Chinese => Language::Chinese,
        LanguagePreference::English => Language::English,
    };
    let tag = match language {
        Language::Chinese => "zh-CN",
        Language::English => "en",
    };
    if pinara_core::i18n::language() == language && &*gpui_kit::component::locale() == tag {
        return false;
    }
    set_language(language);
    gpui_kit::component::set_locale(tag);
    cx.set_global(DisplayLanguage);
    true
}
