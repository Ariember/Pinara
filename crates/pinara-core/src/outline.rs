/// Symbol category shown in the sidebar Document Outline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutlineSymbolKind {
    Function,
    Struct,
    Enum,
    Class,
    Trait,
    Impl,
    Macro,
    Constant,
    Target,
    Section,
    Heading,
}

impl OutlineSymbolKind {
    pub const fn badge(self) -> &'static str {
        match self {
            Self::Function => "fn",
            Self::Struct => "S",
            Self::Enum => "E",
            Self::Class => "C",
            Self::Trait => "T",
            Self::Impl => "I",
            Self::Macro => "#",
            Self::Constant => "K",
            Self::Target => "B",
            Self::Section => "§",
            Self::Heading => "H",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Function => crate::tr!("core.misc.outline_function"),
            Self::Struct => crate::tr!("core.misc.outline_struct"),
            Self::Enum => crate::tr!("core.misc.outline_enum"),
            Self::Class => crate::tr!("core.misc.outline_class"),
            Self::Trait => crate::tr!("core.misc.outline_trait"),
            Self::Impl => crate::tr!("core.misc.outline_impl"),
            Self::Macro => crate::tr!("core.misc.outline_macro"),
            Self::Constant => crate::tr!("core.misc.outline_constant"),
            Self::Target => crate::tr!("core.misc.outline_target"),
            Self::Section => crate::tr!("core.misc.outline_section"),
            Self::Heading => crate::tr!("core.misc.outline_heading"),
        }
    }
}

/// A single symbol entry displayed in the Document Outline tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutlineSymbol {
    pub name: String,
    pub detail: Option<String>,
    pub kind: OutlineSymbolKind,
    pub line_1based: u32,
    pub depth: u8,
}

const MAX_OUTLINE_SYMBOLS: usize = 500;
pub const MAX_OUTLINE_BYTES: usize = 2 * 1024 * 1024;

/// Extracts a fast, pure-Rust structural outline for the given document text and language id.
///
/// Designed to run on-demand without external LSP requirements while supporting C/C++, CMake,
/// Rust, Python, JS/TS, Go, Markdown, TOML, and JSON.
pub fn extract_document_outline(text: &str, language_id: &str) -> Vec<OutlineSymbol> {
    if text.is_empty() || text.len() > MAX_OUTLINE_BYTES {
        return Vec::new();
    }
    let mut out = match language_id {
        "c" | "cpp" => extract_c_family_outline(text),
        "rust" => extract_rust_outline(text),
        "cmake" => extract_cmake_outline(text),
        "python" => extract_python_outline(text),
        "javascript" | "typescript" | "tsx" => extract_js_ts_outline(text),
        "go" => extract_go_outline(text),
        "markdown" => extract_markdown_outline(text),
        "toml" => extract_toml_outline(text),
        "json" => extract_json_outline(text),
        "make" => extract_makefile_outline(text),
        _ => extract_generic_outline(text),
    };
    if out.len() > MAX_OUTLINE_SYMBOLS {
        out.truncate(MAX_OUTLINE_SYMBOLS);
    }
    out
}

/// Returns the index of the outline symbol enclosing `cursor_line_1based`.
pub fn active_outline_index(symbols: &[OutlineSymbol], cursor_line_1based: u32) -> Option<usize> {
    let mut best = None;
    for (idx, sym) in symbols.iter().enumerate() {
        if sym.line_1based <= cursor_line_1based {
            best = Some(idx);
        } else {
            break;
        }
    }
    best
}

fn is_ident_start(ch: char) -> bool {
    ch.is_ascii_alphabetic() || ch == '_'
}

fn is_ident_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_'
}

fn take_ident(s: &str) -> Option<&str> {
    let trimmed = s.trim_start();
    let mut chars = trimmed.char_indices();
    let (_, first) = chars.next()?;
    if !is_ident_start(first) {
        return None;
    }
    let mut end = first.len_utf8();
    for (idx, ch) in chars {
        if is_ident_char(ch) {
            end = idx + ch.len_utf8();
        } else {
            break;
        }
    }
    Some(&trimmed[..end])
}

fn extract_c_family_outline(text: &str) -> Vec<OutlineSymbol> {
    let mut out = Vec::new();
    let mut in_block_comment = false;
    let mut brace_depth: i32 = 0;

    for (idx, raw_line) in text.lines().enumerate() {
        let line_no = (idx + 1) as u32;
        let cleaned = strip_c_comments(raw_line, &mut in_block_comment);
        let trimmed = cleaned.trim();
        let depth_before = brace_depth;

        if !trimmed.is_empty() {
            if let Some(rest) = trimmed.strip_prefix("#define") {
                if rest.starts_with(char::is_whitespace)
                    && let Some(name) = take_ident(rest)
                {
                    out.push(OutlineSymbol {
                        name: name.to_string(),
                        detail: Some("#define".to_string()),
                        kind: OutlineSymbolKind::Macro,
                        line_1based: line_no,
                        depth: 0,
                    });
                }
            } else if depth_before <= 1 {
                let effective = trimmed
                    .strip_prefix("typedef")
                    .map(str::trim_start)
                    .unwrap_or(trimmed);

                if let Some(rest) = strip_keyword(effective, "struct") {
                    if let Some(name) = take_ident(rest)
                        && !rest.trim_end().ends_with(';')
                    {
                        out.push(OutlineSymbol {
                            name: name.to_string(),
                            detail: Some("struct".to_string()),
                            kind: OutlineSymbolKind::Struct,
                            line_1based: line_no,
                            depth: depth_before.max(0) as u8,
                        });
                    }
                } else if let Some(rest) = strip_keyword(effective, "enum") {
                    let rest = strip_keyword(rest, "class").unwrap_or(rest);
                    if let Some(name) = take_ident(rest)
                        && !rest.trim_end().ends_with(';')
                    {
                        out.push(OutlineSymbol {
                            name: name.to_string(),
                            detail: Some("enum".to_string()),
                            kind: OutlineSymbolKind::Enum,
                            line_1based: line_no,
                            depth: depth_before.max(0) as u8,
                        });
                    }
                } else if let Some(rest) = strip_keyword(effective, "class") {
                    if let Some(name) = take_ident(rest)
                        && !rest.trim_end().ends_with(';')
                    {
                        out.push(OutlineSymbol {
                            name: name.to_string(),
                            detail: Some("class".to_string()),
                            kind: OutlineSymbolKind::Class,
                            line_1based: line_no,
                            depth: depth_before.max(0) as u8,
                        });
                    }
                } else if let Some(rest) = strip_keyword(effective, "namespace") {
                    if let Some(name) = take_ident(rest) {
                        out.push(OutlineSymbol {
                            name: name.to_string(),
                            detail: Some("namespace".to_string()),
                            kind: OutlineSymbolKind::Section,
                            line_1based: line_no,
                            depth: depth_before.max(0) as u8,
                        });
                    }
                } else if !trimmed.starts_with('#')
                    && let Some(fn_name) = parse_c_function_header(trimmed)
                {
                    out.push(OutlineSymbol {
                        name: fn_name,
                        detail: None,
                        kind: OutlineSymbolKind::Function,
                        line_1based: line_no,
                        depth: depth_before.max(0) as u8,
                    });
                }
            }
        }

        for ch in cleaned.chars() {
            match ch {
                '{' => brace_depth += 1,
                '}' => brace_depth = (brace_depth - 1).max(0),
                _ => {}
            }
        }
        if out.len() >= MAX_OUTLINE_SYMBOLS {
            break;
        }
    }
    out
}

fn strip_c_comments(line: &str, in_block: &mut bool) -> String {
    let mut out = String::with_capacity(line.len());
    let bytes = line.as_bytes();
    let mut i = 0;
    let mut in_str = false;
    let mut quote = b'"';
    while i < bytes.len() {
        if *in_block {
            if i + 1 < bytes.len() && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                *in_block = false;
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if in_str {
            if bytes[i] == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if bytes[i] == quote {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if bytes[i] == b'"' || bytes[i] == b'\'' {
            in_str = true;
            quote = bytes[i];
            i += 1;
            continue;
        }
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            break;
        }
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            *in_block = true;
            i += 2;
            continue;
        }
        if let Some(ch) = line[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

fn strip_keyword<'a>(s: &'a str, kw: &str) -> Option<&'a str> {
    let rest = s.strip_prefix(kw)?;
    if rest.is_empty() || rest.starts_with(char::is_whitespace) {
        Some(rest.trim_start())
    } else {
        None
    }
}

fn parse_c_function_header(trimmed: &str) -> Option<String> {
    if trimmed.ends_with(';') || trimmed.contains('=') {
        return None;
    }
    let open_paren = trimmed.find('(')?;
    let before = trimmed[..open_paren].trim_end();
    if before.is_empty() {
        return None;
    }
    let after = &trimmed[open_paren..];
    if !after.contains(')') && !after.ends_with(',') {
        return None;
    }
    // Extract trailing identifier (including optional `Class::method` or `~Dtor`)
    let name_start = before
        .rfind(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == ':' || c == '~'))
        .map(|i| i + 1)
        .unwrap_or(0);
    let name = before[name_start..].trim();
    if name.is_empty()
        || matches!(
            name,
            "if" | "for" | "while" | "switch" | "catch" | "return" | "sizeof" | "else"
        )
    {
        return None;
    }
    // Require either a return type / qualifier before the name or a `::` scope or opening `{`
    let has_prefix = name_start > 0;
    let has_brace = trimmed.ends_with('{');
    if !has_prefix && !name.contains("::") && !has_brace {
        return None;
    }
    Some(name.to_string())
}

fn extract_rust_outline(text: &str) -> Vec<OutlineSymbol> {
    let mut out = Vec::new();
    let mut brace_depth: i32 = 0;

    for (idx, raw_line) in text.lines().enumerate() {
        let line_no = (idx + 1) as u32;
        let trimmed = raw_line.trim();
        let depth = (brace_depth.max(0) as u8).min(3);

        if !trimmed.starts_with("//") && !trimmed.is_empty() {
            let mut s = trimmed;
            for prefix in [
                "pub(crate)",
                "pub(super)",
                "pub",
                "async",
                "unsafe",
                "const",
            ] {
                if let Some(rest) = strip_keyword(s, prefix) {
                    s = rest;
                }
            }
            if let Some(rest) = strip_keyword(s, "fn") {
                if let Some(name) = take_ident(rest) {
                    out.push(OutlineSymbol {
                        name: name.to_string(),
                        detail: None,
                        kind: OutlineSymbolKind::Function,
                        line_1based: line_no,
                        depth,
                    });
                }
            } else if let Some(rest) = strip_keyword(s, "struct") {
                if let Some(name) = take_ident(rest) {
                    out.push(OutlineSymbol {
                        name: name.to_string(),
                        detail: Some("struct".to_string()),
                        kind: OutlineSymbolKind::Struct,
                        line_1based: line_no,
                        depth,
                    });
                }
            } else if let Some(rest) = strip_keyword(s, "enum") {
                if let Some(name) = take_ident(rest) {
                    out.push(OutlineSymbol {
                        name: name.to_string(),
                        detail: Some("enum".to_string()),
                        kind: OutlineSymbolKind::Enum,
                        line_1based: line_no,
                        depth,
                    });
                }
            } else if let Some(rest) = strip_keyword(s, "trait") {
                if let Some(name) = take_ident(rest) {
                    out.push(OutlineSymbol {
                        name: name.to_string(),
                        detail: Some("trait".to_string()),
                        kind: OutlineSymbolKind::Trait,
                        line_1based: line_no,
                        depth,
                    });
                }
            } else if let Some(rest) = strip_keyword(s, "impl") {
                let target = rest
                    .split('{')
                    .next()
                    .unwrap_or(rest)
                    .split("where")
                    .next()
                    .unwrap_or(rest)
                    .trim();
                if !target.is_empty() {
                    out.push(OutlineSymbol {
                        name: format!("impl {target}"),
                        detail: None,
                        kind: OutlineSymbolKind::Impl,
                        line_1based: line_no,
                        depth,
                    });
                }
            } else if let Some(rest) = strip_keyword(s, "mod") {
                if let Some(name) = take_ident(rest) {
                    out.push(OutlineSymbol {
                        name: name.to_string(),
                        detail: Some("mod".to_string()),
                        kind: OutlineSymbolKind::Section,
                        line_1based: line_no,
                        depth,
                    });
                }
            } else if let Some(rest) = trimmed.strip_prefix("macro_rules!")
                && let Some(name) = take_ident(rest)
            {
                out.push(OutlineSymbol {
                    name: format!("{name}!"),
                    detail: Some("macro".to_string()),
                    kind: OutlineSymbolKind::Macro,
                    line_1based: line_no,
                    depth,
                });
            }
        }

        for ch in trimmed.chars() {
            match ch {
                '{' => brace_depth += 1,
                '}' => brace_depth = (brace_depth - 1).max(0),
                _ => {}
            }
        }
        if out.len() >= MAX_OUTLINE_SYMBOLS {
            break;
        }
    }
    out
}

fn extract_cmake_outline(text: &str) -> Vec<OutlineSymbol> {
    let mut out = Vec::new();
    for (idx, raw_line) in text.lines().enumerate() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let lower = trimmed.to_ascii_lowercase();
        let specs = [
            ("project(", OutlineSymbolKind::Section, "project"),
            ("add_executable(", OutlineSymbolKind::Target, "executable"),
            ("add_library(", OutlineSymbolKind::Target, "library"),
            ("function(", OutlineSymbolKind::Function, "function"),
            ("macro(", OutlineSymbolKind::Macro, "macro"),
        ];
        for (prefix, kind, detail) in specs {
            if lower.starts_with(prefix) {
                let rest = &trimmed[prefix.len()..];
                let name = rest
                    .split(|c: char| c.is_whitespace() || c == ')' || c == '(')
                    .find(|part| !part.is_empty());
                if let Some(name) = name {
                    out.push(OutlineSymbol {
                        name: name.to_string(),
                        detail: Some(detail.to_string()),
                        kind,
                        line_1based: (idx + 1) as u32,
                        depth: 0,
                    });
                }
                break;
            }
        }
    }
    out
}

fn extract_python_outline(text: &str) -> Vec<OutlineSymbol> {
    let mut out = Vec::new();
    for (idx, raw_line) in text.lines().enumerate() {
        let indent = raw_line
            .chars()
            .take_while(|c| *c == ' ' || *c == '\t')
            .count();
        let trimmed = raw_line.trim();
        let depth = (indent / 4).min(3) as u8;
        if let Some(rest) = strip_keyword(trimmed, "class") {
            if let Some(name) = take_ident(rest) {
                out.push(OutlineSymbol {
                    name: name.to_string(),
                    detail: Some("class".to_string()),
                    kind: OutlineSymbolKind::Class,
                    line_1based: (idx + 1) as u32,
                    depth,
                });
            }
        } else if let Some(rest) = strip_keyword(trimmed, "def")
            .or_else(|| strip_keyword(trimmed, "async").and_then(|r| strip_keyword(r, "def")))
            && let Some(name) = take_ident(rest)
        {
            out.push(OutlineSymbol {
                name: name.to_string(),
                detail: None,
                kind: OutlineSymbolKind::Function,
                line_1based: (idx + 1) as u32,
                depth,
            });
        }
    }
    out
}

fn extract_js_ts_outline(text: &str) -> Vec<OutlineSymbol> {
    let mut out = Vec::new();
    for (idx, raw_line) in text.lines().enumerate() {
        let trimmed = raw_line.trim();
        if trimmed.starts_with("//") {
            continue;
        }
        let mut s = trimmed;
        for prefix in ["export", "default", "async", "declare", "abstract"] {
            if let Some(rest) = strip_keyword(s, prefix) {
                s = rest;
            }
        }
        if let Some(rest) = strip_keyword(s, "function") {
            if let Some(name) = take_ident(rest.trim_start_matches('*')) {
                out.push(OutlineSymbol {
                    name: name.to_string(),
                    detail: None,
                    kind: OutlineSymbolKind::Function,
                    line_1based: (idx + 1) as u32,
                    depth: 0,
                });
            }
        } else if let Some(rest) = strip_keyword(s, "class") {
            if let Some(name) = take_ident(rest) {
                out.push(OutlineSymbol {
                    name: name.to_string(),
                    detail: Some("class".to_string()),
                    kind: OutlineSymbolKind::Class,
                    line_1based: (idx + 1) as u32,
                    depth: 0,
                });
            }
        } else if let Some(rest) = strip_keyword(s, "interface") {
            if let Some(name) = take_ident(rest) {
                out.push(OutlineSymbol {
                    name: name.to_string(),
                    detail: Some("interface".to_string()),
                    kind: OutlineSymbolKind::Trait,
                    line_1based: (idx + 1) as u32,
                    depth: 0,
                });
            }
        } else if let Some(rest) = strip_keyword(s, "enum")
            && let Some(name) = take_ident(rest)
        {
            out.push(OutlineSymbol {
                name: name.to_string(),
                detail: Some("enum".to_string()),
                kind: OutlineSymbolKind::Enum,
                line_1based: (idx + 1) as u32,
                depth: 0,
            });
        }
    }
    out
}

fn extract_go_outline(text: &str) -> Vec<OutlineSymbol> {
    let mut out = Vec::new();
    for (idx, raw_line) in text.lines().enumerate() {
        let trimmed = raw_line.trim();
        if let Some(rest) = strip_keyword(trimmed, "func") {
            let after_recv = if let Some(close) = rest.strip_prefix('(').and_then(|r| r.find(')')) {
                &rest[close + 2..]
            } else {
                rest
            };
            if let Some(name) = take_ident(after_recv) {
                out.push(OutlineSymbol {
                    name: name.to_string(),
                    detail: None,
                    kind: OutlineSymbolKind::Function,
                    line_1based: (idx + 1) as u32,
                    depth: 0,
                });
            }
        } else if let Some(rest) = strip_keyword(trimmed, "type")
            && let Some(name) = take_ident(rest)
        {
            let kind = if rest.contains("interface") {
                OutlineSymbolKind::Trait
            } else {
                OutlineSymbolKind::Struct
            };
            out.push(OutlineSymbol {
                name: name.to_string(),
                detail: Some("type".to_string()),
                kind,
                line_1based: (idx + 1) as u32,
                depth: 0,
            });
        }
    }
    out
}

fn extract_markdown_outline(text: &str) -> Vec<OutlineSymbol> {
    let mut out = Vec::new();
    let mut in_fence = false;
    for (idx, raw_line) in text.lines().enumerate() {
        let trimmed = raw_line.trim();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        let hashes = trimmed.chars().take_while(|&c| c == '#').count();
        if (1..=6).contains(&hashes) {
            let rest = &trimmed[hashes..];
            if rest.starts_with(char::is_whitespace) {
                let title = rest.trim().trim_end_matches('#').trim();
                if !title.is_empty() {
                    out.push(OutlineSymbol {
                        name: title.to_string(),
                        detail: Some(format!("H{hashes}")),
                        kind: OutlineSymbolKind::Heading,
                        line_1based: (idx + 1) as u32,
                        depth: (hashes - 1).min(4) as u8,
                    });
                }
            }
        }
    }
    out
}

fn extract_toml_outline(text: &str) -> Vec<OutlineSymbol> {
    let mut out = Vec::new();
    for (idx, raw_line) in text.lines().enumerate() {
        let trimmed = raw_line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            let name = trimmed.trim_matches(['[', ']']).trim();
            if !name.is_empty() {
                let depth = name.matches('.').count().min(3) as u8;
                out.push(OutlineSymbol {
                    name: name.to_string(),
                    detail: None,
                    kind: OutlineSymbolKind::Section,
                    line_1based: (idx + 1) as u32,
                    depth,
                });
            }
        }
    }
    out
}

fn extract_json_outline(text: &str) -> Vec<OutlineSymbol> {
    let mut out = Vec::new();
    let mut depth: i32 = 0;
    for (idx, raw_line) in text.lines().enumerate() {
        let trimmed = raw_line.trim();
        if (depth == 1 || depth == 2)
            && let Some(rest) = trimmed.strip_prefix('"')
            && let Some(end_quote) = rest.find('"')
        {
            let after = rest[end_quote + 1..].trim_start();
            if after.starts_with(':') {
                let key = &rest[..end_quote];
                if !key.is_empty() {
                    out.push(OutlineSymbol {
                        name: key.to_string(),
                        detail: None,
                        kind: OutlineSymbolKind::Section,
                        line_1based: (idx + 1) as u32,
                        depth: (depth - 1).max(0) as u8,
                    });
                }
            }
        }
        for ch in trimmed.chars() {
            match ch {
                '{' => depth += 1,
                '}' => depth = (depth - 1).max(0),
                _ => {}
            }
        }
    }
    out
}

fn extract_makefile_outline(text: &str) -> Vec<OutlineSymbol> {
    let mut out = Vec::new();
    for (idx, raw_line) in text.lines().enumerate() {
        if raw_line.starts_with(char::is_whitespace) || raw_line.starts_with('#') {
            continue;
        }
        if let Some((target, _)) = raw_line.split_once(':') {
            let name = target.trim();
            if !name.is_empty() && !name.contains('=') && !name.starts_with('.') {
                out.push(OutlineSymbol {
                    name: name.to_string(),
                    detail: Some("target".to_string()),
                    kind: OutlineSymbolKind::Target,
                    line_1based: (idx + 1) as u32,
                    depth: 0,
                });
            }
        }
    }
    out
}

fn extract_generic_outline(text: &str) -> Vec<OutlineSymbol> {
    let mut out = Vec::new();
    for (idx, raw_line) in text.lines().enumerate() {
        let trimmed = raw_line.trim();
        if let Some(rest) = strip_keyword(trimmed, "function")
            && let Some(name) = take_ident(rest)
        {
            out.push(OutlineSymbol {
                name: name.to_string(),
                detail: None,
                kind: OutlineSymbolKind::Function,
                line_1based: (idx + 1) as u32,
                depth: 0,
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_c_macros_structs_and_functions() {
        let src = r#"
#define LED_PIN 5
struct LedConfig {
    int pin;
};
static void MX_GPIO_Init(void) {
    if (1) {
        return;
    }
}
int main(void) {
    MX_GPIO_Init();
    return 0;
}
"#;
        let symbols = extract_document_outline(src, "c");
        let names: Vec<_> = symbols.iter().map(|s| (s.name.as_str(), s.kind)).collect();
        assert_eq!(
            names,
            vec![
                ("LED_PIN", OutlineSymbolKind::Macro),
                ("LedConfig", OutlineSymbolKind::Struct),
                ("MX_GPIO_Init", OutlineSymbolKind::Function),
                ("main", OutlineSymbolKind::Function),
            ]
        );
        assert_eq!(active_outline_index(&symbols, 7), Some(2));
        assert_eq!(active_outline_index(&symbols, 12), Some(3));
    }

    #[test]
    fn extracts_markdown_headings_skipping_code_fences() {
        let md = "# Title\n```sh\n# not a heading\n```\n## Sub\n";
        let symbols = extract_document_outline(md, "markdown");
        assert_eq!(symbols.len(), 2);
        assert_eq!(symbols[0].name, "Title");
        assert_eq!(symbols[0].depth, 0);
        assert_eq!(symbols[1].name, "Sub");
        assert_eq!(symbols[1].depth, 1);
    }

    #[test]
    fn extracts_cmake_and_rust_symbols() {
        let cmake = "project(Pinara)\nadd_executable(fw main.c)\nfunction(setup_mcu)\n";
        let syms = extract_document_outline(cmake, "cmake");
        assert_eq!(syms.len(), 3);
        assert_eq!(syms[0].name, "Pinara");
        assert_eq!(syms[1].name, "fw");
        assert_eq!(syms[2].name, "setup_mcu");

        let rs = "pub struct Foo {}\nimpl Foo {\n    pub fn bar(&self) {}\n}\n";
        let rsyms = extract_document_outline(rs, "rust");
        assert_eq!(rsyms.len(), 3);
        assert_eq!(rsyms[0].name, "Foo");
        assert_eq!(rsyms[2].name, "bar");
        assert_eq!(rsyms[2].depth, 1);
    }
}
