use std::sync::LazyLock;

use regex::Regex;

#[cfg(test)]
mod tests;

/// The caller supplies at most 16k characters from an empty untitled document in automatic language mode.
pub(in crate::app) fn detect(text: &str) -> Option<&'static str> {
    let text = text.trim_start_matches('\u{feff}').trim();
    if text.is_empty() || text.contains('\0') {
        return None;
    }
    if let Some(first) = text.lines().next().and_then(|line| line.strip_prefix("#!")) {
        return interpreter(first);
    }
    if text.starts_with(['{', '[']) {
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(text) {
            return match value {
                serde_json::Value::Object(object) if !object.is_empty() => Some("json"),
                serde_json::Value::Array(values)
                    if values.iter().any(|value| {
                        value.is_object() || value.is_boolean() || value.is_null()
                    }) =>
                {
                    Some("json")
                }
                _ => None,
            };
        }
        return None;
    }
    // Avoid interpreting examples inside whole pasted strings or Markdown fences as source files.
    if ["```", "~~~", "\"", "'"]
        .iter()
        .any(|&prefix| text.starts_with(prefix))
    {
        return None;
    }
    static COMMENTS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?s)/\*.*?(?:\*/|$)|(?m:^[ \t]*//[^\n]*)").expect("comment pattern")
    });
    let text = COMMENTS.replace_all(text, "");
    let mut candidate = None;
    for (id, patterns) in RULES.iter() {
        if patterns.iter().all(|pattern| pattern.is_match(&text)) {
            match (candidate, *id) {
                (None, id) => candidate = Some(id),
                (Some("c"), "cpp") => candidate = Some("cpp"),
                (Some("cpp"), "c") => {}
                (Some(previous), id) if previous == id => {}
                _ => return None,
            }
        }
    }
    candidate
}

fn interpreter(line: &str) -> Option<&'static str> {
    let mut words = line.split_whitespace();
    let mut program = words.next()?.rsplit('/').next()?;
    if program == "env" {
        program = words.next()?;
        if program == "-S" {
            program = words.next()?;
        }
    }
    match program {
        "bash" | "sh" | "dash" | "zsh" | "ksh" => Some("bash"),
        "python" => Some("python"),
        _ => {
            let version = program.strip_prefix("python")?;
            (!version.is_empty()
                && version
                    .split('.')
                    .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit())))
            .then_some("python")
        }
    }
}

type Rule = (&'static str, Vec<Regex>);

static RULES: LazyLock<Vec<Rule>> = LazyLock::new(|| {
    let rules: &[(&str, &[&str])] = &[
        (
            "cmake",
            &[r"(?mi)^[ \t]*cmake_minimum_required[ \t]*\([ \t]*VERSION\b"],
        ),
        (
            "cmake",
            &[
                r"(?mi)^[ \t]*project[ \t]*\(",
                r"(?mi)^[ \t]*(?:add_executable|add_library|target_link_libraries|target_include_directories)[ \t]*\(",
            ],
        ),
        (
            "make",
            &[
                r"(?m)^[A-Za-z_.$%/(){}0-9 -]+:[^\r\n]*\r?\n\t[^\r\n]+",
                r"(?m)^\.PHONY[ \t]*:|^[A-Za-z_][A-Za-z_0-9]*[ \t]*(?::=|\?=)|^\t[@-]?(?:\$\(|(?:gcc|g\+\+|clang|cc|arm-none-eabi-gcc|echo|rm|cp)[ \t])",
            ],
        ),
        ("ld", &[r"\bMEMORY\s*\{", r"\bORIGIN\s*=", r"\bLENGTH\s*="]),
        (
            "ld",
            &[
                r"\bSECTIONS\s*\{",
                r"\.[A-Za-z_][A-Za-z_0-9.]*\s*(?:\([^)]*\))?\s*:\s*\{",
            ],
        ),
        (
            "asm",
            &[
                r"(?mi)^[ \t]*\.(?:syntax[ \t]+unified|thumb|cpu|global|globl|section|text|type)\b",
                r"(?mi)^[ \t]*(?:movs?|ldr[bhs]?|str[bhs]?|push|pop|adds?|subs?|bx)[ \t]+(?:[rxw][0-9]+\b|sp\b|lr\b|pc\b|[er](?:ax|bx|cx|dx)\b|\{|\[)",
            ],
        ),
        (
            "asm",
            &[
                r"(?mi)^[ \t]*AREA[ \t]+[A-Za-z_]",
                r"(?mi)^[ \t]*(?:EXPORT|IMPORT|DCD|PROC|ENDP)\b",
            ],
        ),
        (
            "rust",
            &[
                r"(?m)^[ \t]*(?:pub(?:\([^)]*\))?[ \t]+)?(?:async[ \t]+)?fn[ \t]+[A-Za-z_]\w*[ \t]*\([^{};]*\)\s*(?:->\s*[^{};]+)?\{",
            ],
        ),
        (
            "rust",
            &[
                r"(?m)^[ \t]*impl(?:<[^>]+>)?[ \t]+[A-Za-z_][^;{}]*\{",
                r"(?m)^[ \t]*(?:(?:pub|async)[ \t]+)*fn[ \t]+[A-Za-z_]",
            ],
        ),
        (
            "python",
            &[
                r"(?m)^[ \t]*(?:async[ \t]+)?def[ \t]+[A-Za-z_]\w*[ \t]*\([^\r\n]*\)[ \t]*(?:->[ \t]*[^:\r\n]+)?:[ \t]*(?:#[^\r\n]*)?\r?\n[ \t]+\S",
            ],
        ),
        (
            "python",
            &[
                r"(?m)^(?:import[ \t]+[A-Za-z_]|from[ \t]+[A-Za-z_.]+[ \t]+import[ \t])",
                r#"(?m)^[ \t]*(?:print\s*\(|if[ \t]+__name__[ \t]*==[ \t]*["']__main__["'][ \t]*:)"#,
            ],
        ),
        (
            "bash",
            &[
                r"(?m)^[ \t]*if[ \t]+(?:\[|test[ \t])[^\n]*(?:;[ \t]*then|\r?\n[ \t]*then)\b",
                r"(?m)^[ \t]*fi[ \t]*(?:[;#]|\r?$)",
            ],
        ),
        (
            "bash",
            &[
                r"(?m)^[ \t]*for[ \t]+[A-Za-z_]\w*[ \t]+in[ \t]+[^\n]*(?:;[ \t]*do|\r?\n[ \t]*do)\b",
                r"(?m)^[ \t]*done[ \t]*(?:[;#]|\r?$)",
            ],
        ),
        (
            "cpp",
            &[
                r#"(?m)^[ \t]*#[ \t]*include[ \t]*[<"](?:iostream|vector|string|memory|array|map|set|utility|algorithm|thread)[>"]"#,
            ],
        ),
        (
            "cpp",
            &[
                r"(?m)^[ \t]*(?:template[ \t]*<|(?:class|namespace)[ \t]+[A-Za-z_][^;\r\n]*\{|std::[A-Za-z_])",
                r"\bstd::[A-Za-z_]|(?m:^[ \t]*(?:public|private|protected)[ \t]*:)|(?m:^[ \t]*#[ \t]*include\b)",
            ],
        ),
        (
            "c",
            &[
                r"(?m)^[ \t]*(?:(?:static|extern|inline|const|volatile|unsigned|signed)[ \t]+)*(?:void|int|char|short|long|float|double|bool|u?int(?:8|16|32|64)_t)[ \t]+\**[ \t]*[A-Za-z_]\w*[ \t]*\([^;{}]*\)\s*\{",
            ],
        ),
        (
            "c",
            &[
                r#"(?m)^[ \t]*#[ \t]*include[ \t]*[<"][^>"\r\n]+\.h[>"]"#,
                r"(?m)^[ \t]*(?:typedef[ \t]+(?:struct|enum)\b|(?:const|static|volatile)[ \t]+(?:u?int(?:8|16|32|64)_t|int|char|unsigned)[ \t]+[A-Za-z_])",
            ],
        ),
    ];
    rules
        .iter()
        .map(|(id, patterns)| {
            (
                *id,
                patterns
                    .iter()
                    .map(|pattern| Regex::new(pattern).expect("paste language pattern"))
                    .collect(),
            )
        })
        .collect()
});
