pub mod custom_theme;

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::{FilePathKey, PinaraError, UnsavedFilesPolicy, WorkspaceTrustState};

/// Current schema version for `settings.toml`.
pub const APP_SETTINGS_SCHEMA_VERSION: u32 = 1;

pub const MIN_UI_FONT_SIZE: u16 = 8;
pub const MAX_UI_FONT_SIZE: u16 = 24;
pub const DEFAULT_UI_FONT_SIZE: u16 = 14;
pub const MIN_UI_ZOOM: u16 = 70;
pub const MAX_UI_ZOOM: u16 = 200;

pub const MIN_UI_FONT_WEIGHT: u16 = 100;
pub const MAX_UI_FONT_WEIGHT: u16 = 900;
pub const DEFAULT_UI_FONT_WEIGHT: u16 = 400;
pub const UI_FONT_WEIGHT_STEP: u16 = 100;

pub const MIN_EDITOR_FONT_SIZE: u16 = 8;
pub const MAX_EDITOR_FONT_SIZE: u16 = 32;
pub const DEFAULT_EDITOR_FONT_SIZE: u16 = 13;
pub const MIN_EDITOR_LINE_HEIGHT_PERCENT: u16 = 100;
pub const MAX_EDITOR_LINE_HEIGHT_PERCENT: u16 = 250;
pub const DEFAULT_EDITOR_LINE_HEIGHT_PERCENT: u16 = 150;

pub const MIN_TERMINAL_FONT_SIZE: u16 = MIN_EDITOR_FONT_SIZE;
pub const MAX_TERMINAL_FONT_SIZE: u16 = MAX_EDITOR_FONT_SIZE;
pub const DEFAULT_TERMINAL_FONT_SIZE: u16 = 13;

pub const DEFAULT_TERMINAL_LINE_HEIGHT_PERCENT: u16 = 148;
pub const MIN_TERMINAL_LINE_HEIGHT_PERCENT: u16 = 120;
pub const MAX_TERMINAL_LINE_HEIGHT_PERCENT: u16 = 180;
pub const TERMINAL_LINE_HEIGHT_PERCENT_STEP: u16 = 4;

pub const MIN_TAB_WIDTH: u8 = 1;
pub const MAX_TAB_WIDTH: u8 = 16;
pub const DEFAULT_TAB_WIDTH: u8 = 4;
pub const MAX_TABS: u16 = 99;
pub const MAX_RULER_COLUMN: u16 = 1000;

pub const MAX_BUILD_PARALLEL_JOBS: usize = 16;

/// Visual theme preference for the Pinara workbench.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppThemePreference {
    #[default]
    Light,
    Dark,
    System,
}

impl AppThemePreference {
    pub fn label(self) -> &'static str {
        match self {
            Self::Light => crate::tr!("core.settings.theme_light"),
            Self::Dark => crate::tr!("core.settings.theme_dark"),
            Self::System => crate::tr!("settings.preferences.system"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackgroundFit {
    #[default]
    Cover,
    Contain,
    Stretch,
    Tile,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColorScheme {
    #[default]
    Pinara,
    Fjord,
    Jade,
    Amber,
    Iris,
    Rose,
    Graphite,
    Contrast,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WhitespaceMode {
    #[default]
    All,
    Boundary,
    Selection,
    Leading,
    Trailing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StartupView {
    #[default]
    Welcome,
    NewFile,
    Terminal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutoSaveMode {
    #[default]
    Off,
    OnTabSwitch,
    AfterDelay,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CursorMotion {
    #[default]
    Off,
    Quick,
    Glide,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VimClipboard {
    #[default]
    Explicit,
    Yank,
    Always,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PathSeparator {
    #[default]
    Native,
    Forward,
    Backward,
}

impl AutoSaveMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Off => crate::tr!("core.settings.auto_save_off"),
            Self::OnTabSwitch => crate::tr!("core.settings.auto_save_on_tab_switch"),
            Self::AfterDelay => crate::tr!("settings.preferences.delay"),
        }
    }
}

/// File-tree sorting preference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TreeSortOrder {
    #[default]
    NameAsc,
    NameDesc,
}

impl TreeSortOrder {
    pub fn label(self) -> &'static str {
        match self {
            Self::NameAsc => crate::tr!("core.settings.tree_sort_name_asc"),
            Self::NameDesc => crate::tr!("core.settings.tree_sort_name_desc"),
        }
    }
}

/// Default cursor shape in the integrated terminal when no explicit DECSCUSR sequence is active.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalCursorStyle {
    #[default]
    Bar,
    Block,
    Underline,
}

impl TerminalCursorStyle {
    pub const ALL: [Self; 3] = [Self::Bar, Self::Block, Self::Underline];

    pub fn label(self) -> &'static str {
        match self {
            Self::Bar => crate::tr!("settings.general.terminal_cursor_style_bar"),
            Self::Block => crate::tr!("settings.general.terminal_cursor_style_block"),
            Self::Underline => crate::tr!("settings.general.terminal_cursor_style_underline"),
        }
    }
}

const fn default_true() -> bool {
    true
}

const fn default_terminal_line_height_percent() -> u16 {
    DEFAULT_TERMINAL_LINE_HEIGHT_PERCENT
}

/// Outcome of evaluating a workspace directory against persisted user trust preferences.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkspaceTrustResolution {
    /// User previously chose Trusted or Untrusted (restricted mode) for this folder.
    Remembered(WorkspaceTrustState),
    /// First time opening this folder, auto-trusted because `auto_trust_new_workspaces` is enabled.
    AutoTrusted,
    /// First time opening this folder; stay Untrusted (read-only) and prompt the user via modal.
    NeedsPrompt,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiEndpoint {
    #[default]
    ChatCompletions,
    Responses,
    AnthropicMessages,
}

/// API keys live exclusively in the platform credential store.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CommitAiSettings {
    pub endpoint: AiEndpoint,
    pub base_url: String,
    pub model: String,
}

impl CommitAiSettings {
    pub fn credential_target(&self) -> String {
        format!(
            "Pinara:commit-ai:{}",
            self.base_url.trim().trim_end_matches('/')
        )
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NetworkProxy {
    #[default]
    System,
    Direct,
    Custom {
        host: String,
        port: u16,
    },
}

impl NetworkProxy {
    pub fn validate(&self) -> Result<(), &'static str> {
        let Self::Custom { host, port } = self else {
            return Ok(());
        };
        // Only a host is allowed here. A URL could contain credentials or override the port.
        if host.parse::<std::net::IpAddr>().is_err() {
            let name = host.strip_suffix('.').unwrap_or(host);
            if name.len() > 253
                || name
                    .split('.')
                    .all(|part| part.bytes().all(|b| b.is_ascii_digit()))
                || name.split('.').any(|part| {
                    part.is_empty()
                        || part.len() > 63
                        || part.starts_with('-')
                        || part.ends_with('-')
                        || !part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                })
            {
                return Err(crate::tr!("settings.general.proxy_invalid_host"));
            }
        }
        if *port == 0 {
            return Err(crate::tr!("settings.general.proxy_invalid_port"));
        }
        Ok(())
    }
}

/// User-level application settings persisted in `%APPDATA%\Pinara\config\settings.toml`.
///
/// Pure domain schema with zero GPUI or I/O dependencies; every field maps to a live,
/// implemented behavior in the Pinara workbench.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    pub schema_version: u32,

    // General (通用)
    pub language: crate::LanguagePreference,
    pub network_proxy: NetworkProxy,
    pub auto_update: bool,
    pub installer_auto_update: bool,
    pub auto_save: AutoSaveMode,
    /// Stable command ID to GPUI chord. An empty chord removes the default binding.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub keybindings: BTreeMap<String, String>,
    pub confirm_close_dirty: bool,
    pub offer_exit_drafts: bool,
    pub trim_trailing_whitespace: bool,
    pub insert_final_newline: bool,
    pub show_sidebar_on_startup: bool,
    pub show_bottom_panel_on_startup: bool,
    pub startup_view: StartupView,
    pub restore_workspace: bool,
    pub restore_editor_tabs: bool,
    pub remember_recent_files: bool,
    pub remember_recent_folders: bool,
    /// When enabled, opening a previously unseen folder automatically trusts it without prompting.
    pub auto_trust_new_workspaces: bool,
    /// Remembered per-folder trust choices keyed by normalized `FilePathKey`.
    pub workspace_trust_decisions: BTreeMap<String, WorkspaceTrustState>,
    /// Last explicitly selected USB serial for each debug adapter kind on this machine.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub probe_serials: BTreeMap<crate::ProbeKind, String>,

    // Appearance (外观)
    pub theme: AppThemePreference,
    pub light_scheme: ColorScheme,
    pub dark_scheme: ColorScheme,
    pub custom_themes: custom_theme::CustomThemeLibrary,
    pub ui_zoom_percent: u16,
    pub animations: bool,
    pub remember_window_position: bool,
    pub background_image: Option<String>,
    pub background_opacity: u8,
    pub background_fit: BackgroundFit,
    pub ui_font_family: Option<String>,
    pub ui_font_size: u16,
    pub ui_font_weight: u16,
    pub show_status_bar: bool,

    // Editor (编辑器)
    pub editor_font_family: Option<String>,
    pub editor_font_size: u16,
    pub editor_font_weight: u16,
    pub editor_font_ligatures: bool,
    pub editor_italic_comments: bool,
    pub editor_line_height_percent: u16,
    pub wheel_zoom: bool,
    pub tab_width: u8,
    pub insert_spaces: bool,
    pub smart_indent: bool,
    pub pair_brackets: bool,
    pub pair_quotes: bool,
    pub pair_cjk: bool,
    pub line_numbers: bool,
    pub relative_line_numbers: bool,
    pub indent_guides: bool,
    pub code_folding: bool,
    pub word_wrap: bool,
    pub render_whitespace: bool,
    pub whitespace_mode: WhitespaceMode,
    pub render_line_endings: bool,
    pub editor_rulers: Vec<u16>,
    pub minimap: bool,
    pub bracket_guides: bool,
    pub all_bracket_guides: bool,
    pub horizontal_bracket_guides: bool,
    pub highlight_brackets: bool,
    pub sticky_scroll: bool,
    pub color_preview: bool,
    pub inline_diagnostics: bool,
    pub diff_inline: bool,
    pub diff_collapse_unchanged: bool,
    pub align_delimited: bool,
    pub preview_tabs: bool,
    pub show_dirty_indicator: bool,
    pub scroll_beyond_last_line: bool,
    pub smooth_scroll: bool,
    pub cursor_blinking: bool,
    pub editor_cursor_style: TerminalCursorStyle,
    pub cursor_motion: CursorMotion,
    pub full_tab_names: bool,
    pub close_tab_on_double_click: bool,
    pub new_file_on_double_click: bool,
    /// Soft limit; never discard unsaved or pinned documents.
    pub max_tabs: u16,
    pub default_new_file_language: String,
    pub detect_language_on_paste: bool,
    pub vim_mode: bool,
    pub vim_clipboard: VimClipboard,
    pub drag_edit: bool,

    // Files (文件)
    pub compact_folders: bool,
    pub show_hidden_and_ignored: bool,
    pub tree_indent_guides: bool,
    pub tree_full_name_on_hover: bool,
    pub show_file_details: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tree_exclude_patterns: Vec<String>,
    pub copy_path_separator: PathSeparator,
    pub copy_relative_path_separator: PathSeparator,
    pub auto_reveal: bool,
    pub show_outline: bool,
    pub show_tree_file_counts: bool,
    pub tree_sort_order: TreeSortOrder,

    // Format (格式化)
    pub format_on_save: bool,
    pub format_commands: BTreeMap<String, String>,

    // Git
    pub git_enabled: bool,
    pub git_path: Option<String>,
    pub git_show_tree_status: bool,
    pub git_confirm_commit_all: bool,
    pub git_staging_area: bool,
    pub git_show_line_counts: bool,
    pub git_log_in_editor: bool,
    pub commit_ai: CommitAiSettings,

    // Build & CMake (构建 — 嵌入式保留)
    pub unsaved_files_policy: UnsavedFilesPolicy,
    /// `0` means automatic parallelism based on logical CPU count.
    pub build_parallel_jobs: usize,
    pub build_auto_scroll: bool,
    pub build_errors_only: bool,
    pub show_build_flash_success: bool,

    // Language Services & Optional Modules (语言服务器 / 模块)
    pub lsp_auto_start: bool,
    pub lsp_module_enabled: bool,
    pub embedded_module_enabled: bool,

    // Integrated terminal
    pub terminal_enabled: bool,
    /// Configured default shell command (e.g. `powershell.exe`, `pwsh.exe`, `cmd.exe`,
    /// `"C:\Program Files\Git\bin\bash.exe" --login -i`, `wsl.exe -d Ubuntu`).
    /// `None` selects the default PowerShell automatically.
    pub terminal_shell: Option<String>,
    pub terminal_font_family: Option<String>,
    pub terminal_font_size: u16,
    pub terminal_font_weight: u16,
    pub terminal_font_ligatures: bool,
    #[serde(default)]
    pub terminal_cursor_style: TerminalCursorStyle,
    #[serde(default = "default_terminal_line_height_percent")]
    pub terminal_line_height_percent: u16,
    pub terminal_copy_on_select: bool,
    #[serde(default = "default_true")]
    pub terminal_right_click_menu: bool,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            schema_version: APP_SETTINGS_SCHEMA_VERSION,
            language: crate::LanguagePreference::System,
            network_proxy: NetworkProxy::default(),
            auto_update: false,
            installer_auto_update: true,
            auto_save: AutoSaveMode::Off,
            keybindings: BTreeMap::new(),
            confirm_close_dirty: true,
            offer_exit_drafts: false,
            trim_trailing_whitespace: false,
            insert_final_newline: false,
            show_sidebar_on_startup: true,
            show_bottom_panel_on_startup: true,
            startup_view: StartupView::Welcome,
            restore_workspace: true,
            restore_editor_tabs: false,
            remember_recent_files: false,
            remember_recent_folders: true,
            auto_trust_new_workspaces: false,
            workspace_trust_decisions: BTreeMap::new(),
            probe_serials: BTreeMap::new(),
            theme: AppThemePreference::Light,
            light_scheme: ColorScheme::Pinara,
            dark_scheme: ColorScheme::Pinara,
            custom_themes: custom_theme::CustomThemeLibrary::default(),
            ui_zoom_percent: 100,
            animations: true,
            remember_window_position: false,
            background_image: None,
            background_opacity: 12,
            background_fit: BackgroundFit::Cover,
            ui_font_family: None,
            ui_font_size: DEFAULT_UI_FONT_SIZE,
            ui_font_weight: DEFAULT_UI_FONT_WEIGHT,
            show_status_bar: true,
            editor_font_family: None,
            editor_font_size: DEFAULT_EDITOR_FONT_SIZE,
            editor_font_weight: DEFAULT_UI_FONT_WEIGHT,
            editor_font_ligatures: true,
            editor_italic_comments: true,
            editor_line_height_percent: DEFAULT_EDITOR_LINE_HEIGHT_PERCENT,
            wheel_zoom: true,
            tab_width: DEFAULT_TAB_WIDTH,
            insert_spaces: true,
            smart_indent: true,
            pair_brackets: true,
            pair_quotes: true,
            pair_cjk: false,
            line_numbers: true,
            relative_line_numbers: false,
            indent_guides: true,
            code_folding: true,
            word_wrap: false,
            render_whitespace: false,
            whitespace_mode: WhitespaceMode::All,
            render_line_endings: false,
            editor_rulers: Vec::new(),
            minimap: false,
            bracket_guides: false,
            all_bracket_guides: false,
            horizontal_bracket_guides: false,
            highlight_brackets: true,
            sticky_scroll: false,
            color_preview: false,
            inline_diagnostics: false,
            diff_inline: false,
            diff_collapse_unchanged: true,
            align_delimited: false,
            preview_tabs: false,
            show_dirty_indicator: true,
            scroll_beyond_last_line: true,
            smooth_scroll: false,
            cursor_blinking: true,
            editor_cursor_style: TerminalCursorStyle::Bar,
            cursor_motion: CursorMotion::Off,
            full_tab_names: false,
            close_tab_on_double_click: false,
            new_file_on_double_click: true,
            max_tabs: 0,
            default_new_file_language: "c".to_string(),
            detect_language_on_paste: false,
            vim_mode: false,
            vim_clipboard: VimClipboard::Explicit,
            drag_edit: true,
            compact_folders: true,
            show_hidden_and_ignored: false,
            tree_indent_guides: true,
            tree_full_name_on_hover: true,
            show_file_details: false,
            tree_exclude_patterns: Vec::new(),
            copy_path_separator: PathSeparator::Native,
            copy_relative_path_separator: PathSeparator::Native,
            auto_reveal: true,
            show_outline: true,
            show_tree_file_counts: true,
            tree_sort_order: TreeSortOrder::NameAsc,
            format_on_save: false,
            format_commands: BTreeMap::new(),
            git_enabled: true,
            git_path: None,
            git_show_tree_status: true,
            git_confirm_commit_all: false,
            git_staging_area: false,
            git_show_line_counts: true,
            git_log_in_editor: false,
            commit_ai: CommitAiSettings::default(),
            unsaved_files_policy: UnsavedFilesPolicy::SaveWorkspaceModified,
            build_parallel_jobs: 0,
            build_auto_scroll: true,
            build_errors_only: false,
            show_build_flash_success: true,
            lsp_auto_start: true,
            lsp_module_enabled: true,
            embedded_module_enabled: true,
            terminal_enabled: true,
            terminal_shell: None,
            terminal_font_family: None,
            terminal_font_size: DEFAULT_TERMINAL_FONT_SIZE,
            terminal_font_weight: DEFAULT_UI_FONT_WEIGHT,
            terminal_font_ligatures: false,
            terminal_cursor_style: TerminalCursorStyle::Bar,
            terminal_line_height_percent: DEFAULT_TERMINAL_LINE_HEIGHT_PERCENT,
            terminal_copy_on_select: false,
            terminal_right_click_menu: true,
        }
    }
}

impl AppSettings {
    /// Normalizes string fields and clamps bounded numeric fields into supported ranges.
    pub fn sanitize(&mut self) {
        for family in [
            &mut self.ui_font_family,
            &mut self.editor_font_family,
            &mut self.terminal_font_family,
        ] {
            if let Some(name) = family {
                let trimmed = name.trim();
                if trimmed.is_empty() || trimmed.eq_ignore_ascii_case(".SystemUIFont") {
                    *family = None;
                } else if trimmed.len() != name.len() {
                    *name = trimmed.to_string();
                }
            }
        }
        for weight in [
            &mut self.ui_font_weight,
            &mut self.editor_font_weight,
            &mut self.terminal_font_weight,
        ] {
            let value = (*weight).clamp(MIN_UI_FONT_WEIGHT, MAX_UI_FONT_WEIGHT);
            *weight =
                ((value + UI_FONT_WEIGHT_STEP / 2) / UI_FONT_WEIGHT_STEP) * UI_FONT_WEIGHT_STEP;
        }
        self.ui_font_size = self.ui_font_size.clamp(MIN_UI_FONT_SIZE, MAX_UI_FONT_SIZE);
        self.ui_zoom_percent = self.ui_zoom_percent.clamp(MIN_UI_ZOOM, MAX_UI_ZOOM);
        self.background_opacity = self.background_opacity.min(100);
        if self
            .background_image
            .as_deref()
            .is_some_and(|path| path.trim().is_empty())
        {
            self.background_image = None;
        }
        self.editor_line_height_percent = self.editor_line_height_percent.clamp(
            MIN_EDITOR_LINE_HEIGHT_PERCENT,
            MAX_EDITOR_LINE_HEIGHT_PERCENT,
        );
        self.editor_rulers
            .retain(|x| (1..=MAX_RULER_COLUMN).contains(x));
        self.editor_rulers.sort_unstable();
        self.editor_rulers.dedup();
        self.max_tabs = self.max_tabs.min(MAX_TABS);
        self.editor_font_size = self
            .editor_font_size
            .clamp(MIN_EDITOR_FONT_SIZE, MAX_EDITOR_FONT_SIZE);
        self.terminal_font_size = self
            .terminal_font_size
            .clamp(MIN_TERMINAL_FONT_SIZE, MAX_TERMINAL_FONT_SIZE);
        self.terminal_line_height_percent = self.terminal_line_height_percent.clamp(
            MIN_TERMINAL_LINE_HEIGHT_PERCENT,
            MAX_TERMINAL_LINE_HEIGHT_PERCENT,
        );
        if let Some(shell) = self.terminal_shell.as_mut() {
            let trimmed = shell.trim();
            if trimmed.is_empty() {
                self.terminal_shell = None;
            } else if trimmed.len() != shell.len() {
                *shell = trimmed.to_string();
            }
        }
        self.tab_width = self.tab_width.clamp(MIN_TAB_WIDTH, MAX_TAB_WIDTH);
        self.build_parallel_jobs = self.build_parallel_jobs.min(MAX_BUILD_PARALLEL_JOBS);
        if !self.workspace_trust_decisions.is_empty() {
            let mut normalized = BTreeMap::new();
            for (raw_key, state) in std::mem::take(&mut self.workspace_trust_decisions) {
                let trimmed = raw_key.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let key = FilePathKey::from_path(Path::new(trimmed))
                    .as_str()
                    .to_string();
                normalized.insert(key, state);
            }
            self.workspace_trust_decisions = normalized;
        }
    }

    /// Validates schema version and normalizes bounded numeric fields.
    pub fn validate(&mut self) -> Result<(), PinaraError> {
        if self.schema_version != APP_SETTINGS_SCHEMA_VERSION {
            return Err(PinaraError::UnsupportedSchemaVersion {
                kind: crate::tr!("core.settings.schema_app_settings").to_string(),
                found: self.schema_version,
                supported: APP_SETTINGS_SCHEMA_VERSION,
            });
        }
        self.network_proxy
            .validate()
            .map_err(|message| PinaraError::InvalidState(message.into()))?;
        self.custom_themes.validate()?;
        self.sanitize();
        Ok(())
    }

    pub fn workspace_trust_decision(&self, workspace_root: &Path) -> Option<WorkspaceTrustState> {
        let key = FilePathKey::from_path(workspace_root);
        self.workspace_trust_decisions.get(key.as_str()).copied()
    }

    pub fn resolve_workspace_trust(&self, workspace_root: &Path) -> WorkspaceTrustResolution {
        if let Some(state) = self.workspace_trust_decision(workspace_root) {
            return WorkspaceTrustResolution::Remembered(state);
        }
        if self.auto_trust_new_workspaces {
            WorkspaceTrustResolution::AutoTrusted
        } else {
            WorkspaceTrustResolution::NeedsPrompt
        }
    }

    pub fn record_workspace_trust_decision(
        &mut self,
        workspace_root: &Path,
        state: WorkspaceTrustState,
    ) {
        let key = FilePathKey::from_path(workspace_root).as_str().to_string();
        if !key.is_empty() {
            self.workspace_trust_decisions.insert(key, state);
        }
    }

    pub fn clear_workspace_trust_decisions(&mut self) {
        self.workspace_trust_decisions.clear();
    }

    pub fn workspace_trust_counts(&self) -> (usize, usize) {
        let mut trusted = 0usize;
        let mut restricted = 0usize;
        for state in self.workspace_trust_decisions.values() {
            if state.is_trusted() {
                trusted += 1;
            } else {
                restricted += 1;
            }
        }
        (trusted, restricted)
    }

    pub fn effective_build_parallel_jobs(&self, logical_cpus: usize) -> usize {
        if self.build_parallel_jobs == 0 {
            crate::default_parallel_jobs(logical_cpus)
        } else {
            self.build_parallel_jobs.clamp(1, MAX_BUILD_PARALLEL_JOBS)
        }
    }
}

/// Applies optional save-time whitespace normalization to LF-normalized editor buffer text.
///
/// The editor's in-memory Rope uses `\n` line terminators; CRLF conversion happens later
/// during encoding in `pinara-core::encode_document_bytes`.
pub fn normalize_text_for_save(
    text: &str,
    trim_trailing_whitespace: bool,
    insert_final_newline: bool,
) -> String {
    if !trim_trailing_whitespace && !insert_final_newline {
        return text.to_string();
    }

    let mut out = if trim_trailing_whitespace {
        let mut buf = String::with_capacity(text.len());
        let mut first = true;
        for segment in text.split('\n') {
            if !first {
                buf.push('\n');
            }
            first = false;
            let trimmed = segment.trim_end_matches([' ', '\t']);
            buf.push_str(trimmed);
        }
        buf
    } else {
        text.to_string()
    };

    if insert_final_newline && !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editor_settings_upgrade_without_losing_legacy_choices() {
        let old = r#"{"schema_version":1,"render_whitespace":true,"editor_font_size":20,"theme":"dark","auto_save":"on_tab_switch"}"#;
        let mut config: AppSettings = serde_json::from_str(old).unwrap();
        assert!(config.render_whitespace);
        assert_eq!(config.whitespace_mode, WhitespaceMode::All);
        assert_eq!(config.editor_font_size, 20);
        assert_eq!(config.theme, AppThemePreference::Dark);
        assert_eq!(config.auto_save, AutoSaveMode::OnTabSwitch);
        assert!(config.restore_workspace);
        assert!(!config.restore_editor_tabs);
        assert!(!config.offer_exit_drafts);
        assert!(!config.remember_recent_files);
        assert_eq!(config.cursor_motion, CursorMotion::Off);
        assert!(
            !config.smooth_scroll
                && !config.horizontal_bracket_guides
                && !config.all_bracket_guides
        );
        assert!(config.remember_recent_folders);
        assert!(!config.remember_window_position);
        assert!(!config.vim_mode);
        assert_eq!(config.vim_clipboard, VimClipboard::Explicit);
        assert!(config.tree_exclude_patterns.is_empty());
        assert_eq!(config.copy_path_separator, PathSeparator::Native);
        config.theme = AppThemePreference::System;
        config.light_scheme = ColorScheme::Amber;
        config.cursor_motion = CursorMotion::Glide;
        config.smooth_scroll = true;
        config.bracket_guides = true;
        config.all_bracket_guides = true;
        config.horizontal_bracket_guides = true;
        config.dark_scheme = ColorScheme::Fjord;
        config.auto_save = AutoSaveMode::AfterDelay;
        config.remember_window_position = true;
        config.editor_rulers = vec![120, 0, 80, 120, 1001];
        config.editor_font_family = Some("  Cascadia Mono ".into());
        config.terminal_font_family = Some("  ".into());
        config.editor_line_height_percent = 500;
        config.editor_font_weight = 583;
        config.terminal_font_weight = 933;
        config.ui_zoom_percent = 0;
        config.max_tabs = u16::MAX;
        config.validate().unwrap();
        assert_eq!(config.editor_rulers, [80, 120]);
        assert_eq!(config.editor_font_family.as_deref(), Some("Cascadia Mono"));
        assert_eq!(config.terminal_font_family, None);
        assert_eq!(
            config.editor_line_height_percent,
            MAX_EDITOR_LINE_HEIGHT_PERCENT
        );
        assert_eq!(config.editor_font_weight, 600);
        assert_eq!(config.terminal_font_weight, 900);
        assert_eq!(config.ui_zoom_percent, MIN_UI_ZOOM);
        assert_eq!(config.max_tabs, MAX_TABS);
        assert_eq!(
            serde_json::from_str::<AppSettings>(&serde_json::to_string(&config).unwrap()).unwrap(),
            config
        );
    }

    #[test]
    fn defaults_validate_and_clamp_bounds() {
        let mut settings = AppSettings::default();
        assert_eq!(settings.ui_font_family, None);
        assert_eq!(settings.ui_font_size, DEFAULT_UI_FONT_SIZE);
        assert_eq!(settings.ui_font_weight, DEFAULT_UI_FONT_WEIGHT);
        assert!(settings.validate().is_ok());

        settings.ui_font_size = 99;
        settings.editor_font_size = 2;
        settings.tab_width = 0;
        settings.build_parallel_jobs = 128;
        assert!(settings.validate().is_ok());
        assert_eq!(settings.ui_font_size, MAX_UI_FONT_SIZE);
        assert_eq!(settings.editor_font_size, MIN_EDITOR_FONT_SIZE);
        assert_eq!(settings.tab_width, MIN_TAB_WIDTH);
        assert_eq!(settings.build_parallel_jobs, MAX_BUILD_PARALLEL_JOBS);
    }

    #[test]
    fn ui_font_family_normalizes_empty_whitespace_and_system_alias() {
        for raw in ["", "   ", "\t\n ", ".SystemUIFont", "  .systemuifont  "] {
            let mut settings = AppSettings {
                ui_font_family: Some(raw.to_string()),
                ..AppSettings::default()
            };
            assert!(settings.validate().is_ok());
            assert_eq!(
                settings.ui_font_family, None,
                "expected {raw:?} to normalize to None"
            );
        }

        let mut custom = AppSettings {
            ui_font_family: Some("  Microsoft YaHei UI  ".to_string()),
            ..AppSettings::default()
        };
        assert!(custom.validate().is_ok());
        assert_eq!(custom.ui_font_family.as_deref(), Some("Microsoft YaHei UI"));
    }

    #[test]
    fn ui_font_weight_clamps_and_snaps_to_hundreds() {
        let cases = [
            (0, MIN_UI_FONT_WEIGHT),
            (50, 100),
            (100, 100),
            (149, 100),
            (150, 200),
            (350, 400),
            (400, DEFAULT_UI_FONT_WEIGHT),
            (449, 400),
            (450, 500),
            (749, 700),
            (750, 800),
            (850, 900),
            (900, MAX_UI_FONT_WEIGHT),
            (1200, MAX_UI_FONT_WEIGHT),
            (u16::MAX, MAX_UI_FONT_WEIGHT),
        ];

        for (input, expected) in cases {
            let mut settings = AppSettings {
                ui_font_weight: input,
                ..AppSettings::default()
            };
            assert!(settings.validate().is_ok());
            assert_eq!(
                settings.ui_font_weight, expected,
                "weight {input} should normalize to {expected}"
            );
        }
    }

    #[test]
    fn rejects_future_schema_version() {
        let mut settings = AppSettings {
            schema_version: APP_SETTINGS_SCHEMA_VERSION + 1,
            ..AppSettings::default()
        };
        let err = settings.validate().expect_err("must reject unknown schema");
        assert!(matches!(err, PinaraError::UnsupportedSchemaVersion { .. }));
    }

    #[test]
    fn normalize_text_for_save_handles_trailing_spaces_and_final_newline() {
        let input = "int main(void) {   \n    // 中文注释\t \n}";
        assert_eq!(
            normalize_text_for_save(input, false, false),
            input.to_string()
        );
        assert_eq!(
            normalize_text_for_save(input, true, false),
            "int main(void) {\n    // 中文注释\n}"
        );
        assert_eq!(
            normalize_text_for_save(input, true, true),
            "int main(void) {\n    // 中文注释\n}\n"
        );
        // Empty file stays empty even with insert_final_newline
        assert_eq!(normalize_text_for_save("", true, true), "");
        // Already newline-terminated file does not get doubled
        assert_eq!(normalize_text_for_save("hello\n", true, true), "hello\n");
    }

    #[test]
    fn workspace_trust_resolution_remembers_decisions_and_honors_auto_trust() {
        let mut settings = AppSettings::default();
        let folder_a = Path::new(r"E:\Projects\MotorCtrl");
        let folder_b = Path::new(r"E:\Projects\UnknownRepo");

        assert_eq!(
            settings.resolve_workspace_trust(folder_a),
            WorkspaceTrustResolution::NeedsPrompt
        );

        settings.record_workspace_trust_decision(folder_a, WorkspaceTrustState::Trusted);
        assert_eq!(
            settings.resolve_workspace_trust(Path::new("e:/projects/motorctrl/")),
            WorkspaceTrustResolution::Remembered(WorkspaceTrustState::Trusted)
        );

        // Explicitly restricted folder remains restricted even if auto-trust for NEW folders is enabled.
        settings.record_workspace_trust_decision(folder_b, WorkspaceTrustState::Untrusted);
        settings.auto_trust_new_workspaces = true;
        assert_eq!(
            settings.resolve_workspace_trust(folder_b),
            WorkspaceTrustResolution::Remembered(WorkspaceTrustState::Untrusted)
        );
        assert_eq!(
            settings.resolve_workspace_trust(Path::new(r"E:\Projects\BrandNew")),
            WorkspaceTrustResolution::AutoTrusted
        );
        assert_eq!(settings.workspace_trust_counts(), (1, 1));

        settings.clear_workspace_trust_decisions();
        assert_eq!(settings.workspace_trust_counts(), (0, 0));
        assert_eq!(
            settings.resolve_workspace_trust(folder_b),
            WorkspaceTrustResolution::AutoTrusted
        );
    }

    #[test]
    fn legacy_snapshot_setting_preserves_autosave_preference() {
        let settings: AppSettings =
            serde_json::from_str(r#"{"crash_recovery_enabled":true,"auto_save":"on_tab_switch"}"#)
                .unwrap();
        assert_eq!(settings.auto_save, AutoSaveMode::OnTabSwitch);
        assert!(
            serde_json::to_value(settings)
                .unwrap()
                .get("crash_recovery_enabled")
                .is_none()
        );
    }

    #[test]
    fn legacy_settings_with_removed_git_tree_view_still_deserialize() {
        let legacy_json = r#"{"schema_version":1,"git_tree_view":true,"git_staging_area":true}"#;
        let mut parsed: AppSettings =
            serde_json::from_str(legacy_json).expect("legacy settings must deserialize");
        assert!(parsed.validate().is_ok());
        assert!(parsed.git_staging_area);
    }

    #[test]
    fn terminal_comfort_settings_defaults_legacy_backcompat_roundtrip_and_sanitize() {
        let defaults = AppSettings::default();
        assert_eq!(defaults.terminal_cursor_style, TerminalCursorStyle::Bar);
        assert_eq!(
            defaults.terminal_line_height_percent,
            DEFAULT_TERMINAL_LINE_HEIGHT_PERCENT
        );
        assert_eq!(defaults.terminal_line_height_percent, 148);
        assert!(defaults.terminal_right_click_menu);

        // Legacy payload missing terminal_cursor_style, terminal_line_height_percent,
        // and terminal_right_click_menu must deserialize with expected defaults.
        let legacy = r#"{"schema_version":1,"terminal_enabled":true,"terminal_font_size":14}"#;
        let mut from_legacy: AppSettings =
            serde_json::from_str(legacy).expect("legacy terminal settings must deserialize");
        assert!(from_legacy.validate().is_ok());
        assert_eq!(from_legacy.terminal_font_size, 14);
        assert_eq!(from_legacy.terminal_cursor_style, TerminalCursorStyle::Bar);
        assert_eq!(
            from_legacy.terminal_line_height_percent,
            DEFAULT_TERMINAL_LINE_HEIGHT_PERCENT
        );
        assert!(from_legacy.terminal_right_click_menu);

        // Round-trip serialization for all cursor style variants and boolean/numeric fields.
        for style in TerminalCursorStyle::ALL {
            let custom = AppSettings {
                terminal_cursor_style: style,
                terminal_line_height_percent: 164,
                terminal_right_click_menu: false,
                ..AppSettings::default()
            };
            let encoded = serde_json::to_string(&custom).expect("serialize custom settings");
            let expected_style = match style {
                TerminalCursorStyle::Bar => "\"terminal_cursor_style\":\"bar\"",
                TerminalCursorStyle::Block => "\"terminal_cursor_style\":\"block\"",
                TerminalCursorStyle::Underline => "\"terminal_cursor_style\":\"underline\"",
            };
            assert!(
                encoded.contains(expected_style),
                "serialized payload {encoded} missing {expected_style}"
            );
            let mut decoded: AppSettings =
                serde_json::from_str(&encoded).expect("deserialize custom settings");
            assert!(decoded.validate().is_ok());
            assert_eq!(decoded, custom);
        }

        // Clamping via sanitize() and validate(): 90 -> 120, 250 -> 180.
        let mut too_small = AppSettings {
            terminal_line_height_percent: 90,
            ..AppSettings::default()
        };
        too_small.sanitize();
        assert_eq!(
            too_small.terminal_line_height_percent,
            MIN_TERMINAL_LINE_HEIGHT_PERCENT
        );
        assert_eq!(too_small.terminal_line_height_percent, 120);

        let mut too_large = AppSettings {
            terminal_line_height_percent: 250,
            ..AppSettings::default()
        };
        too_large.sanitize();
        assert_eq!(
            too_large.terminal_line_height_percent,
            MAX_TERMINAL_LINE_HEIGHT_PERCENT
        );
        assert_eq!(too_large.terminal_line_height_percent, 180);

        let mut via_validate = AppSettings {
            terminal_line_height_percent: 250,
            ..AppSettings::default()
        };
        assert!(via_validate.validate().is_ok());
        assert_eq!(
            via_validate.terminal_line_height_percent,
            MAX_TERMINAL_LINE_HEIGHT_PERCENT
        );
    }
}
