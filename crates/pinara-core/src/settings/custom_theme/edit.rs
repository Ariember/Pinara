use super::*;

impl CustomTheme {
    pub fn with_basic_colors(
        &self,
        name: &str,
        background: &str,
        foreground: &str,
        accent: &str,
        comment: &str,
    ) -> Result<Self, PinaraError> {
        let mut edited = self.clone();
        edited.name = name.trim().to_owned();
        for (key, value) in [
            ("editor.background", background),
            ("editor.foreground", foreground),
            ("button.background", accent),
        ] {
            let color = normalize_color(value)
                .ok_or_else(|| invalid(tr!("settings.custom_theme.invalid_color")))?;
            edited.colors.insert(key.into(), color);
        }
        let comment = normalize_color(comment)
            .ok_or_else(|| invalid(tr!("settings.custom_theme.invalid_color")))?;
        edited.tokens.insert("comment".into(), comment);
        edited.validate()?;
        Ok(edited)
    }
}

impl CustomThemeLibrary {
    pub fn replace(
        &mut self,
        original: &CustomTheme,
        replacement: CustomTheme,
    ) -> Result<(), PinaraError> {
        replacement.validate()?;
        if replacement.id != original.id {
            return Err(invalid(tr!("settings.custom_theme.invalid_metadata")));
        }
        let stored = self
            .themes
            .iter_mut()
            .find(|theme| *theme == original)
            .ok_or_else(|| invalid(tr!("settings.custom_theme.edit_stale")))?;
        *stored = replacement;
        Ok(())
    }
}
