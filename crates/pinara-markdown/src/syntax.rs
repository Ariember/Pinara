//! Pure-Rust multi-language syntax highlighter for GPUI (`StyledText` highlights).
//!
//! Zero external grammar dependencies: fast state-machine lexer supporting multi-line
//! comments, triple-quoted strings, raw strings, decorators/attributes, lifetimes,
//! numbers, types, functions, macros, and 20+ languages across Rust, Python, JS/TS,
//! C/C++/C#/Java/Go/Zig/Swift/Kotlin, SQL, Shell/PowerShell, JSON, TOML, YAML,
//! HTML/XML, CSS, Diff, and LaTeX.

use std::ops::Range;

use gpui_kit::{FontStyle, FontWeight, HighlightStyle, Hsla};

use crate::theme::SyntaxTheme;

/// Semantic syntax token categories mapped to [`SyntaxTheme`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenKind {
    Plain,
    Keyword,
    Type,
    Function,
    String,
    Number,
    Comment,
    MacroAttr,
    Operator,
    Punctuation,
    Property,
    Tag,
    Lifetime,
    DiffAdd,
    DiffDel,
    DiffHunk,
}

impl TokenKind {
    pub fn highlight_style(self, theme: &SyntaxTheme) -> HighlightStyle {
        let (color, italic, weight) = match self {
            Self::Plain => (theme.plain, false, None),
            Self::Keyword => (theme.keyword, false, Some(FontWeight::MEDIUM)),
            Self::Type => (theme.ty, false, None),
            Self::Function => (theme.function, false, None),
            Self::String => (theme.string, false, None),
            Self::Number => (theme.number, false, None),
            Self::Comment => (theme.comment, true, None),
            Self::MacroAttr => (theme.macro_attr, false, None),
            Self::Operator => (theme.operator, false, None),
            Self::Punctuation => (theme.punctuation, false, None),
            Self::Property => (theme.property, false, None),
            Self::Tag => (theme.tag, false, Some(FontWeight::MEDIUM)),
            Self::Lifetime => (theme.lifetime, false, None),
            Self::DiffAdd => (theme.diff_add, false, None),
            Self::DiffDel => (theme.diff_del, false, None),
            Self::DiffHunk => (theme.diff_hunk, false, Some(FontWeight::MEDIUM)),
        };

        HighlightStyle {
            color: Some(color),
            font_weight: weight,
            font_style: italic.then_some(FontStyle::Italic),
            ..Default::default()
        }
    }

    pub fn color(self, theme: &SyntaxTheme) -> Hsla {
        self.highlight_style(theme).color.unwrap_or(theme.plain)
    }
}

/// A single highlighted line of code with UTF-8 byte ranges into `text`.
#[derive(Debug, Clone)]
pub struct HighlightedLine {
    pub text: String,
    pub spans: Vec<(Range<usize>, TokenKind)>,
}

impl HighlightedLine {
    /// Converts token spans into GPUI `StyledText::with_highlights` runs.
    pub fn to_gpui_highlights(&self, theme: &SyntaxTheme) -> Vec<(Range<usize>, HighlightStyle)> {
        self.spans
            .iter()
            .filter(|(r, k)| !r.is_empty() && *k != TokenKind::Plain)
            .map(|(r, k)| (r.clone(), k.highlight_style(theme)))
            .collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Language {
    Rust,
    Python,
    JsTs,
    CFamily,
    Go,
    JavaKotlin,
    Sql,
    Shell,
    Json,
    Toml,
    Yaml,
    Markup,
    Css,
    Diff,
    Latex,
    Mermaid,
    Plain,
}

impl Language {
    pub fn from_fence(raw: Option<&str>) -> Self {
        let Some(tag) = raw else {
            return Self::Plain;
        };
        match tag.trim().to_ascii_lowercase().as_str() {
            "rs" | "rust" => Self::Rust,
            "py" | "python" | "py3" => Self::Python,
            "js" | "jsx" | "ts" | "tsx" | "javascript" | "typescript" | "mjs" | "cjs" => Self::JsTs,
            "c" | "h" | "cpp" | "cc" | "cxx" | "hpp" | "hxx" | "c++" | "cs" | "csharp" | "zig"
            | "swift" => Self::CFamily,
            "go" | "golang" => Self::Go,
            "java" | "kt" | "kts" | "kotlin" | "scala" => Self::JavaKotlin,
            "sql" | "sqlite" | "postgres" | "postgresql" | "mysql" => Self::Sql,
            "sh" | "bash" | "zsh" | "shell" | "fish" | "ps1" | "pwsh" | "powershell" => Self::Shell,
            "json" | "jsonc" | "json5" => Self::Json,
            "toml" | "ini" | "cfg" => Self::Toml,
            "yaml" | "yml" => Self::Yaml,
            "html" | "htm" | "xml" | "svg" | "vue" | "svelte" => Self::Markup,
            "css" | "scss" | "sass" | "less" => Self::Css,
            "diff" | "patch" => Self::Diff,
            "tex" | "latex" => Self::Latex,
            "mermaid" | "mmd" => Self::Mermaid,
            _ => Self::Plain,
        }
    }

    pub fn display_label(raw: Option<&str>) -> String {
        match raw.map(str::trim).filter(|s| !s.is_empty()) {
            Some(l) => match l.to_ascii_lowercase().as_str() {
                "rs" | "rust" => "Rust".into(),
                "py" | "python" => "Python".into(),
                "ts" | "typescript" => "TypeScript".into(),
                "tsx" => "TSX".into(),
                "js" | "javascript" => "JavaScript".into(),
                "jsx" => "JSX".into(),
                "cpp" | "c++" | "cc" => "C++".into(),
                "c" => "C".into(),
                "cs" | "csharp" => "C#".into(),
                "go" | "golang" => "Go".into(),
                "java" => "Java".into(),
                "kt" | "kotlin" => "Kotlin".into(),
                "sql" | "sqlite" => "SQL".into(),
                "sh" | "bash" | "zsh" | "shell" => "Shell".into(),
                "ps1" | "pwsh" | "powershell" => "PowerShell".into(),
                "json" | "jsonc" => "JSON".into(),
                "toml" => "TOML".into(),
                "yaml" | "yml" => "YAML".into(),
                "html" => "HTML".into(),
                "xml" => "XML".into(),
                "svg" => "SVG".into(),
                "css" => "CSS".into(),
                "diff" | "patch" => "Diff".into(),
                "mermaid" | "mmd" => "Mermaid".into(),
                "tex" | "latex" => "LaTeX".into(),
                "md" | "markdown" => "Markdown".into(),
                other => other.to_string(),
            },
            None => "Text".into(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MultiLineState {
    Normal,
    BlockComment(usize), // nesting depth for Rust `/* /* */ */`, 1 otherwise
    TripleQuote(u8),     // b'"' or b'\''
    BacktickString,
    RustRawString(usize), // number of `#` delimiters
    XmlComment,
}

/// Highlights a multi-line code snippet, preserving block-comment and multi-line string state.
pub fn highlight_code(language: Option<&str>, code: &str) -> Vec<HighlightedLine> {
    let lang = Language::from_fence(language);
    let trimmed = code.trim_end_matches(['\r', '\n']);
    if trimmed.is_empty() {
        return vec![HighlightedLine {
            text: String::new(),
            spans: Vec::new(),
        }];
    }

    let mut state = MultiLineState::Normal;
    trimmed
        .split('\n')
        .map(|raw_line| {
            let line = raw_line.trim_end_matches('\r');
            let spans = highlight_line(lang, line, &mut state);
            HighlightedLine {
                text: line.to_string(),
                spans,
            }
        })
        .collect()
}

fn highlight_line(
    lang: Language,
    line: &str,
    state: &mut MultiLineState,
) -> Vec<(Range<usize>, TokenKind)> {
    match lang {
        Language::Plain => Vec::new(),
        Language::Diff => highlight_diff_line(line),
        Language::Json => highlight_json_line(line),
        Language::Toml => highlight_toml_line(line),
        Language::Yaml => highlight_yaml_line(line),
        Language::Markup => highlight_markup_line(line, state),
        Language::Css => highlight_css_line(line, state),
        Language::Latex => highlight_latex_line(line),
        Language::Mermaid => highlight_mermaid_line(line),
        _ => highlight_code_line(lang, line, state),
    }
}

fn highlight_mermaid_line(line: &str) -> Vec<(Range<usize>, TokenKind)> {
    const MERMAID_KEYWORDS: &[&str] = &[
        "flowchart",
        "flowchart-v2",
        "graph",
        "subgraph",
        "end",
        "direction",
        "LR",
        "RL",
        "TB",
        "TD",
        "BT",
        "classDef",
        "class",
        "style",
        "linkStyle",
        "click",
        "sequenceDiagram",
        "participant",
        "actor",
        "as",
        "activate",
        "deactivate",
        "Note",
        "note",
        "over",
        "left",
        "right",
        "of",
        "loop",
        "alt",
        "else",
        "opt",
        "par",
        "and",
        "critical",
        "option",
        "break",
        "rect",
        "autonumber",
        "stateDiagram",
        "stateDiagram-v2",
        "state",
        "classDiagram",
        "classDiagram-v2",
        "erDiagram",
        "pie",
        "showData",
        "mindmap",
        "gantt",
        "title",
        "section",
        "dateFormat",
        "axisFormat",
        "excludes",
        "after",
        "done",
        "active",
        "crit",
        "milestone",
    ];

    let mut spans = Vec::new();
    let bytes = line.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        let b = bytes[i];
        // Mermaid comments `%% ...`
        if b == b'%' && i + 1 < bytes.len() && bytes[i + 1] == b'%' {
            push_span(&mut spans, i..bytes.len(), TokenKind::Comment);
            break;
        }
        // Quoted strings
        if b == b'"' {
            let start = i;
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                if bytes[i] == b'"' {
                    i += 1;
                    break;
                }
                i += 1;
            }
            push_span(&mut spans, start..i, TokenKind::String);
            continue;
        }
        // Hex colors `#RRGGBB`
        if b == b'#' && i + 1 < bytes.len() && bytes[i + 1].is_ascii_hexdigit() {
            let start = i;
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_hexdigit() {
                i += 1;
            }
            push_span(&mut spans, start..i, TokenKind::MacroAttr);
            continue;
        }
        // Stereotype annotations `<<interface>>`
        if b == b'<'
            && i + 1 < bytes.len()
            && bytes[i + 1] == b'<'
            && let Some(rel_end) = line[i + 2..].find(">>")
        {
            let end = i + 2 + rel_end + 2;
            push_span(&mut spans, i..end, TokenKind::MacroAttr);
            i = end;
            continue;
        }
        // Edge & arrow operators
        let rest = &line[i..];
        if let Some(op_len) = match_mermaid_operator(rest) {
            push_span(&mut spans, i..i + op_len, TokenKind::Operator);
            i += op_len;
            continue;
        }
        // Brackets & delimiters
        if matches!(
            b,
            b'[' | b']' | b'(' | b')' | b'{' | b'}' | b'|' | b':' | b';' | b','
        ) {
            push_span(&mut spans, i..i + 1, TokenKind::Punctuation);
            i += 1;
            continue;
        }
        // Numbers
        if b.is_ascii_digit() && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric()) {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
                i += 1;
            }
            if i < bytes.len() && matches!(bytes[i], b'd' | b'w' | b'h' | b'm') {
                i += 1;
            }
            push_span(&mut spans, start..i, TokenKind::Number);
            continue;
        }
        // Identifiers & keywords
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'-')
            {
                if bytes[i] == b'-'
                    && i + 1 < bytes.len()
                    && matches!(bytes[i + 1], b'-' | b'>' | b'.' | b')' | b'x')
                {
                    break;
                }
                i += 1;
            }
            let word = &line[start..i];
            if MERMAID_KEYWORDS.contains(&word) {
                push_span(&mut spans, start..i, TokenKind::Keyword);
            } else if word.chars().next().is_some_and(|c| c.is_ascii_uppercase()) {
                push_span(&mut spans, start..i, TokenKind::Type);
            }
            continue;
        }
        i += line[i..].chars().next().map(char::len_utf8).unwrap_or(1);
    }

    spans
}

fn match_mermaid_operator(rest: &str) -> Option<usize> {
    const OPS: &[&str] = &[
        "||--o{", "}o--||", "||--|{", "}|--||", "||--||", "||..o{", "}o..||", "<-.->", "<-->",
        "<==>", "-->", "-.->", "==>", "-->>", "->>", "<|--", "--|>", "<|..", "..|>", "~~~", "---",
        "===", "-.-", "*--", "--*", "o--", "--o", "<--", "..>", "<..", "--)", "-)", "--x", "-x",
        "->", ":::", "&",
    ];
    for op in OPS {
        if rest.starts_with(op) {
            return Some(op.len());
        }
    }
    None
}

fn push_span(spans: &mut Vec<(Range<usize>, TokenKind)>, range: Range<usize>, kind: TokenKind) {
    if range.is_empty() || kind == TokenKind::Plain {
        return;
    }
    if let Some((last_range, last_kind)) = spans.last_mut()
        && *last_kind == kind
        && last_range.end == range.start
    {
        last_range.end = range.end;
        return;
    }
    spans.push((range, kind));
}

fn highlight_diff_line(line: &str) -> Vec<(Range<usize>, TokenKind)> {
    let kind = if line.starts_with("@@") {
        TokenKind::DiffHunk
    } else if line.starts_with('+') && !line.starts_with("+++") {
        TokenKind::DiffAdd
    } else if line.starts_with('-') && !line.starts_with("---") {
        TokenKind::DiffDel
    } else if line.starts_with("+++") || line.starts_with("---") || line.starts_with("diff ") {
        TokenKind::Keyword
    } else {
        TokenKind::Plain
    };
    if kind == TokenKind::Plain {
        Vec::new()
    } else {
        vec![(0..line.len(), kind)]
    }
}

fn highlight_latex_line(line: &str) -> Vec<(Range<usize>, TokenKind)> {
    let mut spans = Vec::new();
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' => {
                push_span(&mut spans, i..bytes.len(), TokenKind::Comment);
                break;
            }
            b'\\' => {
                let start = i;
                i += 1;
                if i < bytes.len() {
                    if bytes[i].is_ascii_alphabetic() {
                        while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
                            i += 1;
                        }
                    } else {
                        i += line[i..].chars().next().map(char::len_utf8).unwrap_or(1);
                    }
                }
                push_span(&mut spans, start..i, TokenKind::Keyword);
            }
            b'{' | b'}' | b'[' | b']' => {
                push_span(&mut spans, i..i + 1, TokenKind::Punctuation);
                i += 1;
            }
            b'$' | b'&' | b'^' | b'_' => {
                push_span(&mut spans, i..i + 1, TokenKind::Operator);
                i += 1;
            }
            _ => {
                i += line[i..].chars().next().map(char::len_utf8).unwrap_or(1);
            }
        }
    }
    spans
}

fn highlight_json_line(line: &str) -> Vec<(Range<usize>, TokenKind)> {
    let mut spans = Vec::new();
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            push_span(&mut spans, i..bytes.len(), TokenKind::Comment);
            break;
        }
        if bytes[i] == b'"' {
            let start = i;
            i = scan_quoted_string(line, i, b'"');
            // Look ahead for `:` to distinguish JSON property keys from string values.
            let mut j = i;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            let kind = if j < bytes.len() && bytes[j] == b':' {
                TokenKind::Property
            } else {
                TokenKind::String
            };
            push_span(&mut spans, start..i, kind);
            continue;
        }
        if bytes[i].is_ascii_digit()
            || (bytes[i] == b'-' && i + 1 < bytes.len() && bytes[i + 1].is_ascii_digit())
        {
            let start = i;
            i = scan_number(line, i);
            push_span(&mut spans, start..i, TokenKind::Number);
            continue;
        }
        if bytes[i].is_ascii_alphabetic() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_alphanumeric() {
                i += 1;
            }
            let word = &line[start..i];
            if matches!(word, "true" | "false" | "null") {
                push_span(&mut spans, start..i, TokenKind::Keyword);
            }
            continue;
        }
        if matches!(bytes[i], b'{' | b'}' | b'[' | b']' | b':' | b',') {
            push_span(&mut spans, i..i + 1, TokenKind::Punctuation);
        }
        i += line[i..].chars().next().map(char::len_utf8).unwrap_or(1);
    }
    spans
}

fn highlight_toml_line(line: &str) -> Vec<(Range<usize>, TokenKind)> {
    let mut spans = Vec::new();
    let trimmed = line.trim_start();
    let lead = line.len() - trimmed.len();
    if trimmed.starts_with('#') {
        push_span(&mut spans, lead..line.len(), TokenKind::Comment);
        return spans;
    }
    if trimmed.starts_with('[')
        && let Some(close) = trimmed.find(']')
    {
        let end = lead + close + 1;
        let end = if line[end..].starts_with(']') {
            end + 1
        } else {
            end
        };
        push_span(&mut spans, lead..end, TokenKind::Tag);
        if let Some(comment) = line[end..].find('#') {
            push_span(&mut spans, end + comment..line.len(), TokenKind::Comment);
        }
        return spans;
    }

    let bytes = line.as_bytes();
    let mut i = lead;
    // Key before `=`
    if let Some(eq_rel) = line[lead..].find('=') {
        let eq_pos = lead + eq_rel;
        let key_end = line[..eq_pos].trim_end().len();
        push_span(&mut spans, lead..key_end, TokenKind::Property);
        push_span(&mut spans, eq_pos..eq_pos + 1, TokenKind::Operator);
        i = eq_pos + 1;
    }

    while i < bytes.len() {
        match bytes[i] {
            b'#' => {
                push_span(&mut spans, i..bytes.len(), TokenKind::Comment);
                break;
            }
            b'"' | b'\'' => {
                let q = bytes[i];
                let start = i;
                i = scan_quoted_string(line, i, q);
                push_span(&mut spans, start..i, TokenKind::String);
            }
            b'0'..=b'9' => {
                let start = i;
                i = scan_number(line, i);
                push_span(&mut spans, start..i, TokenKind::Number);
            }
            b'a'..=b'z' | b'A'..=b'Z' => {
                let start = i;
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                if matches!(&line[start..i], "true" | "false") {
                    push_span(&mut spans, start..i, TokenKind::Keyword);
                }
            }
            b'{' | b'}' | b'[' | b']' | b',' => {
                push_span(&mut spans, i..i + 1, TokenKind::Punctuation);
                i += 1;
            }
            _ => {
                i += line[i..].chars().next().map(char::len_utf8).unwrap_or(1);
            }
        }
    }
    spans
}

fn highlight_yaml_line(line: &str) -> Vec<(Range<usize>, TokenKind)> {
    let mut spans = Vec::new();
    let trimmed = line.trim_start();
    let lead = line.len() - trimmed.len();
    if trimmed.starts_with('#') {
        push_span(&mut spans, lead..line.len(), TokenKind::Comment);
        return spans;
    }
    if trimmed == "---" || trimmed == "..." {
        push_span(&mut spans, lead..line.len(), TokenKind::Keyword);
        return spans;
    }

    let mut i = lead;
    if trimmed.starts_with("- ") {
        push_span(&mut spans, lead..lead + 1, TokenKind::Operator);
        i = lead + 2;
    }

    if let Some(colon_rel) = line[i..].find(':') {
        let colon_pos = i + colon_rel;
        let after_colon = line.as_bytes().get(colon_pos + 1).copied();
        if after_colon.is_none_or(|b| b == b' ' || b == b'\t') {
            push_span(&mut spans, i..colon_pos, TokenKind::Property);
            push_span(&mut spans, colon_pos..colon_pos + 1, TokenKind::Punctuation);
            i = colon_pos + 1;
        }
    }

    let bytes = line.as_bytes();
    while i < bytes.len() {
        match bytes[i] {
            b'#' if i == 0 || bytes[i - 1].is_ascii_whitespace() => {
                push_span(&mut spans, i..bytes.len(), TokenKind::Comment);
                break;
            }
            b'"' | b'\'' => {
                let q = bytes[i];
                let start = i;
                i = scan_quoted_string(line, i, q);
                push_span(&mut spans, start..i, TokenKind::String);
            }
            b'0'..=b'9' => {
                let start = i;
                i = scan_number(line, i);
                push_span(&mut spans, start..i, TokenKind::Number);
            }
            b'[' | b']' | b'{' | b'}' | b',' => {
                push_span(&mut spans, i..i + 1, TokenKind::Punctuation);
                i += 1;
            }
            b'a'..=b'z' | b'A'..=b'Z' => {
                let start = i;
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                if matches!(
                    &line[start..i],
                    "true" | "false" | "null" | "yes" | "no" | "on" | "off"
                ) {
                    push_span(&mut spans, start..i, TokenKind::Keyword);
                }
            }
            _ => {
                i += line[i..].chars().next().map(char::len_utf8).unwrap_or(1);
            }
        }
    }
    spans
}

fn highlight_markup_line(line: &str, state: &mut MultiLineState) -> Vec<(Range<usize>, TokenKind)> {
    let mut spans = Vec::new();
    let bytes = line.as_bytes();
    let mut i = 0;

    if *state == MultiLineState::XmlComment {
        if let Some(end_rel) = line.find("-->") {
            push_span(&mut spans, 0..end_rel + 3, TokenKind::Comment);
            *state = MultiLineState::Normal;
            i = end_rel + 3;
        } else {
            push_span(&mut spans, 0..line.len(), TokenKind::Comment);
            return spans;
        }
    }

    while i < bytes.len() {
        if line[i..].starts_with("<!--") {
            if let Some(end_rel) = line[i + 4..].find("-->") {
                let end = i + 4 + end_rel + 3;
                push_span(&mut spans, i..end, TokenKind::Comment);
                i = end;
            } else {
                push_span(&mut spans, i..line.len(), TokenKind::Comment);
                *state = MultiLineState::XmlComment;
                break;
            }
            continue;
        }
        if bytes[i] == b'<' {
            let tag_open = i;
            i += 1;
            if i < bytes.len() && (bytes[i] == b'/' || bytes[i] == b'!' || bytes[i] == b'?') {
                i += 1;
            }
            push_span(&mut spans, tag_open..i, TokenKind::Punctuation);
            let name_start = i;
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'-' | b'_' | b':'))
            {
                i += 1;
            }
            push_span(&mut spans, name_start..i, TokenKind::Tag);
            // Attributes until `>`
            while i < bytes.len() && bytes[i] != b'>' {
                if bytes[i] == b'"' || bytes[i] == b'\'' {
                    let q = bytes[i];
                    let start = i;
                    i = scan_quoted_string(line, i, q);
                    push_span(&mut spans, start..i, TokenKind::String);
                } else if bytes[i].is_ascii_alphabetic() || bytes[i] == b'@' || bytes[i] == b':' {
                    let start = i;
                    while i < bytes.len()
                        && (bytes[i].is_ascii_alphanumeric()
                            || matches!(bytes[i], b'-' | b'_' | b':' | b'@'))
                    {
                        i += 1;
                    }
                    push_span(&mut spans, start..i, TokenKind::Property);
                } else if bytes[i] == b'=' || bytes[i] == b'/' {
                    push_span(&mut spans, i..i + 1, TokenKind::Punctuation);
                    i += 1;
                } else {
                    i += line[i..].chars().next().map(char::len_utf8).unwrap_or(1);
                }
            }
            if i < bytes.len() && bytes[i] == b'>' {
                push_span(&mut spans, i..i + 1, TokenKind::Punctuation);
                i += 1;
            }
            continue;
        }
        i += line[i..].chars().next().map(char::len_utf8).unwrap_or(1);
    }
    spans
}

fn highlight_css_line(line: &str, state: &mut MultiLineState) -> Vec<(Range<usize>, TokenKind)> {
    let mut spans = Vec::new();
    let bytes = line.as_bytes();
    let mut i = 0;

    if let MultiLineState::BlockComment(_) = *state {
        if let Some(end_rel) = line.find("*/") {
            push_span(&mut spans, 0..end_rel + 2, TokenKind::Comment);
            *state = MultiLineState::Normal;
            i = end_rel + 2;
        } else {
            push_span(&mut spans, 0..line.len(), TokenKind::Comment);
            return spans;
        }
    }

    while i < bytes.len() {
        if line[i..].starts_with("/*") {
            if let Some(end_rel) = line[i + 2..].find("*/") {
                let end = i + 2 + end_rel + 2;
                push_span(&mut spans, i..end, TokenKind::Comment);
                i = end;
            } else {
                push_span(&mut spans, i..line.len(), TokenKind::Comment);
                *state = MultiLineState::BlockComment(1);
                break;
            }
            continue;
        }
        match bytes[i] {
            b'@' => {
                let start = i;
                i += 1;
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'-') {
                    i += 1;
                }
                push_span(&mut spans, start..i, TokenKind::Keyword);
            }
            b'#' => {
                let start = i;
                i += 1;
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'-') {
                    i += 1;
                }
                let kind = if line[start + 1..i].bytes().all(|b| b.is_ascii_hexdigit())
                    && matches!(i - start - 1, 3 | 4 | 6 | 8)
                {
                    TokenKind::Number
                } else {
                    TokenKind::Tag
                };
                push_span(&mut spans, start..i, kind);
            }
            b'"' | b'\'' => {
                let q = bytes[i];
                let start = i;
                i = scan_quoted_string(line, i, q);
                push_span(&mut spans, start..i, TokenKind::String);
            }
            b'0'..=b'9' => {
                let start = i;
                i = scan_number(line, i);
                while i < bytes.len() && (bytes[i].is_ascii_alphabetic() || bytes[i] == b'%') {
                    i += 1;
                }
                push_span(&mut spans, start..i, TokenKind::Number);
            }
            b'a'..=b'z' | b'A'..=b'Z' | b'-' => {
                let start = i;
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'-') {
                    i += 1;
                }
                let mut j = i;
                while j < bytes.len() && bytes[j] == b' ' {
                    j += 1;
                }
                if j < bytes.len() && bytes[j] == b':' {
                    push_span(&mut spans, start..i, TokenKind::Property);
                } else if j < bytes.len() && bytes[j] == b'(' {
                    push_span(&mut spans, start..i, TokenKind::Function);
                }
            }
            b'{' | b'}' | b':' | b';' | b',' => {
                push_span(&mut spans, i..i + 1, TokenKind::Punctuation);
                i += 1;
            }
            _ => {
                i += line[i..].chars().next().map(char::len_utf8).unwrap_or(1);
            }
        }
    }
    spans
}

fn highlight_code_line(
    lang: Language,
    line: &str,
    state: &mut MultiLineState,
) -> Vec<(Range<usize>, TokenKind)> {
    let mut spans = Vec::new();
    let bytes = line.as_bytes();
    let mut i = 0;

    // Continue active multi-line constructs from previous lines.
    match *state {
        MultiLineState::Normal | MultiLineState::XmlComment => {}
        MultiLineState::BlockComment(depth) => {
            let (next_i, next_depth) = scan_block_comment(line, 0, depth, lang == Language::Rust);
            push_span(&mut spans, 0..next_i, TokenKind::Comment);
            *state = if next_depth == 0 {
                MultiLineState::Normal
            } else {
                MultiLineState::BlockComment(next_depth)
            };
            i = next_i;
        }
        MultiLineState::TripleQuote(q) => {
            let delim = if q == b'"' { "\"\"\"" } else { "'''" };
            if let Some(end_rel) = line.find(delim) {
                let end = end_rel + 3;
                push_span(&mut spans, 0..end, TokenKind::String);
                *state = MultiLineState::Normal;
                i = end;
            } else {
                push_span(&mut spans, 0..line.len(), TokenKind::String);
                return spans;
            }
        }
        MultiLineState::BacktickString => {
            let (end, closed) = scan_backtick_string(line, 0);
            push_span(&mut spans, 0..end, TokenKind::String);
            if closed {
                *state = MultiLineState::Normal;
            }
            i = end;
        }
        MultiLineState::RustRawString(hashes) => {
            if let Some(end) = find_rust_raw_end(line, 0, hashes) {
                push_span(&mut spans, 0..end, TokenKind::String);
                *state = MultiLineState::Normal;
                i = end;
            } else {
                push_span(&mut spans, 0..line.len(), TokenKind::String);
                return spans;
            }
        }
    }

    while i < bytes.len() {
        let b = bytes[i];

        // Single-line comments
        if b == b'/'
            && i + 1 < bytes.len()
            && bytes[i + 1] == b'/'
            && matches!(
                lang,
                Language::Rust
                    | Language::JsTs
                    | Language::CFamily
                    | Language::Go
                    | Language::JavaKotlin
            )
        {
            push_span(&mut spans, i..bytes.len(), TokenKind::Comment);
            break;
        }
        if b == b'-' && i + 1 < bytes.len() && bytes[i + 1] == b'-' && lang == Language::Sql {
            push_span(&mut spans, i..bytes.len(), TokenKind::Comment);
            break;
        }
        if b == b'#' && matches!(lang, Language::Python | Language::Shell) {
            push_span(&mut spans, i..bytes.len(), TokenKind::Comment);
            break;
        }

        // Block comments (`/* ... */`)
        if b == b'/'
            && i + 1 < bytes.len()
            && bytes[i + 1] == b'*'
            && !matches!(lang, Language::Python | Language::Shell)
        {
            let start = i;
            let (next_i, next_depth) = scan_block_comment(line, i + 2, 1, lang == Language::Rust);
            push_span(&mut spans, start..next_i, TokenKind::Comment);
            if next_depth > 0 {
                *state = MultiLineState::BlockComment(next_depth);
                break;
            }
            i = next_i;
            continue;
        }

        // Rust attributes (`#[...]`, `#![...]`) and C/C++ preprocessor (`#include`, `#define`)
        if b == b'#' && lang == Language::Rust {
            let start = i;
            if let Some(close) = line[i..].find(']') {
                let end = i + close + 1;
                push_span(&mut spans, start..end, TokenKind::MacroAttr);
                i = end;
                continue;
            }
        }
        if b == b'#' && lang == Language::CFamily && line[..i].trim().is_empty() {
            let start = i;
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
                i += 1;
            }
            push_span(&mut spans, start..i, TokenKind::MacroAttr);
            continue;
        }

        // Python / Java / TS decorators (`@decorator`)
        if b == b'@'
            && matches!(
                lang,
                Language::Python | Language::JsTs | Language::JavaKotlin
            )
            && i + 1 < bytes.len()
            && bytes[i + 1].is_ascii_alphabetic()
        {
            let start = i;
            i += 1;
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'_' | b'.'))
            {
                i += 1;
            }
            push_span(&mut spans, start..i, TokenKind::MacroAttr);
            continue;
        }

        // Shell variables (`$VAR`, `${VAR}`)
        if b == b'$' && lang == Language::Shell {
            let start = i;
            i += 1;
            if i < bytes.len() && bytes[i] == b'{' {
                if let Some(close) = line[i..].find('}') {
                    i += close + 1;
                }
            } else {
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
            }
            push_span(&mut spans, start..i, TokenKind::Property);
            continue;
        }

        // Rust raw strings `r#"..."#` / `br#"..."#`
        if lang == Language::Rust && (b == b'r' || (b == b'b' && bytes.get(i + 1) == Some(&b'r'))) {
            let mut j = i + if b == b'b' { 2 } else { 1 };
            let mut hashes = 0usize;
            while j < bytes.len() && bytes[j] == b'#' {
                hashes += 1;
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'"' {
                let start = i;
                if let Some(end) = find_rust_raw_end(line, j + 1, hashes) {
                    push_span(&mut spans, start..end, TokenKind::String);
                    i = end;
                } else {
                    push_span(&mut spans, start..line.len(), TokenKind::String);
                    *state = MultiLineState::RustRawString(hashes);
                    break;
                }
                continue;
            }
        }

        // Python triple-quoted strings `"""..."""` or `'''...'''`
        if lang == Language::Python
            && (line[i..].starts_with("\"\"\"") || line[i..].starts_with("'''"))
        {
            let q = bytes[i];
            let delim = if q == b'"' { "\"\"\"" } else { "'''" };
            let start = i;
            if let Some(end_rel) = line[i + 3..].find(delim) {
                let end = i + 3 + end_rel + 3;
                push_span(&mut spans, start..end, TokenKind::String);
                i = end;
            } else {
                push_span(&mut spans, start..line.len(), TokenKind::String);
                *state = MultiLineState::TripleQuote(q);
                break;
            }
            continue;
        }

        // JS/TS/Go backtick template / raw strings
        if b == b'`' && matches!(lang, Language::JsTs | Language::Go) {
            let start = i;
            let (end, closed) = scan_backtick_string(line, i + 1);
            push_span(&mut spans, start..end, TokenKind::String);
            if !closed {
                *state = MultiLineState::BacktickString;
                break;
            }
            i = end;
            continue;
        }

        // Rust lifetimes (`'a`, `'static`) vs char literals (`'x'`, `'\n'`)
        if b == b'\''
            && lang == Language::Rust
            && let Some((end, is_char)) = scan_rust_quote(line, i)
        {
            push_span(
                &mut spans,
                i..end,
                if is_char {
                    TokenKind::String
                } else {
                    TokenKind::Lifetime
                },
            );
            i = end;
            continue;
        }

        // Standard quoted strings
        if b == b'"' || b == b'\'' {
            let start = i;
            i = scan_quoted_string(line, i, b);
            push_span(&mut spans, start..i, TokenKind::String);
            continue;
        }

        // Numbers (including 0xFF, 0b101, 1_000.5e-3)
        if b.is_ascii_digit() && (i == 0 || !is_ident_continue(bytes[i - 1])) {
            let start = i;
            i = scan_number(line, i);
            push_span(&mut spans, start..i, TokenKind::Number);
            continue;
        }

        // Identifiers, keywords, types, macros, functions
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            while i < bytes.len() && is_ident_continue(bytes[i]) {
                i += 1;
            }
            let word = &line[start..i];

            // Python string prefix `f"..."`, `r"..."`, `b"..."`
            if lang == Language::Python
                && matches!(word, "f" | "r" | "b" | "u" | "fr" | "rf" | "br" | "rb")
                && i < bytes.len()
                && (bytes[i] == b'"' || bytes[i] == b'\'')
            {
                let q = bytes[i];
                let delim = if q == b'"' { "\"\"\"" } else { "'''" };
                if line[i..].starts_with(delim) {
                    if let Some(end_rel) = line[i + 3..].find(delim) {
                        let end = i + 3 + end_rel + 3;
                        push_span(&mut spans, start..end, TokenKind::String);
                        i = end;
                    } else {
                        push_span(&mut spans, start..line.len(), TokenKind::String);
                        *state = MultiLineState::TripleQuote(q);
                        break;
                    }
                } else {
                    let end = scan_quoted_string(line, i, q);
                    push_span(&mut spans, start..end, TokenKind::String);
                    i = end;
                }
                continue;
            }

            // Rust macro invocation `println!`, `vec!`
            if lang == Language::Rust && i < bytes.len() && bytes[i] == b'!' {
                i += 1;
                push_span(&mut spans, start..i, TokenKind::MacroAttr);
                continue;
            }

            let kind = classify_word(lang, word, &line[i..]);
            push_span(&mut spans, start..i, kind);
            continue;
        }

        // Operators & punctuation
        if matches!(
            b,
            b'+' | b'-'
                | b'*'
                | b'/'
                | b'%'
                | b'='
                | b'!'
                | b'<'
                | b'>'
                | b'&'
                | b'|'
                | b'^'
                | b'~'
                | b'?'
        ) {
            push_span(&mut spans, i..i + 1, TokenKind::Operator);
            i += 1;
            continue;
        }
        if matches!(
            b,
            b'(' | b')' | b'{' | b'}' | b'[' | b']' | b';' | b',' | b':' | b'.'
        ) {
            push_span(&mut spans, i..i + 1, TokenKind::Punctuation);
            i += 1;
            continue;
        }

        i += line[i..].chars().next().map(char::len_utf8).unwrap_or(1);
    }

    spans
}

fn is_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn scan_quoted_string(line: &str, start: usize, quote: u8) -> usize {
    let bytes = line.as_bytes();
    let mut i = start + 1;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i = (i + 2).min(bytes.len());
            continue;
        }
        if bytes[i] == quote {
            return i + 1;
        }
        i += line[i..].chars().next().map(char::len_utf8).unwrap_or(1);
    }
    bytes.len()
}

fn scan_backtick_string(line: &str, start: usize) -> (usize, bool) {
    let bytes = line.as_bytes();
    let mut i = start;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i = (i + 2).min(bytes.len());
            continue;
        }
        if bytes[i] == b'`' {
            return (i + 1, true);
        }
        i += line[i..].chars().next().map(char::len_utf8).unwrap_or(1);
    }
    (bytes.len(), false)
}

fn scan_block_comment(line: &str, start: usize, mut depth: usize, nested: bool) -> (usize, usize) {
    let bytes = line.as_bytes();
    let mut i = start;
    while i + 1 < bytes.len() {
        if nested && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            depth += 1;
            i += 2;
        } else if bytes[i] == b'*' && bytes[i + 1] == b'/' {
            depth = depth.saturating_sub(1);
            i += 2;
            if depth == 0 {
                return (i, 0);
            }
        } else {
            i += line[i..].chars().next().map(char::len_utf8).unwrap_or(1);
        }
    }
    (bytes.len(), depth)
}

fn find_rust_raw_end(line: &str, start: usize, hashes: usize) -> Option<usize> {
    let bytes = line.as_bytes();
    let mut i = start;
    while i < bytes.len() {
        if bytes[i] == b'"' {
            let mut count = 0;
            let mut j = i + 1;
            while count < hashes && j < bytes.len() && bytes[j] == b'#' {
                count += 1;
                j += 1;
            }
            if count == hashes {
                return Some(j);
            }
        }
        i += line[i..].chars().next().map(char::len_utf8).unwrap_or(1);
    }
    None
}

fn scan_rust_quote(line: &str, start: usize) -> Option<(usize, bool)> {
    let rest = &line[start + 1..];
    if rest.is_empty() {
        return None;
    }
    // Escaped char literal like `'\n'`, `'\''`, `'\u{1F600}'`
    if let Some(after_slash) = rest.strip_prefix('\\') {
        if let Some(close) = after_slash.find('\'') {
            return Some((start + 2 + close + 1, true));
        }
        return None;
    }
    // Single char literal `'a'`
    let mut chars = rest.chars();
    let first = chars.next()?;
    if chars.next() == Some('\'') {
        return Some((start + 1 + first.len_utf8() + 1, true));
    }
    // Lifetime `'a`, `'static`, `'_`
    if first.is_ascii_alphabetic() || first == '_' {
        let bytes = line.as_bytes();
        let mut i = start + 1;
        while i < bytes.len() && is_ident_continue(bytes[i]) {
            i += 1;
        }
        return Some((i, false));
    }
    None
}

fn scan_number(line: &str, start: usize) -> usize {
    let bytes = line.as_bytes();
    let mut i = start;
    if bytes[i] == b'-' {
        i += 1;
    }
    if i + 1 < bytes.len()
        && bytes[i] == b'0'
        && matches!(bytes[i + 1], b'x' | b'X' | b'b' | b'B' | b'o' | b'O')
    {
        i += 2;
        while i < bytes.len() && (bytes[i].is_ascii_hexdigit() || bytes[i] == b'_') {
            i += 1;
        }
        return i;
    }
    while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'_') {
        i += 1;
    }
    if i + 1 < bytes.len() && bytes[i] == b'.' && bytes[i + 1].is_ascii_digit() {
        i += 1;
        while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'_') {
            i += 1;
        }
    }
    if i < bytes.len() && matches!(bytes[i], b'e' | b'E') {
        i += 1;
        if i < bytes.len() && matches!(bytes[i], b'+' | b'-') {
            i += 1;
        }
        while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'_') {
            i += 1;
        }
    }
    // Type suffixes like `u32`, `f64`, `usize`
    while i < bytes.len() && bytes[i].is_ascii_alphanumeric() {
        i += 1;
    }
    i
}

fn classify_word(lang: Language, word: &str, after: &str) -> TokenKind {
    let followed_by_paren = after.trim_start_matches(' ').starts_with('(');

    if is_keyword(lang, word) {
        return TokenKind::Keyword;
    }
    if is_literal_constant(lang, word) {
        return TokenKind::Number;
    }
    if is_builtin_type(lang, word) {
        return TokenKind::Type;
    }
    if matches!(word, "self" | "Self" | "this" | "super" | "cls") {
        return if word == "Self" {
            TokenKind::Type
        } else {
            TokenKind::Lifetime
        };
    }
    if followed_by_paren {
        return TokenKind::Function;
    }
    // PascalCase identifiers (e.g. `Result`, `MarkdownView`, `Vec`) -> Type
    if word.len() >= 2
        && word.as_bytes()[0].is_ascii_uppercase()
        && word.bytes().any(|b| b.is_ascii_lowercase())
    {
        return TokenKind::Type;
    }
    // SCREAMING_SNAKE_CASE constants
    if word.len() >= 2
        && word
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        && word.bytes().any(|b| b.is_ascii_uppercase())
    {
        return TokenKind::Number;
    }
    TokenKind::Plain
}

fn is_literal_constant(lang: Language, word: &str) -> bool {
    match lang {
        Language::Python => matches!(word, "True" | "False" | "None"),
        Language::Sql => {
            let up = word.to_ascii_uppercase();
            matches!(up.as_str(), "TRUE" | "FALSE" | "NULL")
        }
        _ => matches!(
            word,
            "true" | "false" | "null" | "nil" | "nullptr" | "undefined" | "NaN"
        ),
    }
}

fn is_keyword(lang: Language, word: &str) -> bool {
    match lang {
        Language::Rust => matches!(
            word,
            "as" | "async"
                | "await"
                | "break"
                | "const"
                | "continue"
                | "crate"
                | "dyn"
                | "else"
                | "enum"
                | "extern"
                | "fn"
                | "for"
                | "if"
                | "impl"
                | "in"
                | "let"
                | "loop"
                | "match"
                | "mod"
                | "move"
                | "mut"
                | "pub"
                | "ref"
                | "return"
                | "static"
                | "struct"
                | "trait"
                | "type"
                | "unsafe"
                | "use"
                | "where"
                | "while"
        ),
        Language::Python => matches!(
            word,
            "and"
                | "as"
                | "assert"
                | "async"
                | "await"
                | "break"
                | "class"
                | "continue"
                | "def"
                | "del"
                | "elif"
                | "else"
                | "except"
                | "finally"
                | "for"
                | "from"
                | "global"
                | "if"
                | "import"
                | "in"
                | "is"
                | "lambda"
                | "match"
                | "case"
                | "nonlocal"
                | "not"
                | "or"
                | "pass"
                | "raise"
                | "return"
                | "try"
                | "while"
                | "with"
                | "yield"
        ),
        Language::JsTs => matches!(
            word,
            "as" | "async"
                | "await"
                | "break"
                | "case"
                | "catch"
                | "class"
                | "const"
                | "continue"
                | "debugger"
                | "default"
                | "delete"
                | "do"
                | "else"
                | "enum"
                | "export"
                | "extends"
                | "finally"
                | "for"
                | "from"
                | "function"
                | "if"
                | "implements"
                | "import"
                | "in"
                | "instanceof"
                | "interface"
                | "keyof"
                | "let"
                | "new"
                | "of"
                | "private"
                | "protected"
                | "public"
                | "readonly"
                | "return"
                | "static"
                | "switch"
                | "throw"
                | "try"
                | "type"
                | "typeof"
                | "var"
                | "void"
                | "while"
                | "yield"
        ),
        Language::CFamily => matches!(
            word,
            "auto"
                | "break"
                | "case"
                | "catch"
                | "class"
                | "const"
                | "constexpr"
                | "continue"
                | "default"
                | "defer"
                | "delete"
                | "do"
                | "else"
                | "enum"
                | "explicit"
                | "extern"
                | "fn"
                | "for"
                | "friend"
                | "goto"
                | "if"
                | "inline"
                | "let"
                | "namespace"
                | "new"
                | "noexcept"
                | "operator"
                | "override"
                | "private"
                | "protected"
                | "pub"
                | "public"
                | "return"
                | "sizeof"
                | "static"
                | "struct"
                | "switch"
                | "template"
                | "throw"
                | "try"
                | "typedef"
                | "typename"
                | "union"
                | "using"
                | "var"
                | "virtual"
                | "void"
                | "volatile"
                | "while"
        ),
        Language::Go => matches!(
            word,
            "break"
                | "case"
                | "chan"
                | "const"
                | "continue"
                | "default"
                | "defer"
                | "else"
                | "fallthrough"
                | "for"
                | "func"
                | "go"
                | "goto"
                | "if"
                | "import"
                | "interface"
                | "map"
                | "package"
                | "range"
                | "return"
                | "select"
                | "struct"
                | "switch"
                | "type"
                | "var"
        ),
        Language::JavaKotlin => matches!(
            word,
            "abstract"
                | "break"
                | "case"
                | "catch"
                | "class"
                | "companion"
                | "const"
                | "continue"
                | "data"
                | "default"
                | "do"
                | "else"
                | "enum"
                | "extends"
                | "final"
                | "finally"
                | "for"
                | "fun"
                | "if"
                | "implements"
                | "import"
                | "in"
                | "interface"
                | "is"
                | "new"
                | "object"
                | "override"
                | "package"
                | "private"
                | "protected"
                | "public"
                | "return"
                | "sealed"
                | "static"
                | "suspend"
                | "switch"
                | "throw"
                | "throws"
                | "try"
                | "val"
                | "var"
                | "void"
                | "when"
                | "while"
        ),
        Language::Sql => {
            let up = word.to_ascii_uppercase();
            matches!(
                up.as_str(),
                "SELECT"
                    | "FROM"
                    | "WHERE"
                    | "INSERT"
                    | "INTO"
                    | "VALUES"
                    | "UPDATE"
                    | "SET"
                    | "DELETE"
                    | "CREATE"
                    | "DROP"
                    | "ALTER"
                    | "TABLE"
                    | "INDEX"
                    | "VIEW"
                    | "VIRTUAL"
                    | "USING"
                    | "JOIN"
                    | "INNER"
                    | "LEFT"
                    | "RIGHT"
                    | "OUTER"
                    | "CROSS"
                    | "ON"
                    | "AS"
                    | "AND"
                    | "OR"
                    | "NOT"
                    | "IN"
                    | "IS"
                    | "LIKE"
                    | "MATCH"
                    | "ORDER"
                    | "BY"
                    | "GROUP"
                    | "HAVING"
                    | "LIMIT"
                    | "OFFSET"
                    | "DISTINCT"
                    | "UNION"
                    | "ALL"
                    | "PRIMARY"
                    | "KEY"
                    | "FOREIGN"
                    | "REFERENCES"
                    | "UNIQUE"
                    | "DEFAULT"
                    | "CHECK"
                    | "BEGIN"
                    | "COMMIT"
                    | "ROLLBACK"
                    | "TRANSACTION"
                    | "PRAGMA"
                    | "WITH"
                    | "RECURSIVE"
                    | "CASE"
                    | "WHEN"
                    | "THEN"
                    | "ELSE"
                    | "END"
                    | "ASC"
                    | "DESC"
                    | "IF"
                    | "EXISTS"
            )
        }
        Language::Shell => matches!(
            word,
            "if" | "then"
                | "else"
                | "elif"
                | "fi"
                | "for"
                | "in"
                | "do"
                | "done"
                | "while"
                | "until"
                | "case"
                | "esac"
                | "function"
                | "local"
                | "export"
                | "return"
                | "exit"
                | "set"
                | "unset"
                | "param"
                | "foreach"
                | "try"
                | "catch"
                | "finally"
                | "switch"
        ),
        _ => false,
    }
}

fn is_builtin_type(lang: Language, word: &str) -> bool {
    match lang {
        Language::Rust => matches!(
            word,
            "bool"
                | "char"
                | "str"
                | "u8"
                | "u16"
                | "u32"
                | "u64"
                | "u128"
                | "usize"
                | "i8"
                | "i16"
                | "i32"
                | "i64"
                | "i128"
                | "isize"
                | "f32"
                | "f64"
                | "String"
                | "Vec"
                | "Option"
                | "Result"
                | "Box"
                | "Rc"
                | "Arc"
                | "HashMap"
                | "HashSet"
                | "Some"
                | "None"
                | "Ok"
                | "Err"
        ),
        Language::Python => matches!(
            word,
            "int"
                | "float"
                | "str"
                | "bool"
                | "bytes"
                | "list"
                | "dict"
                | "set"
                | "tuple"
                | "object"
                | "type"
                | "any"
                | "Optional"
                | "Union"
                | "List"
                | "Dict"
        ),
        Language::JsTs => matches!(
            word,
            "string"
                | "number"
                | "boolean"
                | "any"
                | "unknown"
                | "never"
                | "object"
                | "symbol"
                | "bigint"
                | "Promise"
                | "Array"
                | "Record"
                | "Map"
                | "Set"
                | "Partial"
        ),
        Language::CFamily => matches!(
            word,
            "int"
                | "long"
                | "short"
                | "char"
                | "bool"
                | "float"
                | "double"
                | "unsigned"
                | "signed"
                | "size_t"
                | "uint8_t"
                | "uint16_t"
                | "uint32_t"
                | "uint64_t"
                | "int32_t"
                | "int64_t"
                | "string"
                | "vector"
                | "u8"
                | "u32"
                | "usize"
                | "f32"
        ),
        Language::Go => matches!(
            word,
            "bool"
                | "byte"
                | "complex64"
                | "complex128"
                | "error"
                | "float32"
                | "float64"
                | "int"
                | "int8"
                | "int16"
                | "int32"
                | "int64"
                | "rune"
                | "string"
                | "uint"
                | "uint8"
                | "uint16"
                | "uint32"
                | "uint64"
                | "uintptr"
                | "any"
        ),
        Language::Sql => {
            let up = word.to_ascii_uppercase();
            matches!(
                up.as_str(),
                "INTEGER"
                    | "INT"
                    | "BIGINT"
                    | "TEXT"
                    | "VARCHAR"
                    | "REAL"
                    | "FLOAT"
                    | "BLOB"
                    | "BOOLEAN"
                    | "NUMERIC"
                    | "TIMESTAMP"
                    | "DATE"
                    | "FTS5"
            )
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highlights_rust_keywords_strings_comments_and_macros() {
        let code = r##"// 注释
#[derive(Debug)]
fn compute<'a>(x: &'a str) -> Option<usize> {
    let msg = r#"hello"#;
    println!("{msg}");
    Some(x.len() + 42)
}"##;
        let lines = highlight_code(Some("rust"), code);
        assert_eq!(lines.len(), 7);
        assert!(lines[0].spans.iter().any(|(_, k)| *k == TokenKind::Comment));
        assert!(
            lines[1]
                .spans
                .iter()
                .any(|(_, k)| *k == TokenKind::MacroAttr)
        );
        assert!(lines[2].spans.iter().any(|(_, k)| *k == TokenKind::Keyword));
        assert!(
            lines[2]
                .spans
                .iter()
                .any(|(_, k)| *k == TokenKind::Lifetime)
        );
        assert!(lines[2].spans.iter().any(|(_, k)| *k == TokenKind::Type));
        assert!(lines[3].spans.iter().any(|(_, k)| *k == TokenKind::String));
        assert!(
            lines[4]
                .spans
                .iter()
                .any(|(_, k)| *k == TokenKind::MacroAttr)
        );
        assert!(lines[5].spans.iter().any(|(_, k)| *k == TokenKind::Number));
    }

    #[test]
    fn highlights_multiline_block_comment_and_json_keys() {
        let py = "\"\"\"line 1\nline 2\"\"\"\nx = 123";
        let py_lines = highlight_code(Some("python"), py);
        assert!(
            py_lines[0]
                .spans
                .iter()
                .any(|(_, k)| *k == TokenKind::String)
        );
        assert!(
            py_lines[1]
                .spans
                .iter()
                .any(|(_, k)| *k == TokenKind::String)
        );
        assert!(
            py_lines[2]
                .spans
                .iter()
                .any(|(_, k)| *k == TokenKind::Number)
        );

        let json = r#"{"name": "weftleaf", "count": 42}"#;
        let json_lines = highlight_code(Some("json"), json);
        assert!(
            json_lines[0]
                .spans
                .iter()
                .any(|(_, k)| *k == TokenKind::Property)
        );
        assert!(
            json_lines[0]
                .spans
                .iter()
                .any(|(_, k)| *k == TokenKind::String)
        );
        assert!(
            json_lines[0]
                .spans
                .iter()
                .any(|(_, k)| *k == TokenKind::Number)
        );
    }

    #[test]
    fn highlights_mermaid_keywords_arrows_comments_and_strings() {
        let src = "%% 架构图\nflowchart LR\n  GUI[\"桌面端\"] --> Daemon";
        let lines = highlight_code(Some("mermaid"), src);
        assert_eq!(lines.len(), 3);
        assert!(lines[0].spans.iter().any(|(_, k)| *k == TokenKind::Comment));
        assert!(lines[1].spans.iter().any(|(_, k)| *k == TokenKind::Keyword));
        assert!(lines[2].spans.iter().any(|(_, k)| *k == TokenKind::String));
        assert!(
            lines[2]
                .spans
                .iter()
                .any(|(_, k)| *k == TokenKind::Operator)
        );
    }
}
