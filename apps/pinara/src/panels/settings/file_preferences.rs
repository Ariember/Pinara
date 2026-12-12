use gpui_kit::component::input::{Textarea, TextareaState};
use pinara_core::settings::PathSeparator;

use super::*;

pub(super) fn exclusion_input(
    window: &mut Window,
    cx: &mut Context<PinaraWorkbench>,
) -> (Entity<TextareaState>, Subscription) {
    let input = cx.new(|cx| {
        TextareaState::new(window, cx)
            .rows(3)
            .placeholder(tr!("workbench.file_preferences.exclude_placeholder"))
    });
    let subscription = cx.subscribe_in(&input, window, |wb, _, event, _, cx| {
        if matches!(event, InputEvent::Change) {
            wb.settings_ui.tree_exclude_error = None;
            cx.notify();
        }
    });
    (input, subscription)
}

fn parse_patterns(text: &str) -> Result<Vec<String>, String> {
    if text.len() > 8192 + 128 {
        return Err(tr!("workbench.file_preferences.pattern_limit").into());
    }
    let patterns: Vec<String> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect();
    PinaraWorkbench::validate_tree_exclusions(&patterns)?;
    Ok(patterns)
}

fn bounded_patterns(patterns: &[String]) -> bool {
    patterns.len() <= 64 && patterns.iter().map(String::len).sum::<usize>() <= 8192
}

fn configuration_error(patterns: &[String]) -> Option<String> {
    if bounded_patterns(patterns) {
        PinaraWorkbench::validate_tree_exclusions(patterns).err()
    } else {
        Some(tr!("workbench.file_preferences.oversized_input").into())
    }
}

impl SettingsModalState {
    pub(crate) fn sync_exclusions(
        &mut self,
        window: &mut Window,
        cx: &mut Context<PinaraWorkbench>,
    ) {
        let patterns = &self.config.tree_exclude_patterns;
        let bounded = bounded_patterns(patterns);
        self.tree_exclude_error = configuration_error(patterns);
        let value = if bounded {
            patterns.join("\n")
        } else {
            String::new()
        };
        self.tree_exclude_input.update(cx, |input, cx| {
            input.set_value(value, window, cx);
        });
    }
}

#[inline(never)]
pub(super) fn render_row(
    item: SettingItem,
    wb: &PinaraWorkbench,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let config = &wb.settings_ui.config;
    let (current, default, set): (bool, bool, fn(&mut AppSettings, bool)) = match item {
        SettingItem::TreeIndentGuides => (config.tree_indent_guides, true, |settings, value| {
            settings.tree_indent_guides = value
        }),
        SettingItem::TreeFullNameOnHover => {
            (config.tree_full_name_on_hover, true, |settings, value| {
                settings.tree_full_name_on_hover = value
            })
        }
        SettingItem::ShowFileDetails => (config.show_file_details, false, |settings, value| {
            settings.show_file_details = value
        }),
        SettingItem::CopyPathSeparator | SettingItem::CopyRelativePathSeparator => {
            return render_separator(item, wb, cx);
        }
        SettingItem::TreeExcludePatterns => return render_exclusions(item, wb, cx),
        _ => unreachable!("non-file preference passed to file_preferences::render_row"),
    };
    let reset = (current != default).then(|| {
        render_reset_link("reset-file-toggle", cx, move |wb, window, cx| {
            wb.update_app_settings(|settings| set(settings, default), window, cx);
        })
    });
    let control = Switch::new("file-toggle")
        .checked(current)
        .accessibility_label(item.label())
        .on_click(cx.listener(move |wb, value: &bool, window, cx| {
            wb.update_app_settings(|settings| set(settings, *value), window, cx);
        }));
    render_setting_row(
        format!("row-{item:?}"),
        item.label(),
        Some(description(item)),
        reset,
        control.into_any_element(),
        cx,
    )
}

fn separator_label(separator: PathSeparator) -> &'static str {
    match separator {
        PathSeparator::Native => tr!("workbench.file_preferences.native_separator"),
        PathSeparator::Forward => tr!("workbench.file_preferences.forward_separator"),
        PathSeparator::Backward => tr!("workbench.file_preferences.backward_separator"),
    }
}

fn description(item: SettingItem) -> &'static str {
    match item {
        SettingItem::TreeIndentGuides => tr!("workbench.file_preferences.tree_indent_guides_desc"),
        SettingItem::TreeFullNameOnHover => {
            tr!("workbench.file_preferences.tree_full_name_on_hover_desc")
        }
        SettingItem::ShowFileDetails => tr!("workbench.file_preferences.show_file_details_desc"),
        SettingItem::TreeExcludePatterns => {
            tr!("workbench.file_preferences.tree_exclude_patterns_desc")
        }
        SettingItem::CopyPathSeparator => {
            tr!("workbench.file_preferences.copy_path_separator_desc")
        }
        SettingItem::CopyRelativePathSeparator => {
            tr!("workbench.file_preferences.copy_relative_path_separator_desc")
        }
        _ => unreachable!("non-file setting description"),
    }
}

#[inline(never)]
fn render_separator(
    item: SettingItem,
    wb: &PinaraWorkbench,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let relative = item == SettingItem::CopyRelativePathSeparator;
    let current = if relative {
        wb.settings_ui.config.copy_relative_path_separator
    } else {
        wb.settings_ui.config.copy_path_separator
    };
    let set = move |settings: &mut AppSettings, value| {
        if relative {
            settings.copy_relative_path_separator = value;
        } else {
            settings.copy_path_separator = value;
        }
    };
    let reset = (current != PathSeparator::Native).then(|| {
        render_reset_link("reset-separator", cx, move |wb, window, cx| {
            wb.update_app_settings(|settings| set(settings, PathSeparator::Native), window, cx);
        })
    });
    let view = cx.entity();
    let control = settings_select_trigger("path-separator", separator_label(current))
        .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
            menu = ui::choice_menu(menu);
            for separator in [
                PathSeparator::Native,
                PathSeparator::Forward,
                PathSeparator::Backward,
            ] {
                let view = view.clone();
                menu = menu.item(
                    PopupMenuItem::new(separator_label(separator))
                        .checked(current == separator)
                        .on_click(move |_, window, cx| {
                            view.update(cx, |wb, cx| {
                                wb.update_app_settings(
                                    |settings| set(settings, separator),
                                    window,
                                    cx,
                                );
                            });
                        }),
                );
            }
            menu
        });
    render_setting_row(
        format!("row-{item:?}"),
        item.label(),
        Some(description(item)),
        reset,
        control.into_any_element(),
        cx,
    )
}

#[inline(never)]
fn render_exclusions(
    item: SettingItem,
    wb: &PinaraWorkbench,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let reset = (!wb.settings_ui.config.tree_exclude_patterns.is_empty()).then(|| {
        render_reset_link("reset-exclusions", cx, |wb, window, cx| {
            wb.update_app_settings(
                |settings| settings.tree_exclude_patterns.clear(),
                window,
                cx,
            );
            wb.settings_ui.sync_exclusions(window, cx);
        })
    });
    let control = Button::new("apply-tree-exclusions")
        .small()
        .label(tr!("workbench.file_preferences.apply_exclusions"))
        .on_click(cx.listener(|wb, _, window, cx| {
            match parse_patterns(&wb.settings_ui.tree_exclude_input.read(cx).value()) {
                Ok(patterns) => {
                    wb.update_app_settings(
                        |settings| settings.tree_exclude_patterns = patterns,
                        window,
                        cx,
                    );
                    wb.settings_ui.sync_exclusions(window, cx);
                }
                Err(error) => {
                    wb.settings_ui.tree_exclude_error = Some(error);
                    cx.notify();
                }
            }
        }));
    let error = wb
        .settings_ui
        .tree_exclude_error
        .clone()
        .or_else(|| configuration_error(&wb.settings_ui.config.tree_exclude_patterns));
    v_flex()
        .w_full()
        .child(render_setting_row(
            "row-tree-exclusions",
            item.label(),
            Some(description(item)),
            reset,
            control.into_any_element(),
            cx,
        ))
        .child(
            div().px_3().pb_2().child(
                Textarea::new(&wb.settings_ui.tree_exclude_input)
                    .small()
                    .aria_label(item.label()),
            ),
        )
        .when_some(error, |body, error| {
            body.child(
                div()
                    .px_3()
                    .pb_2()
                    .text_xs()
                    .text_color(cx.theme().danger)
                    .child(tr!(
                        "workbench.file_preferences.exclusion_error",
                        reason = error
                    )),
            )
        })
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{bounded_patterns, configuration_error, parse_patterns};

    #[test]
    fn file_preferences_parse_complete_lines_without_splitting_glob_alternatives() {
        assert_eq!(
            parse_patterns("\r\n **/*.{o,obj} \r\n 缓存/**\n").unwrap(),
            vec!["**/*.{o,obj}", "缓存/**"]
        );
        assert!(parse_patterns(" \r\n").unwrap().is_empty());
        assert!(parse_patterns("*.o\n[").is_err());
        assert!(parse_patterns("/").is_err());
        assert!(parse_patterns(&"a\n".repeat(5000)).is_err());
    }

    #[test]
    fn file_preferences_oversized_configuration_is_not_copied_into_the_editor() {
        let patterns = vec!["a".repeat(512); 17];
        assert!(!bounded_patterns(&patterns));
        assert_eq!(
            configuration_error(&patterns).as_deref(),
            Some(pinara_core::tr!(
                "workbench.file_preferences.oversized_input"
            ))
        );
        let crlf = vec!["a".repeat(128); 64].join("\r\n");
        assert_eq!(parse_patterns(&crlf).unwrap().len(), 64);
    }
}
