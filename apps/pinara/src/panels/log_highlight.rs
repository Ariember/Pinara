//! Semantic parsing and multi-color syntax highlighting for bottom-panel logs
//! (`后台进程` and `构建输出`).
//!
//! All highlight ranges returned to GPUI's `StyledText::with_highlights` are strictly
//! sorted, non-overlapping, non-empty, and validated to fall on UTF-8 char boundaries.

use std::ops::Range;

use gpui_kit::component::Theme;
use gpui_kit::{FontWeight, HighlightStyle, Hsla, rgb};
pub use pinara_core::build::BuildLogSeverity as LogSeverity;
use pinara_core::build::{BUILD_LOG_ERROR_TERMS, BUILD_LOG_WARNING_TERMS, build_log_term_ranges};

/// High-level source category extracted from a leading `[Tag]` prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogTagCategory {
    Pinara,
    Hardware,
    Workspace,
    File,
    Cmake,
    Toolchain,
    QuickInstall,
    Build,
    Process,
    Lsp,
    Git,
    Encoding,
    Diff,
    Settings,
    Format,
    Warning,
    Error,
    Generic,
}

/// Parsed structure of a single background-process log line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParsedLogLine<'a> {
    pub tag: Option<&'a str>,
    pub body: &'a str,
    pub category: LogTagCategory,
    pub severity: LogSeverity,
}

/// Theme-aware restrained terminal palette for log tags and inline token highlights.
#[derive(Debug, Clone, Copy)]
pub struct LogPalette {
    pub is_dark: bool,
    pub surface_bg: Hsla,
    pub hover_bg: Hsla,
    pub separator: Hsla,
    pub fg: Hsla,
    pub muted: Hsla,
    pub blue: Hsla,
    pub cyan: Hsla,
    pub teal: Hsla,
    pub indigo: Hsla,
    pub purple: Hsla,
    pub magenta: Hsla,
    pub orange: Hsla,
    pub slate: Hsla,
    pub success: Hsla,
    pub warning: Hsla,
    pub danger: Hsla,
    pub command_bg: Hsla,
}

fn pair_rgb(dark: u32, light: u32, is_dark: bool) -> Hsla {
    rgb(if is_dark { dark } else { light }).into()
}

impl LogPalette {
    pub fn from_theme(theme: &Theme) -> Self {
        let is_dark = theme.is_dark();
        // Restrained Catppuccin / Tokyo Night / One Dark inspired terminal palette:
        // distinct multi-color hues with low glare and balanced contrast in dark & light themes.
        let indigo = pair_rgb(0x9AA5E8, 0x4F56AD, is_dark);
        Self {
            is_dark,
            surface_bg: pair_rgb(0x16181D, 0xF8F9FB, is_dark),
            hover_bg: theme.muted.opacity(if is_dark { 0.36 } else { 0.48 }),
            separator: theme
                .muted_foreground
                .opacity(if is_dark { 0.28 } else { 0.26 }),
            fg: theme.foreground,
            muted: theme.muted_foreground,
            blue: pair_rgb(0x7AA2F7, 0x3664B5, is_dark),
            cyan: pair_rgb(0x67C6D8, 0x22748A, is_dark),
            teal: pair_rgb(0x64C7B3, 0x247A6B, is_dark),
            indigo,
            purple: pair_rgb(0xB497E7, 0x7450B0, is_dark),
            magenta: pair_rgb(0xD291BC, 0x9B4B8A, is_dark),
            orange: pair_rgb(0xE09F6B, 0xB3612D, is_dark),
            slate: pair_rgb(0x8B94A3, 0x646D7A, is_dark),
            success: pair_rgb(0x73C991, 0x2B7A4B, is_dark),
            warning: pair_rgb(0xDFB668, 0x9F6B17, is_dark),
            danger: pair_rgb(0xE57878, 0xBE3B43, is_dark),
            command_bg: indigo.opacity(if is_dark { 0.11 } else { 0.06 }),
        }
    }

    pub fn build_tag_color(&self, stage_tag: &str, severity: LogSeverity, is_system: bool) -> Hsla {
        match severity {
            LogSeverity::Error => return self.danger,
            LogSeverity::Warning => return self.warning,
            LogSeverity::Success => return self.success,
            LogSeverity::Normal => {}
        }
        match stage_tag {
            "cfg" => self.cyan,
            "api" => self.indigo,
            "build" => self.teal,
            "elf" => self.purple,
            "done" => self.success,
            "pre" | "save" => {
                if is_system {
                    self.blue
                } else {
                    self.slate
                }
            }
            _ => {
                if is_system {
                    self.blue
                } else {
                    self.slate
                }
            }
        }
    }

    pub fn tag_color(&self, category: LogTagCategory, severity: LogSeverity) -> Hsla {
        match category {
            LogTagCategory::Error => self.danger,
            LogTagCategory::Warning => self.warning,
            LogTagCategory::Hardware => match severity {
                LogSeverity::Warning => self.warning,
                LogSeverity::Error => self.danger,
                LogSeverity::Success => self.success,
                LogSeverity::Normal => self.teal,
            },
            LogTagCategory::Pinara => self.blue,
            LogTagCategory::Workspace => self.cyan,
            LogTagCategory::File => self.indigo,
            LogTagCategory::Cmake => self.blue,
            LogTagCategory::Toolchain => self.purple,
            LogTagCategory::QuickInstall => self.teal,
            LogTagCategory::Build => match severity {
                LogSeverity::Error => self.danger,
                LogSeverity::Warning => self.warning,
                LogSeverity::Success => self.success,
                LogSeverity::Normal => self.blue,
            },
            LogTagCategory::Process => match severity {
                LogSeverity::Error => self.danger,
                LogSeverity::Warning => self.warning,
                _ => self.slate,
            },
            LogTagCategory::Lsp => self.magenta,
            LogTagCategory::Git => self.orange,
            LogTagCategory::Encoding => self.purple,
            LogTagCategory::Diff => self.cyan,
            LogTagCategory::Settings => self.slate,
            LogTagCategory::Format => self.teal,
            LogTagCategory::Generic => self.slate,
        }
    }

    pub fn badge_bg(&self, color: Hsla) -> Hsla {
        color.opacity(if self.is_dark { 0.11 } else { 0.075 })
    }

    pub fn row_tint(&self, severity: LogSeverity) -> Option<Hsla> {
        let alpha = if self.is_dark { 0.055 } else { 0.035 };
        match severity {
            LogSeverity::Error => Some(self.danger.opacity(alpha)),
            LogSeverity::Warning => Some(self.warning.opacity(alpha)),
            LogSeverity::Normal | LogSeverity::Success => None,
        }
    }
}

/// Parses a background log line into its optional `[Tag]`, message body, category, and severity.
pub fn parse_background_log_line(raw: &str) -> ParsedLogLine<'_> {
    let (tag, body) = split_leading_tag(raw);
    let (category, tag_severity) = match tag {
        Some(t) => classify_tag(t),
        None => (LogTagCategory::Generic, LogSeverity::Normal),
    };
    let body_severity = classify_body_severity(body);
    let severity = merge_severity(tag_severity, body_severity);
    ParsedLogLine {
        tag,
        body,
        category,
        severity,
    }
}

fn split_leading_tag(raw: &str) -> (Option<&str>, &str) {
    if let Some(rest) = raw.strip_prefix('[')
        && let Some(close_idx) = rest.find(']')
    {
        let tag = &rest[..close_idx];
        // Avoid misclassifying long brackets or empty brackets as tags.
        if !tag.is_empty() && tag.chars().count() <= 24 {
            let after = &rest[close_idx + 1..];
            let body = after.strip_prefix(' ').unwrap_or(after);
            return (Some(tag), body);
        }
    }
    (None, raw)
}

fn classify_tag(tag: &str) -> (LogTagCategory, LogSeverity) {
    let lower = tag.to_ascii_lowercase();
    if tag == "Pinara" {
        return (LogTagCategory::Pinara, LogSeverity::Normal);
    }
    if tag == "硬件状态" || lower == "hardware" || lower == "hardware status" {
        return (LogTagCategory::Hardware, LogSeverity::Normal);
    }
    if tag == "工作区" || lower == "workspace" {
        return (LogTagCategory::Workspace, LogSeverity::Normal);
    }
    if tag == "文件" || lower == "file" {
        return (LogTagCategory::File, LogSeverity::Normal);
    }
    if tag == "工具链" || lower == "toolchain" || lower == "toolchains" {
        return (LogTagCategory::Toolchain, LogSeverity::Normal);
    }
    if tag == "快捷安装" || lower == "quick install" {
        return (LogTagCategory::QuickInstall, LogSeverity::Normal);
    }
    if tag == "Git" || lower == "git" {
        return (LogTagCategory::Git, LogSeverity::Normal);
    }
    if tag == "编码" || lower == "encoding" {
        return (LogTagCategory::Encoding, LogSeverity::Normal);
    }
    if tag == "格式化" || lower == "format" || lower == "formatter" {
        return (LogTagCategory::Format, LogSeverity::Normal);
    }
    if tag == "冲突" || lower == "conflict" {
        return (LogTagCategory::Warning, LogSeverity::Warning);
    }
    if tag == "错误"
        || tag.contains("错误")
        || tag.contains("失败")
        || tag.contains("崩溃")
        || tag.contains("超时")
        || lower == "error"
        || lower.contains("error")
        || lower.contains("fail")
        || lower.contains("crash")
        || lower.contains("timeout")
    {
        if tag.starts_with("LSP") || lower.starts_with("lsp") {
            return (LogTagCategory::Error, LogSeverity::Error);
        }
        if tag.starts_with("构建") || lower.starts_with("build") {
            return (LogTagCategory::Build, LogSeverity::Error);
        }
        return (LogTagCategory::Error, LogSeverity::Error);
    }
    if tag == "警告"
        || tag.contains("警告")
        || tag.contains("告警")
        || lower == "warning"
        || lower.contains("warn")
        || lower.contains("alert")
    {
        return (LogTagCategory::Warning, LogSeverity::Warning);
    }
    if tag.starts_with("CMake") || lower.starts_with("cmake") {
        return (LogTagCategory::Cmake, LogSeverity::Normal);
    }
    if tag.starts_with("LSP")
        || tag.starts_with("语言服务")
        || lower.starts_with("lsp")
        || lower.starts_with("language server")
    {
        return (LogTagCategory::Lsp, LogSeverity::Normal);
    }
    if tag.starts_with("构建") || lower.starts_with("build") {
        return (LogTagCategory::Build, LogSeverity::Normal);
    }
    if tag.starts_with("进程") || lower.starts_with("process") || tag.starts_with('#') {
        let sev = if tag.ends_with("err") || tag.contains("stderr") {
            LogSeverity::Error
        } else {
            LogSeverity::Normal
        };
        return (LogTagCategory::Process, sev);
    }
    if tag.starts_with("差异") || lower.starts_with("diff") {
        return (LogTagCategory::Diff, LogSeverity::Normal);
    }
    if tag.starts_with("设置") || lower.starts_with("settings") {
        return (LogTagCategory::Settings, LogSeverity::Normal);
    }
    (LogTagCategory::Generic, LogSeverity::Normal)
}

fn classify_body_severity(body: &str) -> LogSeverity {
    let lower = body.to_ascii_lowercase();
    let has_non_zero_path_err = body.contains("异常") && !body.contains("路径异常 0");
    if body.contains("失败")
        || body.contains("崩溃")
        || body.contains("超时")
        || has_non_zero_path_err
        || lower.contains("fatal error")
        || lower.contains("error:")
        || lower.contains("failed")
        || lower.contains("crashed")
        || lower.contains("timed out")
    {
        return LogSeverity::Error;
    }
    if body.contains("未检测到")
        || body.contains("未验证")
        || body.contains("告警")
        || body.contains("警告")
        || body.contains("冲突")
        || body.contains("拒绝")
        || body.contains("被阻止")
        || body.contains("已取消")
        || body.contains("取消了")
        || (body.contains("缺失") && !body.contains("缺失 0"))
        || lower.contains("not detected")
        || lower.contains("unverified")
        || lower.contains("warning")
        || lower.contains("conflict")
        || lower.contains("rejected")
        || lower.contains("blocked")
        || lower.contains("cancelled")
        || lower.contains("canceled")
        || (lower.contains("missing")
            && !lower.contains("missing 0")
            && !lower.contains("0 missing"))
    {
        return LogSeverity::Warning;
    }
    if body.contains("成功")
        || body.contains("校验通过")
        || body.contains("语言服务就绪")
        || body.contains("已通过 ")
        || lower.contains("succeeded")
        || lower.contains("verified")
        || lower.contains("lsp ready")
        || lower.contains("language server ready")
    {
        return LogSeverity::Success;
    }
    LogSeverity::Normal
}

fn merge_severity(tag: LogSeverity, body: LogSeverity) -> LogSeverity {
    match (tag, body) {
        (LogSeverity::Error, _) | (_, LogSeverity::Error) => LogSeverity::Error,
        (LogSeverity::Warning, _) | (_, LogSeverity::Warning) => LogSeverity::Warning,
        (LogSeverity::Success, _) | (_, LogSeverity::Success) => LogSeverity::Success,
        _ => LogSeverity::Normal,
    }
}

#[derive(Clone, Copy)]
struct SpanCandidate {
    start: usize,
    end: usize,
    priority: u8,
    style: HighlightStyle,
}

fn fg_style(color: Hsla) -> HighlightStyle {
    HighlightStyle {
        color: Some(color),
        ..Default::default()
    }
}

fn fg_weight_style(color: Hsla, weight: FontWeight) -> HighlightStyle {
    HighlightStyle {
        color: Some(color),
        font_weight: Some(weight),
        ..Default::default()
    }
}

/// Resolves overlapping highlight candidates into strictly sorted, non-overlapping UTF-8 safe runs.
/// Higher `priority` wins; ties prefer the earlier starting span, then longer span.
fn resolve_spans(
    text: &str,
    mut candidates: Vec<SpanCandidate>,
) -> Vec<(Range<usize>, HighlightStyle)> {
    candidates.retain(|c| {
        c.start < c.end
            && c.end <= text.len()
            && text.is_char_boundary(c.start)
            && text.is_char_boundary(c.end)
    });
    candidates.sort_by(|a, b| {
        b.priority
            .cmp(&a.priority)
            .then_with(|| a.start.cmp(&b.start))
            .then_with(|| b.end.cmp(&a.end))
    });

    let mut accepted: Vec<SpanCandidate> = Vec::with_capacity(candidates.len());
    for cand in candidates {
        let overlaps = accepted
            .iter()
            .any(|existing| cand.start < existing.end && existing.start < cand.end);
        if !overlaps {
            accepted.push(cand);
        }
    }

    accepted.sort_by_key(|c| c.start);
    accepted
        .into_iter()
        .map(|c| (c.start..c.end, c.style))
        .collect()
}

fn push_all_occurrences(
    text: &str,
    needle: &str,
    priority: u8,
    style: HighlightStyle,
    out: &mut Vec<SpanCandidate>,
) {
    if needle.is_empty() {
        return;
    }
    let mut offset = 0;
    while let Some(pos) = text[offset..].find(needle) {
        let start = offset + pos;
        let end = start + needle.len();
        out.push(SpanCandidate {
            start,
            end,
            priority,
            style,
        });
        offset = end;
    }
}

fn push_all_ascii_word_occurrences(
    text: &str,
    word: &str,
    priority: u8,
    style: HighlightStyle,
    out: &mut Vec<SpanCandidate>,
) {
    if word.is_empty() {
        return;
    }
    let bytes = text.as_bytes();
    let mut offset = 0;
    while let Some(pos) = text[offset..].find(word) {
        let start = offset + pos;
        let end = start + word.len();
        let left_ok = start == 0 || !is_ascii_ident_byte(bytes[start - 1]);
        let right_ok = end == bytes.len() || !is_ascii_ident_byte(bytes[end]);
        if left_ok && right_ok {
            out.push(SpanCandidate {
                start,
                end,
                priority,
                style,
            });
        }
        offset = end;
    }
}

fn is_ascii_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn is_path_stop_char(c: char) -> bool {
    c.is_whitespace()
        || matches!(
            c,
            '(' | ')'
                | '（'
                | '）'
                | '['
                | ']'
                | '{'
                | '}'
                | ','
                | '，'
                | '；'
                | ';'
                | '。'
                | '"'
                | '\''
                | '`'
                | '<'
                | '>'
                | '|'
        )
}

fn scan_backtick_spans(text: &str, palette: &LogPalette, out: &mut Vec<SpanCandidate>) {
    let style = HighlightStyle {
        color: Some(palette.indigo),
        background_color: Some(palette.command_bg),
        ..Default::default()
    };
    let mut cursor = 0;
    while let Some(open_rel) = text[cursor..].find('`') {
        let open = cursor + open_rel;
        let inner_start = open + 1;
        if let Some(close_rel) = text[inner_start..].find('`') {
            let close = inner_start + close_rel + 1;
            out.push(SpanCandidate {
                start: open,
                end: close,
                priority: 95,
                style,
            });
            cursor = close;
        } else {
            break;
        }
    }
}

fn scan_trailing_command(text: &str, palette: &LogPalette, out: &mut Vec<SpanCandidate>) {
    // Matches lines like `开始安装 cmake-format（uv）：uv tool install cmakelang`
    // or `开始安装 clangd (LSP) (WinGet) : winget install --id ...`
    const COMMAND_PREFIXES: &[&str] = &[
        "uv ",
        "winget ",
        "pip ",
        "pip3 ",
        "python ",
        "npm ",
        "npx ",
        "rustup ",
        "cargo ",
        "scoop ",
        "choco ",
        "cmake ",
        "ninja ",
        "git ",
        "openocd ",
        "arm-none-eabi-",
        "clangd ",
    ];
    let cmd_style = HighlightStyle {
        color: Some(palette.indigo),
        background_color: Some(palette.command_bg),
        ..Default::default()
    };
    for delim in ["：", ": "] {
        let mut search_from = 0;
        while let Some(pos) = text[search_from..].find(delim) {
            let after_delim = search_from + pos + delim.len();
            let trimmed_start = after_delim
                + text[after_delim..]
                    .bytes()
                    .take_while(|b| *b == b' ')
                    .count();
            let rest = &text[trimmed_start..];
            if COMMAND_PREFIXES.iter().any(|p| rest.starts_with(p)) && !rest.is_empty() {
                out.push(SpanCandidate {
                    start: trimmed_start,
                    end: text.len(),
                    priority: 92,
                    style: cmd_style,
                });
                return;
            }
            search_from = after_delim;
        }
    }
}

fn scan_windows_paths(text: &str, palette: &LogPalette, out: &mut Vec<SpanCandidate>) {
    let bytes = text.as_bytes();
    let style = fg_style(palette.blue);
    let mut i = 0;
    while i + 2 < bytes.len() {
        if bytes[i].is_ascii_alphabetic()
            && bytes[i + 1] == b':'
            && (bytes[i + 2] == b'\\' || bytes[i + 2] == b'/')
            && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric())
        {
            let start = i;
            let mut end = i + 3;
            for (rel_idx, ch) in text[i + 3..].char_indices() {
                if is_path_stop_char(ch) {
                    break;
                }
                end = i + 3 + rel_idx + ch.len_utf8();
            }
            out.push(SpanCandidate {
                start,
                end,
                priority: 85,
                style,
            });
            i = end;
            continue;
        }
        i += 1;
    }

    // Highlight well-known project config file names even when shown as relative paths.
    for rel_file in [
        ".pinara/project.toml",
        "compile_commands.json",
        "CMakePresets.json",
        "CMakeUserPresets.json",
        "CMakeLists.txt",
        "settings.toml",
        "tools.toml",
    ] {
        push_all_occurrences(text, rel_file, 80, style, out);
    }
}

fn scan_key_value_pairs(text: &str, palette: &LogPalette, out: &mut Vec<SpanCandidate>) {
    // Matches `cmake=v4.4.2`, `ninja=v1.13.2`, `clangd=未找到`, `compile_commands_dir=...`
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'=' && i > 0 && i + 1 < bytes.len() {
            let mut key_start = i;
            while key_start > 0 {
                let b = bytes[key_start - 1];
                if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.') {
                    key_start -= 1;
                } else {
                    break;
                }
            }
            if key_start < i {
                let mut val_end = i + 1;
                for (rel_idx, ch) in text[i + 1..].char_indices() {
                    if is_path_stop_char(ch) {
                        break;
                    }
                    val_end = i + 1 + rel_idx + ch.len_utf8();
                }
                if val_end > i + 1 {
                    let val = &text[i + 1..val_end];
                    out.push(SpanCandidate {
                        start: key_start,
                        end: i,
                        priority: 76,
                        style: fg_weight_style(palette.cyan, FontWeight::MEDIUM),
                    });
                    out.push(SpanCandidate {
                        start: i,
                        end: i + 1,
                        priority: 76,
                        style: fg_style(palette.muted),
                    });
                    let val_lower = val.to_ascii_lowercase();
                    let val_style = if val.contains("未找到")
                        || val.contains("缺失")
                        || val.contains("异常")
                        || val.contains("失败")
                        || val_lower.contains("missing")
                        || val_lower.contains("not_found")
                        || val_lower.contains("invalid")
                        || val_lower.contains("failed")
                    {
                        fg_weight_style(palette.warning, FontWeight::MEDIUM)
                    } else if val.starts_with('v')
                        && val.as_bytes().get(1).is_some_and(u8::is_ascii_digit)
                    {
                        fg_style(palette.success)
                    } else {
                        fg_style(palette.blue)
                    };
                    out.push(SpanCandidate {
                        start: i + 1,
                        end: val_end,
                        priority: 75,
                        style: val_style,
                    });
                    i = val_end;
                    continue;
                }
            }
        }
        i += 1;
    }
}

fn scan_metrics_and_versions(text: &str, palette: &LogPalette, out: &mut Vec<SpanCandidate>) {
    // Duration spans like `耗时 3.2s` or `耗时 120 ms`
    let mut offset = 0;
    while let Some(pos) = text[offset..].find("耗时") {
        let start = offset + pos;
        let rest = &text[start + "耗时".len()..];
        let mut end = start + "耗时".len();
        let mut saw_digit = false;
        for (rel_idx, ch) in rest.char_indices() {
            if ch.is_ascii_digit() || ch == '.' || ch == ' ' {
                if ch.is_ascii_digit() {
                    saw_digit = true;
                }
                end = start + "耗时".len() + rel_idx + ch.len_utf8();
            } else if saw_digit && matches!(ch, 'm' | 's') {
                end = start + "耗时".len() + rel_idx + ch.len_utf8();
            } else {
                break;
            }
        }
        if saw_digit {
            out.push(SpanCandidate {
                start,
                end,
                priority: 72,
                style: fg_weight_style(palette.purple, FontWeight::MEDIUM),
            });
        }
        offset = end.max(start + "耗时".len());
    }

    // Ratios like `5/6`, `[3/12]`
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric()) {
            let start = i;
            let mut j = i;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if j < bytes.len()
                && bytes[j] == b'/'
                && j + 1 < bytes.len()
                && bytes[j + 1].is_ascii_digit()
            {
                let mut k = j + 1;
                while k < bytes.len() && bytes[k].is_ascii_digit() {
                    k += 1;
                }
                if k == bytes.len() || !bytes[k].is_ascii_alphanumeric() {
                    out.push(SpanCandidate {
                        start,
                        end: k,
                        priority: 70,
                        style: fg_weight_style(palette.teal, FontWeight::SEMIBOLD),
                    });
                    i = k;
                    continue;
                }
            }
            i = j;
            continue;
        }
        i += 1;
    }

    // Standalone version strings like `v4.4.2`, `v15.3.1`
    let mut idx = 0;
    while idx + 2 < bytes.len() {
        if bytes[idx] == b'v'
            && bytes[idx + 1].is_ascii_digit()
            && (idx == 0 || !bytes[idx - 1].is_ascii_alphanumeric())
        {
            let start = idx;
            let mut end = idx + 2;
            while end < bytes.len()
                && (bytes[end].is_ascii_alphanumeric() || matches!(bytes[end], b'.' | b'-' | b'+'))
            {
                end += 1;
            }
            if text[start..end].contains('.') {
                out.push(SpanCandidate {
                    start,
                    end,
                    priority: 68,
                    style: fg_style(palette.success),
                });
            }
            idx = end;
            continue;
        }
        idx += 1;
    }
}

/// Computes semantic inline highlight spans for a background-process log body.
pub fn compute_background_body_highlights(
    body: &str,
    palette: &LogPalette,
) -> Vec<(Range<usize>, HighlightStyle)> {
    if body.is_empty() {
        return Vec::new();
    }

    // Special diff detail rows (`  + ...`, `  - ...`, `  … ...`)
    let trimmed = body.trim_start();
    if body.starts_with("  ") {
        if trimmed.starts_with('+') {
            return vec![(0..body.len(), fg_style(palette.success))];
        }
        if trimmed.starts_with('-') {
            return vec![(0..body.len(), fg_style(palette.danger))];
        }
        if trimmed.starts_with('…') {
            return vec![(0..body.len(), fg_style(palette.muted))];
        }
    }

    let mut spans = Vec::with_capacity(24);

    // Priority 90-95: commands & backtick code snippets
    scan_backtick_spans(body, palette, &mut spans);
    scan_trailing_command(body, palette, &mut spans);

    // Priority 80-85: file paths
    scan_windows_paths(body, palette, &mut spans);

    // Priority 75-76: key=value tool reports
    scan_key_value_pairs(body, palette, &mut spans);

    // Priority 68-72: durations, ratios, versions
    scan_metrics_and_versions(body, palette, &mut spans);

    // Priority 63: neutral zero-count phrases override warning keywords
    let neutral_zero_style = fg_style(palette.muted);
    for phrase in ["缺失 0", "路径异常 0", "missing 0", "0 missing"] {
        push_all_occurrences(body, phrase, 63, neutral_zero_style, &mut spans);
    }

    // Priority 62: danger keywords
    let danger_style = fg_weight_style(palette.danger, FontWeight::SEMIBOLD);
    for kw in [
        "校验失败",
        "安装失败",
        "构建失败",
        "保存失败",
        "打开失败",
        "读取失败",
        "扫描失败",
        "配置失败",
        "失败",
        "崩溃",
        "超时",
        "错误",
        "fatal error:",
        "error:",
        "failed",
        "Failed",
        "timed out",
    ] {
        push_all_occurrences(body, kw, 62, danger_style, &mut spans);
    }

    // Priority 60: warning / unverified / missing keywords
    let warn_style = fg_weight_style(palette.warning, FontWeight::MEDIUM);
    for kw in [
        "未检测到",
        "未验证",
        "未找到",
        "缺失",
        "路径异常",
        "异常",
        "外部修改",
        "冲突",
        "拒绝有损",
        "被阻止",
        "已取消",
        "取消了",
        "告警",
        "警告",
        "warning:",
        "not found",
        "not detected",
        "unverified",
        "cancelled",
        "canceled",
    ] {
        push_all_occurrences(body, kw, 60, warn_style, &mut spans);
    }

    // Priority 58: success / positive status keywords
    let ok_style = fg_weight_style(palette.success, FontWeight::MEDIUM);
    for kw in [
        "原子保存成功",
        "校验通过",
        "语言服务就绪",
        "探测完成",
        "就绪",
        "成功",
        "已通过",
        "已启动",
        "已扫描",
        "已重新加载",
        "已加载",
        "已检测",
        "已完成",
        "已清理",
        "已同步",
        "succeeded",
        "ready",
        "Ready",
    ] {
        push_all_occurrences(body, kw, 58, ok_style, &mut spans);
    }

    // Priority 54: action verbs ("开始安装", "正在...")
    let info_style = fg_weight_style(palette.blue, FontWeight::MEDIUM);
    for kw in ["开始安装", "启动 clangd", "启动:", "正在"] {
        push_all_occurrences(body, kw, 54, info_style, &mut spans);
    }

    // Priority 48: recognizable tool, encoding, preset, and package manager tokens
    let entity_style = fg_style(palette.teal);
    for word in [
        "WinGet",
        "Chocolatey",
        "Scoop",
        "rustup",
        "uv",
        "pip",
        "npm",
        "STM32",
        "GDB",
        "CMake",
        "Ninja",
        "OpenOCD",
        "clangd",
        "cmake-format",
        "Debug",
        "Release",
    ] {
        push_all_ascii_word_occurrences(body, word, 48, entity_style, &mut spans);
    }

    let enc_style = fg_style(palette.purple);
    for word in ["UTF-8", "UTF-16", "GBK", "GB18030", "CRLF", "LF"] {
        push_all_ascii_word_occurrences(body, word, 46, enc_style, &mut spans);
    }

    // Priority 40: vertical pipe separators dimmed for visual clarity
    push_all_occurrences(
        body,
        "|",
        40,
        fg_style(palette.muted.opacity(0.65)),
        &mut spans,
    );

    resolve_spans(body, spans)
}

/// Computes semantic inline highlight spans for a build-output log line.
pub fn compute_build_body_highlights(
    body: &str,
    palette: &LogPalette,
) -> Vec<(Range<usize>, HighlightStyle)> {
    if body.is_empty() {
        return Vec::new();
    }

    let mut spans = Vec::with_capacity(16);

    // Ninja progress prefix `[3/12]`
    if let Some(rest) = body.strip_prefix('[')
        && let Some(close) = rest.find(']')
    {
        let inner = &rest[..close];
        if let Some((a, b)) = inner.split_once('/')
            && !a.is_empty()
            && !b.is_empty()
            && a.bytes().all(|c| c.is_ascii_digit())
            && b.bytes().all(|c| c.is_ascii_digit())
        {
            spans.push(SpanCandidate {
                start: 0,
                end: close + 2,
                priority: 90,
                style: fg_weight_style(palette.teal, FontWeight::SEMIBOLD),
            });
        }
    }

    scan_windows_paths(body, palette, &mut spans);
    scan_metrics_and_versions(body, palette, &mut spans);

    let lower = body.to_ascii_lowercase();
    let danger_style = fg_weight_style(palette.danger, FontWeight::SEMIBOLD);
    for kw in BUILD_LOG_ERROR_TERMS {
        spans.extend(
            build_log_term_ranges(&lower, kw).map(|range| SpanCandidate {
                start: range.start,
                end: range.end,
                priority: 82,
                style: danger_style,
            }),
        );
    }

    let warn_style = fg_weight_style(palette.warning, FontWeight::MEDIUM);
    for kw in BUILD_LOG_WARNING_TERMS {
        spans.extend(
            build_log_term_ranges(&lower, kw).map(|range| SpanCandidate {
                start: range.start,
                end: range.end,
                priority: 80,
                style: warn_style,
            }),
        );
    }
    for kw in ["note:", "附注：", "附注:"] {
        push_all_occurrences(&lower, kw, 78, fg_style(palette.muted), &mut spans);
    }

    let ok_style = fg_weight_style(palette.success, FontWeight::MEDIUM);
    for kw in [
        "Configuring done",
        "Generating done",
        "Build files have been written",
        "Linking C executable",
        "Linking CXX executable",
        "成功",
        "succeeded",
    ] {
        push_all_occurrences(body, kw, 74, ok_style, &mut spans);
    }

    resolve_spans(body, spans)
}

#[cfg(test)]
mod tests {
    use pinara_core::build::classify_build_line_severity;

    use super::*;

    fn test_palette() -> LogPalette {
        let indigo: Hsla = rgb(0x4F56AD).into();
        let muted: Hsla = rgb(0x6C707E).into();
        LogPalette {
            is_dark: false,
            surface_bg: rgb(0xF8F9FB).into(),
            hover_bg: rgb(0xF2F3F5).into(),
            separator: muted.opacity(0.26),
            fg: rgb(0x1F2328).into(),
            muted,
            blue: rgb(0x3664B5).into(),
            cyan: rgb(0x22748A).into(),
            teal: rgb(0x247A6B).into(),
            indigo,
            purple: rgb(0x7450B0).into(),
            magenta: rgb(0x9B4B8A).into(),
            orange: rgb(0xB3612D).into(),
            slate: rgb(0x646D7A).into(),
            success: rgb(0x2B7A4B).into(),
            warning: rgb(0x9F6B17).into(),
            danger: rgb(0xBE3B43).into(),
            command_bg: indigo.opacity(0.06),
        }
    }

    fn assert_valid_highlights(text: &str, highlights: &[(Range<usize>, HighlightStyle)]) {
        let mut prev_end = 0;
        for (range, _) in highlights {
            assert!(
                range.start < range.end,
                "empty/inverted range {range:?} in {text:?}"
            );
            assert!(
                range.end <= text.len(),
                "out-of-bounds range {range:?} for len {} in {text:?}",
                text.len()
            );
            assert!(
                text.is_char_boundary(range.start),
                "non-boundary start {} in {text:?}",
                range.start
            );
            assert!(
                text.is_char_boundary(range.end),
                "non-boundary end {} in {text:?}",
                range.end
            );
            assert!(
                range.start >= prev_end,
                "overlapping/unsorted range {range:?} after {prev_end} in {text:?}"
            );
            prev_end = range.end;
        }
    }

    #[test]
    fn parses_real_pinara_background_logs_and_produces_valid_highlights() {
        let palette = test_palette();
        let samples = [
            "[Pinara] 工作台已启动。目录扫描、文件读写、外部改动监听、工具链探测与外部进程均在后台 tokio 运行时执行。",
            "[硬件状态] 未检测到 STM32 开发板/探针，烧录与真机 GDB 断点链路当前标注为未验证。",
            "[工作区] 已扫描 E:\\code\\Pinara\\fixtures\\projects\\stm32_minimal_c（根层 5 项；只读扫描未执行构建脚本）",
            "[文件] 已加载 E:\\code\\Pinara\\fixtures\\projects\\stm32_minimal_c\\main.c（UTF-8, CRLF）",
            "[CMake] 只读扫描发现 2 个 configurePreset，当前选择: Debug（未自动执行 CMake）",
            "[工具链] 探测完成: 5/6 就绪（缺失 1，路径异常 0） | cmake=v4.4.2, ninja=v1.13.2, clangd=未找到, openocd=v0.12.0+dev-02228-ge5888bda3-dirty",
            "[快捷安装] 已检测本机包管理器: WinGet, uv, pip, npm, rustup, Scoop, Chocolatey",
            "[快捷安装] 开始安装 cmake-format（uv）：uv tool install cmakelang",
            "[快捷安装] 已通过 uv 安装 cmake-format（耗时 3.2s）",
            "[快捷安装] 开始安装 clangd (LSP)（WinGet）：winget install --id LLVM.LLVM -e --accept-package-agreements",
            "[错误] 打开目录失败: access denied",
            "  + added line",
            "  - removed line",
        ];

        for line in samples {
            let parsed = parse_background_log_line(line);
            let hl = compute_background_body_highlights(parsed.body, &palette);
            assert_valid_highlights(parsed.body, &hl);
            assert!(
                !hl.is_empty(),
                "expected at least one highlight in line: {line}"
            );
        }

        let hw = parse_background_log_line(samples[1]);
        assert_eq!(hw.tag, Some("硬件状态"));
        assert_eq!(hw.category, LogTagCategory::Hardware);
        assert_eq!(hw.severity, LogSeverity::Warning);

        let err = parse_background_log_line(samples[10]);
        assert_eq!(err.tag, Some("错误"));
        assert_eq!(err.category, LogTagCategory::Error);
        assert_eq!(err.severity, LogSeverity::Error);

        let ok = parse_background_log_line(samples[8]);
        assert_eq!(ok.tag, Some("快捷安装"));
        assert_eq!(ok.severity, LogSeverity::Success);

        let tc = parse_background_log_line(samples[5]);
        assert_eq!(tc.tag, Some("工具链"));
        assert_eq!(tc.severity, LogSeverity::Warning);
    }

    #[test]
    fn build_highlights_ignore_zero_counts_filenames_and_flags() {
        let palette = test_palette();
        for line in [
            "0 Error(s), 0 Warning(s).",
            "0 errors, 0 warnings generated.",
            "compiling error.c...",
            "arm-none-eabi-gcc -Werror -Wfatal-errors -c src/error.c",
            "C:\\project\\include\\warning.h",
        ] {
            let highlights = compute_build_body_highlights(line, &palette);
            assert_valid_highlights(line, &highlights);
            assert!(
                highlights
                    .iter()
                    .all(|(_, style)| style.color != Some(palette.danger)
                        && style.color != Some(palette.warning)),
                "{line}"
            );
        }
        for (line, expected) in [
            ("0 Error(s), 2 Warning(s).", "Warning(s)"),
            ("2 Error(s), 0 Warning(s).", "Error(s)"),
            ("src/error.c:3: error: expected ';'", "error"),
            (
                "\"src/warning.h\", line 3: Warning: #223-D: function declared implicitly",
                "Warning",
            ),
        ] {
            let highlights = compute_build_body_highlights(line, &palette);
            assert_valid_highlights(line, &highlights);
            let alert_spans: Vec<_> = highlights
                .iter()
                .filter(|(_, style)| {
                    style.color == Some(palette.danger) || style.color == Some(palette.warning)
                })
                .map(|(range, _)| &line[range.clone()])
                .collect();
            assert_eq!(alert_spans, [expected]);
        }
    }

    #[test]
    fn build_alert_terms_share_classification_and_utf8_safe_highlights() {
        let palette = test_palette();
        for (line, severity, color) in [
            (
                "中文 WARNING without colon",
                LogSeverity::Warning,
                palette.warning,
            ),
            ("警告：未使用变量", LogSeverity::Warning, palette.warning),
            ("告警", LogSeverity::Warning, palette.warning),
            (
                "MULTIPLE DEFINITION of main",
                LogSeverity::Error,
                palette.danger,
            ),
            ("compiler error", LogSeverity::Error, palette.danger),
            ("fatal", LogSeverity::Error, palette.danger),
            ("FAILED", LogSeverity::Error, palette.danger),
            (
                "main.c:1: note: declared here",
                LogSeverity::Normal,
                palette.muted,
            ),
        ] {
            assert_eq!(classify_build_line_severity(line, true), severity);
            let highlights = compute_build_body_highlights(line, &palette);
            assert_valid_highlights(line, &highlights);
            assert!(
                highlights
                    .iter()
                    .any(|(_, style)| style.color == Some(color)),
                "{line}"
            );
        }
    }

    #[test]
    fn highlights_build_output_progress_errors_and_paths() {
        let palette = test_palette();
        let lines = [
            "[1/4] Building C object CMakeFiles/app.dir/main.c.obj",
            "E:\\code\\Pinara\\fixtures\\projects\\stm32_minimal_c\\main.c:12:5: warning: unused variable 'x'",
            "E:\\code\\Pinara\\fixtures\\projects\\stm32_minimal_c\\main.c:18:1: error: expected ';'",
            "-- Configuring done (0.8s)",
        ];

        for line in lines {
            let hl = compute_build_body_highlights(line, &palette);
            assert_valid_highlights(line, &hl);
            assert!(!hl.is_empty(), "expected highlight for build line: {line}");
        }

        assert_eq!(
            classify_build_line_severity(lines[1], true),
            LogSeverity::Warning
        );
        assert_eq!(
            classify_build_line_severity(lines[2], true),
            LogSeverity::Error
        );
        assert_eq!(
            classify_build_line_severity("main.c:10:1: note: declared here", true),
            LogSeverity::Normal
        );
        assert_eq!(
            classify_build_line_severity(lines[3], false),
            LogSeverity::Success
        );
        assert_eq!(
            palette.build_tag_color("cfg", LogSeverity::Normal, false),
            palette.cyan
        );
        assert_eq!(
            palette.build_tag_color("build", LogSeverity::Error, false),
            palette.danger
        );
        assert!(palette.badge_bg(palette.blue).a <= 0.12);
    }
}
