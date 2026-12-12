//! Portable local theme data. Import never resolves paths or executes extensions.
mod edit;

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::{PinaraError, tr};

pub const MAX_THEME_BYTES: usize = 1024 * 1024;
pub const MAX_CUSTOM_THEMES: usize = 32;
pub const COLOR_KEYS: &[&str] = &[
    "editor.background",
    "editor.foreground",
    "editor.selectionBackground",
    "editor.lineHighlightBackground",
    "editorLineNumber.foreground",
    "editorLineNumber.activeForeground",
    "editorWhitespace.foreground",
    "editorCursor.foreground",
    "sideBar.background",
    "sideBar.foreground",
    "panel.background",
    "panel.border",
    "statusBar.background",
    "titleBar.activeBackground",
    "tab.activeBackground",
    "tab.activeForeground",
    "tab.inactiveBackground",
    "tab.inactiveForeground",
    "focusBorder",
    "button.background",
    "button.foreground",
    "button.hoverBackground",
    "input.border",
    "list.activeSelectionBackground",
    "list.activeSelectionForeground",
    "list.hoverBackground",
    "textLink.foreground",
];
pub const TOKEN_KEYS: &[&str] = &[
    "comment",
    "keyword",
    "string",
    "constant.numeric",
    "constant",
    "entity.name.function",
    "entity.name.type",
    "variable",
    "support.function",
    "keyword.operator",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CustomThemeAppearance {
    Light,
    Dark,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomTheme {
    pub id: String,
    pub name: String,
    pub appearance: CustomThemeAppearance,
    pub colors: BTreeMap<String, String>,
    #[serde(default)]
    pub tokens: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CustomThemeLibrary {
    pub themes: Vec<CustomTheme>,
    pub light: Option<String>,
    pub dark: Option<String>,
}

fn invalid(message: &'static str) -> PinaraError {
    PinaraError::InvalidState(message.into())
}

/// Returns canonical #rrggbbaa, accepting RGB and RGBA in short or full hexadecimal form.
pub fn normalize_color(value: &str) -> Option<String> {
    let hex = value.strip_prefix('#')?;
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let expanded = match hex.len() {
        3 | 4 => hex.chars().flat_map(|c| [c, c]).collect::<String>(),
        6 | 8 => hex.to_owned(),
        _ => return None,
    };
    Some(format!(
        "#{}{}",
        expanded.to_ascii_lowercase(),
        if expanded.len() == 6 { "ff" } else { "" }
    ))
}

impl CustomTheme {
    pub fn validate(&self) -> Result<(), PinaraError> {
        if self.id.len() > 64
            || self.name.trim().is_empty()
            || self.name.chars().count() > 120
            || self.name.chars().any(char::is_control)
            || self
                .id
                .chars()
                .any(|c| !c.is_ascii_alphanumeric() && c != '-')
        {
            return Err(invalid(tr!("settings.custom_theme.invalid_metadata")));
        }
        if self.colors.is_empty() && self.tokens.is_empty() {
            return Err(invalid(tr!("settings.custom_theme.no_colors")));
        }
        for (map, allowed) in [(&self.colors, COLOR_KEYS), (&self.tokens, TOKEN_KEYS)] {
            for (key, value) in map {
                if !allowed.contains(&key.as_str())
                    || normalize_color(value).as_ref() != Some(value)
                {
                    return Err(invalid(tr!("settings.custom_theme.invalid_color")));
                }
            }
        }
        Ok(())
    }
}

impl CustomThemeLibrary {
    pub fn validate(&self) -> Result<(), PinaraError> {
        if self.themes.len() > MAX_CUSTOM_THEMES {
            return Err(invalid(tr!("settings.custom_theme.library_full")));
        }
        let mut ids = BTreeSet::new();
        for theme in &self.themes {
            theme.validate()?;
            if theme.id.is_empty() || !ids.insert(theme.id.as_str()) {
                return Err(invalid(tr!("settings.custom_theme.invalid_metadata")));
            }
        }
        if [&self.light, &self.dark]
            .into_iter()
            .flatten()
            .any(|id| !ids.contains(id.as_str()))
        {
            return Err(invalid(tr!("settings.custom_theme.missing_theme")));
        }
        Ok(())
    }

    pub fn active(&self, appearance: CustomThemeAppearance) -> Option<&CustomTheme> {
        let id = match appearance {
            CustomThemeAppearance::Light => &self.light,
            CustomThemeAppearance::Dark => &self.dark,
        };
        self.themes
            .iter()
            .find(|theme| Some(&theme.id) == id.as_ref())
    }

    pub fn save_copy(&mut self, mut theme: CustomTheme) -> Result<String, PinaraError> {
        theme.validate()?;
        if self.themes.len() >= MAX_CUSTOM_THEMES {
            return Err(invalid(tr!("settings.custom_theme.library_full")));
        }
        let id = (1..=MAX_CUSTOM_THEMES + 1)
            .map(|n| format!("local-{n}"))
            .find(|id| self.themes.iter().all(|theme| &theme.id != id))
            .expect("bounded theme library");
        theme.id = id.clone();
        self.themes.push(theme);
        Ok(id)
    }

    pub fn apply(
        &mut self,
        id: Option<&str>,
        appearance: CustomThemeAppearance,
    ) -> Result<(), PinaraError> {
        if id.is_some_and(|id| !self.themes.iter().any(|theme| theme.id == id)) {
            return Err(invalid(tr!("settings.custom_theme.missing_theme")));
        }
        *match appearance {
            CustomThemeAppearance::Light => &mut self.light,
            CustomThemeAppearance::Dark => &mut self.dark,
        } = id.map(str::to_owned);
        Ok(())
    }

    pub fn remove(&mut self, id: &str) {
        self.themes.retain(|theme| theme.id != id);
        for active in [&mut self.light, &mut self.dark] {
            if active.as_deref() == Some(id) {
                *active = None;
            }
        }
    }
}

pub fn parse_vscode_theme(source: &str) -> Result<CustomTheme, PinaraError> {
    if source.len() > MAX_THEME_BYTES {
        return Err(invalid(tr!("settings.custom_theme.too_large")));
    }
    let json = strip_jsonc(source.trim_start_matches('\u{feff}'))?;
    let value: serde_json::Value = serde_json::from_str(&json)
        .map_err(|_| invalid(tr!("settings.custom_theme.invalid_json")))?;
    let root = value
        .as_object()
        .ok_or_else(|| invalid(tr!("settings.custom_theme.invalid_json")))?;
    if root.contains_key("include") {
        return Err(invalid(tr!("settings.custom_theme.includes_unsupported")));
    }
    let name = match root.get("name") {
        Some(value) => value
            .as_str()
            .ok_or_else(|| invalid(tr!("settings.custom_theme.invalid_metadata")))?,
        None => tr!("settings.custom_theme.unnamed"),
    }
    .trim()
    .to_owned();
    let mut colors = BTreeMap::new();
    if let Some(value) = root.get("colors") {
        let map = value
            .as_object()
            .ok_or_else(|| invalid(tr!("settings.custom_theme.invalid_color")))?;
        for key in COLOR_KEYS {
            if let Some(value) = map.get(*key) {
                let color = value
                    .as_str()
                    .and_then(normalize_color)
                    .ok_or_else(|| invalid(tr!("settings.custom_theme.invalid_color")))?;
                colors.insert((*key).into(), color);
            }
        }
    }
    let appearance = match root.get("type").and_then(serde_json::Value::as_str) {
        Some("light" | "hcLight") => CustomThemeAppearance::Light,
        Some("dark" | "hc") => CustomThemeAppearance::Dark,
        Some(_) => return Err(invalid(tr!("settings.custom_theme.invalid_metadata"))),
        None if root.contains_key("type") => {
            return Err(invalid(tr!("settings.custom_theme.invalid_metadata")));
        }
        None => {
            let bright = colors
                .get("editor.background")
                .and_then(|c| u32::from_str_radix(&c[1..7], 16).ok())
                .is_some_and(|rgb| {
                    ((rgb >> 16) * 299 + ((rgb >> 8) & 255) * 587 + (rgb & 255) * 114) >= 128_000
                });
            if bright {
                CustomThemeAppearance::Light
            } else {
                CustomThemeAppearance::Dark
            }
        }
    };
    let mut tokens = BTreeMap::new();
    if let Some(value) = root.get("tokenColors") {
        let entries = value
            .as_array()
            .ok_or_else(|| invalid(tr!("settings.custom_theme.invalid_json")))?;
        for entry in entries {
            let Some(scope) = entry.get("scope") else {
                continue;
            };
            let scopes: Vec<&str> = match scope {
                serde_json::Value::String(s) => s.split(',').map(str::trim).collect(),
                serde_json::Value::Array(scopes) => {
                    scopes.iter().filter_map(|s| s.as_str()).collect()
                }
                _ => return Err(invalid(tr!("settings.custom_theme.invalid_json"))),
            };
            for scope in scopes.into_iter().filter(|s| TOKEN_KEYS.contains(s)) {
                if let Some(color) = entry.get("settings").and_then(|s| s.get("foreground")) {
                    let color = color
                        .as_str()
                        .and_then(normalize_color)
                        .ok_or_else(|| invalid(tr!("settings.custom_theme.invalid_color")))?;
                    tokens.insert(scope.to_owned(), color);
                }
            }
        }
    }
    let theme = CustomTheme {
        id: String::new(),
        name,
        appearance,
        colors,
        tokens,
    };
    theme.validate()?;
    Ok(theme)
}

fn strip_jsonc(source: &str) -> Result<String, PinaraError> {
    let mut bytes = source.as_bytes().to_vec();
    let mut i = 0;
    let mut quoted = false;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' if quoted => {
                i += 2;
                continue;
            }
            b'"' => quoted = !quoted,
            b'/' if !quoted && bytes.get(i + 1) == Some(&b'/') => {
                while i < bytes.len() && !matches!(bytes[i], b'\n' | b'\r') {
                    bytes[i] = b' ';
                    i += 1;
                }
                continue;
            }
            b'/' if !quoted && bytes.get(i + 1) == Some(&b'*') => {
                bytes[i] = b' ';
                bytes[i + 1] = b' ';
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    if !matches!(bytes[i], b'\n' | b'\r') {
                        bytes[i] = b' ';
                    }
                    i += 1;
                }
                if i + 1 == bytes.len() || i >= bytes.len() {
                    return Err(invalid(tr!("settings.custom_theme.invalid_json")));
                }
                bytes[i] = b' ';
                bytes[i + 1] = b' ';
                i += 2;
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    i = 0;
    quoted = false;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' if quoted => {
                i += 2;
                continue;
            }
            b'"' => quoted = !quoted,
            b',' if !quoted => {
                let next = bytes[i + 1..].iter().find(|b| !b.is_ascii_whitespace());
                let prev = bytes[..i].iter().rev().find(|b| !b.is_ascii_whitespace());
                if matches!(next, Some(b'}' | b']'))
                    && !matches!(prev, None | Some(b'{' | b'[' | b',' | b':'))
                {
                    bytes[i] = b' ';
                }
            }
            _ => {}
        }
        i += 1;
    }
    String::from_utf8(bytes).map_err(|_| invalid(tr!("settings.custom_theme.invalid_json")))
}

#[cfg(test)]
#[path = "custom_theme/tests.rs"]
mod tests;
