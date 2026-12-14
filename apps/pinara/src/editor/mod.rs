pub(crate) mod delimited;
mod guides;
mod input_preferences;
pub use input_preferences::apply_pair_preferences;
pub mod lsp_bridge;
pub mod markdown;
mod tab_completion;
pub(crate) mod typography;

#[cfg(test)]
#[path = "tests/typography.rs"]
mod typography_tests;

use std::cell::RefCell;
use std::ops::Range;
use std::path::Path;
use std::rc::Rc;

use gpui_kit::base::input::{
    CompletionMenuOptions, Diagnostic as EditorDiagnostic,
    DiagnosticSeverity as EditorDiagnosticSeverity, GoToDefinition, InlayHintProvider,
    InputEditsEvent, Rope, RopeExt as _,
};
use gpui_kit::component::{
    ActiveTheme as _,
    input::{
        Editor, EditorState, InputEvent, LineDecoration, LineDecorationCollection,
        LineDecorationProvider, Position, TabSize,
    },
    native_menu::NativeMenu,
};
use gpui_kit::{
    AnyElement, App, AppContext as _, Entity, Focusable as _, IntoElement as _, ParentElement as _,
    Result as GpuiResult, Styled as _, Task, Window, div, px, relative,
};
use pinara_core::{
    BuildDiagnostic, ColumnUnit, DiagnosticSeverity, GitBlameLine, LspPosition,
    LspPositionEncoding, LspRange, TextByteEdit, diagnostic_column_to_char_index,
    line_char_index_to_lsp_col, line_lsp_col_to_char_index, normalize_plain_text_paste,
    strip_line_terminator, tr,
};

use crate::editor::lsp_bridge::{DefinitionNavigateCallback, EditorLspBridge};
use crate::editor::tab_completion::TabPredictionController;
use crate::editor::typography::EditorTypography;
use crate::icons::PinaraIcon;

/// Descriptor for a supported syntax highlighting & editor language.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LanguageSpec {
    /// Canonical lowercase identifier (used for formatting, outline, settings, and status bar).
    pub id: &'static str,
    /// `gpui-component` highlighter language name.
    pub highlighter: &'static str,
    /// Canonical name used for ordering the language picker.
    pub display: &'static str,
}

impl LanguageSpec {
    pub fn label(&self) -> &'static str {
        match self.id {
            "plaintext" => tr!("editor.document.plain_text"),
            _ => self.display,
        }
    }
}

/// All languages available in Pinara's language picker and automatic file detection.
///
/// Ordered with `Plain Text` first followed by alphabetical display names.
pub const ALL_LANGUAGES: &[LanguageSpec] = &[
    LanguageSpec {
        id: "plaintext",
        highlighter: "text",
        display: "Plain Text",
    },
    LanguageSpec {
        id: "asm",
        highlighter: "text",
        display: "Assembly",
    },
    LanguageSpec {
        id: "astro",
        highlighter: "text",
        display: "Astro",
    },
    LanguageSpec {
        id: "c",
        highlighter: "c",
        display: "C",
    },
    LanguageSpec {
        id: "csharp",
        highlighter: "csharp",
        display: "C#",
    },
    LanguageSpec {
        id: "cpp",
        highlighter: "cpp",
        display: "C++",
    },
    LanguageSpec {
        id: "cmake",
        highlighter: "cmake",
        display: "CMake",
    },
    LanguageSpec {
        id: "css",
        highlighter: "css",
        display: "CSS",
    },
    LanguageSpec {
        id: "diff",
        highlighter: "diff",
        display: "Diff",
    },
    LanguageSpec {
        id: "elixir",
        highlighter: "text",
        display: "Elixir",
    },
    LanguageSpec {
        id: "go",
        highlighter: "go",
        display: "Go",
    },
    LanguageSpec {
        id: "graphql",
        highlighter: "graphql",
        display: "GraphQL",
    },
    LanguageSpec {
        id: "html",
        highlighter: "html",
        display: "HTML",
    },
    LanguageSpec {
        id: "java",
        highlighter: "java",
        display: "Java",
    },
    LanguageSpec {
        id: "javascript",
        highlighter: "javascript",
        display: "JavaScript",
    },
    LanguageSpec {
        id: "json",
        highlighter: "json",
        display: "JSON",
    },
    LanguageSpec {
        id: "kotlin",
        highlighter: "kotlin",
        display: "Kotlin",
    },
    LanguageSpec {
        id: "ld",
        highlighter: "text",
        display: "Linker Script",
    },
    LanguageSpec {
        id: "lua",
        highlighter: "lua",
        display: "Lua",
    },
    LanguageSpec {
        id: "make",
        highlighter: "make",
        display: "Makefile",
    },
    LanguageSpec {
        id: "markdown",
        highlighter: "markdown",
        display: "Markdown",
    },
    LanguageSpec {
        id: "php",
        highlighter: "php",
        display: "PHP",
    },
    LanguageSpec {
        id: "proto",
        highlighter: "proto",
        display: "Protobuf",
    },
    LanguageSpec {
        id: "python",
        highlighter: "python",
        display: "Python",
    },
    LanguageSpec {
        id: "ruby",
        highlighter: "ruby",
        display: "Ruby",
    },
    LanguageSpec {
        id: "rust",
        highlighter: "rust",
        display: "Rust",
    },
    LanguageSpec {
        id: "scala",
        highlighter: "scala",
        display: "Scala",
    },
    LanguageSpec {
        id: "bash",
        highlighter: "bash",
        display: "Shell",
    },
    LanguageSpec {
        id: "sql",
        highlighter: "text",
        display: "SQL",
    },
    LanguageSpec {
        id: "svelte",
        highlighter: "text",
        display: "Svelte",
    },
    LanguageSpec {
        id: "swift",
        highlighter: "swift",
        display: "Swift",
    },
    LanguageSpec {
        id: "toml",
        highlighter: "toml",
        display: "TOML",
    },
    LanguageSpec {
        id: "tsx",
        highlighter: "tsx",
        display: "TSX",
    },
    LanguageSpec {
        id: "typescript",
        highlighter: "typescript",
        display: "TypeScript",
    },
    LanguageSpec {
        id: "yaml",
        highlighter: "yaml",
        display: "YAML",
    },
    LanguageSpec {
        id: "zig",
        highlighter: "zig",
        display: "Zig",
    },
];

pub fn find_language_spec(id: &str) -> &'static LanguageSpec {
    ALL_LANGUAGES
        .iter()
        .find(|spec| spec.id.eq_ignore_ascii_case(id))
        .unwrap_or_else(|| {
            ALL_LANGUAGES
                .iter()
                .find(|spec| spec.id == "plaintext")
                .expect("ALL_LANGUAGES always contains plaintext")
        })
}

/// Isolates Pinara workbench logic from GPUI Kit's concrete `EditorState` API.
///
/// Each open document tab owns a single live `EditorState` (mutable Rope buffer);
/// background save operations receive immutable string snapshots tagged with document version.
pub struct EditorAdapter {
    state: Entity<EditorState>,
    prediction: Rc<RefCell<TabPredictionController>>,
    gutter_collection: Option<LineDecorationCollection>,
    bookmark_collection: Option<LineDecorationCollection>,
    debug_collection: Option<LineDecorationCollection>,
    blame_lines: Rc<RefCell<Vec<GitBlameLine>>>,
    language_spec: &'static LanguageSpec,
    language_auto: bool,
    default_indent: Option<(u8, bool)>,
    guides: guides::EditorGuides,
    tab_width: u8,
    insert_spaces: bool,
    manual_readonly: bool,
    typography: EditorTypography,
}

struct GutterMarkerProvider {
    rows: Vec<usize>,
}

impl LineDecorationProvider for GutterMarkerProvider {
    fn line_decorations(&self, rows: Range<usize>, cx: &App) -> Vec<LineDecoration> {
        self.rows
            .iter()
            .copied()
            .filter(|row| rows.contains(row))
            .map(|row| LineDecoration::new(row).with_background(cx.theme().accent.opacity(0.2)))
            .collect()
    }
}

#[derive(Clone, Copy)]
pub(crate) enum DebugMarker {
    Requested,
    Bound,
    Stopped,
}

struct DebugMarkers(Vec<(usize, DebugMarker)>);

impl LineDecorationProvider for DebugMarkers {
    fn line_decorations(&self, rows: Range<usize>, cx: &App) -> Vec<LineDecoration> {
        self.0
            .iter()
            .filter(|(row, _)| rows.contains(row))
            .map(|&(row, marker)| {
                let (icon, color) = match marker {
                    DebugMarker::Requested => (PinaraIcon::Stop, cx.theme().muted_foreground),
                    DebugMarker::Bound => (PinaraIcon::Stop, cx.theme().danger),
                    DebugMarker::Stopped => (PinaraIcon::Play, cx.theme().primary),
                };
                let decoration =
                    LineDecoration::new(row).with_gutter_icon(icon.asset_path(), color);
                if matches!(marker, DebugMarker::Stopped) {
                    decoration.with_background(color.opacity(0.16))
                } else {
                    decoration
                }
            })
            .collect()
    }

    fn has_gutter_icons(&self) -> bool {
        true
    }
}

struct BookmarkMarkerProvider {
    rows: Vec<usize>,
}

impl LineDecorationProvider for BookmarkMarkerProvider {
    fn line_decorations(&self, rows: Range<usize>, cx: &App) -> Vec<LineDecoration> {
        let primary = cx.theme().primary;
        self.rows
            .iter()
            .copied()
            .filter(|row| rows.contains(row))
            .map(|row| {
                LineDecoration::new(row)
                    .with_gutter_icon(PinaraIcon::Bookmark.asset_path(), primary)
                    .with_background(primary.opacity(0.08))
            })
            .collect()
    }

    fn has_gutter_icons(&self) -> bool {
        true
    }
}

struct EditorBlameInlayProvider {
    lines: Rc<RefCell<Vec<GitBlameLine>>>,
}

impl InlayHintProvider for EditorBlameInlayProvider {
    fn inlay_hints(
        &self,
        text: &Rope,
        _range: Range<usize>,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Task<GpuiResult<Vec<lsp_types::InlayHint>>> {
        let blame = self.lines.borrow();
        if blame.is_empty() {
            return Task::ready(Ok(Vec::new()));
        }
        let total_lines = text.lines_len();
        let mut hints = Vec::with_capacity(blame.len().min(total_lines));
        for entry in blame.iter() {
            let row = entry.line_number.saturating_sub(1) as usize;
            if row >= total_lines {
                continue;
            }
            let line_str = text.slice_line(row).to_string();
            let end_char = strip_line_terminator(&line_str).chars().count() as u32;
            let summary_short: String = if entry.summary.chars().count() > 36 {
                let mut s: String = entry.summary.chars().take(35).collect();
                s.push('…');
                s
            } else {
                entry.summary.clone()
            };
            let label = if entry.is_uncommitted {
                format!("   {} · {}", entry.author, summary_short)
            } else if entry.date_short.is_empty() {
                format!(
                    "   {} · {} ({})",
                    entry.author, summary_short, entry.short_hash
                )
            } else {
                format!(
                    "   {}, {} · {} ({})",
                    entry.author, entry.date_short, summary_short, entry.short_hash
                )
            };
            hints.push(lsp_types::InlayHint {
                position: lsp_types::Position::new(row as u32, end_char),
                label: lsp_types::InlayHintLabel::String(label),
                kind: None,
                text_edits: None,
                tooltip: None,
                padding_left: None,
                padding_right: None,
                data: None,
            });
        }
        Task::ready(Ok(hints))
    }
}

impl EditorAdapter {
    pub fn new_with_text(
        text: String,
        path: Option<&Path>,
        window: &mut Window,
        cx: &mut App,
    ) -> Self {
        let language_spec = detect_language_spec_from_path(path);
        let prediction = TabPredictionController::new(language_spec.highlighter);
        let prediction_for_sub = prediction.clone();
        let blame_lines: Rc<RefCell<Vec<GitBlameLine>>> = Rc::new(RefCell::new(Vec::new()));
        let blame_provider = Rc::new(EditorBlameInlayProvider {
            lines: blame_lines.clone(),
        });
        let state = cx.new(|cx| {
            let mut editor = EditorState::new(window, cx)
                .language(language_spec.highlighter)
                .line_number(true)
                .indent_guides(true)
                .folding(true)
                .tab_size(TabSize {
                    tab_size: 4,
                    hard_tabs: false,
                })
                .soft_wrap(false)
                .placeholder(tr!("editor.document.placeholder"));
            cx.observe_global_in::<crate::language::DisplayLanguage>(
                window,
                |editor, window, cx| {
                    editor.set_placeholder(tr!("editor.document.placeholder"), window, cx);
                },
            )
            .detach();
            let this = cx.entity();
            cx.subscribe_in(
                &this,
                window,
                move |editor, _, event: &InputEvent, window, cx| {
                    TabPredictionController::handle_input_event(
                        &prediction_for_sub,
                        editor,
                        event,
                        window,
                        cx,
                    );
                },
            )
            .detach();
            editor.lsp_mut().inlay_hint_provider = Some(blame_provider);
            editor.set_value(text, window, cx);
            editor
        });

        Self {
            state,
            prediction,
            gutter_collection: None,
            bookmark_collection: None,
            debug_collection: None,
            blame_lines,
            language_spec,
            language_auto: true,
            default_indent: None,
            guides: guides::EditorGuides::new(),
            tab_width: 4,
            insert_spaces: true,
            manual_readonly: false,
            typography: EditorTypography::from_settings(&pinara_core::AppSettings::default()),
        }
    }

    pub fn entity(&self) -> &Entity<EditorState> {
        &self.state
    }

    /// Applies live editor preferences (`tab_width`, `insert_spaces`, `line_numbers`,
    /// `indent_guides`, `code_folding`, `word_wrap`, `render_whitespace`,
    /// `scroll_beyond_last_line`) directly onto the underlying GPUI Kit `EditorState`.
    pub fn apply_settings(
        &mut self,
        settings: &pinara_core::AppSettings,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.guides.apply_settings(settings);
        let defaults = (settings.tab_width, settings.insert_spaces);
        if self.default_indent != Some(defaults) {
            self.default_indent = Some(defaults);
            self.set_tab_indent(settings.tab_width, settings.insert_spaces, cx);
        } else {
            self.guides.set_tab_width(self.tab_width);
        }
        self.typography = EditorTypography::from_settings(settings);
        self.prediction.borrow_mut().line_numbers = settings.line_numbers;
        self.state.update(cx, |state, cx| {
            state.set_smart_indent(settings.smart_indent, window, cx);
            state.set_line_number(settings.line_numbers, window, cx);
            state.set_indent_guides(settings.indent_guides, window, cx);
            state.set_folding(settings.code_folding, window, cx);
            state.set_soft_wrap(settings.word_wrap, window, cx);
            let all_whitespace = settings.render_whitespace
                && settings.whitespace_mode == pinara_core::settings::WhitespaceMode::All;
            state.set_show_whitespaces(all_whitespace, window, cx);
            let scroll_rows = if settings.scroll_beyond_last_line {
                None
            } else {
                Some(0)
            };
            state.set_scroll_beyond_last_line(scroll_rows, window, cx);
        });
    }

    /// Overrides indentation settings for this open tab (status-bar indent switcher).
    pub fn set_tab_indent(&mut self, tab_width: u8, insert_spaces: bool, cx: &mut App) {
        self.tab_width = tab_width.clamp(pinara_core::MIN_TAB_WIDTH, pinara_core::MAX_TAB_WIDTH);
        self.insert_spaces = insert_spaces;
        self.prediction.borrow_mut().tab_width = self.tab_width;
        self.guides.set_tab_width(self.tab_width);
        let width = self.tab_width as usize;
        self.state.update(cx, |state, cx| {
            state.set_tab_size(
                TabSize {
                    tab_size: width,
                    hard_tabs: !insert_spaces,
                },
                cx,
            );
        });
    }

    pub fn tab_width(&self) -> u8 {
        self.tab_width
    }

    pub fn insert_spaces(&self) -> bool {
        self.insert_spaces
    }

    pub fn is_manual_readonly(&self) -> bool {
        self.manual_readonly
    }

    pub fn set_manual_readonly(&mut self, readonly: bool, cx: &mut App) {
        self.manual_readonly = readonly;
        if readonly {
            self.prediction.borrow_mut().reset();
        }
        self.state.update(cx, |state, cx| {
            state.set_readonly(readonly, cx);
        });
    }

    /// Installs real LSP completion, hover, definition, and cross-file showDocument providers
    /// on this tab's `EditorState` (L-03).
    pub fn install_lsp_bridge(
        &self,
        bridge: EditorLspBridge,
        on_navigate: DefinitionNavigateCallback,
        cx: &mut App,
    ) {
        self.prediction.borrow_mut().lsp_bridge = Some(bridge.clone());
        let show_doc = bridge.make_show_document_handler(on_navigate);
        let shared = Rc::new(bridge);
        self.state.update(cx, |state, cx| {
            let lsp = state.lsp_mut();
            lsp.completion_provider = Some(shared.clone());
            lsp.hover_provider = Some(shared.clone());
            lsp.definition_provider = Some(shared);
            lsp.show_document = Some(show_doc);
            lsp.completion_menu = CompletionMenuOptions {
                max_width: px(460.),
            };
            cx.notify();
        });
    }

    /// Explicitly triggers LSP completions at the current caret (`Alt+/` or `Ctrl+Alt+Space`).
    pub fn trigger_completions(&self, window: &mut Window, cx: &mut App) {
        self.prediction.borrow_mut().reset();
        self.state.update(cx, |state, cx| {
            state.show_completions(window, cx);
        });
    }

    /// Explicitly triggers LSP hover popover at the current caret (`Ctrl+Shift+H`).
    pub fn trigger_hover(&self, window: &mut Window, cx: &mut App) {
        self.state.update(cx, |state, cx| {
            state.show_hover(window, cx);
        });
    }

    /// Explicitly triggers LSP Go to Definition at the current caret (`F12`).
    pub fn trigger_go_to_definition(&self, window: &mut Window, cx: &mut App) {
        let focus_handle = self.state.read(cx).focus_handle(cx);
        focus_handle.focus(window, cx);
        window.dispatch_action(Box::new(GoToDefinition), cx);
    }

    pub fn language_id(&self) -> &'static str {
        self.language_spec.id
    }

    pub fn language_display(&self) -> &'static str {
        self.language_spec.label()
    }

    pub fn is_language_auto(&self) -> bool {
        self.language_auto
    }

    pub fn set_language_by_id(&mut self, language_id: &str, cx: &mut App) {
        let spec = find_language_spec(language_id);
        self.language_spec = spec;
        self.language_auto = false;
        {
            let mut ctrl = self.prediction.borrow_mut();
            ctrl.highlighter = spec.highlighter;
            ctrl.reset();
        }
        self.state.update(cx, |state, cx| {
            state.set_highlighter(spec.highlighter.to_string(), cx);
        });
    }

    pub fn set_untitled_language(&mut self, language_id: &str, cx: &mut App) {
        self.set_language_by_id(language_id, cx);
        self.language_auto = true;
    }

    pub fn load_text(
        &mut self,
        text: String,
        path: Option<&Path>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let spec = detect_language_spec_from_path(path);
        self.language_spec = spec;
        self.language_auto = true;
        self.prediction.borrow_mut().highlighter = spec.highlighter;
        self.with_prediction_suppressed(|| {
            self.state.update(cx, |state, cx| {
                state.set_highlighter(spec.highlighter.to_string(), cx);
                state.set_value(text, window, cx);
            });
        });
    }

    /// Replaces the entire document text while preserving cursor row/column as best as possible
    /// and emitting normal editor change history (used when applying external formatter output).
    pub fn apply_formatted_text(&self, formatted: String, window: &mut Window, cx: &mut App) {
        let prev_pos = self.cursor_position(cx);
        self.with_prediction_suppressed(|| {
            self.state.update(cx, |state, cx| {
                state.replace_all(formatted, window, cx);
                let total_lines = state.text().lines_len();
                if total_lines > 0 {
                    let row = (prev_pos.line as usize).min(total_lines - 1);
                    let line_str = state.text().slice_line(row).to_string();
                    let max_col = strip_line_terminator(&line_str).chars().count();
                    let col = (prev_pos.character as usize).min(max_col);
                    state.set_cursor_position(Position::new(row as u32, col as u32), window, cx);
                }
            });
        });
    }

    /// Updates syntax highlighting and display language after Save As or Auto reset without clearing text or undo history.
    pub fn set_language_from_path(&mut self, path: Option<&Path>, cx: &mut App) {
        let spec = detect_language_spec_from_path(path);
        self.language_spec = spec;
        self.language_auto = true;
        {
            let mut ctrl = self.prediction.borrow_mut();
            ctrl.highlighter = spec.highlighter;
            ctrl.reset();
        }
        self.state.update(cx, |state, cx| {
            state.set_highlighter(spec.highlighter.to_string(), cx);
        });
    }

    /// Reads an immutable snapshot from the single live Rope buffer.
    pub fn snapshot_text(&self, cx: &App) -> String {
        self.state.read(cx).text().to_string()
    }

    /// Returns `(selected_char_count, spanned_line_count)` for the active selection.
    pub fn selection_stats(&self, cx: &App) -> (usize, usize) {
        let state = self.state.read(cx);
        let range = state.selected_range();
        if range.is_empty() {
            return (0, 0);
        }
        let rope = state.text();
        let chars = rope.byte_to_char_idx(range.end) - rope.byte_to_char_idx(range.start);
        let lines = rope.offset_to_point(range.end).row - rope.offset_to_point(range.start).row + 1;
        (chars, lines)
    }

    pub fn has_selection(&self, cx: &App) -> bool {
        !self.state.read(cx).selected_range().is_empty()
    }

    pub fn selected_byte_range(&self, cx: &App) -> Range<usize> {
        self.state.read(cx).selected_range()
    }

    /// Returns 1-based inclusive `(start_line, end_line)` for the active selection (or current line).
    pub fn selected_line_range_1based(&self, cx: &App) -> (u32, u32) {
        let state = self.state.read(cx);
        let range = state.selected_range();
        if range.is_empty() {
            let line = state.cursor_position().line + 1;
            return (line, line);
        }
        let rope = state.text();
        let start_pos = rope.offset_to_position(range.start);
        let end_pos = rope.offset_to_position(range.end);
        let start_line = start_pos.line + 1;
        let end_line = if end_pos.line > start_pos.line && end_pos.character == 0 {
            end_pos.line
        } else {
            end_pos.line + 1
        };
        (start_line, end_line.max(start_line))
    }

    /// Returns 1-based `(start_line, start_col, end_line, end_col)` in Unicode char columns.
    pub fn selected_positions_1based(&self, cx: &App) -> (u32, u32, u32, u32) {
        let state = self.state.read(cx);
        let range = state.selected_range();
        let rope = state.text();
        let start = rope.offset_to_position(range.start);
        let end = rope.offset_to_position(range.end);
        (
            start.line + 1,
            start.character + 1,
            end.line + 1,
            end.character + 1,
        )
    }

    /// Returns a trimmed single-line preview for a 1-based line number.
    pub fn line_preview(&self, line_1based: u32, cx: &App) -> String {
        let state = self.state.read(cx);
        let rope = state.text();
        let total = rope.lines_len();
        if total == 0 {
            return String::new();
        }
        let row = (line_1based.saturating_sub(1) as usize).min(total - 1);
        let raw = rope.slice_line(row).to_string();
        let trimmed = strip_line_terminator(&raw).trim();
        if trimmed.chars().count() > 96 {
            let mut s: String = trimmed.chars().take(95).collect();
            s.push('…');
            s
        } else {
            trimmed.to_string()
        }
    }

    /// Inserts normalized plain text at the current cursor / selection as one atomic undo step.
    pub fn paste_plain_text(&self, raw: &str, window: &mut Window, cx: &mut App) {
        let normalized = normalize_plain_text_paste(raw);
        if normalized.is_empty() {
            return;
        }
        self.with_prediction_suppressed(|| {
            self.state.update(cx, |state, cx| {
                state.replace(normalized, window, cx);
            });
        });
    }

    /// Replaces the currently selected range with `replacement` as one atomic undo step.
    pub fn replace_selected_text(&self, replacement: String, window: &mut Window, cx: &mut App) {
        self.with_prediction_suppressed(|| {
            self.state.update(cx, |state, cx| {
                state.replace(replacement, window, cx);
            });
        });
    }

    pub fn line_count(&self, cx: &App) -> usize {
        self.state.read(cx).text().lines_len()
    }

    pub fn cursor_position(&self, cx: &App) -> Position {
        self.state.read(cx).cursor_position()
    }

    #[allow(dead_code)]
    pub fn cursor_byte_offset(&self, cx: &App) -> usize {
        self.state.read(cx).cursor()
    }

    /// Returns `true` while an IME composition preedit range is active in `EditorState`.
    ///
    /// Uncommitted IME preedit text MUST NOT be treated as saved or committed document text.
    pub fn is_composing(&self, cx: &App) -> bool {
        self.state.read(cx).is_composing()
    }

    /// Converts the current editor cursor position to an `LspPosition` under the negotiated
    /// `LspPositionEncoding` (UTF-16 / UTF-8 / UTF-32).
    #[allow(dead_code)] // Bridge consumed by L-03 completion/hover/definition UI and L-02 GPUI tests.
    pub fn cursor_lsp_position(&self, encoding: LspPositionEncoding, cx: &App) -> LspPosition {
        let pos = self.cursor_position(cx);
        self.editor_position_to_lsp_position(pos, encoding, cx)
    }

    /// Converts a 0-based `gpui-base::Position` (char column) to an `LspPosition` under `encoding`.
    #[allow(dead_code)] // Bridge consumed by L-03 completion/hover/definition UI and L-02 GPUI tests.
    pub fn editor_position_to_lsp_position(
        &self,
        pos: Position,
        encoding: LspPositionEncoding,
        cx: &App,
    ) -> LspPosition {
        let state = self.state.read(cx);
        let rope = state.text();
        let total_lines = rope.lines_len();
        if total_lines == 0 {
            return LspPosition::new(0, 0);
        }
        let row = (pos.line as usize).min(total_lines - 1);
        let line_str = rope.slice_line(row).to_string();
        let lsp_col = line_char_index_to_lsp_col(&line_str, pos.character as usize, encoding);
        LspPosition::new(row as u32, lsp_col)
    }

    /// Converts an `LspPosition` under `encoding` to a 0-based `gpui-base::Position` (char column).
    #[allow(dead_code)] // Bridge consumed by L-03 diagnostics/definition UI and L-02 GPUI tests.
    pub fn lsp_position_to_editor_position(
        &self,
        pos: LspPosition,
        encoding: LspPositionEncoding,
        cx: &App,
    ) -> Position {
        let state = self.state.read(cx);
        let rope = state.text();
        let total_lines = rope.lines_len();
        if total_lines == 0 {
            return Position::new(0, 0);
        }
        if (pos.line as usize) >= total_lines {
            let last_row = total_lines - 1;
            let last_line = rope.slice_line(last_row).to_string();
            let last_chars = strip_line_terminator(&last_line).chars().count();
            return Position::new(last_row as u32, last_chars as u32);
        }
        let row = pos.line as usize;
        let line_str = rope.slice_line(row).to_string();
        let char_idx = line_lsp_col_to_char_index(&line_str, pos.character, encoding);
        Position::new(row as u32, char_idx as u32)
    }

    /// Converts an `LspRange` under `encoding` to a normalized `Range<Position>` in `gpui-base`
    /// Unicode `char` coordinates.
    #[allow(dead_code)] // Bridge consumed by L-03 diagnostics/completion UI and L-02 GPUI tests.
    pub fn lsp_range_to_editor_positions(
        &self,
        range: LspRange,
        encoding: LspPositionEncoding,
        cx: &App,
    ) -> Range<Position> {
        let start = self.lsp_position_to_editor_position(range.start, encoding, cx);
        let end = self.lsp_position_to_editor_position(range.end, encoding, cx);
        if (start.line, start.character) <= (end.line, end.character) {
            start..end
        } else {
            end..start
        }
    }

    /// Jumps cursor and focus to an `LspPosition` under `encoding`, converting accurately across
    /// CJK, supplementary emoji surrogate pairs, and tabs.
    #[allow(dead_code)] // Bridge consumed by L-03 go-to-definition UI and L-02 GPUI tests.
    pub fn jump_to_lsp_position(
        &self,
        pos: LspPosition,
        encoding: LspPositionEncoding,
        window: &mut Window,
        cx: &mut App,
    ) -> Position {
        let editor_pos = self.lsp_position_to_editor_position(pos, encoding, cx);
        self.state.update(cx, |state, cx| {
            state.set_cursor_position(editor_pos, window, cx);
        });
        editor_pos
    }

    /// Converts a `gpui-base 0.13.0` `InputEditsEvent` batch into ordered, GPUI-independent
    /// `pinara_core::TextByteEdit` entries for incremental LSP `didChange` synchronization.
    #[allow(dead_code)] // Bridge consumed by L-03 live editor sync and L-02 GPUI tests.
    pub fn input_edits_event_to_byte_edits(event: &InputEditsEvent) -> Vec<TextByteEdit> {
        event
            .edits()
            .iter()
            .map(|(edit, after)| {
                let replacement = after.slice(edit.start_byte..edit.new_end_byte).to_string();
                TextByteEdit::new(edit.start_byte, edit.old_end_byte, replacement)
            })
            .collect()
    }

    /// Jumps cursor and viewport to a 1-based line and optional 1-based column, converting from
    /// compiler/linker column units (e.g. GCC display columns across CJK/emoji/tabs) into
    /// `gpui-base`'s 0-based Unicode `char` index.
    pub fn jump_to_line_column(
        &self,
        line_1based: u32,
        column_1based: Option<u32>,
        column_unit: ColumnUnit,
        window: &mut Window,
        cx: &mut App,
    ) -> Position {
        self.state.update(cx, |state, cx| {
            let total_lines = state.text().lines_len();
            let row = if total_lines == 0 {
                0
            } else {
                (line_1based.saturating_sub(1) as usize).min(total_lines - 1)
            };
            let line_str = state.text().slice_line(row).to_string();
            let col_char = column_1based
                .map(|c| diagnostic_column_to_char_index(&line_str, c, column_unit))
                .unwrap_or(0);
            let pos = Position::new(row as u32, col_char as u32);
            state.set_cursor_position(pos, window, cx);
            pos
        })
    }

    /// Replaces inline editor diagnostic underlines for this open document (source-tagged so
    /// compiler/linker diagnostics stay distinct from future clangd diagnostics).
    pub fn set_diagnostics(&self, diagnostics: &[&BuildDiagnostic], cx: &mut App) {
        self.state.update(cx, |state, cx| {
            let rope = state.text().clone();
            let total_lines = rope.lines_len();
            let Some(set) = state.diagnostics_mut() else {
                return;
            };
            set.reset(&rope);
            if total_lines == 0 {
                cx.notify();
                return;
            }

            for diag in diagnostics {
                let Some(line_1based) = diag.line else {
                    continue;
                };
                let start_row = (line_1based.saturating_sub(1) as usize).min(total_lines - 1);
                let start_line_str = rope.slice_line(start_row).to_string();
                let start_chars: Vec<char> = start_line_str.chars().collect();
                let start_line_len = start_chars.len();

                let (start_pos, end_pos) =
                    if let (Some(col_1based), Some(end_line_1based), Some(end_col_1based)) =
                        (diag.column, diag.end_line, diag.end_column)
                    {
                        let start_col = diagnostic_column_to_char_index(
                            &start_line_str,
                            col_1based,
                            diag.column_unit,
                        )
                        .min(start_line_len);
                        let end_row =
                            (end_line_1based.saturating_sub(1) as usize).min(total_lines - 1);
                        let end_line_str = rope.slice_line(end_row).to_string();
                        let end_line_len = end_line_str.chars().count();
                        let mut end_col = diagnostic_column_to_char_index(
                            &end_line_str,
                            end_col_1based,
                            diag.column_unit,
                        )
                        .min(end_line_len);
                        if end_row == start_row
                            && end_col <= start_col
                            && start_col < start_line_len
                        {
                            end_col = start_col + 1;
                        }
                        let s = Position::new(start_row as u32, start_col as u32);
                        let e = Position::new(end_row as u32, end_col as u32);
                        if (s.line, s.character) <= (e.line, e.character) {
                            (s, e)
                        } else {
                            (e, s)
                        }
                    } else if let Some(col_1based) = diag.column {
                        let start = diagnostic_column_to_char_index(
                            &start_line_str,
                            col_1based,
                            diag.column_unit,
                        )
                        .min(start_line_len);
                        let mut end = start;
                        while end < start_line_len
                            && (start_chars[end].is_alphanumeric() || start_chars[end] == '_')
                        {
                            end += 1;
                        }
                        if end == start && start < start_line_len {
                            end = start + 1;
                        }
                        (
                            Position::new(start_row as u32, start as u32),
                            Position::new(start_row as u32, end as u32),
                        )
                    } else {
                        let first_non_ws = start_chars
                            .iter()
                            .position(|c| !c.is_whitespace())
                            .unwrap_or(0);
                        (
                            Position::new(start_row as u32, first_non_ws as u32),
                            Position::new(
                                start_row as u32,
                                start_line_len.max(first_non_ws) as u32,
                            ),
                        )
                    };

                let severity = match diag.severity {
                    DiagnosticSeverity::Error => EditorDiagnosticSeverity::Error,
                    DiagnosticSeverity::Warning => EditorDiagnosticSeverity::Warning,
                    DiagnosticSeverity::Note => EditorDiagnosticSeverity::Info,
                    DiagnosticSeverity::Info => EditorDiagnosticSeverity::Hint,
                };
                let mut entry = EditorDiagnostic::new(start_pos..end_pos, diag.message.clone())
                    .with_severity(severity)
                    .with_source(diag.source.badge_label());
                if let Some(code) = &diag.code {
                    entry = entry.with_code(code.clone());
                }
                set.push(entry);
            }
            cx.notify();
        });
    }

    #[cfg(test)]
    pub fn diagnostic_count(&self, cx: &App) -> usize {
        self.state.read(cx).diagnostics().map_or(0, |set| set.len())
    }

    /// Installs a row highlight decoration to validate gutter/line decoration hooks.
    pub fn set_highlight_rows(&mut self, rows: Vec<usize>, cx: &mut App) {
        if let Some(old) = self.gutter_collection.take() {
            old.dispose(cx);
        }
        if rows.is_empty() {
            return;
        }
        let provider = Rc::new(GutterMarkerProvider { rows });
        let collection = self.state.update(cx, |state, cx| {
            state.create_line_decorations_collection(provider, cx)
        });
        self.gutter_collection = Some(collection);
    }

    pub(crate) fn set_debug_rows(&mut self, rows: Vec<(usize, DebugMarker)>, cx: &mut App) {
        if let Some(old) = self.debug_collection.take() {
            old.dispose(cx);
        }
        if !rows.is_empty() || matches!(self.language_id(), "c" | "cpp" | "asm") {
            self.debug_collection = Some(self.state.update(cx, |state, cx| {
                state.create_line_decorations_collection(Rc::new(DebugMarkers(rows)), cx)
            }));
        }
    }

    /// Updates gutter bookmark icons and subtle highlights for this tab's bookmarked 0-based rows.
    pub fn set_bookmark_rows(&mut self, rows: Vec<usize>, cx: &mut App) {
        if let Some(old) = self.bookmark_collection.take() {
            old.dispose(cx);
        }
        if rows.is_empty() {
            return;
        }
        let provider = Rc::new(BookmarkMarkerProvider { rows });
        let collection = self.state.update(cx, |state, cx| {
            state.create_line_decorations_collection(provider, cx)
        });
        self.bookmark_collection = Some(collection);
    }

    /// Applies inline Git Blame annotations to the end of each line via `InlayHintProvider`.
    pub fn set_blame_lines(&mut self, lines: Vec<GitBlameLine>, cx: &mut App) {
        *self.blame_lines.borrow_mut() = lines;
        self.state.update(cx, |state, cx| {
            state.refresh(cx);
        });
    }

    /// Clears inline Git Blame annotations from this editor.
    pub fn clear_blame_lines(&mut self, cx: &mut App) {
        if self.blame_lines.borrow().is_empty() {
            return;
        }
        self.blame_lines.borrow_mut().clear();
        self.state.update(cx, |state, cx| {
            state.refresh(cx);
        });
    }

    pub fn has_blame_active(&self) -> bool {
        !self.blame_lines.borrow().is_empty()
    }

    pub fn blame_line_at(&self, line_1based: u32) -> Option<GitBlameLine> {
        let blame = self.blame_lines.borrow();
        blame
            .binary_search_by_key(&line_1based, |entry| entry.line_number)
            .ok()
            .map(|idx| blame[idx].clone())
    }

    #[cfg(test)]
    #[inline(never)]
    pub fn render_element(&self, readonly: bool, cx: &App) -> AnyElement {
        self.render_with_background(readonly, None, cx)
    }

    pub fn render_with_background(
        &self,
        readonly: bool,
        background: Option<AnyElement>,
        cx: &App,
    ) -> AnyElement {
        let is_readonly = readonly || self.manual_readonly;
        let editor_el = Editor::new(&self.state)
            .gutter_style(self.guides.gutter_style())
            .appearance(background.is_none())
            .readonly(is_readonly)
            .bordered(false)
            .p_0()
            .h(relative(1.))
            .font(self.typography.font.clone())
            .line_height(relative(self.typography.line_height))
            .text_size(cx.theme().mono_font_size)
            // Suppress Win32 native popup menu while preserving gpui-base's right-click
            // selection retention & cursor placement; the workbench wraps the editor in
            // GPUI `ContextMenuExt` (`PopupMenu`) for themed shortcuts & actions.
            .context_menu(|_, _, _| NativeMenu::new())
            .into_any_element();
        let editor_el = div()
            .relative()
            .size_full()
            .bg(cx.theme().background)
            .children(background)
            .child(editor_el)
            .children((!is_readonly).then(|| self.render_prediction_ghost_overlay()))
            .into_any_element();
        self.guides.wrap(&self.state, editor_el, cx)
    }
}

/// Detects the full [`LanguageSpec`] for a file path (filenames & extensions).
pub fn detect_language_spec_from_path(path: Option<&Path>) -> &'static LanguageSpec {
    let Some(path) = path else {
        return find_language_spec("c");
    };
    if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
        let lower = name.to_ascii_lowercase();
        if lower == "cmakelists.txt" {
            return find_language_spec("cmake");
        }
        if lower == "makefile" || lower == "gnumakefile" || lower.ends_with(".mk") {
            return find_language_spec("make");
        }
        if lower == "cargo.lock" {
            return find_language_spec("toml");
        }
        if matches!(
            lower.as_str(),
            ".bashrc" | ".zshrc" | ".profile" | ".bash_profile" | ".env" | ".env.example"
        ) {
            return find_language_spec("bash");
        }
    }
    let id = match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("c" | "h") => "c",
        Some("cc" | "cpp" | "cxx" | "hpp" | "hxx" | "hh" | "ino") => "cpp",
        Some("cmake") => "cmake",
        Some("rs") => "rust",
        Some("json" | "jsonc" | "arb") => "json",
        Some("toml") => "toml",
        Some("yml" | "yaml") => "yaml",
        Some("md" | "markdown" | "mdx") => "markdown",
        Some("py" | "pyi" | "pyw") => "python",
        Some("js" | "mjs" | "cjs" | "jsx") => "javascript",
        Some("ts" | "mts" | "cts") => "typescript",
        Some("tsx") => "tsx",
        Some("go") => "go",
        Some("sh" | "bash" | "zsh" | "fish" | "ps1") => "bash",
        Some("mk" | "mak") => "make",
        Some("html" | "htm" | "xml" | "svg") => "html",
        Some("css" | "scss" | "less") => "css",
        Some("sql") => "sql",
        Some("diff" | "patch") => "diff",
        Some("java") => "java",
        Some("cs") => "csharp",
        Some("lua") => "lua",
        Some("zig") => "zig",
        Some("rb") => "ruby",
        Some("php") => "php",
        Some("swift") => "swift",
        Some("kt" | "kts") => "kotlin",
        Some("scala" | "sc") => "scala",
        Some("proto") => "proto",
        Some("graphql" | "gql") => "graphql",
        Some("ex" | "exs") => "elixir",
        Some("svelte") => "svelte",
        Some("astro") => "astro",
        Some("s" | "asm") => "asm",
        Some("ld" | "lds") => "ld",
        _ => "plaintext",
    };
    find_language_spec(id)
}

/// Returns `(highlighter_language, display_label)`.
#[allow(dead_code)]
pub fn detect_language_from_path(path: Option<&Path>) -> (&'static str, &'static str) {
    let spec = detect_language_spec_from_path(path);
    (spec.highlighter, spec.label())
}
