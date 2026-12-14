use super::*;

fn path_text(path: &Path, root: Option<&Path>, command: PaneCommand) -> Option<String> {
    path.to_str()?;
    let path = pinara_core::strip_windows_verbatim_prefix(path);
    let selected = match command {
        PaneCommand::CopyFileName => PathBuf::from(path.file_name()?),
        PaneCommand::CopyAbsolutePath if path.is_absolute() => path,
        PaneCommand::CopyRelativePath => {
            let root = root?;
            root.to_str()?;
            pinara_core::relative_path_components(root, &path)?
                .into_iter()
                .collect()
        }
        _ => return None,
    };
    selected.to_str().map(str::to_owned)
}

impl PinaraWorkbench {
    pub(super) fn copy_pane_tab_path(
        &mut self,
        id: DocumentId,
        command: PaneCommand,
        cx: &mut Context<Self>,
    ) {
        let text = self.tabs.get(&id).and_then(|tab| {
            let target = if let Some(git_diff) = &tab.git_diff {
                &git_diff.abs_path
            } else if !tab.meta.is_untitled {
                &tab.meta.path
            } else {
                return None;
            };
            path_text(target, self.workspace_root_path(), command)
        });
        let text = text.and_then(|text| match command {
            PaneCommand::CopyAbsolutePath => super::super::file_preferences::path_with_separator(
                Path::new(&text),
                self.settings_ui.config.copy_path_separator,
            ),
            PaneCommand::CopyRelativePath => super::super::file_preferences::path_with_separator(
                Path::new(&text),
                self.settings_ui.config.copy_relative_path_separator,
            ),
            _ => Some(text),
        });
        if let Some(text) = text {
            self.copy_text_to_clipboard(text, pinara_core::tr!("workbench.panes.path_copied"), cx);
        } else {
            self.report_warning(pinara_core::tr!("workbench.panes.path_unavailable").into());
            cx.notify();
        }
    }
}

#[cfg(test)]
#[path = "tests/paths.rs"]
mod tests;
