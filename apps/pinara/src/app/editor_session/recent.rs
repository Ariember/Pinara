use gpui_kit::base::Disableable as _;
use gpui_kit::base::input::{Enter, Escape, MoveDown, MoveUp};
use gpui_kit::component::{
    ActiveTheme as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AppContext as _, Entity, InteractiveElement as _, IntoElement as _, MouseButton,
    ParentElement as _, Role, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, div, px, rems,
};

use crate::icons::PinaraIcon;
use crate::ui;

use super::*;

pub(super) struct Recent {
    folders: bool,
    selected: usize,
    query: String,
    pub(super) input: Entity<InputState>,
    _input_subscription: Subscription,
    focus: FocusHandle,
    return_focus: Option<FocusHandle>,
    scroll: gpui_kit::ScrollHandle,
}

impl Recent {
    fn composing(&self, cx: &App) -> bool {
        self.input.read(cx).is_composing()
    }
}

fn matches_recent_filter(path: &Path, query: &str) -> bool {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return true;
    }
    let clean = pinara_core::strip_windows_verbatim_prefix(path);
    let full = clean.to_string_lossy().to_lowercase();
    let name = pinara_core::folder_display_name(&clean).to_lowercase();
    trimmed.split_whitespace().all(|term| {
        let lower = term.to_lowercase().replace('\\', "/");
        name.contains(&lower) || full.replace('\\', "/").contains(&lower)
    })
}

impl PinaraWorkbench {
    pub(crate) fn recent_folders_enabled(&self) -> bool {
        self.recent_enabled(true)
    }

    fn recent_enabled(&self, folders: bool) -> bool {
        if folders {
            self.settings_ui.config.remember_recent_folders
        } else {
            self.settings_ui.config.remember_recent_files
        }
    }

    pub(crate) fn recent_folder_paths(&self) -> &[PathBuf] {
        self.recent_paths(true)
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

    fn filtered_recent_paths(&self, folders: bool, query: &str) -> Vec<PathBuf> {
        self.recent_paths(folders)
            .iter()
            .filter(|path| matches_recent_filter(path, query))
            .cloned()
            .collect()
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
        let input = cx.new(|cx| {
            crate::language::input(window, cx, move || {
                if folders {
                    tr!("workbench.editor_session.search_folders_placeholder")
                } else {
                    tr!("workbench.editor_session.search_files_placeholder")
                }
            })
        });
        let subscription =
            cx.subscribe_in(
                &input,
                window,
                |this, input, event, window, cx| match event {
                    InputEvent::Change => {
                        let query = input.read(cx).value().to_string();
                        if let Some(recent) = this.editor_session.recent.as_mut() {
                            recent.query = query;
                            recent.selected = 0;
                            recent.scroll.scroll_to_item(0);
                        }
                        cx.notify();
                    }
                    InputEvent::PressEnter { .. } => {
                        if let Some(index) = this
                            .editor_session
                            .recent
                            .as_ref()
                            .map(|recent| recent.selected)
                        {
                            this.accept_recent(index, window, cx);
                        }
                    }
                    _ => {}
                },
            );
        input.update(cx, |state, cx| state.focus(window, cx));
        self.editor_session.recent = Some(Recent {
            folders,
            selected: 0,
            query: String::new(),
            input: input.clone(),
            _input_subscription: subscription,
            focus,
            return_focus,
            scroll: gpui_kit::ScrollHandle::new(),
        });
        self.editor_session.recent_generation =
            self.editor_session.recent_generation.wrapping_add(1);
        let generation = self.editor_session.recent_generation;
        let weak = cx.entity().downgrade();
        window.defer(cx, move |window, cx| {
            let _ = weak.update(cx, |this, cx| {
                if this.editor_session.recent.is_some()
                    && this.editor_session.recent_generation == generation
                {
                    input.update(cx, |state, cx| state.focus(window, cx));
                }
            });
        });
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

    pub(crate) fn remove_recent_path(
        &mut self,
        folders: bool,
        target: &Path,
        cx: &mut Context<Self>,
    ) {
        if !self.editor_session.loaded {
            return;
        }
        let target_key = FilePathKey::from_path(target);
        let entries = if folders {
            &mut self.editor_session.state.recent_folders
        } else {
            &mut self.editor_session.state.recent_files
        };
        let before = entries.len();
        entries.retain(|entry| FilePathKey::from_path(entry) != target_key);
        if entries.len() == before {
            return;
        }
        self.editor_session.recent_generation =
            self.editor_session.recent_generation.wrapping_add(1);
        if let Some(check) = self.editor_session.recent_check.take() {
            check.abort();
        }
        if let Some((folders_mode, query)) = self
            .editor_session
            .recent
            .as_ref()
            .map(|r| (r.folders, r.query.clone()))
            && folders_mode == folders
        {
            let remaining = self.filtered_recent_paths(folders, &query).len();
            if let Some(recent) = self.editor_session.recent.as_mut() {
                recent.selected = recent.selected.min(remaining.saturating_sub(1));
            }
        }
        self.persist_editor_session(cx);
        cx.notify();
    }

    pub(crate) fn clear_recent(&mut self, folders: bool, cx: &mut Context<Self>) {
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

    pub(crate) fn open_recent_path(
        &mut self,
        path: PathBuf,
        folders: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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
            let Ok(result) = rx.await else {
                return;
            };
            let _ = this.update_in(window, |this, window, cx| {
                if this.editor_session.recent_generation != generation
                    || this.workspace_epoch != epoch
                    || this.editor_session_guard(cx) != guard
                    || !this.recent_enabled(folders)
                {
                    return;
                }
                this.editor_session.recent_check = None;
                match result {
                    Ok(Ok(metadata))
                        if if folders {
                            metadata.is_dir()
                        } else {
                            metadata.is_file()
                        } =>
                    {
                        this.close_recent(window, cx);
                        this.editor_session.startup = None;
                        this.editor_session.restore = None;
                        if folders {
                            this.open_folder(path, window, cx);
                        } else {
                            this.open_path(path, window, cx);
                        }
                    }
                    other => {
                        let missing = matches!(&other, Ok(Ok(_)))
                            || matches!(
                                &other,
                                Ok(Err(error))
                                    if matches!(
                                        error.kind(),
                                        std::io::ErrorKind::NotFound
                                            | std::io::ErrorKind::NotADirectory
                                    )
                            );
                        if missing {
                            let entries = if folders {
                                &mut this.editor_session.state.recent_folders
                            } else {
                                &mut this.editor_session.state.recent_files
                            };
                            let key = FilePathKey::from_path(&path);
                            entries.retain(|entry| FilePathKey::from_path(entry) != key);
                            if let Some((folders_mode, query)) = this
                                .editor_session
                                .recent
                                .as_ref()
                                .map(|r| (r.folders, r.query.clone()))
                                && folders_mode == folders
                            {
                                let remaining = this.filtered_recent_paths(folders, &query).len();
                                if let Some(recent) = this.editor_session.recent.as_mut() {
                                    recent.selected =
                                        recent.selected.min(remaining.saturating_sub(1));
                                }
                            }
                            this.persist_editor_session(cx);
                        }
                        this.report_warning(
                            if missing {
                                tr!("workbench.editor_session.unavailable")
                            } else {
                                tr!("workbench.editor_session.access_failed")
                            }
                            .into(),
                        );
                        cx.notify();
                    }
                }
            });
        })
        .detach();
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
        let filtered = self.filtered_recent_paths(folders, &recent.query);
        let Some(path) = filtered.get(index).cloned() else {
            return;
        };
        self.open_recent_path(path, folders, window, cx);
    }

    fn move_recent_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Some((folders, query)) = self
            .editor_session
            .recent
            .as_ref()
            .map(|r| (r.folders, r.query.clone()))
        else {
            return;
        };
        let count = self.filtered_recent_paths(folders, &query).len();
        if let Some(recent) = self.editor_session.recent.as_mut() {
            if count == 0 {
                recent.selected = 0;
            } else if delta < 0 {
                recent.selected = recent.selected.saturating_sub(delta.unsigned_abs());
            } else {
                recent.selected = (recent.selected + delta as usize).min(count - 1);
            }
            recent.scroll.scroll_to_item(recent.selected);
            cx.notify();
        }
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
        let all_paths = self.recent_paths(folders);
        let paths = self.filtered_recent_paths(folders, &recent.query);
        let accent = cx.theme().accent;
        let muted_fg = cx.theme().muted_foreground;
        let border = cx.theme().border;
        let active_ws_key = self.workspace_root_path().map(FilePathKey::from_path);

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
            } else if !all_paths.is_empty() && !recent.query.trim().is_empty() {
                tr!("workbench.editor_session.no_matching_recent")
            } else {
                tr!("workbench.editor_session.empty")
            };
            entries = entries.child(
                div()
                    .px_4()
                    .py_4()
                    .text_sm()
                    .text_color(muted_fg)
                    .child(message),
            );
        }
        for (index, path) in paths.iter().enumerate() {
            let clean = pinara_core::strip_windows_verbatim_prefix(path);
            let full_label = clean.display().to_string();
            let short_name = if folders {
                pinara_core::folder_display_name(&clean)
            } else {
                clean
                    .file_name()
                    .and_then(|s| s.to_str())
                    .map(str::to_string)
                    .unwrap_or_else(|| full_label.clone())
            };
            let is_current = folders
                && active_ws_key
                    .as_ref()
                    .is_some_and(|ws_key| *ws_key == FilePathKey::from_path(&clean));
            let remove_target = path.clone();
            let icon_el = if folders {
                PinaraIcon::Folder
                    .sized(16.)
                    .text_color(muted_fg)
                    .into_any_element()
            } else {
                ui::file_type_icon(&short_name, cx)
            };

            let mut row = h_flex()
                .id(("recent-path", index))
                .w_full()
                .px_3()
                .py_1p5()
                .gap_2()
                .items_center()
                .text_sm()
                .role(Role::Button)
                .aria_label(full_label.clone())
                .cursor_pointer()
                .hover(|row| row.bg(accent))
                .on_click(
                    cx.listener(move |this, _, window, cx| this.accept_recent(index, window, cx)),
                )
                .child(icon_el)
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_2()
                        .items_center()
                        .child(
                            div()
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .flex_shrink_0()
                                .child(short_name),
                        )
                        .when(is_current, |r| {
                            r.child(
                                div()
                                    .px_1p5()
                                    .py(px(1.))
                                    .rounded(px(4.))
                                    .bg(cx.theme().secondary)
                                    .text_size(rems(11. / 16.))
                                    .text_color(muted_fg)
                                    .flex_shrink_0()
                                    .child(tr!("workbench.editor_session.current_workspace_badge")),
                            )
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .text_color(muted_fg)
                                .child(full_label),
                        ),
                )
                .child(
                    div()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            Button::new(SharedString::from(format!("remove-recent-path-{index}")))
                                .ghost()
                                .with_size(px(ui::ICON_BTN_TINY))
                                .icon(PinaraIcon::Close)
                                .tooltip(tr!("workbench.editor_session.remove_item"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.remove_recent_path(folders, &remove_target, cx);
                                    cx.stop_propagation();
                                })),
                        ),
                );
            if index == recent.selected {
                row = row.bg(accent);
            }
            entries = entries.child(row);
        }

        let count_summary = if recent.query.trim().is_empty() {
            tr!(
                "workbench.editor_session.items_count",
                count = all_paths.len()
            )
        } else {
            tr!(
                "workbench.editor_session.filtered_items_count",
                shown = paths.len(),
                total = all_paths.len()
            )
        };

        let panel = crate::ui::modal_card(v_flex(), cx)
            .id("recent-panel")
            .role(Role::Dialog)
            .aria_label(title)
            .track_focus(&recent.focus)
            .w(px(660.))
            .max_w_full()
            .overflow_hidden()
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .capture_action(cx.listener(|this, _: &Escape, window, cx| {
                if !this
                    .editor_session
                    .recent
                    .as_ref()
                    .is_some_and(|r| r.composing(cx))
                {
                    this.close_recent(window, cx);
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &MoveUp, _, cx| {
                if !this
                    .editor_session
                    .recent
                    .as_ref()
                    .is_some_and(|r| r.composing(cx))
                {
                    this.move_recent_selection(-1, cx);
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &MoveDown, _, cx| {
                if !this
                    .editor_session
                    .recent
                    .as_ref()
                    .is_some_and(|r| r.composing(cx))
                {
                    this.move_recent_selection(1, cx);
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &Enter, window, cx| {
                if !this
                    .editor_session
                    .recent
                    .as_ref()
                    .is_some_and(|r| r.composing(cx))
                {
                    let index = this
                        .editor_session
                        .recent
                        .as_ref()
                        .map_or(0, |recent| recent.selected);
                    this.accept_recent(index, window, cx);
                    cx.stop_propagation();
                }
            }))
            .on_key_down(
                cx.listener(|this, event: &gpui_kit::KeyDownEvent, window, cx| {
                    if this
                        .editor_session
                        .recent
                        .as_ref()
                        .is_some_and(|r| r.composing(cx))
                    {
                        return;
                    }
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
                        "up" => this.move_recent_selection(-1, cx),
                        "down" => this.move_recent_selection(1, cx),
                        _ => return,
                    }
                    cx.stop_propagation();
                }),
            )
            .child(
                h_flex()
                    .px_3()
                    .pt_2p5()
                    .pb_1()
                    .justify_between()
                    .items_center()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                            .child(title),
                    )
                    .child(
                        Button::new("close-recent")
                            .ghost()
                            .xsmall()
                            .label(tr!("workbench.editor_session.close"))
                            .on_click(
                                cx.listener(|this, _, window, cx| this.close_recent(window, cx)),
                            ),
                    ),
            )
            .child(div().px_3().pb_2().child(Input::new(&recent.input).small()))
            .child(entries)
            .child(
                h_flex()
                    .border_t_1()
                    .border_color(border)
                    .px_3()
                    .py_1p5()
                    .justify_between()
                    .items_center()
                    .child(div().text_xs().text_color(muted_fg).child(count_summary))
                    .child(
                        Button::new("clear-recent")
                            .ghost()
                            .xsmall()
                            .disabled(all_paths.is_empty() && !self.editor_session.load_failed)
                            .label(tr!("workbench.editor_session.clear"))
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.clear_recent(folders, cx)),
                            ),
                    ),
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
