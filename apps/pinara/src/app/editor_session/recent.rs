use gpui_kit::component::{
    ActiveTheme as _,
    button::{Button, ButtonVariants as _},
    h_flex, v_flex,
};
use gpui_kit::{
    InteractiveElement as _, IntoElement as _, MouseButton, ParentElement as _, Role,
    StatefulInteractiveElement as _, Styled as _, div, px,
};

use super::*;

pub(super) struct Recent {
    folders: bool,
    selected: usize,
    focus: FocusHandle,
    return_focus: Option<FocusHandle>,
    scroll: gpui_kit::ScrollHandle,
}

impl PinaraWorkbench {
    fn recent_enabled(&self, folders: bool) -> bool {
        if folders {
            self.settings_ui.config.remember_recent_folders
        } else {
            self.settings_ui.config.remember_recent_files
        }
    }

    fn recent_paths(&self, folders: bool) -> &[PathBuf] {
        if !self.recent_enabled(folders) {
            return &[];
        }
        if folders {
            &self.editor_session.state.recent_folders
        } else {
            &self.editor_session.state.recent_files
        }
    }

    pub(crate) fn open_recent(
        &mut self,
        folders: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cancel_quick_open(cx);
        let return_focus = self
            .editor_session
            .recent
            .take()
            .and_then(|recent| recent.return_focus)
            .or_else(|| window.focused(cx));
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        self.editor_session.recent = Some(Recent {
            folders,
            selected: 0,
            focus,
            return_focus,
            scroll: gpui_kit::ScrollHandle::new(),
        });
        self.editor_session.recent_generation =
            self.editor_session.recent_generation.wrapping_add(1);
        cx.notify();
    }

    fn close_recent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(recent) = self.editor_session.recent.take()
            && let Some(focus) = recent.return_focus
        {
            focus.focus(window, cx);
        }
        self.editor_session.recent_generation =
            self.editor_session.recent_generation.wrapping_add(1);
        if let Some(check) = self.editor_session.recent_check.take() {
            check.abort();
        }
        cx.notify();
    }

    pub(super) fn clear_recent(&mut self, folders: bool, cx: &mut Context<Self>) {
        if !self.editor_session.loaded {
            return;
        }
        if folders {
            self.editor_session.state.recent_folders.clear();
        } else {
            self.editor_session.state.recent_files.clear();
        }
        self.editor_session.load_failed = false;
        self.editor_session.recent_generation =
            self.editor_session.recent_generation.wrapping_add(1);
        if let Some(check) = self.editor_session.recent_check.take() {
            check.abort();
        }
        if let Some(recent) = self.editor_session.recent.as_mut() {
            recent.selected = 0;
        }
        self.persist_editor_session(cx);
        cx.notify();
    }

    pub(super) fn accept_recent(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(recent) = self.editor_session.recent.as_ref() else {
            return;
        };
        let folders = recent.folders;
        let Some(path) = self.recent_paths(folders).get(index).cloned() else {
            return;
        };
        self.editor_session.recent_generation =
            self.editor_session.recent_generation.wrapping_add(1);
        let generation = self.editor_session.recent_generation;
        let epoch = self.workspace_epoch;
        let guard = self.editor_session_guard(cx);
        if let Some(check) = self.editor_session.recent_check.take() {
            check.abort();
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        let target = path.clone();
        self.editor_session.recent_check = Some(self.runtime.handle().spawn(async move {
            let result = tokio::time::timeout(IO_TIMEOUT, tokio::fs::metadata(&target)).await;
            let _ = tx.send(result);
        }));
        cx.spawn_in(window, async move |this, window| {
            let Ok(result) = rx.await else { return; };
            let _ = this.update_in(window, |this, window, cx| {
                if this.editor_session.recent_generation != generation || this.workspace_epoch != epoch
                    || this.editor_session_guard(cx) != guard || !this.recent_enabled(folders) { return; }
                this.editor_session.recent_check = None;
                match result {
                    Ok(Ok(metadata)) if if folders { metadata.is_dir() } else { metadata.is_file() } => {
                        this.close_recent(window, cx);
                        this.editor_session.startup = None;
                        this.editor_session.restore = None;
                        if folders { this.open_folder(path, window, cx); }
                        else { this.open_path(path, window, cx); }
                    }
                    other => {
                        let missing = matches!(&other, Ok(Ok(_))) || matches!(&other, Ok(Err(error))
                            if matches!(error.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory));
                        if missing {
                            let entries = if folders { &mut this.editor_session.state.recent_folders }
                                else { &mut this.editor_session.state.recent_files };
                            let key = FilePathKey::from_path(&path);
                            entries.retain(|entry| FilePathKey::from_path(entry) != key);
                            this.persist_editor_session(cx);
                        }
                        this.report_warning(if missing { tr!("workbench.editor_session.unavailable") }
                            else { tr!("workbench.editor_session.access_failed") }.into());
                        cx.notify();
                    }
                }
            });
        }).detach();
    }

    #[inline(never)]
    pub(crate) fn render_recent(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let recent = self.editor_session.recent.as_ref()?;
        let folders = recent.folders;
        let title = if folders {
            tr!("workbench.editor_session.folders_title")
        } else {
            tr!("workbench.editor_session.files_title")
        };
        let paths = self.recent_paths(folders);
        let background = cx.theme().popover;
        let foreground = cx.theme().popover_foreground;
        let accent = cx.theme().accent;
        let border = cx.theme().border;
        let mut entries = v_flex()
            .id("recent-paths")
            .max_h(px(360.))
            .overflow_y_scroll()
            .track_scroll(&recent.scroll);
        if paths.is_empty() {
            let message = if !self.editor_session.loaded {
                tr!("workbench.editor_session.loading")
            } else if self.editor_session.load_failed {
                tr!("workbench.editor_session.load_failed")
            } else if !self.recent_enabled(folders) {
                tr!("workbench.editor_session.disabled")
            } else {
                tr!("workbench.editor_session.empty")
            };
            entries = entries.child(div().p_3().child(message));
        }
        for (index, path) in paths.iter().enumerate() {
            let label = pinara_core::strip_windows_verbatim_prefix(path)
                .display()
                .to_string();
            let mut row = div()
                .id(("recent-path", index))
                .px_3()
                .py_2()
                .text_sm()
                .role(Role::Button)
                .aria_label(label.clone())
                .child(label)
                .cursor_pointer()
                .hover(|row| row.bg(accent))
                .on_click(
                    cx.listener(move |this, _, window, cx| this.accept_recent(index, window, cx)),
                );
            if index == recent.selected {
                row = row.bg(accent);
            }
            entries = entries.child(row);
        }
        let panel = v_flex()
            .id("recent-panel")
            .role(Role::Dialog)
            .aria_label(title)
            .track_focus(&recent.focus)
            .w(px(640.))
            .max_w_full()
            .rounded(px(8.))
            .bg(background)
            .text_color(foreground)
            .border_1()
            .border_color(border)
            .shadow_lg()
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_key_down(
                cx.listener(|this, event: &gpui_kit::KeyDownEvent, window, cx| {
                    match event.keystroke.key.as_str() {
                        "escape" => this.close_recent(window, cx),
                        "enter" => {
                            let index = this
                                .editor_session
                                .recent
                                .as_ref()
                                .map_or(0, |recent| recent.selected);
                            this.accept_recent(index, window, cx);
                        }
                        "up" | "down" => {
                            let Some(recent) = this.editor_session.recent.as_ref() else {
                                return;
                            };
                            let count = this.recent_paths(recent.folders).len();
                            let recent = this.editor_session.recent.as_mut().unwrap();
                            recent.selected = if event.keystroke.key == "up" {
                                recent.selected.saturating_sub(1)
                            } else {
                                (recent.selected + 1).min(count.saturating_sub(1))
                            };
                            recent.scroll.scroll_to_item(recent.selected);
                            cx.notify();
                        }
                        _ => return,
                    }
                    cx.stop_propagation();
                }),
            )
            .child(
                h_flex().p_3().justify_between().child(title).child(
                    Button::new("close-recent")
                        .ghost()
                        .label(tr!("workbench.editor_session.close"))
                        .on_click(cx.listener(|this, _, window, cx| this.close_recent(window, cx))),
                ),
            )
            .child(entries)
            .child(
                Button::new("clear-recent")
                    .ghost()
                    .label(tr!("workbench.editor_session.clear"))
                    .on_click(cx.listener(move |this, _, _, cx| this.clear_recent(folders, cx))),
            );
        Some(
            div()
                .id("recent-overlay")
                .absolute()
                .inset_0()
                .flex()
                .justify_center()
                .items_start()
                .pt(px(52.))
                .px_4()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, window, cx| {
                        this.close_recent(window, cx);
                        cx.stop_propagation();
                    }),
                )
                .child(panel)
                .into_any_element(),
        )
    }
}
