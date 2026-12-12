//! Integrated terminal sessions, pane groups and workbench commands.

mod chrome;
mod surface;
#[cfg(test)]
mod tests;
pub(crate) mod typography;

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::{
    App, AppContext as _, ClipboardItem, Context, Entity, FocusHandle, ScrollHandle, Subscription,
    Task, Window,
};
use pinara_core::{
    ColumnUnit, DEFAULT_TERMINAL_SCROLLBACK_LINES, ShellChoice, TerminalLinkTarget, TerminalScreen,
    TerminalSearchMatch, TerminalSelection, TerminalSize, encode_terminal_paste,
    resolve_default_shell, tr,
};
use pinara_engine::terminal::{
    TerminalEvent, TerminalSession, TerminalSpawnRequest, detect_installed_shells_async,
};

use crate::app::PinaraWorkbench;
use pinara_engine::ssh::SshHost;

#[derive(Default)]
struct LaunchOptions {
    environment: Arc<BTreeMap<String, String>>,
    preferred_cwd: Option<PathBuf>,
    ssh: Option<SshHost>,
}

pub use chrome::render_terminal_panel_body;
#[cfg(test)]
pub use chrome::{build_terminal_surface_context_menu, build_terminal_tab_context_menu};
pub use surface::TerminalSurfaceView;

/// One live or exited terminal tab inside the terminal dock.
pub struct TerminalTab {
    pub id: u64,
    pub group_id: u64,
    pub group_front: bool,
    pub surface: Entity<TerminalSurfaceView>,
    pub focus: FocusHandle,
    pub shell: ShellChoice,
    pub environment: Arc<BTreeMap<String, String>>,
    pub(crate) ssh: Option<SshHost>,
    pub custom_title: Option<String>,
    pub screen: TerminalScreen,
    pub session: Option<TerminalSession>,
    pub spawning: bool,
    pub pid: Option<u32>,
    pub exited_code: Option<i32>,
    pub error_message: Option<String>,
    pub scroll_offset: usize,
    pub selection: Option<TerminalSelection>,
    pub _pump_task: Task<()>,
}

impl TerminalTab {
    pub fn is_running(&self) -> bool {
        self.spawning || (self.session.is_some() && self.exited_code.is_none())
    }

    pub fn is_session_live(&self) -> bool {
        self.session.is_some() && self.exited_code.is_none()
    }

    pub fn has_content(&self) -> bool {
        self.screen.select_all().is_some()
    }

    pub fn terminate(&mut self) {
        self._pump_task = Task::ready(());
        if let Some(session) = self.session.take() {
            session.terminate();
        }
        self.spawning = false;
    }

    /// Automatic tab title derived from OSC title or shell display name (ignoring `custom_title`).
    pub fn auto_base_label(&self) -> String {
        if let Some(title) = self.screen.title() {
            let trimmed = title.trim();
            if !trimmed.is_empty() {
                let lower = trimmed.to_ascii_lowercase();
                if lower.ends_with("powershell.exe") || lower == "windows powershell" {
                    return "PowerShell".to_string();
                }
                if lower.ends_with("pwsh.exe") {
                    return "PowerShell 7".to_string();
                }
                if lower.ends_with("cmd.exe") || lower == "command prompt" {
                    return "cmd".to_string();
                }
                if trimmed.len() <= 28 && !trimmed.contains(":\\") {
                    return trimmed.to_string();
                }
            }
        }
        if self.shell.name == "Windows PowerShell" {
            "PowerShell".to_string()
        } else {
            self.shell.name.clone()
        }
    }

    /// Uses the user's `custom_title` when present, otherwise the cleaned OSC title or shell name.
    pub fn base_label(&self) -> String {
        if let Some(custom) = self.custom_title.as_deref().map(str::trim)
            && !custom.is_empty()
        {
            return custom.to_string();
        }
        self.auto_base_label()
    }

    pub fn clamp_scroll(&mut self) {
        let max_scroll = self.screen.scrollback_len();
        self.scroll_offset = self.scroll_offset.min(max_scroll);
    }

    pub fn top_visible_line(&self) -> usize {
        let max_scroll = self.screen.scrollback_len();
        max_scroll.saturating_sub(self.scroll_offset.min(max_scroll))
    }
}

impl Drop for TerminalTab {
    fn drop(&mut self) {
        self.terminate();
    }
}

/// Complete state owned by `PinaraWorkbench` for the integrated terminal inside the bottom panel.
pub struct TerminalPanelState {
    pub tabs: Vec<TerminalTab>,
    pub active_tab_id: Option<u64>,
    pub next_tab_id: u64,
    pub detected_shells: Vec<ShellChoice>,
    pub shells_detected: bool,
    pub shells_detecting: bool,
    pub detect_task: Task<()>,
    pub last_grid_size: TerminalSize,
    pub tab_scroll_handle: ScrollHandle,

    // Inline Find bar state
    pub find_open: bool,
    pub find_case_sensitive: bool,
    pub find_query: String,
    pub find_matches: Vec<TerminalSearchMatch>,
    pub find_active_ix: usize,
    pub find_input: Option<Entity<InputState>>,

    // Inline Tab rename state
    pub renaming_tab_id: Option<u64>,
    pub rename_input: Option<Entity<InputState>>,
    pub input_subscriptions: Vec<Subscription>,

    // Async background link path probe task
    pub link_open_task: Task<()>,
}

impl TerminalPanelState {
    pub fn new() -> Self {
        Self {
            tabs: Vec::new(),
            active_tab_id: None,
            next_tab_id: 1,
            detected_shells: Vec::new(),
            shells_detected: false,
            shells_detecting: false,
            detect_task: Task::ready(()),
            last_grid_size: TerminalSize::DEFAULT,
            tab_scroll_handle: ScrollHandle::new(),
            find_open: false,
            find_case_sensitive: false,
            find_query: String::new(),
            find_matches: Vec::new(),
            find_active_ix: 0,
            find_input: None,
            renaming_tab_id: None,
            rename_input: None,
            input_subscriptions: Vec::new(),
            link_open_task: Task::ready(()),
        }
    }

    pub fn active_tab(&self) -> Option<&TerminalTab> {
        let id = self.active_tab_id?;
        self.tabs.iter().find(|t| t.id == id)
    }

    pub fn active_tab_mut(&mut self) -> Option<&mut TerminalTab> {
        let id = self.active_tab_id?;
        self.tabs.iter_mut().find(|t| t.id == id)
    }

    pub fn tab(&self, tab_id: u64) -> Option<&TerminalTab> {
        self.tabs.iter().find(|t| t.id == tab_id)
    }

    pub fn tab_mut(&mut self, tab_id: u64) -> Option<&mut TerminalTab> {
        self.tabs.iter_mut().find(|t| t.id == tab_id)
    }

    fn groups(&self) -> impl Iterator<Item = &[TerminalTab]> {
        self.tabs.chunk_by(|a, b| a.group_id == b.group_id)
    }

    fn front(group: &[TerminalTab]) -> &TerminalTab {
        group.iter().find(|t| t.group_front).unwrap_or(&group[0])
    }

    fn activate(&mut self, id: u64) {
        let Some(group_id) = self.tab(id).map(|tab| tab.group_id) else {
            return;
        };
        for tab in self.tabs.iter_mut().filter(|t| t.group_id == group_id) {
            tab.group_front = tab.id == id;
        }
        self.active_tab_id = Some(id);
        if let Some(ix) = self
            .groups()
            .position(|group| group[0].group_id == group_id)
        {
            self.tab_scroll_handle.scroll_to_item(ix);
        }
    }

    fn move_group(&mut self, from: u64, to: u64) {
        if from == to {
            return;
        }
        let range = |id| {
            let start = self.tabs.iter().position(|t| t.group_id == id)?;
            let len = self.tabs[start..]
                .iter()
                .take_while(|t| t.group_id == id)
                .count();
            Some(start..start + len)
        };
        if let (Some(source), Some(target)) = (range(from), range(to)) {
            if source.start < target.start {
                self.tabs[source.start..target.end].rotate_left(source.len());
            } else {
                self.tabs[target.start..source.end].rotate_right(source.len());
            }
            if let Some(id) = self.active_tab_id {
                self.activate(id);
            }
        }
    }

    pub fn running_count(&self) -> usize {
        self.tabs.iter().filter(|t| t.is_running()).count()
    }

    pub fn has_exited_tabs(&self) -> bool {
        self.tabs.iter().any(|t| t.exited_code.is_some())
    }

    pub fn close_all(&mut self) {
        self.detect_task = Task::ready(());
        self.link_open_task = Task::ready(());
        for tab in &mut self.tabs {
            tab.terminate();
        }
        self.tabs.clear();
        self.active_tab_id = None;
        self.find_open = false;
        self.find_matches.clear();
        self.find_active_ix = 0;
        self.renaming_tab_id = None;
    }
}

pub(super) fn normalize_lexical_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !matches!(
                    out.components().next_back(),
                    Some(Component::RootDir | Component::Prefix(_)) | None
                ) {
                    out.pop();
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() {
        path.to_path_buf()
    } else {
        out
    }
}

// ---------------------------------------------------------------------------
// Workbench Controller Actions for Terminal
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum TerminalPlacement {
    Tab { focus: bool },
    SplitAfter(u64),
}

impl PinaraWorkbench {
    /// Starts background host shell detection once (non-blocking, off UI thread).
    pub fn ensure_terminal_shells_detected(&mut self, cx: &mut Context<Self>) {
        if self.terminal_panel.shells_detected || self.terminal_panel.shells_detecting {
            return;
        }
        self.refresh_detected_terminal_shells(cx);
    }

    /// Re-scans the host PC for installed shells (PowerShell 7, Windows PowerShell, cmd, Git Bash, MSYS2, WSL).
    pub fn refresh_detected_terminal_shells(&mut self, cx: &mut Context<Self>) {
        self.terminal_panel.shells_detecting = true;
        let handle = self.runtime.handle();
        let task = cx.spawn(async move |this, cx| {
            let shells = handle
                .spawn(async { detect_installed_shells_async().await })
                .await
                .unwrap_or_default();
            let _ = this.update(cx, |wb, cx| {
                wb.terminal_panel.detected_shells = shells;
                wb.terminal_panel.shells_detected = true;
                wb.terminal_panel.shells_detecting = false;
                cx.notify();
            });
        });
        self.terminal_panel.detect_task = task;
    }

    pub fn is_terminal_panel_visible(&self) -> bool {
        self.settings_ui.config.terminal_enabled && self.terminal_panel_visible
    }

    pub fn focus_terminal_surface(&self, window: &mut Window, cx: &mut App) {
        if let Some(tab) = self.terminal_panel.active_tab() {
            window.focus(&tab.focus, cx);
        }
    }

    pub fn open_or_focus_terminal_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.settings_ui.config.terminal_enabled {
            self.report_warning(tr!("panels.terminal.module_disabled_notice").to_string());
            cx.notify();
            return;
        }
        self.ensure_terminal_shells_detected(cx);
        self.terminal_panel_visible = true;
        if self.terminal_panel.tabs.is_empty() {
            self.new_default_terminal_tab(window, cx);
        } else {
            self.focus_terminal_surface(window, cx);
            cx.notify();
        }
    }

    pub fn toggle_terminal_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.settings_ui.config.terminal_enabled {
            self.report_warning(tr!("panels.terminal.module_disabled_notice").to_string());
            cx.notify();
            return;
        }
        if self.is_terminal_panel_visible() {
            self.terminal_panel_visible = false;
            cx.notify();
        } else {
            self.open_or_focus_terminal_tab(window, cx);
        }
    }

    pub fn new_default_terminal_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.start_default_terminal(true, window, cx);
    }

    pub(crate) fn start_default_terminal(
        &mut self,
        focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.settings_ui.config.terminal_enabled {
            return;
        }
        self.ensure_terminal_shells_detected(cx);
        let shell = resolve_default_shell(
            self.settings_ui.config.terminal_shell.as_deref(),
            &self.terminal_panel.detected_shells,
        );
        self.spawn_terminal_tab_with_shell(shell, focus, window, cx);
    }

    pub fn spawn_terminal_tab_with_shell(
        &mut self,
        shell: ShellChoice,
        focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.spawn_terminal_tab_with_options(
            shell,
            Default::default(),
            TerminalPlacement::Tab { focus },
            window,
            cx,
        );
    }

    pub(crate) fn spawn_terminal_tab_with_environment(
        &mut self,
        shell: ShellChoice,
        environment: Arc<BTreeMap<String, String>>,
        focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<u64> {
        self.spawn_terminal_tab_with_options(
            shell,
            LaunchOptions {
                environment,
                ..Default::default()
            },
            TerminalPlacement::Tab { focus },
            window,
            cx,
        )
    }

    pub(crate) fn spawn_ssh_terminal(
        &mut self,
        host: SshHost,
        directory: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.spawn_terminal_tab_with_options(
            host.terminal(Some(directory)),
            LaunchOptions {
                ssh: Some(host),
                ..Default::default()
            },
            TerminalPlacement::Tab { focus: true },
            window,
            cx,
        );
    }

    fn spawn_terminal_tab_with_options(
        &mut self,
        shell: ShellChoice,
        options: LaunchOptions,
        placement: TerminalPlacement,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<u64> {
        if !self.settings_ui.config.terminal_enabled {
            return None;
        }
        self.terminal_panel_visible = true;
        let tab_id = self.terminal_panel.next_tab_id;
        self.terminal_panel.next_tab_id = self.terminal_panel.next_tab_id.saturating_add(1);

        let initial_size = self.terminal_panel.last_grid_size;
        let fallback_cwd: Option<PathBuf> = self.workspace_root_path().map(PathBuf::from);

        let focus_handle = cx.focus_handle();
        let workbench = cx.entity().downgrade();
        let surface =
            cx.new(|cx| TerminalSurfaceView::new(tab_id, focus_handle.clone(), workbench, cx));
        let (index, group_id, focus) = match placement {
            TerminalPlacement::Tab { focus } => (self.terminal_panel.tabs.len(), tab_id, focus),
            TerminalPlacement::SplitAfter(id) => {
                let i = self.terminal_panel.tabs.iter().position(|t| t.id == id)?;
                (i + 1, self.terminal_panel.tabs[i].group_id, true)
            }
        };
        let tab = TerminalTab {
            id: tab_id,
            group_id,
            group_front: true,
            focus: focus_handle,
            surface,
            shell: shell.clone(),
            environment: options.environment,
            ssh: options.ssh,
            custom_title: None,
            screen: TerminalScreen::new(initial_size, DEFAULT_TERMINAL_SCROLLBACK_LINES),
            session: None,
            spawning: true,
            pid: None,
            exited_code: None,
            error_message: None,
            scroll_offset: 0,
            selection: None,
            _pump_task: Task::ready(()),
        };
        self.terminal_panel.tabs.insert(index, tab);
        self.terminal_panel.activate(tab_id);
        if self.terminal_panel.find_open {
            self.refresh_terminal_find_matches(false, cx);
        }

        if focus {
            self.focus_terminal_surface(window, cx);
        }
        self.start_terminal_session_for_tab(
            tab_id,
            shell.command,
            options.preferred_cwd,
            fallback_cwd,
            initial_size,
            cx,
        );
        cx.notify();
        Some(tab_id)
    }

    /// Duplicates `tab_id` using the same `ShellChoice`, environment overrides, and its reported
    /// `screen.cwd()` if valid on disk (verified asynchronously off the UI thread), falling back to
    /// the workspace root.
    pub fn duplicate_terminal_tab(
        &mut self,
        tab_id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.clone_terminal_session(tab_id, TerminalPlacement::Tab { focus: true }, window, cx);
    }

    fn clone_terminal_session(
        &mut self,
        tab_id: u64,
        placement: TerminalPlacement,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((shell, options)) = self.terminal_panel.tab(tab_id).map(|t| {
            (
                t.shell.clone(),
                LaunchOptions {
                    environment: t.environment.clone(),
                    preferred_cwd: t.screen.cwd().map(PathBuf::from),
                    ssh: t.ssh.clone(),
                },
            )
        }) else {
            return;
        };
        self.spawn_terminal_tab_with_options(shell, options, placement, window, cx);
    }

    pub fn split_active_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.terminal_panel.active_tab_id {
            self.clone_terminal_session(id, TerminalPlacement::SplitAfter(id), window, cx);
        }
    }

    fn close_terminal_group(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(group) = self.terminal_panel.tab(id).map(|t| t.group_id) else {
            return;
        };
        self.terminal_panel
            .tabs
            .retain(|tab| tab.group_id != group || tab.id == id);
        if self.terminal_panel.active_tab().is_none() {
            self.terminal_panel.active_tab_id = Some(id);
        }
        self.close_terminal_tab(id, window, cx);
    }

    pub fn duplicate_active_terminal_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(active_id) = self.terminal_panel.active_tab_id {
            self.duplicate_terminal_tab(active_id, window, cx);
        } else {
            self.new_default_terminal_tab(window, cx);
        }
    }

    pub fn restart_terminal_tab(
        &mut self,
        tab_id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.notices
            .clear_action(crate::app::notices::NoticeAction::RestartTerminal(tab_id));
        let Some((command, preferred_cwd, size)) = self.terminal_panel.tab(tab_id).map(|t| {
            (
                t.shell.command.clone(),
                t.screen.cwd().map(PathBuf::from),
                t.screen.size(),
            )
        }) else {
            return;
        };

        let fallback_cwd = self.workspace_root_path().map(PathBuf::from);
        if let Some(tab) = self.terminal_panel.tab_mut(tab_id) {
            tab.terminate();
            tab.screen = TerminalScreen::new(size, DEFAULT_TERMINAL_SCROLLBACK_LINES);
            tab.spawning = true;
            tab.pid = None;
            tab.exited_code = None;
            tab.error_message = None;
            tab.scroll_offset = 0;
            tab.selection = None;
        }
        self.terminal_panel.activate(tab_id);
        if self.terminal_panel.find_open {
            self.refresh_terminal_find_matches(false, cx);
        }
        self.focus_terminal_surface(window, cx);
        self.start_terminal_session_for_tab(tab_id, command, preferred_cwd, fallback_cwd, size, cx);
        cx.notify();
    }

    pub fn restart_active_terminal_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab_id) = self.terminal_panel.active_tab_id {
            self.restart_terminal_tab(tab_id, window, cx);
        } else {
            self.new_default_terminal_tab(window, cx);
        }
    }

    fn start_terminal_session_for_tab(
        &mut self,
        tab_id: u64,
        command: String,
        preferred_cwd: Option<PathBuf>,
        fallback_cwd: Option<PathBuf>,
        size: TerminalSize,
        cx: &mut Context<Self>,
    ) {
        let handle = self.runtime.handle();
        let Some((environment, ssh)) = self
            .terminal_panel
            .tab(tab_id)
            .map(|t| (t.environment.clone(), t.ssh.clone()))
        else {
            return;
        };

        let pump_task = cx.spawn(async move |this, cx| {
            let spawned = handle
                .spawn_blocking(move || {
                    let cwd = preferred_cwd
                        .filter(|p| p.is_dir())
                        .or_else(|| fallback_cwd.as_ref().filter(|p| p.is_dir()).cloned())
                        .or(fallback_cwd);
                    let mut req = TerminalSpawnRequest {
                        command,
                        environment,
                        cwd,
                        size,
                    };
                    let login = match ssh {
                        Some(host) => host.prepare_terminal_login(&mut req)?,
                        None => None,
                    };
                    TerminalSession::spawn(req).map(|pair| (pair, login))
                })
                .await;

            let ((session, mut event_rx), _login) = match spawned {
                Ok(Ok(pair)) => pair,
                Ok(Err(err)) => {
                    let msg = err.to_string();
                    let _ = this.update(cx, |wb, cx| {
                        if let Some(tab) = wb.terminal_panel.tab_mut(tab_id) {
                            tab.spawning = false;
                            tab.error_message = Some(msg.clone());
                            wb.notices.push(
                                crate::ui::BannerTone::Danger,
                                tr!("panels.terminal.spawn_failed_banner", err = &msg),
                                Some(crate::app::notices::NoticeAction::TerminalSettings),
                            );
                        }
                        wb.on_terminal_tab_launch_failed(tab_id, &msg, cx);
                        cx.notify();
                    });
                    return;
                }
                Err(join_err) => {
                    let msg = tr!("panels.terminal.spawn_task_aborted", err = join_err);
                    let _ = this.update(cx, |wb, cx| {
                        if let Some(tab) = wb.terminal_panel.tab_mut(tab_id) {
                            tab.spawning = false;
                            tab.error_message = Some(msg.clone());
                            wb.notices.push(
                                crate::ui::BannerTone::Danger,
                                tr!("panels.terminal.spawn_failed_banner", err = &msg),
                                Some(crate::app::notices::NoticeAction::TerminalSettings),
                            );
                        }
                        wb.on_terminal_tab_launch_failed(tab_id, &msg, cx);
                        cx.notify();
                    });
                    return;
                }
            };

            let pid = session.pid();
            let attached = this
                .update(cx, |wb, cx| {
                    if let Some(tab) = wb.terminal_panel.tab_mut(tab_id) {
                        // Layout may have measured the pane while ConPTY was starting.
                        if tab.screen.size() != size {
                            session.resize(tab.screen.size());
                        }
                        tab.spawning = false;
                        tab.pid = Some(pid);
                        tab.session = Some(session);
                        cx.notify();
                        true
                    } else {
                        // Tab was already closed before spawn finished -> immediately kill process tree!
                        session.terminate();
                        false
                    }
                })
                .unwrap_or(false);

            if !attached {
                return;
            }

            while let Some(ev) = event_rx.recv().await {
                let keep_going = this
                    .update(cx, |wb, cx| {
                        let is_active = wb.terminal_panel.active_tab_id == Some(tab_id);
                        let Some(tab) = wb.terminal_panel.tab_mut(tab_id) else {
                            return false;
                        };
                        match ev {
                            TerminalEvent::Output(bytes) => {
                                let history = tab.screen.scrollback_len();
                                tab.screen.process_bytes(&bytes);
                                if tab.scroll_offset > 0 {
                                    tab.scroll_offset +=
                                        tab.screen.scrollback_len().saturating_sub(history);
                                }
                                for reply in tab.screen.take_pending_replies() {
                                    if let Some(sess) = &tab.session
                                        && !sess.write(reply)
                                    {
                                        wb.notices.error(
                                            tr!("panels.terminal.input_not_sent").to_string(),
                                        );
                                    }
                                }
                                tab.clamp_scroll();
                                if is_active
                                    && wb.terminal_panel.find_open
                                    && !wb.terminal_panel.find_query.is_empty()
                                {
                                    wb.refresh_terminal_find_matches(false, cx);
                                }
                                wb.on_terminal_tab_output(tab_id, cx);
                                cx.notify();
                                true
                            }
                            TerminalEvent::Exited(code) => {
                                tab.exited_code = Some(code);
                                tab.session = None;
                                wb.notices.push(
                                    if code == 0 {
                                        crate::ui::BannerTone::Info
                                    } else {
                                        crate::ui::BannerTone::Danger
                                    },
                                    tr!("panels.terminal.exited_banner", code = code),
                                    Some(crate::app::notices::NoticeAction::RestartTerminal(
                                        tab_id,
                                    )),
                                );
                                wb.on_terminal_tab_exited(tab_id, code, cx);
                                cx.notify();
                                false
                            }
                        }
                    })
                    .unwrap_or(false);

                if !keep_going {
                    break;
                }
            }
        });

        if let Some(tab) = self.terminal_panel.tab_mut(tab_id) {
            tab._pump_task = pump_task;
        }
    }

    pub fn select_terminal_tab(
        &mut self,
        tab_id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.terminal_panel.active_tab_id == Some(tab_id) {
            self.focus_terminal_surface(window, cx);
            return;
        }
        if self.terminal_panel.tab(tab_id).is_some() {
            self.terminal_panel.activate(tab_id);
            if self.terminal_panel.find_open {
                self.refresh_terminal_find_matches(true, cx);
            }
            self.focus_terminal_surface(window, cx);
            cx.notify();
        }
    }

    fn cycle_terminal_tab(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let ids: Vec<_> = self
            .terminal_panel
            .groups()
            .map(|g| TerminalPanelState::front(g).id)
            .collect();
        if ids.len() < 2 {
            return;
        }
        let current = ids
            .iter()
            .position(|id| Some(*id) == self.terminal_panel.active_tab_id)
            .unwrap_or(0);
        let step = if forward { 1 } else { ids.len() - 1 };
        self.select_terminal_tab(ids[(current + step) % ids.len()], window, cx);
    }

    pub fn select_prev_terminal_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.cycle_terminal_tab(false, window, cx);
    }

    pub fn select_next_terminal_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.cycle_terminal_tab(true, window, cx);
    }

    /// Closes a terminal tab and immediately terminates its shell & entire process tree.
    pub fn close_terminal_tab(&mut self, tab_id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(idx) = self.terminal_panel.tabs.iter().position(|t| t.id == tab_id) else {
            return;
        };
        if self.terminal_panel.renaming_tab_id == Some(tab_id) {
            self.terminal_panel.renaming_tab_id = None;
        }
        self.notices
            .clear_action(crate::app::notices::NoticeAction::RestartTerminal(tab_id));
        let group = self.terminal_panel.tabs.remove(idx).group_id;

        if self.terminal_panel.tabs.is_empty() {
            self.terminal_panel.active_tab_id = None;
            self.terminal_panel.find_matches.clear();
            self.terminal_panel.find_active_ix = 0;
        } else if self.terminal_panel.active_tab_id == Some(tab_id) {
            let next_idx = idx.min(self.terminal_panel.tabs.len() - 1);
            let next = self
                .terminal_panel
                .tabs
                .iter()
                .find(|t| t.group_id == group)
                .unwrap_or(&self.terminal_panel.tabs[next_idx])
                .id;
            self.terminal_panel.activate(next);
            if self.terminal_panel.find_open {
                self.refresh_terminal_find_matches(false, cx);
            }
            self.focus_terminal_surface(window, cx);
        }
        cx.notify();
    }

    pub fn close_active_terminal_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab_id) = self.terminal_panel.active_tab_id {
            self.close_terminal_tab(tab_id, window, cx);
        }
    }

    pub fn close_other_terminal_tabs(
        &mut self,
        keep_tab_id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(group) = self.terminal_panel.tab(keep_tab_id).map(|t| t.group_id) else {
            return;
        };
        self.terminal_panel.renaming_tab_id = None;
        self.terminal_panel.tabs.retain(|tab| {
            if tab.group_id == group {
                return true;
            }
            self.notices
                .clear_action(crate::app::notices::NoticeAction::RestartTerminal(tab.id));
            false
        });
        self.terminal_panel.activate(keep_tab_id);
        if self.terminal_panel.find_open {
            self.refresh_terminal_find_matches(false, cx);
        }
        self.focus_terminal_surface(window, cx);
        cx.notify();
    }

    pub fn close_exited_terminal_tabs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.terminal_panel.has_exited_tabs() {
            return;
        }
        if let Some(renaming_id) = self.terminal_panel.renaming_tab_id
            && self
                .terminal_panel
                .tab(renaming_id)
                .is_some_and(|t| t.exited_code.is_some())
        {
            self.terminal_panel.renaming_tab_id = None;
        }
        let active_was_exited = self
            .terminal_panel
            .active_tab()
            .is_some_and(|t| t.exited_code.is_some());
        for tab in &mut self.terminal_panel.tabs {
            if tab.exited_code.is_some() {
                self.notices
                    .clear_action(crate::app::notices::NoticeAction::RestartTerminal(tab.id));
                tab.terminate();
            }
        }
        self.terminal_panel.tabs.retain(|t| t.exited_code.is_none());
        if self.terminal_panel.tabs.is_empty() {
            self.terminal_panel.active_tab_id = None;
            self.terminal_panel.find_matches.clear();
            self.terminal_panel.find_active_ix = 0;
        } else if active_was_exited {
            let id = self.terminal_panel.tabs.last().unwrap().id;
            self.terminal_panel.activate(id);
            if self.terminal_panel.find_open {
                self.refresh_terminal_find_matches(false, cx);
            }
            self.focus_terminal_surface(window, cx);
        }
        cx.notify();
    }

    pub fn send_active_terminal_input(&mut self, bytes: Vec<u8>, cx: &mut Context<Self>) {
        if let Some(tab) = self.terminal_panel.active_tab_mut() {
            tab.scroll_offset = 0;
            tab.selection = None;
            if !bytes.is_empty() {
                let interrupt = bytes == [0x03];
                if tab.session.as_ref().is_some_and(|s| s.write(bytes)) {
                    tab.screen.note_input(interrupt);
                } else {
                    self.report_error(tr!("panels.terminal.input_not_sent").to_string());
                }
            }
            cx.notify();
        }
    }

    pub fn clear_terminal_tab(&mut self, tab_id: u64, cx: &mut Context<Self>) {
        let is_active = self.terminal_panel.active_tab_id == Some(tab_id);
        if let Some(tab) = self.terminal_panel.tab_mut(tab_id) {
            if let Some(session) = &tab.session {
                // ConPTY can send only the changed suffix of a prompt. Keep its cursor line
                // and coordinates until the shell repaints in response to Ctrl+L.
                if !session.write(vec![0x0c]) {
                    self.report_error(tr!("panels.terminal.input_not_sent").to_string());
                    cx.notify();
                    return;
                }
                tab.screen.clear_before_cursor();
            } else {
                tab.screen.clear_all();
            }
            tab.scroll_offset = 0;
            tab.selection = None;
            if is_active && self.terminal_panel.find_open {
                self.refresh_terminal_find_matches(false, cx);
            } else {
                cx.notify();
            }
        }
    }

    pub fn clear_active_terminal(&mut self, cx: &mut Context<Self>) {
        if let Some(tab_id) = self.terminal_panel.active_tab_id {
            self.clear_terminal_tab(tab_id, cx);
        }
    }

    pub fn scroll_active_terminal(&mut self, delta_lines: isize, cx: &mut Context<Self>) {
        if let Some(id) = self.terminal_panel.active_tab_id {
            self.scroll_terminal(id, delta_lines, cx);
        }
    }

    fn scroll_terminal(&mut self, id: u64, delta_lines: isize, cx: &mut Context<Self>) {
        if let Some(tab) = self.terminal_panel.tab_mut(id) {
            let next = if delta_lines >= 0 {
                tab.scroll_offset.saturating_add(delta_lines as usize)
            } else {
                tab.scroll_offset.saturating_sub(delta_lines.unsigned_abs())
            };
            let clamped = next.min(tab.screen.scrollback_len());
            if clamped != tab.scroll_offset {
                tab.scroll_offset = clamped;
                cx.notify();
            }
        }
    }

    pub fn set_active_terminal_scroll_offset(&mut self, offset: usize, cx: &mut Context<Self>) {
        if let Some(tab) = self.terminal_panel.active_tab_mut() {
            let clamped = offset.min(tab.screen.scrollback_len());
            if clamped != tab.scroll_offset {
                tab.scroll_offset = clamped;
                cx.notify();
            }
        }
    }

    pub fn scroll_active_terminal_to_top(&mut self, cx: &mut Context<Self>) {
        let max_scroll = self
            .terminal_panel
            .active_tab()
            .map(|t| t.screen.scrollback_len())
            .unwrap_or(0);
        self.set_active_terminal_scroll_offset(max_scroll, cx);
    }

    pub fn scroll_active_terminal_to_bottom(&mut self, cx: &mut Context<Self>) {
        self.set_active_terminal_scroll_offset(0, cx);
    }

    pub fn select_all_active_terminal(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(tab) = self.terminal_panel.active_tab_mut() else {
            return false;
        };
        let sel = tab.screen.select_all();
        let has_sel = sel.is_some();
        tab.selection = sel;
        cx.notify();
        has_sel
    }

    pub fn clear_active_terminal_selection(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(tab) = self.terminal_panel.active_tab_mut() else {
            return false;
        };
        if tab.selection.is_some_and(|s| !s.is_empty()) {
            tab.selection = None;
            cx.notify();
            true
        } else {
            tab.selection = None;
            false
        }
    }

    pub fn copy_active_terminal_selection(
        &mut self,
        clear_selection: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(tab) = self.terminal_panel.active_tab_mut() else {
            return false;
        };
        let Some(sel) = tab.selection.filter(|s| !s.is_empty()) else {
            return false;
        };
        let text = tab.screen.extract_selection_text(sel);
        if text.is_empty() {
            return false;
        }
        if clear_selection {
            tab.selection = None;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.report_success(tr!("panels.terminal.copied_selection_notice").to_string());
        cx.notify();
        true
    }

    pub fn copy_all_active_terminal_output(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(tab) = self.terminal_panel.active_tab() else {
            return false;
        };
        if !tab.has_content() {
            return false;
        }
        let text = tab.screen.dump_plain_text();
        if text.trim().is_empty() {
            return false;
        }
        let notice = tr!("panels.terminal.copied_all_output_notice").to_string();
        self.copy_text_to_clipboard(text, &notice, cx);
        true
    }

    pub fn copy_terminal_tab_launch_command(&mut self, tab_id: u64, cx: &mut Context<Self>) {
        if let Some(cmd) = self
            .terminal_panel
            .tab(tab_id)
            .map(|t| t.shell.command.clone())
        {
            let notice = tr!("panels.terminal.copied_command_notice", cmd = &cmd);
            self.copy_text_to_clipboard(cmd, &notice, cx);
        }
    }

    pub fn copy_terminal_tab_cwd(&mut self, tab_id: u64, cx: &mut Context<Self>) {
        if let Some(cwd) = self
            .terminal_panel
            .tab(tab_id)
            .and_then(|t| t.screen.cwd())
            .map(str::to_string)
            .filter(|s| !s.is_empty())
        {
            let notice = tr!("panels.terminal.copied_cwd_notice", cwd = &cwd);
            self.copy_text_to_clipboard(cwd, &notice, cx);
        }
    }

    pub fn paste_clipboard_into_active_terminal(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            self.paste_text_into_active_terminal(&text, cx);
        }
    }

    pub fn paste_text_into_active_terminal(&mut self, text: &str, cx: &mut Context<Self>) {
        if text.is_empty() {
            return;
        }
        let modes = self
            .terminal_panel
            .active_tab()
            .map(|t| t.screen.modes())
            .unwrap_or_default();
        let bytes = encode_terminal_paste(text, modes);
        self.send_active_terminal_input(bytes, cx);
    }

    pub fn sync_terminal_viewport_size(
        &mut self,
        tab_id: u64,
        new_size: TerminalSize,
        cx: &mut Context<Self>,
    ) {
        let active = self.terminal_panel.active_tab_id == Some(tab_id);
        if active {
            self.terminal_panel.last_grid_size = new_size;
        }
        if let Some(tab) = self.terminal_panel.tab_mut(tab_id)
            && tab.screen.size() != new_size
        {
            if usize::from(new_size.cols) != tab.screen.cols() {
                tab.selection = None;
            }
            tab.screen.resize(new_size);
            tab.clamp_scroll();
            if let Some(session) = &tab.session {
                session.resize(new_size);
            }
            if active && self.terminal_panel.find_open && !self.terminal_panel.find_query.is_empty()
            {
                self.refresh_terminal_find_matches(false, cx);
            } else {
                cx.notify();
            }
        }
    }

    // -----------------------------------------------------------------------
    // Inline Terminal Find Bar
    // -----------------------------------------------------------------------

    fn ensure_terminal_find_input(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        if let Some(existing) = &self.terminal_panel.find_input {
            return existing.clone();
        }
        let input = cx.new(|cx| {
            crate::language::input(window, cx, || tr!("panels.terminal.find_placeholder"))
        });
        let sub = cx.subscribe_in(&input, window, |this, entity, event, _window, cx| {
            match event {
                InputEvent::Change => {
                    this.terminal_panel.find_query = entity.read(cx).value().to_string();
                    // Default to most recent match near bottom when query changes
                    this.terminal_panel.find_active_ix = usize::MAX;
                    this.refresh_terminal_find_matches(true, cx);
                }
                InputEvent::PressEnter { shift, .. } => {
                    if *shift {
                        this.terminal_find_prev(cx);
                    } else {
                        this.terminal_find_next(cx);
                    }
                }
                _ => {}
            }
        });
        self.terminal_panel.input_subscriptions.push(sub);
        self.terminal_panel.find_input = Some(input.clone());
        input
    }

    pub fn open_terminal_find_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = self.ensure_terminal_find_input(window, cx);
        self.terminal_panel.find_open = true;

        // Seed from active single-line selection if non-empty.
        let seeded = self.terminal_panel.active_tab().and_then(|tab| {
            let sel = tab.selection.filter(|s| !s.is_empty())?;
            let (s, e) = sel.ordered();
            if s.line == e.line {
                let txt = tab.screen.extract_selection_text(sel);
                (!txt.trim().is_empty()).then_some(txt)
            } else {
                None
            }
        });

        if let Some(seed_text) = seeded {
            self.terminal_panel.find_query = seed_text.clone();
            self.terminal_panel.find_active_ix = usize::MAX;
            input.update(cx, |state, cx| {
                state.set_value(seed_text, window, cx);
                state.select_all(window, cx);
                state.focus(window, cx);
            });
        } else {
            self.terminal_panel.find_query = input.read(cx).value().to_string();
            input.update(cx, |state, cx| {
                state.select_all(window, cx);
                state.focus(window, cx);
            });
        }

        self.refresh_terminal_find_matches(true, cx);
        cx.notify();
    }

    pub fn close_terminal_find_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.terminal_panel.find_open = false;
        self.focus_terminal_surface(window, cx);
        cx.notify();
    }

    pub fn toggle_terminal_find_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.terminal_panel.find_open {
            self.close_terminal_find_bar(window, cx);
        } else {
            self.open_terminal_find_bar(window, cx);
        }
    }

    #[cfg(test)]
    pub fn set_terminal_find_query(
        &mut self,
        query: impl Into<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let query = query.into();
        let input = self.ensure_terminal_find_input(window, cx);
        self.terminal_panel.find_query = query.clone();
        self.terminal_panel.find_active_ix = usize::MAX;
        input.update(cx, |state, cx| {
            state.set_value(query, window, cx);
        });
        self.refresh_terminal_find_matches(true, cx);
    }

    pub fn toggle_terminal_find_case_sensitive(&mut self, cx: &mut Context<Self>) {
        self.terminal_panel.find_case_sensitive = !self.terminal_panel.find_case_sensitive;
        self.refresh_terminal_find_matches(true, cx);
    }

    pub fn refresh_terminal_find_matches(&mut self, reveal_active: bool, cx: &mut Context<Self>) {
        let query = self.terminal_panel.find_query.clone();
        let case_sensitive = self.terminal_panel.find_case_sensitive;
        let matches = if query.is_empty() {
            Vec::new()
        } else {
            self.terminal_panel
                .active_tab()
                .map(|tab| tab.screen.search_text(&query, case_sensitive))
                .unwrap_or_default()
        };

        if matches.is_empty() {
            self.terminal_panel.find_active_ix = 0;
        } else if self.terminal_panel.find_active_ix >= matches.len() {
            self.terminal_panel.find_active_ix = matches.len() - 1;
        }
        self.terminal_panel.find_matches = matches;

        if reveal_active && !self.terminal_panel.find_matches.is_empty() {
            self.reveal_active_terminal_find_match(cx);
        } else {
            cx.notify();
        }
    }

    pub fn terminal_find_next(&mut self, cx: &mut Context<Self>) {
        let len = self.terminal_panel.find_matches.len();
        if len == 0 {
            return;
        }
        self.terminal_panel.find_active_ix = (self.terminal_panel.find_active_ix + 1) % len;
        self.reveal_active_terminal_find_match(cx);
    }

    pub fn terminal_find_prev(&mut self, cx: &mut Context<Self>) {
        let len = self.terminal_panel.find_matches.len();
        if len == 0 {
            return;
        }
        self.terminal_panel.find_active_ix = if self.terminal_panel.find_active_ix == 0 {
            len - 1
        } else {
            self.terminal_panel.find_active_ix - 1
        };
        self.reveal_active_terminal_find_match(cx);
    }

    fn reveal_active_terminal_find_match(&mut self, cx: &mut Context<Self>) {
        let Some(active_match) = self
            .terminal_panel
            .find_matches
            .get(self.terminal_panel.find_active_ix)
            .copied()
        else {
            return;
        };
        if let Some(tab) = self.terminal_panel.active_tab_mut() {
            let scrollback_len = tab.screen.scrollback_len();
            let visible_rows = tab.screen.rows().max(1);
            let top_line = tab.top_visible_line();
            let bottom_line = top_line + visible_rows.saturating_sub(1);
            if active_match.start.line < top_line || active_match.start.line > bottom_line {
                let desired_top = active_match
                    .start
                    .line
                    .saturating_sub(visible_rows / 3)
                    .min(scrollback_len);
                tab.scroll_offset = scrollback_len.saturating_sub(desired_top);
            }
        }
        cx.notify();
    }

    // -----------------------------------------------------------------------
    // Inline Terminal Tab Rename
    // -----------------------------------------------------------------------

    fn ensure_terminal_rename_input(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        if let Some(existing) = &self.terminal_panel.rename_input {
            return existing.clone();
        }
        let input = cx.new(|cx| {
            crate::language::input(window, cx, || tr!("panels.terminal.rename_placeholder"))
        });
        let sub = cx.subscribe_in(
            &input,
            window,
            |this, _entity, event, window, cx| match event {
                InputEvent::PressEnter { .. } => {
                    this.commit_terminal_tab_rename(window, cx);
                }
                InputEvent::Blur if this.terminal_panel.renaming_tab_id.take().is_some() => {
                    cx.notify();
                }
                _ => {}
            },
        );
        self.terminal_panel.input_subscriptions.push(sub);
        self.terminal_panel.rename_input = Some(input.clone());
        input
    }

    pub fn begin_rename_terminal_tab(
        &mut self,
        tab_id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(initial) = self.terminal_panel.tab(tab_id).map(|t| {
            t.custom_title
                .clone()
                .unwrap_or_else(|| t.auto_base_label())
        }) else {
            return;
        };
        let input = self.ensure_terminal_rename_input(window, cx);
        self.terminal_panel.renaming_tab_id = Some(tab_id);
        input.update(cx, |state, cx| {
            state.set_value(initial, window, cx);
            state.select_all(window, cx);
            state.focus(window, cx);
        });
        cx.notify();
    }

    pub fn commit_terminal_tab_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab_id) = self.terminal_panel.renaming_tab_id.take() else {
            return;
        };
        let value = self
            .terminal_panel
            .rename_input
            .as_ref()
            .map(|input| input.read(cx).value().trim().to_string())
            .unwrap_or_default();
        let override_title = (!value.is_empty()).then_some(value);
        self.set_terminal_tab_custom_title(tab_id, override_title, cx);
        self.focus_terminal_surface(window, cx);
        cx.notify();
    }

    pub fn cancel_terminal_tab_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.terminal_panel.renaming_tab_id.take().is_some() {
            self.focus_terminal_surface(window, cx);
            cx.notify();
        }
    }

    pub fn set_terminal_tab_custom_title(
        &mut self,
        tab_id: u64,
        title: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if let Some(tab) = self.terminal_panel.tab_mut(tab_id) {
            tab.custom_title = title.and_then(|s| {
                let t = s.trim();
                (!t.is_empty()).then(|| t.to_string())
            });
            cx.notify();
        }
    }

    // -----------------------------------------------------------------------
    // Ctrl+Click Link Navigation (Zero UI-Thread Blocking I/O)
    // -----------------------------------------------------------------------

    pub fn activate_terminal_link(
        &mut self,
        target: TerminalLinkTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match target {
            TerminalLinkTarget::Url(url) => {
                self.open_external_url(&url, cx);
            }
            TerminalLinkTarget::File { path, line, col } => {
                let raw_path = path.clone();
                let p = Path::new(&path);
                let mut candidates: Vec<PathBuf> = Vec::new();
                if p.is_absolute() {
                    candidates.push(normalize_lexical_path(p));
                } else {
                    if let Some(cwd) = self
                        .terminal_panel
                        .active_tab()
                        .and_then(|t| t.screen.cwd())
                    {
                        candidates.push(normalize_lexical_path(&Path::new(cwd).join(p)));
                    }
                    if let Some(ws_root) = self.workspace_root_path() {
                        candidates.push(normalize_lexical_path(&ws_root.join(p)));
                    }
                    candidates.push(normalize_lexical_path(p));
                }

                // Fast path: if already open in editor tab strip, jump directly with zero disk I/O.
                for cand in &candidates {
                    if self.tab_strip.find_by_path(cand).is_some() {
                        self.navigate_to_location(
                            cand.clone(),
                            true,
                            line,
                            col,
                            ColumnUnit::Display,
                            window,
                            cx,
                        );
                        return;
                    }
                }

                // Async probe off the UI thread (AGENTS.md Rule 7 & 8).
                let handle = self.runtime.handle();
                self.terminal_panel.link_open_task =
                    cx.spawn_in(window, async move |this, window| {
                        let resolved = handle
                            .spawn_blocking(move || candidates.into_iter().find(|c| c.is_file()))
                            .await
                            .ok()
                            .flatten();

                        let _ = this.update_in(window, |wb, window, cx| {
                            if let Some(found_path) = resolved {
                                wb.navigate_to_location(
                                    found_path,
                                    true,
                                    line,
                                    col,
                                    ColumnUnit::Display,
                                    window,
                                    cx,
                                );
                            } else {
                                wb.report_error(tr!(
                                    "panels.terminal.link_file_missing_notice",
                                    path = raw_path
                                ));
                                cx.notify();
                            }
                        });
                    });
            }
        }
    }
}
