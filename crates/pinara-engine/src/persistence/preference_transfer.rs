//! Portable appearance and basic editor preferences. The whitelist is shared by export and import.

mod io;
pub use io::{export_file, import_file};

use pinara_core::{AppSettings, tr};
use serde::{Deserialize, Serialize};
use toml::{Table, Value};

pub const MAX_PREFERENCE_BYTES: usize = 64 * 1024;

// Exclude file locations, custom theme metadata, commands and all save/close/startup behavior.
const FIELDS: &[&str] = &[
    "theme",
    "light_scheme",
    "dark_scheme",
    "ui_zoom_percent",
    "animations",
    "ui_font_family",
    "ui_font_size",
    "ui_font_weight",
    "show_status_bar",
    "editor_font_family",
    "editor_font_size",
    "editor_font_weight",
    "editor_font_ligatures",
    "editor_italic_comments",
    "editor_line_height_percent",
    "wheel_zoom",
    "tab_width",
    "insert_spaces",
    "smart_indent",
    "pair_brackets",
    "pair_quotes",
    "pair_cjk",
    "line_numbers",
    "relative_line_numbers",
    "indent_guides",
    "code_folding",
    "word_wrap",
    "render_whitespace",
    "whitespace_mode",
    "render_line_endings",
    "editor_rulers",
    "minimap",
    "bracket_guides",
    "all_bracket_guides",
    "horizontal_bracket_guides",
    "highlight_brackets",
    "sticky_scroll",
    "color_preview",
    "inline_diagnostics",
    "show_dirty_indicator",
    "scroll_beyond_last_line",
    "smooth_scroll",
    "cursor_blinking",
    "editor_cursor_style",
    "cursor_motion",
    "full_tab_names",
];

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TransferDocument {
    version: u32,
    preferences: Table,
}

#[derive(Clone, Debug)]
pub struct PreferenceImport {
    values: Table,
    pub skipped_fields: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PreferenceChange {
    pub field: String,
    pub before: String,
    pub after: String,
}

fn invalid() -> String {
    tr!("settings.transfer.invalid").into()
}

fn is_font(field: &str) -> bool {
    matches!(field, "ui_font_family" | "editor_font_family")
}

fn portable_font(name: &str) -> bool {
    name.len() <= 128
        && !name
            .chars()
            .any(|c| c.is_control() || matches!(c, '/' | '\\' | ':' | '<' | '>'))
}

fn settings_table(settings: &AppSettings) -> Result<Table, String> {
    Table::try_from(settings).map_err(|_| invalid())
}

fn portable_values(settings: &AppSettings) -> Result<Table, String> {
    let mut all = settings_table(settings)?;
    Ok(FIELDS
        .iter()
        .filter_map(|&field| {
            let value = all
                .remove(field)
                .or_else(|| is_font(field).then(|| Value::String(String::new())))?;
            if is_font(field) && !value.as_str().is_some_and(portable_font) {
                return None;
            }
            Some((field.into(), value))
        })
        .collect())
}

/// Serializes only portable fields. A missing font is encoded as an empty family name.
pub fn export_preferences(settings: &AppSettings) -> Result<String, String> {
    let mut validated = settings.clone();
    validated.validate().map_err(|_| invalid())?;
    let document = TransferDocument {
        version: 1,
        preferences: portable_values(&validated)?,
    };
    let source = toml::to_string_pretty(&document).map_err(|_| invalid())?;
    if source.len() > MAX_PREFERENCE_BYTES {
        return Err(tr!("settings.transfer.too_large").into());
    }
    Ok(source)
}

impl PreferenceImport {
    /// Unknown/private fields are counted without displaying their names or values.
    pub fn parse(source: &str) -> Result<Self, String> {
        if source.len() > MAX_PREFERENCE_BYTES {
            return Err(tr!("settings.transfer.too_large").into());
        }
        let document: TransferDocument = toml::from_str(source).map_err(|_| invalid())?;
        if document.version != 1 {
            return Err(tr!("settings.transfer.version").into());
        }
        let mut values = document.preferences;
        let total = values.len();
        values.retain(|field, _| FIELDS.contains(&field));
        if values.is_empty() {
            return Err(tr!("settings.transfer.empty").into());
        }
        for (field, value) in &values {
            if is_font(field) && !value.as_str().is_some_and(portable_font) {
                return Err(invalid());
            }
        }
        let mut validated: AppSettings = values.clone().try_into().map_err(|_| invalid())?;
        validated.validate().map_err(|_| invalid())?;
        let canonical = portable_values(&validated)?;
        for (field, value) in &mut values {
            let normalized = canonical.get(field).ok_or_else(invalid)?;
            // Font aliases/whitespace use the existing normalizer. Reject clamped numbers and rulers.
            if !is_font(field) && value != normalized {
                return Err(invalid());
            }
            *value = normalized.clone();
        }
        Ok(Self {
            skipped_fields: total - values.len(),
            values,
        })
    }

    /// Merges against the latest settings, preserving every field absent from this import.
    pub fn merge(&self, current: &AppSettings) -> Result<AppSettings, String> {
        let mut table = settings_table(current)?;
        table.extend(self.values.clone());
        let mut merged: AppSettings = table.try_into().map_err(|_| invalid())?;
        // Only imported font fields need their portable empty-string representation restored.
        for (field, family) in [
            ("ui_font_family", &mut merged.ui_font_family),
            ("editor_font_family", &mut merged.editor_font_family),
        ] {
            if self.values.contains_key(field) && family.as_deref() == Some("") {
                *family = None;
            }
        }
        Ok(merged)
    }

    pub fn changes(&self, current: &AppSettings) -> Result<Vec<PreferenceChange>, String> {
        let before = portable_values(current)?;
        Ok(self
            .values
            .iter()
            .filter_map(|(field, value)| {
                if before.get(field) == Some(value) {
                    return None;
                }
                Some(PreferenceChange {
                    field: field.clone(),
                    before: before
                        .get(field)
                        .map(ToString::to_string)
                        .unwrap_or_else(|| tr!("settings.transfer.local_value").into()),
                    after: value.to_string(),
                })
            })
            .collect())
    }
}

#[cfg(test)]
#[path = "preference_transfer/tests.rs"]
mod tests;
