mod ai_commit;
mod background;
mod custom_theme;
mod file_preferences;
mod preferences;
mod proxy;
mod shortcuts;

use std::path::PathBuf;

use gpui_kit::base::{Disableable as _, spring};
use gpui_kit::component::{
    ActiveTheme as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    kbd::Kbd,
    menu::{DropdownMenu as _, PopupMenuItem},
    popover::{Popover, PopoverState},
    scroll::ScrollableElement as _,
    switch::Switch,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Anchor, AnyElement, App, AppContext as _, BoxShadow, Context, Entity, Focusable as _,
    FontWeight, Hsla, InteractiveElement as _, IntoElement, KeyDownEvent,
    ListHorizontalSizingBehavior, MouseButton, ParentElement as _, Rems, ScrollStrategy,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription,
    UniformListScrollHandle, Window, black, div, point, px, relative, rems, rgb, uniform_list,
};
use pinara_core::settings::{
    MAX_TERMINAL_LINE_HEIGHT_PERCENT, MIN_TERMINAL_LINE_HEIGHT_PERCENT,
    TERMINAL_LINE_HEIGHT_PERCENT_STEP, TerminalCursorStyle,
};
use pinara_core::{
    AppSettings, AppThemePreference, AutoSaveMode, FORMAT_SETTINGS_LANGUAGES, FORMATTER_DISABLED,
    FormatterTool, InstallTarget, LanguagePreference, MAX_BUILD_PARALLEL_JOBS,
    MAX_EDITOR_FONT_SIZE, MAX_TAB_WIDTH, MAX_TERMINAL_FONT_SIZE, MAX_UI_FONT_SIZE,
    MAX_UI_FONT_WEIGHT, MIN_EDITOR_FONT_SIZE, MIN_TAB_WIDTH, MIN_TERMINAL_FONT_SIZE,
    MIN_UI_FONT_SIZE, MIN_UI_FONT_WEIGHT, ToolKind, TreeSortOrder, UI_FONT_WEIGHT_STEP,
    UnsavedFilesPolicy, resolve_default_shell, shell_commands_equal, tr,
};
use pinara_engine::git::resolve_git_executable;
use pinara_engine::persistence::AppSettingsStore;

use crate::app::{OpenLspPanel, PinaraWorkbench, RestartLspServer};
use crate::icons::PinaraIcon;
use crate::motion;
use crate::panels::quick_install::{render_quick_install_controls, render_quick_install_feedback};
use crate::panels::tools_settings::render_tools_settings_embedded;
use crate::ui::{self, Tag};

mod typography;
use typography::FontTarget;

/// Base dimensions, constrained by the available window area.
const MODAL_WIDTH: f32 = 860.0;
const MODAL_HEIGHT: f32 = 630.0;
const NAV_WIDTH: f32 = 200.0;
const HEADER_HEIGHT: f32 = 52.0;
const CARD_RADIUS: f32 = 12.0;
const INNER_CARD_RADIUS: f32 = CARD_RADIUS - 1.0;
const ROW_RADIUS: f32 = 6.0;
const NAV_ITEM_RADIUS: f32 = 8.0;
const FONT_PICKER_WIDTH: f32 = 264.0;
const FONT_PICKER_MAX_VISIBLE_ROWS: usize = 9;

/// Scales primary settings row/label text (`13px` at default `14px` UI font / `16px` rem baseline)
/// proportionally with `window.rem_size()`.
#[inline]
fn settings_row_text_size() -> Rems {
    rems(13.0 / 16.0)
}

/// Popup width cap for settings dropdowns so long labels ellipsize instead of stretching the menu.
const SELECT_MENU_MAX_WIDTH: f32 = 300.0;

/// Compact settings selector with a bounded label for paths and font names.
fn settings_select_trigger(id: &'static str, label: impl Into<SharedString>) -> Button {
    ui::select_button(id).small().child(
        div()
            .text_size(settings_row_text_size())
            .max_w(px(200.))
            .truncate()
            .child(label.into()),
    )
}

/// Scales the About hero heading (`20px` at default `14px` UI font / `16px` rem baseline)
/// proportionally with `window.rem_size()`.
#[inline]
fn settings_hero_title_size() -> Rems {
    rems(20.0 / 16.0)
}

/// Navigation categories for settings, including Toolchain and Build.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsPage {
    #[default]
    General,
    Appearance,
    Editor,
    Files,
    Format,
    LanguageServices,
    Git,
    Terminal,
    Toolchain,
    Build,
    Modules,
    Shortcuts,
    About,
}

impl SettingsPage {
    pub const ALL: [SettingsPage; 13] = [
        SettingsPage::General,
        SettingsPage::Appearance,
        SettingsPage::Editor,
        SettingsPage::Files,
        SettingsPage::Format,
        SettingsPage::LanguageServices,
        SettingsPage::Git,
        SettingsPage::Terminal,
        SettingsPage::Toolchain,
        SettingsPage::Build,
        SettingsPage::Modules,
        SettingsPage::Shortcuts,
        SettingsPage::About,
    ];

    pub fn is_visible(self, cfg: &AppSettings) -> bool {
        match self {
            Self::Git => cfg.git_enabled,
            Self::Terminal => cfg.terminal_enabled,
            Self::LanguageServices => cfg.lsp_module_enabled,
            Self::Toolchain | Self::Build => cfg.embedded_module_enabled,
            _ => true,
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::General => tr!("settings.general.page_general"),
            Self::Appearance => tr!("settings.general.page_appearance"),
            Self::Editor => tr!("settings.general.page_editor"),
            Self::Files => tr!("settings.general.page_files"),
            Self::Format => tr!("settings.general.page_format"),
            Self::LanguageServices => tr!("settings.general.page_language_services"),
            Self::Git => tr!("settings.general.page_git"),
            Self::Terminal => tr!("settings.general.page_terminal"),
            Self::Toolchain => tr!("settings.general.page_toolchain"),
            Self::Build => tr!("settings.general.page_build"),
            Self::Modules => tr!("settings.general.page_modules"),
            Self::Shortcuts => tr!("settings.general.page_shortcuts"),
            Self::About => tr!("settings.general.page_about"),
        }
    }

    pub fn icon(self) -> PinaraIcon {
        match self {
            Self::General => PinaraIcon::Sliders,
            Self::Appearance => PinaraIcon::Contrast,
            Self::Editor => PinaraIcon::Code,
            Self::Files => PinaraIcon::Files,
            Self::Format => PinaraIcon::Format,
            Self::LanguageServices => PinaraIcon::Lsp,
            Self::Git => PinaraIcon::GitBranch,
            Self::Terminal => PinaraIcon::Terminal,
            Self::Toolchain => PinaraIcon::Wrench,
            Self::Build => PinaraIcon::Build,
            Self::Modules => PinaraIcon::Modules,
            Self::Shortcuts => PinaraIcon::Keyboard,
            Self::About => PinaraIcon::Info,
        }
    }
}

/// Individual setting descriptor used for cross-page search and rendering.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingItem {
    // General
    Language,
    NetworkProxy,
    AutoSave,
    ConfirmCloseDirty,
    OfferExitDrafts,
    TrimTrailingWhitespace,
    InsertFinalNewline,
    StartupView,
    RestoreWorkspace,
    RestoreEditorTabs,
    RememberRecentFiles,
    RememberRecentFolders,
    ShowSidebarOnStartup,
    ShowBottomPanelOnStartup,
    AutoTrustNewWorkspaces,
    WorkspaceTrustDecisions,
    ResetAllSettings,
    TransferPreferences,

    // Appearance
    LightScheme,
    CustomTheme,
    BackgroundImage,
    BackgroundOpacity,
    BackgroundFit,
    DarkScheme,
    UiZoom,
    Animations,
    RememberWindowPosition,
    ThemeMode,
    ThemeCards,
    UiFontFamily,
    UiFontSize,
    UiFontWeight,
    ShowStatusBar,

    // Editor
    EditorFontFamily,
    EditorFontWeight,
    EditorLineHeight,
    EditorFontLigatures,
    EditorItalicComments,
    WheelZoom,
    SmartIndent,
    PairBrackets,
    PairQuotes,
    VimMode,
    VimClipboard,
    DragEdit,
    PairCjk,
    Minimap,
    BracketGuides,
    HorizontalBracketGuides,
    SmoothScroll,
    HighlightBrackets,
    StickyScroll,
    ColorPreview,
    InlineDiagnostics,
    DiffInline,
    AlignDelimited,
    DiffCollapseUnchanged,
    PreviewTabs,
    ShowDirtyIndicator,
    EditorRulers,
    RenderLineEndings,
    EditorCursorStyle,
    CursorMotion,
    FullTabNames,
    CloseTabOnDoubleClick,
    NewFileOnDoubleClick,
    MaxTabs,
    EditorFontSize,
    TabWidth,
    InsertSpaces,
    LineNumbers,
    RelativeLineNumbers,
    IndentGuides,
    CodeFolding,
    ScrollBeyondLastLine,
    WordWrap,
    RenderWhitespace,
    CursorBlinking,
    DefaultNewFileLanguage,
    DetectLanguageOnPaste,

    // Files
    CompactFolders,
    ShowHiddenAndIgnored,
    TreeIndentGuides,
    TreeFullNameOnHover,
    ShowFileDetails,
    TreeExcludePatterns,
    CopyPathSeparator,
    CopyRelativePathSeparator,
    AutoReveal,
    ShowOutline,
    ShowTreeFileCounts,
    TreeSortOrder,

    // Format
    FormatOnSave,

    // Git
    GitDetectedExecutable,
    GitAiCommit,
    GitShowTreeStatus,
    GitStagingArea,
    GitShowLineCounts,
    GitLogInEditor,
    GitConfirmCommitAll,

    // Terminal
    TerminalDefaultShell,
    TerminalFontFamily,
    TerminalFontWeight,
    TerminalFontLigatures,
    TerminalFontSize,
    TerminalLineHeight,
    TerminalCursorStyle,
    TerminalCopyOnSelect,
    TerminalRightClickMenu,

    // Modules
    ModuleGit,
    ModuleTerminal,
    ModuleLsp,
    ModuleEmbedded,

    // Build
    UnsavedFilesPolicy,
    BuildParallelJobs,
    BuildAutoScroll,
    BuildErrorsOnly,
    BuildFlashSuccess,
    OpenCmakeProjectEntry,

    // Language Services
    LspAutoStart,
    LspStatusSummary,
    LspActions,
}

impl SettingItem {
    pub const SEARCHABLE: &'static [SettingItem] = &[
        Self::Language,
        Self::NetworkProxy,
        Self::AutoSave,
        Self::ConfirmCloseDirty,
        Self::OfferExitDrafts,
        Self::TrimTrailingWhitespace,
        Self::InsertFinalNewline,
        Self::StartupView,
        Self::RestoreWorkspace,
        Self::RestoreEditorTabs,
        Self::RememberRecentFiles,
        Self::RememberRecentFolders,
        Self::ShowSidebarOnStartup,
        Self::ShowBottomPanelOnStartup,
        Self::AutoTrustNewWorkspaces,
        Self::WorkspaceTrustDecisions,
        Self::ResetAllSettings,
        Self::TransferPreferences,
        Self::LightScheme,
        Self::CustomTheme,
        Self::BackgroundImage,
        Self::BackgroundOpacity,
        Self::BackgroundFit,
        Self::DarkScheme,
        Self::UiZoom,
        Self::Animations,
        Self::RememberWindowPosition,
        Self::ThemeMode,
        Self::UiFontFamily,
        Self::UiFontSize,
        Self::UiFontWeight,
        Self::ShowStatusBar,
        Self::EditorFontFamily,
        Self::EditorFontWeight,
        Self::EditorLineHeight,
        Self::EditorFontLigatures,
        Self::EditorItalicComments,
        Self::WheelZoom,
        Self::SmartIndent,
        Self::PairBrackets,
        Self::PairQuotes,
        Self::VimMode,
        Self::VimClipboard,
        Self::DragEdit,
        Self::PairCjk,
        Self::Minimap,
        Self::BracketGuides,
        Self::HorizontalBracketGuides,
        Self::SmoothScroll,
        Self::HighlightBrackets,
        Self::StickyScroll,
        Self::ColorPreview,
        Self::InlineDiagnostics,
        Self::DiffInline,
        Self::AlignDelimited,
        Self::DiffCollapseUnchanged,
        Self::PreviewTabs,
        Self::ShowDirtyIndicator,
        Self::EditorRulers,
        Self::RenderLineEndings,
        Self::EditorCursorStyle,
        Self::CursorMotion,
        Self::FullTabNames,
        Self::CloseTabOnDoubleClick,
        Self::NewFileOnDoubleClick,
        Self::MaxTabs,
        Self::EditorFontSize,
        Self::TabWidth,
        Self::InsertSpaces,
        Self::LineNumbers,
        Self::RelativeLineNumbers,
        Self::IndentGuides,
        Self::CodeFolding,
        Self::ScrollBeyondLastLine,
        Self::WordWrap,
        Self::RenderWhitespace,
        Self::CursorBlinking,
        Self::DefaultNewFileLanguage,
        Self::DetectLanguageOnPaste,
        Self::CompactFolders,
        Self::ShowHiddenAndIgnored,
        Self::TreeIndentGuides,
        Self::TreeFullNameOnHover,
        Self::ShowFileDetails,
        Self::TreeExcludePatterns,
        Self::CopyPathSeparator,
        Self::CopyRelativePathSeparator,
        Self::AutoReveal,
        Self::ShowOutline,
        Self::ShowTreeFileCounts,
        Self::TreeSortOrder,
        Self::FormatOnSave,
        Self::GitDetectedExecutable,
        Self::GitAiCommit,
        Self::GitShowTreeStatus,
        Self::GitStagingArea,
        Self::GitShowLineCounts,
        Self::GitLogInEditor,
        Self::GitConfirmCommitAll,
        Self::TerminalDefaultShell,
        Self::TerminalFontFamily,
        Self::TerminalFontWeight,
        Self::TerminalFontLigatures,
        Self::TerminalFontSize,
        Self::TerminalLineHeight,
        Self::TerminalCursorStyle,
        Self::TerminalCopyOnSelect,
        Self::TerminalRightClickMenu,
        Self::ModuleGit,
        Self::ModuleTerminal,
        Self::ModuleLsp,
        Self::ModuleEmbedded,
        Self::UnsavedFilesPolicy,
        Self::BuildParallelJobs,
        Self::BuildAutoScroll,
        Self::BuildErrorsOnly,
        Self::BuildFlashSuccess,
        Self::OpenCmakeProjectEntry,
        Self::LspAutoStart,
        Self::LspStatusSummary,
    ];

    pub fn page(self) -> SettingsPage {
        match self {
            Self::StartupView
            | Self::RestoreWorkspace
            | Self::RestoreEditorTabs
            | Self::RememberRecentFiles
            | Self::RememberRecentFolders => SettingsPage::General,
            Self::CustomTheme
            | Self::BackgroundImage
            | Self::BackgroundOpacity
            | Self::BackgroundFit => SettingsPage::Appearance,
            Self::LightScheme
            | Self::DarkScheme
            | Self::UiZoom
            | Self::Animations
            | Self::RememberWindowPosition => SettingsPage::Appearance,
            Self::BracketGuides
            | Self::HorizontalBracketGuides
            | Self::SmoothScroll
            | Self::CursorMotion
            | Self::HighlightBrackets
            | Self::StickyScroll
            | Self::ColorPreview
            | Self::InlineDiagnostics
            | Self::PreviewTabs
            | Self::ShowDirtyIndicator => SettingsPage::Editor,
            Self::DiffInline
            | Self::DiffCollapseUnchanged
            | Self::DragEdit
            | Self::AlignDelimited => SettingsPage::Editor,
            Self::EditorFontFamily
            | Self::EditorFontWeight
            | Self::EditorLineHeight
            | Self::EditorFontLigatures
            | Self::EditorItalicComments
            | Self::WheelZoom
            | Self::SmartIndent
            | Self::VimMode
            | Self::VimClipboard
            | Self::PairBrackets
            | Self::PairQuotes
            | Self::PairCjk
            | Self::Minimap
            | Self::EditorRulers
            | Self::RenderLineEndings
            | Self::EditorCursorStyle
            | Self::FullTabNames
            | Self::CloseTabOnDoubleClick
            | Self::NewFileOnDoubleClick
            | Self::MaxTabs => SettingsPage::Editor,
            Self::TerminalFontFamily | Self::TerminalFontWeight | Self::TerminalFontLigatures => {
                SettingsPage::Terminal
            }
            Self::Language
            | Self::NetworkProxy
            | Self::AutoSave
            | Self::ConfirmCloseDirty
            | Self::OfferExitDrafts
            | Self::ShowSidebarOnStartup
            | Self::ShowBottomPanelOnStartup
            | Self::AutoTrustNewWorkspaces
            | Self::WorkspaceTrustDecisions
            | Self::TransferPreferences
            | Self::ResetAllSettings => SettingsPage::General,
            Self::ThemeMode
            | Self::ThemeCards
            | Self::UiFontFamily
            | Self::UiFontSize
            | Self::UiFontWeight
            | Self::ShowStatusBar => SettingsPage::Appearance,
            Self::EditorFontSize
            | Self::TabWidth
            | Self::InsertSpaces
            | Self::LineNumbers
            | Self::RelativeLineNumbers
            | Self::IndentGuides
            | Self::CodeFolding
            | Self::ScrollBeyondLastLine
            | Self::WordWrap
            | Self::RenderWhitespace
            | Self::CursorBlinking
            | Self::DetectLanguageOnPaste
            | Self::DefaultNewFileLanguage => SettingsPage::Editor,
            Self::CompactFolders
            | Self::TreeIndentGuides
            | Self::TreeFullNameOnHover
            | Self::ShowFileDetails
            | Self::TreeExcludePatterns
            | Self::CopyPathSeparator
            | Self::CopyRelativePathSeparator
            | Self::ShowHiddenAndIgnored
            | Self::AutoReveal
            | Self::ShowOutline
            | Self::ShowTreeFileCounts
            | Self::TreeSortOrder => SettingsPage::Files,
            Self::TrimTrailingWhitespace | Self::InsertFinalNewline | Self::FormatOnSave => {
                SettingsPage::Format
            }
            Self::GitDetectedExecutable
            | Self::GitAiCommit
            | Self::GitShowTreeStatus
            | Self::GitStagingArea
            | Self::GitShowLineCounts
            | Self::GitLogInEditor
            | Self::GitConfirmCommitAll => SettingsPage::Git,
            Self::TerminalDefaultShell
            | Self::TerminalFontSize
            | Self::TerminalLineHeight
            | Self::TerminalCursorStyle
            | Self::TerminalCopyOnSelect
            | Self::TerminalRightClickMenu => SettingsPage::Terminal,
            Self::ModuleGit | Self::ModuleTerminal | Self::ModuleLsp | Self::ModuleEmbedded => {
                SettingsPage::Modules
            }
            Self::UnsavedFilesPolicy
            | Self::BuildParallelJobs
            | Self::BuildAutoScroll
            | Self::BuildErrorsOnly
            | Self::BuildFlashSuccess
            | Self::OpenCmakeProjectEntry => SettingsPage::Build,
            Self::LspAutoStart | Self::LspStatusSummary | Self::LspActions => {
                SettingsPage::LanguageServices
            }
        }
    }

    pub fn group_title(self) -> &'static str {
        match self {
            Self::StartupView
            | Self::RestoreWorkspace
            | Self::RestoreEditorTabs
            | Self::RememberRecentFiles
            | Self::RememberRecentFolders => tr!("settings.general.group_workbench_startup"),
            Self::BackgroundImage | Self::BackgroundOpacity | Self::BackgroundFit => {
                tr!("settings.preferences.background")
            }
            Self::CustomTheme | Self::LightScheme | Self::DarkScheme => {
                tr!("settings.general.group_theme")
            }
            Self::UiZoom | Self::Animations | Self::RememberWindowPosition => {
                tr!("settings.general.group_interface")
            }
            Self::EditorFontFamily
            | Self::EditorFontWeight
            | Self::EditorLineHeight
            | Self::EditorFontLigatures
            | Self::EditorItalicComments
            | Self::WheelZoom
            | Self::TerminalFontFamily
            | Self::TerminalFontWeight
            | Self::TerminalFontLigatures => tr!("settings.general.group_font"),
            Self::SmartIndent => tr!("settings.preferences.indent"),
            Self::PairBrackets | Self::PairQuotes | Self::PairCjk => {
                tr!("settings.preferences.pairs")
            }
            Self::VimMode | Self::VimClipboard | Self::DragEdit => {
                tr!("settings.preferences.input_mode")
            }
            Self::SmoothScroll | Self::Minimap | Self::EditorRulers => {
                tr!("settings.general.group_display")
            }
            Self::BracketGuides
            | Self::HorizontalBracketGuides
            | Self::HighlightBrackets
            | Self::StickyScroll
            | Self::ColorPreview
            | Self::InlineDiagnostics => tr!("settings.preferences.reading"),
            Self::PreviewTabs | Self::ShowDirtyIndicator => tr!("settings.preferences.tabs"),
            Self::RenderLineEndings | Self::AlignDelimited => tr!("settings.general.group_text"),
            Self::DiffInline | Self::DiffCollapseUnchanged => tr!("settings.preferences.diff"),
            Self::EditorCursorStyle | Self::CursorMotion => tr!("settings.general.group_cursor"),
            Self::FullTabNames
            | Self::CloseTabOnDoubleClick
            | Self::NewFileOnDoubleClick
            | Self::MaxTabs => tr!("settings.preferences.tabs"),
            Self::Language => tr!("settings.general.group_language"),
            Self::NetworkProxy => tr!("settings.general.group_network"),
            Self::AutoSave | Self::ConfirmCloseDirty | Self::OfferExitDrafts => {
                tr!("settings.general.group_save_and_exit")
            }
            Self::ShowSidebarOnStartup | Self::ShowBottomPanelOnStartup => {
                tr!("settings.general.group_workbench_startup")
            }
            Self::AutoTrustNewWorkspaces | Self::WorkspaceTrustDecisions => {
                tr!("settings.general.group_workspace_trust")
            }
            Self::TransferPreferences | Self::ResetAllSettings => {
                tr!("settings.general.group_settings_file")
            }
            Self::ThemeMode | Self::ThemeCards => tr!("settings.general.group_theme"),
            Self::UiFontFamily | Self::UiFontSize | Self::UiFontWeight => {
                tr!("settings.general.group_font")
            }
            Self::ShowStatusBar => tr!("settings.general.group_interface"),
            Self::EditorFontSize => tr!("settings.general.group_font"),
            Self::TabWidth | Self::InsertSpaces => tr!("settings.preferences.indent"),
            Self::LineNumbers
            | Self::RelativeLineNumbers
            | Self::IndentGuides
            | Self::CodeFolding
            | Self::ScrollBeyondLastLine => tr!("settings.general.group_display"),
            Self::WordWrap | Self::RenderWhitespace => tr!("settings.general.group_text"),
            Self::CursorBlinking => tr!("settings.general.group_cursor"),
            Self::DetectLanguageOnPaste | Self::DefaultNewFileLanguage => {
                tr!("settings.general.group_new_file")
            }
            Self::CompactFolders
            | Self::TreeIndentGuides
            | Self::TreeFullNameOnHover
            | Self::ShowFileDetails
            | Self::TreeExcludePatterns
            | Self::CopyPathSeparator
            | Self::CopyRelativePathSeparator
            | Self::ShowHiddenAndIgnored
            | Self::AutoReveal
            | Self::ShowOutline
            | Self::ShowTreeFileCounts
            | Self::TreeSortOrder => tr!("settings.general.group_sidebar_and_tree"),
            Self::TrimTrailingWhitespace | Self::InsertFinalNewline | Self::FormatOnSave => {
                tr!("settings.general.group_on_save")
            }
            Self::GitDetectedExecutable => tr!("settings.general.group_git_env"),
            Self::GitAiCommit => tr!("git.panel.ai_title"),
            Self::GitShowTreeStatus
            | Self::GitStagingArea
            | Self::GitShowLineCounts
            | Self::GitLogInEditor
            | Self::GitConfirmCommitAll => tr!("settings.general.group_git_workflow"),
            Self::TerminalDefaultShell => tr!("settings.general.group_shell"),
            Self::TerminalFontSize
            | Self::TerminalLineHeight
            | Self::TerminalCursorStyle
            | Self::TerminalCopyOnSelect
            | Self::TerminalRightClickMenu => {
                tr!("settings.general.group_display_and_interaction")
            }
            Self::ModuleGit | Self::ModuleTerminal | Self::ModuleLsp | Self::ModuleEmbedded => {
                tr!("settings.general.group_optional_modules")
            }
            Self::UnsavedFilesPolicy | Self::BuildParallelJobs => {
                tr!("settings.general.group_build_behavior")
            }
            Self::BuildAutoScroll | Self::BuildErrorsOnly | Self::BuildFlashSuccess => {
                tr!("settings.general.group_build_output")
            }
            Self::OpenCmakeProjectEntry => tr!("settings.general.group_cmake_project"),
            Self::LspAutoStart | Self::LspStatusSummary | Self::LspActions => {
                tr!("settings.general.group_clangd_lsp")
            }
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::StartupView => tr!("settings.preferences.startup_view"),
            Self::RestoreWorkspace => tr!("settings.preferences.restore_workspace"),
            Self::RestoreEditorTabs => tr!("settings.preferences.restore_editor_tabs"),
            Self::RememberRecentFiles => tr!("settings.preferences.remember_recent_files"),
            Self::RememberRecentFolders => tr!("settings.preferences.remember_recent_folders"),
            Self::VimMode => tr!("settings.preferences.vim_mode"),
            Self::VimClipboard => tr!("settings.preferences.vim_clipboard"),
            Self::DragEdit => tr!("settings.preferences.drag_edit"),
            Self::TreeIndentGuides => tr!("settings.preferences.tree_indent_guides"),
            Self::TreeFullNameOnHover => tr!("settings.preferences.tree_full_name_on_hover"),
            Self::ShowFileDetails => tr!("settings.preferences.show_file_details"),
            Self::TreeExcludePatterns => tr!("settings.preferences.tree_exclude_patterns"),
            Self::CopyPathSeparator => tr!("settings.preferences.copy_path_separator"),
            Self::CopyRelativePathSeparator => {
                tr!("settings.preferences.copy_relative_path_separator")
            }
            Self::CustomTheme => tr!("settings.preferences.custom_theme"),
            Self::BackgroundImage => tr!("settings.preferences.background_image"),
            Self::BackgroundOpacity => tr!("settings.preferences.background_opacity"),
            Self::BackgroundFit => tr!("settings.preferences.background_fit"),
            Self::LightScheme => tr!("settings.preferences.light_scheme"),
            Self::DarkScheme => tr!("settings.preferences.dark_scheme"),
            Self::UiZoom => tr!("settings.preferences.ui_zoom"),
            Self::Animations => tr!("settings.preferences.animations"),
            Self::RememberWindowPosition => tr!("settings.preferences.remember_window_position"),
            Self::EditorFontFamily => tr!("settings.preferences.editor_font_family"),
            Self::EditorFontWeight => tr!("settings.preferences.editor_font_weight"),
            Self::EditorLineHeight => tr!("settings.preferences.editor_line_height"),
            Self::EditorFontLigatures => tr!("settings.preferences.editor_font_ligatures"),
            Self::EditorItalicComments => tr!("settings.preferences.editor_italic_comments"),
            Self::WheelZoom => tr!("settings.preferences.wheel_zoom"),
            Self::SmartIndent => tr!("settings.preferences.smart_indent"),
            Self::PairBrackets => tr!("settings.preferences.pair_brackets"),
            Self::PairQuotes => tr!("settings.preferences.pair_quotes"),
            Self::PairCjk => tr!("settings.preferences.pair_cjk"),
            Self::Minimap => tr!("settings.preferences.minimap"),
            Self::BracketGuides => tr!("settings.preferences.bracket_guides"),
            Self::HorizontalBracketGuides => tr!("settings.preferences.horizontal_bracket_guides"),
            Self::SmoothScroll => tr!("settings.preferences.smooth_scroll"),
            Self::CursorMotion => tr!("settings.preferences.cursor_motion"),
            Self::HighlightBrackets => tr!("settings.preferences.highlight_brackets"),
            Self::StickyScroll => tr!("settings.preferences.sticky_scroll"),
            Self::ColorPreview => tr!("settings.preferences.color_preview"),
            Self::InlineDiagnostics => tr!("settings.preferences.inline_diagnostics"),
            Self::DiffInline => tr!("settings.preferences.diff_inline"),
            Self::AlignDelimited => tr!("settings.preferences.align_delimited"),
            Self::DiffCollapseUnchanged => tr!("settings.preferences.diff_collapse_unchanged"),
            Self::PreviewTabs => tr!("settings.preferences.preview_tabs"),
            Self::ShowDirtyIndicator => tr!("settings.preferences.show_dirty_indicator"),
            Self::EditorRulers => tr!("settings.preferences.editor_rulers"),
            Self::RenderLineEndings => tr!("settings.preferences.render_line_endings"),
            Self::EditorCursorStyle => tr!("settings.preferences.editor_cursor_style"),
            Self::FullTabNames => tr!("settings.preferences.full_tab_names"),
            Self::CloseTabOnDoubleClick => tr!("settings.preferences.close_tab_on_double_click"),
            Self::NewFileOnDoubleClick => tr!("settings.preferences.new_file_on_double_click"),
            Self::MaxTabs => tr!("settings.preferences.max_tabs"),
            Self::TerminalFontFamily => tr!("settings.preferences.terminal_font_family"),
            Self::TerminalFontWeight => tr!("settings.preferences.terminal_font_weight"),
            Self::TerminalFontLigatures => tr!("settings.preferences.terminal_font_ligatures"),
            Self::Language => tr!("settings.general.item_language_label"),
            Self::NetworkProxy => tr!("settings.general.item_proxy_label"),
            Self::AutoSave => tr!("settings.general.item_auto_save_label"),
            Self::ConfirmCloseDirty => tr!("settings.general.item_confirm_close_dirty_label"),
            Self::OfferExitDrafts => tr!("settings.preferences.offer_exit_drafts"),
            Self::TrimTrailingWhitespace => tr!("settings.general.item_trim_trailing_ws_label"),
            Self::InsertFinalNewline => tr!("settings.general.item_insert_final_newline_label"),
            Self::ShowSidebarOnStartup => tr!("settings.general.item_show_sidebar_startup_label"),
            Self::ShowBottomPanelOnStartup => {
                tr!("settings.general.item_show_bottom_startup_label")
            }
            Self::AutoTrustNewWorkspaces => tr!("settings.general.item_auto_trust_label"),
            Self::WorkspaceTrustDecisions => {
                tr!("settings.general.item_workspace_trust_decisions_label")
            }
            Self::ResetAllSettings => tr!("settings.general.item_reset_all_label"),
            Self::TransferPreferences => tr!("settings.transfer.title"),
            Self::ThemeMode => tr!("settings.general.item_theme_mode_label"),
            Self::ThemeCards => tr!("settings.general.item_theme_cards_label"),
            Self::UiFontFamily => tr!("settings.general.item_ui_font_family_label"),
            Self::UiFontSize => tr!("settings.general.item_ui_font_size_label"),
            Self::UiFontWeight => tr!("settings.general.item_ui_font_weight_label"),
            Self::ShowStatusBar => tr!("settings.general.item_show_status_bar_label"),
            Self::EditorFontSize => tr!("settings.general.item_editor_font_size_label"),
            Self::TabWidth => tr!("settings.general.item_tab_width_label"),
            Self::InsertSpaces => tr!("settings.general.item_insert_spaces_label"),
            Self::LineNumbers => tr!("settings.general.item_line_numbers_label"),
            Self::RelativeLineNumbers => tr!("settings.preferences.relative_numbers"),
            Self::IndentGuides => tr!("settings.general.item_indent_guides_label"),
            Self::CodeFolding => tr!("settings.general.item_code_folding_label"),
            Self::ScrollBeyondLastLine => tr!("settings.general.item_scroll_beyond_label"),
            Self::WordWrap => tr!("settings.general.item_word_wrap_label"),
            Self::RenderWhitespace => tr!("settings.general.item_render_whitespace_label"),
            Self::CursorBlinking => tr!("settings.general.item_cursor_blinking_label"),
            Self::DetectLanguageOnPaste => tr!("settings.preferences.detect_paste"),
            Self::DefaultNewFileLanguage => {
                tr!("settings.general.item_default_new_file_lang_label")
            }
            Self::CompactFolders => tr!("settings.general.item_compact_folders_label"),
            Self::ShowHiddenAndIgnored => tr!("settings.general.item_show_hidden_label"),
            Self::AutoReveal => tr!("settings.general.item_auto_reveal_label"),
            Self::ShowOutline => tr!("settings.general.item_show_outline_label"),
            Self::ShowTreeFileCounts => tr!("settings.general.item_show_tree_counts_label"),
            Self::TreeSortOrder => tr!("settings.general.item_tree_sort_order_label"),
            Self::FormatOnSave => tr!("settings.general.item_format_on_save_label"),
            Self::GitDetectedExecutable => tr!("settings.general.item_git_exe_label"),
            Self::GitAiCommit => tr!("git.panel.ai_title"),
            Self::GitShowTreeStatus => tr!("settings.general.item_git_tree_status_label"),
            Self::GitStagingArea => tr!("settings.general.item_git_staging_area_label"),
            Self::GitShowLineCounts => tr!("settings.general.item_git_line_counts_label"),
            Self::GitLogInEditor => tr!("settings.general.item_git_log_in_editor_label"),
            Self::GitConfirmCommitAll => tr!("settings.general.item_git_confirm_commit_all_label"),
            Self::TerminalDefaultShell => tr!("settings.general.item_terminal_default_shell_label"),
            Self::TerminalFontSize => tr!("settings.general.item_terminal_font_size_label"),
            Self::TerminalLineHeight => tr!("settings.general.item_terminal_line_height_label"),
            Self::TerminalCursorStyle => tr!("settings.general.item_terminal_cursor_style_label"),
            Self::TerminalCopyOnSelect => {
                tr!("settings.general.item_terminal_copy_on_select_label")
            }
            Self::TerminalRightClickMenu => {
                tr!("settings.general.item_terminal_right_click_menu_label")
            }
            Self::ModuleGit => tr!("settings.general.item_module_git_label"),
            Self::ModuleTerminal => tr!("settings.general.item_module_terminal_label"),
            Self::ModuleLsp => tr!("settings.general.item_module_lsp_label"),
            Self::ModuleEmbedded => tr!("settings.general.item_module_embedded_label"),
            Self::UnsavedFilesPolicy => tr!("settings.general.item_unsaved_policy_label"),
            Self::BuildParallelJobs => tr!("settings.general.item_build_parallel_jobs_label"),
            Self::BuildAutoScroll => tr!("settings.general.item_build_auto_scroll_label"),
            Self::BuildErrorsOnly => tr!("settings.general.item_build_errors_only_label"),
            Self::BuildFlashSuccess => tr!("settings.general.item_build_flash_success_label"),
            Self::OpenCmakeProjectEntry => tr!("settings.general.item_open_cmake_project_label"),
            Self::LspAutoStart => tr!("settings.general.item_lsp_auto_start_label"),
            Self::LspStatusSummary => tr!("settings.general.item_lsp_status_summary_label"),
            Self::LspActions => tr!("settings.general.item_lsp_actions_label"),
        }
    }

    pub fn description(self) -> Option<&'static str> {
        match self {
            Self::StartupView => Some(tr!("settings.preferences.startup_view_desc")),
            Self::RestoreEditorTabs => Some(tr!("settings.preferences.restore_editor_tabs_help")),
            Self::RememberRecentFiles => {
                Some(tr!("settings.preferences.remember_recent_files_help"))
            }
            Self::RememberRecentFolders => {
                Some(tr!("settings.preferences.remember_recent_folders_help"))
            }
            Self::VimMode => Some(tr!("settings.preferences.vim_mode_help")),
            Self::VimClipboard => Some(tr!("settings.preferences.vim_clipboard_help")),
            Self::DragEdit => Some(tr!("settings.preferences.drag_edit_help")),
            Self::TreeIndentGuides
            | Self::TreeFullNameOnHover
            | Self::ShowFileDetails
            | Self::TreeExcludePatterns
            | Self::CopyPathSeparator
            | Self::CopyRelativePathSeparator => None,
            Self::UiZoom => Some(tr!("settings.preferences.ui_zoom_desc")),
            Self::Animations => Some(tr!("settings.preferences.animations_desc")),
            Self::RememberWindowPosition => {
                Some(tr!("settings.preferences.remember_window_position_desc"))
            }
            Self::EditorLineHeight => Some(tr!("settings.preferences.editor_line_height_desc")),
            Self::EditorFontLigatures => {
                Some(tr!("settings.preferences.editor_font_ligatures_desc"))
            }
            Self::WheelZoom => Some(tr!("settings.preferences.wheel_zoom_desc")),
            Self::SmartIndent => Some(tr!("settings.preferences.smart_indent_desc")),
            Self::PairCjk => Some(tr!("settings.preferences.pair_cjk_desc")),
            Self::EditorRulers => Some(tr!("settings.preferences.editor_rulers_desc")),
            Self::MaxTabs => Some(tr!("settings.preferences.max_tabs_desc")),
            Self::PreviewTabs => Some(tr!("settings.preferences.preview_tabs_desc")),
            Self::HorizontalBracketGuides => {
                Some(tr!("settings.preferences.horizontal_bracket_guides_desc"))
            }
            Self::SmoothScroll => Some(tr!("settings.preferences.smooth_scroll_desc")),
            Self::CursorMotion => Some(tr!("settings.preferences.cursor_motion_desc")),
            Self::BracketGuides
            | Self::HighlightBrackets
            | Self::StickyScroll
            | Self::ColorPreview
            | Self::InlineDiagnostics
            | Self::ShowDirtyIndicator => None,
            Self::CustomTheme
            | Self::BackgroundImage
            | Self::BackgroundOpacity
            | Self::BackgroundFit => None,
            Self::DiffInline | Self::DiffCollapseUnchanged => None,
            Self::AlignDelimited => Some(tr!("settings.preferences.align_delimited_help")),
            Self::RestoreWorkspace
            | Self::LightScheme
            | Self::DarkScheme
            | Self::EditorFontFamily
            | Self::EditorFontWeight
            | Self::EditorItalicComments
            | Self::PairBrackets
            | Self::PairQuotes
            | Self::Minimap
            | Self::RenderLineEndings
            | Self::EditorCursorStyle
            | Self::FullTabNames
            | Self::CloseTabOnDoubleClick
            | Self::NewFileOnDoubleClick
            | Self::TerminalFontFamily
            | Self::TerminalFontWeight
            | Self::TerminalFontLigatures => None,
            Self::Language => Some(tr!("settings.general.item_language_desc")),
            Self::NetworkProxy => Some(tr!("settings.general.item_proxy_desc")),
            Self::AutoSave => Some(tr!("settings.general.item_auto_save_desc")),
            Self::ConfirmCloseDirty => Some(tr!("settings.general.item_confirm_close_dirty_desc")),
            Self::OfferExitDrafts => Some(tr!("settings.preferences.offer_exit_drafts_help")),
            Self::TrimTrailingWhitespace => {
                Some(tr!("settings.general.item_trim_trailing_ws_desc"))
            }
            Self::InsertFinalNewline => {
                Some(tr!("settings.general.item_insert_final_newline_desc"))
            }
            Self::ShowSidebarOnStartup => {
                Some(tr!("settings.general.item_show_sidebar_startup_desc"))
            }
            Self::ShowBottomPanelOnStartup => {
                Some(tr!("settings.general.item_show_bottom_startup_desc"))
            }
            Self::AutoTrustNewWorkspaces => Some(tr!("settings.general.item_auto_trust_desc")),
            Self::WorkspaceTrustDecisions => {
                Some(tr!("settings.general.item_workspace_trust_decisions_desc"))
            }
            Self::ResetAllSettings => Some(tr!("settings.general.item_reset_all_desc")),
            Self::TransferPreferences => Some(tr!("settings.transfer.description")),
            Self::ThemeMode => None,
            Self::ThemeCards => None,
            Self::UiFontFamily => Some(tr!("settings.general.item_ui_font_family_desc")),
            Self::UiFontSize => Some(tr!("settings.general.item_ui_font_size_desc")),
            Self::UiFontWeight => Some(tr!("settings.general.item_ui_font_weight_desc")),
            Self::ShowStatusBar => Some(tr!("settings.general.item_show_status_bar_desc")),
            Self::EditorFontSize => Some(tr!("settings.general.item_editor_font_size_desc")),
            Self::TabWidth => Some(tr!("settings.general.item_tab_width_desc")),
            Self::InsertSpaces => Some(tr!("settings.general.item_insert_spaces_desc")),
            Self::LineNumbers => Some(tr!("settings.general.item_line_numbers_desc")),
            Self::RelativeLineNumbers => Some(tr!("settings.preferences.relative_numbers_help")),
            Self::IndentGuides => Some(tr!("settings.general.item_indent_guides_desc")),
            Self::CodeFolding => Some(tr!("settings.general.item_code_folding_desc")),
            Self::ScrollBeyondLastLine => Some(tr!("settings.general.item_scroll_beyond_desc")),
            Self::WordWrap => Some(tr!("settings.general.item_word_wrap_desc")),
            Self::RenderWhitespace => Some(tr!("settings.general.item_render_whitespace_desc")),
            Self::CursorBlinking => Some(tr!("settings.general.item_cursor_blinking_desc")),
            Self::DetectLanguageOnPaste => Some(tr!("settings.preferences.detect_paste_help")),
            Self::DefaultNewFileLanguage => {
                Some(tr!("settings.general.item_default_new_file_lang_desc"))
            }
            Self::CompactFolders => Some(tr!("settings.general.item_compact_folders_desc")),
            Self::ShowHiddenAndIgnored => Some(tr!("settings.general.item_show_hidden_desc")),
            Self::AutoReveal => Some(tr!("settings.general.item_auto_reveal_desc")),
            Self::ShowOutline => Some(tr!("settings.general.item_show_outline_desc")),
            Self::ShowTreeFileCounts => Some(tr!("settings.general.item_show_tree_counts_desc")),
            Self::TreeSortOrder => Some(tr!("settings.general.item_tree_sort_order_desc")),
            Self::FormatOnSave => Some(tr!("settings.general.item_format_on_save_desc")),
            Self::GitDetectedExecutable => Some(tr!("settings.general.item_git_exe_desc")),
            Self::GitAiCommit => Some(tr!("git.panel.ai_desc")),
            Self::GitShowTreeStatus => Some(tr!("settings.general.item_git_tree_status_desc")),
            Self::GitStagingArea => Some(tr!("settings.general.item_git_staging_area_desc")),
            Self::GitShowLineCounts => Some(tr!("settings.general.item_git_line_counts_desc")),
            Self::GitLogInEditor => Some(tr!("settings.general.item_git_log_in_editor_desc")),
            Self::GitConfirmCommitAll => {
                Some(tr!("settings.general.item_git_confirm_commit_all_desc"))
            }
            Self::TerminalDefaultShell => {
                Some(tr!("settings.general.item_terminal_default_shell_desc"))
            }
            Self::TerminalFontSize => Some(tr!("settings.general.item_terminal_font_size_desc")),
            Self::TerminalLineHeight => {
                Some(tr!("settings.general.item_terminal_line_height_desc"))
            }
            Self::TerminalCursorStyle => {
                Some(tr!("settings.general.item_terminal_cursor_style_desc"))
            }
            Self::TerminalCopyOnSelect => {
                Some(tr!("settings.general.item_terminal_copy_on_select_desc"))
            }
            Self::TerminalRightClickMenu => {
                Some(tr!("settings.general.item_terminal_right_click_menu_desc"))
            }
            Self::ModuleGit => Some(tr!("settings.general.item_module_git_desc")),
            Self::ModuleTerminal => Some(tr!("settings.general.item_module_terminal_desc")),
            Self::ModuleLsp => Some(tr!("settings.general.item_module_lsp_desc")),
            Self::ModuleEmbedded => Some(tr!("settings.general.item_module_embedded_desc")),
            Self::UnsavedFilesPolicy => Some(tr!("settings.general.item_unsaved_policy_desc")),
            Self::BuildParallelJobs => Some(tr!("settings.general.item_build_parallel_jobs_desc")),
            Self::BuildAutoScroll => Some(tr!("settings.general.item_build_auto_scroll_desc")),
            Self::BuildErrorsOnly => Some(tr!("settings.general.item_build_errors_only_desc")),
            Self::BuildFlashSuccess => Some(tr!("settings.general.item_build_flash_success_desc")),
            Self::OpenCmakeProjectEntry => {
                Some(tr!("settings.general.item_open_cmake_project_desc"))
            }
            Self::LspAutoStart => Some(tr!("settings.general.item_lsp_auto_start_desc")),
            Self::LspStatusSummary => None,
            Self::LspActions => None,
        }
    }

    fn extra_search_keywords(self) -> &'static str {
        match self {
            Self::GitAiCommit => {
                "API Key apikey Base URL baseurl model 模型 端点 OpenAI Anthropic Responses"
            }
            Self::EditorCursorStyle | Self::TerminalCursorStyle => {
                "光标 cursor bar block underline 竖线 方块 下划线 decscusr"
            }
            Self::EditorLineHeight | Self::TerminalLineHeight => {
                "行高 line height line-height spacing 行距"
            }
            Self::EditorFontFamily | Self::TerminalFontFamily | Self::UiFontFamily => {
                "字体 font family"
            }
            Self::EditorFontLigatures | Self::TerminalFontLigatures => "连字 ligature liga",
            Self::RestoreWorkspace | Self::RestoreEditorTabs => {
                "会话 恢复 启动 restore session tabs workspace"
            }
            Self::OfferExitDrafts => "草稿 恢复 未保存 退出 draft recovery exit unsaved",
            Self::NetworkProxy => {
                "网络代理 系统代理 不使用代理 自定义代理 地址 端口 直连 network system proxy direct no proxy custom host port"
            }
            Self::RememberRecentFiles | Self::RememberRecentFolders => "最近 历史 recent history",
            Self::RememberWindowPosition => "窗口 位置 大小 最大化 window position size maximize",
            Self::TreeExcludePatterns => "隐藏 排除 路径 glob exclude ignore",
            Self::CopyPathSeparator | Self::CopyRelativePathSeparator => {
                "绝对 相对 路径 分隔符 path separator"
            }
            Self::VimClipboard => "寄存器 剪贴板 复制 删除 vim clipboard register paste yank",
            Self::EditorRulers => "标尺 列 参考线 ruler 80 100 120",
            Self::Minimap => "小地图 缩略图 minimap",
            Self::StickyScroll => "粘滞滚动 固定 作用域 sticky scroll",
            Self::RelativeLineNumbers => "相对 行号 relative line numbers vim",
            Self::ColorPreview => "颜色预览 hex color preview",
            Self::HorizontalBracketGuides | Self::BracketGuides | Self::HighlightBrackets => {
                "括号匹配 bracket guide matching"
            }
            Self::SmoothScroll => "滚轮 平滑滚动 wheel smooth scroll",
            Self::CursorMotion => "平滑光标 光标动画 smooth cursor motion",
            Self::InlineDiagnostics => "行内诊断 inline diagnostics",
            Self::PreviewTabs => "预览标签 preview tabs",
            Self::CustomTheme => {
                "主题 导入 新建 编辑 配色 theme import create edit colors json jsonc vscode"
            }
            Self::DiffInline | Self::DiffCollapseUnchanged => {
                "差异 比较 diff compare inline side by side"
            }
            Self::TransferPreferences => "偏好 导出 导入 import export settings toml",
            Self::BackgroundFit | Self::BackgroundOpacity | Self::BackgroundImage => {
                "背景图片 壁纸 background image wallpaper opacity"
            }
            Self::LightScheme | Self::DarkScheme | Self::ThemeMode => {
                "配色 theme palette light dark system"
            }
            Self::PairBrackets | Self::PairQuotes | Self::PairCjk => {
                "pair auto close 配对 自动闭合"
            }
            Self::TerminalRightClickMenu => {
                "右键 right click right-click context menu 上下文菜单 菜单"
            }
            _ => "",
        }
    }

    pub fn matches_query(self, query_lower: &str) -> bool {
        self.label().to_lowercase().contains(query_lower)
            || self
                .description()
                .is_some_and(|d| d.to_lowercase().contains(query_lower))
            || self.group_title().to_lowercase().contains(query_lower)
            || self.page().title().to_lowercase().contains(query_lower)
            || self
                .extra_search_keywords()
                .to_lowercase()
                .contains(query_lower)
            || (self == Self::UiFontFamily
                && tr!("settings.general.ui_font_family_system_default")
                    .to_lowercase()
                    .contains(query_lower))
    }
}

fn language_preference_label(pref: LanguagePreference) -> &'static str {
    match pref {
        LanguagePreference::System => tr!("settings.general.language_system"),
        LanguagePreference::Chinese => tr!("settings.general.language_chinese"),
        LanguagePreference::English => tr!("settings.general.language_english"),
    }
}

/// Real Pinara keyboard shortcut entry displayed in the Shortcuts settings page.
#[derive(Debug, Clone)]
pub struct ShortcutEntry {
    pub id: Option<&'static str>,
    pub group: &'static str,
    pub label: &'static str,
    pub keys: String,
}

/// Terminal controls are handled by the surface while it owns the keyboard.
fn pinara_shortcuts(cx: Option<&App>) -> Vec<ShortcutEntry> {
    let mut shortcuts = crate::app::commands::shortcuts(cx);
    let group_term = tr!("settings.shortcuts.group_terminal");
    shortcuts.extend([
        ShortcutEntry {
            id: None,
            group: group_term,
            label: tr!("settings.shortcuts.clear_terminal_output"),
            keys: "Ctrl+K".into(),
        },
        ShortcutEntry {
            id: None,
            group: group_term,
            label: tr!("settings.shortcuts.terminal_tab_completion"),
            keys: "Tab / Shift+Tab".into(),
        },
        ShortcutEntry {
            id: None,
            group: group_term,
            label: tr!("settings.shortcuts.terminal_copy_or_interrupt"),
            keys: "Ctrl+C / Ctrl+Shift+C".into(),
        },
        ShortcutEntry {
            id: None,
            group: group_term,
            label: tr!("settings.shortcuts.terminal_paste"),
            keys: "Ctrl+V / Ctrl+Shift+V".into(),
        },
        ShortcutEntry {
            id: None,
            group: group_term,
            label: tr!("settings.shortcuts.terminal_select_all"),
            keys: "Ctrl+Shift+A".into(),
        },
        ShortcutEntry {
            id: None,
            group: group_term,
            label: tr!("settings.shortcuts.terminal_find"),
            keys: "Ctrl+Shift+F".into(),
        },
        ShortcutEntry {
            id: None,
            group: group_term,
            label: tr!("settings.shortcuts.terminal_open_link"),
            keys: "Ctrl+Click".into(),
        },
    ]);
    shortcuts
}

/// Searches all settings items across pages, grouped by page title (matching Winc's `search_sections`).
pub fn search_setting_items(query: &str) -> Vec<(SettingsPage, Vec<SettingItem>)> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return Vec::new();
    }
    let mut grouped = Vec::new();
    for page in SettingsPage::ALL {
        let items: Vec<SettingItem> = SettingItem::SEARCHABLE
            .iter()
            .copied()
            .filter(|item| item.page() == page && item.matches_query(&q))
            .collect();
        if !items.is_empty() {
            grouped.push((page, items));
        }
    }
    grouped
}

#[cfg(test)]
fn filter_shortcuts(query: &str) -> Vec<ShortcutEntry> {
    matching_shortcuts(query, None)
}

fn matching_shortcuts(query: &str, cx: Option<&App>) -> Vec<ShortcutEntry> {
    let all = pinara_shortcuts(cx);
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return all;
    }
    all.into_iter()
        .filter(|entry| {
            entry.label.to_lowercase().contains(&q)
                || entry.group.to_lowercase().contains(&q)
                || entry.keys.to_lowercase().contains(&q)
        })
        .collect()
}

/// Filters, deduplicates, and case-insensitively sorts raw OS font family names.
///
/// Excludes empty names, internal hidden aliases starting with `.` (such as
/// `.SystemUIFont`), and Windows vertical CJK `@...` variants.
pub fn normalize_system_font_families(
    raw_names: impl IntoIterator<Item = String>,
) -> Vec<SharedString> {
    let mut cleaned: Vec<String> = raw_names
        .into_iter()
        .filter_map(|raw| {
            let trimmed = raw.trim();
            if trimmed.is_empty()
                || trimmed.starts_with('.')
                || trimmed.starts_with('@')
                || trimmed.chars().any(char::is_control)
            {
                None
            } else if trimmed.len() == raw.len() {
                Some(raw)
            } else {
                Some(trimmed.to_string())
            }
        })
        .collect();
    cleaned.sort_by(|a, b| {
        a.to_lowercase()
            .cmp(&b.to_lowercase())
            .then_with(|| a.cmp(b))
    });
    cleaned.dedup_by(|a, b| a.eq_ignore_ascii_case(b) || a.to_lowercase() == b.to_lowercase());
    cleaned.into_iter().map(SharedString::from).collect()
}

/// Filters enumerated OS font families against `query`, preserving a custom non-installed
/// `configured_family` gracefully at the top (when matching `query`) without mutating config.
pub fn filter_available_fonts(
    available_fonts: &[SharedString],
    configured_family: Option<&str>,
    query: &str,
) -> Vec<SharedString> {
    let q_lower = query.trim().to_lowercase();
    let mut out = Vec::new();
    if let Some(custom) = configured_family.map(str::trim).filter(|s| !s.is_empty()) {
        let custom_lower = custom.to_lowercase();
        let installed = available_fonts
            .iter()
            .any(|font| font.to_lowercase() == custom_lower);
        if !installed && (q_lower.is_empty() || custom_lower.contains(&q_lower)) {
            out.push(SharedString::from(custom.to_string()));
        }
    }
    for font in available_fonts {
        if q_lower.is_empty() || font.to_lowercase().contains(&q_lower) {
            out.push(font.clone());
        }
    }
    out
}

/// State owned by `PinaraWorkbench` for the Settings modal and `settings.toml`.
pub struct SettingsModalState {
    pub open: bool,
    pub active_page: SettingsPage,
    pub search_query: String,
    pub search_input: Entity<InputState>,
    pub keys_query: String,
    pub keys_search_input: Entity<InputState>,
    pub(crate) recording: Option<shortcuts::Recording>,
    pub(crate) return_focus: Option<gpui_kit::FocusHandle>,
    pub terminal_custom_shell_input: Entity<InputState>,
    pub(crate) ai: ai_commit::AiForm,
    proxy: proxy::ProxyForm,
    pub ruler_input: Entity<InputState>,
    tree_exclude_input: Entity<gpui_kit::component::input::TextareaState>,
    pub font_picker_open: bool,
    font_picker_target: FontTarget,
    font_picker_selected_index: usize,
    pub font_search_query: String,
    pub font_search_input: Entity<InputState>,
    pub font_list_scroll_handle: UniformListScrollHandle,
    pub available_fonts: Vec<SharedString>,
    pub store: AppSettingsStore,
    pub config: AppSettings,
    pub config_loaded: bool,
    pub config_load_error: Option<String>,
    pub saving: bool,
    pub last_save_error: Option<String>,
}

impl SettingsModalState {
    pub fn new(
        config_dir: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<PinaraWorkbench>,
    ) -> (Self, Vec<Subscription>) {
        let store = match config_dir {
            Some(dir) => AppSettingsStore::new(dir),
            None => AppSettingsStore::default_platform_store(),
        };
        let available_fonts = normalize_system_font_families(cx.text_system().all_font_names());

        let search_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr!("settings.general.search_settings_placeholder"))
        });
        let search_sub = cx.subscribe_in(&search_input, window, |wb, entity, event, window, cx| {
            if matches!(event, InputEvent::Change) {
                wb.settings_ui.search_query = entity.read(cx).value().to_string();
                wb.settings_ui.close_font_picker(window, cx);
                cx.notify();
            }
        });

        let keys_search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr!("settings.shortcuts.search_placeholder"))
        });
        let keys_sub = cx.subscribe_in(&keys_search_input, window, |wb, entity, event, _, cx| {
            if matches!(event, InputEvent::Change) {
                wb.settings_ui.keys_query = entity.read(cx).value().to_string();
                cx.notify();
            }
        });

        let (ruler_input, ruler_sub) = preferences::ruler_input(window, cx);
        let tree_exclude_input = file_preferences::exclusion_input(window, cx);
        let terminal_custom_shell_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr!("settings.general.terminal_custom_shell_placeholder"))
        });
        let term_shell_sub = cx.subscribe_in(
            &terminal_custom_shell_input,
            window,
            |wb, entity, event, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    let val = entity.read(cx).value().trim().to_string();
                    wb.update_app_settings(
                        |s| {
                            s.terminal_shell = (!val.is_empty()).then_some(val);
                        },
                        window,
                        cx,
                    );
                }
            },
        );

        let font_search_input = cx.new(|cx| {
            crate::language::input(window, cx, || {
                tr!("settings.general.ui_font_family_search_placeholder")
            })
        });
        let font_search_sub =
            cx.subscribe_in(&font_search_input, window, |wb, entity, event, _, cx| {
                if matches!(event, InputEvent::Change) {
                    wb.settings_ui.font_search_query = entity.read(cx).value().to_string();
                    let state = &mut wb.settings_ui;
                    let choices = state.font_picker_target.choices(
                        &state.available_fonts,
                        state.font_picker_target.family(&state.config).as_deref(),
                        &state.font_search_query,
                    );
                    state.font_picker_selected_index = if state.font_search_query.trim().is_empty()
                    {
                        state
                            .font_picker_target
                            .selected_index(&choices, &state.config)
                    } else {
                        0
                    };
                    wb.settings_ui
                        .font_list_scroll_handle
                        .scroll_to_item(0, ScrollStrategy::Top);
                    cx.notify();
                }
            });

        let state = Self {
            open: false,
            active_page: SettingsPage::General,
            search_query: String::new(),
            search_input,
            keys_query: String::new(),
            keys_search_input,
            recording: None,
            return_focus: None,
            terminal_custom_shell_input,
            ai: ai_commit::AiForm::new(window, cx),
            proxy: proxy::ProxyForm::new(window, cx),
            ruler_input,
            tree_exclude_input,
            font_picker_open: false,
            font_picker_target: FontTarget::Interface,
            font_picker_selected_index: 0,
            font_search_query: String::new(),
            font_search_input,
            font_list_scroll_handle: UniformListScrollHandle::new(),
            available_fonts,
            store,
            config: AppSettings::default(),
            config_loaded: false,
            config_load_error: None,
            saving: false,
            last_save_error: None,
        };

        (
            state,
            vec![
                search_sub,
                keys_sub,
                term_shell_sub,
                font_search_sub,
                ruler_sub,
            ],
        )
    }

    pub fn is_searching(&self) -> bool {
        !self.search_query.trim().is_empty()
    }

    pub fn clear_font_search(&mut self, window: &mut Window, cx: &mut Context<PinaraWorkbench>) {
        self.font_picker_selected_index = 0;
        if !self.font_search_query.is_empty() {
            self.font_search_query.clear();
            self.font_search_input.update(cx, |input, cx| {
                input.set_value(String::new(), window, cx);
            });
        }
    }

    pub fn close_font_picker(&mut self, window: &mut Window, cx: &mut Context<PinaraWorkbench>) {
        self.font_picker_open = false;
        self.clear_font_search(window, cx);
    }

    pub fn clear_search(&mut self, window: &mut Window, cx: &mut Context<PinaraWorkbench>) {
        self.close_font_picker(window, cx);
        if !self.search_query.is_empty() {
            self.search_query.clear();
            self.search_input.update(cx, |input, cx| {
                input.set_value(String::new(), window, cx);
            });
        }
    }

    pub fn refresh_placeholders(&self, window: &mut Window, cx: &mut Context<PinaraWorkbench>) {
        self.search_input.update(cx, |input, cx| {
            input.set_placeholder(
                tr!("settings.general.search_settings_placeholder"),
                window,
                cx,
            );
        });
        self.keys_search_input.update(cx, |input, cx| {
            input.set_placeholder(tr!("settings.shortcuts.search_placeholder"), window, cx);
        });
        self.terminal_custom_shell_input.update(cx, |input, cx| {
            input.set_placeholder(
                tr!("settings.general.terminal_custom_shell_placeholder"),
                window,
                cx,
            );
        });
        self.font_search_input.update(cx, |input, cx| {
            input.set_placeholder(
                tr!("settings.general.ui_font_family_search_placeholder"),
                window,
                cx,
            );
        });
    }
}

/// Renders the centered Settings modal overlay above the workbench.
#[inline(never)]
pub fn render_settings_modal(
    wb: &PinaraWorkbench,
    window: &mut Window,
    cx: &mut Context<PinaraWorkbench>,
) -> Option<AnyElement> {
    let open = wb.settings_ui.open;
    if !open && wb.settings_ui.font_picker_open {
        let entity = cx.entity();
        window.defer(cx, move |window, cx| {
            entity.update(cx, |this, cx| {
                if !this.settings_ui.open && this.settings_ui.font_picker_open {
                    this.settings_ui.close_font_picker(window, cx);
                }
            });
        });
    }
    let progress = spring(
        "settings-modal-open",
        if open { 1.0_f32 } else { 0.0_f32 },
        motion::modal_spring(),
        window,
        cx,
    )
    .clamp(0.0, 1.0);
    if !open && progress <= motion::REVEAL_UNMOUNT_EPSILON {
        return None;
    }

    let is_dark = cx.theme().is_dark();
    let card_bg = cx.theme().background;
    let card_border = cx.theme().border;
    let scrim = black().opacity((if is_dark { 0.45 } else { 0.20 }) * progress);
    let card_shadow = BoxShadow {
        color: black().opacity((if is_dark { 0.45 } else { 0.16 }) * progress),
        offset: point(px(0.), px(12.)),
        blur_radius: px(32.),
        spread_radius: px(0.),
        inset: false,
    };
    let card_ring_shadow = BoxShadow {
        color: black().opacity((if is_dark { 0.28 } else { 0.06 }) * progress),
        offset: point(px(0.), px(2.)),
        blur_radius: px(6.),
        spread_radius: px(0.),
        inset: false,
    };

    let ui_font_family = cx.theme().font_family.clone();
    let ui_font_weight = FontWeight(wb.settings_ui.config.ui_font_weight as f32);
    let nav_sidebar = render_nav_sidebar(wb, cx);
    let right_pane = render_right_pane(wb, cx);

    Some(
        div()
            .id("settings-modal-backdrop")
            .absolute()
            .inset_0()
            .font_family(ui_font_family)
            .font_weight(ui_font_weight)
            .bg(scrim)
            .flex()
            .items_center()
            .justify_center()
            .p(px(24.))
            .when(open, |el| {
                el.on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, window, cx| {
                        this.settings_ui.close_font_picker(window, cx);
                        this.close_settings_modal(window, cx);
                    }),
                )
            })
            .child(
                h_flex()
                    .id("settings-modal-card")
                    .w(px(MODAL_WIDTH))
                    .h(px(MODAL_HEIGHT))
                    .max_w(relative(1.0))
                    .max_h(relative(1.0))
                    .mt(px((1.0 - progress) * 14.0))
                    .opacity(progress)
                    .rounded(px(CARD_RADIUS))
                    .bg(card_bg)
                    .border_1()
                    .border_color(card_border)
                    .shadow(vec![card_shadow, card_ring_shadow])
                    .overflow_hidden()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .child(nav_sidebar)
                    .child(right_pane),
            )
            .into_any_element(),
    )
}

/// Left sidebar: search field at top + scrollable category list (`200px`, `group_box` fill).
#[inline(never)]
fn render_nav_sidebar(wb: &PinaraWorkbench, cx: &mut Context<PinaraWorkbench>) -> AnyElement {
    let theme = cx.theme();
    let searching = wb.settings_ui.is_searching();
    let active_page = wb.settings_ui.active_page;
    let nav_bg = theme.group_box;
    let search_bg = theme.background;
    let muted_fg = theme.muted_foreground;
    let active_bg = theme.secondary;
    let hover_bg = theme.accent;
    let text_fg = theme.foreground;

    let cfg_ref = &wb.settings_ui.config;
    let nav_items: Vec<AnyElement> = SettingsPage::ALL
        .into_iter()
        .filter(|page| page.is_visible(cfg_ref))
        .map(|page| {
            let is_current = !searching && page == active_page;

            h_flex()
                .id(SharedString::from(format!("settings-nav-{page:?}")))
                .w_full()
                .min_h(px(32.))
                .py(px(5.))
                .px(px(10.))
                .gap(px(10.))
                .items_center()
                .justify_between()
                .rounded(px(NAV_ITEM_RADIUS))
                .cursor_pointer()
                .when(is_current, |row| row.bg(active_bg))
                .when(!is_current, |row| row.hover(move |s| s.bg(hover_bg)))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.settings_ui.close_font_picker(window, cx);
                    this.select_settings_page(page, window, cx);
                }))
                .child(
                    h_flex()
                        .gap(px(10.))
                        .items_center()
                        .min_w_0()
                        .child(page.icon().sized(17.).text_color(text_fg))
                        .child(
                            div()
                                .text_size(settings_row_text_size())
                                .text_color(text_fg)
                                .truncate()
                                .child(page.title()),
                        ),
                )
                .into_any_element()
        })
        .collect();

    v_flex()
        .w(px(NAV_WIDTH))
        .h_full()
        .flex_shrink_0()
        .rounded_tl(px(INNER_CARD_RADIUS))
        .rounded_bl(px(INNER_CARD_RADIUS))
        .bg(nav_bg)
        .child(
            div()
                .h(px(HEADER_HEIGHT))
                .px(px(10.))
                .flex()
                .flex_shrink_0()
                .items_center()
                .child(
                    Input::new(&wb.settings_ui.search_input)
                        .small()
                        .cleanable(true)
                        .bg(search_bg)
                        .prefix(PinaraIcon::Search.sized(15.).text_color(muted_fg)),
                ),
        )
        .child(
            v_flex()
                .id("settings-nav-list")
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_y_scrollbar()
                .px(px(8.))
                .pb(px(10.))
                .gap(px(4.))
                .children(nav_items),
        )
        .into_any_element()
}

/// Right pane: breadcrumb header + close button + scrollable content body.
#[inline(never)]
fn render_right_pane(wb: &PinaraWorkbench, cx: &mut Context<PinaraWorkbench>) -> AnyElement {
    let muted_fg = cx.theme().muted_foreground;
    let text_fg = cx.theme().foreground;
    let searching = wb.settings_ui.is_searching();
    let page_title = if searching {
        tr!("settings.general.breadcrumb_search_results")
    } else {
        wb.settings_ui.active_page.title()
    };

    let header = h_flex()
        .h(px(HEADER_HEIGHT))
        .px(px(20.))
        .flex_shrink_0()
        .items_center()
        .justify_between()
        .child(
            h_flex()
                .gap(px(6.))
                .items_center()
                .child(
                    div()
                        .text_size(settings_row_text_size())
                        .text_color(muted_fg)
                        .child(tr!("settings.general.breadcrumb_settings")),
                )
                .child(
                    PinaraIcon::ChevronRight
                        .sized(14.)
                        .text_color(muted_fg.opacity(0.75)),
                )
                .child(
                    div()
                        .text_size(settings_row_text_size())
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(text_fg)
                        .child(page_title),
                ),
        )
        .child(
            Button::new("btn-settings-modal-close")
                .ghost()
                .with_size(px(ui::ICON_BTN_TOOLBAR))
                .icon(PinaraIcon::Close)
                .tooltip(tr!("settings.general.close_modal_tooltip"))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.settings_ui.close_font_picker(window, cx);
                    this.close_settings_modal(window, cx);
                })),
        );

    let body = if searching {
        render_search_results_body(wb, cx)
    } else {
        match wb.settings_ui.active_page {
            SettingsPage::General => render_general_page(wb, cx),
            SettingsPage::Appearance => render_appearance_page(wb, cx),
            SettingsPage::Editor => render_editor_page(wb, cx),
            SettingsPage::Files => render_files_page(wb, cx),
            SettingsPage::Format => render_format_page(wb, cx),
            SettingsPage::LanguageServices => render_lsp_page(wb, cx),
            SettingsPage::Git => render_git_page(wb, cx),
            SettingsPage::Terminal => render_terminal_page(wb, cx),
            SettingsPage::Toolchain => render_toolchain_page(wb, cx),
            SettingsPage::Build => render_build_page(wb, cx),
            SettingsPage::Modules => render_modules_page(wb, cx),
            SettingsPage::Shortcuts => render_shortcuts_page(wb, cx),
            SettingsPage::About => render_about_page(wb, cx),
        }
    };

    v_flex()
        .flex_1()
        .min_w_0()
        .h_full()
        .rounded_tr(px(INNER_CARD_RADIUS))
        .rounded_br(px(INNER_CARD_RADIUS))
        .child(header)
        .child(body)
        .into_any_element()
}

/// Renders a setting group with an optional heading, rounded `group_box` background,
/// and inset dividers between rows.
#[inline(never)]
fn render_group(title: Option<&str>, rows: Vec<AnyElement>, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let group_bg = theme.group_box;
    let divider_color = theme.border.opacity(0.75);

    let mut card_children: Vec<AnyElement> = Vec::with_capacity(rows.len() * 2);
    for (idx, row) in rows.into_iter().enumerate() {
        if idx > 0 {
            card_children.push(
                div()
                    .w_full()
                    .px(px(14.))
                    .child(div().w_full().h(px(1.)).bg(divider_color))
                    .into_any_element(),
            );
        }
        card_children.push(row);
    }

    v_flex()
        .w_full()
        .gap(px(6.))
        .when_some(title, |col, heading| {
            col.child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(heading.to_string()),
            )
        })
        .child(
            v_flex()
                .w_full()
                .rounded(px(CARD_RADIUS))
                .bg(group_bg)
                .overflow_hidden()
                .children(card_children),
        )
        .into_any_element()
}

/// Renders a setting row with title, optional inline reset link,
/// optional description below, and right-aligned control.
#[inline(never)]
fn render_setting_row(
    id: impl Into<SharedString>,
    label: &'static str,
    description: Option<&str>,
    reset_action: Option<AnyElement>,
    control: AnyElement,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let min_h = if description.is_some() {
        px(54.)
    } else {
        px(42.)
    };
    let desc_owned = description.map(str::to_string);

    h_flex()
        .id(id.into())
        .w_full()
        .min_h(min_h)
        .px(px(14.))
        .py(px(8.))
        .flex_wrap()
        .gap(px(12.))
        .items_center()
        .justify_between()
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(2.))
                .child(
                    h_flex()
                        .gap(px(8.))
                        .items_center()
                        .child(
                            div()
                                .text_size(settings_row_text_size())
                                .text_color(theme.foreground)
                                .child(label),
                        )
                        .children(reset_action),
                )
                .when_some(desc_owned, |col, desc| {
                    col.child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(desc),
                    )
                }),
        )
        .child(div().flex_shrink_0().child(control))
        .into_any_element()
}

/// Inline reset link shown next to modified setting labels.
fn render_reset_link(
    id: &'static str,
    cx: &mut Context<PinaraWorkbench>,
    on_reset: impl Fn(&mut PinaraWorkbench, &mut Window, &mut Context<PinaraWorkbench>) + 'static,
) -> AnyElement {
    let theme = cx.theme();
    let muted = theme.muted_foreground.opacity(0.8);
    let accent = theme.primary;
    div()
        .id(id)
        .text_xs()
        .text_color(muted)
        .cursor_pointer()
        .hover(move |s| s.text_color(accent))
        .on_click(cx.listener(move |this, _, window, cx| {
            on_reset(this, window, cx);
        }))
        .child(tr!("settings.general.reset_inline"))
        .into_any_element()
}

/// Numeric stepper control with decrement and increment buttons.
#[inline(never)]
fn render_stepper(
    id_prefix: &'static str,
    value_label: String,
    at_min: bool,
    at_max: bool,
    on_dec: impl Fn(&mut PinaraWorkbench, &mut Window, &mut Context<PinaraWorkbench>) + 'static,
    on_inc: impl Fn(&mut PinaraWorkbench, &mut Window, &mut Context<PinaraWorkbench>) + 'static,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let theme = cx.theme();
    h_flex()
        .gap(px(2.))
        .items_center()
        .child(
            Button::new(SharedString::from(format!("{id_prefix}-dec")))
                .ghost()
                .with_size(px(ui::ICON_BTN_COMPACT))
                .icon(PinaraIcon::Minus)
                .disabled(at_min)
                .on_click(cx.listener(move |this, _, window, cx| {
                    on_dec(this, window, cx);
                })),
        )
        .child(
            div()
                .min_w(rems(2.75))
                .px_1()
                .text_center()
                .text_size(settings_row_text_size())
                .text_color(theme.foreground)
                .child(value_label),
        )
        .child(
            Button::new(SharedString::from(format!("{id_prefix}-inc")))
                .ghost()
                .with_size(px(ui::ICON_BTN_COMPACT))
                .icon(PinaraIcon::Plus)
                .disabled(at_max)
                .on_click(cx.listener(move |this, _, window, cx| {
                    on_inc(this, window, cx);
                })),
        )
        .into_any_element()
}

/// Renders a single `SettingItem` row (shared by category pages and cross-page search results).
#[inline(never)]
fn render_item_row(
    item: SettingItem,
    wb: &PinaraWorkbench,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let cfg = &wb.settings_ui.config;
    let defaults = AppSettings::default();
    let view = cx.entity();

    macro_rules! toggle {
        ($field:ident) => {
            preferences::toggle(
                item,
                cfg.$field,
                defaults.$field,
                |s, value| s.$field = value,
                cx,
            )
        };
    }

    match item {
        SettingItem::EditorFontFamily
        | SettingItem::EditorFontWeight
        | SettingItem::EditorLineHeight
        | SettingItem::EditorFontLigatures
        | SettingItem::EditorItalicComments
        | SettingItem::TerminalFontFamily
        | SettingItem::TerminalFontWeight
        | SettingItem::TerminalFontLigatures => typography::render_row(item, wb, cx),
        SettingItem::CustomTheme => custom_theme::render_row(wb, cx),
        SettingItem::TransferPreferences => render_transfer_preferences(wb, cx),
        SettingItem::BackgroundImage
        | SettingItem::BackgroundOpacity
        | SettingItem::BackgroundFit => background::render_row(item, wb, cx),
        SettingItem::NetworkProxy => proxy::render(wb, cx),
        SettingItem::AutoSave
        | SettingItem::VimClipboard
        | SettingItem::StartupView
        | SettingItem::EditorCursorStyle
        | SettingItem::CursorMotion
        | SettingItem::BracketGuides
        | SettingItem::LightScheme
        | SettingItem::DarkScheme
        | SettingItem::RenderWhitespace
        | SettingItem::MaxTabs
        | SettingItem::EditorRulers
        | SettingItem::UiZoom => preferences::render_row(item, wb, cx),
        SettingItem::RestoreWorkspace => toggle!(restore_workspace),
        SettingItem::Animations => toggle!(animations),
        SettingItem::RememberWindowPosition => toggle!(remember_window_position),
        SettingItem::WheelZoom => toggle!(wheel_zoom),
        SettingItem::SmartIndent => toggle!(smart_indent),
        SettingItem::PairBrackets => toggle!(pair_brackets),
        SettingItem::PairQuotes => toggle!(pair_quotes),
        SettingItem::PairCjk => toggle!(pair_cjk),
        SettingItem::Minimap => toggle!(minimap),
        SettingItem::HorizontalBracketGuides => toggle!(horizontal_bracket_guides),
        SettingItem::SmoothScroll => toggle!(smooth_scroll),
        SettingItem::HighlightBrackets => toggle!(highlight_brackets),
        SettingItem::StickyScroll => toggle!(sticky_scroll),
        SettingItem::ColorPreview => toggle!(color_preview),
        SettingItem::InlineDiagnostics => toggle!(inline_diagnostics),
        SettingItem::DiffInline => toggle!(diff_inline),
        SettingItem::AlignDelimited => toggle!(align_delimited),
        SettingItem::DiffCollapseUnchanged => toggle!(diff_collapse_unchanged),
        SettingItem::PreviewTabs => toggle!(preview_tabs),
        SettingItem::ShowDirtyIndicator => toggle!(show_dirty_indicator),
        SettingItem::RenderLineEndings => toggle!(render_line_endings),
        SettingItem::FullTabNames => toggle!(full_tab_names),
        SettingItem::CloseTabOnDoubleClick => toggle!(close_tab_on_double_click),
        SettingItem::NewFileOnDoubleClick => toggle!(new_file_on_double_click),
        SettingItem::ShowStatusBar => toggle!(show_status_bar),
        SettingItem::LineNumbers => toggle!(line_numbers),
        SettingItem::RelativeLineNumbers => toggle!(relative_line_numbers),
        SettingItem::IndentGuides => toggle!(indent_guides),
        SettingItem::CodeFolding => toggle!(code_folding),
        SettingItem::ScrollBeyondLastLine => toggle!(scroll_beyond_last_line),
        SettingItem::WordWrap => toggle!(word_wrap),
        SettingItem::CursorBlinking => toggle!(cursor_blinking),
        SettingItem::InsertSpaces => toggle!(insert_spaces),
        SettingItem::RestoreEditorTabs => toggle!(restore_editor_tabs),
        SettingItem::OfferExitDrafts => toggle!(offer_exit_drafts),
        SettingItem::RememberRecentFiles => toggle!(remember_recent_files),
        SettingItem::RememberRecentFolders => toggle!(remember_recent_folders),
        SettingItem::VimMode => toggle!(vim_mode),
        SettingItem::DragEdit => toggle!(drag_edit),
        SettingItem::TreeIndentGuides
        | SettingItem::TreeFullNameOnHover
        | SettingItem::ShowFileDetails
        | SettingItem::TreeExcludePatterns
        | SettingItem::CopyPathSeparator
        | SettingItem::CopyRelativePathSeparator => file_preferences::render_row(item, wb, cx),
        SettingItem::Language => {
            let current = cfg.language;
            let reset = (current != defaults.language).then(|| {
                render_reset_link("reset-language", cx, |this, window, cx| {
                    this.set_language_preference(AppSettings::default().language, window, cx);
                })
            });
            let v_menu = view.clone();
            let control = settings_select_trigger(
                "setting-language-choice",
                language_preference_label(current),
            )
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                menu = ui::choice_menu(menu).max_w(px(SELECT_MENU_MAX_WIDTH));
                for pref in [
                    LanguagePreference::System,
                    LanguagePreference::Chinese,
                    LanguagePreference::English,
                ] {
                    let v = v_menu.clone();
                    menu = menu.item(
                        PopupMenuItem::new(language_preference_label(pref))
                            .checked(current == pref)
                            .on_click(move |_, window, cx| {
                                v.update(cx, |this, cx| {
                                    this.set_language_preference(pref, window, cx);
                                });
                            }),
                    );
                }
                menu
            })
            .into_any_element();
            render_setting_row(
                "row-language",
                item.label(),
                item.description(),
                reset,
                control,
                cx,
            )
        }
        SettingItem::ConfirmCloseDirty => {
            let reset = (cfg.confirm_close_dirty != defaults.confirm_close_dirty).then(|| {
                render_reset_link("reset-confirm-close", cx, |this, window, cx| {
                    this.update_app_settings(
                        |s| s.confirm_close_dirty = AppSettings::default().confirm_close_dirty,
                        window,
                        cx,
                    );
                })
            });
            let control = Switch::new("sw-confirm-close-dirty")
                .checked(cfg.confirm_close_dirty)
                .on_click(move |checked, window, cx| {
                    let val = *checked;
                    view.update(cx, |this, cx| {
                        this.update_app_settings(|s| s.confirm_close_dirty = val, window, cx);
                    });
                })
                .into_any_element();
            render_setting_row(
                "row-confirm-close",
                item.label(),
                item.description(),
                reset,
                control,
                cx,
            )
        }
        SettingItem::TrimTrailingWhitespace => {
            let reset =
                (cfg.trim_trailing_whitespace != defaults.trim_trailing_whitespace).then(|| {
                    render_reset_link("reset-trim-ws", cx, |this, window, cx| {
                        this.update_app_settings(
                            |s| {
                                s.trim_trailing_whitespace =
                                    AppSettings::default().trim_trailing_whitespace
                            },
                            window,
                            cx,
                        );
                    })
                });
            let control = Switch::new("sw-trim-trailing-ws")
                .checked(cfg.trim_trailing_whitespace)
                .on_click(move |checked, window, cx| {
                    let val = *checked;
                    view.update(cx, |this, cx| {
                        this.update_app_settings(|s| s.trim_trailing_whitespace = val, window, cx);
                    });
                })
                .into_any_element();
            render_setting_row(
                "row-trim-ws",
                item.label(),
                item.description(),
                reset,
                control,
                cx,
            )
        }
        SettingItem::InsertFinalNewline => {
            let reset = (cfg.insert_final_newline != defaults.insert_final_newline).then(|| {
                render_reset_link("reset-final-newline", cx, |this, window, cx| {
                    this.update_app_settings(
                        |s| s.insert_final_newline = AppSettings::default().insert_final_newline,
                        window,
                        cx,
                    );
                })
            });
            let control = Switch::new("sw-insert-final-newline")
                .checked(cfg.insert_final_newline)
                .on_click(move |checked, window, cx| {
                    let val = *checked;
                    view.update(cx, |this, cx| {
                        this.update_app_settings(|s| s.insert_final_newline = val, window, cx);
                    });
                })
                .into_any_element();
            render_setting_row(
                "row-final-newline",
                item.label(),
                item.description(),
                reset,
                control,
                cx,
            )
        }
        SettingItem::ShowSidebarOnStartup => {
            let reset =
                (cfg.show_sidebar_on_startup != defaults.show_sidebar_on_startup).then(|| {
                    render_reset_link("reset-startup-sidebar", cx, |this, window, cx| {
                        this.update_app_settings(
                            |s| {
                                s.show_sidebar_on_startup =
                                    AppSettings::default().show_sidebar_on_startup
                            },
                            window,
                            cx,
                        );
                    })
                });
            let control = Switch::new("sw-startup-sidebar")
                .checked(cfg.show_sidebar_on_startup)
                .on_click(move |checked, window, cx| {
                    let val = *checked;
                    view.update(cx, |this, cx| {
                        this.update_app_settings(|s| s.show_sidebar_on_startup = val, window, cx);
                    });
                })
                .into_any_element();
            render_setting_row(
                "row-startup-sidebar",
                item.label(),
                item.description(),
                reset,
                control,
                cx,
            )
        }
        SettingItem::ShowBottomPanelOnStartup => {
            let reset = (cfg.show_bottom_panel_on_startup != defaults.show_bottom_panel_on_startup)
                .then(|| {
                    render_reset_link("reset-startup-bottom", cx, |this, window, cx| {
                        this.update_app_settings(
                            |s| {
                                s.show_bottom_panel_on_startup =
                                    AppSettings::default().show_bottom_panel_on_startup
                            },
                            window,
                            cx,
                        );
                    })
                });
            let control = Switch::new("sw-startup-bottom")
                .checked(cfg.show_bottom_panel_on_startup)
                .on_click(move |checked, window, cx| {
                    let val = *checked;
                    view.update(cx, |this, cx| {
                        this.update_app_settings(
                            |s| s.show_bottom_panel_on_startup = val,
                            window,
                            cx,
                        );
                    });
                })
                .into_any_element();
            render_setting_row(
                "row-startup-bottom",
                item.label(),
                item.description(),
                reset,
                control,
                cx,
            )
        }
        SettingItem::AutoTrustNewWorkspaces => {
            let reset =
                (cfg.auto_trust_new_workspaces != defaults.auto_trust_new_workspaces).then(|| {
                    render_reset_link("reset-auto-trust-new-workspaces", cx, |this, window, cx| {
                        this.update_app_settings(
                            |s| {
                                s.auto_trust_new_workspaces =
                                    AppSettings::default().auto_trust_new_workspaces
                            },
                            window,
                            cx,
                        );
                    })
                });
            let control = Switch::new("sw-auto-trust-new-workspaces")
                .checked(cfg.auto_trust_new_workspaces)
                .on_click(move |checked, window, cx| {
                    let val = *checked;
                    view.update(cx, |this, cx| {
                        this.update_app_settings(|s| s.auto_trust_new_workspaces = val, window, cx);
                    });
                })
                .into_any_element();
            render_setting_row(
                "row-auto-trust-new-workspaces",
                item.label(),
                item.description(),
                reset,
                control,
                cx,
            )
        }
        SettingItem::WorkspaceTrustDecisions => {
            let (trusted, restricted) = cfg.workspace_trust_counts();
            let total = trusted + restricted;
            let summary = if total == 0 {
                tr!("settings.general.trust_no_records").to_string()
            } else {
                tr!(
                    "settings.general.trust_records_summary",
                    total = total,
                    trusted = trusted,
                    restricted = restricted
                )
            };
            let control = h_flex()
                .gap_2()
                .items_center()
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(summary),
                )
                .child(
                    Button::new("btn-clear-workspace-trust")
                        .outline()
                        .small()
                        .disabled(total == 0)
                        .label(tr!("settings.general.trust_clear_btn"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.clear_workspace_trust_decisions(window, cx);
                        })),
                )
                .into_any_element();
            render_setting_row(
                "row-workspace-trust-decisions",
                item.label(),
                item.description(),
                None,
                control,
                cx,
            )
        }
        SettingItem::ResetAllSettings => {
            let is_default = *cfg == defaults;
            let control = Button::new("btn-reset-all-settings")
                .outline()
                .small()
                .disabled(is_default)
                .icon(PinaraIcon::Rebuild)
                .label(tr!("settings.general.reset_all_btn"))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.reset_all_app_settings(window, cx);
                }))
                .into_any_element();
            render_setting_row(
                "row-reset-all",
                item.label(),
                item.description(),
                None,
                control,
                cx,
            )
        }
        SettingItem::ThemeMode => {
            let track_bg = cx.theme().secondary;
            let active_bg = cx.theme().background;
            let fg_color = cx.theme().foreground;
            let muted_color = cx.theme().muted_foreground;
            let current = cfg.theme;
            let reset = (current != defaults.theme).then(|| {
                render_reset_link("reset-theme-mode", cx, |this, window, cx| {
                    this.update_app_settings(
                        |s| s.theme = AppSettings::default().theme,
                        window,
                        cx,
                    );
                })
            });

            let seg = |pref: AppThemePreference, icon: PinaraIcon| {
                let selected = current == pref;
                let text_color = if selected { fg_color } else { muted_color };
                h_flex()
                    .id(SharedString::from(format!("theme-seg-{pref:?}")))
                    .min_h(px(26.))
                    .py(px(3.))
                    .px(px(10.))
                    .gap(px(5.))
                    .items_center()
                    .rounded(px(ROW_RADIUS))
                    .cursor_pointer()
                    .when(selected, |el| el.bg(active_bg))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.update_app_settings(|s| s.theme = pref, window, cx);
                    }))
                    .child(icon.sized(15.).text_color(text_color))
                    .child(div().text_xs().text_color(text_color).child(pref.label()))
            };

            let control = h_flex()
                .p(px(2.))
                .gap(px(2.))
                .rounded(px(8.))
                .bg(track_bg)
                .child(seg(AppThemePreference::System, PinaraIcon::Contrast))
                .child(seg(AppThemePreference::Light, PinaraIcon::Sun))
                .child(seg(AppThemePreference::Dark, PinaraIcon::Moon))
                .into_any_element();

            render_setting_row(
                "row-theme-mode",
                item.label(),
                item.description(),
                reset,
                control,
                cx,
            )
        }
        SettingItem::ThemeCards => render_theme_preview_cards(wb, cx),
        SettingItem::UiFontFamily => render_ui_font_family_row(wb, cx),
        SettingItem::UiFontSize => {
            let val = cfg.ui_font_size;
            let reset = (val != defaults.ui_font_size).then(|| {
                render_reset_link("reset-ui-font-size", cx, |this, window, cx| {
                    this.update_app_settings(
                        |s| s.ui_font_size = AppSettings::default().ui_font_size,
                        window,
                        cx,
                    );
                })
            });
            let control = render_stepper(
                "step-ui-font-size",
                format!("{val}"),
                val <= MIN_UI_FONT_SIZE,
                val >= MAX_UI_FONT_SIZE,
                |this, window, cx| {
                    this.update_app_settings(
                        |s| s.ui_font_size = s.ui_font_size.saturating_sub(1).max(MIN_UI_FONT_SIZE),
                        window,
                        cx,
                    );
                },
                |this, window, cx| {
                    this.update_app_settings(
                        |s| s.ui_font_size = s.ui_font_size.saturating_add(1).min(MAX_UI_FONT_SIZE),
                        window,
                        cx,
                    );
                },
                cx,
            );
            render_setting_row(
                "row-ui-font-size",
                item.label(),
                item.description(),
                reset,
                control,
                cx,
            )
        }
        SettingItem::UiFontWeight => render_ui_font_weight_row(wb, cx),
        SettingItem::EditorFontSize => {
            let val = cfg.editor_font_size;
            let reset = (val != defaults.editor_font_size).then(|| {
                render_reset_link("reset-editor-font-size", cx, |this, window, cx| {
                    this.update_app_settings(
                        |s| s.editor_font_size = AppSettings::default().editor_font_size,
                        window,
                        cx,
                    );
                })
            });
            let control = render_stepper(
                "step-editor-font-size",
                format!("{val}"),
                val <= MIN_EDITOR_FONT_SIZE,
                val >= MAX_EDITOR_FONT_SIZE,
                |this, window, cx| {
                    this.update_app_settings(
                        |s| {
                            s.editor_font_size = s
                                .editor_font_size
                                .saturating_sub(1)
                                .max(MIN_EDITOR_FONT_SIZE)
                        },
                        window,
                        cx,
                    );
                },
                |this, window, cx| {
                    this.update_app_settings(
                        |s| {
                            s.editor_font_size = s
                                .editor_font_size
                                .saturating_add(1)
                                .min(MAX_EDITOR_FONT_SIZE)
                        },
                        window,
                        cx,
                    );
                },
                cx,
            );
            render_setting_row(
                "row-editor-font-size",
                item.label(),
                item.description(),
                reset,
                control,
                cx,
            )
        }
        SettingItem::TabWidth => {
            let val = cfg.tab_width;
            let reset = (val != defaults.tab_width).then(|| {
                render_reset_link("reset-tab-width", cx, |this, window, cx| {
                    this.update_app_settings(
                        |s| s.tab_width = AppSettings::default().tab_width,
                        window,
                        cx,
                    );
                })
            });
            let control = render_stepper(
                "step-tab-width",
                format!("{val}"),
                val <= MIN_TAB_WIDTH,
                val >= MAX_TAB_WIDTH,
                |this, window, cx| {
                    this.update_app_settings(
                        |s| s.tab_width = s.tab_width.saturating_sub(1).max(MIN_TAB_WIDTH),
                        window,
                        cx,
                    );
                },
                |this, window, cx| {
                    this.update_app_settings(
                        |s| s.tab_width = s.tab_width.saturating_add(1).min(MAX_TAB_WIDTH),
                        window,
                        cx,
                    );
                },
                cx,
            );
            render_setting_row(
                "row-tab-width",
                item.label(),
                item.description(),
                reset,
                control,
                cx,
            )
        }
        SettingItem::CompactFolders => {
            let reset = (cfg.compact_folders != defaults.compact_folders).then(|| {
                render_reset_link("reset-compact-folders", cx, |this, window, cx| {
                    this.update_app_settings(
                        |s| s.compact_folders = AppSettings::default().compact_folders,
                        window,
                        cx,
                    );
                })
            });
            let control = Switch::new("sw-compact-folders")
                .checked(cfg.compact_folders)
                .on_click(move |checked, window, cx| {
                    let val = *checked;
                    view.update(cx, |this, cx| {
                        this.update_app_settings(|s| s.compact_folders = val, window, cx);
                    });
                })
                .into_any_element();
            render_setting_row(
                "row-compact-folders",
                item.label(),
                item.description(),
                reset,
                control,
                cx,
            )
        }
        SettingItem::ShowHiddenAndIgnored => {
            let reset =
                (cfg.show_hidden_and_ignored != defaults.show_hidden_and_ignored).then(|| {
                    render_reset_link("reset-show-hidden", cx, |this, window, cx| {
                        this.update_app_settings(
                            |s| {
                                s.show_hidden_and_ignored =
                                    AppSettings::default().show_hidden_and_ignored
                            },
                            window,
                            cx,
                        );
                    })
                });
            let control = Switch::new("sw-show-hidden")
                .checked(cfg.show_hidden_and_ignored)
                .on_click(move |checked, window, cx| {
                    let val = *checked;
                    view.update(cx, |this, cx| {
                        this.update_app_settings(|s| s.show_hidden_and_ignored = val, window, cx);
                    });
                })
                .into_any_element();
            render_setting_row(
                "row-show-hidden",
                item.label(),
                item.description(),
                reset,
                control,
                cx,
            )
        }
        SettingItem::AutoReveal => {
            let reset = (cfg.auto_reveal != defaults.auto_reveal).then(|| {
                render_reset_link("reset-auto-reveal", cx, |this, window, cx| {
                    this.update_app_settings(
                        |s| s.auto_reveal = AppSettings::default().auto_reveal,
                        window,
                        cx,
                    );
                })
            });
            let control = Switch::new("sw-auto-reveal")
                .checked(cfg.auto_reveal)
                .on_click(move |checked, window, cx| {
                    let val = *checked;
                    view.update(cx, |this, cx| {
                        this.update_app_settings(|s| s.auto_reveal = val, window, cx);
                    });
                })
                .into_any_element();
            render_setting_row(
                "row-auto-reveal",
                item.label(),
                item.description(),
                reset,
                control,
                cx,
            )
        }
        SettingItem::UnsavedFilesPolicy => {
            let current = cfg.unsaved_files_policy;
            let reset = (current != defaults.unsaved_files_policy).then(|| {
                render_reset_link("reset-unsaved-policy", cx, |this, window, cx| {
                    this.update_app_settings(
                        |s| s.unsaved_files_policy = AppSettings::default().unsaved_files_policy,
                        window,
                        cx,
                    );
                })
            });
            let short_label = match current {
                UnsavedFilesPolicy::SaveWorkspaceModified => {
                    tr!("settings.general.unsaved_policy_save_short")
                }
                UnsavedFilesPolicy::SkipSave => tr!("settings.general.unsaved_policy_skip_short"),
            };
            let v_save = view.clone();
            let v_skip = view;
            let control = settings_select_trigger("setting-unsaved-policy-choice", short_label)
                .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                    let menu = ui::choice_menu(menu).max_w(px(SELECT_MENU_MAX_WIDTH));
                    let v1 = v_save.clone();
                    let v2 = v_skip.clone();
                    menu.item(
                        PopupMenuItem::new(tr!("settings.general.unsaved_policy_save_menu"))
                            .checked(current == UnsavedFilesPolicy::SaveWorkspaceModified)
                            .on_click(move |_, window, cx| {
                                v1.update(cx, |this, cx| {
                                    this.update_app_settings(
                                        |s| {
                                            s.unsaved_files_policy =
                                                UnsavedFilesPolicy::SaveWorkspaceModified
                                        },
                                        window,
                                        cx,
                                    );
                                });
                            }),
                    )
                    .item(
                        PopupMenuItem::new(tr!("settings.general.unsaved_policy_skip_menu"))
                            .checked(current == UnsavedFilesPolicy::SkipSave)
                            .on_click(move |_, window, cx| {
                                v2.update(cx, |this, cx| {
                                    this.update_app_settings(
                                        |s| s.unsaved_files_policy = UnsavedFilesPolicy::SkipSave,
                                        window,
                                        cx,
                                    );
                                });
                            }),
                    )
                })
                .into_any_element();
            render_setting_row(
                "row-unsaved-policy",
                item.label(),
                item.description(),
                reset,
                control,
                cx,
            )
        }
        SettingItem::BuildParallelJobs => {
            let val = cfg.build_parallel_jobs;
            let reset = (val != defaults.build_parallel_jobs).then(|| {
                render_reset_link("reset-parallel-jobs", cx, |this, window, cx| {
                    this.update_app_settings(
                        |s| s.build_parallel_jobs = AppSettings::default().build_parallel_jobs,
                        window,
                        cx,
                    );
                })
            });
            let label = if val == 0 {
                tr!("settings.general.parallel_jobs_auto").to_string()
            } else {
                format!("{val}")
            };
            let control = render_stepper(
                "step-parallel-jobs",
                label,
                val == 0,
                val >= MAX_BUILD_PARALLEL_JOBS,
                |this, window, cx| {
                    this.update_app_settings(
                        |s| s.build_parallel_jobs = s.build_parallel_jobs.saturating_sub(1),
                        window,
                        cx,
                    );
                },
                |this, window, cx| {
                    this.update_app_settings(
                        |s| {
                            s.build_parallel_jobs = s
                                .build_parallel_jobs
                                .saturating_add(1)
                                .min(MAX_BUILD_PARALLEL_JOBS)
                        },
                        window,
                        cx,
                    );
                },
                cx,
            );
            render_setting_row(
                "row-parallel-jobs",
                item.label(),
                item.description(),
                reset,
                control,
                cx,
            )
        }
        SettingItem::BuildFlashSuccess => toggle!(show_build_flash_success),
        SettingItem::BuildAutoScroll => {
            let reset = (cfg.build_auto_scroll != defaults.build_auto_scroll).then(|| {
                render_reset_link("reset-build-auto-scroll", cx, |this, window, cx| {
                    this.update_app_settings(
                        |s| s.build_auto_scroll = AppSettings::default().build_auto_scroll,
                        window,
                        cx,
                    );
                })
            });
            let control = Switch::new("sw-build-auto-scroll")
                .checked(cfg.build_auto_scroll)
                .on_click(move |checked, window, cx| {
                    let val = *checked;
                    view.update(cx, |this, cx| {
                        this.update_app_settings(|s| s.build_auto_scroll = val, window, cx);
                    });
                })
                .into_any_element();
            render_setting_row(
                "row-build-auto-scroll",
                item.label(),
                item.description(),
                reset,
                control,
                cx,
            )
        }
        SettingItem::BuildErrorsOnly => {
            let reset = (cfg.build_errors_only != defaults.build_errors_only).then(|| {
                render_reset_link("reset-build-errors-only", cx, |this, window, cx| {
                    this.update_app_settings(
                        |s| s.build_errors_only = AppSettings::default().build_errors_only,
                        window,
                        cx,
                    );
                })
            });
            let control = Switch::new("sw-build-errors-only")
                .checked(cfg.build_errors_only)
                .on_click(move |checked, window, cx| {
                    let val = *checked;
                    view.update(cx, |this, cx| {
                        this.update_app_settings(|s| s.build_errors_only = val, window, cx);
                    });
                })
                .into_any_element();
            render_setting_row(
                "row-build-errors-only",
                item.label(),
                item.description(),
                reset,
                control,
                cx,
            )
        }
        SettingItem::OpenCmakeProjectEntry => {
            let control = Button::new("btn-settings-open-cmake")
                .outline()
                .small()
                .icon(PinaraIcon::Layers)
                .label(tr!("settings.general.open_in_sidebar_btn"))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.close_settings_modal(window, cx);
                    this.open_cmake_project_panel(window, cx);
                }))
                .into_any_element();
            render_setting_row(
                "row-open-cmake-entry",
                item.label(),
                item.description(),
                None,
                control,
                cx,
            )
        }
        SettingItem::LspAutoStart => {
            let reset = (cfg.lsp_auto_start != defaults.lsp_auto_start).then(|| {
                render_reset_link("reset-lsp-auto-start", cx, |this, window, cx| {
                    this.update_app_settings(
                        |s| s.lsp_auto_start = AppSettings::default().lsp_auto_start,
                        window,
                        cx,
                    );
                })
            });
            let control = Switch::new("sw-lsp-auto-start")
                .checked(cfg.lsp_auto_start)
                .on_click(move |checked, window, cx| {
                    let val = *checked;
                    view.update(cx, |this, cx| {
                        this.update_app_settings(|s| s.lsp_auto_start = val, window, cx);
                    });
                })
                .into_any_element();
            render_setting_row(
                "row-lsp-auto-start",
                item.label(),
                item.description(),
                reset,
                control,
                cx,
            )
        }
        SettingItem::LspStatusSummary => {
            let status_label = wb.lsp_state.status_bar_label();
            let detail = wb
                .lsp_state
                .bound_target
                .as_ref()
                .map(|t| {
                    tr!(
                        "settings.general.lsp_bound_detail",
                        target = t,
                        count = wb.lsp_state.compile_commands_entry_count
                    )
                })
                .or_else(|| wb.lsp_state.unavailable_reason.clone())
                .unwrap_or_else(|| tr!("settings.general.lsp_highlight_only").to_string());
            let clangd_ready = wb.ready_tool_path(ToolKind::Clangd).is_some();
            let clangd_target = InstallTarget::Tool(ToolKind::Clangd);
            let clangd_installing = wb.quick_install.is_installing(clangd_target);
            let quick_install_ctrl = (!clangd_ready || clangd_installing).then(|| {
                render_quick_install_controls(
                    "settings-lsp-clangd",
                    clangd_target,
                    Some(tr!("settings.install.quick_install")),
                    true,
                    wb,
                    cx,
                )
            });

            h_flex()
                .id("row-lsp-status-summary")
                .w_full()
                .min_h(px(54.))
                .px(px(14.))
                .py(px(8.))
                .gap(px(12.))
                .items_center()
                .justify_between()
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(2.))
                        .child(
                            div()
                                .text_size(settings_row_text_size())
                                .text_color(cx.theme().foreground)
                                .child(status_label),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(detail),
                        ),
                )
                .child(
                    h_flex()
                        .gap(px(6.))
                        .items_center()
                        .flex_shrink_0()
                        .when(clangd_ready && !clangd_installing, |row| {
                            row.child(
                                Tag::success()
                                    .small()
                                    .child(tr!("settings.general.lsp_clangd_ready")),
                            )
                        })
                        .when(!clangd_ready && !clangd_installing, |row| {
                            row.child(
                                Tag::warning()
                                    .small()
                                    .child(tr!("settings.general.lsp_clangd_missing")),
                            )
                        })
                        .children(quick_install_ctrl),
                )
                .into_any_element()
        }
        SettingItem::LspActions => {
            let control = h_flex()
                .gap(px(6.))
                .child(
                    Button::new("btn-settings-lsp-panel")
                        .outline()
                        .small()
                        .label(tr!("settings.general.lsp_view_status_btn"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.close_settings_modal(window, cx);
                            this.on_open_lsp_panel(&OpenLspPanel, window, cx);
                        })),
                )
                .child(
                    Button::new("btn-settings-lsp-restart")
                        .outline()
                        .small()
                        .label(tr!("settings.general.lsp_restart_btn"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.on_restart_lsp_server(&RestartLspServer, window, cx);
                        })),
                )
                .child(
                    Button::new("btn-settings-lsp-toolchain")
                        .ghost()
                        .small()
                        .label(tr!("settings.general.lsp_configure_paths_btn"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.select_settings_page(SettingsPage::Toolchain, window, cx);
                        })),
                )
                .into_any_element();
            render_setting_row(
                "row-lsp-actions",
                tr!("settings.general.lsp_controls_label"),
                None,
                None,
                control,
                cx,
            )
        }
        SettingItem::DetectLanguageOnPaste => toggle!(detect_language_on_paste),
        SettingItem::DefaultNewFileLanguage => {
            let current = cfg.default_new_file_language.clone();
            let display = crate::editor::find_language_spec(&current).display;
            let view = cx.entity();
            let current_for_menu = current.clone();
            let control = settings_select_trigger("select-default-lang", display)
                .dropdown_menu_with_anchor(Anchor::BottomRight, move |mut menu, _, _| {
                    menu = ui::choice_menu(menu).max_w(px(SELECT_MENU_MAX_WIDTH));
                    for spec in crate::editor::ALL_LANGUAGES {
                        let v = view.clone();
                        menu = menu.item(
                            PopupMenuItem::new(spec.display)
                                .checked(current_for_menu.eq_ignore_ascii_case(spec.id))
                                .on_click(move |_, window, cx| {
                                    v.update(cx, |this, cx| {
                                        this.update_app_settings(
                                            |s| s.default_new_file_language = spec.id.to_string(),
                                            window,
                                            cx,
                                        );
                                    });
                                }),
                        );
                    }
                    menu
                })
                .into_any_element();
            render_setting_row(
                "row-default-lang",
                item.label(),
                item.description(),
                None,
                control,
                cx,
            )
        }
        SettingItem::ShowOutline => {
            let checked = cfg.show_outline;
            let control = Switch::new("sw-show-outline")
                .checked(checked)
                .on_click(cx.listener(|this, checked: &bool, window, cx| {
                    let val = *checked;
                    this.update_app_settings(|s| s.show_outline = val, window, cx);
                }))
                .into_any_element();
            render_setting_row(
                "row-show-outline",
                item.label(),
                item.description(),
                None,
                control,
                cx,
            )
        }
        SettingItem::ShowTreeFileCounts => {
            let checked = cfg.show_tree_file_counts;
            let control = Switch::new("sw-show-tree-counts")
                .checked(checked)
                .on_click(cx.listener(|this, checked: &bool, window, cx| {
                    let val = *checked;
                    this.update_app_settings(|s| s.show_tree_file_counts = val, window, cx);
                }))
                .into_any_element();
            render_setting_row(
                "row-show-tree-counts",
                item.label(),
                item.description(),
                None,
                control,
                cx,
            )
        }
        SettingItem::TreeSortOrder => {
            let current = cfg.tree_sort_order;
            let view = cx.entity();
            let control = settings_select_trigger("select-tree-sort", current.label())
                .dropdown_menu_with_anchor(Anchor::BottomRight, move |menu, _, _| {
                    let menu = ui::choice_menu(menu).max_w(px(SELECT_MENU_MAX_WIDTH));
                    let v1 = view.clone();
                    let v2 = view.clone();
                    menu.item(
                        PopupMenuItem::new(TreeSortOrder::NameAsc.label())
                            .checked(current == TreeSortOrder::NameAsc)
                            .on_click(move |_, window, cx| {
                                v1.update(cx, |this, cx| {
                                    this.update_app_settings(
                                        |s| s.tree_sort_order = TreeSortOrder::NameAsc,
                                        window,
                                        cx,
                                    );
                                });
                            }),
                    )
                    .item(
                        PopupMenuItem::new(TreeSortOrder::NameDesc.label())
                            .checked(current == TreeSortOrder::NameDesc)
                            .on_click(move |_, window, cx| {
                                v2.update(cx, |this, cx| {
                                    this.update_app_settings(
                                        |s| s.tree_sort_order = TreeSortOrder::NameDesc,
                                        window,
                                        cx,
                                    );
                                });
                            }),
                    )
                })
                .into_any_element();
            render_setting_row(
                "row-tree-sort",
                item.label(),
                item.description(),
                None,
                control,
                cx,
            )
        }
        SettingItem::FormatOnSave => {
            let checked = cfg.format_on_save;
            let control = Switch::new("sw-format-on-save")
                .checked(checked)
                .on_click(cx.listener(|this, checked: &bool, window, cx| {
                    let val = *checked;
                    this.update_app_settings(|s| s.format_on_save = val, window, cx);
                }))
                .into_any_element();
            render_setting_row(
                "row-format-on-save",
                item.label(),
                item.description(),
                None,
                control,
                cx,
            )
        }
        SettingItem::GitAiCommit => ai_commit::render(wb, cx),
        SettingItem::GitDetectedExecutable => {
            let detected = resolve_git_executable(cfg.git_path.as_deref());
            let detail = detected
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| tr!("settings.general.git_not_detected_detail").to_string());
            let control = h_flex()
                .gap_1p5()
                .items_center()
                .child(if detected.is_some() {
                    Tag::success()
                        .small()
                        .child(tr!("settings.general.git_available_tag"))
                } else {
                    Tag::warning()
                        .small()
                        .child(tr!("settings.general.git_not_detected_tag"))
                })
                .child(
                    Button::new("btn-settings-git-refresh")
                        .outline()
                        .small()
                        .label(tr!("settings.general.git_refresh_btn"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.refresh_git_status(window, cx);
                        })),
                )
                .into_any_element();
            render_setting_row(
                "row-git-exe",
                item.label(),
                Some(&detail),
                None,
                control,
                cx,
            )
        }
        SettingItem::GitShowTreeStatus => {
            let checked = cfg.git_show_tree_status;
            let control = Switch::new("sw-git-tree-status")
                .checked(checked)
                .on_click(cx.listener(|this, checked: &bool, window, cx| {
                    let val = *checked;
                    this.update_app_settings(|s| s.git_show_tree_status = val, window, cx);
                }))
                .into_any_element();
            render_setting_row(
                "row-git-tree-status",
                item.label(),
                item.description(),
                None,
                control,
                cx,
            )
        }
        SettingItem::GitStagingArea => {
            let checked = cfg.git_staging_area;
            let control = Switch::new("sw-git-staging-area")
                .checked(checked)
                .on_click(cx.listener(|this, checked: &bool, window, cx| {
                    let val = *checked;
                    this.update_app_settings(|s| s.git_staging_area = val, window, cx);
                }))
                .into_any_element();
            render_setting_row(
                "row-git-staging-area",
                item.label(),
                item.description(),
                None,
                control,
                cx,
            )
        }
        SettingItem::GitShowLineCounts => {
            let checked = cfg.git_show_line_counts;
            let control = Switch::new("sw-git-line-counts")
                .checked(checked)
                .on_click(cx.listener(|this, checked: &bool, window, cx| {
                    let val = *checked;
                    this.update_app_settings(|s| s.git_show_line_counts = val, window, cx);
                }))
                .into_any_element();
            render_setting_row(
                "row-git-line-counts",
                item.label(),
                item.description(),
                None,
                control,
                cx,
            )
        }
        SettingItem::GitLogInEditor => {
            let checked = cfg.git_log_in_editor;
            let control = Switch::new("sw-git-log-in-editor")
                .checked(checked)
                .on_click(cx.listener(|this, checked: &bool, window, cx| {
                    let val = *checked;
                    this.update_app_settings(|s| s.git_log_in_editor = val, window, cx);
                }))
                .into_any_element();
            render_setting_row(
                "row-git-log-in-editor",
                item.label(),
                item.description(),
                None,
                control,
                cx,
            )
        }
        SettingItem::GitConfirmCommitAll => {
            let checked = cfg.git_confirm_commit_all;
            let control = Switch::new("sw-git-commit-all")
                .checked(checked)
                .on_click(cx.listener(|this, checked: &bool, window, cx| {
                    let val = *checked;
                    this.update_app_settings(|s| s.git_confirm_commit_all = val, window, cx);
                }))
                .into_any_element();
            render_setting_row(
                "row-git-commit-all",
                item.label(),
                item.description(),
                None,
                control,
                cx,
            )
        }
        SettingItem::TerminalDefaultShell => {
            let detected = wb.terminal_panel.detected_shells.clone();
            let shells_detecting = wb.terminal_panel.shells_detecting;
            let configured = cfg.terminal_shell.clone();
            let resolved = resolve_default_shell(configured.as_deref(), &detected);
            let current_label = match configured.as_deref() {
                None => tr!(
                    "settings.general.terminal_auto_default_label",
                    name = &resolved.name
                ),
                Some(_) => resolved.name.clone(),
            };
            let reset = configured.is_some().then(|| {
                render_reset_link("reset-terminal-shell", cx, |this, window, cx| {
                    this.update_app_settings(|s| s.terminal_shell = None, window, cx);
                })
            });
            let v_menu = view.clone();
            let configured_for_menu = configured.clone();
            let dropdown = settings_select_trigger("setting-terminal-shell-choice", current_label)
                .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                    menu = ui::choice_menu(menu).max_w(px(SELECT_MENU_MAX_WIDTH));
                    let v_auto = v_menu.clone();
                    menu = menu.item(
                        PopupMenuItem::new(tr!("settings.general.terminal_auto_powershell_menu"))
                            .checked(configured_for_menu.is_none())
                            .on_click(move |_, window, cx| {
                                v_auto.update(cx, |this, cx| {
                                    this.update_app_settings(
                                        |s| s.terminal_shell = None,
                                        window,
                                        cx,
                                    );
                                });
                            }),
                    );
                    menu = menu.separator();
                    if !detected.is_empty() {
                        for shell in &detected {
                            let cmd = shell.command.clone();
                            let is_sel = configured_for_menu
                                .as_deref()
                                .is_some_and(|c| shell_commands_equal(c, &cmd));
                            let name = SharedString::from(shell.name.clone());
                            let command = SharedString::from(shell.command.clone());
                            let v_item = v_menu.clone();
                            // Name stays readable; the (possibly long) command is muted and ellipsized.
                            let item = PopupMenuItem::element(move |_, cx| {
                                h_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_2()
                                    .child(div().flex_shrink_0().child(name.clone()))
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .child(command.clone()),
                                    )
                            })
                            .accessibility_label(format!("{} ({})", shell.name, shell.command));
                            menu =
                                menu.item(item.checked(is_sel).on_click(move |_, window, cx| {
                                    let chosen = cmd.clone();
                                    v_item.update(cx, |this, cx| {
                                        this.update_app_settings(
                                            |s| s.terminal_shell = Some(chosen.clone()),
                                            window,
                                            cx,
                                        );
                                    });
                                }));
                        }
                    } else if shells_detecting {
                        menu = menu.item(PopupMenuItem::label(tr!(
                            "settings.general.terminal_scanning_shells"
                        )));
                    } else {
                        menu = menu.item(PopupMenuItem::label(tr!(
                            "settings.general.terminal_no_shells_found"
                        )));
                    }
                    menu
                });
            let refresh_btn = Button::new("setting-terminal-shell-refresh")
                .ghost()
                .with_size(px(ui::ICON_BTN_TOOLBAR))
                .icon(PinaraIcon::Refresh)
                .disabled(shells_detecting)
                .tooltip(tr!("settings.general.terminal_refresh_tooltip"))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.refresh_detected_terminal_shells(cx);
                }));
            let control = h_flex()
                .gap_1()
                .items_center()
                .child(dropdown)
                .child(refresh_btn)
                .into_any_element();
            render_setting_row(
                "row-terminal-default-shell",
                item.label(),
                item.description(),
                reset,
                control,
                cx,
            )
        }
        SettingItem::TerminalFontSize => {
            let val = cfg.terminal_font_size;
            let reset = (val != defaults.terminal_font_size).then(|| {
                render_reset_link("reset-terminal-font-size", cx, |this, window, cx| {
                    this.update_app_settings(
                        |s| s.terminal_font_size = AppSettings::default().terminal_font_size,
                        window,
                        cx,
                    );
                })
            });
            let control = render_stepper(
                "terminal-font-size",
                format!("{val} px"),
                val <= MIN_TERMINAL_FONT_SIZE,
                val >= MAX_TERMINAL_FONT_SIZE,
                |this, window, cx| {
                    this.update_app_settings(
                        |s| {
                            s.terminal_font_size = s
                                .terminal_font_size
                                .saturating_sub(1)
                                .max(MIN_TERMINAL_FONT_SIZE);
                        },
                        window,
                        cx,
                    );
                },
                |this, window, cx| {
                    this.update_app_settings(
                        |s| {
                            s.terminal_font_size = s
                                .terminal_font_size
                                .saturating_add(1)
                                .min(MAX_TERMINAL_FONT_SIZE);
                        },
                        window,
                        cx,
                    );
                },
                cx,
            );
            render_setting_row(
                "row-terminal-font-size",
                item.label(),
                item.description(),
                reset,
                control,
                cx,
            )
        }
        SettingItem::TerminalLineHeight => render_terminal_line_height_row(wb, cx),
        SettingItem::TerminalCursorStyle => render_terminal_cursor_style_row(wb, cx),
        SettingItem::TerminalCopyOnSelect => {
            let checked = cfg.terminal_copy_on_select;
            let reset = (checked != defaults.terminal_copy_on_select).then(|| {
                render_reset_link("reset-terminal-copy-on-select", cx, |this, window, cx| {
                    this.update_app_settings(
                        |s| {
                            s.terminal_copy_on_select =
                                AppSettings::default().terminal_copy_on_select
                        },
                        window,
                        cx,
                    );
                })
            });
            let control = Switch::new("sw-terminal-copy-on-select")
                .checked(checked)
                .on_click(cx.listener(|this, checked: &bool, window, cx| {
                    let val = *checked;
                    this.update_app_settings(|s| s.terminal_copy_on_select = val, window, cx);
                }))
                .into_any_element();
            render_setting_row(
                "row-terminal-copy-on-select",
                item.label(),
                item.description(),
                reset,
                control,
                cx,
            )
        }
        SettingItem::TerminalRightClickMenu => render_terminal_right_click_menu_row(wb, cx),
        SettingItem::ModuleGit => {
            let checked = cfg.git_enabled;
            let control = Switch::new("sw-module-git")
                .checked(checked)
                .on_click(cx.listener(|this, checked: &bool, window, cx| {
                    let val = *checked;
                    this.update_app_settings(|s| s.git_enabled = val, window, cx);
                    if val {
                        this.refresh_git_status(window, cx);
                    }
                }))
                .into_any_element();
            render_setting_row(
                "row-module-git",
                item.label(),
                item.description(),
                None,
                control,
                cx,
            )
        }
        SettingItem::ModuleTerminal => {
            let checked = cfg.terminal_enabled;
            let control = Switch::new("sw-module-terminal")
                .checked(checked)
                .on_click(cx.listener(|this, checked: &bool, window, cx| {
                    let val = *checked;
                    this.update_app_settings(|s| s.terminal_enabled = val, window, cx);
                    if !val {
                        this.terminal_panel.close_all();
                        this.terminal_panel_visible = false;
                        cx.notify();
                    }
                }))
                .into_any_element();
            render_setting_row(
                "row-module-terminal",
                item.label(),
                item.description(),
                None,
                control,
                cx,
            )
        }
        SettingItem::ModuleLsp => {
            let checked = cfg.lsp_module_enabled;
            let control = Switch::new("sw-module-lsp")
                .checked(checked)
                .on_click(cx.listener(|this, checked: &bool, window, cx| {
                    let val = *checked;
                    this.update_app_settings(|s| s.lsp_module_enabled = val, window, cx);
                }))
                .into_any_element();
            render_setting_row(
                "row-module-lsp",
                item.label(),
                item.description(),
                None,
                control,
                cx,
            )
        }
        SettingItem::ModuleEmbedded => {
            let checked = cfg.embedded_module_enabled;
            let control = Switch::new("sw-module-embedded")
                .checked(checked)
                .on_click(cx.listener(|this, checked: &bool, window, cx| {
                    let val = *checked;
                    this.update_app_settings(|s| s.embedded_module_enabled = val, window, cx);
                }))
                .into_any_element();
            render_setting_row(
                "row-module-embedded",
                item.label(),
                item.description(),
                None,
                control,
                cx,
            )
        }
    }
}

/// Renders the `SettingItem::UiFontFamily` (`字体`) setting row with inline reset link and
/// searchable, virtualized system font picker popover.
#[inline(never)]
fn render_ui_font_family_row(
    wb: &PinaraWorkbench,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    render_font_family_row(FontTarget::Interface, wb, cx)
}

#[inline(never)]
fn render_font_family_row(
    target: FontTarget,
    wb: &PinaraWorkbench,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let (item, row_id, reset_id, choice_id, popover_id) = match target {
        FontTarget::Interface => (
            SettingItem::UiFontFamily,
            "row-ui-font-family",
            "reset-ui-font-family",
            "setting-ui-font-family-choice",
            "setting-ui-font-family-popover",
        ),
        FontTarget::Editor => (
            SettingItem::EditorFontFamily,
            "row-editor-font-family",
            "reset-editor-font-family",
            "setting-editor-font-family-choice",
            "setting-editor-font-family-popover",
        ),
        FontTarget::Terminal => (
            SettingItem::TerminalFontFamily,
            "row-terminal-font-family",
            "reset-terminal-font-family",
            "setting-terminal-font-family-choice",
            "setting-terminal-font-family-popover",
        ),
    };
    let configured = target.family(&wb.settings_ui.config).clone();
    let missing_font = configured
        .as_deref()
        .filter(|name| {
            !wb.settings_ui
                .available_fonts
                .iter()
                .any(|installed| installed.to_lowercase() == name.to_lowercase())
        })
        .map(|name| tr!("settings.typography.missing_font", name = name));
    let active_label: SharedString = match configured
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(name) => SharedString::from(name.to_string()),
        None => SharedString::from(target.default_label()),
    };
    let reset = configured.is_some().then(|| {
        render_reset_link(reset_id, cx, move |this, window, cx| {
            this.settings_ui.close_font_picker(window, cx);
            this.update_app_settings(|settings| target.set_family(settings, None), window, cx);
        })
    });

    let trigger = settings_select_trigger(choice_id, active_label);

    let view_open = cx.entity();
    let view_body = cx.entity();
    let search_focus = wb.settings_ui.font_search_input.read(cx).focus_handle(cx);
    let picker_open = wb.settings_ui.open
        && wb.settings_ui.font_picker_open
        && wb.settings_ui.font_picker_target == target;

    let control = Popover::new(popover_id)
        .anchor(Anchor::TopRight)
        .appearance(true)
        .overlay_closable(true)
        .p(px(6.))
        .open(picker_open)
        .track_focus(&search_focus)
        .on_open_change(move |is_open, window, cx| {
            let open_now = *is_open;
            view_open.update(cx, |this, cx| {
                if !open_now && this.settings_ui.font_picker_target != target {
                    return;
                }
                if this.settings_ui.font_picker_target != target {
                    this.settings_ui.clear_font_search(window, cx);
                }
                this.settings_ui.font_picker_target = target;
                this.settings_ui.font_picker_open = open_now;
                if !open_now {
                    this.settings_ui.clear_font_search(window, cx);
                } else {
                    let state = &mut this.settings_ui;
                    let choices = target.choices(
                        &state.available_fonts,
                        target.family(&state.config).as_deref(),
                        &state.font_search_query,
                    );
                    state.font_picker_selected_index =
                        target.selected_index(&choices, &state.config);
                    let default_offset = usize::from(choices.first().is_some_and(Option::is_none));
                    state.font_list_scroll_handle.scroll_to_item(
                        state
                            .font_picker_selected_index
                            .saturating_sub(default_offset),
                        ScrollStrategy::Nearest,
                    );
                }
                cx.notify();
            });
        })
        .trigger(trigger)
        .content(move |_, window, popover_cx| {
            let popover_entity = popover_cx.entity();
            let v = view_body.clone();
            v.update(popover_cx, |this, cx| {
                render_font_picker_popover_body(target, this, popover_entity, window, cx)
            })
        })
        .into_any_element();

    render_setting_row(
        row_id,
        item.label(),
        missing_font.as_deref().or_else(|| {
            if target == FontTarget::Terminal {
                Some(tr!("settings.typography.terminal_font_hint"))
            } else {
                item.description()
            }
        }),
        reset,
        control,
        cx,
    )
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn render_font_picker_option_row(
    target: FontTarget,
    id: SharedString,
    display_label: SharedString,
    preview_font_family: SharedString,
    is_active: bool,
    is_selected: bool,
    row_height_px: f32,
    text_fg: Hsla,
    primary_fg: Hsla,
    hover_bg: Hsla,
    active_bg: Hsla,
    target_value: Option<String>,
    wb_entity: Entity<PinaraWorkbench>,
    popover_entity: Entity<PopoverState>,
) -> AnyElement {
    h_flex()
        .id(id)
        .w_full()
        .h(px(row_height_px))
        .px(px(8.))
        .gap(px(8.))
        .items_center()
        .justify_between()
        .rounded(px(ROW_RADIUS))
        .cursor_pointer()
        .when(is_active, |row| row.bg(active_bg))
        .when(is_selected && !is_active, |row| row.bg(hover_bg))
        .when(!is_active, |row| row.hover(move |s| s.bg(hover_bg)))
        .on_click(move |_, window, cx| {
            let chosen = target_value.clone();
            popover_entity.update(cx, |pstate, cx| pstate.dismiss(window, cx));
            wb_entity.update(cx, |this, cx| {
                if this.settings_ui.font_picker_target != target {
                    return;
                }
                this.settings_ui.close_font_picker(window, cx);
                this.update_app_settings(
                    |settings| target.set_family(settings, chosen.clone()),
                    window,
                    cx,
                );
            });
        })
        .child(
            div()
                .flex_1()
                .min_w_0()
                .font_family(preview_font_family)
                .text_size(settings_row_text_size())
                .text_color(text_fg)
                .truncate()
                .child(display_label),
        )
        .when(is_active, |row| {
            row.child(PinaraIcon::Check.sized(14.).text_color(primary_fg))
        })
        .into_any_element()
}

/// Renders the searchable, scrollable font picker popover body (`系统默认` at top + virtualized
/// list of matching installed OS fonts, each rendered in its own `.font_family(...)`).
#[inline(never)]
fn render_font_picker_popover_body(
    target: FontTarget,
    wb: &PinaraWorkbench,
    popover_entity: Entity<PopoverState>,
    window: &mut Window,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let theme = cx.theme();
    let ui_font = theme.font_family.clone();
    let ui_weight = FontWeight(wb.settings_ui.config.ui_font_weight as f32);
    let border_color = theme.border;
    let muted_fg = theme.muted_foreground;
    let fg = theme.foreground;
    let primary_fg = theme.button_primary_foreground;
    let hover_bg = theme.accent;
    let active_bg = theme.button_primary;

    let query = wb.settings_ui.font_search_query.trim().to_string();
    let configured = target.family(&wb.settings_ui.config).clone();
    let choices = target.choices(
        &wb.settings_ui.available_fonts,
        configured.as_deref(),
        &query,
    );
    let filtered: Vec<SharedString> = choices.iter().filter_map(Clone::clone).collect();
    let sys_default_label = target.default_label();
    let sys_default_matches = choices.first().is_some_and(Option::is_none);
    let selected_index = wb
        .settings_ui
        .font_picker_selected_index
        .min(choices.len().saturating_sub(1));
    let is_sys_default_active = configured.is_none();

    let rem_px: f32 = window.rem_size().into();
    let row_h_px = (rem_px * 1.75).max(28.0);
    let view = cx.entity();

    let sys_row = render_font_picker_option_row(
        target,
        SharedString::from("font-opt-system-default"),
        SharedString::from(sys_default_label),
        target.default_family(&wb.settings_ui.config),
        is_sys_default_active,
        selected_index == 0 && sys_default_matches,
        row_h_px,
        fg,
        primary_fg,
        hover_bg,
        active_bg,
        None,
        view.clone(),
        popover_entity.clone(),
    );

    let list_section: Option<AnyElement> = if !filtered.is_empty() {
        let count = filtered.len();
        let visible_rows = count.min(FONT_PICKER_MAX_VISIBLE_ROWS);
        let list_h = px(visible_rows as f32 * row_h_px);
        let scroll_handle = wb.settings_ui.font_list_scroll_handle.clone();
        let fonts_rc = std::rc::Rc::new(filtered);
        let configured_for_list = configured;
        let view_list = view.clone();
        let pop_list = popover_entity.clone();

        let vlist = uniform_list("settings-ui-font-family-list", count, move |range, _, _| {
            let mut rows = Vec::with_capacity(range.len());
            for ix in range {
                if let Some(family) = fonts_rc.get(ix) {
                    let is_active = configured_for_list
                        .as_deref()
                        .is_some_and(|c| c.to_lowercase() == family.to_lowercase());
                    rows.push(render_font_picker_option_row(
                        target,
                        SharedString::from(format!("font-opt-{ix}")),
                        family.clone(),
                        family.clone(),
                        is_active,
                        ix + usize::from(sys_default_matches) == selected_index,
                        row_h_px,
                        fg,
                        primary_fg,
                        hover_bg,
                        active_bg,
                        Some(family.to_string()),
                        view_list.clone(),
                        pop_list.clone(),
                    ));
                }
            }
            rows
        })
        .size_full()
        .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::FitList)
        .track_scroll(&scroll_handle);

        Some(
            v_flex()
                .w_full()
                .child(div().w_full().h(px(1.)).my(px(4.)).bg(border_color))
                .child(
                    div()
                        .relative()
                        .w_full()
                        .h(list_h)
                        .child(vlist)
                        .vertical_scrollbar(&scroll_handle),
                )
                .into_any_element(),
        )
    } else if !sys_default_matches {
        Some(
            v_flex()
                .w_full()
                .child(div().w_full().h(px(1.)).my(px(4.)).bg(border_color))
                .child(
                    div()
                        .w_full()
                        .px(px(10.))
                        .py(px(10.))
                        .text_xs()
                        .text_center()
                        .text_color(muted_fg)
                        .child(tr!("settings.general.ui_font_family_no_matches")),
                )
                .into_any_element(),
        )
    } else {
        None
    };

    let pop_esc = popover_entity;
    let wb_esc = view;

    v_flex()
        .id("settings-ui-font-picker-body")
        .w(px(FONT_PICKER_WIDTH))
        .font_family(ui_font)
        .font_weight(ui_weight)
        .capture_key_down(move |event: &KeyDownEvent, window, cx| {
            if wb_esc
                .read(cx)
                .settings_ui
                .font_search_input
                .read(cx)
                .is_composing()
            {
                return;
            }
            if event.keystroke.key == "escape" {
                pop_esc.update(cx, |pstate, cx| pstate.dismiss(window, cx));
                wb_esc.update(cx, |this, cx| {
                    this.settings_ui.close_font_picker(window, cx);
                    cx.notify();
                });
                cx.stop_propagation();
            } else if matches!(event.keystroke.key.as_str(), "up" | "down" | "enter") {
                let mut dismiss = false;
                wb_esc.update(cx, |this, cx| {
                    if this.settings_ui.font_picker_target != target {
                        return;
                    }
                    let state = &mut this.settings_ui;
                    let choices = target.choices(
                        &state.available_fonts,
                        target.family(&state.config).as_deref(),
                        &state.font_search_query,
                    );
                    if choices.is_empty() {
                        return;
                    }
                    let current = state.font_picker_selected_index.min(choices.len() - 1);
                    match event.keystroke.key.as_str() {
                        "up" => state.font_picker_selected_index = current.saturating_sub(1),
                        "down" => {
                            state.font_picker_selected_index = (current + 1).min(choices.len() - 1);
                        }
                        "enter" => {
                            let family = choices[current].as_ref().map(ToString::to_string);
                            this.settings_ui.close_font_picker(window, cx);
                            this.update_app_settings(
                                |settings| target.set_family(settings, family.clone()),
                                window,
                                cx,
                            );
                            dismiss = true;
                            return;
                        }
                        _ => unreachable!(),
                    }
                    let default_offset = usize::from(choices.first().is_some_and(Option::is_none));
                    state.font_list_scroll_handle.scroll_to_item(
                        state
                            .font_picker_selected_index
                            .saturating_sub(default_offset),
                        ScrollStrategy::Nearest,
                    );
                    cx.notify();
                });
                if dismiss {
                    pop_esc.update(cx, |pstate, cx| pstate.dismiss(window, cx));
                }
                cx.stop_propagation();
            }
        })
        .child(
            div().w_full().pb(px(6.)).child(
                Input::new(&wb.settings_ui.font_search_input)
                    .small()
                    .cleanable(true)
                    .prefix(PinaraIcon::Search.sized(14.).text_color(muted_fg)),
            ),
        )
        .when(sys_default_matches, |body| body.child(sys_row))
        .children(list_section)
        .into_any_element()
}

/// Renders the `SettingItem::UiFontWeight` (`字重`) stepper (`100..=900`, step `100`) row.
#[inline(never)]
fn render_ui_font_weight_row(
    wb: &PinaraWorkbench,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    typography::render_font_weight_row(FontTarget::Interface, wb, cx)
}

/// Mini-window preview grid for light and dark themes.
#[inline(never)]
fn render_theme_preview_cards(
    wb: &PinaraWorkbench,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let theme = cx.theme();
    let current = wb.settings_ui.config.theme;
    let base_weight = FontWeight(wb.settings_ui.config.ui_font_weight as f32);
    let selected_weight = FontWeight(
        wb.settings_ui
            .config
            .ui_font_weight
            .saturating_add(100)
            .min(MAX_UI_FONT_WEIGHT) as f32,
    );
    let ring_color = theme.primary;
    let border_color = theme.border;
    let text_fg = theme.foreground;
    let muted_fg = theme.muted_foreground;

    let preview_tile = |pref: AppThemePreference,
                        name: &'static str,
                        frame_bg: Hsla,
                        card_bg: Hsla,
                        accent_bar: Hsla,
                        code_a: Hsla,
                        code_b: Hsla,
                        line_muted: Hsla| {
        let selected = current == pref;
        v_flex()
            .id(SharedString::from(format!("theme-card-{pref:?}")))
            .w(px(156.))
            .gap(px(6.))
            .items_center()
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, window, cx| {
                this.update_app_settings(|s| s.theme = pref, window, cx);
            }))
            .child(
                div()
                    .w(px(156.))
                    .h(px(88.))
                    .p(px(2.))
                    .rounded(px(9.))
                    .border_2()
                    .border_color(if selected {
                        ring_color
                    } else {
                        theme.transparent
                    })
                    .child(
                        div()
                            .size_full()
                            .rounded(px(6.))
                            .bg(frame_bg)
                            .border_1()
                            .border_color(border_color)
                            .p(px(5.))
                            .flex()
                            .gap(px(5.))
                            // Mini sidebar
                            .child(
                                v_flex()
                                    .w(px(38.))
                                    .h_full()
                                    .rounded(px(4.))
                                    .bg(card_bg)
                                    .p(px(4.))
                                    .gap(px(4.))
                                    .child(div().w(px(22.)).h(px(3.)).rounded_full().bg(line_muted))
                                    .child(div().w(px(26.)).h(px(3.)).rounded_full().bg(accent_bar))
                                    .child(div().w(px(18.)).h(px(3.)).rounded_full().bg(line_muted))
                                    .child(
                                        div().w(px(24.)).h(px(3.)).rounded_full().bg(line_muted),
                                    ),
                            )
                            // Mini editor card
                            .child(
                                v_flex()
                                    .flex_1()
                                    .h_full()
                                    .rounded(px(4.))
                                    .bg(card_bg)
                                    .p(px(5.))
                                    .gap(px(5.))
                                    .child(
                                        h_flex()
                                            .gap(px(4.))
                                            .child(
                                                div()
                                                    .w(px(26.))
                                                    .h(px(4.))
                                                    .rounded_full()
                                                    .bg(accent_bar),
                                            )
                                            .child(
                                                div()
                                                    .w(px(18.))
                                                    .h(px(4.))
                                                    .rounded_full()
                                                    .bg(line_muted),
                                            ),
                                    )
                                    .child(div().w(px(52.)).h(px(3.)).rounded_full().bg(code_a))
                                    .child(
                                        div()
                                            .ml(px(8.))
                                            .w(px(64.))
                                            .h(px(3.))
                                            .rounded_full()
                                            .bg(code_b),
                                    )
                                    .child(
                                        div()
                                            .ml(px(8.))
                                            .w(px(44.))
                                            .h(px(3.))
                                            .rounded_full()
                                            .bg(line_muted),
                                    )
                                    .child(div().w(px(36.)).h(px(3.)).rounded_full().bg(code_a)),
                            ),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .font_weight(if selected {
                        selected_weight
                    } else {
                        base_weight
                    })
                    .text_color(if selected { text_fg } else { muted_fg })
                    .child(name),
            )
    };

    h_flex()
        .w_full()
        .px(px(14.))
        .py(px(12.))
        .gap(px(16.))
        .flex_wrap()
        .children([false, true].map(|dark| {
            let scheme = if dark {
                wb.settings_ui.config.dark_scheme
            } else {
                wb.settings_ui.config.light_scheme
            };
            let pref = if dark {
                AppThemePreference::Dark
            } else {
                AppThemePreference::Light
            };
            let p = ui::palette::palette(scheme, dark);
            preview_tile(
                pref,
                pref.label(),
                rgb(p.panel).into(),
                rgb(p.paper).into(),
                rgb(p.accent).into(),
                rgb(p.keyword).into(),
                rgb(p.string).into(),
                rgb(p.subtle).into(),
            )
        }))
        .into_any_element()
}

fn scrollable_page(id: &'static str, sections: Vec<AnyElement>) -> AnyElement {
    v_flex()
        .id(id)
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_y_scrollbar()
        .px(px(20.))
        .pb(px(24.))
        .gap(px(16.))
        .children(sections)
        .into_any_element()
}

#[inline(never)]
fn render_transfer_preferences(
    wb: &PinaraWorkbench,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let item = SettingItem::TransferPreferences;
    let busy = wb.preference_transfer.busy();
    let controls = h_flex()
        .gap_2()
        .child(
            Button::new("settings-import")
                .small()
                .outline()
                .label(tr!("settings.transfer.import"))
                .disabled(busy)
                .on_click(cx.listener(|wb, _, window, cx| wb.import_preferences(window, cx))),
        )
        .child(
            Button::new("settings-export")
                .small()
                .outline()
                .label(tr!("settings.transfer.export"))
                .disabled(busy)
                .on_click(cx.listener(|wb, _, window, cx| wb.export_preferences(window, cx))),
        );
    render_setting_row(
        "settings-transfer",
        item.label(),
        item.description(),
        None,
        controls.into_any_element(),
        cx,
    )
}

#[inline(never)]
fn render_general_page(wb: &PinaraWorkbench, cx: &mut Context<PinaraWorkbench>) -> AnyElement {
    let mut sections = vec![
        render_group(
            Some(tr!("settings.general.group_language")),
            vec![render_item_row(SettingItem::Language, wb, cx)],
            cx,
        ),
        render_group(
            Some(tr!("settings.general.group_network")),
            vec![render_item_row(SettingItem::NetworkProxy, wb, cx)],
            cx,
        ),
        render_group(
            Some(tr!("settings.general.group_save_and_exit")),
            vec![
                render_item_row(SettingItem::AutoSave, wb, cx),
                render_item_row(SettingItem::ConfirmCloseDirty, wb, cx),
                render_item_row(SettingItem::OfferExitDrafts, wb, cx),
            ],
            cx,
        ),
        render_group(
            Some(tr!("settings.general.group_workbench_startup")),
            vec![
                render_item_row(SettingItem::StartupView, wb, cx),
                render_item_row(SettingItem::RestoreWorkspace, wb, cx),
                render_item_row(SettingItem::RestoreEditorTabs, wb, cx),
                render_item_row(SettingItem::RememberRecentFiles, wb, cx),
                render_item_row(SettingItem::RememberRecentFolders, wb, cx),
                render_item_row(SettingItem::ShowSidebarOnStartup, wb, cx),
                render_item_row(SettingItem::ShowBottomPanelOnStartup, wb, cx),
            ],
            cx,
        ),
        render_group(
            Some(tr!("settings.general.group_workspace_trust")),
            vec![
                render_item_row(SettingItem::AutoTrustNewWorkspaces, wb, cx),
                render_item_row(SettingItem::WorkspaceTrustDecisions, wb, cx),
            ],
            cx,
        ),
        render_group(
            Some(tr!("settings.general.group_settings_file")),
            vec![
                render_item_row(SettingItem::TransferPreferences, wb, cx),
                render_item_row(SettingItem::ResetAllSettings, wb, cx),
            ],
            cx,
        ),
    ];
    if let Some(preview) = wb.render_preference_transfer_preview(cx) {
        sections.insert(0, preview);
    }
    scrollable_page("settings-page-general", sections)
}

#[inline(never)]
fn render_appearance_page(wb: &PinaraWorkbench, cx: &mut Context<PinaraWorkbench>) -> AnyElement {
    let sections = vec![
        render_group(
            Some(tr!("settings.general.group_theme")),
            vec![
                render_item_row(SettingItem::ThemeMode, wb, cx),
                render_item_row(SettingItem::ThemeCards, wb, cx),
                render_item_row(SettingItem::LightScheme, wb, cx),
                render_item_row(SettingItem::DarkScheme, wb, cx),
                render_item_row(SettingItem::CustomTheme, wb, cx),
            ],
            cx,
        ),
        render_group(
            Some(tr!("settings.general.group_font")),
            vec![
                render_item_row(SettingItem::UiFontFamily, wb, cx),
                render_item_row(SettingItem::UiFontSize, wb, cx),
                render_item_row(SettingItem::UiFontWeight, wb, cx),
            ],
            cx,
        ),
        render_group(
            Some(tr!("settings.general.group_interface")),
            vec![
                render_item_row(SettingItem::UiZoom, wb, cx),
                render_item_row(SettingItem::Animations, wb, cx),
                render_item_row(SettingItem::RememberWindowPosition, wb, cx),
                render_item_row(SettingItem::ShowStatusBar, wb, cx),
            ],
            cx,
        ),
        render_group(
            Some(tr!("settings.preferences.background")),
            vec![
                render_item_row(SettingItem::BackgroundImage, wb, cx),
                render_item_row(SettingItem::BackgroundOpacity, wb, cx),
                render_item_row(SettingItem::BackgroundFit, wb, cx),
            ],
            cx,
        ),
    ];
    scrollable_page("settings-page-appearance", sections)
}

#[inline(never)]
fn render_editor_page(wb: &PinaraWorkbench, cx: &mut Context<PinaraWorkbench>) -> AnyElement {
    use SettingItem::*;
    let groups: &[&[SettingItem]] = &[
        &[
            EditorFontFamily,
            EditorFontSize,
            EditorFontWeight,
            EditorLineHeight,
            EditorFontLigatures,
            EditorItalicComments,
            WheelZoom,
        ],
        &[TabWidth, InsertSpaces, SmartIndent],
        &[PairBrackets, PairQuotes, PairCjk],
        &[DragEdit, VimMode, VimClipboard],
        &[
            LineNumbers,
            RelativeLineNumbers,
            IndentGuides,
            CodeFolding,
            Minimap,
            EditorRulers,
            ScrollBeyondLastLine,
            SmoothScroll,
        ],
        &[
            BracketGuides,
            HorizontalBracketGuides,
            HighlightBrackets,
            StickyScroll,
            ColorPreview,
            InlineDiagnostics,
        ],
        &[
            WordWrap,
            RenderWhitespace,
            RenderLineEndings,
            AlignDelimited,
        ],
        &[DiffInline, DiffCollapseUnchanged],
        &[EditorCursorStyle, CursorBlinking, CursorMotion],
        &[
            FullTabNames,
            PreviewTabs,
            ShowDirtyIndicator,
            CloseTabOnDoubleClick,
            NewFileOnDoubleClick,
            MaxTabs,
        ],
        &[DefaultNewFileLanguage, DetectLanguageOnPaste],
    ];
    let sections = groups
        .iter()
        .map(|items| {
            let mut rows = Vec::new();
            if items[0] == EditorFontFamily {
                rows.push(typography::render_preview(wb, cx));
            }
            rows.extend(items.iter().map(|&item| render_item_row(item, wb, cx)));
            render_group(Some(items[0].group_title()), rows, cx)
        })
        .collect();
    scrollable_page("settings-page-editor", sections)
}

#[inline(never)]
fn render_files_page(wb: &PinaraWorkbench, cx: &mut Context<PinaraWorkbench>) -> AnyElement {
    let sections = vec![render_group(
        Some(tr!("settings.general.group_sidebar_and_tree")),
        vec![
            render_item_row(SettingItem::TreeSortOrder, wb, cx),
            render_item_row(SettingItem::CompactFolders, wb, cx),
            render_item_row(SettingItem::ShowHiddenAndIgnored, wb, cx),
            render_item_row(SettingItem::TreeIndentGuides, wb, cx),
            render_item_row(SettingItem::TreeFullNameOnHover, wb, cx),
            render_item_row(SettingItem::ShowFileDetails, wb, cx),
            render_item_row(SettingItem::TreeExcludePatterns, wb, cx),
            render_item_row(SettingItem::CopyPathSeparator, wb, cx),
            render_item_row(SettingItem::CopyRelativePathSeparator, wb, cx),
            render_item_row(SettingItem::AutoReveal, wb, cx),
            render_item_row(SettingItem::ShowTreeFileCounts, wb, cx),
            render_item_row(SettingItem::ShowOutline, wb, cx),
        ],
        cx,
    )];
    scrollable_page("settings-page-files", sections)
}

#[inline(never)]
fn render_format_page(wb: &PinaraWorkbench, cx: &mut Context<PinaraWorkbench>) -> AnyElement {
    let probes_loaded = wb.quick_install.formatter_probes_loaded;
    let is_probing = wb.quick_install.formatter_probing;
    let mut tool_rows = Vec::with_capacity(FORMAT_SETTINGS_LANGUAGES.len());
    let mut ready_count = 0usize;
    let mut missing_count = 0usize;

    for &(lang_id, lang_label) in FORMAT_SETTINGS_LANGUAGES {
        let probe = wb.quick_install.formatter_probe(lang_id);
        let is_disabled = probe.is_some_and(|p| p.disabled);
        let is_ready = probe.is_some_and(|p| !p.disabled && p.resolved_path.is_some());
        if is_ready {
            ready_count += 1;
        } else if probe.is_some_and(|p| !p.disabled && p.resolved_path.is_none()) {
            missing_count += 1;
        }

        let install_target = probe.and_then(|p| {
            (!p.disabled)
                .then(|| {
                    FormatterTool::from_program_or_id(&p.program).map(InstallTarget::Formatter)
                })
                .flatten()
        });
        let is_installing =
            install_target.is_some_and(|target| wb.quick_install.is_installing(target));

        let desc = if !probes_loaded && probe.is_none() {
            tr!("settings.general.format_probing_bg").to_string()
        } else if let Some(p) = probe {
            if p.disabled {
                tr!("settings.general.format_disabled_for_lang").to_string()
            } else if let Some(path) = &p.resolved_path {
                format!("{} · {}", p.display_name, path.display())
            } else if !p.program.is_empty() {
                tr!(
                    "settings.general.format_missing_in_path",
                    name = &p.display_name,
                    program = &p.program
                )
            } else {
                tr!("settings.general.format_no_builtin_preset").to_string()
            }
        } else {
            tr!("settings.general.format_not_checked").to_string()
        };

        let quick_install_ctrl = match install_target {
            Some(target) if !is_ready || is_installing => Some(render_quick_install_controls(
                &format!("fmt-{lang_id}"),
                target,
                Some(tr!("settings.install.quick_install")),
                false,
                wb,
                cx,
            )),
            _ => None,
        };
        let feedback_row = install_target.and_then(|target| {
            render_quick_install_feedback(&format!("fmt-{lang_id}"), target, wb, cx)
        });

        let lang_owned = lang_id.to_string();
        let status_tag: Option<AnyElement> = if !probes_loaded && probe.is_none() {
            Some(
                Tag::secondary()
                    .small()
                    .child(tr!("settings.general.format_tag_checking"))
                    .into_any_element(),
            )
        } else if is_installing {
            None
        } else if is_disabled {
            Some(
                Tag::secondary()
                    .small()
                    .child(tr!("settings.general.format_tag_disabled"))
                    .into_any_element(),
            )
        } else if let Some(p) = probe
            && p.resolved_path.is_some()
        {
            Some(
                Tag::success()
                    .small()
                    .child(p.display_name.clone())
                    .into_any_element(),
            )
        } else {
            Some(
                Tag::warning()
                    .small()
                    .child(tr!("settings.general.format_tag_not_installed"))
                    .into_any_element(),
            )
        };

        let control = h_flex()
            .gap(px(5.))
            .items_center()
            .flex_shrink_0()
            .children(status_tag)
            .children(quick_install_ctrl)
            .child(
                Button::new(SharedString::from(format!("btn-fmt-toggle-{lang_id}")))
                    .ghost()
                    .small()
                    .label(if is_disabled {
                        tr!("settings.general.format_enable_btn")
                    } else {
                        tr!("settings.general.format_disable_btn")
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let key = lang_owned.clone();
                        this.update_app_settings(
                            |s| {
                                if is_disabled {
                                    s.format_commands.remove(&key);
                                } else {
                                    s.format_commands
                                        .insert(key, FORMATTER_DISABLED.to_string());
                                }
                            },
                            window,
                            cx,
                        );
                    })),
            )
            .into_any_element();

        let base_row = render_setting_row(
            format!("row-fmt-{lang_id}"),
            lang_label,
            Some(&desc),
            None,
            control,
            cx,
        );
        if let Some(feedback) = feedback_row {
            tool_rows.push(
                v_flex()
                    .w_full()
                    .child(base_row)
                    .child(div().w_full().px(px(14.)).pb(px(9.)).child(feedback))
                    .into_any_element(),
            );
        } else {
            tool_rows.push(base_row);
        }
    }

    let summary_text = if is_probing && !probes_loaded {
        tr!("settings.general.format_summary_probing").to_string()
    } else if missing_count > 0 {
        tr!(
            "settings.general.format_summary_with_missing",
            ready = ready_count,
            total = FORMAT_SETTINGS_LANGUAGES.len(),
            missing = missing_count
        )
    } else {
        tr!(
            "settings.general.format_summary_all_ready",
            ready = ready_count,
            total = FORMAT_SETTINGS_LANGUAGES.len()
        )
    };

    let format_tools_section = v_flex()
        .w_full()
        .gap(px(6.))
        .child(
            h_flex()
                .w_full()
                .justify_between()
                .items_center()
                .gap(px(8.))
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(summary_text),
                )
                .child(
                    Button::new("btn-fmt-reprobe")
                        .ghost()
                        .xsmall()
                        .icon(PinaraIcon::Refresh)
                        .disabled(is_probing)
                        .label(if is_probing {
                            tr!("settings.general.format_reprobe_checking")
                        } else {
                            tr!("settings.general.format_reprobe_btn")
                        })
                        .tooltip(tr!("settings.general.format_reprobe_tooltip"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.start_formatter_probe(window, cx);
                            this.refresh_package_managers(window, cx);
                        })),
                ),
        )
        .child(render_group(None, tool_rows, cx))
        .into_any_element();

    let sections = vec![
        render_group(
            Some(tr!("settings.general.group_on_save")),
            vec![
                render_item_row(SettingItem::TrimTrailingWhitespace, wb, cx),
                render_item_row(SettingItem::InsertFinalNewline, wb, cx),
                render_item_row(SettingItem::FormatOnSave, wb, cx),
            ],
            cx,
        ),
        format_tools_section,
    ];
    scrollable_page("settings-page-format", sections)
}

#[inline(never)]
fn render_git_page(wb: &PinaraWorkbench, cx: &mut Context<PinaraWorkbench>) -> AnyElement {
    let sections = vec![
        render_group(
            Some(tr!("settings.general.group_git_env")),
            vec![render_item_row(SettingItem::GitDetectedExecutable, wb, cx)],
            cx,
        ),
        render_group(
            Some(tr!("git.panel.ai_title")),
            vec![render_item_row(SettingItem::GitAiCommit, wb, cx)],
            cx,
        ),
        render_group(
            Some(tr!("settings.general.group_git_workflow")),
            vec![
                render_item_row(SettingItem::GitShowTreeStatus, wb, cx),
                render_item_row(SettingItem::GitStagingArea, wb, cx),
                render_item_row(SettingItem::GitShowLineCounts, wb, cx),
                render_item_row(SettingItem::GitLogInEditor, wb, cx),
                render_item_row(SettingItem::GitConfirmCommitAll, wb, cx),
            ],
            cx,
        ),
    ];
    scrollable_page("settings-page-git", sections)
}

#[inline(never)]
fn render_terminal_page(wb: &PinaraWorkbench, cx: &mut Context<PinaraWorkbench>) -> AnyElement {
    let custom_shell_row = h_flex()
        .id("row-terminal-custom-shell")
        .w_full()
        .px(px(14.))
        .py(px(10.))
        .gap_2()
        .items_center()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(Input::new(&wb.settings_ui.terminal_custom_shell_input).small()),
        )
        .child(
            Button::new("btn-apply-custom-terminal-shell")
                .outline()
                .small()
                .label(tr!("settings.general.terminal_set_default_btn"))
                .on_click(cx.listener(|this, _, window, cx| {
                    let val = this
                        .settings_ui
                        .terminal_custom_shell_input
                        .read(cx)
                        .value()
                        .trim()
                        .to_string();
                    this.update_app_settings(
                        |s| {
                            s.terminal_shell = (!val.is_empty()).then_some(val);
                        },
                        window,
                        cx,
                    );
                })),
        )
        .into_any_element();

    let sections = vec![
        render_group(
            Some(tr!("settings.general.group_terminal_default")),
            vec![render_item_row(SettingItem::TerminalDefaultShell, wb, cx)],
            cx,
        ),
        render_group(
            Some(tr!("settings.general.group_terminal_custom_cmd")),
            vec![custom_shell_row],
            cx,
        ),
        render_group(
            Some(tr!("settings.general.group_display_and_interaction")),
            vec![
                render_item_row(SettingItem::TerminalFontFamily, wb, cx),
                render_item_row(SettingItem::TerminalFontSize, wb, cx),
                render_item_row(SettingItem::TerminalFontWeight, wb, cx),
                render_item_row(SettingItem::TerminalFontLigatures, wb, cx),
                render_item_row(SettingItem::TerminalLineHeight, wb, cx),
                render_item_row(SettingItem::TerminalCursorStyle, wb, cx),
                render_item_row(SettingItem::TerminalCopyOnSelect, wb, cx),
                render_item_row(SettingItem::TerminalRightClickMenu, wb, cx),
            ],
            cx,
        ),
    ];
    scrollable_page("settings-page-terminal", sections)
}

#[inline(never)]
fn render_terminal_line_height_row(
    wb: &PinaraWorkbench,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let item = SettingItem::TerminalLineHeight;
    let val = wb.settings_ui.config.terminal_line_height_percent;
    let default_val = AppSettings::default().terminal_line_height_percent;
    let reset = (val != default_val).then(|| {
        render_reset_link("reset-terminal-line-height", cx, |this, window, cx| {
            this.update_app_settings(
                |s| {
                    s.terminal_line_height_percent =
                        AppSettings::default().terminal_line_height_percent;
                },
                window,
                cx,
            );
        })
    });
    let control = render_stepper(
        "terminal-line-height",
        format!("{val}%"),
        val <= MIN_TERMINAL_LINE_HEIGHT_PERCENT,
        val >= MAX_TERMINAL_LINE_HEIGHT_PERCENT,
        |this, window, cx| {
            this.update_app_settings(
                |s| {
                    s.terminal_line_height_percent = s
                        .terminal_line_height_percent
                        .saturating_sub(TERMINAL_LINE_HEIGHT_PERCENT_STEP)
                        .max(MIN_TERMINAL_LINE_HEIGHT_PERCENT);
                },
                window,
                cx,
            );
        },
        |this, window, cx| {
            this.update_app_settings(
                |s| {
                    s.terminal_line_height_percent = s
                        .terminal_line_height_percent
                        .saturating_add(TERMINAL_LINE_HEIGHT_PERCENT_STEP)
                        .min(MAX_TERMINAL_LINE_HEIGHT_PERCENT);
                },
                window,
                cx,
            );
        },
        cx,
    );
    render_setting_row(
        "row-terminal-line-height",
        item.label(),
        item.description(),
        reset,
        control,
        cx,
    )
}

#[inline(never)]
fn render_terminal_cursor_style_row(
    wb: &PinaraWorkbench,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let item = SettingItem::TerminalCursorStyle;
    let current = wb.settings_ui.config.terminal_cursor_style;
    let default_style = AppSettings::default().terminal_cursor_style;
    let reset = (current != default_style).then(|| {
        render_reset_link("reset-terminal-cursor-style", cx, |this, window, cx| {
            this.update_app_settings(
                |s| s.terminal_cursor_style = AppSettings::default().terminal_cursor_style,
                window,
                cx,
            );
        })
    });
    let v_menu = cx.entity();
    let control = settings_select_trigger("setting-terminal-cursor-style-choice", current.label())
        .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
            menu = ui::choice_menu(menu).max_w(px(SELECT_MENU_MAX_WIDTH));
            for style in TerminalCursorStyle::ALL {
                let v = v_menu.clone();
                menu = menu.item(
                    PopupMenuItem::new(style.label())
                        .checked(current == style)
                        .on_click(move |_, window, cx| {
                            v.update(cx, |this, cx| {
                                this.update_app_settings(
                                    |s| s.terminal_cursor_style = style,
                                    window,
                                    cx,
                                );
                            });
                        }),
                );
            }
            menu
        })
        .into_any_element();
    render_setting_row(
        "row-terminal-cursor-style",
        item.label(),
        item.description(),
        reset,
        control,
        cx,
    )
}

#[inline(never)]
fn render_terminal_right_click_menu_row(
    wb: &PinaraWorkbench,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let item = SettingItem::TerminalRightClickMenu;
    let checked = wb.settings_ui.config.terminal_right_click_menu;
    let default_checked = AppSettings::default().terminal_right_click_menu;
    let reset = (checked != default_checked).then(|| {
        render_reset_link("reset-terminal-right-click-menu", cx, |this, window, cx| {
            this.update_app_settings(
                |s| {
                    s.terminal_right_click_menu = AppSettings::default().terminal_right_click_menu;
                },
                window,
                cx,
            );
        })
    });
    let control = Switch::new("sw-terminal-right-click-menu")
        .checked(checked)
        .on_click(cx.listener(|this, checked: &bool, window, cx| {
            let val = *checked;
            this.update_app_settings(|s| s.terminal_right_click_menu = val, window, cx);
        }))
        .into_any_element();
    render_setting_row(
        "row-terminal-right-click-menu",
        item.label(),
        item.description(),
        reset,
        control,
        cx,
    )
}

#[inline(never)]
fn render_modules_page(wb: &PinaraWorkbench, cx: &mut Context<PinaraWorkbench>) -> AnyElement {
    let sections = vec![render_group(
        Some(tr!("settings.general.group_optional_modules_detail")),
        vec![
            render_item_row(SettingItem::ModuleGit, wb, cx),
            render_item_row(SettingItem::ModuleTerminal, wb, cx),
            render_item_row(SettingItem::ModuleLsp, wb, cx),
            render_item_row(SettingItem::ModuleEmbedded, wb, cx),
        ],
        cx,
    )];
    scrollable_page("settings-page-modules", sections)
}

#[inline(never)]
fn render_toolchain_page(wb: &PinaraWorkbench, cx: &mut Context<PinaraWorkbench>) -> AnyElement {
    render_tools_settings_embedded(wb, cx)
}

#[inline(never)]
fn render_build_page(wb: &PinaraWorkbench, cx: &mut Context<PinaraWorkbench>) -> AnyElement {
    let sections = vec![
        render_group(
            Some(tr!("settings.general.group_build_behavior")),
            vec![
                render_item_row(SettingItem::UnsavedFilesPolicy, wb, cx),
                render_item_row(SettingItem::BuildParallelJobs, wb, cx),
            ],
            cx,
        ),
        render_group(
            Some(tr!("settings.general.group_build_output")),
            vec![
                render_item_row(SettingItem::BuildAutoScroll, wb, cx),
                render_item_row(SettingItem::BuildErrorsOnly, wb, cx),
                render_item_row(SettingItem::BuildFlashSuccess, wb, cx),
            ],
            cx,
        ),
        render_group(
            Some(tr!("settings.general.group_cmake_project")),
            vec![render_item_row(SettingItem::OpenCmakeProjectEntry, wb, cx)],
            cx,
        ),
    ];
    scrollable_page("settings-page-build", sections)
}

#[inline(never)]
fn render_lsp_page(wb: &PinaraWorkbench, cx: &mut Context<PinaraWorkbench>) -> AnyElement {
    let mut rows = vec![
        render_item_row(SettingItem::LspAutoStart, wb, cx),
        render_item_row(SettingItem::LspStatusSummary, wb, cx),
    ];
    if let Some(feedback) = render_quick_install_feedback(
        "settings-lsp-clangd",
        InstallTarget::Tool(ToolKind::Clangd),
        wb,
        cx,
    ) {
        rows.push(
            div()
                .w_full()
                .px(px(14.))
                .py(px(8.))
                .child(feedback)
                .into_any_element(),
        );
    }
    rows.push(render_item_row(SettingItem::LspActions, wb, cx));

    let sections = vec![render_group(Some("clangd"), rows, cx)];
    scrollable_page("settings-page-lsp", sections)
}

#[inline(never)]
fn render_shortcuts_page(wb: &PinaraWorkbench, cx: &mut Context<PinaraWorkbench>) -> AnyElement {
    let theme = cx.theme();
    let muted_fg = theme.muted_foreground;
    let foreground = theme.foreground;
    let filtered = matching_shortcuts(&wb.settings_ui.keys_query, Some(cx));

    let mut grouped_sections: Vec<AnyElement> = Vec::new();
    let mut current_group: Option<&'static str> = None;
    let mut current_rows: Vec<AnyElement> = Vec::new();

    for (idx, entry) in filtered.into_iter().enumerate() {
        if current_group != Some(entry.group) {
            if let Some(group_name) = current_group.take() {
                grouped_sections.push(render_group(
                    Some(group_name),
                    std::mem::take(&mut current_rows),
                    cx,
                ));
            }
            current_group = Some(entry.group);
        }
        current_rows.push(
            h_flex()
                .id(SharedString::from(format!("shortcut-row-{idx}")))
                .w_full()
                .min_h(px(38.))
                .px(px(14.))
                .py(px(6.))
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(settings_row_text_size())
                        .text_color(foreground)
                        .child(entry.label),
                )
                .child(shortcuts::entry_control(entry, wb, cx))
                .into_any_element(),
        );
    }
    if let Some(group_name) = current_group {
        grouped_sections.push(render_group(Some(group_name), current_rows, cx));
    }

    if grouped_sections.is_empty() {
        grouped_sections.push(
            div()
                .px(px(14.))
                .py(px(12.))
                .text_size(settings_row_text_size())
                .text_color(muted_fg)
                .child(tr!("settings.shortcuts.no_matching_shortcuts"))
                .into_any_element(),
        );
    }

    v_flex()
        .flex_1()
        .min_h_0()
        .w_full()
        .child(
            div().px(px(20.)).pb(px(12.)).child(
                Input::new(&wb.settings_ui.keys_search_input)
                    .small()
                    .cleanable(true)
                    .prefix(PinaraIcon::Search.sized(15.).text_color(muted_fg)),
            ),
        )
        .children(shortcuts::recording_bar(wb, cx))
        .child(scrollable_page("settings-page-shortcuts", grouped_sections))
        .into_any_element()
}

#[inline(never)]
fn render_about_page(wb: &PinaraWorkbench, cx: &mut Context<PinaraWorkbench>) -> AnyElement {
    use crate::app::updates::UpdateState;
    use pinara_engine::update::Update;

    let theme = cx.theme();
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        other => other,
    };
    let version = format!(
        "v{} · {} {arch}",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS
    );
    let copy_version = version.clone();
    let hero = h_flex()
        .w_full()
        .p(px(16.))
        .gap(px(16.))
        .items_center()
        .child(
            div()
                .size(px(60.))
                .rounded(px(14.))
                .bg(theme.primary)
                .flex()
                .items_center()
                .justify_center()
                .child(
                    PinaraIcon::PinaraLogo
                        .sized(36.)
                        .text_color(theme.primary_foreground),
                ),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(4.))
                .child(
                    div()
                        .text_size(settings_hero_title_size())
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("Pinara"),
                )
                .child(
                    div()
                        .text_size(settings_row_text_size())
                        .text_color(theme.muted_foreground)
                        .child(tr!("settings.general.about_description")),
                )
                .child(
                    h_flex()
                        .id("btn-about-copy-version")
                        .gap(px(6.))
                        .items_center()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .cursor_pointer()
                        .hover(|s| s.text_color(theme.primary))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.copy_text_to_clipboard(
                                copy_version.clone(),
                                tr!("settings.general.about_copied_version"),
                                cx,
                            );
                        }))
                        .child(version)
                        .child(PinaraIcon::Copy.sized(13.)),
                ),
        )
        .into_any_element();

    let busy = matches!(
        wb.updates,
        UpdateState::Checking(_) | UpdateState::Installing(_)
    );
    let installed = matches!(wb.updates, UpdateState::Done(Ok(Update::Installed(_))));
    let (icon, action) = match &wb.updates {
        UpdateState::Checking(_) | UpdateState::Installing(_) => {
            (PinaraIcon::Close, tr!("settings.general.about_cancel"))
        }
        UpdateState::Done(Ok(Update::Available(_))) => {
            (PinaraIcon::Download, tr!("settings.general.about_install"))
        }
        UpdateState::Done(Ok(Update::Installed(_))) => {
            (PinaraIcon::Check, tr!("settings.general.about_ready"))
        }
        _ => (PinaraIcon::Refresh, tr!("settings.general.about_check")),
    };
    let check = Button::new("about-check")
        .small()
        .icon(icon)
        .label(action)
        .disabled(installed)
        .on_click(cx.listener(move |this, _, window, cx| {
            if busy {
                this.updates.cancel();
            } else {
                this.start_update(false, window, cx);
            }
        }));
    let automatic = Switch::new("about-auto-update")
        .checked(wb.auto_update_enabled())
        .on_click(cx.listener(|this, checked: &bool, window, cx| {
            let setup = this.installed_by_setup;
            this.update_app_settings(
                |s| {
                    if setup {
                        s.installer_auto_update = *checked;
                    } else {
                        s.auto_update = *checked;
                    }
                },
                window,
                cx,
            );
            if !*checked {
                this.updates.cancel();
            }
        }));
    let update_message = wb.updates.message();
    let updates = render_group(
        None,
        vec![
            render_setting_row(
                "about-update-row",
                tr!("settings.general.about_updates"),
                match &wb.updates {
                    UpdateState::Done(_) => None,
                    _ => Some(&update_message),
                },
                None,
                check.into_any_element(),
                cx,
            ),
            render_setting_row(
                "about-auto-row",
                tr!("settings.general.about_auto"),
                Some(if wb.installed_by_setup {
                    tr!("settings.general.about_installer_auto_hint")
                } else {
                    tr!("settings.general.about_auto_hint")
                }),
                None,
                automatic.into_any_element(),
                cx,
            ),
        ],
        cx,
    );

    let link = |id: &'static str, label: &'static str, url: &'static str| {
        Button::new(id)
            .small()
            .ghost()
            .icon(PinaraIcon::External)
            .label(label)
            .on_click(cx.listener(move |this, _, _, cx| this.open_external_url(url, cx)))
            .into_any_element()
    };
    let author = env!("CARGO_PKG_AUTHORS")
        .split('<')
        .next()
        .unwrap_or_default()
        .trim();
    let repo = env!("CARGO_PKG_REPOSITORY");
    let info = render_group(
        None,
        vec![
            render_setting_row(
                "about-author",
                tr!("settings.general.about_author"),
                None,
                None,
                div()
                    .text_size(settings_row_text_size())
                    .child(format!("© 2026 {author}"))
                    .into_any_element(),
                cx,
            ),
            render_setting_row(
                "about-license",
                tr!("settings.general.about_license"),
                None,
                None,
                link(
                    "about-license-link",
                    env!("CARGO_PKG_LICENSE"),
                    concat!(env!("CARGO_PKG_REPOSITORY"), "/blob/main/LICENSE"),
                ),
                cx,
            ),
            render_setting_row(
                "about-repo",
                tr!("settings.general.about_repo"),
                None,
                None,
                link(
                    "about-repo-link",
                    repo.trim_start_matches("https://github.com/"),
                    repo,
                ),
                cx,
            ),
        ],
        cx,
    );
    let config_dir = wb.settings_ui.store.root_dir().display().to_string();
    let shortcuts = h_flex()
        .w_full()
        .flex_wrap()
        .justify_center()
        .gap(px(8.))
        .child(link(
            "about-releases",
            tr!("settings.general.about_releases"),
            concat!(env!("CARGO_PKG_REPOSITORY"), "/releases"),
        ))
        .child(
            Button::new("btn-about-copy-config-dir")
                .small()
                .ghost()
                .icon(PinaraIcon::Copy)
                .label(tr!("settings.general.about_copy_config_dir_tooltip"))
                .tooltip(config_dir.clone())
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.copy_text_to_clipboard(
                        config_dir.clone(),
                        tr!("settings.general.about_copied_config_dir"),
                        cx,
                    );
                })),
        )
        .into_any_element();
    scrollable_page(
        "settings-page-about",
        vec![render_group(None, vec![hero], cx), updates, info, shortcuts],
    )
}

#[inline(never)]
fn render_search_results_body(
    wb: &PinaraWorkbench,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let query = wb.settings_ui.search_query.trim();
    let setting_groups = search_setting_items(query);
    let shortcut_matches = matching_shortcuts(query, Some(cx));
    let query_lower = query.to_lowercase();
    let toolchain_keywords = tr!("settings.general.search_toolchain_keywords");
    let toolchain_match = toolchain_keywords.contains(&query_lower)
        || query_lower.contains("toolchain")
        || query_lower.contains("工具链")
        || query_lower.contains("cmake")
        || query_lower.contains("gcc")
        || query_lower.contains("gdb")
        || query_lower.contains("openocd")
        || query_lower.contains("clangd");

    let mut sections: Vec<AnyElement> = Vec::new();
    for (page, items) in setting_groups {
        if !page.is_visible(&wb.settings_ui.config) {
            continue;
        }
        let rows: Vec<AnyElement> = items
            .into_iter()
            .map(|item| render_item_row(item, wb, cx))
            .collect();
        sections.push(render_group(Some(page.title()), rows, cx));
    }

    if toolchain_match {
        let jump_row = render_setting_row(
            "search-jump-toolchain",
            tr!("settings.general.search_jump_toolchain_label"),
            Some(tr!("settings.general.search_jump_toolchain_desc")),
            None,
            Button::new("btn-search-jump-toolchain")
                .outline()
                .small()
                .label(tr!("settings.general.search_jump_toolchain_btn"))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.settings_ui.clear_search(window, cx);
                    this.select_settings_page(SettingsPage::Toolchain, window, cx);
                }))
                .into_any_element(),
            cx,
        );
        sections.push(render_group(
            Some(SettingsPage::Toolchain.title()),
            vec![jump_row],
            cx,
        ));
    }

    if !shortcut_matches.is_empty() {
        let count = shortcut_matches.len();
        let jump_row = render_setting_row(
            "search-jump-shortcuts",
            tr!("settings.general.search_jump_shortcuts_label"),
            Some(tr!("settings.general.search_jump_shortcuts_desc")),
            None,
            Button::new("btn-search-jump-shortcuts")
                .outline()
                .small()
                .label(tr!(
                    "settings.general.search_jump_shortcuts_btn",
                    count = count
                ))
                .on_click(cx.listener(|this, _, window, cx| {
                    let q = this.settings_ui.search_query.clone();
                    this.settings_ui.keys_query = q.clone();
                    this.settings_ui.keys_search_input.update(cx, |input, cx| {
                        input.set_value(q, window, cx);
                    });
                    this.settings_ui.clear_search(window, cx);
                    this.select_settings_page(SettingsPage::Shortcuts, window, cx);
                }))
                .into_any_element(),
            cx,
        );
        sections.push(render_group(
            Some(SettingsPage::Shortcuts.title()),
            vec![jump_row],
            cx,
        ));
    }

    if sections.is_empty() {
        sections.push(
            div()
                .px(px(14.))
                .py(px(10.))
                .text_size(settings_row_text_size())
                .text_color(cx.theme().muted_foreground)
                .child(tr!("settings.general.search_no_results"))
                .into_any_element(),
        );
    }

    scrollable_page("settings-search-results", sections)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_setting_items_matches_titles_descriptions_and_pages() {
        let wrap_hits = search_setting_items(SettingItem::WordWrap.label());
        assert!(
            wrap_hits
                .iter()
                .any(|(page, items)| *page == SettingsPage::Editor
                    && items.contains(&SettingItem::WordWrap)),
            "expected WordWrap under Editor"
        );

        let theme_hits = search_setting_items(SettingsPage::Appearance.title());
        assert!(
            theme_hits.iter().any(|(page, items)| {
                *page == SettingsPage::Appearance
                    && items.contains(&SettingItem::UiFontFamily)
                    && items.contains(&SettingItem::UiFontSize)
                    && items.contains(&SettingItem::UiFontWeight)
                    && items.contains(&SettingItem::RememberWindowPosition)
            }),
            "expected Appearance font items when searching by Appearance page title"
        );

        let font_family_hits = search_setting_items(SettingItem::UiFontFamily.label());
        assert!(
            font_family_hits
                .iter()
                .any(|(page, items)| *page == SettingsPage::Appearance
                    && items.contains(&SettingItem::UiFontFamily)),
            "expected UiFontFamily under Appearance"
        );

        let sys_default_hits =
            search_setting_items(tr!("settings.general.ui_font_family_system_default"));
        assert!(
            sys_default_hits
                .iter()
                .any(|(page, items)| *page == SettingsPage::Appearance
                    && items.contains(&SettingItem::UiFontFamily)),
            "expected UiFontFamily when searching system default font label"
        );

        let font_weight_hits = search_setting_items(SettingItem::UiFontWeight.label());
        assert!(
            font_weight_hits
                .iter()
                .any(|(page, items)| *page == SettingsPage::Appearance
                    && items.contains(&SettingItem::UiFontWeight)),
            "expected UiFontWeight under Appearance"
        );

        let weight_desc_hits = search_setting_items("100–900");
        assert!(
            weight_desc_hits
                .iter()
                .any(|(page, items)| *page == SettingsPage::Appearance
                    && items.contains(&SettingItem::UiFontWeight)),
            "expected UiFontWeight when searching weight range description"
        );

        let trust_hits = search_setting_items(SettingItem::AutoTrustNewWorkspaces.label());
        assert!(
            trust_hits
                .iter()
                .any(|(page, items)| *page == SettingsPage::General
                    && items.contains(&SettingItem::AutoTrustNewWorkspaces)),
            "expected AutoTrustNewWorkspaces under General"
        );

        for query in ["系统代理", "不使用代理", "自定义代理", "proxy", "port"] {
            assert!(search_setting_items(query).iter().any(|(page, items)| {
                *page == SettingsPage::General && items.contains(&SettingItem::NetworkProxy)
            }));
        }

        let lang_hits = search_setting_items(SettingItem::Language.label());
        assert!(
            lang_hits
                .iter()
                .any(|(page, items)| *page == SettingsPage::General
                    && items.contains(&SettingItem::Language)),
            "expected Language under General"
        );

        let empty_hits = search_setting_items("nonexistent_random_setting_query_xyz");
        assert!(empty_hits.is_empty());
    }

    #[test]
    fn normalize_system_font_families_filters_hidden_vertical_and_sorts_deduped() {
        let raw = vec![
            String::new(),
            "   ".to_string(),
            ".SystemUIFont".to_string(),
            ".ZedSans".to_string(),
            "@Microsoft YaHei".to_string(),
            "@SimSun".to_string(),
            "segoe ui".to_string(),
            "Segoe UI".to_string(),
            "Cascadia Code".to_string(),
            "  Arial  ".to_string(),
            "Microsoft YaHei".to_string(),
        ];
        let cleaned = normalize_system_font_families(raw);
        let as_strs: Vec<&str> = cleaned.iter().map(SharedString::as_ref).collect();
        assert_eq!(
            as_strs,
            vec!["Arial", "Cascadia Code", "Microsoft YaHei", "Segoe UI"]
        );
    }

    #[test]
    fn filter_available_fonts_preserves_uninstalled_custom_configured_font() {
        let installed = vec![
            SharedString::from("Arial"),
            SharedString::from("Microsoft YaHei"),
            SharedString::from("Segoe UI"),
        ];

        let all_with_custom = filter_available_fonts(&installed, Some("HarmonyOS Sans SC"), "");
        let as_strs: Vec<&str> = all_with_custom.iter().map(SharedString::as_ref).collect();
        assert_eq!(
            as_strs,
            vec!["HarmonyOS Sans SC", "Arial", "Microsoft YaHei", "Segoe UI"]
        );

        let match_custom = filter_available_fonts(&installed, Some("HarmonyOS Sans SC"), "harmony");
        assert_eq!(match_custom, vec![SharedString::from("HarmonyOS Sans SC")]);

        let match_installed =
            filter_available_fonts(&installed, Some("HarmonyOS Sans SC"), "yahei");
        assert_eq!(match_installed, vec![SharedString::from("Microsoft YaHei")]);

        let no_matches = filter_available_fonts(
            &installed,
            Some("HarmonyOS Sans SC"),
            "nonexistent_font_xyz",
        );
        assert!(no_matches.is_empty());

        // Installed font (case-insensitive) should not be duplicated at top.
        let already_installed = filter_available_fonts(&installed, Some("segoe ui"), "");
        assert_eq!(already_installed.len(), 3);
    }

    #[test]
    fn filter_shortcuts_matches_command_and_keybinding() {
        let build_hits = filter_shortcuts("Ctrl+Shift+B");
        assert_eq!(build_hits.len(), 1);
        assert_eq!(
            build_hits[0].label,
            tr!("settings.shortcuts.build_current_target")
        );

        let save_hits = filter_shortcuts(tr!("settings.shortcuts.save_current_file"));
        assert!(!save_hits.is_empty());

        let fmt_hits = filter_shortcuts("Shift+Alt+F");
        assert_eq!(fmt_hits.len(), 1);
        assert_eq!(fmt_hits[0].label, tr!("settings.shortcuts.format_document"));
    }

    #[test]
    fn terminal_comfort_settings_and_shortcuts_are_searchable() {
        for (query, expected_item) in [
            ("光标", SettingItem::TerminalCursorStyle),
            ("cursor", SettingItem::TerminalCursorStyle),
            ("行高", SettingItem::TerminalLineHeight),
            ("line height", SettingItem::TerminalLineHeight),
            ("右键", SettingItem::TerminalRightClickMenu),
            ("right click", SettingItem::TerminalRightClickMenu),
            ("right-click", SettingItem::TerminalRightClickMenu),
        ] {
            let hits = search_setting_items(query);
            assert!(
                hits.iter().any(|(page, items)| {
                    *page == SettingsPage::Terminal && items.contains(&expected_item)
                }),
                "query {query:?} should match {expected_item:?} on SettingsPage::Terminal"
            );
        }

        for expected_keys in [
            "Tab / Shift+Tab",
            "Ctrl+C / Ctrl+Shift+C",
            "Ctrl+V / Ctrl+Shift+V",
            "Ctrl+Shift+A",
            "Ctrl+Shift+F",
            "Ctrl+Click",
        ] {
            let hits = filter_shortcuts(expected_keys);
            assert!(
                hits.iter().any(|entry| {
                    entry.group == tr!("settings.shortcuts.group_terminal")
                        && entry.keys == expected_keys
                }),
                "expected terminal shortcut {expected_keys:?} to be registered"
            );
        }
    }

    #[test]
    fn module_toggles_control_settings_page_visibility() {
        let mut cfg = AppSettings::default();
        assert!(SettingsPage::Git.is_visible(&cfg));
        assert!(SettingsPage::LanguageServices.is_visible(&cfg));
        assert!(SettingsPage::Toolchain.is_visible(&cfg));
        assert!(SettingsPage::Build.is_visible(&cfg));

        cfg.git_enabled = false;
        cfg.lsp_module_enabled = false;
        cfg.embedded_module_enabled = false;
        assert!(!SettingsPage::Git.is_visible(&cfg));
        assert!(!SettingsPage::LanguageServices.is_visible(&cfg));
        assert!(!SettingsPage::Toolchain.is_visible(&cfg));
        assert!(!SettingsPage::Build.is_visible(&cfg));
        assert!(SettingsPage::Format.is_visible(&cfg));
        assert!(SettingsPage::Modules.is_visible(&cfg));
    }
}
