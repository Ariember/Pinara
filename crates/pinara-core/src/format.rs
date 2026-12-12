use std::collections::BTreeMap;
use std::path::Path;

/// Built-in formatter preset for STM32 C/C++ development.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FormatterPreset {
    pub id: &'static str,
    pub display_name: &'static str,
    pub executable: &'static str,
    /// Command template; supports `{file}` and `{dir}` placeholders.
    pub command_template: &'static str,
    pub languages: &'static [&'static str],
}

/// Ordered list of built-in formatter presets (earlier entries have higher priority).
pub const FORMATTER_PRESETS: &[FormatterPreset] = &[
    FormatterPreset {
        id: "clang-format",
        display_name: "clang-format",
        executable: "clang-format",
        command_template: "clang-format --assume-filename={file}",
        languages: &["c", "cpp"],
    },
    FormatterPreset {
        id: "rustfmt",
        display_name: "rustfmt",
        executable: "rustfmt",
        command_template: "rustfmt --edition 2024",
        languages: &["rust"],
    },
    FormatterPreset {
        id: "ruff",
        display_name: "Ruff",
        executable: "ruff",
        command_template: "ruff format --stdin-filename {file} -",
        languages: &["python"],
    },
    FormatterPreset {
        id: "black",
        display_name: "Black",
        executable: "black",
        command_template: "black --quiet --stdin-filename {file} -",
        languages: &["python"],
    },
    FormatterPreset {
        id: "gofmt",
        display_name: "gofmt",
        executable: "gofmt",
        command_template: "gofmt",
        languages: &["go"],
    },
    FormatterPreset {
        id: "prettier",
        display_name: "Prettier",
        executable: "prettier",
        command_template: "prettier --stdin-filepath {file}",
        languages: &[
            "javascript",
            "typescript",
            "tsx",
            "json",
            "yaml",
            "html",
            "css",
            "markdown",
        ],
    },
    FormatterPreset {
        id: "cmake-format",
        display_name: "cmake-format",
        executable: "cmake-format",
        command_template: "cmake-format -",
        languages: &["cmake"],
    },
];

/// Languages featured in the Settings -> Format panel including C/C++ and CMake.
pub const FORMAT_SETTINGS_LANGUAGES: &[(&str, &str)] = &[
    ("c", "C"),
    ("cpp", "C++"),
    ("cmake", "CMake"),
    ("rust", "Rust"),
    ("python", "Python"),
    ("go", "Go"),
    ("javascript", "JavaScript"),
    ("typescript", "TypeScript"),
    ("json", "JSON"),
    ("markdown", "Markdown"),
    ("yaml", "YAML"),
];

/// Sentinel stored in `AppSettings::format_commands` to explicitly disable formatting for a language.
pub const FORMATTER_DISABLED: &str = "off";

/// Returns all built-in formatter presets matching `language_id`.
pub fn presets_for_language(language_id: &str) -> Vec<&'static FormatterPreset> {
    FORMATTER_PRESETS
        .iter()
        .filter(|preset| preset.languages.contains(&language_id))
        .collect()
}

/// Resolved formatter command ready for execution by `pinara-engine`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedFormatCommand {
    pub display_name: String,
    pub program: String,
    pub args: Vec<String>,
}

/// Resolves a user-configured override or preset command template into `(program, args)`.
pub fn resolve_format_command(
    language_id: &str,
    custom_commands: &BTreeMap<String, String>,
    file_path: Option<&Path>,
) -> Option<ResolvedFormatCommand> {
    if let Some(custom) = custom_commands.get(language_id) {
        let trimmed = custom.trim();
        if trimmed.eq_ignore_ascii_case(FORMATTER_DISABLED) {
            return None;
        }
        if !trimmed.is_empty() {
            let parts = split_command_template(trimmed, file_path);
            let (program, args) = parts.split_first()?;
            return Some(ResolvedFormatCommand {
                display_name: crate::tr!("core.misc.format_custom_name", program = program),
                program: program.clone(),
                args: args.to_vec(),
            });
        }
    }

    let preset = presets_for_language(language_id).into_iter().next()?;
    let parts = split_command_template(preset.command_template, file_path);
    let (program, args) = parts.split_first()?;
    Some(ResolvedFormatCommand {
        display_name: preset.display_name.to_string(),
        program: program.clone(),
        args: args.to_vec(),
    })
}

/// Splits a shell-like command template into argv tokens, substituting `{file}` and `{dir}`.
pub fn split_command_template(template: &str, file_path: Option<&Path>) -> Vec<String> {
    let file_str = file_path
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| "stdin".to_string());
    let dir_str = file_path
        .and_then(Path::parent)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| ".".to_string());

    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut chars = template.chars().peekable();

    while let Some(ch) = chars.next() {
        match ch {
            '\'' if !in_double => {
                in_single = !in_single;
            }
            '"' if !in_single => {
                in_double = !in_double;
            }
            '\\' if in_double && chars.peek() == Some(&'"') => {
                if let Some(next) = chars.next() {
                    current.push(next);
                }
            }
            c if c.is_whitespace() && !in_single && !in_double => {
                if !current.is_empty() {
                    tokens.push(expand_placeholders(&current, &file_str, &dir_str));
                    current.clear();
                }
            }
            other => current.push(other),
        }
    }
    if !current.is_empty() {
        tokens.push(expand_placeholders(&current, &file_str, &dir_str));
    }
    tokens
}

fn expand_placeholders(token: &str, file_str: &str, dir_str: &str) -> String {
    token.replace("{file}", file_str).replace("{dir}", dir_str)
}

/// Outcome returned by the background formatting service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormatOutcome {
    pub formatter_name: String,
    pub formatted_text: String,
    pub changed: bool,
}

/// Strategy used when formatting only a user-selected byte range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionFormatInputMode {
    /// Formatter accepts full document stdin with range flags and emits full formatted document.
    WholeDocumentWithRangeFlags,
    /// Formatter receives only the selected text slice and emits the formatted slice.
    SelectedSliceOnly,
}

/// Byte and 1-based line/column coordinates describing a selected range to format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SelectionFormatRange {
    pub start_byte: usize,
    pub end_byte: usize,
    pub start_line_1based: u32,
    pub start_col_1based: u32,
    pub end_line_1based: u32,
    pub end_col_1based: u32,
}

/// Resolved formatter invocation for a selected byte/line range.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedSelectionFormatCommand {
    pub command: ResolvedFormatCommand,
    pub input_mode: SelectionFormatInputMode,
}

/// Resolves a selection formatting command.
///
/// Formatters with native range flags (`clang-format`, `prettier`, `ruff`) receive the full
/// document so surrounding indentation and AST context remain intact; other formatters receive
/// only the selected slice.
pub fn resolve_selection_format_command(
    language_id: &str,
    custom_commands: &BTreeMap<String, String>,
    file_path: Option<&Path>,
    range: SelectionFormatRange,
) -> Option<ResolvedSelectionFormatCommand> {
    let mut cmd = resolve_format_command(language_id, custom_commands, file_path)?;
    let exe_stem = Path::new(&cmd.program)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(&cmd.program)
        .to_ascii_lowercase();

    let byte_len = range.end_byte.saturating_sub(range.start_byte);
    if exe_stem == "clang-format" {
        cmd.args.push(format!("--offset={}", range.start_byte));
        cmd.args.push(format!("--length={byte_len}"));
        return Some(ResolvedSelectionFormatCommand {
            command: cmd,
            input_mode: SelectionFormatInputMode::WholeDocumentWithRangeFlags,
        });
    }
    if exe_stem == "prettier" {
        cmd.args.push(format!("--range-start={}", range.start_byte));
        cmd.args.push(format!("--range-end={}", range.end_byte));
        return Some(ResolvedSelectionFormatCommand {
            command: cmd,
            input_mode: SelectionFormatInputMode::WholeDocumentWithRangeFlags,
        });
    }
    if exe_stem == "ruff" && cmd.args.first().is_some_and(|a| a == "format") {
        cmd.args.push(format!(
            "--range={}:{}-{}:{}",
            range.start_line_1based,
            range.start_col_1based,
            range.end_line_1based,
            range.end_col_1based
        ));
        return Some(ResolvedSelectionFormatCommand {
            command: cmd,
            input_mode: SelectionFormatInputMode::WholeDocumentWithRangeFlags,
        });
    }

    Some(ResolvedSelectionFormatCommand {
        command: cmd,
        input_mode: SelectionFormatInputMode::SelectedSliceOnly,
    })
}

/// Formats a compact IDE code reference (`path:line` or `path:start-end`, 1-based inclusive).
pub fn format_code_reference(
    display_path: &str,
    start_line_1based: u32,
    end_line_1based: u32,
) -> String {
    let normalized = display_path.replace('\\', "/");
    let start = start_line_1based.max(1);
    let end = end_line_1based.max(start);
    if start == end {
        format!("{normalized}:{start}")
    } else {
        format!("{normalized}:{start}-{end}")
    }
}

/// Normalizes raw clipboard text for plain-text paste into the LF-normalized editor rope.
pub fn normalize_plain_text_paste(raw: &str) -> String {
    let stripped = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    stripped.replace("\r\n", "\n").replace('\r', "\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn resolves_builtin_and_custom_formatter_commands_with_spaces_in_path() {
        let custom = BTreeMap::new();
        let file = PathBuf::from(r"E:\work\STM32 Demo\src\main.c");
        let cmd = resolve_format_command("c", &custom, Some(&file)).expect("preset");
        assert_eq!(cmd.program, "clang-format");
        assert_eq!(
            cmd.args,
            vec![r"--assume-filename=E:\work\STM32 Demo\src\main.c"]
        );

        let mut disabled = BTreeMap::new();
        disabled.insert("c".to_string(), "off".to_string());
        assert!(resolve_format_command("c", &disabled, Some(&file)).is_none());

        let mut custom_override = BTreeMap::new();
        custom_override.insert(
            "c".to_string(),
            r#""C:\Program Files\LLVM\bin\clang-format.exe" --style=Google --assume-filename={file}"#
                .to_string(),
        );
        let custom_cmd =
            resolve_format_command("c", &custom_override, Some(&file)).expect("custom");
        assert_eq!(
            custom_cmd.program,
            r"C:\Program Files\LLVM\bin\clang-format.exe"
        );
        assert_eq!(custom_cmd.args.len(), 2);
        assert_eq!(custom_cmd.args[0], "--style=Google");
    }

    #[test]
    fn resolves_selection_format_modes_and_code_reference_helpers() {
        let custom = BTreeMap::new();
        let file = PathBuf::from(r"E:\work\demo\main.c");
        let c_sel = resolve_selection_format_command(
            "c",
            &custom,
            Some(&file),
            SelectionFormatRange {
                start_byte: 10,
                end_byte: 42,
                start_line_1based: 2,
                start_col_1based: 1,
                end_line_1based: 5,
                end_col_1based: 3,
            },
        )
        .expect("clang-format selection");
        assert_eq!(
            c_sel.input_mode,
            SelectionFormatInputMode::WholeDocumentWithRangeFlags
        );
        assert!(c_sel.command.args.iter().any(|a| a == "--offset=10"));
        assert!(c_sel.command.args.iter().any(|a| a == "--length=32"));

        let rs_sel = resolve_selection_format_command(
            "rust",
            &custom,
            None,
            SelectionFormatRange {
                start_byte: 0,
                end_byte: 20,
                start_line_1based: 1,
                start_col_1based: 1,
                end_line_1based: 2,
                end_col_1based: 5,
            },
        )
        .expect("rustfmt selection");
        assert_eq!(
            rs_sel.input_mode,
            SelectionFormatInputMode::SelectedSliceOnly
        );

        assert_eq!(
            format_code_reference(r"src\main.c", 12, 12),
            "src/main.c:12"
        );
        assert_eq!(
            format_code_reference(r"src\main.c", 12, 18),
            "src/main.c:12-18"
        );
        assert_eq!(
            normalize_plain_text_paste("\u{feff}hello\r\nworld\r!"),
            "hello\nworld\n!"
        );
    }
}
