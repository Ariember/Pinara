use super::ALL_LANGUAGES;
use gpui_kit::App;
use gpui_kit::base::input::{
    AutoClosingPair, IndentationRules, language_config::LanguageConfig, set_language_config,
};
use pinara_core::AppSettings;
use regex::Regex;
use std::sync::LazyLock;

#[derive(Clone, Copy, PartialEq)]
struct Pairs {
    brackets: bool,
    quotes: bool,
    chinese: bool,
}
impl gpui_kit::Global for Pairs {}

pub fn apply_pair_preferences(settings: &AppSettings, cx: &mut App) {
    let pairs = Pairs {
        brackets: settings.pair_brackets,
        quotes: settings.pair_quotes,
        chinese: settings.pair_cjk,
    };
    if cx.try_global::<Pairs>() == Some(&pairs) {
        return;
    }
    // Replace the shared rules only when pairing changes. Plain text has no syntax pairs.
    for lang in ALL_LANGUAGES
        .iter()
        .map(|spec| spec.highlighter)
        .filter(|&lang| lang != "text")
    {
        set_language_config(lang, pairs.rules(lang), cx);
    }
    cx.set_global(pairs);
}

impl Pairs {
    fn rules(self, lang: &str) -> LanguageConfig {
        static PYTHON: LazyLock<IndentationRules> = LazyLock::new(|| {
            IndentationRules::new(
                Regex::new(r"[:({\[]\s*$").unwrap(),
                Regex::new(r"^\s*[)}\]]").unwrap(),
            )
        });
        let mut config = LanguageConfig::default();
        if lang == "python" {
            config.indentation_rules = Some(PYTHON.clone());
        }
        if lang == "json" {
            config.brackets.retain(|pair| pair.open != "(");
        }
        let pairs = config.auto_closing_pairs.get_or_insert_default();
        pairs.retain(|pair| match pair.open.as_ref() {
            "\"" => self.quotes,
            "'" => self.quotes && lang != "json",
            "(" => self.brackets && lang != "json",
            _ => self.brackets,
        });
        if self.quotes && matches!(lang, "markdown" | "javascript" | "typescript" | "tsx") {
            pairs.push(AutoClosingPair::new("`", "`"));
        }
        if self.chinese && lang == "markdown" {
            for (left, right) in [
                ("（", "）"),
                ("“", "”"),
                ("‘", "’"),
                ("【", "】"),
                ("《", "》"),
                ("「", "」"),
                ("『", "』"),
            ] {
                pairs.push(AutoClosingPair::new(left, right));
            }
        }
        config
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pairing_preferences_preserve_language_indentation_and_delimiters() {
        let config = Pairs {
            brackets: false,
            quotes: true,
            chinese: true,
        };
        let closes = |lang, open: &str| {
            config
                .rules(lang)
                .auto_closing_pairs
                .unwrap()
                .iter()
                .any(|p| p.open == open)
        };
        assert!(!closes("c", "("));
        assert!(closes("c", "'"));
        assert!(!closes("json", "'"));
        assert!(closes("json", "\""));
        assert!(closes("markdown", "“"));
        assert!(!closes("c", "“"));
        assert!(
            config
                .rules("python")
                .indentation_rules
                .unwrap()
                .increase_indent_pattern
                .unwrap()
                .is_match("if ready:")
        );
        assert!(!config.rules("c").brackets.is_empty());
    }
}
