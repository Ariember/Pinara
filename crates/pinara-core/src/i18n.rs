use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};

include!(concat!(env!("OUT_DIR"), "/catalog.rs"));
pub use pinara_translate as tr;

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub enum LanguagePreference {
    #[default]
    #[serde(rename = "system")]
    System,
    #[serde(rename = "zh-CN")]
    Chinese,
    #[serde(rename = "en")]
    English,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Language {
    Chinese,
    English,
}

impl LanguagePreference {
    pub fn resolve(self, preferred: impl IntoIterator<Item = impl AsRef<str>>) -> Language {
        match self {
            Self::Chinese => Language::Chinese,
            Self::English => Language::English,
            Self::System => preferred
                .into_iter()
                .find_map(|tag| {
                    let primary = tag.as_ref().split(['-', '_', '.']).next()?;
                    if primary.eq_ignore_ascii_case("zh") {
                        Some(Language::Chinese)
                    } else if primary.eq_ignore_ascii_case("en") {
                        Some(Language::English)
                    } else {
                        None
                    }
                })
                .unwrap_or(Language::English),
        }
    }
}

static CHINESE: AtomicBool = AtomicBool::new(true);

pub fn language() -> Language {
    if CHINESE.load(Ordering::Relaxed) {
        Language::Chinese
    } else {
        Language::English
    }
}

pub fn set_language(language: Language) {
    CHINESE.store(language == Language::Chinese, Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_first_supported_display_language_and_respects_override() {
        assert_eq!(
            LanguagePreference::System.resolve(["fr", "zh-Hant-TW", "en"]),
            Language::Chinese
        );
        assert_eq!(
            LanguagePreference::System.resolve(["EN_us", "zh"]),
            Language::English
        );
        assert_eq!(
            LanguagePreference::System.resolve(["de"]),
            Language::English
        );
        assert_eq!(
            LanguagePreference::Chinese.resolve(["en"]),
            Language::Chinese
        );
        assert_eq!(
            LanguagePreference::English.resolve(["zh-CN"]),
            Language::English
        );
    }
}
