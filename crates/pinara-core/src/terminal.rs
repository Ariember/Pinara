//! Pure domain model for the integrated terminal (aligned with Winc):
//! - Installed shell catalog, command tokenization/quoting, and default PowerShell resolution.
//! - VT100/xterm screen grid, bounded scrollback buffer, SGR color/attribute state, OSC title tracking,
//!   alternate screen buffer, selection extraction, and DSR reply generation.
//! - Keyboard and bracketed-paste byte encoding for PTY input.

mod reflow;

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};
use unicode_width::UnicodeWidthChar as _;

/// Default scrollback history capacity (lines) per terminal tab.
pub const DEFAULT_TERMINAL_SCROLLBACK_LINES: usize = 5_000;

/// Minimum supported terminal grid columns.
pub const MIN_TERMINAL_COLS: u16 = 20;
/// Minimum supported terminal grid rows.
pub const MIN_TERMINAL_ROWS: u16 = 4;

/// A shell entry shown in Settings ("默认终端") and the terminal `+ ▾` picker menu.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShellChoice {
    /// Human-friendly display name (e.g. `"PowerShell"`, `"PowerShell 7"`, `"Git Bash"`).
    pub name: String,
    /// Launch command string (executable path/name plus optional arguments).
    pub command: String,
}

impl ShellChoice {
    pub fn new(name: impl Into<String>, command: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            command: command.into(),
        }
    }
}

/// Parse the configured program and arguments without shell expansion.
/// Double quotes group text, including empty arguments. Backslashes are literal.
pub fn command_words(input: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = None;
    let mut quoted = false;

    for ch in input.chars() {
        match ch {
            '"' => {
                quoted = !quoted;
                word.get_or_insert_with(String::new);
            }
            ch if !quoted && ch.is_whitespace() => {
                if let Some(value) = word.take() {
                    words.push(value);
                }
            }
            ch => word.get_or_insert_with(String::new).push(ch),
        }
    }

    words.extend(word);
    words
}

/// Quotes a command token with double quotes if it contains whitespace.
pub fn quote_shell_word(word: &str) -> String {
    if word.contains(char::is_whitespace) {
        format!("\"{word}\"")
    } else {
        word.to_owned()
    }
}

/// Extracts a concise program display name from a launch command (strips directory and `.exe`).
pub fn program_display_name(command: &str) -> String {
    let words = command_words(command);
    let program = words.first().map_or("", String::as_str);
    let file = program.rsplit(['/', '\\']).next().unwrap_or(program);
    let stripped = file
        .strip_suffix(".exe")
        .or_else(|| file.strip_suffix(".EXE"))
        .unwrap_or(file);
    match stripped.to_ascii_lowercase().as_str() {
        "pwsh" => "PowerShell 7".to_string(),
        "powershell" => "PowerShell".to_string(),
        "cmd" => crate::tr!("core.misc.terminal_cmd").to_string(),
        "" => crate::tr!("core.misc.terminal_default").to_string(),
        _ => stripped.to_string(),
    }
}

/// Builds the ordered Windows shell catalog from pure probe results (aligned with Winc `shells.rs`).
///
/// Order: PowerShell 7 (`pwsh.exe`, if installed) -> Windows PowerShell (`powershell.exe`) ->
/// Command Prompt (`cmd.exe`) -> Git Bash -> MSYS2 shells -> WSL distributions.
pub fn build_windows_shells(
    has_pwsh: bool,
    has_powershell: bool,
    has_cmd: bool,
    git_bash_path: Option<&str>,
    msys2_shells: Vec<ShellChoice>,
    wsl_distros: &[String],
) -> Vec<ShellChoice> {
    let mut out = Vec::new();
    if has_pwsh {
        out.push(ShellChoice::new("PowerShell 7", "pwsh.exe"));
    }
    if has_powershell {
        out.push(ShellChoice::new("Windows PowerShell", "powershell.exe"));
    }
    if has_cmd {
        out.push(ShellChoice::new(
            crate::tr!("core.misc.terminal_cmd_with_exe"),
            "cmd.exe",
        ));
    }
    if let Some(path) = git_bash_path
        && !path.trim().is_empty()
    {
        out.push(ShellChoice::new(
            "Git Bash",
            format!("{} --login -i", quote_shell_word(path.trim())),
        ));
    }
    out.extend(msys2_shells);
    for distro in wsl_distros {
        let trimmed = distro.trim();
        if !trimmed.is_empty() {
            out.push(ShellChoice::new(
                format!("{trimmed} (WSL)"),
                format!("wsl.exe -d {}", quote_shell_word(trimmed)),
            ));
        }
    }
    out
}

/// Compares two shell launch commands for equivalence (case-insensitive on Windows).
pub fn shell_commands_equal(a: &str, b: &str) -> bool {
    a.trim().eq_ignore_ascii_case(b.trim())
}

/// Resolves the effective default shell choice given optional user override (`settings.terminal_shell`)
/// and the list of shells detected on the host machine.
///
/// When `configured` is `None` or blank, automatically selects PowerShell (`pwsh.exe` if installed,
/// otherwise Windows PowerShell `powershell.exe`, falling back to the first detected shell or
/// `powershell.exe` before detection finishes).
pub fn resolve_default_shell(configured: Option<&str>, detected: &[ShellChoice]) -> ShellChoice {
    if let Some(cmd) = configured.map(str::trim).filter(|c| !c.is_empty()) {
        if let Some(known) = detected
            .iter()
            .find(|s| shell_commands_equal(&s.command, cmd))
        {
            return known.clone();
        }
        return ShellChoice::new(program_display_name(cmd), cmd.to_string());
    }

    if let Some(ps) = detected.iter().find(|s| {
        shell_commands_equal(&s.command, "powershell.exe")
            || shell_commands_equal(&s.command, "pwsh.exe")
    }) {
        // Prefer Windows PowerShell / PowerShell 7 in detected order (pwsh -> powershell).
        return ps.clone();
    }

    if let Some(first) = detected.first() {
        return first.clone();
    }

    ShellChoice::new("PowerShell", "powershell.exe")
}

/// Returns the shell list for the terminal `+ ▾` dropdown menu: configured default first,
/// followed by remaining detected shells without duplicates (aligned with Winc `terminal_shell_list`).
pub fn ordered_shell_menu_choices(
    configured: Option<&str>,
    detected: &[ShellChoice],
) -> Vec<ShellChoice> {
    let default = resolve_default_shell(configured, detected);
    let mut list = Vec::with_capacity(detected.len() + 1);
    list.push(default.clone());
    for shell in detected {
        if !shell_commands_equal(&shell.command, &default.command) {
            list.push(shell.clone());
        }
    }
    list
}

/// Terminal grid dimensions (columns × rows).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalSize {
    pub cols: u16,
    pub rows: u16,
}

impl TerminalSize {
    pub const DEFAULT: Self = Self {
        cols: 100,
        rows: 24,
    };

    pub fn new(cols: u16, rows: u16) -> Self {
        Self {
            cols: cols.max(MIN_TERMINAL_COLS),
            rows: rows.max(MIN_TERMINAL_ROWS),
        }
    }
}

impl Default for TerminalSize {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Cell foreground/background color.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TerminalColor {
    #[default]
    Default,
    Indexed(u8),
    Rgb(u8, u8, u8),
}

/// Visual attributes for a single terminal cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CellFlags(u8);

impl CellFlags {
    pub const NONE: Self = Self(0);
    pub const BOLD: Self = Self(1 << 0);
    pub const DIM: Self = Self(1 << 1);
    pub const ITALIC: Self = Self(1 << 2);
    pub const UNDERLINE: Self = Self(1 << 3);
    pub const INVERSE: Self = Self(1 << 4);
    pub const STRIKETHROUGH: Self = Self(1 << 5);
    pub const HIDDEN: Self = Self(1 << 6);

    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    pub fn insert(&mut self, other: Self) {
        self.0 |= other.0;
    }

    pub fn remove(&mut self, other: Self) {
        self.0 &= !other.0;
    }
}

/// SGR style state applied to newly written cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CellStyle {
    pub fg: TerminalColor,
    pub bg: TerminalColor,
    pub flags: CellFlags,
}

/// A single character cell in the terminal grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalCell {
    /// Character stored in this cell (`' '` for blank, `'\0'` for wide-character continuation).
    pub ch: char,
    /// Display width: `1` normal, `2` wide (CJK/emoji), `0` continuation or wide-wrap padding.
    pub width: u8,
    pub style: CellStyle,
}

impl Default for TerminalCell {
    fn default() -> Self {
        Self::blank(CellStyle::default())
    }
}

impl TerminalCell {
    pub const fn blank(style: CellStyle) -> Self {
        Self {
            ch: ' ',
            width: 1,
            style,
        }
    }

    pub const fn continuation(style: CellStyle) -> Self {
        Self {
            ch: '\0',
            width: 0,
            style,
        }
    }
}

/// One logical row in the screen or scrollback buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalRow {
    pub cells: Vec<TerminalCell>,
    /// `true` when this row soft-wrapped onto the next row.
    pub wrapped: bool,
}

impl TerminalRow {
    pub fn blank(cols: usize, style: CellStyle) -> Self {
        Self {
            cells: vec![TerminalCell::blank(style); cols],
            wrapped: false,
        }
    }

    pub fn clear(&mut self, style: CellStyle) {
        for cell in &mut self.cells {
            *cell = TerminalCell::blank(style);
        }
        self.wrapped = false;
    }

    pub fn resize(&mut self, cols: usize, style: CellStyle) {
        self.cells.resize(cols, TerminalCell::blank(style));
    }

    /// Extracts plain trimmed text from this row (skipping wide-char continuation placeholders).
    pub fn plain_text(&self) -> String {
        let mut s = String::with_capacity(self.cells.len());
        for cell in &self.cells {
            if cell.width > 0 && cell.ch != '\0' {
                s.push(cell.ch);
            }
        }
        s.trim_end_matches(' ').to_string()
    }

    /// Extracts text for a column slice `[start_col..end_col)` (clamped to row length).
    pub fn slice_text(&self, start_col: usize, end_col: usize) -> String {
        let end = end_col.min(self.cells.len());
        let start = start_col.min(end);
        let mut s = String::new();
        for cell in &self.cells[start..end] {
            if cell.width > 0 && cell.ch != '\0' {
                s.push(cell.ch);
            }
        }
        if self.wrapped && end == self.cells.len() {
            s
        } else {
            s.trim_end_matches(' ').to_string()
        }
    }
}

/// Terminal cursor shape controlled by user settings or `DECSCUSR` (`CSI Ps SP q`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalCursorShape {
    #[default]
    Bar,
    Block,
    Underline,
}

/// Active terminal modes toggled by DEC private mode escape sequences.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalModes {
    pub cursor_visible: bool,
    pub app_cursor_keys: bool,
    pub bracketed_paste: bool,
    pub auto_wrap: bool,
    pub alt_screen: bool,
    pub cursor_shape: TerminalCursorShape,
    pub cursor_shape_explicit: bool,
    pub cursor_blink: bool,
}

impl Default for TerminalModes {
    fn default() -> Self {
        Self {
            cursor_visible: true,
            app_cursor_keys: false,
            bracketed_paste: false,
            auto_wrap: true,
            alt_screen: false,
            cursor_shape: TerminalCursorShape::Bar,
            cursor_shape_explicit: false,
            cursor_blink: true,
        }
    }
}

/// Cursor position in the visible grid (0-based row and column).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TerminalCursor {
    pub row: usize,
    pub col: usize,
}

/// A point in the combined scrollback + screen history (0-based absolute line and column).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub struct TerminalPoint {
    pub line: usize,
    pub col: usize,
}

/// Active text selection in the terminal viewport.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalSelection {
    pub anchor: TerminalPoint,
    pub head: TerminalPoint,
}

impl TerminalSelection {
    pub fn ordered(self) -> (TerminalPoint, TerminalPoint) {
        if self.anchor <= self.head {
            (self.anchor, self.head)
        } else {
            (self.head, self.anchor)
        }
    }

    pub fn is_empty(self) -> bool {
        self.anchor == self.head
    }
}

/// A single text search match across terminal scrollback and visible grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalSearchMatch {
    pub start: TerminalPoint,
    pub end: TerminalPoint,
}

/// Resolved target of a clickable link or file diagnostic token in terminal output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalLinkTarget {
    Url(String),
    File {
        path: String,
        line: Option<u32>,
        col: Option<u32>,
    },
}

/// A detected clickable link or file path with its exact cell selection span.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalDetectedLink {
    pub selection: TerminalSelection,
    pub target: TerminalLinkTarget,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ParserState {
    Ground,
    Escape,
    EscapeIntermediate,
    CsiEntry,
    CsiIgnore,
    OscString,
    OscEscape,
    IgnoreString,
    IgnoreStringEscape,
}

#[derive(Debug, Clone)]
struct SavedCursor {
    cursor: TerminalCursor,
    style: CellStyle,
    pending_wrap: bool,
}

#[derive(Debug, Clone)]
struct SavedPrimaryScreen {
    rows: Vec<TerminalRow>,
    cursor: TerminalCursor,
    style: CellStyle,
    scroll_top: usize,
    scroll_bottom: usize,
    pending_wrap: bool,
}

/// Stateful VT100/xterm terminal emulator backed by a bounded scrollback buffer.
#[derive(Debug, Clone)]
pub struct TerminalScreen {
    cols: usize,
    rows: usize,
    max_scrollback: usize,
    scrollback: VecDeque<TerminalRow>,
    grid: Vec<TerminalRow>,
    cursor: TerminalCursor,
    style: CellStyle,
    modes: TerminalModes,
    scroll_top: usize,
    scroll_bottom: usize,
    pending_wrap: bool,
    rewriting_line: bool,
    interrupt_pending: bool,
    saved_cursor: Option<SavedCursor>,
    saved_primary: Option<SavedPrimaryScreen>,
    title: Option<String>,
    cwd: Option<String>,
    last_graphic_char: Option<char>,
    parser_state: ParserState,
    csi_params: Vec<u8>,
    csi_intermediates: Vec<u8>,
    osc_buf: Vec<u8>,
    utf8_buf: [u8; 4],
    utf8_len: usize,
    utf8_expected: usize,
    pending_replies: Vec<Vec<u8>>,
}

impl TerminalScreen {
    pub fn new(size: TerminalSize, max_scrollback: usize) -> Self {
        let cols = usize::from(size.cols.max(MIN_TERMINAL_COLS));
        let rows = usize::from(size.rows.max(MIN_TERMINAL_ROWS));
        let grid = (0..rows)
            .map(|_| TerminalRow::blank(cols, CellStyle::default()))
            .collect();
        Self {
            cols,
            rows,
            max_scrollback,
            scrollback: VecDeque::new(),
            grid,
            cursor: TerminalCursor::default(),
            style: CellStyle::default(),
            modes: TerminalModes::default(),
            scroll_top: 0,
            scroll_bottom: rows.saturating_sub(1),
            pending_wrap: false,
            rewriting_line: false,
            interrupt_pending: false,
            saved_cursor: None,
            saved_primary: None,
            title: None,
            cwd: None,
            last_graphic_char: None,
            parser_state: ParserState::Ground,
            csi_params: Vec::with_capacity(32),
            csi_intermediates: Vec::with_capacity(8),
            osc_buf: Vec::with_capacity(64),
            utf8_buf: [0; 4],
            utf8_len: 0,
            utf8_expected: 0,
            pending_replies: Vec::new(),
        }
    }

    pub fn size(&self) -> TerminalSize {
        TerminalSize {
            cols: self.cols as u16,
            rows: self.rows as u16,
        }
    }

    pub fn cols(&self) -> usize {
        self.cols
    }

    pub fn rows(&self) -> usize {
        self.rows
    }

    pub fn cursor(&self) -> TerminalCursor {
        self.cursor
    }

    pub fn modes(&self) -> TerminalModes {
        self.modes
    }

    pub fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    pub fn cwd(&self) -> Option<&str> {
        self.cwd.as_deref()
    }

    pub fn scrollback_len(&self) -> usize {
        if self.modes.alt_screen {
            0
        } else {
            self.scrollback.len()
        }
    }

    pub fn total_lines(&self) -> usize {
        self.scrollback_len() + self.rows
    }

    /// Returns row at absolute line index (`0..total_lines()`).
    pub fn line(&self, abs_line: usize) -> Option<&TerminalRow> {
        let sb_len = self.scrollback_len();
        if abs_line < sb_len {
            self.scrollback.get(abs_line)
        } else {
            self.grid.get(abs_line - sb_len)
        }
    }

    /// Drains any queued terminal responses (e.g. DSR cursor position reports `CSI 6 n`).
    pub fn take_pending_replies(&mut self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.pending_replies)
    }

    /// Discards history and previous output while a live shell still owns the cursor line.
    pub fn clear_before_cursor(&mut self) {
        if self.modes.alt_screen {
            return;
        }
        let mut first = self.cursor.row;
        while first > 0 && self.grid[first - 1].wrapped {
            first -= 1
        }
        // A very long command can start in scrollback.
        if first == 0 {
            let keep_from = self
                .scrollback
                .iter()
                .rposition(|r| !r.wrapped)
                .map_or(0, |i| i + 1);
            self.scrollback.drain(..keep_from);
        } else {
            self.scrollback.clear();
        }
        for row in &mut self.grid[..first] {
            row.clear(CellStyle::default());
        }
    }

    /// Clears scrollback and visible screen, resetting cursor to top-left.
    pub fn clear_all(&mut self) {
        self.cancel_line_rewrite();
        self.scrollback.clear();
        for row in &mut self.grid {
            row.clear(CellStyle::default());
        }
        self.cursor = TerminalCursor::default();
        self.pending_wrap = false;
        self.last_graphic_char = None;
    }

    /// Resizes the terminal grid cleanly without panicking.
    pub fn resize(&mut self, new_size: TerminalSize) {
        let new_cols = usize::from(new_size.cols.max(MIN_TERMINAL_COLS));
        let new_rows = usize::from(new_size.rows.max(MIN_TERMINAL_ROWS));
        if new_cols == self.cols && new_rows == self.rows {
            return;
        }

        self.cancel_line_rewrite();
        if new_cols != self.cols && !self.modes.alt_screen {
            self.reflow(new_cols, new_rows);
            self.cols = new_cols;
            self.rows = new_rows;
            self.scroll_top = 0;
            self.scroll_bottom = new_rows - 1;
            return;
        }

        for row in &mut self.grid {
            row.resize(new_cols, CellStyle::default());
        }

        if new_rows > self.rows {
            let add = new_rows - self.rows;
            if !self.modes.alt_screen {
                // Pull recent scrollback lines back into view when growing vertically.
                let pull = add.min(self.scrollback.len());
                for _ in 0..pull {
                    if let Some(mut row) = self.scrollback.pop_back() {
                        row.resize(new_cols, CellStyle::default());
                        self.grid.insert(0, row);
                        self.cursor.row = self.cursor.row.saturating_add(1);
                    }
                }
            }
            while self.grid.len() < new_rows {
                self.grid
                    .push(TerminalRow::blank(new_cols, CellStyle::default()));
            }
        } else if new_rows < self.rows {
            let drop_count = self.rows - new_rows;
            let trim_from_top = self
                .cursor
                .row
                .saturating_sub(new_rows.saturating_sub(1))
                .min(drop_count);
            for _ in 0..trim_from_top {
                if !self.grid.is_empty() {
                    let row = self.grid.remove(0);
                    if !self.modes.alt_screen {
                        self.push_scrollback(row);
                    }
                    self.cursor.row = self.cursor.row.saturating_sub(1);
                }
            }
            self.grid.truncate(new_rows);
            while self.grid.len() < new_rows {
                self.grid
                    .push(TerminalRow::blank(new_cols, CellStyle::default()));
            }
        }

        self.cols = new_cols;
        self.rows = new_rows;
        self.scroll_top = 0;
        self.scroll_bottom = new_rows.saturating_sub(1);
        self.cursor.row = self.cursor.row.min(new_rows.saturating_sub(1));
        self.cursor.col = self.cursor.col.min(new_cols.saturating_sub(1));
        self.pending_wrap = false;
    }

    /// Called only after the PTY accepted user input. Never erase on keydown:
    /// a task may ignore Ctrl+C or finish its output with a newline.
    pub fn note_input(&mut self, interrupt: bool) {
        self.interrupt_pending = interrupt && !self.modes.alt_screen;
    }

    fn cancel_line_rewrite(&mut self) {
        self.rewriting_line = false;
        self.interrupt_pending = false;
    }

    /// Feeds raw PTY output bytes into the VT100/UTF-8 state machine.
    pub fn process_bytes(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.process_byte(byte);
        }
    }

    /// Extracts plain text across a selection range.
    pub fn extract_selection_text(&self, sel: TerminalSelection) -> String {
        if sel.is_empty() {
            return String::new();
        }
        let (start, end) = sel.ordered();
        let total = self.total_lines();
        if total == 0 || start.line >= total {
            return String::new();
        }
        let end_line = end.line.min(total - 1);
        let mut out = String::new();
        for line_idx in start.line..=end_line {
            let Some(row) = self.line(line_idx) else {
                continue;
            };
            let c0 = if line_idx == start.line { start.col } else { 0 };
            let c1 = if line_idx == end_line {
                end.col
            } else {
                row.cells.len()
            };
            out.push_str(&row.slice_text(c0, c1));
            if line_idx < end_line && !row.wrapped {
                out.push('\n');
            }
        }
        out
    }

    /// Extracts all non-empty visible + scrollback text (for debugging/tests/copy-all).
    pub fn dump_plain_text(&self) -> String {
        let total = self.total_lines();
        let mut lines: Vec<String> = (0..total)
            .filter_map(|i| self.line(i).map(TerminalRow::plain_text))
            .collect();
        while lines.last().is_some_and(|l| l.is_empty()) {
            lines.pop();
        }
        lines.join("\n")
    }

    /// Computes double-click word/token boundary selection on `pt.line`.
    pub fn word_selection_at(&self, pt: TerminalPoint) -> Option<TerminalSelection> {
        let row = self.line(pt.line)?;
        let content_end = row_content_end_col(row);
        if content_end == 0 || pt.col >= content_end {
            return None;
        }

        let mut col = pt.col;
        while col > 0 && row.cells[col].width == 0 {
            col -= 1;
        }
        let target_class = classify_word_char(row.cells[col].ch);

        let mut start_col = col;
        while start_col > 0 {
            let mut prev = start_col - 1;
            while prev > 0 && row.cells[prev].width == 0 {
                prev -= 1;
            }
            if row.cells[prev].width == 0 {
                break;
            }
            if classify_word_char(row.cells[prev].ch) == target_class {
                start_col = prev;
            } else {
                break;
            }
        }

        let mut end_col = col + 1;
        while end_col < row.cells.len() && row.cells[end_col].width == 0 {
            end_col += 1;
        }
        while end_col < content_end {
            let cell = row.cells[end_col];
            if cell.width == 0 {
                end_col += 1;
                continue;
            }
            if classify_word_char(cell.ch) == target_class {
                end_col += 1;
                while end_col < row.cells.len() && row.cells[end_col].width == 0 {
                    end_col += 1;
                }
            } else {
                break;
            }
        }

        Some(TerminalSelection {
            anchor: TerminalPoint {
                line: pt.line,
                col: start_col,
            },
            head: TerminalPoint {
                line: pt.line,
                col: end_col,
            },
        })
    }

    /// Computes triple-click logical line selection across soft-wrapped rows.
    pub fn line_selection_at(&self, line: usize) -> Option<TerminalSelection> {
        let total = self.total_lines();
        if line >= total {
            return None;
        }

        let mut first_line = line;
        while first_line > 0 {
            if self.line(first_line - 1).is_some_and(|prev| prev.wrapped) {
                first_line -= 1;
            } else {
                break;
            }
        }

        let mut last_line = line;
        while last_line + 1 < total {
            if self.line(last_line).is_some_and(|curr| curr.wrapped) {
                last_line += 1;
            } else {
                break;
            }
        }

        Some(TerminalSelection {
            anchor: TerminalPoint {
                line: first_line,
                col: 0,
            },
            head: TerminalPoint {
                line: last_line,
                col: self.cols,
            },
        })
    }

    /// Selects all terminal content from `(0, 0)` through the last non-blank line.
    pub fn select_all(&self) -> Option<TerminalSelection> {
        let total = self.total_lines();
        let last_non_blank = (0..total)
            .rev()
            .find(|&idx| self.line(idx).is_some_and(|r| row_content_end_col(r) > 0))?;

        Some(TerminalSelection {
            anchor: TerminalPoint { line: 0, col: 0 },
            head: TerminalPoint {
                line: last_non_blank,
                col: self.cols,
            },
        })
    }

    /// Searches scrollback and visible grid rows, mapping UTF-8 matches back to cell columns.
    pub fn search_text(&self, query: &str, case_sensitive: bool) -> Vec<TerminalSearchMatch> {
        if query.is_empty() {
            return Vec::new();
        }
        let needle: std::borrow::Cow<'_, str> = if case_sensitive {
            std::borrow::Cow::Borrowed(query)
        } else {
            std::borrow::Cow::Owned(query.to_lowercase())
        };
        if needle.is_empty() {
            return Vec::new();
        }

        let mut matches = Vec::new();
        let mut haystack = String::new();
        // (byte_start, byte_end, start_col, end_col)
        let mut spans: Vec<(usize, usize, TerminalPoint, TerminalPoint)> = Vec::new();

        for line_idx in 0..self.total_lines() {
            let Some(row) = self.line(line_idx) else {
                continue;
            };
            let content_end = if row.wrapped {
                row.cells.len()
            } else {
                row_content_end_col(row)
            };

            let mut col = 0;
            while col < content_end {
                let cell = row.cells[col];
                if cell.width == 0 || cell.ch == '\0' {
                    col += 1;
                    continue;
                }
                let mut end_col = col + 1;
                while end_col < row.cells.len() && row.cells[end_col].width == 0 {
                    end_col += 1;
                }
                let byte_start = haystack.len();
                if case_sensitive {
                    haystack.push(cell.ch);
                } else {
                    for lower in cell.ch.to_lowercase() {
                        haystack.push(lower);
                    }
                }
                let byte_end = haystack.len();
                if byte_end > byte_start {
                    spans.push((
                        byte_start,
                        byte_end,
                        TerminalPoint {
                            line: line_idx,
                            col,
                        },
                        TerminalPoint {
                            line: line_idx,
                            col: end_col,
                        },
                    ));
                }
                col = end_col;
            }

            if row.wrapped && line_idx + 1 < self.total_lines() {
                continue;
            }

            for (match_start, matched) in haystack.match_indices(needle.as_ref()) {
                let match_end = match_start + matched.len();
                let start_span_idx = spans.partition_point(|s| s.1 <= match_start);
                let end_span_idx = spans.partition_point(|s| s.0 < match_end);
                if start_span_idx < spans.len() && end_span_idx > start_span_idx {
                    matches.push(TerminalSearchMatch {
                        start: spans[start_span_idx].2,
                        end: spans[end_span_idx - 1].3,
                    });
                }
            }
            haystack.clear();
            spans.clear();
        }

        matches
    }

    /// Detects a clickable `http(s)://` URL or file diagnostic token covering `pt`.
    pub fn link_at(&self, pt: TerminalPoint) -> Option<TerminalDetectedLink> {
        let row = self.line(pt.line)?;
        let content_end = row_content_end_col(row);
        if content_end == 0 || pt.col >= content_end {
            return None;
        }

        let (row_text, chars) = extract_row_chars(row, content_end);
        if chars.is_empty() {
            return None;
        }

        // Locate the whitespace-delimited token span containing `pt.col`.
        let mut ws_start = 0;
        while ws_start < chars.len() {
            if chars[ws_start].ch.is_whitespace() {
                ws_start += 1;
                continue;
            }
            let mut ws_end = ws_start + 1;
            while ws_end < chars.len() && !chars[ws_end].ch.is_whitespace() {
                ws_end += 1;
            }

            let span_start_col = chars[ws_start].start_col;
            let span_end_col = chars[ws_end - 1].end_col;
            if pt.col >= span_start_col && pt.col < span_end_col {
                if let Some(url_link) = detect_url_in_chars(&row_text, &chars, ws_start, ws_end, pt)
                {
                    return Some(url_link);
                }
                if let Some(file_link) =
                    detect_file_in_chars(&row_text, &chars, ws_start, ws_end, pt)
                {
                    return Some(file_link);
                }
                return None;
            }

            ws_start = ws_end;
        }

        None
    }

    fn process_byte(&mut self, byte: u8) {
        // Handle incomplete UTF-8 sequences in ground state first.
        if self.parser_state == ParserState::Ground && self.utf8_expected > 0 {
            if (byte & 0b1100_0000) == 0b1000_0000 {
                self.utf8_buf[self.utf8_len] = byte;
                self.utf8_len += 1;
                if self.utf8_len == self.utf8_expected {
                    let raw = self.utf8_buf;
                    let len = self.utf8_len;
                    self.utf8_len = 0;
                    self.utf8_expected = 0;
                    if let Ok(s) = std::str::from_utf8(&raw[..len]) {
                        for ch in s.chars() {
                            self.put_char(ch);
                        }
                    } else {
                        self.put_char('\u{FFFD}');
                    }
                }
                return;
            }
            // Invalid continuation: emit replacement and reprocess current byte.
            self.utf8_len = 0;
            self.utf8_expected = 0;
            self.put_char('\u{FFFD}');
        }

        match self.parser_state {
            ParserState::Ground => match byte {
                0x1b => self.parser_state = ParserState::Escape,
                0x00..=0x1f => self.execute_control(byte),
                0x20..=0x7e => self.put_char(byte as char),
                0x7f => {}
                0xc2..=0xdf => {
                    self.utf8_buf[0] = byte;
                    self.utf8_len = 1;
                    self.utf8_expected = 2;
                }
                0xe0..=0xef => {
                    self.utf8_buf[0] = byte;
                    self.utf8_len = 1;
                    self.utf8_expected = 3;
                }
                0xf0..=0xf4 => {
                    self.utf8_buf[0] = byte;
                    self.utf8_len = 1;
                    self.utf8_expected = 4;
                }
                _ => self.put_char('\u{FFFD}'),
            },
            ParserState::Escape => self.dispatch_escape_byte(byte),
            ParserState::EscapeIntermediate => match byte {
                0x30..=0x7e => self.parser_state = ParserState::Ground,
                0x20..=0x2f | 0x7f => {}
                0x18 | 0x1a => self.parser_state = ParserState::Ground,
                0x1b => self.parser_state = ParserState::Escape,
                0x00..=0x17 | 0x19 | 0x1c..=0x1f => self.execute_control(byte),
                _ => self.parser_state = ParserState::Ground,
            },
            ParserState::CsiEntry => match byte {
                0x40..=0x7e => {
                    let params = std::mem::take(&mut self.csi_params);
                    let intermediates = std::mem::take(&mut self.csi_intermediates);
                    self.parser_state = ParserState::Ground;
                    self.dispatch_csi(&params, &intermediates, byte);
                }
                0x30..=0x3f => {
                    if !self.csi_intermediates.is_empty() || self.csi_params.len() >= 256 {
                        self.csi_params.clear();
                        self.csi_intermediates.clear();
                        self.parser_state = ParserState::CsiIgnore;
                    } else {
                        self.csi_params.push(byte);
                    }
                }
                0x20..=0x2f => {
                    if self.csi_intermediates.len() < 16 {
                        self.csi_intermediates.push(byte);
                    } else {
                        self.csi_params.clear();
                        self.csi_intermediates.clear();
                        self.parser_state = ParserState::CsiIgnore;
                    }
                }
                0x18 | 0x1a => {
                    self.csi_params.clear();
                    self.csi_intermediates.clear();
                    self.parser_state = ParserState::Ground;
                }
                0x1b => {
                    self.csi_params.clear();
                    self.csi_intermediates.clear();
                    self.parser_state = ParserState::Escape;
                }
                0x00..=0x17 | 0x19 | 0x1c..=0x1f => {
                    // C0 controls can interleave inside CSI sequences.
                    self.execute_control(byte);
                }
                0x7f => {}
                _ => {
                    self.csi_params.clear();
                    self.csi_intermediates.clear();
                    self.parser_state = ParserState::CsiIgnore;
                }
            },
            ParserState::CsiIgnore => match byte {
                0x40..=0x7e | 0x18 | 0x1a => self.parser_state = ParserState::Ground,
                0x1b => self.parser_state = ParserState::Escape,
                0x00..=0x17 | 0x19 | 0x1c..=0x1f => self.execute_control(byte),
                _ => {}
            },
            ParserState::OscString => match byte {
                0x07 => {
                    let data = std::mem::take(&mut self.osc_buf);
                    self.parser_state = ParserState::Ground;
                    self.dispatch_osc(&data);
                }
                0x18 | 0x1a => {
                    self.osc_buf.clear();
                    self.parser_state = ParserState::Ground;
                }
                0x1b => self.parser_state = ParserState::OscEscape,
                _ => {
                    if self.osc_buf.len() < 4096 {
                        self.osc_buf.push(byte);
                    }
                }
            },
            ParserState::OscEscape => {
                if byte == b'\\' {
                    let data = std::mem::take(&mut self.osc_buf);
                    self.parser_state = ParserState::Ground;
                    self.dispatch_osc(&data);
                } else {
                    self.osc_buf.clear();
                    self.dispatch_escape_byte(byte);
                }
            }
            ParserState::IgnoreString => match byte {
                0x07 | 0x18 | 0x1a => self.parser_state = ParserState::Ground,
                0x1b => self.parser_state = ParserState::IgnoreStringEscape,
                _ => {}
            },
            ParserState::IgnoreStringEscape => {
                if byte == b'\\' {
                    self.parser_state = ParserState::Ground;
                } else {
                    self.dispatch_escape_byte(byte);
                }
            }
        }
    }

    fn dispatch_escape_byte(&mut self, byte: u8) {
        match byte {
            b'[' => {
                self.csi_params.clear();
                self.csi_intermediates.clear();
                self.parser_state = ParserState::CsiEntry;
            }
            b']' => {
                self.osc_buf.clear();
                self.parser_state = ParserState::OscString;
            }
            b'P' | b'_' | b'^' | b'X' => {
                // DCS (ESC P), APC (ESC _), PM (ESC ^), SOS (ESC X)
                self.parser_state = ParserState::IgnoreString;
            }
            0x20..=0x2f => {
                self.parser_state = ParserState::EscapeIntermediate;
            }
            b'7' => {
                self.save_cursor();
                self.parser_state = ParserState::Ground;
            }
            b'8' => {
                self.restore_cursor();
                self.parser_state = ParserState::Ground;
            }
            b'D' => {
                self.line_feed();
                self.parser_state = ParserState::Ground;
            }
            b'E' => {
                self.cursor.col = 0;
                self.pending_wrap = false;
                self.line_feed();
                self.parser_state = ParserState::Ground;
            }
            b'M' => {
                self.reverse_index();
                self.parser_state = ParserState::Ground;
            }
            b'c' => {
                self.reset();
                self.parser_state = ParserState::Ground;
            }
            0x18 | 0x1a => self.parser_state = ParserState::Ground,
            0x1b => self.parser_state = ParserState::Escape,
            0x00..=0x17 | 0x19 | 0x1c..=0x1f => {
                self.execute_control(byte);
                self.parser_state = ParserState::Escape;
            }
            0x7f => self.parser_state = ParserState::Escape,
            _ => self.parser_state = ParserState::Ground,
        }
    }

    fn execute_control(&mut self, byte: u8) {
        match byte {
            0x08 => {
                // Backspace (BS)
                self.cancel_line_rewrite();
                self.pending_wrap = false;
                self.cursor.col = self.cursor.col.saturating_sub(1);
            }
            0x09 => {
                // Tab (HT) — advance to next 8-column stop
                self.cancel_line_rewrite();
                self.pending_wrap = false;
                let next = ((self.cursor.col / 8) + 1) * 8;
                self.cursor.col = next.min(self.cols.saturating_sub(1));
            }
            0x0a..=0x0c => {
                // LF, VT, FF
                self.line_feed();
            }
            0x0d => {
                // Carriage return (CR)
                self.rewriting_line = !self.modes.alt_screen;
                self.cursor.col = 0;
                self.pending_wrap = false;
            }
            0x07 => {
                // BEL — no-op
            }
            _ => {}
        }
    }

    fn put_char(&mut self, ch: char) {
        let width = ch.width().unwrap_or(0);
        if width == 0 {
            return;
        }
        let width = width.min(2);
        self.last_graphic_char = Some(ch);

        if self.pending_wrap {
            if self.modes.auto_wrap {
                if let Some(row) = self.grid.get_mut(self.cursor.row) {
                    row.wrapped = true;
                }
                self.cursor.col = 0;
                self.line_feed();
            } else {
                self.cursor.col = self.cols.saturating_sub(1);
            }
            self.pending_wrap = false;
        }

        if width == 2 && self.cursor.col + 1 >= self.cols {
            if self.modes.auto_wrap {
                if let Some(row) = self.grid.get_mut(self.cursor.row) {
                    row.wrapped = true;
                    let last = &mut row.cells[self.cursor.col];
                    if last.ch == ' ' && last.width == 1 {
                        *last = TerminalCell::continuation(last.style);
                    }
                }
                self.cursor.col = 0;
                self.line_feed();
            } else {
                return;
            }
        }

        let row_idx = self.cursor.row.min(self.rows.saturating_sub(1));
        let col_idx = self.cursor.col.min(self.cols.saturating_sub(1));
        // ConPTY can overwrite a progress line with a shorter prompt or ^C
        // without sending EL. Preserve the prefix already written since CR.
        if self.interrupt_pending {
            if self.rewriting_line {
                let row = &mut self.grid[row_idx];
                row.cells[col_idx..].fill(TerminalCell::default());
                row.wrapped = false;
            }
            self.cancel_line_rewrite();
        }
        self.clear_wide_overlap(row_idx, col_idx);
        if width == 2 && col_idx + 1 < self.cols {
            self.clear_wide_overlap(row_idx, col_idx + 1);
        }

        if let Some(row) = self.grid.get_mut(row_idx) {
            row.cells[col_idx] = TerminalCell {
                ch,
                width: width as u8,
                style: self.style,
            };
            if width == 2 && col_idx + 1 < self.cols {
                row.cells[col_idx + 1] = TerminalCell::continuation(self.style);
            }
        }

        if col_idx + width >= self.cols {
            self.cursor.col = self.cols.saturating_sub(1);
            self.pending_wrap = true;
        } else {
            self.cursor.col = col_idx + width;
        }
    }

    fn clear_wide_overlap(&mut self, row_idx: usize, col_idx: usize) {
        let Some(row) = self.grid.get_mut(row_idx) else {
            return;
        };
        let Some(cell) = row.cells.get(col_idx).copied() else {
            return;
        };
        if cell.width == 0 && col_idx > 0 && row.cells[col_idx - 1].width == 2 {
            // Overwriting trailing continuation cell -> clear leading wide cell.
            row.cells[col_idx - 1] = TerminalCell::blank(row.cells[col_idx - 1].style);
            row.cells[col_idx] = TerminalCell::blank(cell.style);
        } else if cell.width == 2 && col_idx + 1 < row.cells.len() {
            // Overwriting leading wide cell -> clear trailing continuation cell.
            row.cells[col_idx + 1] = TerminalCell::blank(row.cells[col_idx + 1].style);
        }
    }

    fn line_feed(&mut self) {
        self.cancel_line_rewrite();
        self.pending_wrap = false;
        if self.cursor.row == self.scroll_bottom {
            self.scroll_up(1);
        } else if self.cursor.row + 1 < self.rows {
            self.cursor.row += 1;
        }
    }

    fn reverse_index(&mut self) {
        self.cancel_line_rewrite();
        self.pending_wrap = false;
        if self.cursor.row == self.scroll_top {
            self.scroll_down(1);
        } else if self.cursor.row > 0 {
            self.cursor.row -= 1;
        }
    }

    fn scroll_up(&mut self, count: usize) {
        let count = count.max(1);
        let top = self.scroll_top.min(self.rows.saturating_sub(1));
        let bottom = self.scroll_bottom.min(self.rows.saturating_sub(1));
        if top > bottom {
            return;
        }
        let region_len = bottom - top + 1;
        let n = count.min(region_len);
        for _ in 0..n {
            let removed = self.grid.remove(top);
            if top == 0 && bottom + 1 == self.rows && !self.modes.alt_screen {
                self.push_scrollback(removed);
            }
            self.grid
                .insert(bottom, TerminalRow::blank(self.cols, self.style));
        }
    }

    fn scroll_down(&mut self, count: usize) {
        let count = count.max(1);
        let top = self.scroll_top.min(self.rows.saturating_sub(1));
        let bottom = self.scroll_bottom.min(self.rows.saturating_sub(1));
        if top > bottom {
            return;
        }
        let region_len = bottom - top + 1;
        let n = count.min(region_len);
        for _ in 0..n {
            self.grid.remove(bottom);
            self.grid
                .insert(top, TerminalRow::blank(self.cols, self.style));
        }
    }

    fn push_scrollback(&mut self, row: TerminalRow) {
        if self.max_scrollback == 0 {
            return;
        }
        if self.scrollback.len() >= self.max_scrollback {
            self.scrollback.pop_front();
        }
        self.scrollback.push_back(row);
    }

    fn save_cursor(&mut self) {
        self.saved_cursor = Some(SavedCursor {
            cursor: self.cursor,
            style: self.style,
            pending_wrap: self.pending_wrap,
        });
    }

    fn restore_cursor(&mut self) {
        self.cancel_line_rewrite();
        if let Some(saved) = self.saved_cursor.clone() {
            self.cursor = TerminalCursor {
                row: saved.cursor.row.min(self.rows.saturating_sub(1)),
                col: saved.cursor.col.min(self.cols.saturating_sub(1)),
            };
            self.style = saved.style;
            self.pending_wrap = saved.pending_wrap;
        }
    }

    fn enter_alt_screen(&mut self) {
        self.cancel_line_rewrite();
        if self.modes.alt_screen {
            return;
        }
        self.saved_primary = Some(SavedPrimaryScreen {
            rows: self.grid.clone(),
            cursor: self.cursor,
            style: self.style,
            scroll_top: self.scroll_top,
            scroll_bottom: self.scroll_bottom,
            pending_wrap: self.pending_wrap,
        });
        for row in &mut self.grid {
            row.clear(CellStyle::default());
        }
        self.cursor = TerminalCursor::default();
        self.scroll_top = 0;
        self.scroll_bottom = self.rows.saturating_sub(1);
        self.pending_wrap = false;
        self.modes.alt_screen = true;
    }

    fn leave_alt_screen(&mut self) {
        if !self.modes.alt_screen {
            return;
        }
        self.modes.alt_screen = false;
        if let Some(saved) = self.saved_primary.take() {
            let target = self.size();
            self.grid = saved.rows;
            self.cols = self.grid[0].cells.len();
            self.rows = self.grid.len();
            self.cursor = saved.cursor;
            self.style = saved.style;
            self.scroll_top = saved.scroll_top;
            self.scroll_bottom = saved.scroll_bottom;
            self.pending_wrap = saved.pending_wrap;
            self.resize(target);
        }
    }

    fn reset(&mut self) {
        self.cancel_line_rewrite();
        self.leave_alt_screen();
        for row in &mut self.grid {
            row.clear(CellStyle::default());
        }
        self.cursor = TerminalCursor::default();
        self.style = CellStyle::default();
        self.modes = TerminalModes::default();
        self.scroll_top = 0;
        self.scroll_bottom = self.rows.saturating_sub(1);
        self.pending_wrap = false;
        self.saved_cursor = None;
        self.last_graphic_char = None;
    }

    fn soft_reset(&mut self) {
        self.cancel_line_rewrite();
        let alt_screen = self.modes.alt_screen;
        self.modes = TerminalModes {
            alt_screen,
            ..TerminalModes::default()
        };
        self.style = CellStyle::default();
        self.scroll_top = 0;
        self.scroll_bottom = self.rows.saturating_sub(1);
        self.pending_wrap = false;
        self.saved_cursor = None;
        self.last_graphic_char = None;
    }

    fn dispatch_csi(&mut self, raw_params: &[u8], intermediates: &[u8], final_byte: u8) {
        let s = String::from_utf8_lossy(raw_params);
        let (private_prefix, body) = if let Some(rest) = s.strip_prefix('?') {
            (Some('?'), rest)
        } else if let Some(rest) = s.strip_prefix('>') {
            (Some('>'), rest)
        } else if let Some(rest) = s.strip_prefix('<') {
            (Some('<'), rest)
        } else if let Some(rest) = s.strip_prefix('=') {
            (Some('='), rest)
        } else {
            (None, s.as_ref())
        };

        // Malformed parameter bytes containing non-digit/delimiter chars after prefix are ignored.
        if body
            .bytes()
            .any(|b| !b.is_ascii_digit() && b != b';' && b != b':')
        {
            return;
        }

        let parse_params = |text: &str| -> Vec<usize> {
            if text.is_empty() {
                return Vec::new();
            }
            text.split(';')
                .map(|part| part.parse::<usize>().unwrap_or(0))
                .collect()
        };

        if !intermediates.is_empty() {
            if private_prefix.is_none() {
                match (intermediates, final_byte) {
                    (b"!", b'p') if body.is_empty() => {
                        // DECSTR: Soft Terminal Reset (`CSI ! p`)
                        self.soft_reset();
                    }
                    (b" ", b'q') => {
                        // DECSCUSR: Set Cursor Style (`CSI Ps SP q`)
                        let params = parse_params(body);
                        let ps = params.first().copied().unwrap_or(0);
                        match ps {
                            0 => {
                                self.modes.cursor_shape = TerminalCursorShape::Bar;
                                self.modes.cursor_shape_explicit = false;
                                self.modes.cursor_blink = true;
                            }
                            1 => {
                                self.modes.cursor_shape = TerminalCursorShape::Block;
                                self.modes.cursor_shape_explicit = true;
                                self.modes.cursor_blink = true;
                            }
                            2 => {
                                self.modes.cursor_shape = TerminalCursorShape::Block;
                                self.modes.cursor_shape_explicit = true;
                                self.modes.cursor_blink = false;
                            }
                            3 => {
                                self.modes.cursor_shape = TerminalCursorShape::Underline;
                                self.modes.cursor_shape_explicit = true;
                                self.modes.cursor_blink = true;
                            }
                            4 => {
                                self.modes.cursor_shape = TerminalCursorShape::Underline;
                                self.modes.cursor_shape_explicit = true;
                                self.modes.cursor_blink = false;
                            }
                            5 => {
                                self.modes.cursor_shape = TerminalCursorShape::Bar;
                                self.modes.cursor_shape_explicit = true;
                                self.modes.cursor_blink = true;
                            }
                            6 => {
                                self.modes.cursor_shape = TerminalCursorShape::Bar;
                                self.modes.cursor_shape_explicit = true;
                                self.modes.cursor_blink = false;
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                }
            }
            return;
        }

        if private_prefix == Some('?') {
            let params = parse_params(body);
            match final_byte {
                b'h' => {
                    for p in params {
                        match p {
                            1 => self.modes.app_cursor_keys = true,
                            7 => self.modes.auto_wrap = true,
                            12 => self.modes.cursor_blink = true,
                            25 => self.modes.cursor_visible = true,
                            47 | 1047 | 1049 => self.enter_alt_screen(),
                            2004 => self.modes.bracketed_paste = true,
                            _ => {}
                        }
                    }
                }
                b'l' => {
                    for p in params {
                        match p {
                            1 => self.modes.app_cursor_keys = false,
                            7 => self.modes.auto_wrap = false,
                            12 => self.modes.cursor_blink = false,
                            25 => self.modes.cursor_visible = false,
                            47 | 1047 | 1049 => self.leave_alt_screen(),
                            2004 => self.modes.bracketed_paste = false,
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
            return;
        }

        if private_prefix.is_some() {
            return;
        }

        if final_byte == b'm' {
            self.apply_sgr(body);
            return;
        }

        let params = parse_params(body);
        let p0 = params.first().copied().unwrap_or(0);
        let p1 = params.get(1).copied().unwrap_or(0);
        let n = p0.max(1);

        // Cursor movement and explicit grid edits end a sequential CR rewrite.
        // SGR and private modes (e.g. cursor visibility) were handled above.
        self.cancel_line_rewrite();
        match final_byte {
            b'A' => {
                // CUU: Cursor Up
                self.pending_wrap = false;
                self.cursor.row = self.cursor.row.saturating_sub(n);
            }
            b'B' => {
                // CUD: Cursor Down
                self.pending_wrap = false;
                self.cursor.row = (self.cursor.row + n).min(self.rows.saturating_sub(1));
            }
            b'C' => {
                // CUF: Cursor Forward
                self.pending_wrap = false;
                self.cursor.col = (self.cursor.col + n).min(self.cols.saturating_sub(1));
            }
            b'D' => {
                // CUB: Cursor Backward
                self.pending_wrap = false;
                self.cursor.col = self.cursor.col.saturating_sub(n);
            }
            b'E' => {
                // CNL: Cursor Next Line
                self.pending_wrap = false;
                self.cursor.row = (self.cursor.row + n).min(self.rows.saturating_sub(1));
                self.cursor.col = 0;
            }
            b'F' => {
                // CPL: Cursor Preceding Line
                self.pending_wrap = false;
                self.cursor.row = self.cursor.row.saturating_sub(n);
                self.cursor.col = 0;
            }
            b'G' | b'`' => {
                // CHA: Cursor Horizontal Absolute (1-based)
                self.pending_wrap = false;
                self.cursor.col = p0.saturating_sub(1).min(self.cols.saturating_sub(1));
            }
            b'd' => {
                // VPA: Vertical Line Position Absolute (1-based)
                self.pending_wrap = false;
                self.cursor.row = p0.saturating_sub(1).min(self.rows.saturating_sub(1));
            }
            b'H' | b'f' => {
                // CUP / HVP: Cursor Position (1-based row;col)
                self.pending_wrap = false;
                let r = p0.saturating_sub(1).min(self.rows.saturating_sub(1));
                let c = p1.saturating_sub(1).min(self.cols.saturating_sub(1));
                self.cursor.row = r;
                self.cursor.col = c;
            }
            b'J' => {
                // ED: Erase in Display
                self.pending_wrap = false;
                let style = self.style;
                match p0 {
                    0 => {
                        let r = self.cursor.row;
                        let c = self.cursor.col;
                        if let Some(row) = self.grid.get_mut(r) {
                            for cell in &mut row.cells[c.min(self.cols)..] {
                                *cell = TerminalCell::blank(style);
                            }
                            row.wrapped = false;
                        }
                        for row in &mut self.grid[(r + 1).min(self.rows)..] {
                            row.clear(style);
                        }
                    }
                    1 => {
                        let r = self.cursor.row;
                        let c = (self.cursor.col + 1).min(self.cols);
                        for row in &mut self.grid[..r.min(self.rows)] {
                            row.clear(style);
                        }
                        if let Some(row) = self.grid.get_mut(r) {
                            for cell in &mut row.cells[..c] {
                                *cell = TerminalCell::blank(style);
                            }
                        }
                    }
                    2 => {
                        for row in &mut self.grid {
                            row.clear(style);
                        }
                    }
                    3 => self.scrollback.clear(),
                    _ => {}
                }
            }
            b'K' => {
                // EL: Erase in Line
                self.pending_wrap = false;
                let style = self.style;
                if let Some(row) = self.grid.get_mut(self.cursor.row) {
                    match p0 {
                        0 => {
                            let c = self.cursor.col.min(self.cols);
                            for cell in &mut row.cells[c..] {
                                *cell = TerminalCell::blank(style);
                            }
                            row.wrapped = false;
                        }
                        1 => {
                            let c = (self.cursor.col + 1).min(self.cols);
                            for cell in &mut row.cells[..c] {
                                *cell = TerminalCell::blank(style);
                            }
                        }
                        2 => {
                            row.clear(style);
                        }
                        _ => {}
                    }
                }
            }
            b'X' => {
                // ECH: Erase Characters
                self.pending_wrap = false;
                let style = self.style;
                if let Some(row) = self.grid.get_mut(self.cursor.row) {
                    let start = self.cursor.col.min(self.cols);
                    let end = (start + n).min(self.cols);
                    for cell in &mut row.cells[start..end] {
                        *cell = TerminalCell::blank(style);
                    }
                }
            }
            b'@' => {
                // ICH: Insert Blank Characters
                self.pending_wrap = false;
                let style = self.style;
                if let Some(row) = self.grid.get_mut(self.cursor.row) {
                    let col = self.cursor.col.min(self.cols);
                    let count = n.min(self.cols.saturating_sub(col));
                    for _ in 0..count {
                        row.cells.insert(col, TerminalCell::blank(style));
                        row.cells.pop();
                    }
                }
            }
            b'P' => {
                // DCH: Delete Characters
                self.pending_wrap = false;
                let style = self.style;
                if let Some(row) = self.grid.get_mut(self.cursor.row) {
                    let col = self.cursor.col.min(self.cols);
                    let count = n.min(self.cols.saturating_sub(col));
                    for _ in 0..count {
                        row.cells.remove(col);
                        row.cells.push(TerminalCell::blank(style));
                    }
                }
            }
            b'L' => {
                // IL: Insert Lines within scroll region
                self.pending_wrap = false;
                if self.cursor.row >= self.scroll_top && self.cursor.row <= self.scroll_bottom {
                    let count = n.min(self.scroll_bottom - self.cursor.row + 1);
                    for _ in 0..count {
                        self.grid.remove(self.scroll_bottom);
                        self.grid
                            .insert(self.cursor.row, TerminalRow::blank(self.cols, self.style));
                    }
                }
            }
            b'M' => {
                // DL: Delete Lines within scroll region
                self.pending_wrap = false;
                if self.cursor.row >= self.scroll_top && self.cursor.row <= self.scroll_bottom {
                    let count = n.min(self.scroll_bottom - self.cursor.row + 1);
                    for _ in 0..count {
                        self.grid.remove(self.cursor.row);
                        self.grid.insert(
                            self.scroll_bottom,
                            TerminalRow::blank(self.cols, self.style),
                        );
                    }
                }
            }
            b'S' => self.scroll_up(n),
            b'T' => self.scroll_down(n),
            b'r' => {
                // DECSTBM: Set Top and Bottom Margins (1-based)
                let top = if p0 == 0 { 0 } else { p0.saturating_sub(1) };
                let bottom = if p1 == 0 {
                    self.rows.saturating_sub(1)
                } else {
                    p1.saturating_sub(1).min(self.rows.saturating_sub(1))
                };
                if top < bottom {
                    self.scroll_top = top;
                    self.scroll_bottom = bottom;
                } else {
                    self.scroll_top = 0;
                    self.scroll_bottom = self.rows.saturating_sub(1);
                }
                self.cursor = TerminalCursor::default();
                self.pending_wrap = false;
            }
            b's' => self.save_cursor(),
            b'u' => self.restore_cursor(),
            b'I' => {
                // CHT: Cursor Forward Tabulation (`n` 8-column tab stops)
                self.pending_wrap = false;
                let next = (self.cursor.col / 8).saturating_add(n).saturating_mul(8);
                self.cursor.col = next.min(self.cols.saturating_sub(1));
            }
            b'Z' => {
                // CBT: Cursor Backward Tabulation (`n` 8-column tab stops)
                self.pending_wrap = false;
                if self.cursor.col > 0 {
                    let stop_idx = ((self.cursor.col - 1) / 8).saturating_sub(n - 1);
                    self.cursor.col = stop_idx * 8;
                }
            }
            b'b' => {
                // REP: Repeat last printed graphic character `n` times (clamped)
                if let Some(ch) = self.last_graphic_char {
                    let max_repeat = self.cols.saturating_mul(self.rows).max(1024);
                    let count = n.min(max_repeat);
                    for _ in 0..count {
                        self.put_char(ch);
                    }
                }
            }
            b'n' => {
                // DSR: Device Status Report
                if p0 == 6 {
                    let reply = format!("\x1b[{};{}R", self.cursor.row + 1, self.cursor.col + 1);
                    self.pending_replies.push(reply.into_bytes());
                } else if p0 == 5 {
                    self.pending_replies.push(b"\x1b[0n".to_vec());
                }
            }
            _ => {}
        }
    }

    fn apply_sgr(&mut self, body: &str) {
        if body.is_empty() {
            self.style = CellStyle::default();
            return;
        }
        // Normalize colon-delimited subparameters (e.g. `38:2::r:g:b` or `38:5:n`) alongside `;`.
        let nums: Vec<u16> = body
            .split([';', ':'])
            .map(|part| part.parse::<u16>().unwrap_or(0))
            .collect();
        let mut i = 0;
        while i < nums.len() {
            match nums[i] {
                0 => self.style = CellStyle::default(),
                1 => self.style.flags.insert(CellFlags::BOLD),
                2 => self.style.flags.insert(CellFlags::DIM),
                3 => self.style.flags.insert(CellFlags::ITALIC),
                4 => self.style.flags.insert(CellFlags::UNDERLINE),
                7 => self.style.flags.insert(CellFlags::INVERSE),
                8 => self.style.flags.insert(CellFlags::HIDDEN),
                9 => self.style.flags.insert(CellFlags::STRIKETHROUGH),
                22 => {
                    self.style.flags.remove(CellFlags::BOLD);
                    self.style.flags.remove(CellFlags::DIM);
                }
                23 => self.style.flags.remove(CellFlags::ITALIC),
                24 => self.style.flags.remove(CellFlags::UNDERLINE),
                27 => self.style.flags.remove(CellFlags::INVERSE),
                28 => self.style.flags.remove(CellFlags::HIDDEN),
                29 => self.style.flags.remove(CellFlags::STRIKETHROUGH),
                30..=37 => self.style.fg = TerminalColor::Indexed((nums[i] - 30) as u8),
                39 => self.style.fg = TerminalColor::Default,
                40..=47 => self.style.bg = TerminalColor::Indexed((nums[i] - 40) as u8),
                49 => self.style.bg = TerminalColor::Default,
                90..=97 => self.style.fg = TerminalColor::Indexed((nums[i] - 90 + 8) as u8),
                100..=107 => self.style.bg = TerminalColor::Indexed((nums[i] - 100 + 8) as u8),
                38 | 48 => {
                    let is_fg = nums[i] == 38;
                    if let Some(&mode) = nums.get(i + 1) {
                        if mode == 5
                            && let Some(&idx) = nums.get(i + 2)
                        {
                            let color = TerminalColor::Indexed(idx.min(255) as u8);
                            if is_fg {
                                self.style.fg = color;
                            } else {
                                self.style.bg = color;
                            }
                            i += 2;
                        } else if mode == 2 && i + 4 < nums.len() {
                            let color = TerminalColor::Rgb(
                                nums[i + 2].min(255) as u8,
                                nums[i + 3].min(255) as u8,
                                nums[i + 4].min(255) as u8,
                            );
                            if is_fg {
                                self.style.fg = color;
                            } else {
                                self.style.bg = color;
                            }
                            i += 4;
                        }
                    }
                }
                _ => {}
            }
            i += 1;
        }
    }

    fn dispatch_osc(&mut self, data: &[u8]) {
        let text = String::from_utf8_lossy(data);
        let Some((code, payload)) = text.split_once(';') else {
            return;
        };
        match code {
            "0" | "2" => {
                let trimmed = payload.trim();
                if !trimmed.is_empty() {
                    self.title = Some(trimmed.to_string());
                }
            }
            "7" => {
                if let Some(cwd) = parse_osc7_cwd(payload) {
                    self.cwd = Some(cwd);
                }
            }
            "9" => {
                if let Some(raw_cwd) = payload.strip_prefix("9;")
                    && let Some(cwd) = parse_osc9_cwd(raw_cwd)
                {
                    self.cwd = Some(cwd);
                }
            }
            _ => {}
        }
    }
}

fn row_content_end_col(row: &TerminalRow) -> usize {
    let mut end = row.cells.len();
    while end > 0 {
        let cell = row.cells[end - 1];
        if cell.width == 1 && cell.ch == ' ' {
            end -= 1;
        } else {
            break;
        }
    }
    end
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WordCharClass {
    AsciiToken,
    NonAsciiWord,
    Whitespace,
    Punctuation,
}

fn classify_word_char(ch: char) -> WordCharClass {
    if ch.is_whitespace() {
        WordCharClass::Whitespace
    } else if ch.is_ascii() {
        if ch.is_ascii_alphanumeric()
            || matches!(
                ch,
                '_' | '-' | '.' | '/' | '\\' | ':' | '~' | '@' | '+' | '%' | '#' | '?' | '=' | '&'
            )
        {
            WordCharClass::AsciiToken
        } else {
            WordCharClass::Punctuation
        }
    } else if ch.is_alphanumeric() {
        WordCharClass::NonAsciiWord
    } else {
        WordCharClass::Punctuation
    }
}

fn has_windows_drive(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() >= 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes.len() == 2 || bytes[2] == b'/' || bytes[2] == b'\\')
}

fn percent_decode_osc_path(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            )
        {
            out.push(((hi << 4) | lo) as u8);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn normalize_osc_cwd_path(decoded: &str) -> Option<String> {
    let trimmed = decoded.trim();
    if trimmed.is_empty() {
        return None;
    }
    let candidate = trimmed
        .strip_prefix('/')
        .filter(|rest| has_windows_drive(rest))
        .unwrap_or(trimmed);
    if has_windows_drive(candidate) {
        Some(candidate.replace('/', "\\"))
    } else {
        Some(candidate.to_string())
    }
}

fn parse_osc7_cwd(payload: &str) -> Option<String> {
    let trimmed = payload.trim();
    if trimmed.len() < 7 || !trimmed[..7].eq_ignore_ascii_case("file://") {
        return None;
    }
    let rest = &trimmed[7..];
    let raw_path = if rest.starts_with('/') || has_windows_drive(rest) {
        std::borrow::Cow::Borrowed(rest)
    } else {
        let (_, after_host) = rest.split_once('/')?;
        std::borrow::Cow::Owned(format!("/{after_host}"))
    };
    let decoded = percent_decode_osc_path(&raw_path);
    normalize_osc_cwd_path(&decoded)
}

fn parse_osc9_cwd(raw_cwd: &str) -> Option<String> {
    let trimmed = raw_cwd.trim();
    let unquoted = trimmed
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .or_else(|| {
            trimmed
                .strip_prefix('\'')
                .and_then(|s| s.strip_suffix('\''))
        })
        .unwrap_or(trimmed);
    normalize_osc_cwd_path(unquoted)
}

#[derive(Debug, Clone, Copy)]
struct RowChar {
    ch: char,
    byte_offset: usize,
    start_col: usize,
    end_col: usize,
}

fn extract_row_chars(row: &TerminalRow, content_end: usize) -> (String, Vec<RowChar>) {
    let mut text = String::with_capacity(content_end);
    let mut chars = Vec::with_capacity(content_end);
    let mut col = 0;
    while col < content_end {
        let cell = row.cells[col];
        if cell.width == 0 || cell.ch == '\0' {
            col += 1;
            continue;
        }
        let mut end_col = col + 1;
        while end_col < row.cells.len() && row.cells[end_col].width == 0 {
            end_col += 1;
        }
        let byte_offset = text.len();
        text.push(cell.ch);
        chars.push(RowChar {
            ch: cell.ch,
            byte_offset,
            start_col: col,
            end_col,
        });
        col = end_col;
    }
    (text, chars)
}

fn slice_for_char_range<'a>(text: &'a str, chars: &[RowChar], start: usize, end: usize) -> &'a str {
    let b0 = chars[start].byte_offset;
    let last = chars[end - 1];
    let b1 = last.byte_offset + last.ch.len_utf8();
    &text[b0..b1]
}

fn detect_url_in_chars(
    row_text: &str,
    chars: &[RowChar],
    ws_start: usize,
    ws_end: usize,
    pt: TerminalPoint,
) -> Option<TerminalDetectedLink> {
    let mut idx = ws_start;
    while idx < ws_end {
        let rem = slice_for_char_range(row_text, chars, idx, ws_end);
        let scheme_chars = if rem.starts_with("https://") {
            Some(8usize)
        } else if rem.starts_with("http://") {
            Some(7usize)
        } else {
            None
        };

        let Some(scheme_len) = scheme_chars else {
            idx += 1;
            continue;
        };

        let mut end = idx + scheme_len;
        while end < ws_end && !matches!(chars[end].ch, '\'' | '"' | '<' | '>' | '[' | ']') {
            end += 1;
        }

        // Trim trailing punctuation while preserving balanced parentheses in URLs.
        loop {
            if end <= idx + scheme_len {
                break;
            }
            let last_ch = chars[end - 1].ch;
            if matches!(last_ch, ',' | ';' | '.' | ':' | '!' | '?') {
                end -= 1;
            } else if last_ch == ')' {
                let (open_count, close_count) = paren_counts(&chars[idx..end]);
                if close_count > open_count {
                    end -= 1;
                } else {
                    break;
                }
            } else {
                break;
            }
        }

        if end > idx + scheme_len {
            let start_col = chars[idx].start_col;
            let end_col = chars[end - 1].end_col;
            if pt.col >= start_col && pt.col < end_col {
                let url = slice_for_char_range(row_text, chars, idx, end).to_string();
                return Some(TerminalDetectedLink {
                    selection: TerminalSelection {
                        anchor: TerminalPoint {
                            line: pt.line,
                            col: start_col,
                        },
                        head: TerminalPoint {
                            line: pt.line,
                            col: end_col,
                        },
                    },
                    target: TerminalLinkTarget::Url(url),
                });
            }
        }

        idx = end.max(idx + 1);
    }
    None
}

fn detect_file_in_chars(
    row_text: &str,
    chars: &[RowChar],
    ws_start: usize,
    ws_end: usize,
    pt: TerminalPoint,
) -> Option<TerminalDetectedLink> {
    // Split on quotes/brackets/semicolons and top-level commas (outside `(line,col)` parens).
    let mut seg_start = ws_start;
    let mut paren_depth = 0usize;
    let mut i = ws_start;
    while i <= ws_end {
        let is_split = if i == ws_end {
            true
        } else {
            let ch = chars[i].ch;
            match ch {
                '(' => {
                    paren_depth += 1;
                    false
                }
                ')' => {
                    paren_depth = paren_depth.saturating_sub(1);
                    false
                }
                '\'' | '"' | '<' | '>' | '[' | ']' | ';' => {
                    paren_depth = 0;
                    true
                }
                ',' if paren_depth == 0 => true,
                _ => false,
            }
        };

        if is_split {
            if seg_start < i
                && let Some(detected) = try_file_segment(row_text, chars, seg_start, i, pt)
            {
                return Some(detected);
            }
            seg_start = i + 1;
        }
        i += 1;
    }
    None
}

fn try_file_segment(
    row_text: &str,
    chars: &[RowChar],
    mut start: usize,
    mut end: usize,
    pt: TerminalPoint,
) -> Option<TerminalDetectedLink> {
    while start < end && matches!(chars[start].ch, '(' | ',' | ';') {
        start += 1;
    }

    // If embedded after `key=path` (e.g. `--file=src/main.c:10`), allow stripping `key=` prefix
    // when the prefix before `=` has no path separator.
    if start < end {
        let raw = slice_for_char_range(row_text, chars, start, end);
        if let Some(eq_pos) = raw.find('=')
            && !raw[..eq_pos].contains(['/', '\\'])
        {
            let prefix_chars = raw[..=eq_pos].chars().count();
            if start + prefix_chars < end && pt.col >= chars[start + prefix_chars].start_col {
                start += prefix_chars;
            }
        }
    }

    loop {
        if start >= end {
            return None;
        }
        let last_ch = chars[end - 1].ch;
        if matches!(last_ch, ',' | ';' | '.') || (last_ch == ':' && end - start > 2) {
            end -= 1;
        } else if last_ch == ')' {
            let (open_count, close_count) = paren_counts(&chars[start..end]);
            if close_count > open_count {
                end -= 1;
            } else {
                break;
            }
        } else {
            break;
        }
    }

    if start >= end {
        return None;
    }

    let start_col = chars[start].start_col;
    let end_col = chars[end - 1].end_col;
    if pt.col < start_col || pt.col >= end_col {
        return None;
    }

    let token = slice_for_char_range(row_text, chars, start, end);
    let target = parse_file_link_token(token)?;
    Some(TerminalDetectedLink {
        selection: TerminalSelection {
            anchor: TerminalPoint {
                line: pt.line,
                col: start_col,
            },
            head: TerminalPoint {
                line: pt.line,
                col: end_col,
            },
        },
        target,
    })
}

fn paren_counts(slice: &[RowChar]) -> (usize, usize) {
    let mut open = 0;
    let mut close = 0;
    for item in slice {
        if item.ch == '(' {
            open += 1;
        } else if item.ch == ')' {
            close += 1;
        }
    }
    (open, close)
}

fn parse_file_link_token(token: &str) -> Option<TerminalLinkTarget> {
    if token.is_empty() || token.contains("://") {
        return None;
    }

    let (base, line, col) = split_file_line_col(token);
    if !is_likely_file_path(base) {
        return None;
    }

    Some(TerminalLinkTarget::File {
        path: base.to_string(),
        line,
        col,
    })
}

fn split_file_line_col(token: &str) -> (&str, Option<u32>, Option<u32>) {
    // 1. MSVC / CMake parenthesized suffix: `path(line)` or `path(line,col)`
    if let Some(without_close) = token.strip_suffix(')')
        && let Some(open_idx) = without_close.rfind('(')
    {
        let base = &without_close[..open_idx];
        let inside = &without_close[open_idx + 1..];
        if !base.is_empty() {
            if let Some((l_str, c_str)) = inside.split_once(',') {
                if let (Some(line), Some(col)) =
                    (parse_positive_digits(l_str), parse_positive_digits(c_str))
                {
                    return (base, Some(line), Some(col));
                }
            } else if let Some(line) = parse_positive_digits(inside) {
                return (base, Some(line), None);
            }
        }
    }

    // 2. GCC / Clang / Rust colon suffix: `path:line:col` or `path:line`
    if let Some((before_last, last_num)) = split_trailing_colon_u32(token) {
        if let Some((before_prev, prev_num)) = split_trailing_colon_u32(before_last) {
            return (before_prev, Some(prev_num), Some(last_num));
        }
        return (before_last, Some(last_num), None);
    }

    (token, None, None)
}

fn parse_positive_digits(s: &str) -> Option<u32> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<u32>().ok()
}

fn split_trailing_colon_u32(s: &str) -> Option<(&str, u32)> {
    let colon_idx = s.rfind(':')?;
    // Do not split a Windows drive prefix `E:...`
    if colon_idx == 0 || (colon_idx == 1 && s.as_bytes()[0].is_ascii_alphabetic()) {
        return None;
    }
    let num = parse_positive_digits(&s[colon_idx + 1..])?;
    Some((&s[..colon_idx], num))
}

fn is_likely_file_path(path: &str) -> bool {
    if path.is_empty()
        || path
            .chars()
            .any(|c| matches!(c, '*' | '?' | '"' | '<' | '>' | '|'))
    {
        return false;
    }

    // Any remaining colon must strictly be a Windows drive letter `X:\` or `X:/`.
    if let Some(colon_idx) = path.find(':')
        && !(colon_idx == 1
            && has_windows_drive(path)
            && path.len() > 2
            && !path[2..].contains(':'))
    {
        return false;
    }

    if !path.chars().any(|c| c.is_alphanumeric() || c == '_') {
        return false;
    }

    let starts_like_path = path.starts_with("./")
        || path.starts_with("../")
        || path.starts_with(".\\")
        || path.starts_with("..\\")
        || (has_windows_drive(path) && path.len() > 2);

    let has_separator = path.contains('/') || path.contains('\\');

    let file_name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    if file_name.is_empty() || file_name == "." || file_name == ".." {
        return false;
    }

    let has_alpha_ext = if let Some((stem, ext)) = file_name.rsplit_once('.') {
        !stem.is_empty()
            && !ext.is_empty()
            && ext.len() <= 16
            && ext.as_bytes()[0].is_ascii_alphabetic()
            && ext.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    } else {
        false
    };

    starts_like_path || has_separator || has_alpha_ext
}

/// Logical key pressed while the terminal has focus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalKey<'a> {
    Text(&'a str),
    Char(char),
    Enter,
    Tab,
    Backspace,
    Escape,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    Insert,
    Delete,
    F(u8),
}

/// Modifier keys held during a terminal keypress.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TerminalKeyMods {
    pub shift: bool,
    pub alt: bool,
    pub ctrl: bool,
}

impl TerminalKeyMods {
    fn xterm_param(self) -> u8 {
        1 + u8::from(self.shift) + 2 * u8::from(self.alt) + 4 * u8::from(self.ctrl)
    }

    fn any(self) -> bool {
        self.shift || self.alt || self.ctrl
    }
}

/// Encodes a terminal keypress into xterm/VT input bytes (aligned with Winc `winc-pty/src/host/input.rs`).
pub fn encode_terminal_key(
    key: TerminalKey<'_>,
    mods: TerminalKeyMods,
    modes: TerminalModes,
) -> Vec<u8> {
    let mut out = Vec::new();
    let app_cursor = modes.app_cursor_keys;

    let push_cursor = |last: u8, out: &mut Vec<u8>| {
        if mods.any() {
            out.extend_from_slice(format!("\x1b[1;{}", mods.xterm_param()).as_bytes());
            out.push(last);
        } else if app_cursor {
            out.extend_from_slice(&[0x1b, b'O', last]);
        } else {
            out.extend_from_slice(&[0x1b, b'[', last]);
        }
    };

    let push_tilde = |code: u8, out: &mut Vec<u8>| {
        if mods.any() {
            out.extend_from_slice(format!("\x1b[{code};{}~", mods.xterm_param()).as_bytes());
        } else {
            out.extend_from_slice(format!("\x1b[{code}~").as_bytes());
        }
    };

    match key {
        TerminalKey::Text(text) => {
            if mods.alt {
                out.push(0x1b);
            }
            out.extend_from_slice(text.as_bytes());
        }
        TerminalKey::Char(ch) => {
            if mods.ctrl {
                let ctrl_byte = match ch {
                    'a'..='z' => Some(ch as u8 - b'a' + 1),
                    'A'..='Z' => Some(ch as u8 - b'A' + 1),
                    '@' | ' ' | '2' => Some(0x00),
                    '[' | '3' => Some(0x1b),
                    '\\' | '4' => Some(0x1c),
                    ']' | '5' => Some(0x1d),
                    '^' | '6' => Some(0x1e),
                    '_' | '-' | '/' | '7' => Some(0x1f),
                    '?' | '8' => Some(0x7f),
                    _ => None,
                };
                if let Some(byte) = ctrl_byte {
                    if mods.alt {
                        out.push(0x1b);
                    }
                    out.push(byte);
                }
            } else {
                if mods.alt {
                    out.push(0x1b);
                }
                let mut buf = [0u8; 4];
                out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
            }
        }
        TerminalKey::Enter => {
            if mods.alt {
                out.push(0x1b);
            }
            out.push(b'\r');
        }
        TerminalKey::Tab if mods.shift => out.extend_from_slice(b"\x1b[Z"),
        TerminalKey::Tab => {
            if mods.alt {
                out.push(0x1b);
            }
            out.push(b'\t');
        }
        TerminalKey::Backspace => {
            if mods.alt {
                out.push(0x1b);
            }
            out.push(if mods.ctrl { 0x08 } else { 0x7f });
        }
        TerminalKey::Escape => {
            if mods.alt {
                out.push(0x1b);
            }
            out.push(0x1b);
        }
        TerminalKey::Up => push_cursor(b'A', &mut out),
        TerminalKey::Down => push_cursor(b'B', &mut out),
        TerminalKey::Right => push_cursor(b'C', &mut out),
        TerminalKey::Left => push_cursor(b'D', &mut out),
        TerminalKey::Home => push_cursor(b'H', &mut out),
        TerminalKey::End => push_cursor(b'F', &mut out),
        TerminalKey::Insert => push_tilde(2, &mut out),
        TerminalKey::Delete => push_tilde(3, &mut out),
        TerminalKey::PageUp => push_tilde(5, &mut out),
        TerminalKey::PageDown => push_tilde(6, &mut out),
        TerminalKey::F(n @ 1..=4) => {
            let last = b'P' + (n - 1);
            if mods.any() {
                out.extend_from_slice(format!("\x1b[1;{}", mods.xterm_param()).as_bytes());
                out.push(last);
            } else {
                out.extend_from_slice(&[0x1b, b'O', last]);
            }
        }
        TerminalKey::F(n @ 5..=12) => {
            const CODES: [u8; 8] = [15, 17, 18, 19, 20, 21, 23, 24];
            push_tilde(CODES[usize::from(n - 5)], &mut out);
        }
        TerminalKey::F(_) => {}
    }
    out
}

/// Encodes pasted text for PTY input (normalizing `\r\n` / `\n` to `\r`, honoring bracketed paste).
pub fn encode_terminal_paste(text: &str, modes: TerminalModes) -> Vec<u8> {
    let normalized = text.replace("\r\n", "\r").replace('\n', "\r");
    let mut out = Vec::with_capacity(normalized.len() + 12);
    if modes.bracketed_paste {
        out.extend_from_slice(b"\x1b[200~");
        // Strip embedded bracketed-paste end sequences to prevent injection.
        out.extend_from_slice(normalized.replace("\x1b[201~", "").as_bytes());
        out.extend_from_slice(b"\x1b[201~");
    } else {
        out.extend_from_slice(normalized.as_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_words_preserves_windows_backslashes_and_quoted_spaces() {
        let cmd = r#""C:\Program Files\Git\bin\bash.exe" --login -i"#;
        assert_eq!(
            command_words(cmd),
            vec![
                r"C:\Program Files\Git\bin\bash.exe".to_string(),
                "--login".to_string(),
                "-i".to_string(),
            ]
        );
        assert_eq!(
            quote_shell_word(r"C:\Program Files\Git\bin\bash.exe"),
            r#""C:\Program Files\Git\bin\bash.exe""#
        );
        assert_eq!(quote_shell_word("powershell.exe"), "powershell.exe");
    }

    #[test]
    fn windows_shells_prioritize_powershell_and_respect_user_override() {
        let detected = build_windows_shells(
            false,
            true,
            true,
            Some(r"C:\Program Files\Git\bin\bash.exe"),
            vec![],
            &["Ubuntu".to_string()],
        );
        assert_eq!(detected.len(), 4);
        assert_eq!(detected[0].command, "powershell.exe");
        assert_eq!(detected[1].command, "cmd.exe");
        assert_eq!(detected[2].name, "Git Bash");
        assert_eq!(detected[3].name, "Ubuntu (WSL)");

        // Default (None) resolves to PowerShell.
        let def = resolve_default_shell(None, &detected);
        assert_eq!(def.command, "powershell.exe");

        // User choosing Git Bash puts it first without duplication.
        let git_cmd = detected[2].command.as_str();
        let chosen = resolve_default_shell(Some(git_cmd), &detected);
        assert_eq!(chosen.name, "Git Bash");
        let menu = ordered_shell_menu_choices(Some(git_cmd), &detected);
        assert_eq!(menu.len(), 4);
        assert_eq!(menu[0].name, "Git Bash");
    }

    #[test]
    fn resizing_panes_reflows_wide_prompt_and_keeps_cursor_with_input() {
        let mut screen = TerminalScreen::new(TerminalSize::new(76, 6), 50);
        let prompt = r"PS C:\build\project\xy工程> ";
        screen.process_bytes(prompt.as_bytes());
        screen.process_bytes(b"Get-Item pinara-complete.txt");
        let before = screen.dump_plain_text();
        screen.resize(TerminalSize::new(23, 6));
        assert_eq!(screen.search_text("pinara-complete.txt", true).len(), 1);
        assert_eq!(
            screen.extract_selection_text(screen.select_all().unwrap()),
            before
        );
        screen.process_bytes(b"!");
        screen.process_bytes(b"\x1b[?1049h");
        screen.resize(TerminalSize::new(76, 8));
        screen.process_bytes(b"\x1b[?1049l?");
        assert_eq!(screen.dump_plain_text(), format!("{before}!?"));
    }

    #[test]
    fn clearing_saved_lines_keeps_the_visible_prompt_and_cursor() {
        let mut screen = TerminalScreen::new(TerminalSize::new(48, 4), 50);
        screen.process_bytes(b"a\r\nb\r\nc\r\nd\r\nPS C:\\work> ");
        assert!(screen.scrollback_len() > 0);
        screen.process_bytes(b"\x1b[3Jcargo");
        assert_eq!(screen.scrollback_len(), 0);
        assert_eq!(screen.line(3).unwrap().plain_text(), r"PS C:\work> cargo");
        assert_eq!(screen.cursor().col, 17);
        screen.clear_before_cursor();
        screen.process_bytes(b" run");
        assert_eq!(
            screen.dump_plain_text().trim_start(),
            r"PS C:\work> cargo run"
        );
    }

    #[test]
    fn screen_handles_utf8_cjk_sgr_osc_title_and_dsr() {
        let mut screen = TerminalScreen::new(TerminalSize::new(40, 8), 100);
        screen.process_bytes(b"\x1b]0;Windows PowerShell\x07");
        assert_eq!(screen.title(), Some("Windows PowerShell"));

        // Split multi-byte UTF-8 Chinese characters across chunks + SGR colors.
        let msg = "\x1b[1;32m你好\x1b[0m \x1b[38;2;255;128;0mPinara\x1b[0m\r\nline2";
        let bytes = msg.as_bytes();
        screen.process_bytes(&bytes[..9]);
        screen.process_bytes(&bytes[9..]);

        assert_eq!(screen.line(0).unwrap().plain_text(), "你好 Pinara");
        assert_eq!(screen.line(1).unwrap().plain_text(), "line2");
        assert_eq!(screen.line(0).unwrap().cells[0].width, 2);
        assert_eq!(screen.line(0).unwrap().cells[1].width, 0);
        assert_eq!(
            screen.line(0).unwrap().cells[0].style.fg,
            TerminalColor::Indexed(2)
        );
        assert!(
            screen.line(0).unwrap().cells[0]
                .style
                .flags
                .contains(CellFlags::BOLD)
        );
        assert_eq!(
            screen.line(0).unwrap().cells[5].style.fg,
            TerminalColor::Rgb(255, 128, 0)
        );

        // DSR cursor position query responds with 1-based row;col.
        screen.process_bytes(b"\x1b[6n");
        assert_eq!(screen.take_pending_replies(), vec![b"\x1b[2;6R".to_vec()]);
    }

    #[test]
    fn screen_scrollback_alt_screen_and_selection_work() {
        let mut screen = TerminalScreen::new(TerminalSize::new(20, 4), 10);
        for i in 0..7 {
            screen.process_bytes(format!("row-{i}\r\n").as_bytes());
        }
        assert!(screen.scrollback_len() >= 3);
        let sel = TerminalSelection {
            anchor: TerminalPoint { line: 0, col: 0 },
            head: TerminalPoint { line: 1, col: 5 },
        };
        assert_eq!(screen.extract_selection_text(sel), "row-0\nrow-1");

        // Alternate screen hides primary buffer and restores it on leave.
        screen.process_bytes(b"\x1b[?1049hALT");
        assert!(screen.modes().alt_screen);
        assert_eq!(screen.line(0).unwrap().plain_text(), "ALT");
        screen.process_bytes(b"\x1b[?1049l");
        assert!(!screen.modes().alt_screen);
        assert_eq!(screen.line(0).unwrap().plain_text(), "row-0");
    }

    #[test]
    fn keyboard_and_paste_encoding_match_xterm_rules() {
        let normal = TerminalModes::default();
        let app = TerminalModes {
            app_cursor_keys: true,
            bracketed_paste: true,
            ..TerminalModes::default()
        };
        assert_eq!(
            encode_terminal_key(
                TerminalKey::Char('c'),
                TerminalKeyMods {
                    ctrl: true,
                    ..Default::default()
                },
                normal
            ),
            vec![0x03]
        );
        assert_eq!(
            encode_terminal_key(TerminalKey::Up, TerminalKeyMods::default(), normal),
            b"\x1b[A"
        );
        assert_eq!(
            encode_terminal_key(TerminalKey::Up, TerminalKeyMods::default(), app),
            b"\x1bOA"
        );
        assert_eq!(
            encode_terminal_paste("echo 1\r\necho 2", app),
            b"\x1b[200~echo 1\recho 2\x1b[201~"
        );
        assert_eq!(
            encode_terminal_key(TerminalKey::Tab, TerminalKeyMods::default(), normal),
            b"\t"
        );
        assert_eq!(
            encode_terminal_key(
                TerminalKey::Tab,
                TerminalKeyMods {
                    alt: true,
                    ..Default::default()
                },
                normal
            ),
            b"\x1b\t"
        );
        assert_eq!(
            encode_terminal_key(
                TerminalKey::Tab,
                TerminalKeyMods {
                    shift: true,
                    ..Default::default()
                },
                normal
            ),
            b"\x1b[Z"
        );
    }

    #[test]
    fn decscusr_decstr_and_ris_manage_cursor_shape_and_modes() {
        let mut screen = TerminalScreen::new(TerminalSize::new(40, 6), 50);
        assert_eq!(screen.modes().cursor_shape, TerminalCursorShape::Bar);
        assert!(!screen.modes().cursor_shape_explicit);
        assert!(screen.modes().cursor_blink);

        let cases = [
            (
                b"\x1b[1 q".as_slice(),
                TerminalCursorShape::Block,
                true,
                true,
            ),
            (
                b"\x1b[2 q".as_slice(),
                TerminalCursorShape::Block,
                true,
                false,
            ),
            (
                b"\x1b[3 q".as_slice(),
                TerminalCursorShape::Underline,
                true,
                true,
            ),
            (
                b"\x1b[4 q".as_slice(),
                TerminalCursorShape::Underline,
                true,
                false,
            ),
            (b"\x1b[5 q".as_slice(), TerminalCursorShape::Bar, true, true),
            (
                b"\x1b[6 q".as_slice(),
                TerminalCursorShape::Bar,
                true,
                false,
            ),
            (
                b"\x1b[0 q".as_slice(),
                TerminalCursorShape::Bar,
                false,
                true,
            ),
        ];
        for (seq, shape, explicit, blink) in cases {
            screen.process_bytes(seq);
            assert_eq!(screen.modes().cursor_shape, shape);
            assert_eq!(screen.modes().cursor_shape_explicit, explicit);
            assert_eq!(screen.modes().cursor_blink, blink);
        }

        // Plain `CSI 2 q` (DECLL, no space intermediate) must NOT collide with DECSCUSR.
        screen.process_bytes(b"\x1b[2q");
        assert_eq!(screen.modes().cursor_shape, TerminalCursorShape::Bar);
        assert!(!screen.modes().cursor_shape_explicit);

        // Set non-default modes & text, verify plain `CSI p` does not soft-reset, then verify `CSI ! p` (DECSTR).
        screen.process_bytes(b"keep-me\x1b[?1h\x1b[?25l\x1b[?2004h\x1b[2 q");
        assert!(screen.modes().app_cursor_keys);
        assert!(!screen.modes().cursor_visible);
        assert!(screen.modes().bracketed_paste);
        assert_eq!(screen.modes().cursor_shape, TerminalCursorShape::Block);

        screen.process_bytes(b"\x1b[p");
        assert!(screen.modes().app_cursor_keys);
        assert_eq!(screen.modes().cursor_shape, TerminalCursorShape::Block);

        screen.process_bytes(b"\x1b[!p");
        assert_eq!(screen.modes(), TerminalModes::default());
        assert_eq!(screen.line(0).unwrap().plain_text(), "keep-me");

        // RIS (`ESC c`) resets modes AND clears grid text.
        screen.process_bytes(b"\x1b[4 q\x1bc");
        assert_eq!(screen.modes(), TerminalModes::default());
        assert_eq!(screen.dump_plain_text(), "");
    }

    #[test]
    fn parser_consumes_dcs_apc_pm_sos_and_recovers_from_unterminated_osc_escape() {
        let mut screen = TerminalScreen::new(TerminalSize::new(40, 6), 50);
        screen.process_bytes(b"A\x1bP1$r0 q\x1b\\B");
        screen.process_bytes(b"\x1b_Gi=31,s=1,v=1;AAAA\x07C");
        screen.process_bytes(b"\x1b^private-msg\x1b\\D");
        screen.process_bytes(b"\x1bXsos-cancelled\x18E");
        screen.process_bytes(b"\x1b_apc-sub\x1aF");
        assert_eq!(screen.line(0).unwrap().plain_text(), "ABCDEF");

        // Unterminated OSC interrupted by `ESC [ 32 m` must dispatch CSI instead of printing `[32m`.
        screen.process_bytes(b"\r\n\x1b]999;unterminated\x1b[32mGreen\x1b[0m");
        assert_eq!(screen.line(1).unwrap().plain_text(), "Green");
        assert_eq!(
            screen.line(1).unwrap().cells[0].style.fg,
            TerminalColor::Indexed(2)
        );

        // Malformed CSI with parameter byte after intermediate byte is discarded cleanly.
        screen.process_bytes(b"\x1b[ 2q!");
        assert_eq!(screen.line(1).unwrap().plain_text(), "Green!");
    }

    #[test]
    fn osc7_and_osc9_9_parse_and_normalize_cwd() {
        let mut screen = TerminalScreen::new(TerminalSize::new(40, 6), 50);
        assert_eq!(screen.cwd(), None);

        screen.process_bytes(b"\x1b]7;file://DESKTOP-PC/E:/code/My%20Project/src\x07");
        assert_eq!(screen.cwd(), Some(r"E:\code\My Project\src"));

        screen.process_bytes("\x1b]7;file:///C:/Users/%E4%B8%AD%E6%96%87\x1b\\".as_bytes());
        assert_eq!(screen.cwd(), Some(r"C:\Users\中文"));

        screen.process_bytes(b"\x1b]7;file://localhost/home/dev/pinara\x07");
        assert_eq!(screen.cwd(), Some("/home/dev/pinara"));

        screen.process_bytes(b"\x1b]9;9;E:\\code\\Pinara\x07");
        assert_eq!(screen.cwd(), Some(r"E:\code\Pinara"));

        screen.process_bytes(b"\x1b]9;9;\"C:\\Program Files\\Pinara\"\x1b\\");
        assert_eq!(screen.cwd(), Some(r"C:\Program Files\Pinara"));
    }

    #[test]
    fn cht_cbt_and_rep_follow_xterm_tab_and_repeat_semantics() {
        let mut screen = TerminalScreen::new(TerminalSize::new(40, 6), 50);
        screen.process_bytes(b"x\x1b[2Iy");
        assert_eq!(screen.cursor().col, 17);
        assert_eq!(screen.line(0).unwrap().cells[0].ch, 'x');
        assert_eq!(screen.line(0).unwrap().cells[16].ch, 'y');

        // From col 17: 1 backward tab -> 16, 2 more backward tabs -> 0.
        screen.process_bytes(b"\x1b[Z");
        assert_eq!(screen.cursor().col, 16);
        screen.process_bytes(b"\x1b[2Z");
        assert_eq!(screen.cursor().col, 0);
        screen.process_bytes(b"\x1b[5Z");
        assert_eq!(screen.cursor().col, 0);

        // REP repeats last graphic char (ASCII & wide CJK) and clamps huge counts safely.
        screen.process_bytes(b"\r\nA\x1b[4b-\xe5\xa5\xbd\x1b[2b");
        assert_eq!(screen.line(1).unwrap().plain_text(), "AAAAA-好好好");

        let mut fresh = TerminalScreen::new(TerminalSize::new(20, 4), 10);
        // REP before any graphic character is a no-op.
        fresh.process_bytes(b"\x1b[5bZ\x1b[999999b");
        assert!(fresh.line(0).unwrap().plain_text().starts_with("ZZZZ"));
    }

    #[test]
    fn word_line_and_select_all_handle_cjk_paths_and_wrapped_lines() {
        let mut screen = TerminalScreen::new(TerminalSize::new(20, 6), 50);
        assert_eq!(screen.select_all(), None);

        // Row 0: "你好 src/main.c:42" (cols: 0..2 你, 2..4 好, 4 ' ', 5..18 path)
        screen.process_bytes("你好 src/main.c:42\r\n".as_bytes());
        // Click on continuation cell (col 1) of '你' selects the full CJK word "你好" (0..4).
        let cjk_sel = screen
            .word_selection_at(TerminalPoint { line: 0, col: 1 })
            .unwrap();
        assert_eq!(
            cjk_sel,
            TerminalSelection {
                anchor: TerminalPoint { line: 0, col: 0 },
                head: TerminalPoint { line: 0, col: 4 },
            }
        );
        assert_eq!(screen.extract_selection_text(cjk_sel), "你好");

        // Click inside path token selects full `src/main.c:42`.
        let path_sel = screen
            .word_selection_at(TerminalPoint { line: 0, col: 9 })
            .unwrap();
        assert_eq!(screen.extract_selection_text(path_sel), "src/main.c:42");

        // Blank cell past content returns None.
        assert_eq!(
            screen.word_selection_at(TerminalPoint { line: 0, col: 19 }),
            None
        );

        // Soft-wrapped logical line spanning rows 1..=2 (25 chars on 20-col screen), followed by row 3.
        screen.process_bytes(b"01234567890123456789ABCDE\r\nsingle");
        let wrapped_sel = screen.line_selection_at(2).unwrap();
        assert_eq!(
            wrapped_sel,
            TerminalSelection {
                anchor: TerminalPoint { line: 1, col: 0 },
                head: TerminalPoint { line: 2, col: 20 },
            }
        );
        assert_eq!(
            screen.extract_selection_text(wrapped_sel),
            "01234567890123456789ABCDE"
        );

        let single_sel = screen.line_selection_at(3).unwrap();
        assert_eq!(
            single_sel,
            TerminalSelection {
                anchor: TerminalPoint { line: 3, col: 0 },
                head: TerminalPoint { line: 3, col: 20 },
            }
        );

        let all_sel = screen.select_all().unwrap();
        assert_eq!(
            all_sel,
            TerminalSelection {
                anchor: TerminalPoint { line: 0, col: 0 },
                head: TerminalPoint { line: 3, col: 20 },
            }
        );
    }

    #[test]
    fn search_text_matches_scrollback_case_insensitively_and_maps_cjk_wide_columns() {
        let mut screen = TerminalScreen::new(TerminalSize::new(40, 4), 20);
        screen.process_bytes("构建 Pinara 固件\r\n".as_bytes());
        screen.process_bytes("row1\r\nrow2\r\nrow3\r\nPINARA 终端构建完成".as_bytes());
        assert!(screen.scrollback_len() >= 1);
        assert!(screen.search_text("", false).is_empty());

        // Case-insensitive "pinara" finds both scrollback row 0 and visible row 4.
        let pinara_matches = screen.search_text("pinara", false);
        assert_eq!(pinara_matches.len(), 2);
        // On line 0: "构建 " occupies cols 0..2 ('构'), 2..4 ('建'), 4..5 (' '), so "Pinara" is 5..11.
        assert_eq!(
            pinara_matches[0],
            TerminalSearchMatch {
                start: TerminalPoint { line: 0, col: 5 },
                end: TerminalPoint { line: 0, col: 11 },
            }
        );
        assert_eq!(
            screen
                .line(0)
                .unwrap()
                .slice_text(pinara_matches[0].start.col, pinara_matches[0].end.col),
            "Pinara"
        );
        assert_eq!(screen.search_text("Pinara", true).len(), 1);

        // Wide CJK search includes trailing width==0 continuation cells.
        let cjk_matches = screen.search_text("构建", true);
        assert_eq!(
            cjk_matches,
            vec![
                TerminalSearchMatch {
                    start: TerminalPoint { line: 0, col: 0 },
                    end: TerminalPoint { line: 0, col: 4 },
                },
                TerminalSearchMatch {
                    start: TerminalPoint { line: 4, col: 11 },
                    end: TerminalPoint { line: 4, col: 15 },
                },
            ]
        );
    }

    #[test]
    fn link_at_detects_urls_and_gcc_msvc_windows_file_locations() {
        let mut screen = TerminalScreen::new(TerminalSize::new(100, 8), 20);
        screen.process_bytes(
            b"See (https://en.wikipedia.org/wiki/STM32_(MCU)), or <http://127.0.0.1:8080/health>.\r\n",
        );
        screen.process_bytes(
            b"src/main.c:42:5: error: \"E:\\code\\Pinara\\main.c:12\" and .\\main.c(18,3): '../CMakeLists.txt:7'\r\n",
        );
        screen.process_bytes(b"[12:34:56] v0.13.0 std::io::Error plainword\r\n");

        // Balanced parens inside URL preserved while outer `(` `)` and `,` stripped.
        let wiki = screen.link_at(TerminalPoint { line: 0, col: 12 }).unwrap();
        assert_eq!(
            wiki.target,
            TerminalLinkTarget::Url("https://en.wikipedia.org/wiki/STM32_(MCU)".to_string())
        );
        assert_eq!(
            screen.extract_selection_text(wiki.selection),
            "https://en.wikipedia.org/wiki/STM32_(MCU)"
        );

        let local = screen.link_at(TerminalPoint { line: 0, col: 60 }).unwrap();
        assert_eq!(
            local.target,
            TerminalLinkTarget::Url("http://127.0.0.1:8080/health".to_string())
        );

        // GCC `src/main.c:42:5:`
        let gcc = screen.link_at(TerminalPoint { line: 1, col: 4 }).unwrap();
        assert_eq!(
            gcc.target,
            TerminalLinkTarget::File {
                path: "src/main.c".to_string(),
                line: Some(42),
                col: Some(5),
            }
        );
        assert_eq!(
            screen.extract_selection_text(gcc.selection),
            "src/main.c:42:5"
        );

        // Quoted Windows drive path `"E:\code\Pinara\main.c:12"`
        let win = screen.link_at(TerminalPoint { line: 1, col: 30 }).unwrap();
        assert_eq!(
            win.target,
            TerminalLinkTarget::File {
                path: r"E:\code\Pinara\main.c".to_string(),
                line: Some(12),
                col: None,
            }
        );
        assert_eq!(
            screen.extract_selection_text(win.selection),
            r"E:\code\Pinara\main.c:12"
        );

        // MSVC `.\main.c(18,3):`
        let msvc = screen.link_at(TerminalPoint { line: 1, col: 60 }).unwrap();
        assert_eq!(
            msvc.target,
            TerminalLinkTarget::File {
                path: r".\main.c".to_string(),
                line: Some(18),
                col: Some(3),
            }
        );
        assert_eq!(
            screen.extract_selection_text(msvc.selection),
            r".\main.c(18,3)"
        );

        // Single-quoted relative path `'../CMakeLists.txt:7'`
        let cmake = screen.link_at(TerminalPoint { line: 1, col: 78 }).unwrap();
        assert_eq!(
            cmake.target,
            TerminalLinkTarget::File {
                path: "../CMakeLists.txt".to_string(),
                line: Some(7),
                col: None,
            }
        );
        assert_eq!(
            screen.extract_selection_text(cmake.selection),
            "../CMakeLists.txt:7"
        );

        // Non-file tokens on line 2 must all return None.
        for col in [2, 13, 22, 36] {
            assert_eq!(
                screen.link_at(TerminalPoint { line: 2, col }),
                None,
                "unexpected link at col {col}"
            );
        }
    }
}
