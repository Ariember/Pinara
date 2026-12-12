use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::{DiagnosticsSummary, FilePathKey, strip_windows_verbatim_prefix};

/// Identifies where a diagnostic originated so build/linker diagnostics remain distinct from clangd (8.3 & v0.2 §3.2.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticSource {
    CmakeConfigure,
    Compiler,
    KeilAc5,
    KeilAc6,
    Linker,
    ArmLink,
    BuildSystem,
    MakeBuild,
    /// clangd LSP diagnostics so UI badges never conflate sources.
    Clangd,
}

impl DiagnosticSource {
    pub fn badge_label(self) -> &'static str {
        match self {
            Self::CmakeConfigure => "CMake",
            Self::Compiler => "GCC",
            Self::KeilAc5 => "AC5",
            Self::KeilAc6 => "AC6",
            Self::Linker => "ld",
            Self::ArmLink => "armlink",
            Self::BuildSystem => "Ninja",
            Self::MakeBuild => "Make",
            Self::Clangd => "clangd",
        }
    }

    pub fn display_label(self) -> &'static str {
        match self {
            Self::CmakeConfigure => crate::tr!("core.diagnostics.source_cmake_configure"),
            Self::Compiler => crate::tr!("core.diagnostics.source_compiler"),
            Self::KeilAc5 => crate::tr!("core.diagnostics.source_keil_ac5"),
            Self::KeilAc6 => crate::tr!("core.diagnostics.source_keil_ac6"),
            Self::Linker => crate::tr!("core.diagnostics.source_linker"),
            Self::ArmLink => crate::tr!("core.diagnostics.source_armlink"),
            Self::BuildSystem => crate::tr!("core.diagnostics.source_build_system"),
            Self::MakeBuild => crate::tr!("core.diagnostics.source_make_build"),
            Self::Clangd => "clangd",
        }
    }

    pub const fn is_compiler_family(self) -> bool {
        matches!(self, Self::Compiler | Self::KeilAc5 | Self::KeilAc6)
    }

    pub const fn is_linker_family(self) -> bool {
        matches!(self, Self::Linker | Self::ArmLink)
    }
}

/// Compiler toolchain context hint for disambiguating Clang-formatted `armclang` (AC6) diagnostics from GCC.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticToolchainHint {
    #[default]
    Auto,
    Gnu,
    KeilAc5,
    KeilAc6,
}

/// Separates configure, compile, and link diagnostics as required by Section 8.3.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticPhase {
    Configure,
    Compile,
    Link,
}

impl DiagnosticPhase {
    pub fn label(self) -> &'static str {
        match self {
            Self::Configure => crate::tr!("core.diagnostics.phase_configure"),
            Self::Compile => crate::tr!("core.diagnostics.phase_compile"),
            Self::Link => crate::tr!("core.diagnostics.phase_link"),
        }
    }
}

/// Severity level of a parsed diagnostic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticSeverity {
    Error,
    Warning,
    Note,
    Info,
}

impl DiagnosticSeverity {
    pub fn label(self) -> &'static str {
        match self {
            Self::Error => crate::tr!("core.diagnostics.severity_error"),
            Self::Warning => crate::tr!("core.diagnostics.severity_warning"),
            Self::Note => crate::tr!("core.diagnostics.severity_note"),
            Self::Info => crate::tr!("core.diagnostics.severity_info"),
        }
    }
}

/// Column coordinate semantics emitted by the producer tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColumnUnit {
    /// GCC 11+ default (`-fdiagnostics-column-unit=display`, tabstop=8, CJK/emoji width=2, 1-based).
    #[default]
    Display,
    /// UTF-8 byte offset within the line (1-based).
    Byte,
    /// Unicode scalar (`char`) index within the line (1-based).
    Char,
}

/// Raw linker RAM/Flash overflow facts extracted verbatim without fabricating root causes (8.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryOverflowDetail {
    /// Raw section name reported by ld (e.g. `.bss`, `.text`, `.data`).
    pub section: Option<String>,
    /// Raw memory region name reported by ld (e.g. `RAM`, `FLASH`).
    pub region: Option<String>,
    /// Raw overflow byte count reported by ld, when present.
    pub overflow_bytes: Option<u64>,
    /// Exact unmodified linker lines for this overflow.
    pub raw_lines: Vec<String>,
}

/// Secondary navigable location (e.g., `note:`, `first defined here`, `In file included from`, CMake call stack).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelatedDiagnosticLocation {
    pub raw_path: String,
    pub resolved_path: Option<PathBuf>,
    pub path_exists: bool,
    pub line: Option<u32>,
    pub column: Option<u32>,
    pub column_unit: ColumnUnit,
    pub message: String,
}

/// A single structured diagnostic produced from CMake configure, compiler, or linker output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildDiagnostic {
    pub id: u64,
    pub source: DiagnosticSource,
    pub phase: DiagnosticPhase,
    pub severity: DiagnosticSeverity,
    pub raw_path: Option<String>,
    pub resolved_path: Option<PathBuf>,
    pub path_exists: bool,
    /// 1-based line number, when reported.
    pub line: Option<u32>,
    /// 1-based column number, when reported.
    pub column: Option<u32>,
    /// Optional 1-based end line number (populated by LSP range diagnostics such as clangd).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_line: Option<u32>,
    /// Optional 1-based end column number (populated by LSP range diagnostics such as clangd).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_column: Option<u32>,
    pub column_unit: ColumnUnit,
    /// Optional compiler flag / diagnostic code (e.g. `-Wunused-variable`).
    pub code: Option<String>,
    pub message: String,
    pub in_function: Option<String>,
    pub include_stack: Vec<RelatedDiagnosticLocation>,
    pub related: Vec<RelatedDiagnosticLocation>,
    pub memory_overflow: Option<MemoryOverflowDetail>,
    /// Full verbatim raw lines (including multiline CMake messages, GCC source/caret snippets, or linker lines).
    pub raw_lines: Vec<String>,
}

impl BuildDiagnostic {
    /// True when this diagnostic points to an existing resolved file and a 1-based line number.
    pub fn is_navigable(&self) -> bool {
        self.path_exists && self.resolved_path.is_some() && self.line.is_some()
    }

    /// Best display path (preferring workspace-relative display when under `workspace_root`).
    pub fn display_location(&self, workspace_root: Option<&Path>) -> Option<String> {
        let base = self
            .resolved_path
            .as_deref()
            .map(|p| format_display_path(p, workspace_root))
            .or_else(|| self.raw_path.clone())?;
        match (self.line, self.column) {
            (Some(line), Some(col)) => Some(format!("{base}:{line}:{col}")),
            (Some(line), None) => Some(format!("{base}:{line}")),
            (None, _) => Some(base),
        }
    }
}

/// Complete structured diagnostics for one configure/build run.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiagnosticCollection {
    pub items: Vec<BuildDiagnostic>,
    /// True when configure or build failed, yet no specific structured error was parsed
    /// (or only a generic `ld returned 1 exit status` line appeared). The UI directs the user
    /// to the full raw Build Output log instead of pretending there are zero errors.
    pub has_unrecognized_failure_output: bool,
}

impl DiagnosticCollection {
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn error_count(&self) -> usize {
        self.items
            .iter()
            .filter(|d| d.severity == DiagnosticSeverity::Error)
            .count()
    }

    pub fn warning_count(&self) -> usize {
        self.items
            .iter()
            .filter(|d| d.severity == DiagnosticSeverity::Warning)
            .count()
    }

    pub fn note_count(&self) -> usize {
        self.items
            .iter()
            .filter(|d| {
                matches!(
                    d.severity,
                    DiagnosticSeverity::Note | DiagnosticSeverity::Info
                )
            })
            .count()
    }

    /// Returns `(configure_count, compile_count, link_count)`.
    pub fn counts_by_phase(&self) -> (usize, usize, usize) {
        let mut cfg = 0usize;
        let mut cmp = 0usize;
        let mut lnk = 0usize;
        for d in &self.items {
            match d.phase {
                DiagnosticPhase::Configure => cfg += 1,
                DiagnosticPhase::Compile => cmp += 1,
                DiagnosticPhase::Link => lnk += 1,
            }
        }
        (cfg, cmp, lnk)
    }

    pub fn to_summary(&self) -> DiagnosticsSummary {
        DiagnosticsSummary {
            warning_lines: self.warning_count() as u32,
            error_lines: self.error_count() as u32,
        }
    }

    /// Returns all diagnostics whose resolved path matches `path` (case-insensitive on Windows).
    pub fn for_file<'a>(&'a self, path: &Path) -> Vec<&'a BuildDiagnostic> {
        let key = FilePathKey::from_path(path);
        self.items
            .iter()
            .filter(|d| {
                d.resolved_path
                    .as_deref()
                    .is_some_and(|p| FilePathKey::from_path(p) == key)
            })
            .collect()
    }

    /// Resolves every raw file path against `source_dir` / `build_dir` using the supplied existence predicate.
    /// Kept pure so `pinara-core` performs zero filesystem I/O while `pinara-engine` supplies `Path::is_file` off-thread.
    pub fn resolve_paths<F>(&mut self, source_dir: &Path, build_dir: &Path, exists: F)
    where
        F: FnMut(&Path) -> bool,
    {
        self.resolve_paths_with_project_dir(source_dir, source_dir, build_dir, exists);
    }

    /// Resolves diagnostic raw paths checking `project_dir` (e.g. `.uvprojx` folder `MDK-ARM/`),
    /// `build_dir`, and `workspace_root` in order so relative paths like `..\Core\Src\main.c` land accurately.
    pub fn resolve_paths_with_project_dir<F>(
        &mut self,
        workspace_root: &Path,
        project_dir: &Path,
        build_dir: &Path,
        mut exists: F,
    ) where
        F: FnMut(&Path) -> bool,
    {
        for diag in &mut self.items {
            if let Some(raw) = &diag.raw_path {
                let (resolved, found) = resolve_diagnostic_path_multi(
                    raw,
                    diag.phase,
                    workspace_root,
                    project_dir,
                    build_dir,
                    &mut exists,
                );
                diag.resolved_path = Some(resolved);
                diag.path_exists = found;
            }
            for rel in &mut diag.include_stack {
                let (resolved, found) = resolve_diagnostic_path_multi(
                    &rel.raw_path,
                    diag.phase,
                    workspace_root,
                    project_dir,
                    build_dir,
                    &mut exists,
                );
                rel.resolved_path = Some(resolved);
                rel.path_exists = found;
            }
            for rel in &mut diag.related {
                let (resolved, found) = resolve_diagnostic_path_multi(
                    &rel.raw_path,
                    diag.phase,
                    workspace_root,
                    project_dir,
                    build_dir,
                    &mut exists,
                );
                rel.resolved_path = Some(resolved);
                rel.path_exists = found;
            }
        }
    }
}

/// Formats a path relative to `workspace_root` when inside it, otherwise returns its full display string.
pub fn format_display_path(path: &Path, workspace_root: Option<&Path>) -> String {
    let clean = strip_windows_verbatim_prefix(path);
    if let Some(root) = workspace_root {
        let clean_root = strip_windows_verbatim_prefix(root);
        if let Ok(rel) = clean.strip_prefix(&clean_root) {
            return rel.display().to_string();
        }
        // Fallback case-insensitive prefix match on Windows drive letters / casing differences
        #[cfg(windows)]
        {
            let p_str = clean.to_string_lossy().replace('/', "\\");
            let r_str = clean_root.to_string_lossy().replace('/', "\\");
            let r_trim = r_str.trim_end_matches('\\');
            if p_str.len() > r_trim.len()
                && p_str
                    .as_bytes()
                    .get(..r_trim.len())
                    .is_some_and(|pref| pref.eq_ignore_ascii_case(r_trim.as_bytes()))
                && p_str.as_bytes().get(r_trim.len()) == Some(&b'\\')
            {
                return p_str[r_trim.len() + 1..].to_string();
            }
        }
    }
    clean.display().to_string()
}

/// Parses CMake configure output and build/compile/link output into a single `DiagnosticCollection`.
///
/// `configure_failed` and `build_failed` indicate whether the respective stage exited non-zero so
/// `has_unrecognized_failure_output` is set honestly if no structured error matched.
pub fn parse_build_diagnostics(
    configure_stdout: &str,
    configure_stderr: &str,
    configure_failed: bool,
    build_stdout: &str,
    build_stderr: &str,
    build_failed: bool,
) -> DiagnosticCollection {
    parse_build_diagnostics_with_hint(
        configure_stdout,
        configure_stderr,
        configure_failed,
        build_stdout,
        build_stderr,
        build_failed,
        DiagnosticToolchainHint::Auto,
    )
}

/// Parses configure/compile/link output with an explicit or auto-detected compiler toolchain hint (§3.2.1 #3).
pub fn parse_build_diagnostics_with_hint(
    configure_stdout: &str,
    configure_stderr: &str,
    configure_failed: bool,
    build_stdout: &str,
    build_stderr: &str,
    build_failed: bool,
    hint: DiagnosticToolchainHint,
) -> DiagnosticCollection {
    let mut items = Vec::new();
    let mut next_id = 1u64;

    if !configure_stderr.is_empty() || !configure_stdout.is_empty() {
        parse_cmake_stream(configure_stderr, &mut items, &mut next_id);
        parse_cmake_stream(configure_stdout, &mut items, &mut next_id);
    }

    let cfg_errors = items
        .iter()
        .filter(|d| {
            d.phase == DiagnosticPhase::Configure && d.severity == DiagnosticSeverity::Error
        })
        .count();

    let effective_hint = if hint == DiagnosticToolchainHint::Auto {
        detect_toolchain_hint_from_streams(build_stdout, build_stderr)
    } else {
        hint
    };

    let mut only_generic_ld_exit = false;
    if !build_stderr.is_empty() || !build_stdout.is_empty() {
        // Combine stderr first (where GCC/ld write diagnostics), then stdout (where Ninja/CMake/UV4 write logs).
        let before_build = items.len();
        parse_compile_and_link_stream(build_stderr, effective_hint, &mut items, &mut next_id);
        parse_compile_and_link_stream(build_stdout, effective_hint, &mut items, &mut next_id);
        deduplicate_generic_collect2(&mut items, before_build, &mut only_generic_ld_exit);
    }

    let build_errors = items
        .iter()
        .filter(|d| {
            matches!(d.phase, DiagnosticPhase::Compile | DiagnosticPhase::Link)
                && d.severity == DiagnosticSeverity::Error
        })
        .count();

    let has_unrecognized_failure_output = (configure_failed && cfg_errors == 0)
        || (build_failed && (build_errors == 0 || only_generic_ld_exit));

    DiagnosticCollection {
        items,
        has_unrecognized_failure_output,
    }
}

fn detect_toolchain_hint_from_streams(stdout: &str, stderr: &str) -> DiagnosticToolchainHint {
    for stream in [stdout, stderr] {
        for line in stream.lines().take(80) {
            let lower = line.to_ascii_lowercase();
            if lower.contains("armclang") || lower.contains("using compiler 'v6") {
                return DiagnosticToolchainHint::KeilAc6;
            }
            if lower.contains("armcc")
                || lower.contains("arm_compiler_5")
                || lower.contains("using compiler 'v5")
            {
                return DiagnosticToolchainHint::KeilAc5;
            }
        }
    }
    DiagnosticToolchainHint::Auto
}

/// Removes redundant `collect2: error: ld returned 1 exit status` when at least one specific linker
/// diagnostic was already extracted; if it is the sole linker error, flags `only_generic_ld_exit`.
fn deduplicate_generic_collect2(
    items: &mut Vec<BuildDiagnostic>,
    start_idx: usize,
    only_generic_ld_exit: &mut bool,
) {
    let has_specific_link_error = items[start_idx..].iter().any(|d| {
        d.phase == DiagnosticPhase::Link
            && d.severity == DiagnosticSeverity::Error
            && !is_generic_ld_returned_msg(&d.message)
    });
    let has_generic = items[start_idx..]
        .iter()
        .any(|d| d.phase == DiagnosticPhase::Link && is_generic_ld_returned_msg(&d.message));

    if has_specific_link_error && has_generic {
        let mut idx = 0usize;
        items.retain(|d| {
            let keep = idx < start_idx
                || !(d.phase == DiagnosticPhase::Link && is_generic_ld_returned_msg(&d.message));
            idx += 1;
            keep
        });
    } else if has_generic && !has_specific_link_error {
        let has_compile_error = items[start_idx..].iter().any(|d| {
            d.phase == DiagnosticPhase::Compile && d.severity == DiagnosticSeverity::Error
        });
        if !has_compile_error {
            *only_generic_ld_exit = true;
        }
    }
}

fn is_generic_ld_returned_msg(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("ld returned") && lower.contains("exit status")
}

/// Parses CMake configure errors & warnings (including multiline messages and `Call Stack` entries).
fn parse_cmake_stream(text: &str, out: &mut Vec<BuildDiagnostic>, next_id: &mut u64) {
    let lines: Vec<&str> = text.lines().collect();
    let mut i = 0usize;

    while i < lines.len() {
        let raw_line = lines[i].trim_end_matches('\r');
        let trimmed = raw_line.trim_start();

        if let Some((severity, header_rest)) = parse_cmake_header_prefix(trimmed) {
            let (raw_path, line_num) = parse_cmake_location_header(header_rest);
            let mut raw_lines = vec![raw_line.to_string()];
            let mut message_lines = Vec::new();
            let mut related = Vec::new();
            let mut in_call_stack = false;

            i += 1;
            while i < lines.len() {
                let next_raw = lines[i].trim_end_matches('\r');
                let next_trimmed = next_raw.trim();

                if next_trimmed.is_empty() {
                    // Blank line ends a CMake error/warning block, unless followed immediately by Call Stack.
                    if lines
                        .get(i + 1)
                        .is_some_and(|l| l.trim().starts_with("Call Stack"))
                    {
                        raw_lines.push(next_raw.to_string());
                        i += 1;
                        continue;
                    }
                    break;
                }
                if parse_cmake_header_prefix(next_trimmed).is_some()
                    || next_trimmed.starts_with("-- ")
                    || next_trimmed.starts_with("Configuring incomplete")
                {
                    break;
                }

                raw_lines.push(next_raw.to_string());
                if next_trimmed.starts_with("Call Stack") {
                    in_call_stack = true;
                } else if in_call_stack {
                    if let Some((cs_path, cs_line, cs_msg)) =
                        parse_cmake_call_stack_entry(next_trimmed)
                    {
                        related.push(RelatedDiagnosticLocation {
                            raw_path: cs_path,
                            resolved_path: None,
                            path_exists: false,
                            line: Some(cs_line),
                            column: None,
                            column_unit: ColumnUnit::Char,
                            message: cs_msg,
                        });
                    }
                } else {
                    message_lines.push(next_trimmed.to_string());
                }
                i += 1;
            }

            let message = if !message_lines.is_empty() {
                message_lines.join(" ")
            } else {
                trimmed.to_string()
            };

            // Avoid duplicate identical CMake diagnostic if duplicated across stdout/stderr
            if !out.iter().any(|existing| {
                existing.phase == DiagnosticPhase::Configure
                    && existing.raw_path == raw_path
                    && existing.line == line_num
                    && existing.message == message
            }) {
                out.push(BuildDiagnostic {
                    id: *next_id,
                    source: DiagnosticSource::CmakeConfigure,
                    phase: DiagnosticPhase::Configure,
                    severity,
                    raw_path,
                    resolved_path: None,
                    path_exists: false,
                    line: line_num,
                    column: None,
                    end_line: None,
                    end_column: None,
                    column_unit: ColumnUnit::Char,
                    code: None,
                    message,
                    in_function: None,
                    include_stack: Vec::new(),
                    related,
                    memory_overflow: None,
                    raw_lines,
                });
                *next_id += 1;
            }
            continue;
        }

        i += 1;
    }
}

fn parse_cmake_header_prefix(trimmed: &str) -> Option<(DiagnosticSeverity, &str)> {
    if let Some(rest) = trimmed.strip_prefix("CMake Error at ") {
        Some((DiagnosticSeverity::Error, rest))
    } else if let Some(rest) = trimmed.strip_prefix("CMake Error in ") {
        Some((DiagnosticSeverity::Error, rest))
    } else if let Some(rest) = trimmed.strip_prefix("CMake Error:") {
        Some((DiagnosticSeverity::Error, rest.trim()))
    } else if let Some(rest) = trimmed.strip_prefix("CMake Warning (dev) at ") {
        Some((DiagnosticSeverity::Warning, rest))
    } else if let Some(rest) = trimmed.strip_prefix("CMake Warning at ") {
        Some((DiagnosticSeverity::Warning, rest))
    } else if let Some(rest) = trimmed.strip_prefix("CMake Warning:") {
        Some((DiagnosticSeverity::Warning, rest.trim()))
    } else {
        None
    }
}

/// Parses `<path>:<line> (<cmd>):` or `<path>:<line>:` without splitting Windows drive colons.
fn parse_cmake_location_header(rest: &str) -> (Option<String>, Option<u32>) {
    let trimmed = rest.trim().trim_end_matches(':').trim();
    // Strip trailing ` (command_name)` if present
    let without_cmd = if trimmed.ends_with(')') {
        if let Some(open_paren) = trimmed.rfind(" (") {
            trimmed[..open_paren].trim()
        } else {
            trimmed
        }
    } else {
        trimmed
    };

    if let Some((path, line)) = split_path_and_trailing_line(without_cmd) {
        (Some(path.to_string()), Some(line))
    } else if looks_like_file_path(without_cmd) {
        (Some(without_cmd.to_string()), None)
    } else {
        (None, None)
    }
}

fn parse_cmake_call_stack_entry(trimmed: &str) -> Option<(String, u32, String)> {
    let clean = trimmed.trim_end_matches(':');
    let (loc_part, cmd_note) = if clean.ends_with(')') {
        if let Some(open_paren) = clean.rfind(" (") {
            (clean[..open_paren].trim(), clean[open_paren + 1..].trim())
        } else {
            (clean, "Call Stack")
        }
    } else {
        (clean, "Call Stack")
    };
    let (path, line) = split_path_and_trailing_line(loc_part)?;
    Some((
        path.to_string(),
        line,
        crate::tr!("core.diagnostics.cmake_call_stack", note = cmd_note),
    ))
}

/// Parses GCC/G++/Clang, Keil AC5 (`armcc`/`armasm`), Keil AC6 (`armclang`), GNU `ld`,
/// Keil `armlink`, Ninja, and GNU Make diagnostics.
fn parse_compile_and_link_stream(
    text: &str,
    hint: DiagnosticToolchainHint,
    out: &mut Vec<BuildDiagnostic>,
    next_id: &mut u64,
) {
    let clang_like_source = match hint {
        DiagnosticToolchainHint::KeilAc6 => DiagnosticSource::KeilAc6,
        _ => DiagnosticSource::Compiler,
    };
    let mut pending_include_stack: Vec<RelatedDiagnosticLocation> = Vec::new();
    let mut current_in_function: Option<String> = None;
    let mut last_diag_idx: Option<usize> = None;

    for raw_line in text.lines() {
        let line = raw_line.trim_end_matches('\r');
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        // 1) GCC / Clang / armcc source/caret/gutter continuation lines (`   12 | ...`, `      |   ^~~~`, `      ^~~~`)
        if is_gcc_snippet_or_caret_line(line) || is_pure_caret_underline(trimmed) {
            if let Some(idx) = last_diag_idx {
                out[idx].raw_lines.push(line.to_string());
            }
            continue;
        }

        // 2) Include stack context: `In file included from <path>:<line>[:<col>][,|:]` / `from <path>:<line>:`
        if let Some((is_start, loc)) = parse_include_stack_line(line) {
            if is_start {
                pending_include_stack.clear();
            }
            pending_include_stack.push(loc);
            continue;
        }

        // 3) Function context: `<path>: In function 'main':` or `ld.exe: ...: in function `main':`
        if let Some(func_name) = parse_in_function_context(line) {
            current_in_function = Some(func_name);
            continue;
        }

        // 3b) Keil `armlink` diagnostics (`Error: L6xxxE: ...` / `Warning: L6xxxW: ...` / `.sct(line): error: L6xxxE: ...`)
        if let Some(armlink_parsed) = parse_armlink_line(line) {
            pending_include_stack.clear();
            match armlink_parsed {
                ParsedArmLinkLine::Overflow {
                    code,
                    section,
                    region,
                    overflow_bytes,
                    message,
                    raw_line: raw,
                } => {
                    // Merge `L6407E` aggregate byte count into immediately preceding `L6406E` diagnostic!
                    if code == "L6407E"
                        && let Some(idx) = last_diag_idx
                        && let Some(prev) = out.get_mut(idx)
                        && prev.source == DiagnosticSource::ArmLink
                        && prev.code.as_deref() == Some("L6406E")
                        && let Some(ov) = prev.memory_overflow.as_mut()
                    {
                        if ov.overflow_bytes.is_none() {
                            ov.overflow_bytes = overflow_bytes;
                        }
                        ov.raw_lines.push(raw.clone());
                        prev.raw_lines.push(raw);
                        prev.message = format_memory_overflow_message(ov);
                        continue;
                    }

                    let ov = MemoryOverflowDetail {
                        section,
                        region,
                        overflow_bytes,
                        raw_lines: vec![raw.clone()],
                    };
                    let formatted_msg = if ov.region.is_some() || ov.overflow_bytes.is_some() {
                        format_memory_overflow_message(&ov)
                    } else {
                        message
                    };
                    out.push(BuildDiagnostic {
                        id: *next_id,
                        source: DiagnosticSource::ArmLink,
                        phase: DiagnosticPhase::Link,
                        severity: DiagnosticSeverity::Error,
                        raw_path: None,
                        resolved_path: None,
                        path_exists: false,
                        line: None,
                        column: None,
                        end_line: None,
                        end_column: None,
                        column_unit: ColumnUnit::Char,
                        code: Some(code),
                        message: formatted_msg,
                        in_function: None,
                        include_stack: Vec::new(),
                        related: Vec::new(),
                        memory_overflow: Some(ov),
                        raw_lines: vec![raw],
                    });
                    last_diag_idx = Some(out.len() - 1);
                    *next_id += 1;
                }
                ParsedArmLinkLine::Diagnostic {
                    severity,
                    code,
                    raw_path,
                    line: line_num,
                    column,
                    message,
                    raw_line: raw,
                } => {
                    out.push(BuildDiagnostic {
                        id: *next_id,
                        source: DiagnosticSource::ArmLink,
                        phase: DiagnosticPhase::Link,
                        severity,
                        raw_path,
                        resolved_path: None,
                        path_exists: false,
                        line: line_num,
                        column,
                        end_line: None,
                        end_column: None,
                        column_unit: ColumnUnit::Char,
                        code: Some(code),
                        message,
                        in_function: None,
                        include_stack: Vec::new(),
                        related: Vec::new(),
                        memory_overflow: None,
                        raw_lines: vec![raw],
                    });
                    last_diag_idx = Some(out.len() - 1);
                    *next_id += 1;
                }
            }
            continue;
        }

        // 3c) Keil AC5 (`armcc` / `armasm`) & µVision IDE `<path>(<line>): error/warning: ...` diagnostics
        if let Some(keil_diag) = parse_keil_ac5_or_ide_diagnostic_line(line, hint) {
            let mut include_stack = std::mem::take(&mut pending_include_stack);
            include_stack.extend(keil_diag.extra_include_stack);
            out.push(BuildDiagnostic {
                id: *next_id,
                source: keil_diag.source,
                phase: DiagnosticPhase::Compile,
                severity: keil_diag.severity,
                raw_path: keil_diag.raw_path,
                resolved_path: None,
                path_exists: false,
                line: keil_diag.line,
                column: keil_diag.column,
                end_line: None,
                end_column: None,
                column_unit: ColumnUnit::Char,
                code: keil_diag.code,
                message: keil_diag.message,
                in_function: current_in_function.clone(),
                include_stack,
                related: Vec::new(),
                memory_overflow: None,
                raw_lines: vec![line.to_string()],
            });
            last_diag_idx = Some(out.len() - 1);
            *next_id += 1;
            continue;
        }

        // 4) GNU Linker diagnostics (checked BEFORE generic compiler parser because ld lines can contain `error:` or Windows paths)
        if let Some(link_parsed) = parse_linker_line(line) {
            // Reset compile include stack on linker lines
            pending_include_stack.clear();
            match link_parsed {
                ParsedLinkerLine::Overflow {
                    section,
                    region,
                    overflow_bytes,
                    raw_line: raw,
                } => {
                    // Merge consecutive ld section-fit + overflow-bytes lines for the same region!
                    if let Some(idx) = last_diag_idx
                        && let Some(prev) = out.get_mut(idx)
                        && prev.source == DiagnosticSource::Linker
                        && let Some(ov) = prev.memory_overflow.as_mut()
                        && ov.region.is_some()
                        && ov.region == region
                        && ((ov.overflow_bytes.is_none() && overflow_bytes.is_some())
                            || (ov.section.is_none() && section.is_some()))
                    {
                        if ov.section.is_none() {
                            ov.section = section;
                        }
                        if ov.overflow_bytes.is_none() {
                            ov.overflow_bytes = overflow_bytes;
                        }
                        ov.raw_lines.push(raw.clone());
                        prev.raw_lines.push(raw);
                        prev.message = format_memory_overflow_message(ov);
                        continue;
                    }

                    let ov = MemoryOverflowDetail {
                        section,
                        region,
                        overflow_bytes,
                        raw_lines: vec![raw.clone()],
                    };
                    let message = format_memory_overflow_message(&ov);
                    let diag = BuildDiagnostic {
                        id: *next_id,
                        source: DiagnosticSource::Linker,
                        phase: DiagnosticPhase::Link,
                        severity: DiagnosticSeverity::Error,
                        raw_path: None,
                        resolved_path: None,
                        path_exists: false,
                        line: None,
                        column: None,
                        end_line: None,
                        end_column: None,
                        column_unit: ColumnUnit::Display,
                        code: None,
                        message,
                        in_function: None,
                        include_stack: Vec::new(),
                        related: Vec::new(),
                        memory_overflow: Some(ov),
                        raw_lines: vec![raw],
                    };
                    out.push(diag);
                    last_diag_idx = Some(out.len() - 1);
                    *next_id += 1;
                }
                ParsedLinkerLine::Diagnostic {
                    severity,
                    raw_path,
                    line: line_num,
                    message,
                    related,
                    raw_line: raw,
                } => {
                    let diag = BuildDiagnostic {
                        id: *next_id,
                        source: DiagnosticSource::Linker,
                        phase: DiagnosticPhase::Link,
                        severity,
                        raw_path,
                        resolved_path: None,
                        path_exists: false,
                        line: line_num,
                        column: None,
                        end_line: None,
                        end_column: None,
                        column_unit: ColumnUnit::Display,
                        code: None,
                        message,
                        in_function: current_in_function.clone(),
                        include_stack: Vec::new(),
                        related,
                        memory_overflow: None,
                        raw_lines: vec![raw],
                    };
                    out.push(diag);
                    last_diag_idx = Some(out.len() - 1);
                    *next_id += 1;
                }
            }
            continue;
        }

        // 5) Compiler diagnostic: `<path>:<line>[:<col>]: (fatal error|error|warning|note): <msg>`
        if let Some(parsed) = parse_gcc_diagnostic_line(line) {
            // Attach `note:` to the immediately preceding error/warning diagnostic as related location
            // when it belongs to the same build stream, so multiline error+note groups stay together
            // while remaining individually clickable!
            if parsed.severity == DiagnosticSeverity::Note
                && let Some(idx) = last_diag_idx
                && let Some(parent) = out.get_mut(idx)
                && parent.source.is_compiler_family()
                && parent.severity != DiagnosticSeverity::Note
            {
                parent.raw_lines.push(line.to_string());
                if let Some(raw_path) = parsed.raw_path {
                    parent.related.push(RelatedDiagnosticLocation {
                        raw_path,
                        resolved_path: None,
                        path_exists: false,
                        line: parsed.line,
                        column: parsed.column,
                        column_unit: ColumnUnit::Display,
                        message: format!("note: {}", parsed.message),
                    });
                }
                continue;
            }

            let diag = BuildDiagnostic {
                id: *next_id,
                source: clang_like_source,
                phase: DiagnosticPhase::Compile,
                severity: parsed.severity,
                raw_path: parsed.raw_path,
                resolved_path: None,
                path_exists: false,
                line: parsed.line,
                column: parsed.column,
                end_line: None,
                end_column: None,
                column_unit: ColumnUnit::Display,
                code: parsed.code,
                message: parsed.message,
                in_function: current_in_function.clone(),
                include_stack: std::mem::take(&mut pending_include_stack),
                related: Vec::new(),
                memory_overflow: None,
                raw_lines: vec![line.to_string()],
            };
            out.push(diag);
            last_diag_idx = Some(out.len() - 1);
            *next_id += 1;
            continue;
        }

        // 6) Ninja build system error: `ninja: error: ...`
        if let Some(rest) = trimmed.strip_prefix("ninja: error:") {
            pending_include_stack.clear();
            out.push(BuildDiagnostic {
                id: *next_id,
                source: DiagnosticSource::BuildSystem,
                phase: DiagnosticPhase::Compile,
                severity: DiagnosticSeverity::Error,
                raw_path: None,
                resolved_path: None,
                path_exists: false,
                line: None,
                column: None,
                end_line: None,
                end_column: None,
                column_unit: ColumnUnit::Display,
                code: None,
                message: rest.trim().to_string(),
                in_function: None,
                include_stack: Vec::new(),
                related: Vec::new(),
                memory_overflow: None,
                raw_lines: vec![line.to_string()],
            });
            last_diag_idx = Some(out.len() - 1);
            *next_id += 1;
            continue;
        }

        // 6b) GNU Make build system error (`make: *** ...` / `mingw32-make: *** ...`)
        if let Some(make_msg) = parse_gnu_make_error_line(trimmed) {
            pending_include_stack.clear();
            out.push(BuildDiagnostic {
                id: *next_id,
                source: DiagnosticSource::MakeBuild,
                phase: DiagnosticPhase::Compile,
                severity: DiagnosticSeverity::Error,
                raw_path: None,
                resolved_path: None,
                path_exists: false,
                line: None,
                column: None,
                end_line: None,
                end_column: None,
                column_unit: ColumnUnit::Char,
                code: None,
                message: make_msg,
                in_function: None,
                include_stack: Vec::new(),
                related: Vec::new(),
                memory_overflow: None,
                raw_lines: vec![line.to_string()],
            });
            last_diag_idx = Some(out.len() - 1);
            *next_id += 1;
            continue;
        }

        // 7) Compiler driver fatal error without file/line (`arm-none-eabi-gcc.exe: fatal error: ...`)
        if let Some((sev, msg)) = parse_driver_error_without_location(trimmed) {
            pending_include_stack.clear();
            out.push(BuildDiagnostic {
                id: *next_id,
                source: clang_like_source,
                phase: DiagnosticPhase::Compile,
                severity: sev,
                raw_path: None,
                resolved_path: None,
                path_exists: false,
                line: None,
                column: None,
                end_line: None,
                end_column: None,
                column_unit: ColumnUnit::Display,
                code: None,
                message: msg,
                in_function: None,
                include_stack: Vec::new(),
                related: Vec::new(),
                memory_overflow: None,
                raw_lines: vec![line.to_string()],
            });
            last_diag_idx = Some(out.len() - 1);
            *next_id += 1;
            continue;
        }

        // Reset last_diag_idx on ninja build progress lines like `[1/2] Building C object ...`
        if trimmed.starts_with('[') && trimmed.contains("] ") {
            pending_include_stack.clear();
            current_in_function = None;
            last_diag_idx = None;
        }
    }
}

fn format_memory_overflow_message(ov: &MemoryOverflowDetail) -> String {
    match (&ov.section, &ov.region, ov.overflow_bytes) {
        (Some(sec), Some(reg), Some(bytes)) => crate::tr!(
            "core.diagnostics.memory_overflow_full",
            region = reg,
            bytes = bytes,
            section = sec
        ),
        (None, Some(reg), Some(bytes)) => crate::tr!(
            "core.diagnostics.memory_overflow_region",
            region = reg,
            bytes = bytes
        ),
        (Some(sec), Some(reg), None) => crate::tr!(
            "core.diagnostics.memory_overflow_section",
            section = sec,
            region = reg
        ),
        _ => {
            ov.raw_lines.first().cloned().unwrap_or_else(|| {
                crate::tr!("core.diagnostics.memory_overflow_generic").to_string()
            })
        }
    }
}

struct ParsedGccDiagnostic {
    raw_path: Option<String>,
    line: Option<u32>,
    column: Option<u32>,
    severity: DiagnosticSeverity,
    code: Option<String>,
    message: String,
}

/// Parses `<path>:<line>[:<col>]: (fatal error|error|warning|note): <message> [code]`
/// without ever breaking on Windows drive-letter colons (`C:\`, `E:/`) or spaces/Unicode in paths.
fn parse_gcc_diagnostic_line(line: &str) -> Option<ParsedGccDiagnostic> {
    let bytes = line.as_bytes();
    let start_scan = if starts_with_windows_drive(line) {
        2
    } else {
        0
    };

    let mut pos = start_scan;
    while pos < bytes.len() {
        let Some(rel_colon) = line[pos..].find(':') else {
            break;
        };
        let colon1 = pos + rel_colon;
        let after_colon1 = &line[colon1 + 1..];

        // Parse 1..=7 digit line number right after `colon1`
        let line_digits_len = after_colon1
            .bytes()
            .take_while(|b| b.is_ascii_digit())
            .count();
        if (1..=7).contains(&line_digits_len) {
            let line_str = &after_colon1[..line_digits_len];
            let rest_after_line = &after_colon1[line_digits_len..];

            if let Some(after_line_colon) = rest_after_line.strip_prefix(':') {
                // Case A: `<path>:<line>:<col>: <severity>: <msg>`
                let col_digits_len = after_line_colon
                    .bytes()
                    .take_while(|b| b.is_ascii_digit())
                    .count();
                if (1..=7).contains(&col_digits_len)
                    && let Some(after_col_colon) =
                        after_line_colon[col_digits_len..].strip_prefix(':')
                    && let Some((severity, raw_msg)) = parse_severity_after_colon(after_col_colon)
                {
                    let raw_path = line[..colon1].trim();
                    if !raw_path.is_empty() {
                        let line_num = line_str.parse::<u32>().ok()?;
                        let col_num = after_line_colon[..col_digits_len].parse::<u32>().ok()?;
                        let (message, code) = split_trailing_diagnostic_code(raw_msg);
                        return Some(ParsedGccDiagnostic {
                            raw_path: Some(raw_path.to_string()),
                            line: Some(line_num),
                            column: Some(col_num),
                            severity,
                            code,
                            message,
                        });
                    }
                }

                // Case B: `<path>:<line>: <severity>: <msg>` (no column)
                if let Some((severity, raw_msg)) = parse_severity_after_colon(after_line_colon) {
                    let raw_path = line[..colon1].trim();
                    if !raw_path.is_empty() {
                        let line_num = line_str.parse::<u32>().ok()?;
                        let (message, code) = split_trailing_diagnostic_code(raw_msg);
                        return Some(ParsedGccDiagnostic {
                            raw_path: Some(raw_path.to_string()),
                            line: Some(line_num),
                            column: None,
                            severity,
                            code,
                            message,
                        });
                    }
                }
            }
        }

        pos = colon1 + 1;
    }

    None
}

fn parse_severity_after_colon(s: &str) -> Option<(DiagnosticSeverity, &str)> {
    let trimmed = s.trim_start();
    if let Some(rest) = trimmed.strip_prefix("fatal error:") {
        Some((DiagnosticSeverity::Error, rest.trim()))
    } else if let Some(rest) = trimmed.strip_prefix("error:") {
        Some((DiagnosticSeverity::Error, rest.trim()))
    } else if let Some(rest) = trimmed.strip_prefix("warning:") {
        Some((DiagnosticSeverity::Warning, rest.trim()))
    } else if let Some(rest) = trimmed.strip_prefix("note:") {
        Some((DiagnosticSeverity::Note, rest.trim()))
    } else {
        None
    }
}

/// Extracts trailing GCC warning/error flag like `[-Wunused-variable]` or `[-Werror=return-type]`.
fn split_trailing_diagnostic_code(raw_msg: &str) -> (String, Option<String>) {
    let trimmed = raw_msg.trim();
    if trimmed.ends_with(']')
        && let Some(open) = trimmed.rfind(" [-")
    {
        let code_inner = &trimmed[open + 2..trimmed.len() - 1];
        if !code_inner.is_empty() && !code_inner.contains(' ') {
            return (
                trimmed[..open].trim_end().to_string(),
                Some(code_inner.to_string()),
            );
        }
    }
    (trimmed.to_string(), None)
}

fn is_gcc_snippet_or_caret_line(line: &str) -> bool {
    // GCC 9+ gutter lines: `   12 | int x = ;` or `      |         ^`
    if let Some(bar_idx) = line.find('|') {
        let prefix = &line[..bar_idx];
        if !prefix.is_empty()
            && prefix.len() <= 12
            && prefix
                .bytes()
                .all(|b| b == b' ' || b.is_ascii_digit() || b == b'+')
        {
            return true;
        }
    }
    false
}

fn parse_include_stack_line(line: &str) -> Option<(bool, RelatedDiagnosticLocation)> {
    let trimmed = line.trim();
    let (is_start, rest) = if let Some(r) = trimmed.strip_prefix("In file included from ") {
        (true, r)
    } else if line.starts_with("                 from ") {
        (false, trimmed.strip_prefix("from ")?)
    } else {
        return None;
    };

    let clean = rest.trim().trim_end_matches([',', ':']);
    let (path, line_num, col_num) = split_path_line_optional_col(clean)?;
    Some((
        is_start,
        RelatedDiagnosticLocation {
            raw_path: path.to_string(),
            resolved_path: None,
            path_exists: false,
            line: Some(line_num),
            column: col_num,
            column_unit: ColumnUnit::Display,
            message: crate::tr!("core.diagnostics.included_from_here").to_string(),
        },
    ))
}

fn parse_in_function_context(line: &str) -> Option<String> {
    let trimmed = line.trim();
    for marker in [
        ": In function '",
        ": in function `",
        ": In member function '",
        ": in member function `",
    ] {
        if let Some(idx) = trimmed.find(marker) {
            let after = &trimmed[idx + marker.len()..];
            if let Some(end) = after.find('\'') {
                return Some(after[..end].to_string());
            }
        }
    }
    None
}

enum ParsedLinkerLine {
    Overflow {
        section: Option<String>,
        region: Option<String>,
        overflow_bytes: Option<u64>,
        raw_line: String,
    },
    Diagnostic {
        severity: DiagnosticSeverity,
        raw_path: Option<String>,
        line: Option<u32>,
        message: String,
        related: Vec<RelatedDiagnosticLocation>,
        raw_line: String,
    },
}

fn parse_linker_line(line: &str) -> Option<ParsedLinkerLine> {
    let trimmed = line.trim();

    // Strip leading `...ld.exe: ` / `ld: ` / `...collect2.exe: ` when present
    let (has_ld_prefix, body) = strip_linker_tool_prefix(trimmed);

    // A) RAM/Flash overflow: `<elf> section `.bss' will not fit in region `RAM'`
    if let Some((section, region)) = parse_section_will_not_fit(body) {
        return Some(ParsedLinkerLine::Overflow {
            section: Some(section),
            region: Some(region),
            overflow_bytes: None,
            raw_line: line.to_string(),
        });
    }

    // B) RAM/Flash overflow: `region `RAM' overflowed by 65536 bytes`
    if let Some((region, bytes)) = parse_region_overflowed(body) {
        return Some(ParsedLinkerLine::Overflow {
            section: None,
            region: Some(region),
            overflow_bytes: Some(bytes),
            raw_line: line.to_string(),
        });
    }

    // C) Undefined reference (may have NO `ld.exe:` prefix on continuation line!)
    if body.contains("undefined reference to") {
        let (raw_path, line_num, msg) = parse_linker_source_location_and_msg(body);
        return Some(ParsedLinkerLine::Diagnostic {
            severity: DiagnosticSeverity::Error,
            raw_path,
            line: line_num,
            message: msg,
            related: Vec::new(),
            raw_line: line.to_string(),
        });
    }

    // D) Multiple definition (optionally includes `; <obj>:<path>:<line>: first defined here`)
    if body.contains("multiple definition of") {
        let (primary_part, first_def_part) = match body.split_once("; ") {
            Some((a, b)) => (a, Some(b)),
            None => (body, None),
        };
        let (raw_path, line_num, msg) = parse_linker_source_location_and_msg(primary_part);
        let mut related = Vec::new();
        if let Some(first_def) = first_def_part {
            let (rel_path, rel_line, rel_msg) = parse_linker_source_location_and_msg(first_def);
            if let Some(rp) = rel_path {
                related.push(RelatedDiagnosticLocation {
                    raw_path: rp,
                    resolved_path: None,
                    path_exists: false,
                    line: rel_line,
                    column: None,
                    column_unit: ColumnUnit::Display,
                    message: rel_msg,
                });
            }
        }
        return Some(ParsedLinkerLine::Diagnostic {
            severity: DiagnosticSeverity::Error,
            raw_path,
            line: line_num,
            message: msg,
            related,
            raw_line: line.to_string(),
        });
    }

    // E) Only match remaining linker errors when the line explicitly came from ld/collect2
    if has_ld_prefix {
        // Ignore non-error context lines like `ld.exe: CMakeFiles/.../main.c.obj: in function ...:`
        if body.contains(": in function ") || body.contains(": In function ") {
            return None;
        }
        if body.starts_with("cannot find ") {
            return Some(ParsedLinkerLine::Diagnostic {
                severity: DiagnosticSeverity::Error,
                raw_path: None,
                line: None,
                message: body.to_string(),
                related: Vec::new(),
                raw_line: line.to_string(),
            });
        }
        // Linker script error: `ld.exe:E:/path/stm32f4.ld:25: syntax error`
        let (raw_path, line_num, msg) = parse_linker_source_location_and_msg(body);
        let severity = if body.to_ascii_lowercase().starts_with("warning:") {
            DiagnosticSeverity::Warning
        } else {
            DiagnosticSeverity::Error
        };
        let clean_msg = msg
            .strip_prefix("error:")
            .or_else(|| msg.strip_prefix("warning:"))
            .unwrap_or(&msg)
            .trim()
            .to_string();
        return Some(ParsedLinkerLine::Diagnostic {
            severity,
            raw_path,
            line: line_num,
            message: clean_msg,
            related: Vec::new(),
            raw_line: line.to_string(),
        });
    }

    None
}

/// Strips `<tool>/ld.exe:` / `ld:` / `<tool>/collect2.exe:` prefix without tripping on Windows drive colons.
fn strip_linker_tool_prefix(trimmed: &str) -> (bool, &str) {
    let lower = trimmed.to_ascii_lowercase();
    for tool_marker in [
        "collect2.exe:",
        "collect2:",
        "ld.exe:",
        "ld:",
        "ld.lld.exe:",
        "ld.lld:",
    ] {
        if let Some(idx) = lower.find(tool_marker) {
            // Ensure marker is at start or immediately follows path separator or `-`
            let valid_boundary =
                idx == 0 || matches!(trimmed.as_bytes()[idx - 1], b'/' | b'\\' | b'-' | b' ');
            // Avoid matching inside a message body after `: `
            let before = &trimmed[..idx];
            if valid_boundary && !before.contains(": ") {
                let rest = trimmed[idx + tool_marker.len()..].trim_start();
                return (true, rest);
            }
        }
    }
    (false, trimmed)
}

fn parse_section_will_not_fit(body: &str) -> Option<(String, String)> {
    let lower = body.to_ascii_lowercase();
    let fit_idx = lower.find(" will not fit in region ")?;
    let before = &body[..fit_idx];
    let after = &body[fit_idx + " will not fit in region ".len()..];

    let sec_marker = "section ";
    let sec_idx = before.to_ascii_lowercase().rfind(sec_marker)?;
    let section = extract_quoted_token(&before[sec_idx + sec_marker.len()..])?;
    let region = extract_quoted_token(after)?;
    Some((section, region))
}

fn parse_region_overflowed(body: &str) -> Option<(String, u64)> {
    let lower = body.to_ascii_lowercase();
    let reg_idx = lower.find("region ")?;
    let ov_idx = lower.find(" overflowed by ")?;
    if ov_idx <= reg_idx {
        return None;
    }
    let region = extract_quoted_token(&body[reg_idx + "region ".len()..ov_idx])?;
    let after_ov = body[ov_idx + " overflowed by ".len()..].trim_start();
    let digits: String = after_ov
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    let bytes = digits.parse::<u64>().ok()?;
    Some((region, bytes))
}

fn extract_quoted_token(s: &str) -> Option<String> {
    let trimmed = s.trim();
    if let Some(rest) = trimmed.strip_prefix('`') {
        let end = rest.find('\'')?;
        let tok = rest[..end].trim();
        return (!tok.is_empty()).then(|| tok.to_string());
    }
    if let Some(rest) = trimmed.strip_prefix('\'') {
        let end = rest.find('\'')?;
        let tok = rest[..end].trim();
        return (!tok.is_empty()).then(|| tok.to_string());
    }
    if let Some(rest) = trimmed.strip_prefix('"') {
        let end = rest.find('"')?;
        let tok = rest[..end].trim();
        return (!tok.is_empty()).then(|| tok.to_string());
    }
    let tok = trimmed.split_whitespace().next()?;
    (!tok.is_empty()).then(|| tok.trim_matches(['`', '\'', '"', ',', '.']).to_string())
}

/// Extracts `(raw_path, line, message)` from GNU ld lines such as:
/// - `E:\path with space\main.c:14:(.text.main+0x6): undefined reference to \`foo'`
/// - `E:/path/main.c:14: undefined reference to \`foo'`
/// - `CMakeFiles/app.dir/b.c.obj:E:\path\b.c:5: multiple definition of \`foo'`
/// - `E:/path/stm32f4.ld:25: syntax error`
fn parse_linker_source_location_and_msg(body: &str) -> (Option<String>, Option<u32>, String) {
    // Handle optional object prefix `<something>.obj:` or `<something>.o:` before the real source path
    let candidate = strip_object_file_prefix(body);

    let start_scan = if starts_with_windows_drive(candidate) {
        2
    } else {
        0
    };
    let bytes = candidate.as_bytes();
    let mut pos = start_scan;
    while pos < bytes.len() {
        let Some(rel_colon) = candidate[pos..].find(':') else {
            break;
        };
        let colon1 = pos + rel_colon;
        let after = &candidate[colon1 + 1..];
        let digits_len = after.bytes().take_while(|b| b.is_ascii_digit()).count();
        if (1..=7).contains(&digits_len)
            && let Some(after_line_colon) = after[digits_len..].strip_prefix(':')
        {
            let raw_path = candidate[..colon1].trim();
            if !raw_path.is_empty()
                && !is_object_or_archive_path(raw_path)
                && let Ok(line_num) = after[..digits_len].parse::<u32>()
            {
                // Optional `(.text.main+0x6): ` section offset segment
                let msg_part = if let Some(rest_paren) = after_line_colon.strip_prefix('(') {
                    if let Some(close_idx) = rest_paren.find("):") {
                        rest_paren[close_idx + 2..].trim()
                    } else {
                        after_line_colon.trim()
                    }
                } else {
                    after_line_colon.trim()
                };
                if !msg_part.is_empty() {
                    return (
                        Some(raw_path.to_string()),
                        Some(line_num),
                        msg_part.to_string(),
                    );
                }
            }
        }
        pos = colon1 + 1;
    }

    (None, None, body.trim().to_string())
}

fn strip_object_file_prefix(body: &str) -> &str {
    for ext in [".obj:", ".o:", ".a):"] {
        if let Some(idx) = body.find(ext) {
            let after = body[idx + ext.len()..].trim_start();
            if !after.is_empty() {
                return after;
            }
        }
    }
    body
}

fn is_object_or_archive_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".o")
        || lower.ends_with(".obj")
        || lower.ends_with(".a")
        || lower.ends_with(')')
}

fn parse_driver_error_without_location(trimmed: &str) -> Option<(DiagnosticSeverity, String)> {
    for marker in [": fatal error:", ": error:"] {
        if let Some(idx) = trimmed.find(marker) {
            let prefix = trimmed[..idx].to_ascii_lowercase();
            if prefix.contains("gcc")
                || prefix.contains("g++")
                || prefix.contains("clang")
                || prefix.contains("cc1")
            {
                let msg = trimmed[idx + marker.len()..].trim();
                if !msg.is_empty() {
                    return Some((DiagnosticSeverity::Error, msg.to_string()));
                }
            }
        }
    }
    None
}

/// Checks whether a string begins with a Windows drive prefix like `C:\` or `E:/`.
pub fn starts_with_windows_drive(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/')
}

fn looks_like_file_path(s: &str) -> bool {
    !s.is_empty()
        && (starts_with_windows_drive(s)
            || s.contains('/')
            || s.contains('\\')
            || s.eq_ignore_ascii_case("CMakeLists.txt")
            || s.ends_with(".cmake")
            || s.ends_with(".c")
            || s.ends_with(".h")
            || s.ends_with(".cpp")
            || s.ends_with(".ld"))
}

fn split_path_and_trailing_line(s: &str) -> Option<(&str, u32)> {
    let colon = s.rfind(':')?;
    if colon == 1 && starts_with_windows_drive(s) {
        return None;
    }
    let line_str = &s[colon + 1..];
    if line_str.is_empty() || !line_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let line = line_str.parse::<u32>().ok()?;
    let path = s[..colon].trim();
    if path.is_empty() {
        return None;
    }
    Some((path, line))
}

fn split_path_line_optional_col(s: &str) -> Option<(&str, u32, Option<u32>)> {
    let (left, last_num) = split_path_and_trailing_line(s)?;
    if let Some((path, line_num)) = split_path_and_trailing_line(left) {
        Some((path, line_num, Some(last_num)))
    } else {
        Some((left, last_num, None))
    }
}

/// Resolves a diagnostic raw path against `source_dir` / `build_dir` without splitting Windows drive colons.
///
/// Returns `(resolved_path, exists_on_disk)`.
pub fn resolve_diagnostic_path<F>(
    raw_path: &str,
    phase: DiagnosticPhase,
    source_dir: &Path,
    build_dir: &Path,
    exists: &mut F,
) -> (PathBuf, bool)
where
    F: FnMut(&Path) -> bool,
{
    resolve_diagnostic_path_multi(raw_path, phase, source_dir, source_dir, build_dir, exists)
}

fn resolve_diagnostic_path_multi<F>(
    raw_path: &str,
    phase: DiagnosticPhase,
    workspace_root: &Path,
    project_dir: &Path,
    build_dir: &Path,
    exists: &mut F,
) -> (PathBuf, bool)
where
    F: FnMut(&Path) -> bool,
{
    let unquoted = raw_path.trim().trim_matches('"');
    let is_abs = starts_with_windows_drive(unquoted)
        || unquoted.starts_with("\\\\")
        || Path::new(unquoted).is_absolute();

    if is_abs {
        let normalized = normalize_lexical_path(Path::new(unquoted));
        let found = exists(&normalized);
        return (normalized, found);
    }

    let bases: [&Path; 3] = match phase {
        DiagnosticPhase::Configure => [project_dir, workspace_root, build_dir],
        DiagnosticPhase::Compile | DiagnosticPhase::Link => {
            if project_dir != workspace_root {
                // Keil `.uvprojx` in subdirectory (e.g. `MDK-ARM/`) emits paths relative to `MDK-ARM/`
                [project_dir, build_dir, workspace_root]
            } else {
                [build_dir, project_dir, workspace_root]
            }
        }
    };

    let mut first_candidate = None;
    for base in bases {
        let cand = normalize_lexical_path(&base.join(unquoted));
        if exists(&cand) {
            return (cand, true);
        }
        if first_candidate.is_none() {
            first_candidate = Some(cand);
        }
    }
    (
        first_candidate.unwrap_or_else(|| PathBuf::from(unquoted)),
        false,
    )
}

fn is_pure_caret_underline(trimmed: &str) -> bool {
    !trimmed.is_empty()
        && trimmed.contains('^')
        && trimmed.bytes().all(|b| matches!(b, b'^' | b'~' | b' '))
}

fn parse_gnu_make_error_line(trimmed: &str) -> Option<String> {
    let lower = trimmed.to_ascii_lowercase();
    if (lower.starts_with("make:")
        || lower.starts_with("make[")
        || lower.starts_with("mingw32-make:")
        || lower.starts_with("mingw32-make[")
        || lower.starts_with("gmake:"))
        && let Some(star_idx) = trimmed.find("***")
    {
        let msg = trimmed[star_idx + 3..].trim();
        // Ignore generic `*** [Makefile:42: all] Error 1` when specific compile errors exist? Still useful if sole error;
        // skip `Waiting for unfinished jobs` noise.
        if !msg.is_empty()
            && !msg
                .to_ascii_lowercase()
                .contains("waiting for unfinished jobs")
        {
            return Some(msg.to_string());
        }
    }
    None
}

struct ParsedKeilCompileDiag {
    source: DiagnosticSource,
    severity: DiagnosticSeverity,
    raw_path: Option<String>,
    line: Option<u32>,
    column: Option<u32>,
    code: Option<String>,
    message: String,
    extra_include_stack: Vec<RelatedDiagnosticLocation>,
}

/// Parses Keil AC5 (`armcc` / `armasm`) and µVision IDE diagnostic formats (§3.2.1 #3):
/// 1. `"<path>", line <line> [(column <col>)]: (Error|Warning|Fatal error|Remark):  #<code_id>: <msg>`
/// 2. `"<path>", line <line>: Error: A<digits>E: <msg>` (`armasm`)
/// 3. `<path>(<line>[,<col>]): (error|warning|fatal error|note): [#<code_id>: | A<digits>E: ]<msg>`
/// 4. Single-line µVision AC6 header-chain format:
///    `<src>(<line>): warning: In file included from...<hdr>(<line>): error: <msg>`
/// 5. Driver-level `Fatal error: #5: ...` / `Error: C4065E: ...` without file prefix.
fn parse_keil_ac5_or_ide_diagnostic_line(
    line: &str,
    hint: DiagnosticToolchainHint,
) -> Option<ParsedKeilCompileDiag> {
    let trimmed = line.trim();

    // Case 1: `"<path>", line <line> [(column <col>)]: <Severity>: ...`
    if let Some(after_quote) = trimmed.strip_prefix('"')
        && let Some(close_q) = after_quote.find("\", line ")
    {
        let raw_path = after_quote[..close_q].trim();
        let after_line_kw = &after_quote[close_q + "\", line ".len()..];
        let digits_len = after_line_kw
            .bytes()
            .take_while(|b| b.is_ascii_digit())
            .count();
        if (1..=7).contains(&digits_len) {
            let line_num = after_line_kw[..digits_len].parse::<u32>().ok()?;
            let mut rest = after_line_kw[digits_len..].trim_start();
            let mut col_num = None;
            if let Some(col_rest) = rest.strip_prefix("(column ")
                && let Some(close_p) = col_rest.find(')')
            {
                col_num = col_rest[..close_p].trim().parse::<u32>().ok();
                rest = col_rest[close_p + 1..].trim_start();
            }
            if let Some(after_colon) = rest.strip_prefix(':')
                && let Some((severity, body)) = parse_keil_severity_prefix(after_colon)
            {
                let (code, message) = extract_keil_diagnostic_code(body);
                return Some(ParsedKeilCompileDiag {
                    source: DiagnosticSource::KeilAc5,
                    severity,
                    raw_path: (!raw_path.is_empty()).then(|| raw_path.to_string()),
                    line: Some(line_num),
                    column: col_num,
                    code,
                    message,
                    extra_include_stack: Vec::new(),
                });
            }
        }
    }

    // Case 2: `<path>(<line>[,<col>]): <severity>: ...` (µVision IDE output for AC5 & AC6)
    if let Some((mut raw_path, mut line_num, mut col_num, mut severity, mut body)) =
        split_ide_paren_diagnostic_segment(trimmed)
    {
        let mut extra_include_stack = Vec::new();
        // Unwrap µVision AC6 single-line `In file included from...<hdr>(<line>): <sev>: <msg>` chains
        while let Some(inner_tail) = strip_uv4_in_file_included_prefix(body) {
            if let Some((in_path, in_line, in_col, in_sev, in_body)) =
                split_ide_paren_diagnostic_segment(inner_tail)
            {
                extra_include_stack.push(RelatedDiagnosticLocation {
                    raw_path,
                    resolved_path: None,
                    path_exists: false,
                    line: Some(line_num),
                    column: col_num,
                    column_unit: ColumnUnit::Char,
                    message: crate::tr!("core.diagnostics.included_from_here").to_string(),
                });
                raw_path = in_path;
                line_num = in_line;
                col_num = in_col;
                severity = in_sev;
                body = in_body;
                continue;
            }
            if let Some(gcc_inner) = parse_gcc_diagnostic_line(inner_tail)
                && let Some(in_path) = gcc_inner.raw_path
                && let Some(in_line) = gcc_inner.line
            {
                extra_include_stack.push(RelatedDiagnosticLocation {
                    raw_path,
                    resolved_path: None,
                    path_exists: false,
                    line: Some(line_num),
                    column: col_num,
                    column_unit: ColumnUnit::Char,
                    message: crate::tr!("core.diagnostics.included_from_here").to_string(),
                });
                let source = if hint == DiagnosticToolchainHint::KeilAc5 {
                    DiagnosticSource::KeilAc5
                } else {
                    DiagnosticSource::KeilAc6
                };
                return Some(ParsedKeilCompileDiag {
                    source,
                    severity: gcc_inner.severity,
                    raw_path: Some(in_path),
                    line: Some(in_line),
                    column: gcc_inner.column,
                    code: gcc_inner.code,
                    message: gcc_inner.message,
                    extra_include_stack,
                });
            }
            break;
        }

        let (code, message) = extract_keil_diagnostic_code(body);
        let is_ac5_code = code
            .as_deref()
            .is_some_and(|c| c.starts_with('#') || is_armcc_or_armasm_code(c));
        let is_clang_flag = code.as_deref().is_some_and(|c| c.starts_with('-'));
        let source = if is_ac5_code || hint == DiagnosticToolchainHint::KeilAc5 {
            DiagnosticSource::KeilAc5
        } else if is_clang_flag
            || !extra_include_stack.is_empty()
            || hint == DiagnosticToolchainHint::KeilAc6
        {
            DiagnosticSource::KeilAc6
        } else {
            DiagnosticSource::KeilAc5
        };
        return Some(ParsedKeilCompileDiag {
            source,
            severity,
            raw_path: Some(raw_path),
            line: Some(line_num),
            column: col_num,
            code,
            message,
            extra_include_stack,
        });
    }

    // Case 3: Location-less AC5 `Fatal error: #...` / `Error: C4065E: ...`
    if let Some((severity, body)) = parse_keil_severity_prefix(trimmed) {
        let (code, message) = extract_keil_diagnostic_code(body);
        if code
            .as_deref()
            .is_some_and(|c| c.starts_with('#') || is_armcc_or_armasm_code(c))
        {
            return Some(ParsedKeilCompileDiag {
                source: DiagnosticSource::KeilAc5,
                severity,
                raw_path: None,
                line: None,
                column: None,
                code,
                message,
                extra_include_stack: Vec::new(),
            });
        }
    }

    None
}

fn split_ide_paren_diagnostic_segment(
    s: &str,
) -> Option<(String, u32, Option<u32>, DiagnosticSeverity, &str)> {
    let mut search_from = 0usize;
    while let Some(rel) = s[search_from..].find("): ") {
        let colon_sep = search_from + rel + 1;
        let loc_head = &s[..colon_sep];
        let after_colon = &s[colon_sep + 1..];
        if let Some((raw_path, line_num, col_num)) = parse_ide_path_and_paren_coords(loc_head)
            && let Some((severity, body)) = parse_keil_severity_prefix(after_colon)
        {
            return Some((raw_path, line_num, col_num, severity, body));
        }
        search_from = colon_sep + 2;
    }
    None
}

fn strip_uv4_in_file_included_prefix(body: &str) -> Option<&str> {
    let trimmed = body.trim_start();
    let prefix = "in file included from";
    if !trimmed
        .get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
    {
        return None;
    }
    let after = &trimmed[prefix.len()..];
    // µVision glues `In file included from...` (exactly 3 ellipsis dots) right onto `./Core/Inc\foo.h(24):`;
    // strip at most 3 dots so a leading `./` or `..\` on the inner path remains intact!
    let after = if let Some(rest) = after.strip_prefix("...") {
        rest
    } else if let Some(rest) = after.strip_prefix(':') {
        rest
    } else {
        after
    };
    let clean = after.trim_start();
    (!clean.is_empty()).then_some(clean)
}

fn parse_ide_path_and_paren_coords(loc_head: &str) -> Option<(String, u32, Option<u32>)> {
    let trimmed = loc_head.trim();
    let without_close = trimmed.strip_suffix(')')?;
    let open = without_close.rfind('(')?;
    let path = without_close[..open].trim().trim_matches('"');
    if path.is_empty() {
        return None;
    }
    let coords = without_close[open + 1..].trim();
    if let Some((l_str, c_str)) = coords.split_once(',') {
        let line_num = l_str.trim().parse::<u32>().ok()?;
        let col_num = c_str.trim().parse::<u32>().ok()?;
        Some((path.to_string(), line_num, Some(col_num)))
    } else {
        let line_num = coords.parse::<u32>().ok()?;
        Some((path.to_string(), line_num, None))
    }
}

fn parse_keil_severity_prefix(s: &str) -> Option<(DiagnosticSeverity, &str)> {
    let trimmed = s.trim_start();
    let lower = trimmed.to_ascii_lowercase();
    for (prefix, sev) in [
        ("fatal error:", DiagnosticSeverity::Error),
        ("error:", DiagnosticSeverity::Error),
        ("warning:", DiagnosticSeverity::Warning),
        ("remark:", DiagnosticSeverity::Note),
        ("note:", DiagnosticSeverity::Note),
    ] {
        if lower.starts_with(prefix) {
            return Some((sev, trimmed[prefix.len()..].trim_start()));
        }
    }
    None
}

fn extract_keil_diagnostic_code(body: &str) -> (Option<String>, String) {
    let trimmed = body.trim();
    // AC5 `#20: ...` or `#177-D: ...` or `#C4065E: ...`
    if trimmed.starts_with('#')
        && let Some(colon) = trimmed.find(':')
    {
        let code_tok = trimmed[..colon].trim();
        if code_tok.len() >= 2
            && code_tok[1..]
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return (
                Some(code_tok.to_string()),
                trimmed[colon + 1..].trim().to_string(),
            );
        }
    }
    // `armasm` `A1163E: ...` / `A1581W: ...` and `armcc` driver `C4065E: ...`
    if let Some(colon) = trimmed.find(':') {
        let code_tok = trimmed[..colon].trim();
        if is_armcc_or_armasm_code(code_tok) {
            return (
                Some(code_tok.to_string()),
                trimmed[colon + 1..].trim().to_string(),
            );
        }
    }
    let (msg, trailing_code) = split_trailing_diagnostic_code(trimmed);
    (trailing_code, msg)
}

fn is_armcc_or_armasm_code(tok: &str) -> bool {
    let b = tok.as_bytes();
    b.len() == 6
        && matches!(b[0], b'A' | b'C')
        && b[1..5].iter().all(|c| c.is_ascii_digit())
        && matches!(b[5], b'E' | b'W' | b'U')
}

enum ParsedArmLinkLine {
    Overflow {
        code: String,
        section: Option<String>,
        region: Option<String>,
        overflow_bytes: Option<u64>,
        message: String,
        raw_line: String,
    },
    Diagnostic {
        severity: DiagnosticSeverity,
        code: String,
        raw_path: Option<String>,
        line: Option<u32>,
        column: Option<u32>,
        message: String,
        raw_line: String,
    },
}

/// Parses Keil `armlink` diagnostics (`Error: L6xxxE: ...` / `Warning: L6xxxW: ...` / `.sct(line): error: L6xxxE: ...`),
/// including `L6406E` / `L6407E` / `L6220E` Flash & RAM execution-region overflow extraction (§3.2.1 #3).
fn parse_armlink_line(line: &str) -> Option<ParsedArmLinkLine> {
    let trimmed = line.trim();
    let lower = trimmed.to_ascii_lowercase();

    // Find `(fatal error|error|warning): l6` case-insensitively
    let mut match_found: Option<(usize, DiagnosticSeverity, usize)> = None;
    for (marker, sev) in [
        ("fatal error:", DiagnosticSeverity::Error),
        ("error:", DiagnosticSeverity::Error),
        ("warning:", DiagnosticSeverity::Warning),
    ] {
        let mut search_from = 0usize;
        while let Some(rel) = lower[search_from..].find(marker) {
            let pos = search_from + rel;
            let valid_start = pos == 0 || matches!(trimmed.as_bytes()[pos - 1], b' ' | b':');
            if valid_start {
                let after = trimmed[pos + marker.len()..].trim_start();
                if is_armlink_code_prefix(after) {
                    match_found = Some((pos, sev, pos + marker.len()));
                    break;
                }
            }
            search_from = pos + marker.len();
        }
        if match_found.is_some() {
            break;
        }
    }

    let (sev_pos, severity, after_sev_pos) = match_found?;
    let after_sev = trimmed[after_sev_pos..].trim_start();
    let code_colon = after_sev.find(':')?;
    let code = after_sev[..code_colon].trim().to_ascii_uppercase();
    let message = after_sev[code_colon + 1..].trim().to_string();

    // Optional prefix before `Error: L6xxxE:` (could be `.\Objects\Demo.axf:` or `.\Demo.sct(12):` or `"Demo.sct", line 12:`)
    let prefix = trimmed[..sev_pos].trim().trim_end_matches(':').trim();
    let (raw_path, line_num, col_num) = parse_armlink_optional_sct_location(prefix);

    // Memory overflow extraction for L6406E / L6407E / L6220E
    if severity == DiagnosticSeverity::Error {
        if code == "L6406E" {
            // `No space in execution regions with .ANY selector matching main.o(.bss).`
            let section = extract_last_paren_token(&message);
            return Some(ParsedArmLinkLine::Overflow {
                code,
                section,
                region: Some(".ANY".to_string()),
                overflow_bytes: None,
                message,
                raw_line: line.to_string(),
            });
        }
        if code == "L6407E" {
            // `Sections of aggregate size 0x8000 bytes could not fit into .ANY selector(s).`
            let overflow_bytes = extract_bytes_before_keyword(&message, " bytes");
            return Some(ParsedArmLinkLine::Overflow {
                code,
                section: None,
                region: Some(".ANY".to_string()),
                overflow_bytes,
                message,
                raw_line: line.to_string(),
            });
        }
        if code == "L6220E" {
            // `Execution region RW_IRAM1 size (24576 bytes) exceeds limit (20480 bytes)...`
            if let Some((region, overflow_bytes)) = parse_armlink_l6220e_overflow(&message) {
                return Some(ParsedArmLinkLine::Overflow {
                    code,
                    section: None,
                    region: Some(region),
                    overflow_bytes: Some(overflow_bytes),
                    message,
                    raw_line: line.to_string(),
                });
            }
        }
    }

    Some(ParsedArmLinkLine::Diagnostic {
        severity,
        code,
        raw_path,
        line: line_num,
        column: col_num,
        message,
        raw_line: line.to_string(),
    })
}

fn is_armlink_code_prefix(s: &str) -> bool {
    let Some(colon) = s.find(':') else {
        return false;
    };
    let tok = s[..colon].trim().as_bytes();
    tok.len() == 6
        && matches!(tok[0], b'L' | b'l')
        && tok[1] == b'6'
        && tok[2..5].iter().all(|c| c.is_ascii_digit())
        && matches!(tok[5], b'E' | b'W' | b'e' | b'w' | b'U' | b'u')
}

fn parse_armlink_optional_sct_location(prefix: &str) -> (Option<String>, Option<u32>, Option<u32>) {
    if prefix.is_empty() {
        return (None, None, None);
    }
    // `"<path>.sct", line 12 (column 5)`
    if let Some(after_q) = prefix.strip_prefix('"')
        && let Some(close_q) = after_q.find("\", line ")
    {
        let p = after_q[..close_q].trim();
        let rest = &after_q[close_q + "\", line ".len()..];
        let d_len = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
        if d_len > 0
            && let Ok(ln) = rest[..d_len].parse::<u32>()
        {
            let mut col = None;
            let after_ln = rest[d_len..].trim();
            if let Some(c_rest) = after_ln.strip_prefix("(column ")
                && let Some(cp) = c_rest.find(')')
            {
                col = c_rest[..cp].trim().parse::<u32>().ok();
            }
            if !is_binary_output_path(p) {
                return (Some(p.to_string()), Some(ln), col);
            }
        }
    }
    // `<path>.sct(12)` or `<path>.sct(12,5)`
    if let Some((p, ln, col)) = parse_ide_path_and_paren_coords(prefix)
        && !is_binary_output_path(&p)
    {
        return (Some(p), Some(ln), col);
    }
    // `<path>.sct:12`
    if let Some((p, ln, col)) = split_path_line_optional_col(prefix)
        && !is_binary_output_path(p)
    {
        return (Some(p.to_string()), Some(ln), col);
    }
    (None, None, None)
}

fn is_binary_output_path(path: &str) -> bool {
    let lower = path.trim().trim_matches('"').to_ascii_lowercase();
    lower.ends_with(".axf")
        || lower.ends_with(".elf")
        || lower.ends_with(".out")
        || lower.ends_with(".lib")
        || lower.ends_with(".o")
        || lower.ends_with(".obj")
}

fn extract_last_paren_token(msg: &str) -> Option<String> {
    let trimmed = msg.trim_end_matches('.');
    let close = trimmed.rfind(')')?;
    let open = trimmed[..close].rfind('(')?;
    let inner = trimmed[open + 1..close].trim();
    (!inner.is_empty()).then(|| inner.to_string())
}

fn extract_bytes_before_keyword(msg: &str, keyword: &str) -> Option<u64> {
    let lower = msg.to_ascii_lowercase();
    let kw_idx = lower.find(&keyword.to_ascii_lowercase())?;
    let before = msg[..kw_idx].trim_end();
    let tok = before.split_whitespace().last()?;
    if let Some(hex) = tok.strip_prefix("0x").or_else(|| tok.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16).ok()
    } else {
        tok.parse::<u64>().ok()
    }
}

fn parse_armlink_l6220e_overflow(msg: &str) -> Option<(String, u64)> {
    // `Execution region RW_IRAM1 size (24576 bytes) exceeds limit (20480 bytes)...`
    let rest = msg.strip_prefix("Execution region ")?;
    let size_idx = rest.find(" size (")?;
    let region = rest[..size_idx].trim().to_string();
    let after_size = &rest[size_idx + " size (".len()..];
    let size_end = after_size.find(" bytes)")?;
    let actual = parse_u64_hex_or_dec(after_size[..size_end].trim())?;
    let limit_marker = "exceeds limit (";
    let lim_idx = after_size.find(limit_marker)?;
    let after_lim = &after_size[lim_idx + limit_marker.len()..];
    let lim_end = after_lim.find(" bytes)")?;
    let limit = parse_u64_hex_or_dec(after_lim[..lim_end].trim())?;
    Some((region, actual.saturating_sub(limit)))
}

fn parse_u64_hex_or_dec(s: &str) -> Option<u64> {
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16).ok()
    } else {
        s.parse::<u64>().ok()
    }
}

/// Lexically normalizes `.` and `..` segments and strips Windows `\\?\` verbatim prefixes without filesystem I/O.
pub fn normalize_lexical_path(path: &Path) -> PathBuf {
    let cleaned = strip_windows_verbatim_prefix(path);
    let mut out = PathBuf::new();
    let mut normal_depth = 0usize;

    for comp in cleaned.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if normal_depth > 0 {
                    out.pop();
                    normal_depth -= 1;
                } else {
                    out.push("..");
                }
            }
            Component::Normal(part) => {
                out.push(part);
                normal_depth += 1;
            }
        }
    }

    out
}

/// Converts a 1-based diagnostic column on `line_text` into a 0-based Unicode `char` index
/// matching `gpui_base::input::Position.character`.
pub fn diagnostic_column_to_char_index(
    line_text: &str,
    column_1based: u32,
    unit: ColumnUnit,
) -> usize {
    let target = column_1based.saturating_sub(1) as usize;
    match unit {
        ColumnUnit::Char => target.min(line_text.chars().count()),
        ColumnUnit::Byte => {
            let clamped = target.min(line_text.len());
            let mut byte_idx = clamped;
            while byte_idx > 0 && !line_text.is_char_boundary(byte_idx) {
                byte_idx -= 1;
            }
            line_text[..byte_idx].chars().count()
        }
        ColumnUnit::Display => {
            let mut vis_col = 0usize;
            for (char_idx, ch) in line_text.chars().enumerate() {
                if vis_col >= target {
                    return char_idx;
                }
                if ch == '\t' {
                    vis_col = ((vis_col / 8) + 1) * 8;
                } else {
                    vis_col += char_display_width(ch);
                }
            }
            line_text.chars().count()
        }
    }
}

/// Minimal Unicode display width matching GCC's `-fdiagnostics-column-unit=display` for
/// ASCII, combining marks (0), CJK/Fullwidth/Kana/Hangul (2), and common emoji (2).
pub(crate) fn char_display_width(ch: char) -> usize {
    let cp = ch as u32;
    if cp < 0x20 || (0x7F..0xA0).contains(&cp) {
        return 0;
    }
    if cp < 0x7F {
        return 1;
    }
    // Zero-width combining marks, variation selectors, and joiners
    if matches!(
        cp,
        0x0300..=0x036F
            | 0x1AB0..=0x1AFF
            | 0x1DC0..=0x1DFF
            | 0x200B..=0x200F
            | 0x20D0..=0x20FF
            | 0xFE00..=0xFE0F
            | 0xFE20..=0xFE2F
            | 0xE0100..=0xE01EF
    ) {
        return 0;
    }
    // East Asian Wide / Fullwidth & common double-width Emoji blocks
    if matches!(
        cp,
        0x1100..=0x115F
            | 0x231A..=0x231B
            | 0x2329..=0x232A
            | 0x23E9..=0x23EC
            | 0x23F0
            | 0x23F3
            | 0x25FD..=0x25FE
            | 0x2614..=0x2615
            | 0x2648..=0x2653
            | 0x267F
            | 0x2693
            | 0x26A1
            | 0x26AA..=0x26AB
            | 0x26BD..=0x26BE
            | 0x26C4..=0x26C5
            | 0x26CE
            | 0x26D4
            | 0x26EA
            | 0x26F2..=0x26F3
            | 0x26F5
            | 0x26FA
            | 0x26FD
            | 0x2705
            | 0x270A..=0x270B
            | 0x2728
            | 0x274C
            | 0x274E
            | 0x2753..=0x2755
            | 0x2757
            | 0x2795..=0x2797
            | 0x27B0
            | 0x27BF
            | 0x2B1B..=0x2B1C
            | 0x2B50
            | 0x2B55
            | 0x2E80..=0x303E
            | 0x3040..=0x33FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0xA4CF
            | 0xA960..=0xA97F
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFE10..=0xFE19
            | 0xFE30..=0xFE6F
            | 0xFF01..=0xFF60
            | 0xFFE0..=0xFFE6
            | 0x1F004
            | 0x1F0CF
            | 0x1F18E
            | 0x1F191..=0x1F19A
            | 0x1F200..=0x1F2FF
            | 0x1F300..=0x1F64F
            | 0x1F680..=0x1F6FF
            | 0x1F7E0..=0x1F7EB
            | 0x1F900..=0x1F9FF
            | 0x1FA70..=0x1FAFF
            | 0x20000..=0x3FFFD
    ) {
        return 2;
    }
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_gcc_windows_drive_chinese_space_multiline_and_include_stack() {
        let stderr = concat!(
            "In file included from E:\\中文 工程\\My App\\inc\\sensor.h:3,\n",
            "                 from E:\\中文 工程\\My App\\src\\main.c:1:\n",
            "E:\\中文 工程\\My App\\inc\\sensor.h: In function 'read_sensor':\n",
            "E:\\中文 工程\\My App\\inc\\sensor.h:18:20: error: 'undeclared_a' undeclared (first use in this function)\n",
            "   18 | /* 中文 */ int x = undeclared_a;\n",
            "      |                    ^~~~~~~~~~~~\n",
            "E:\\中文 工程\\My App\\inc\\sensor.h:18:20: note: each undeclared identifier is reported only once\n",
            "../src/main.c:9:9: warning: unused variable 'tmp' [-Wunused-variable]\n",
            "    9 |     int tmp = 0;\n",
            "      |         ^~~\n",
        );

        let mut col = parse_build_diagnostics("", "", false, "", stderr, true);
        assert!(!col.has_unrecognized_failure_output);
        assert_eq!(col.items.len(), 2);

        let d0 = &col.items[0];
        assert_eq!(d0.source, DiagnosticSource::Compiler);
        assert_eq!(d0.phase, DiagnosticPhase::Compile);
        assert_eq!(d0.severity, DiagnosticSeverity::Error);
        assert_eq!(
            d0.raw_path.as_deref(),
            Some(r"E:\中文 工程\My App\inc\sensor.h")
        );
        assert_eq!(d0.line, Some(18));
        assert_eq!(d0.column, Some(20));
        assert_eq!(d0.in_function.as_deref(), Some("read_sensor"));
        assert_eq!(d0.include_stack.len(), 2);
        assert_eq!(d0.include_stack[1].line, Some(1));
        assert_eq!(d0.related.len(), 1);
        assert!(d0.related[0].message.contains("reported only once"));
        assert!(d0.raw_lines.len() >= 4);

        let d1 = &col.items[1];
        assert_eq!(d1.severity, DiagnosticSeverity::Warning);
        assert_eq!(d1.raw_path.as_deref(), Some("../src/main.c"));
        assert_eq!(d1.line, Some(9));
        assert_eq!(d1.column, Some(9));
        assert_eq!(d1.code.as_deref(), Some("-Wunused-variable"));

        let src_dir = PathBuf::from(r"E:\中文 工程\My App");
        let bld_dir = src_dir.join("build").join("debug");
        col.resolve_paths(&src_dir, &bld_dir, |p| {
            let s = p.to_string_lossy();
            s.ends_with("sensor.h") || s.ends_with("main.c")
        });
        assert!(col.items[0].is_navigable());
        assert_eq!(
            col.items[0].resolved_path.as_deref(),
            Some(Path::new(r"E:\中文 工程\My App\inc\sensor.h"))
        );
        // `../src/main.c` from `build/debug` resolves to `build/src/main.c` first, or falls back to source_dir
        assert!(col.items[1].is_navigable());
    }

    #[test]
    fn parses_cmake_configure_multiline_error_and_call_stack() {
        let stderr = concat!(
            "CMake Error at E:/工作区 空格/cmake/arm-none-eabi.cmake:14 (message):\n",
            "  arm-none-eabi-gcc not found\n",
            "  Check toolchain path.\n",
            "Call Stack (most recent call first):\n",
            "  CMakeLists.txt:4 (include)\n",
            "\n",
            "-- Configuring incomplete, errors occurred!\n",
        );

        let mut col = parse_build_diagnostics("", stderr, true, "", "", false);
        assert!(!col.has_unrecognized_failure_output);
        assert_eq!(col.items.len(), 1);
        let d = &col.items[0];
        assert_eq!(d.source, DiagnosticSource::CmakeConfigure);
        assert_eq!(d.phase, DiagnosticPhase::Configure);
        assert_eq!(d.severity, DiagnosticSeverity::Error);
        assert_eq!(
            d.raw_path.as_deref(),
            Some("E:/工作区 空格/cmake/arm-none-eabi.cmake")
        );
        assert_eq!(d.line, Some(14));
        assert!(d.message.contains("arm-none-eabi-gcc not found"));
        assert_eq!(d.related.len(), 1);
        assert_eq!(d.related[0].raw_path, "CMakeLists.txt");
        assert_eq!(d.related[0].line, Some(4));

        let src = PathBuf::from(r"E:\工作区 空格");
        let bld = src.join("build");
        col.resolve_paths(&src, &bld, |_| true);
        assert_eq!(
            col.items[0].related[0].resolved_path.as_deref(),
            Some(src.join("CMakeLists.txt").as_path())
        );
    }

    #[test]
    fn parses_linker_undefined_ref_multiple_def_and_ram_flash_overflow() {
        let stderr = concat!(
            "E:/Toolchains/Arm GNU Toolchain arm-none-eabi/bin/../lib/gcc/arm-none-eabi/15.3.1/../../../../arm-none-eabi/bin/ld.exe: CMakeFiles/pinara_minimal.elf.dir/main.c.obj: in function `main':\n",
            "E:\\中文 目录\\stm32 demo\\main.c:14:(.text.main+0x6): undefined reference to `missing_fn'\n",
            "E:/Toolchains/Arm GNU Toolchain arm-none-eabi/bin/ld.exe: pinara_minimal.elf section `.bss' will not fit in region `RAM'\n",
            "E:/Toolchains/Arm GNU Toolchain arm-none-eabi/bin/ld.exe: region `RAM' overflowed by 65536 bytes\n",
            "E:/Toolchains/Arm GNU Toolchain arm-none-eabi/bin/ld.exe: CMakeFiles/app.dir/b.c.obj:E:\\中文 目录\\stm32 demo\\b.c:5: multiple definition of `dup_sym'; CMakeFiles/app.dir/a.c.obj:E:\\中文 目录\\stm32 demo\\a.c:3: first defined here\n",
            "collect2.exe: error: ld returned 1 exit status\n",
        );

        let col = parse_build_diagnostics("", "", false, "", stderr, true);
        assert!(!col.has_unrecognized_failure_output);
        // Generic `collect2.exe: ld returned 1` should be deduplicated because 3 specific link errors exist
        assert_eq!(col.items.len(), 3);

        // 1) Undefined reference with Windows drive + Chinese + space path
        let u = &col.items[0];
        assert_eq!(u.source, DiagnosticSource::Linker);
        assert_eq!(u.phase, DiagnosticPhase::Link);
        assert_eq!(
            u.raw_path.as_deref(),
            Some(r"E:\中文 目录\stm32 demo\main.c")
        );
        assert_eq!(u.line, Some(14));
        assert!(u.message.contains("undefined reference to `missing_fn'"));

        // 2) Merged RAM overflow preserving raw section, region, bytes, and exact linker output
        let ov = &col.items[1];
        assert_eq!(ov.phase, DiagnosticPhase::Link);
        let detail = ov.memory_overflow.as_ref().expect("overflow detail");
        assert_eq!(detail.section.as_deref(), Some(".bss"));
        assert_eq!(detail.region.as_deref(), Some("RAM"));
        assert_eq!(detail.overflow_bytes, Some(65536));
        assert_eq!(detail.raw_lines.len(), 2);
        assert!(detail.raw_lines[0].contains("`.bss'"));
        assert!(detail.raw_lines[1].contains("65536 bytes"));

        // 3) Multiple definition with `first defined here` related location
        let md = &col.items[2];
        assert_eq!(md.raw_path.as_deref(), Some(r"E:\中文 目录\stm32 demo\b.c"));
        assert_eq!(md.line, Some(5));
        assert_eq!(md.related.len(), 1);
        assert_eq!(md.related[0].raw_path, r"E:\中文 目录\stm32 demo\a.c");
        assert_eq!(md.related[0].line, Some(3));
    }

    #[test]
    fn flags_unrecognized_failure_output_instead_of_hiding_errors() {
        let col =
            parse_build_diagnostics("", "", false, "", "some opaque custom script failure", true);
        assert!(col.is_empty());
        assert!(col.has_unrecognized_failure_output);

        // Generic collect2-only failure also triggers unrecognized warning so user checks raw Build Output
        let col2 = parse_build_diagnostics(
            "",
            "",
            false,
            "",
            "collect2.exe: error: ld returned 1 exit status\n",
            true,
        );
        assert_eq!(col2.items.len(), 1);
        assert!(col2.has_unrecognized_failure_output);
    }

    #[test]
    fn converts_gcc_display_columns_across_cjk_emoji_and_tabs() {
        // Verified directly against arm-none-eabi-gcc 15.3.1 output:
        // line 1: `/* 中文 */ int x = undeclared_a;` -> GCC col 20
        let l1 = "/* 中文 */ int x = undeclared_a;";
        let idx1 = diagnostic_column_to_char_index(l1, 20, ColumnUnit::Display);
        assert_eq!(l1.chars().nth(idx1), Some('u'));

        // line 2: `/* 😀 */ int y = undeclared_b;` -> GCC col 18
        let l2 = "/* 😀 */ int y = undeclared_b;";
        let idx2 = diagnostic_column_to_char_index(l2, 18, ColumnUnit::Display);
        assert_eq!(l2.chars().nth(idx2), Some('u'));

        // line 3: `\tint z = undeclared_c;` -> GCC col 17 (tabstop=8)
        let l3 = "\tint z = undeclared_c;";
        let idx3 = diagnostic_column_to_char_index(l3, 17, ColumnUnit::Display);
        assert_eq!(l3.chars().nth(idx3), Some('u'));

        // Byte column unit: `/* 中文 */ ` is 3 + 3 + 3 + 4 = 13 bytes -> 1-based col 14 points at 'i'
        let idx_byte = diagnostic_column_to_char_index(l1, 14, ColumnUnit::Byte);
        assert_eq!(l1.chars().nth(idx_byte), Some('i'));
    }

    #[test]
    fn parses_linker_script_syntax_error_and_matches_windows_paths_case_insensitively() {
        let stderr = "E:/Toolchains/arm/bin/ld.exe:E:/中文 目录/stm32f4.ld:25: syntax error\n";
        let mut col = parse_build_diagnostics("", "", false, "", stderr, true);
        assert_eq!(col.items.len(), 1);
        let d = &col.items[0];
        assert_eq!(d.source, DiagnosticSource::Linker);
        assert_eq!(d.phase, DiagnosticPhase::Link);
        assert_eq!(d.raw_path.as_deref(), Some("E:/中文 目录/stm32f4.ld"));
        assert_eq!(d.line, Some(25));
        assert!(d.message.contains("syntax error"));

        let root = PathBuf::from(r"E:\中文 目录");
        col.resolve_paths(&root, &root.join("build"), |_| true);
        assert_eq!(col.for_file(Path::new(r"e:\中文 目录\STM32F4.LD")).len(), 1);
        assert_eq!(
            format_display_path(Path::new(r"e:\中文 目录\stm32f4.ld"), Some(&root)),
            "stm32f4.ld"
        );
    }

    #[test]
    fn parses_keil_ac5_ac6_and_armlink_diagnostics_with_real_badges_and_overflow() {
        let ac5_log = concat!(
            "Build target 'Target 1'\n",
            "compiling main.c...\n",
            "\"..\\Core\\Src\\main.c\", line 42: Error:  #20: identifier \"bad_reg\" is undefined\n",
            "    bad_reg = 1;\n",
            "    ^\n",
            "..\\中文 目录\\driver.c(18): warning:  #177-D: variable \"unused_k\" was declared but never referenced\n",
            "assembling startup_stm32f10x_md.s...\n",
            "startup_stm32f10x_md.s(55): error: A1163E: Unknown opcode BADOP , expecting opcode or Macro\n",
            "linking...\n",
            ".\\Objects\\Demo.axf: Error: L6218E: Undefined symbol missing_hal (referred from main.o).\n",
            ".\\Objects\\Demo.axf: Error: L6406E: No space in execution regions with .ANY selector matching main.o(.bss).\n",
            ".\\Objects\\Demo.axf: Error: L6407E: Sections of aggregate size 0x4000 bytes could not fit into .ANY selector(s).\n",
            ".\\Objects\\Demo.axf: Error: L6220E: Execution region RW_IRAM1 size (24576 bytes) exceeds limit (20480 bytes).\n",
            ".\\Demo.sct(14): error: L6236E: No section matches selector - no section to be FIRST/LAST.\n",
        );

        let mut col = parse_build_diagnostics_with_hint(
            "",
            "",
            false,
            ac5_log,
            "",
            true,
            DiagnosticToolchainHint::KeilAc5,
        );
        assert!(!col.has_unrecognized_failure_output);
        // 3 compile/asm + 1 L6218E + 1 merged L6406E/L6407E + 1 L6220E + 1 .sct L6236E = 7 diagnostics
        assert_eq!(col.items.len(), 7);

        assert_eq!(col.items[0].source, DiagnosticSource::KeilAc5);
        assert_eq!(col.items[0].source.badge_label(), "AC5");
        assert_eq!(
            col.items[0].raw_path.as_deref(),
            Some(r"..\Core\Src\main.c")
        );
        assert_eq!(col.items[0].line, Some(42));
        assert_eq!(col.items[0].code.as_deref(), Some("#20"));

        assert_eq!(col.items[1].source, DiagnosticSource::KeilAc5);
        assert_eq!(col.items[1].severity, DiagnosticSeverity::Warning);
        assert_eq!(col.items[1].code.as_deref(), Some("#177-D"));

        assert_eq!(col.items[2].source, DiagnosticSource::KeilAc5);
        assert_eq!(col.items[2].code.as_deref(), Some("A1163E"));
        assert_eq!(col.items[2].line, Some(55));

        assert_eq!(col.items[3].source, DiagnosticSource::ArmLink);
        assert_eq!(col.items[3].source.badge_label(), "armlink");
        assert_eq!(col.items[3].phase, DiagnosticPhase::Link);
        assert_eq!(col.items[3].raw_path, None); // binary .axf must not become source location
        assert_eq!(col.items[3].code.as_deref(), Some("L6218E"));

        let ov_any = col.items[4]
            .memory_overflow
            .as_ref()
            .expect("L6406E+L6407E overflow");
        assert_eq!(ov_any.section.as_deref(), Some(".bss"));
        assert_eq!(ov_any.overflow_bytes, Some(0x4000));

        let ov_iram = col.items[5]
            .memory_overflow
            .as_ref()
            .expect("L6220E overflow");
        assert_eq!(ov_iram.region.as_deref(), Some("RW_IRAM1"));
        assert_eq!(ov_iram.overflow_bytes, Some(4096));

        assert_eq!(col.items[6].source, DiagnosticSource::ArmLink);
        assert_eq!(col.items[6].raw_path.as_deref(), Some(r".\Demo.sct"));
        assert_eq!(col.items[6].line, Some(14));

        // Resolve relative to MDK-ARM subdirectory
        let ws = PathBuf::from(r"E:\工程");
        let mdk = ws.join("MDK-ARM");
        let obj = mdk.join("Objects");
        col.resolve_paths_with_project_dir(&ws, &mdk, &obj, |p| {
            p == ws.join("Core").join("Src").join("main.c") || p == mdk.join("Demo.sct")
        });
        assert_eq!(
            col.items[0].resolved_path.as_deref(),
            Some(ws.join("Core").join("Src").join("main.c").as_path())
        );
        assert!(col.items[6].is_navigable());

        // Verify AC6 Clang-style and real UV4 `path(line):` + chained header diagnostics get "AC6" badge
        let ac6_log = concat!(
            "*** Using Compiler 'V6.24', folder: 'E:\\Keil_v5\\ARM\\ARMCLANG\\Bin'\n",
            "Core/Src/main.c(34): warning: unused variable 'unused_warning_probe' [-Wunused-variable]\n",
            "Core/Src/main.c(3): warning: In file included from..../Core/Inc\\pinara_f103.h(24): error: illegal initializer (only variables can be initialized)\n",
            "../Core/Src/main.c:19:5: error: use of undeclared identifier 'foo' [-Werror]\n",
        );
        let ac6_col = parse_build_diagnostics("", "", false, ac6_log, "", true);
        assert!(!ac6_col.has_unrecognized_failure_output);
        assert_eq!(ac6_col.items.len(), 3);
        assert_eq!(ac6_col.items[0].source, DiagnosticSource::KeilAc6);
        assert_eq!(ac6_col.items[0].source.badge_label(), "AC6");
        assert_eq!(ac6_col.items[0].line, Some(34));
        assert_eq!(ac6_col.items[0].code.as_deref(), Some("-Wunused-variable"));

        assert_eq!(ac6_col.items[1].source, DiagnosticSource::KeilAc6);
        assert_eq!(ac6_col.items[1].severity, DiagnosticSeverity::Error);
        assert_eq!(
            ac6_col.items[1].raw_path.as_deref(),
            Some(r"./Core/Inc\pinara_f103.h")
        );
        assert_eq!(ac6_col.items[1].line, Some(24));
        assert_eq!(ac6_col.items[1].include_stack.len(), 1);
        assert_eq!(
            ac6_col.items[1].include_stack[0].raw_path,
            "Core/Src/main.c"
        );
        assert_eq!(ac6_col.items[1].include_stack[0].line, Some(3));

        assert_eq!(ac6_col.items[2].source, DiagnosticSource::KeilAc6);
    }
}
