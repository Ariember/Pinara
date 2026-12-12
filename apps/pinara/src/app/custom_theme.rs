use std::path::Path;
use std::time::Duration;

use gpui_kit::{Context, PathPromptOptions, Task, Window};
use pinara_core::settings::custom_theme::{
    CustomTheme, CustomThemeAppearance, CustomThemeLibrary, MAX_THEME_BYTES, parse_vscode_theme,
};
use pinara_core::tr;
use pinara_engine::process::CancelToken;
use tokio::io::AsyncReadExt as _;

use super::PinaraWorkbench;

mod editor;
pub(crate) use editor::CustomThemeEditor;

struct ImportWorker {
    cancel: CancelToken,
    _task: Task<()>,
}

impl Drop for ImportWorker {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

#[derive(Default)]
pub(crate) struct CustomThemeUiState {
    pub(crate) preview: Option<CustomTheme>,
    pub(crate) editor: Option<CustomThemeEditor>,
    pub(crate) notice: Option<String>,
    generation: u64,
    worker: Option<ImportWorker>,
}

impl CustomThemeUiState {
    pub(crate) fn busy(&self) -> bool {
        self.worker.is_some()
    }

    pub(crate) fn cancel(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.worker = None;
        self.preview = None;
        self.editor = None;
        self.notice = None;
    }

    fn accepts(&self, generation: u64) -> bool {
        self.generation == generation && self.busy()
    }
}

impl PinaraWorkbench {
    pub(crate) fn browse_custom_theme(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.custom_theme_ui.cancel();
        let generation = self.custom_theme_ui.generation;
        let prompt = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(tr!("settings.custom_theme.import").into()),
        });
        let cancel = CancelToken::new();
        let worker_cancel = cancel.clone();
        let runtime = self.runtime.handle().clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let selected = match prompt.await {
                Ok(Ok(Some(paths))) => paths.into_iter().next(),
                Ok(Ok(None)) => None,
                _ => {
                    let _ = this.update(cx, |wb, cx| wb.finish_custom_theme_import(generation, Err(tr!("settings.custom_theme.read_failed").into()), cx));
                    return;
                }
            };
            let Some(path) = selected else {
                let _ = this.update(cx, |wb, cx| {
                    if wb.custom_theme_ui.accepts(generation) { wb.custom_theme_ui.cancel(); cx.notify(); }
                });
                return;
            };
            let job = runtime.spawn(async move {
                tokio::select! {
                    _ = worker_cancel.cancelled() => None,
                    result = tokio::time::timeout(Duration::from_secs(5), read_theme_file(&path)) => Some(match result {
                        Ok(result) => result,
                        Err(_) => Err(tr!("settings.custom_theme.timeout").into()),
                    }),
                }
            });
            let result = match job.await {
                Ok(Some(result)) => result,
                Ok(None) => return,
                Err(_) => Err(tr!("settings.custom_theme.read_failed").into()),
            };
            let _ = this.update(cx, |wb, cx| wb.finish_custom_theme_import(generation, result, cx));
        });
        self.custom_theme_ui.worker = Some(ImportWorker {
            cancel,
            _task: task,
        });
        cx.notify();
    }

    fn finish_custom_theme_import(
        &mut self,
        generation: u64,
        result: Result<CustomTheme, String>,
        cx: &mut Context<Self>,
    ) {
        if !self.custom_theme_ui.accepts(generation) {
            return;
        }
        self.custom_theme_ui.worker = None;
        match result {
            Ok(theme) => {
                self.custom_theme_ui.preview = Some(theme);
                self.custom_theme_ui.notice = None;
            }
            Err(error) => {
                self.notices.error(error.clone());
                self.custom_theme_ui.notice = Some(error);
            }
        }
        cx.notify();
    }

    pub(crate) fn select_custom_theme(&mut self, id: &str, cx: &mut Context<Self>) {
        self.custom_theme_ui.cancel();
        self.custom_theme_ui.preview = self
            .settings_ui
            .config
            .custom_themes
            .themes
            .iter()
            .find(|theme| theme.id == id)
            .cloned();
        cx.notify();
    }

    pub(crate) fn save_custom_theme(
        &mut self,
        appearance: Option<CustomThemeAppearance>,
        copy: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.custom_theme_ui.busy() || !self.ensure_app_settings_writable(cx) {
            return;
        }
        let Some(preview) = self.custom_theme_ui.preview.clone() else {
            return;
        };
        if let Some(editor) = &self.custom_theme_ui.editor
            && editor.theme(cx).ok().as_ref() != Some(&preview)
        {
            self.custom_theme_ui.preview = None;
            self.custom_theme_ui.notice =
                Some(tr!("settings.custom_theme.preview_required").into());
            self.notices
                .warning(tr!("settings.custom_theme.preview_required").into());
            cx.notify();
            return;
        }
        let mut library = self.settings_ui.config.custom_themes.clone();
        let original = self
            .custom_theme_ui
            .editor
            .as_ref()
            .map(|editor| &editor.original)
            .filter(|theme| !theme.id.is_empty());
        match editor::save_edited_selection(&mut library, preview, original, appearance, copy) {
            Ok(id) => {
                if self.custom_theme_ui.editor.is_some() {
                    self.settings_ui
                        .search_input
                        .update(cx, |input, cx| input.focus(window, cx));
                }
                self.custom_theme_ui.cancel();
                self.custom_theme_ui.preview =
                    library.themes.iter().find(|theme| theme.id == id).cloned();
                self.custom_theme_ui.notice = None;
                self.update_app_settings(|settings| settings.custom_themes = library, window, cx);
            }
            Err(error) => {
                self.notices.error(error.clone());
                self.custom_theme_ui.notice = Some(error);
                cx.notify();
            }
        }
    }

    pub(crate) fn remove_custom_theme(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.custom_theme_ui.cancel();
        self.update_app_settings(|settings| settings.custom_themes.remove(id), window, cx);
    }

    pub(crate) fn restore_custom_theme(
        &mut self,
        appearance: CustomThemeAppearance,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.update_app_settings(
            |settings| {
                // Clearing a selection is always valid and keeps the imported library.
                let _ = settings.custom_themes.apply(None, appearance);
            },
            window,
            cx,
        );
    }
}

fn save_selection(
    library: &mut CustomThemeLibrary,
    preview: CustomTheme,
    appearance: Option<CustomThemeAppearance>,
    copy: bool,
) -> Result<String, String> {
    let id = if !copy && library.themes.iter().any(|theme| theme == &preview) {
        preview.id
    } else {
        library.save_copy(preview).map_err(|e| e.to_string())?
    };
    if let Some(appearance) = appearance {
        library
            .apply(Some(&id), appearance)
            .map_err(|e| e.to_string())?;
    }
    Ok(id)
}

async fn read_theme_file(path: &Path) -> Result<CustomTheme, String> {
    let failed = || tr!("settings.custom_theme.read_failed").to_owned();
    if !path.is_absolute()
        || !path
            .extension()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.eq_ignore_ascii_case("json") || s.eq_ignore_ascii_case("jsonc"))
    {
        return Err(failed());
    }
    #[cfg(windows)]
    if !matches!(path.components().next(), Some(std::path::Component::Prefix(prefix)) if matches!(prefix.kind(), std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_)))
    {
        return Err(failed());
    }
    let metadata = tokio::fs::symlink_metadata(path)
        .await
        .map_err(|_| failed())?;
    if !metadata.is_file() {
        return Err(failed());
    }
    if metadata.len() > MAX_THEME_BYTES as u64 {
        return Err(tr!("settings.custom_theme.too_large").into());
    }
    let file = tokio::fs::File::open(path).await.map_err(|_| failed())?;
    let mut bytes = Vec::new();
    file.take(MAX_THEME_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| failed())?;
    if bytes.len() > MAX_THEME_BYTES {
        return Err(tr!("settings.custom_theme.too_large").into());
    }
    let source = String::from_utf8(bytes).map_err(|_| failed())?;
    parse_vscode_theme(&source).map_err(|error| error.to_string())
}

#[cfg(test)]
#[path = "custom_theme/tests.rs"]
mod tests;
