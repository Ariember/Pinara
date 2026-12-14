//! Keyboard bindings, command palette and settings share one command catalog.
mod keymap;
pub(crate) mod menus;
pub(super) use keymap::install;
pub(crate) use keymap::{check_shortcut, invalid_shortcuts, shortcuts};

use super::{edit_commands::EditCommand, panes::PaneCommand, *};
use gpui_kit::Action;
use pinara_core::tr;

#[derive(Clone, Debug, PartialEq, Action)]
#[action(namespace = pinara, no_json)]
pub(super) struct Invoke(pub(super) Command);

macro_rules! catalog {
    ($($name:ident, $label:tt, $key:expr, $category:ident;)*) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub(super) enum Command {
            $($name,)*
            Edit(EditCommand),
            Pane(PaneCommand),
        }

        impl Command {
            pub(super) fn all() -> Vec<Self> {
                let mut commands = vec![$(Self::$name,)*];
                commands.extend(EditCommand::ALL.iter().copied().map(Self::Edit));
                commands.extend(PaneCommand::ALL.iter().copied().map(Self::Pane));
                commands
            }

            pub(super) fn id(self) -> &'static str {
                match self {
                    $(Self::$name => $label,)*
                    Self::Edit(edit) => edit.id(),
                    Self::Pane(pane) => pane.id(),
                }
            }

            pub(super) fn label(self) -> &'static str {
                match self {
                    $(Self::$name => tr!($label),)*
                    Self::Edit(edit) => edit.label(),
                    Self::Pane(pane) => pane.label(),
                }
            }

            pub(super) fn key(self) -> Option<&'static str> {
                match self {
                    $(Self::$name => $key,)*
                    Self::Edit(edit) => edit.key(),
                    Self::Pane(pane) => pane.key(),
                }
            }

            fn group(self) -> Group {
                match self {
                    $(Self::$name => Group::$category,)*
                    Self::Edit(_) => Group::Edit,
                    Self::Pane(_) => Group::Files,
                }
            }
        }
    };
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Group {
    Files,
    Edit,
    Git,
    Build,
    Lsp,
    Ui,
    Term,
}

impl Group {
    fn label(self) -> &'static str {
        match self {
            Self::Files => tr!("settings.shortcuts.group_files_tabs"),
            Self::Edit => tr!("settings.shortcuts.group_edit_format"),
            Self::Git => tr!("settings.shortcuts.group_git_workspace"),
            Self::Build => tr!("settings.shortcuts.group_project_build"),
            Self::Lsp => tr!("settings.shortcuts.group_lsp"),
            Self::Ui => tr!("settings.shortcuts.group_workbench_ui"),
            Self::Term => tr!("settings.shortcuts.group_terminal"),
        }
    }
}

catalog! {
    SavePlain, "workbench.commands.save_plain", Some("ctrl-alt-shift-s"), Files;
    OpenExitDrafts, "workbench.commands.open_drafts", None, Files;
    Language, "workbench.commands.language", Some("ctrl-k m"), Edit;
    ToLf, "workbench.commands.lf", None, Edit;
    ToCrLf, "workbench.commands.crlf", None, Edit;
    ClearBookmarks, "workbench.commands.clear_bookmarks", None, Edit;
    SearchAll, "workbench.commands.all_results", None, Edit;
    HighlightKeyword, "workbench.commands.highlight_keyword", None, Edit;
    ClearHighlights, "workbench.commands.clear_highlights", None, Edit;
    MatchingLines, "workbench.commands.matching_lines", None, Edit;
    MatchCase, "workbench.commands.case", None, Edit;
    MatchWord, "workbench.commands.whole", None, Edit;
    MatchRegex, "workbench.commands.regex", None, Edit;
    MatchSelection, "workbench.commands.selection", None, Edit;
    CompareSaved, "workbench.commands.compare_saved", None, Files;
    CompareClipboard, "workbench.commands.compare_clipboard", None, Files;
    CloseComparison, "workbench.commands.close_comparison", None, Files;
    ToggleDiffMode, "workbench.commands.diff_mode", None, Files;
    NextChange, "workbench.commands.diff_next", None, Files;
    PreviousChange, "workbench.commands.diff_previous", None, Files;
    RestoreChange, "workbench.commands.diff_restore", None, Files;
    CodeRef, "workbench.commands.code_ref", None, Files;
    CodeRefAbsolute, "workbench.commands.code_ref_path", None, Files;
    History, "workbench.commands.history", None, Git;
    Blame, "workbench.commands.blame", None, Git;
    ToggleMarkdown, "workbench.commands.markdown", Some("ctrl-k v"), Ui;
    ToggleTable, "workbench.commands.table", None, Ui;
    FilesView, "workbench.commands.files_view", Some("ctrl-shift-e"), Ui;
    Fullscreen, "workbench.commands.fullscreen", Some("f11"), Ui;
    ToggleStatus, "workbench.commands.status", None, Ui;
    ToggleSticky, "workbench.commands.sticky", None, Ui;
    ZoomUiIn, "workbench.commands.ui_zoom_in", None, Ui;
    ZoomUiOut, "workbench.commands.ui_zoom_out", None, Ui;
    ZoomUiReset, "workbench.commands.ui_zoom_reset", None, Ui;
    ModeSystem, "workbench.commands.mode_system", None, Ui;
    ModeLight, "workbench.commands.mode_light", None, Ui;
    ModeDark, "workbench.commands.mode_dark", None, Ui;
    Palette, "workbench.commands.palette", Some("ctrl-shift-p"), Ui;
    QuickOpen, "workbench.commands.quick", Some("ctrl-p"), Files;
    RecentFiles, "workbench.commands.recent_files", None, Files;
    RecentFolders, "workbench.commands.recent_folders", Some("ctrl-r"), Files;
    AddFolderToProject, "workbench.commands.add_folder_to_project", None, Files;
    CloseFolder, "workbench.commands.close_folder", None, Files;
    ImportPreferences, "settings.transfer.import", None, Ui;
    ExportPreferences, "settings.transfer.export", None, Ui;
    ToggleVim, "workbench.commands.toggle_vim", None, Edit;
    QuickTabs, "workbench.commands.tabs", None, Files;
    Symbols, "workbench.commands.symbols", Some("ctrl-shift-o"), Files;
    Back, "workbench.commands.back", Some("alt-left"), Files;
    Forward, "workbench.commands.forward", Some("alt-right"), Files;
    SearchFiles, "workbench.commands.search_files", Some("ctrl-shift-f"), Files;
    ReplaceFiles, "workbench.commands.replace_files", Some("ctrl-alt-h"), Files;
    NextResult, "workbench.commands.next_result", Some("f4"), Files;
    PreviousResult, "workbench.commands.previous_result", Some("shift-f4"), Files;
    ReplaceHere, "workbench.commands.replace_here", None, Edit;
    ReplaceMatches, "workbench.commands.replace_matches", None, Edit;
    ShowOutline, "workbench.commands.show_outline", None, Ui;
    FindNext, "workbench.commands.find_next", Some("f3"), Edit;
    FindPrevious, "workbench.commands.find_previous", Some("shift-f3"), Edit;
    FormatSelection, "workbench.commands.format_selection", Some("ctrl-k ctrl-f"), Edit;
    ToggleBookmark, "workbench.commands.toggle_bookmark", Some("ctrl-f2"), Edit;
    NextBookmark, "workbench.commands.next_bookmark", Some("f2"), Edit;
    PreviousBookmark, "workbench.commands.previous_bookmark", Some("shift-f2"), Edit;
    Bookmarks, "workbench.commands.bookmarks", Some("ctrl-k b"), Edit;
    ZoomIn, "workbench.commands.font_bigger", Some("ctrl-="), Ui;
    ZoomOut, "workbench.commands.font_smaller", Some("ctrl--"), Ui;
    ZoomReset, "workbench.commands.font_default", Some("ctrl-0"), Ui;
    WordWrap, "workbench.commands.wrap", Some("alt-z"), Ui;
    LineNumbers, "workbench.commands.numbers", None, Ui;
    Whitespace, "workbench.commands.show_whitespace", None, Ui;
    Minimap, "workbench.commands.show_minimap", None, Ui;
    Appearance, "workbench.commands.appearance", Some("ctrl-k ctrl-t"), Ui;
    EditorSettings, "workbench.commands.editor_settings", None, Ui;
    Shortcuts, "workbench.commands.shortcuts", Some("ctrl-k ctrl-s"), Ui;
    NewUntitledFile, "workbench.commands.new", Some("ctrl-n"), Files;
    OpenFolder, "settings.shortcuts.open_folder", Some("ctrl-k ctrl-o"), Files;
    OpenFile, "settings.shortcuts.open_file", Some("ctrl-o"), Files;
    SaveFile, "settings.shortcuts.save_current_file", Some("ctrl-s"), Files;
    SaveAs, "settings.shortcuts.save_as", Some("ctrl-alt-s"), Files;
    SaveAllFiles, "settings.shortcuts.save_all_files", Some("ctrl-shift-s"), Files;
    ReloadFile, "settings.shortcuts.reload_file", Some("ctrl-shift-r"), Files;
    FindInEditor, "settings.shortcuts.find_in_file", Some("ctrl-f"), Edit;
    ReplaceInEditor, "settings.shortcuts.replace_in_file", Some("ctrl-h"), Edit;
    GoToLine, "settings.shortcuts.go_to_line", Some("ctrl-g"), Edit;
    FormatDocument, "settings.shortcuts.format_document", Some("shift-alt-f"), Edit;
    PasteAsPlainText, "workbench.commands.plain_paste", Some("ctrl-shift-alt-v"), Edit;
    ToggleReadOnly, "settings.shortcuts.toggle_tab_read_only", Some("ctrl-alt-r"), Edit;
    ToggleAllReadOnly, "workbench.commands.toggle_all_readonly", None, Edit;
    OpenGitPanel, "settings.shortcuts.open_git_sidebar", Some("ctrl-shift-g"), Git;
    OpenCmakeProject, "settings.shortcuts.toggle_cmake_sidebar", Some("ctrl-shift-m"), Build;
    BuildProject, "settings.shortcuts.build_current_target", Some("ctrl-shift-b"), Build;
    OpenProblemsPanel, "settings.shortcuts.open_diagnostics_panel", Some("ctrl-shift-d"), Build;
    ToggleBreakpoint, "workbench.commands.breakpoint", Some("f9"), Build;
    NextDiagnostic, "settings.shortcuts.next_diagnostic", Some("f8"), Build;
    PrevDiagnostic, "settings.shortcuts.previous_diagnostic", Some("shift-f8"), Build;
    TriggerLspCompletion, "settings.shortcuts.trigger_completion", Some("alt-/"), Lsp;
    TriggerLspHover, "settings.shortcuts.show_hover_docs", Some("ctrl-shift-h"), Lsp;
    TriggerLspDefinition, "settings.shortcuts.go_to_definition", Some("f12"), Lsp;
    FindReferences, "workbench.commands.references", Some("shift-f12"), Lsp;
    OpenCodeGraph, "code_graph.open_project", None, Lsp;
    ShowCallHierarchy, "code_graph.show_calls", None, Lsp;
    OpenLspPanel, "settings.shortcuts.open_lsp_status", Some("ctrl-shift-y"), Lsp;
    RestartLsp, "workbench.commands.restart_lsp", None, Lsp;
    StopLsp, "workbench.commands.stop_lsp", None, Lsp;
    OpenToolSettings, "settings.shortcuts.toggle_settings", Some("ctrl-,"), Ui;
    ToggleSidebar, "settings.shortcuts.toggle_sidebar", Some("ctrl-b"), Ui;
    ToggleBottomPanel, "settings.shortcuts.toggle_bottom_terminal", Some("ctrl-j"), Ui;
    OpenSerialPanel, "workbench.commands.serial", Some("ctrl-shift-u"), Ui;
    ToggleTerminal, "settings.shortcuts.toggle_integrated_terminal", Some("ctrl-`"), Term;
    NewTerminalTab, "settings.shortcuts.new_terminal_tab", Some("ctrl-shift-`"), Term;
}

impl Command {
    fn opens_settings(self) -> bool {
        matches!(
            self,
            Self::OpenToolSettings | Self::Appearance | Self::EditorSettings | Self::Shortcuts
        )
    }

    pub(super) fn action(self) -> Box<dyn Action> {
        match self {
            Self::NewUntitledFile => Box::new(NewUntitledFile),
            Self::OpenFolder => Box::new(OpenFolder),
            Self::OpenFile => Box::new(OpenFile),
            Self::SaveFile => Box::new(SaveFile),
            Self::SaveAs => Box::new(SaveAs),
            Self::SaveAllFiles => Box::new(SaveAllFiles),
            Self::ReloadFile => Box::new(ReloadFile),
            Self::FindInEditor => Box::new(FindInEditor),
            Self::ReplaceInEditor => Box::new(ReplaceInEditor),
            Self::GoToLine => Box::new(GoToLine),
            Self::FormatDocument => Box::new(FormatDocument),
            Self::PasteAsPlainText => Box::new(PasteAsPlainText),
            Self::ToggleReadOnly => Box::new(ToggleReadOnly),
            Self::OpenGitPanel => Box::new(OpenGitPanel),
            Self::OpenCmakeProject => Box::new(OpenCmakeProject),
            Self::BuildProject => Box::new(BuildProject),
            Self::OpenProblemsPanel => Box::new(OpenProblemsPanel),
            Self::ToggleBreakpoint => Box::new(ToggleBreakpoint),
            Self::NextDiagnostic => Box::new(NextDiagnostic),
            Self::PrevDiagnostic => Box::new(PrevDiagnostic),
            Self::TriggerLspCompletion => Box::new(TriggerLspCompletion),
            Self::TriggerLspHover => Box::new(TriggerLspHover),
            Self::TriggerLspDefinition => Box::new(TriggerLspDefinition),
            Self::FindReferences => Box::new(FindReferences),
            Self::OpenCodeGraph => Box::new(OpenCodeGraph),
            Self::ShowCallHierarchy => Box::new(ShowCallHierarchy),
            Self::OpenLspPanel => Box::new(OpenLspPanel),
            Self::RestartLsp => Box::new(RestartLspServer),
            Self::OpenToolSettings => Box::new(OpenToolSettings),
            Self::ToggleSidebar => Box::new(ToggleSidebar),
            Self::ToggleBottomPanel => Box::new(ToggleBottomPanel),
            Self::OpenSerialPanel => Box::new(OpenSerialPanel),
            Self::ToggleTerminal => Box::new(ToggleTerminal),
            Self::NewTerminalTab => Box::new(NewTerminalTab),
            Self::Edit(edit) => edit
                .native_action()
                .unwrap_or_else(|| Box::new(Invoke(self))),
            Self::Pane(PaneCommand::NextTab) => Box::new(NextTab),
            Self::Pane(PaneCommand::PreviousTab) => Box::new(PrevTab),
            Self::Pane(PaneCommand::CloseTab) => Box::new(CloseActiveTab),
            _ => Box::new(Invoke(self)),
        }
    }

    pub(super) fn run(
        self,
        wb: &mut PinaraWorkbench,
        window: &mut Window,
        cx: &mut Context<PinaraWorkbench>,
    ) {
        match self {
            Self::Edit(edit) => edit.run(wb, window, cx),
            Self::Pane(pane) => pane.run(wb, window, cx),
            Self::Palette => wb.open_quick_open(">", window, cx),
            Self::QuickOpen => wb.open_quick_open("", window, cx),
            Self::RecentFiles => wb.open_recent(false, window, cx),
            Self::ImportPreferences => wb.import_preferences(window, cx),
            Self::ExportPreferences => wb.export_preferences(window, cx),
            Self::RecentFolders => wb.open_recent(true, window, cx),
            Self::AddFolderToProject => wb.prompt_add_folder_to_workspace(window, cx),
            Self::CloseFolder => wb.close_workspace(window, cx),
            Self::ToggleVim => {
                wb.update_app_settings(|cfg| cfg.vim_mode = !cfg.vim_mode, window, cx)
            }
            Self::QuickTabs => wb.open_quick_open("#", window, cx),
            Self::Symbols => wb.open_quick_open("@", window, cx),
            Self::Back => wb.navigate_history(false, window, cx),
            Self::Forward => wb.navigate_history(true, window, cx),
            Self::SearchFiles | Self::ReplaceFiles => {
                wb.open_workspace_search(self == Self::ReplaceFiles, window, cx)
            }
            Self::NextResult | Self::PreviousResult => {
                wb.move_workspace_search_result(self == Self::PreviousResult, cx);
                wb.open_selected_workspace_search_result(window, cx);
            }
            Self::ReplaceHere | Self::ReplaceMatches => {
                if !wb.editor_bars.find_open || !wb.editor_bars.replace_open {
                    wb.open_editor_find_bar(true, window, cx);
                } else if self == Self::ReplaceMatches {
                    wb.editor_replace_all(window, cx);
                } else {
                    wb.editor_replace_current(window, cx);
                }
            }
            Self::StopLsp => wb.stop_lsp_server(cx),
            Self::RestartLsp if !wb.settings_ui.config.lsp_module_enabled => {
                wb.open_settings_modal(Some(SettingsPage::LanguageServices), window, cx);
            }
            Self::FindNext => wb.editor_find_next(window, cx),
            Self::FindPrevious => wb.editor_find_previous(window, cx),
            Self::FormatSelection => wb.format_active_selection(window, cx),
            Self::ToggleBookmark => wb.toggle_bookmark(cx),
            Self::NextBookmark => wb.step_bookmark(false, window, cx),
            Self::PreviousBookmark => wb.step_bookmark(true, window, cx),
            Self::Bookmarks => wb.open_bookmarks_modal(cx),
            Self::ZoomIn => wb.zoom_editor(Some(1), window, cx),
            Self::ZoomOut => wb.zoom_editor(Some(-1), window, cx),
            Self::ZoomReset => wb.zoom_editor(None, window, cx),
            Self::WordWrap => wb.update_app_settings(|s| s.word_wrap = !s.word_wrap, window, cx),
            Self::LineNumbers => {
                wb.update_app_settings(|s| s.line_numbers = !s.line_numbers, window, cx)
            }
            Self::Whitespace => {
                wb.update_app_settings(|s| s.render_whitespace = !s.render_whitespace, window, cx)
            }
            Self::Minimap => wb.update_app_settings(|s| s.minimap = !s.minimap, window, cx),
            Self::Appearance => wb.open_settings_modal(Some(SettingsPage::Appearance), window, cx),
            Self::EditorSettings => wb.open_settings_modal(Some(SettingsPage::Editor), window, cx),
            Self::Shortcuts => wb.open_settings_modal(Some(SettingsPage::Shortcuts), window, cx),
            Self::ToggleAllReadOnly => wb.toggle_editor_locks(None, cx),
            Self::SavePlain => {
                if let Some(id) = wb.active_tab_id_live() {
                    wb.save_document(id, false, window, cx);
                }
            }
            Self::Language => wb.open_quick_open("%", window, cx),
            Self::OpenExitDrafts => wb.open_exit_drafts(window, cx),
            Self::ToLf => {
                if let Some(id) = wb.active_tab_id_live() {
                    wb.set_tab_line_ending(id, LineEnding::Lf, cx);
                }
            }
            Self::ToCrLf => {
                if let Some(id) = wb.active_tab_id_live() {
                    wb.set_tab_line_ending(id, LineEnding::CrLf, cx);
                }
            }
            Self::ClearBookmarks => wb.clear_all_bookmarks(cx),
            Self::SearchAll => wb.editor_find_select_all(window, cx),
            Self::HighlightKeyword => wb.toggle_keyword_highlight(cx),
            Self::ClearHighlights => wb.clear_keyword_highlight(cx),
            Self::MatchingLines => wb.toggle_matching_lines(window, cx),
            Self::MatchCase => wb.editor_find_toggle_case(cx),
            Self::MatchWord => wb.editor_find_toggle_word(cx),
            Self::MatchRegex => wb.editor_find_toggle_regex(cx),
            Self::MatchSelection => wb.editor_find_toggle_selection(cx),
            Self::CompareSaved => {
                if let Some(id) = wb.active_tab_id_live() {
                    wb.compare_tab_with_disk(id, window, cx);
                }
            }
            Self::CompareClipboard => wb.compare_clipboard(window, cx),
            Self::ToggleDiffMode => {
                wb.update_app_settings(|cfg| cfg.diff_inline = !cfg.diff_inline, window, cx)
            }
            Self::NextChange => wb.step_comparison(false, window, cx),
            Self::PreviousChange => wb.step_comparison(true, window, cx),
            Self::RestoreChange => wb.restore_comparison_hunk(window, cx),
            Self::CloseComparison => {
                if let Some(id) = wb.active_tab_id_live() {
                    if wb.tabs.get(&id).is_some_and(|t| t.git_diff.is_some()) {
                        wb.request_close_tab(id, window, cx);
                    } else if let Some(tab) = wb.tabs.get_mut(&id) {
                        tab.set_comparison(None);
                        cx.notify();
                    }
                }
            }
            Self::CodeRef => wb.copy_active_code_reference(cx),
            Self::CodeRefAbsolute => wb.copy_code_reference(true, cx),
            Self::History => wb.show_active_selection_history(window, cx),
            Self::Blame => wb.toggle_active_git_blame(window, cx),
            Self::ToggleMarkdown => wb.toggle_markdown_preview(cx),
            Self::ToggleTable => {
                wb.update_app_settings(|cfg| cfg.align_delimited = !cfg.align_delimited, window, cx)
            }
            Self::FilesView | Self::ShowOutline => {
                wb.sidebar_visible = true;
                wb.sidebar_view = SidebarView::Files;
                if self == Self::ShowOutline {
                    if !wb.settings_ui.config.show_outline {
                        wb.update_app_settings(|s| s.show_outline = true, window, cx);
                    }
                    wb.outline_panel.expanded = true;
                    wb.sync_active_outline(cx);
                }
                cx.notify();
            }
            Self::Fullscreen => window.toggle_fullscreen(),
            Self::ToggleStatus => {
                wb.update_app_settings(|s| s.show_status_bar = !s.show_status_bar, window, cx)
            }
            Self::ToggleSticky => {
                wb.update_app_settings(|s| s.sticky_scroll = !s.sticky_scroll, window, cx)
            }
            Self::ZoomUiIn => wb.update_app_settings(
                |s| s.ui_zoom_percent = s.ui_zoom_percent.saturating_add(10),
                window,
                cx,
            ),
            Self::ZoomUiOut => wb.update_app_settings(
                |s| s.ui_zoom_percent = s.ui_zoom_percent.saturating_sub(10),
                window,
                cx,
            ),
            Self::ZoomUiReset => wb.update_app_settings(|s| s.ui_zoom_percent = 100, window, cx),
            Self::ModeSystem => wb.update_app_settings(
                |s| s.theme = pinara_core::AppThemePreference::System,
                window,
                cx,
            ),
            Self::ModeLight => wb.update_app_settings(
                |s| s.theme = pinara_core::AppThemePreference::Light,
                window,
                cx,
            ),
            Self::ModeDark => wb.update_app_settings(
                |s| s.theme = pinara_core::AppThemePreference::Dark,
                window,
                cx,
            ),
            _ => window.dispatch_action(self.action(), cx),
        }
    }

    pub(super) fn menu_item(self) -> PopupMenuItem {
        PopupMenuItem::new(self.label()).action(self.action())
    }
}

pub(super) fn invoke(
    wb: &mut PinaraWorkbench,
    action: &Invoke,
    window: &mut Window,
    cx: &mut Context<PinaraWorkbench>,
) {
    if !wb.workbench_modal_open() || (wb.settings_ui.open && action.0.opens_settings()) {
        action.0.run(wb, window, cx);
    }
}

pub(super) fn bind(cx: &mut App) {
    edit_commands::init(cx);
    install(&Default::default(), cx);
}

pub(crate) fn display_key(stroke: &str) -> String {
    stroke
        .split(' ')
        .map(|chord| {
            let mut key = chord;
            let mut label = String::new();
            while let Some((modifier, rest)) =
                key.split_once('-').filter(|(prefix, _)| !prefix.is_empty())
            {
                label.push_str(match modifier {
                    "ctrl" => "Ctrl+",
                    "alt" => "Alt+",
                    "shift" => "Shift+",
                    _ => modifier,
                });
                key = rest;
            }
            match key {
                "pageup" => label.push_str("PageUp"),
                "pagedown" => label.push_str("PageDown"),
                _ => {
                    let mut chars = key.chars();
                    if let Some(first) = chars.next() {
                        label.push(first.to_ascii_uppercase());
                        label.push_str(chars.as_str());
                    }
                }
            }
            label
        })
        .collect::<Vec<_>>()
        .join(" ")
}

impl PinaraWorkbench {
    pub(super) fn toggle_markdown_preview(&mut self, cx: &mut Context<Self>) {
        if let Some(tab) = self.active_tab_mut()
            && tab.editor.language_id() == "markdown"
            && tab.disk_snapshot.is_none()
        {
            tab.markdown_preview = tab.markdown_preview.is_none().then(Default::default);
            cx.notify();
        }
    }

    fn compare_clipboard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab_mut() else {
            return;
        };
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            self.report_warning(tr!("workbench.commands.clip_empty").to_owned());
            cx.notify();
            return;
        };
        let mut snapshot = EditorAdapter::new_with_text(
            text.replace("\r\n", "\n"),
            Some(&tab.meta.path),
            window,
            cx,
        );
        snapshot.set_language_by_id(tab.editor.language_id(), cx);
        snapshot.apply_settings(&self.settings_ui.config, window, cx);
        if let Some(id) = self.active_tab_id_live() {
            self.promote_pane_preview(id);
            if let Some(tab) = self.tabs.get_mut(&id) {
                tab.set_comparison(Some((
                    snapshot,
                    tr!("workbench.commands.clip_source").to_owned(),
                )));
            }
        }
        cx.notify();
    }

    fn open_workspace_search(
        &mut self,
        replace: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sidebar_visible = true;
        self.sidebar_view = SidebarView::Search;
        let input = if replace && !self.workspace_search.input.read(cx).value().is_empty() {
            &self.workspace_search.replacement_input
        } else {
            &self.workspace_search.input
        };
        input.update(cx, |i, cx| i.focus(window, cx));
        cx.notify();
    }

    fn toggle_bookmark(&mut self, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab() else { return };
        let path_key = (!tab.meta.is_untitled).then_some(&tab.meta.path_key);
        if self.editor_context.has_bookmark(
            tab.meta.id,
            path_key,
            tab.editor.cursor_position(cx).line + 1,
        ) {
            self.remove_bookmark_at_active_line(cx);
        } else {
            self.add_bookmark_at_active_line(cx);
        }
    }

    fn step_bookmark(&mut self, backward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let bookmarks = &self.editor_context.bookmarks;
        let current = self.active_tab().map(|tab| {
            let key = (!tab.meta.is_untitled).then_some(&tab.meta.path_key);
            (tab.meta.id, key, tab.editor.cursor_position(cx).line + 1)
        });
        let nearest = current.and_then(|(id, key, line)| {
            bookmarks
                .iter()
                .filter(|b| {
                    b.matches_tab(id, key)
                        && if backward {
                            b.line_1based < line
                        } else {
                            b.line_1based > line
                        }
                })
                .min_by_key(|b| b.line_1based.abs_diff(line))
        });
        let target = nearest
            .or_else(|| {
                let start = current
                    .and_then(|(id, key, _)| bookmarks.iter().position(|b| b.matches_tab(id, key)));
                let mut ordered = bookmarks
                    .iter()
                    .cycle()
                    .skip(start.unwrap_or(0))
                    .take(bookmarks.len())
                    .filter(|b| current.is_none_or(|(id, key, _)| !b.matches_tab(id, key)));
                if backward {
                    ordered.last()
                } else {
                    ordered.next()
                }
            })
            .or_else(|| {
                if backward {
                    bookmarks.last()
                } else {
                    bookmarks.first()
                }
            });
        if let Some(target) = target {
            self.jump_to_bookmark(
                target.doc_id,
                target.path.clone(),
                target.line_1based,
                window,
                cx,
            );
        }
    }
}
