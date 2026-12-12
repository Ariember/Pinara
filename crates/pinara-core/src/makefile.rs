use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use encoding_rs::GB18030;
use serde::{Deserialize, Serialize};

use crate::build::normalize_relative_project_file;
use crate::diagnostics::normalize_lexical_path;
use crate::keil::clangd_db::{
    DerivedCompileCommandEntry, DerivedCompileDatabasePlan, DerivedDatabaseOrigin,
    tokenize_command_flags,
};
use crate::lsp::validate_query_driver_path;
use crate::workspace::{FilePathKey, strip_windows_verbatim_prefix};

const MAX_MAKE_VAR_EXPANSION_DEPTH: usize = 8;

/// Evaluation context for static GNU Make parsing so conditional branches (`ifeq`/`ifdef`) and
/// `GCC_PATH` bindings match the actual `make` invocation (§3.3.1 & §4.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MakefileEvalOptions {
    /// Initial environment defaults (visible to `ifdef`, `?=` and `$(VAR)`; overridden by Makefile `=`, `:=`, `+=`).
    #[serde(default)]
    pub env_vars: BTreeMap<String, String>,
    /// Command-line variable overrides (`KEY=VALUE` passed to `make`; override non-`override` Makefile assignments).
    #[serde(default)]
    pub command_line_vars: BTreeMap<String, String>,
}

impl Default for MakefileEvalOptions {
    fn default() -> Self {
        Self::with_windows_os(cfg!(windows))
    }
}

impl MakefileEvalOptions {
    pub fn with_windows_os(is_windows: bool) -> Self {
        let mut env_vars = BTreeMap::new();
        if is_windows {
            env_vars.insert("OS".to_string(), "Windows_NT".to_string());
        }
        Self {
            env_vars,
            command_line_vars: BTreeMap::new(),
        }
    }

    pub fn with_env_var(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env_vars.insert(key.into(), value.into());
        self
    }

    pub fn with_command_line_var(
        mut self,
        key: impl Into<String>,
        value: impl Into<String>,
    ) -> Self {
        self.command_line_vars.insert(key.into(), value.into());
        self
    }
}

/// Read-only parsed summary of a CubeMX or embedded GNU `Makefile` (§3.3.1 & §4.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MakefileProject {
    /// Workspace-relative Makefile path (e.g. `"Makefile"`).
    pub project_file: PathBuf,
    pub is_cubemx: bool,
    pub target_name: Option<String>,
    /// Build output directory relative to the Makefile's parent directory (default `"build"`).
    pub build_dir_from_makefile: PathBuf,
    /// Primary `.elf` artifact path relative to the Makefile's parent directory (e.g. `"build/demo.elf"`).
    pub elf_path_from_makefile: Option<PathBuf>,
    /// Per-Goal confirmed unique `.elf` firmware output relative to the Makefile's parent directory.
    /// Goals that do not transitively depend on a unique `.elf` (e.g. directory-creation `build:`) are omitted.
    #[serde(default)]
    pub goal_elf_outputs: BTreeMap<String, PathBuf>,
    /// Selectable build goals (default goal first, typically `"all"`).
    pub goals: Vec<String>,
    pub has_clean_goal: bool,
    pub c_sources: Vec<PathBuf>,
    pub cxx_sources: Vec<PathBuf>,
    pub asm_sources: Vec<PathBuf>,
    pub c_defines: Vec<String>,
    pub cxx_defines: Vec<String>,
    pub asm_defines: Vec<String>,
    pub c_includes: Vec<PathBuf>,
    pub cxx_includes: Vec<PathBuf>,
    pub asm_includes: Vec<PathBuf>,
    pub cpu_flags: Vec<String>,
    pub c_flags: Vec<String>,
    pub cxx_flags: Vec<String>,
    pub ld_script: Option<PathBuf>,
    /// `PREFIX` variable declared in the Makefile (typically `"arm-none-eabi-"`).
    #[serde(default)]
    pub gcc_prefix: Option<String>,
    /// Explicit `GCC_PATH` assigned inside the Makefile itself, if any.
    #[serde(default)]
    pub gcc_path_from_makefile: Option<String>,
    /// `true` when the Makefile references `GCC_PATH` (e.g. CubeMX `ifdef GCC_PATH`).
    #[serde(default)]
    pub references_gcc_path: bool,
    /// Populated when the Makefile relies on external `include *.mk` or un-evaluatable dynamic
    /// conditionals/functions so Pinara marks derived `clangd` indexing unavailable instead of diverging.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub derived_db_unavailable_reason: Option<String>,
}

impl MakefileProject {
    pub fn default_goal(&self) -> &str {
        self.goals.first().map(String::as_str).unwrap_or("all")
    }

    pub fn resolve_build_dir_abs(&self, makefile_dir: &Path) -> PathBuf {
        resolve_rel(makefile_dir, &self.build_dir_from_makefile)
    }

    pub fn resolve_elf_abs(&self, makefile_dir: &Path) -> Option<PathBuf> {
        self.elf_path_from_makefile
            .as_ref()
            .map(|rel| resolve_rel(makefile_dir, rel))
    }

    /// Returns the confirmed relative `.elf` firmware output bound to `goal`, if `goal` produces/depends on a unique `.elf`.
    pub fn elf_for_goal(&self, goal: &str) -> Option<&Path> {
        let key = goal.trim();
        let target_key = if key.is_empty() {
            self.default_goal()
        } else {
            key
        };
        self.goal_elf_outputs.get(target_key).map(PathBuf::as_path)
    }

    /// Resolves the confirmed absolute `.elf` firmware output bound to `goal`, or `None` for utility/directory goals.
    pub fn resolve_elf_for_goal_abs(&self, makefile_dir: &Path, goal: &str) -> Option<PathBuf> {
        self.elf_for_goal(goal)
            .map(|rel| resolve_rel(makefile_dir, rel))
    }

    /// Returns `true` iff `goal` is confirmed to build/depend on a unique `.elf` firmware image.
    pub fn goal_produces_elf(&self, goal: &str) -> bool {
        self.elf_for_goal(goal).is_some()
    }

    /// Computes the deterministic `GCC_PATH` value to inject when `configured_arm_gcc` is locked:
    /// - Returns `Some("<posix_bin_dir>")` when `configured_arm_gcc` matches `<PREFIX>gcc` so CubeMX
    ///   `ifdef GCC_PATH` invokes the exact locked GCC instead of any conflicting host `GCC_PATH`;
    /// - Returns `Some("")` when `configured_arm_gcc` has a non-standard wrapper filename so `ifdef GCC_PATH`
    ///   evaluates to `false` and the prepended `PATH` wins;
    /// - Returns `None` when no `configured_arm_gcc` is pinned in Pinara.
    pub fn locked_gcc_path_override(&self, configured_arm_gcc: Option<&Path>) -> Option<String> {
        let gcc = configured_arm_gcc.filter(|p| !p.as_os_str().is_empty())?;
        let prefix = self.gcc_prefix.as_deref().unwrap_or("arm-none-eabi-");
        let expected_stem = format!("{prefix}gcc");
        let matches_stem = gcc
            .file_stem()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.eq_ignore_ascii_case(&expected_stem));
        if matches_stem && let Some(bin_dir) = gcc.parent() {
            let norm = strip_windows_verbatim_prefix(bin_dir)
                .to_string_lossy()
                .replace('\\', "/")
                .trim_end_matches('/')
                .to_string();
            Some(norm)
        } else {
            Some(String::new())
        }
    }

    /// Resolves the effective GCC compiler path shared between `make` execution and derived `compile_commands.json`.
    pub fn resolve_effective_arm_gcc(
        &self,
        makefile_dir: &Path,
        configured_arm_gcc: Option<&Path>,
        host_gcc_path_env: Option<&OsStr>,
    ) -> Option<PathBuf> {
        if let Some(gcc) = configured_arm_gcc.filter(|p| !p.as_os_str().is_empty()) {
            return Some(strip_windows_verbatim_prefix(gcc));
        }
        let raw_gcc_dir = self.gcc_path_from_makefile.as_deref().or_else(|| {
            if self.references_gcc_path {
                host_gcc_path_env.and_then(|v| v.to_str())
            } else {
                None
            }
        })?;
        let trimmed = raw_gcc_dir.trim().trim_matches('"');
        if trimmed.is_empty() {
            return None;
        }
        let dir = resolve_rel(makefile_dir, Path::new(trimmed));
        let prefix = self.gcc_prefix.as_deref().unwrap_or("arm-none-eabi-");
        #[cfg(windows)]
        let candidates = [
            format!("{prefix}gcc.exe"),
            format!("{prefix}gcc.cmd"),
            format!("{prefix}gcc.bat"),
            format!("{prefix}gcc"),
        ];
        #[cfg(not(windows))]
        let candidates = [format!("{prefix}gcc")];
        for name in candidates {
            let cand = dir.join(name);
            if cand.is_file() {
                return Some(strip_windows_verbatim_prefix(&cand));
            }
        }
        None
    }
}

/// Strictly read-only parser for CubeMX and embedded GNU Makefiles from raw file bytes.
pub fn parse_makefile_bytes(
    bytes: &[u8],
    project_file: impl Into<PathBuf>,
) -> Result<MakefileProject, String> {
    parse_makefile_bytes_with_options(bytes, project_file, &MakefileEvalOptions::default())
}

/// Strictly read-only parser for CubeMX and embedded GNU Makefiles from raw bytes with explicit evaluation bindings.
pub fn parse_makefile_bytes_with_options(
    bytes: &[u8],
    project_file: impl Into<PathBuf>,
    options: &MakefileEvalOptions,
) -> Result<MakefileProject, String> {
    if bytes.is_empty() {
        return Err(crate::tr!("core.keil.err_empty_makefile").to_string());
    }
    let body = if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        std::str::from_utf8(rest)
            .map(str::to_string)
            .unwrap_or_else(|_| GB18030.decode(rest).0.into_owned())
    } else if let Ok(utf8) = std::str::from_utf8(bytes) {
        utf8.to_string()
    } else {
        GB18030.decode(bytes).0.into_owned()
    };
    parse_makefile_str_with_options(&body, project_file, options)
}

/// Strictly read-only parser for CubeMX and embedded GNU Makefiles.
pub fn parse_makefile_str(
    content: &str,
    project_file: impl Into<PathBuf>,
) -> Result<MakefileProject, String> {
    parse_makefile_str_with_options(content, project_file, &MakefileEvalOptions::default())
}

#[derive(Debug, Clone)]
struct MakeCondFrame {
    parent_active: bool,
    branch_matched: bool,
    current_active: bool,
    indeterminate: bool,
}

/// Strictly read-only parser for CubeMX and embedded GNU Makefiles with conditional evaluation (`ifeq`/`ifdef`).
pub fn parse_makefile_str_with_options(
    content: &str,
    project_file: impl Into<PathBuf>,
    options: &MakefileEvalOptions,
) -> Result<MakefileProject, String> {
    if content.trim().is_empty() {
        return Err(crate::tr!("core.keil.err_empty_makefile").to_string());
    }

    let is_cubemx_header = content.contains("STM32CubeMX")
        || (content.contains("BUILD_DIR")
            && content.contains("C_SOURCES")
            && content.contains("TARGET"));
    let references_gcc_path = content.contains("GCC_PATH");

    let logical_lines = join_makefile_continuations(content);
    let mut vars: BTreeMap<String, String> = options.env_vars.clone();
    for (k, v) in &options.command_line_vars {
        vars.insert(k.clone(), v.clone());
    }
    let mut assigned_in_makefile: BTreeSet<String> = BTreeSet::new();
    let mut rule_targets: Vec<String> = Vec::new();
    let mut rule_prereqs: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut explicit_elf_target: Option<String> = None;
    let mut has_clean_goal = false;
    let mut cond_stack: Vec<MakeCondFrame> = Vec::new();
    let mut unresolvable_reasons: Vec<String> = Vec::new();
    let mut record_unresolvable = |reason: String| {
        if !unresolvable_reasons.contains(&reason) {
            unresolvable_reasons.push(reason);
        }
    };

    for line in &logical_lines {
        if line.starts_with('\t') {
            continue;
        }
        let raw_clean = strip_make_comment(line).trim();
        if raw_clean.is_empty() {
            continue;
        }

        let parent_active = cond_stack
            .last()
            .is_none_or(|f| f.current_active && !f.indeterminate);
        let parent_indeterminate = cond_stack
            .iter()
            .any(|f| f.parent_active && f.indeterminate);

        // Conditional directives (`ifeq`, `ifneq`, `ifdef`, `ifndef`, `else`, `endif`)
        if let Some(rest) = strip_make_directive_kw(raw_clean, "ifeq") {
            let frame =
                eval_if_eq_directive(rest, false, &vars, parent_active, parent_indeterminate);
            cond_stack.push(frame);
            continue;
        }
        if let Some(rest) = strip_make_directive_kw(raw_clean, "ifneq") {
            let frame =
                eval_if_eq_directive(rest, true, &vars, parent_active, parent_indeterminate);
            cond_stack.push(frame);
            continue;
        }
        if let Some(rest) = strip_make_directive_kw(raw_clean, "ifdef") {
            let frame =
                eval_if_def_directive(rest, false, &vars, parent_active, parent_indeterminate);
            cond_stack.push(frame);
            continue;
        }
        if let Some(rest) = strip_make_directive_kw(raw_clean, "ifndef") {
            let frame =
                eval_if_def_directive(rest, true, &vars, parent_active, parent_indeterminate);
            cond_stack.push(frame);
            continue;
        }
        if let Some(rest) = strip_make_directive_kw(raw_clean, "else") {
            if let Some(top) = cond_stack.last_mut() {
                let rest_trimmed = rest.trim();
                if rest_trimmed.is_empty() {
                    if !top.indeterminate {
                        top.current_active = top.parent_active && !top.branch_matched;
                        top.branch_matched = true;
                    }
                } else if top.indeterminate || !top.parent_active || top.branch_matched {
                    top.current_active = false;
                } else if let Some(sub) = strip_make_directive_kw(rest_trimmed, "ifeq") {
                    let sub_frame = eval_if_eq_directive(sub, false, &vars, true, false);
                    top.indeterminate = sub_frame.indeterminate;
                    top.current_active = sub_frame.current_active;
                    top.branch_matched |= sub_frame.branch_matched;
                } else if let Some(sub) = strip_make_directive_kw(rest_trimmed, "ifneq") {
                    let sub_frame = eval_if_eq_directive(sub, true, &vars, true, false);
                    top.indeterminate = sub_frame.indeterminate;
                    top.current_active = sub_frame.current_active;
                    top.branch_matched |= sub_frame.branch_matched;
                } else if let Some(sub) = strip_make_directive_kw(rest_trimmed, "ifdef") {
                    let sub_frame = eval_if_def_directive(sub, false, &vars, true, false);
                    top.indeterminate = sub_frame.indeterminate;
                    top.current_active = sub_frame.current_active;
                    top.branch_matched |= sub_frame.branch_matched;
                } else if let Some(sub) = strip_make_directive_kw(rest_trimmed, "ifndef") {
                    let sub_frame = eval_if_def_directive(sub, true, &vars, true, false);
                    top.indeterminate = sub_frame.indeterminate;
                    top.current_active = sub_frame.current_active;
                    top.branch_matched |= sub_frame.branch_matched;
                } else {
                    top.indeterminate = true;
                    top.current_active = false;
                }
            }
            continue;
        }
        if strip_make_directive_kw(raw_clean, "endif").is_some() {
            cond_stack.pop();
            continue;
        }

        if parent_indeterminate
            || cond_stack
                .last()
                .is_some_and(|f| f.parent_active && f.indeterminate)
        {
            let probe = strip_export_or_override(raw_clean).1;
            if let Some((name, _, _)) = split_make_assignment(probe)
                && is_compile_affecting_make_var(name)
            {
                record_unresolvable(format!("conditional assignment to {name}"));
            }
            continue;
        }

        if !parent_active {
            continue;
        }

        if let Some(rest) = strip_make_directive_kw(raw_clean, "-include")
            .or_else(|| strip_make_directive_kw(raw_clean, "sinclude"))
        {
            if !is_benign_depfile_include(rest) {
                record_unresolvable(format!("-include {}", rest.trim()));
            }
            continue;
        }
        if let Some(rest) = strip_make_directive_kw(raw_clean, "include") {
            if !is_benign_depfile_include(rest) {
                record_unresolvable(format!("include {}", rest.trim()));
            }
            continue;
        }

        let (has_override, clean) = strip_export_or_override(raw_clean);

        if let Some((name, op, rhs)) = split_make_assignment(clean) {
            if is_compile_affecting_make_var(name) && contains_dynamic_make_call(rhs) {
                record_unresolvable(format!("{name} uses dynamic Make function"));
            }
            assigned_in_makefile.insert(name.to_string());
            if !has_override && options.command_line_vars.contains_key(name) {
                continue;
            }
            let expanded_rhs = if op == ":=" {
                expand_make_vars(rhs, &vars, 0)
            } else {
                rhs.to_string()
            };
            match op {
                "+=" => {
                    let entry = vars.entry(name.to_string()).or_default();
                    if !entry.is_empty() && !expanded_rhs.is_empty() {
                        entry.push(' ');
                    }
                    entry.push_str(&expanded_rhs);
                }
                "?=" => {
                    vars.entry(name.to_string()).or_insert(expanded_rhs);
                }
                _ => {
                    vars.insert(name.to_string(), expanded_rhs);
                }
            }
            continue;
        }

        // Rule header: `<targets> : <prereqs>` (excluding `=` assignments)
        if let Some((lhs, rhs)) = clean.split_once(':')
            && !lhs.contains('=')
        {
            let rhs_without_double_colon = rhs.strip_prefix(':').unwrap_or(rhs);
            let normal_prereq_part = rhs_without_double_colon
                .split('|')
                .next()
                .unwrap_or(rhs_without_double_colon);
            let expanded_lhs = expand_make_vars(lhs.trim(), &vars, 0);
            let expanded_rhs = expand_make_vars(normal_prereq_part.trim(), &vars, 0);
            let prereqs: Vec<String> = expanded_rhs
                .split_whitespace()
                .filter(|tok| !tok.contains('%') && !tok.contains('$'))
                .map(normalize_make_target_token)
                .filter(|s| !s.is_empty())
                .collect();

            for raw_tok in expanded_lhs.split_whitespace() {
                if raw_tok.starts_with('.') || raw_tok.contains('%') || raw_tok.contains('$') {
                    continue;
                }
                if raw_tok == "clean" {
                    has_clean_goal = true;
                    continue;
                }
                if raw_tok == "distclean" {
                    continue;
                }
                let norm_target = normalize_make_target_token(raw_tok);
                if !norm_target.is_empty() {
                    let entry = rule_prereqs.entry(norm_target.clone()).or_default();
                    for p in &prereqs {
                        if !entry.contains(p) {
                            entry.push(p.clone());
                        }
                    }
                }
                if raw_tok.to_ascii_lowercase().ends_with(".elf") && explicit_elf_target.is_none() {
                    explicit_elf_target = Some(raw_tok.to_string());
                }
                // Keep top-level symbolic goals (like `all`, `firmware`, `debug`, `release`)
                if !raw_tok.contains('/')
                    && !raw_tok.contains('\\')
                    && !matches!(
                        Path::new(raw_tok)
                            .extension()
                            .and_then(|e| e.to_str())
                            .map(|s| s.to_ascii_lowercase())
                            .as_deref(),
                        Some("o" | "obj" | "d" | "hex" | "bin" | "lst" | "map")
                    )
                    && !rule_targets.contains(&raw_tok.to_string())
                {
                    rule_targets.push(raw_tok.to_string());
                }
            }
        }
    }

    let get_expanded = |key: &str| -> Option<String> {
        vars.get(key)
            .map(|v| expand_make_vars(v, &vars, 0).trim().to_string())
            .filter(|s| !s.is_empty())
    };

    let target_name = get_expanded("TARGET")
        .or_else(|| get_expanded("PROJECT"))
        .or_else(|| get_expanded("APP_NAME"))
        .or_else(|| {
            explicit_elf_target.as_deref().and_then(|p| {
                Path::new(p)
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
            })
        });

    let build_dir_str = get_expanded("BUILD_DIR")
        .or_else(|| get_expanded("BUILDDIR"))
        .or_else(|| get_expanded("OUT_DIR"))
        .unwrap_or_else(|| "build".to_string());
    let build_dir_from_makefile = normalize_make_rel_path(&build_dir_str);

    let mut goals = Vec::new();
    if rule_targets.iter().any(|g| g == "all") {
        goals.push("all".to_string());
    }
    for g in rule_targets {
        if !goals.contains(&g) {
            goals.push(g);
        }
    }
    if goals.is_empty() {
        goals.push("all".to_string());
    }

    let goal_elf_outputs = resolve_per_goal_elf_outputs(&goals, &rule_prereqs);

    let elf_path_from_makefile = goal_elf_outputs
        .get(goals.first().map(String::as_str).unwrap_or("all"))
        .cloned()
        .or_else(|| explicit_elf_target.as_deref().map(normalize_make_rel_path))
        .or_else(|| {
            target_name.as_ref().map(|t| {
                let file = if t.to_ascii_lowercase().ends_with(".elf") {
                    t.clone()
                } else {
                    format!("{t}.elf")
                };
                if build_dir_from_makefile.as_os_str().is_empty() {
                    PathBuf::from(file)
                } else {
                    build_dir_from_makefile.join(file)
                }
            })
        });

    let c_sources = collect_make_paths(&vars, &["C_SOURCES", "CSRCS", "SRC", "SRCS"], &["c"]);
    let cxx_sources = collect_make_paths(
        &vars,
        &["CXX_SOURCES", "CPP_SOURCES", "CXXSRCS", "CPPSRCS"],
        &["cpp", "cc", "cxx"],
    );
    let asm_sources = collect_make_paths(
        &vars,
        &["ASM_SOURCES", "AS_SOURCES", "ASMSRCS"],
        &["s", "S", "asm"],
    );

    let cflags_raw = get_expanded("CFLAGS").unwrap_or_default();
    let cxxflags_raw = get_expanded("CXXFLAGS")
        .or_else(|| get_expanded("CPPFLAGS"))
        .unwrap_or_default();
    let asflags_raw = get_expanded("ASFLAGS").unwrap_or_default();
    let mcu_raw = get_expanded("MCU").unwrap_or_default();
    let cpu_raw = get_expanded("CPU").unwrap_or_default();
    let fpu_raw = get_expanded("FPU").unwrap_or_default();
    let float_abi_raw = get_expanded("FLOAT-ABI").unwrap_or_default();

    let mut cpu_flags = Vec::new();
    for src_str in [&mcu_raw, &cpu_raw, &fpu_raw, &float_abi_raw, &cflags_raw] {
        for tok in tokenize_command_flags(src_str) {
            if (tok.starts_with("-mcpu=")
                || tok == "-mthumb"
                || tok.starts_with("-mfpu=")
                || tok.starts_with("-mfloat-abi=")
                || tok.starts_with("-march="))
                && !cpu_flags.contains(&tok)
            {
                cpu_flags.push(tok);
            }
        }
    }

    let c_defines = collect_make_defines(&vars, &["C_DEFS", "CDEFS", "DEFS"], &cflags_raw);
    let cxx_defines = collect_make_defines(
        &vars,
        &["CXX_DEFS", "CPP_DEFS", "C_DEFS", "DEFS"],
        &cxxflags_raw,
    );
    let asm_defines = collect_make_defines(&vars, &["AS_DEFS", "ASM_DEFS"], &asflags_raw);

    let c_includes =
        collect_make_includes(&vars, &["C_INCLUDES", "CINCLUDES", "INCLUDES"], &cflags_raw);
    let cxx_includes = collect_make_includes(
        &vars,
        &["CXX_INCLUDES", "CPP_INCLUDES", "C_INCLUDES", "INCLUDES"],
        &cxxflags_raw,
    );
    let asm_includes = collect_make_includes(&vars, &["AS_INCLUDES", "ASM_INCLUDES"], &asflags_raw);

    let c_flags = filter_extra_compile_flags(&cflags_raw);
    let cxx_flags = filter_extra_compile_flags(&cxxflags_raw);
    let ld_script = get_expanded("LDSCRIPT")
        .and_then(|s| s.split_whitespace().next().map(normalize_make_rel_path));
    let gcc_prefix = get_expanded("PREFIX");
    let gcc_path_from_makefile = if assigned_in_makefile.contains("GCC_PATH") {
        get_expanded("GCC_PATH")
    } else {
        None
    };

    let derived_db_unavailable_reason = if !unresolvable_reasons.is_empty() {
        Some(crate::tr!(
            "core.lsp.makefile_derived_unavailable_dynamic",
            detail = unresolvable_reasons.join("; ")
        ))
    } else {
        None
    };

    let is_cubemx = is_cubemx_header || (target_name.is_some() && !c_sources.is_empty());

    Ok(MakefileProject {
        project_file: normalize_relative_project_file(&project_file.into()),
        is_cubemx,
        target_name,
        build_dir_from_makefile,
        elf_path_from_makefile,
        goal_elf_outputs,
        goals,
        has_clean_goal,
        c_sources,
        cxx_sources,
        asm_sources,
        c_defines,
        cxx_defines,
        asm_defines,
        c_includes,
        cxx_includes,
        asm_includes,
        cpu_flags,
        c_flags,
        cxx_flags,
        ld_script,
        gcc_prefix,
        gcc_path_from_makefile,
        references_gcc_path,
        derived_db_unavailable_reason,
    })
}

/// Checked builder for a `Makefile` derived `compile_commands.json` plan (§4.1):
/// refuses to fabricate an index when the Makefile contains un-evaluatable external includes /
/// dynamic conditionals or yields zero C/C++ compile units.
pub fn try_build_makefile_clangd_database(
    project: &MakefileProject,
    makefile_dir: &Path,
    derived_dir: &Path,
    arm_gcc_executable: Option<&Path>,
) -> Result<DerivedCompileDatabasePlan, String> {
    if let Some(reason) = &project.derived_db_unavailable_reason {
        return Err(reason.clone());
    }
    let effective_gcc = project.resolve_effective_arm_gcc(makefile_dir, arm_gcc_executable, None);
    let plan = build_makefile_clangd_database(
        project,
        makefile_dir,
        derived_dir,
        effective_gcc.as_deref().or(arm_gcc_executable),
    );
    if plan.entries.is_empty() {
        return Err(crate::tr!("core.lsp.makefile_derived_unavailable_no_sources").to_string());
    }
    Ok(plan)
}

/// Builds a sanitized `compile_commands.json` plan for a `Makefile` project (§4.1).
pub fn build_makefile_clangd_database(
    project: &MakefileProject,
    makefile_dir: &Path,
    derived_dir: &Path,
    arm_gcc_executable: Option<&Path>,
) -> DerivedCompileDatabasePlan {
    let clean_make_dir = strip_windows_verbatim_prefix(makefile_dir);
    let clean_derived_dir = strip_windows_verbatim_prefix(derived_dir);
    let compile_commands_path = clean_derived_dir.join("compile_commands.json");

    let mut query_drivers = Vec::new();
    let (c_driver, cxx_driver) = if let Some(gcc) = arm_gcc_executable {
        let clean_gcc = strip_windows_verbatim_prefix(gcc);
        if validate_query_driver_path(&clean_gcc).is_ok() {
            query_drivers.push(clean_gcc.clone());
        }
        let gxx = clean_gcc.parent().and_then(|bin| {
            #[cfg(windows)]
            let cand = bin.join("arm-none-eabi-g++.exe");
            #[cfg(not(windows))]
            let cand = bin.join("arm-none-eabi-g++");
            cand.is_file().then_some(cand)
        });
        if let Some(ref gxx_path) = gxx
            && validate_query_driver_path(gxx_path).is_ok()
        {
            query_drivers.push(gxx_path.clone());
        }
        (
            clean_gcc.to_string_lossy().into_owned(),
            gxx.unwrap_or(clean_gcc).to_string_lossy().into_owned(),
        )
    } else {
        (
            "arm-none-eabi-gcc".to_string(),
            "arm-none-eabi-g++".to_string(),
        )
    };

    let dir_str = clean_make_dir.to_string_lossy().into_owned();
    let mut entries = Vec::new();

    for (sources, is_cpp) in [(&project.c_sources, false), (&project.cxx_sources, true)] {
        let defines = if is_cpp {
            &project.cxx_defines
        } else {
            &project.c_defines
        };
        let includes = if is_cpp {
            &project.cxx_includes
        } else {
            &project.c_includes
        };
        let extra_flags = if is_cpp {
            &project.cxx_flags
        } else {
            &project.c_flags
        };

        for rel_src in sources {
            let abs_src = resolve_rel(&clean_make_dir, rel_src);
            let file_str = abs_src.to_string_lossy().into_owned();
            let mut args = Vec::with_capacity(24);
            args.push(if is_cpp {
                cxx_driver.clone()
            } else {
                c_driver.clone()
            });
            if query_drivers.is_empty()
                && !project.cpu_flags.iter().any(|f| f.starts_with("--target="))
            {
                args.push("--target=arm-none-eabi".to_string());
            }
            args.extend(project.cpu_flags.iter().cloned());
            for def in defines {
                args.push(format!("-D{def}"));
            }
            let mut seen_inc = Vec::new();
            for inc in includes {
                let abs_inc = resolve_rel(&clean_make_dir, inc);
                let key = FilePathKey::from_path(&abs_inc);
                if !seen_inc.contains(&key) {
                    seen_inc.push(key);
                    args.push(format!("-I{}", abs_inc.display()));
                }
            }
            args.extend(extra_flags.iter().cloned());
            args.push("-c".to_string());
            args.push(file_str.clone());

            entries.push(DerivedCompileCommandEntry {
                directory: dir_str.clone(),
                file: file_str,
                arguments: args,
            });
        }
    }

    DerivedCompileDatabasePlan {
        origin: DerivedDatabaseOrigin::Makefile,
        derived_dir: clean_derived_dir,
        compile_commands_path,
        entries,
        ac5_shim_file: None,
        query_drivers,
    }
}

fn resolve_rel(base: &Path, rel_or_abs: &Path) -> PathBuf {
    let raw = rel_or_abs.to_string_lossy();
    let is_abs = crate::diagnostics::starts_with_windows_drive(&raw)
        || raw.starts_with("\\\\")
        || rel_or_abs.is_absolute();
    if is_abs {
        normalize_lexical_path(rel_or_abs)
    } else {
        normalize_lexical_path(&base.join(rel_or_abs))
    }
}

fn normalize_make_rel_path(raw: &str) -> PathBuf {
    let trimmed = raw.trim().trim_matches('"');
    if trimmed.is_empty() || trimmed == "." || trimmed == "./" || trimmed == ".\\" {
        return PathBuf::new();
    }
    let unified = trimmed.replace('\\', "/");
    let stripped = unified.strip_prefix("./").unwrap_or(&unified);
    if crate::diagnostics::starts_with_windows_drive(stripped) || stripped.starts_with("//") {
        normalize_lexical_path(Path::new(trimmed))
    } else {
        normalize_lexical_path(Path::new(stripped))
    }
}

fn join_makefile_continuations(content: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut acc = String::new();
    let mut continuing = false;

    for raw_line in content.lines() {
        let line = raw_line.trim_end_matches('\r');
        // Comments are NOT continued across lines unless we're already inside a continuation
        let without_comment = if line.starts_with('\t') {
            line
        } else {
            strip_make_comment(line)
        };
        let trimmed_end = without_comment.trim_end();
        if let Some(prefix) = trimmed_end.strip_suffix('\\') {
            if continuing {
                acc.push(' ');
                acc.push_str(prefix.trim());
            } else {
                acc.push_str(prefix.trim_end());
                continuing = true;
            }
        } else if continuing {
            acc.push(' ');
            acc.push_str(without_comment.trim());
            out.push(std::mem::take(&mut acc));
            continuing = false;
        } else {
            out.push(without_comment.to_string());
        }
    }
    if !acc.is_empty() {
        out.push(acc);
    }
    out
}

fn strip_make_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'#' && (i == 0 || bytes[i - 1] != b'\\') {
            return &line[..i];
        }
    }
    line
}

fn split_make_assignment(line: &str) -> Option<(&str, &'static str, &str)> {
    let bytes = line.as_bytes();
    let mut paren_depth = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'(' | b'{' => paren_depth += 1,
            b')' | b'}' => paren_depth = paren_depth.saturating_sub(1),
            b':' if paren_depth == 0 => {
                if bytes.get(i + 1) == Some(&b'=') {
                    let lhs = line[..i].trim();
                    if is_valid_make_var_name(lhs) {
                        return Some((lhs, ":=", line[i + 2..].trim()));
                    }
                }
                // Hit a rule colon before any `=`
                return None;
            }
            b'+' if paren_depth == 0 && bytes.get(i + 1) == Some(&b'=') => {
                let lhs = line[..i].trim();
                if is_valid_make_var_name(lhs) {
                    return Some((lhs, "+=", line[i + 2..].trim()));
                }
                return None;
            }
            b'?' if paren_depth == 0 && bytes.get(i + 1) == Some(&b'=') => {
                let lhs = line[..i].trim();
                if is_valid_make_var_name(lhs) {
                    return Some((lhs, "?=", line[i + 2..].trim()));
                }
                return None;
            }
            b'=' if paren_depth == 0 => {
                let lhs = line[..i].trim();
                if is_valid_make_var_name(lhs) {
                    return Some((lhs, "=", line[i + 1..].trim()));
                }
                return None;
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn is_valid_make_var_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

fn expand_make_vars(input: &str, vars: &BTreeMap<String, String>, depth: usize) -> String {
    if depth >= MAX_MAKE_VAR_EXPANSION_DEPTH || !input.contains('$') {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() {
        if bytes[i] == b'$' && i + 1 < bytes.len() {
            let next = bytes[i + 1];
            if next == b'$' {
                out.push('$');
                i += 2;
                continue;
            }
            if next == b'(' || next == b'{' {
                let close_ch = if next == b'(' { ')' } else { '}' };
                if let Some((inner, consumed)) =
                    extract_balanced(&input[i + 2..], next as char, close_ch)
                {
                    out.push_str(&eval_make_expr(inner, vars, depth + 1));
                    i += 2 + consumed;
                    continue;
                }
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn extract_balanced(s: &str, open: char, close: char) -> Option<(&str, usize)> {
    let mut depth = 1usize;
    for (idx, ch) in s.char_indices() {
        if ch == open {
            depth += 1;
        } else if ch == close {
            depth -= 1;
            if depth == 0 {
                return Some((&s[..idx], idx + ch.len_utf8()));
            }
        }
    }
    None
}

fn eval_make_expr(expr: &str, vars: &BTreeMap<String, String>, depth: usize) -> String {
    let trimmed = expr.trim();
    if let Some(rest) = trimmed.strip_prefix("addprefix ") {
        if let Some((prefix, list)) = rest.split_once(',') {
            let p = expand_make_vars(prefix, vars, depth);
            let l = expand_make_vars(list, vars, depth);
            return l
                .split_whitespace()
                .map(|item| format!("{p}{item}"))
                .collect::<Vec<_>>()
                .join(" ");
        }
    } else if let Some(rest) = trimmed.strip_prefix("addsuffix ") {
        if let Some((suffix, list)) = rest.split_once(',') {
            let s = expand_make_vars(suffix, vars, depth);
            let l = expand_make_vars(list, vars, depth);
            return l
                .split_whitespace()
                .map(|item| format!("{item}{s}"))
                .collect::<Vec<_>>()
                .join(" ");
        }
    } else if let Some(rest) = trimmed.strip_prefix("sort ") {
        let mut items: Vec<String> = expand_make_vars(rest, vars, depth)
            .split_whitespace()
            .map(str::to_string)
            .collect();
        items.sort();
        items.dedup();
        return items.join(" ");
    } else if let Some(rest) = trimmed.strip_prefix("strip ") {
        return expand_make_vars(rest, vars, depth)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
    } else if let Some(rest) = trimmed.strip_prefix("notdir ") {
        let l = expand_make_vars(rest, vars, depth);
        return l
            .split_whitespace()
            .filter_map(|item| {
                Path::new(item)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
            })
            .collect::<Vec<_>>()
            .join(" ");
    } else if let Some(rest) = trimmed.strip_prefix("subst ") {
        let parts: Vec<&str> = rest.splitn(3, ',').collect();
        if parts.len() == 3 {
            let from = expand_make_vars(parts[0], vars, depth);
            let to = expand_make_vars(parts[1], vars, depth);
            let text = expand_make_vars(parts[2], vars, depth);
            return text.replace(&from, &to);
        }
    }

    if let Some((var_name, subst_spec)) = trimmed.split_once(':')
        && is_valid_make_var_name(var_name.trim())
        && let Some((old_suf, new_suf)) = subst_spec.split_once('=')
    {
        let raw_list = vars
            .get(var_name.trim())
            .map(|v| expand_make_vars(v, vars, depth))
            .unwrap_or_default();
        let old_expanded = expand_make_vars(old_suf, vars, depth);
        let new_expanded = expand_make_vars(new_suf, vars, depth);
        return raw_list
            .split_whitespace()
            .map(|word| {
                if let Some((old_pre, old_post)) = old_expanded.split_once('%')
                    && let Some((new_pre, new_post)) = new_expanded.split_once('%')
                    && let Some(mid) = word
                        .strip_prefix(old_pre)
                        .and_then(|r| r.strip_suffix(old_post))
                {
                    format!("{new_pre}{mid}{new_post}")
                } else if let Some(stem) = word.strip_suffix(&old_expanded) {
                    format!("{stem}{new_expanded}")
                } else {
                    word.to_string()
                }
            })
            .collect::<Vec<_>>()
            .join(" ");
    }

    if let Some(raw_val) = vars.get(trimmed) {
        expand_make_vars(raw_val, vars, depth)
    } else {
        String::new()
    }
}

fn strip_make_directive_kw<'a>(line: &'a str, kw: &str) -> Option<&'a str> {
    let rest = line.strip_prefix(kw)?;
    match rest.chars().next() {
        None => Some(""),
        Some(ch) if ch.is_whitespace() || matches!(ch, '(' | '\'' | '"') => Some(rest.trim_start()),
        _ => None,
    }
}

fn strip_export_or_override(line: &str) -> (bool, &str) {
    let trimmed = line.trim();
    if let Some(rest) = strip_make_directive_kw(trimmed, "override") {
        if let Some(rest2) = strip_make_directive_kw(rest, "export") {
            (true, rest2)
        } else {
            (true, rest)
        }
    } else if let Some(rest) = strip_make_directive_kw(trimmed, "export") {
        if let Some(rest2) = strip_make_directive_kw(rest, "override") {
            (true, rest2)
        } else {
            (false, rest)
        }
    } else {
        (false, trimmed)
    }
}

fn eval_if_eq_directive(
    rest: &str,
    negate: bool,
    vars: &BTreeMap<String, String>,
    parent_active: bool,
    parent_indeterminate: bool,
) -> MakeCondFrame {
    if !parent_active || parent_indeterminate {
        return MakeCondFrame {
            parent_active,
            branch_matched: false,
            current_active: false,
            indeterminate: parent_indeterminate,
        };
    }
    let Some((raw_lhs, raw_rhs, trim_sides)) = parse_ifeq_args(rest) else {
        return MakeCondFrame {
            parent_active: true,
            branch_matched: false,
            current_active: false,
            indeterminate: true,
        };
    };
    if contains_dynamic_make_call(raw_lhs) || contains_dynamic_make_call(raw_rhs) {
        return MakeCondFrame {
            parent_active: true,
            branch_matched: false,
            current_active: false,
            indeterminate: true,
        };
    }
    let mut lhs = expand_make_vars(raw_lhs, vars, 0);
    let mut rhs = expand_make_vars(raw_rhs, vars, 0);
    if trim_sides {
        lhs = lhs.trim().to_string();
        rhs = rhs.trim().to_string();
    }
    if lhs.contains('$') || rhs.contains('$') {
        return MakeCondFrame {
            parent_active: true,
            branch_matched: false,
            current_active: false,
            indeterminate: true,
        };
    }
    let matched = if negate { lhs != rhs } else { lhs == rhs };
    MakeCondFrame {
        parent_active: true,
        branch_matched: matched,
        current_active: matched,
        indeterminate: false,
    }
}

fn eval_if_def_directive(
    rest: &str,
    negate: bool,
    vars: &BTreeMap<String, String>,
    parent_active: bool,
    parent_indeterminate: bool,
) -> MakeCondFrame {
    if !parent_active || parent_indeterminate {
        return MakeCondFrame {
            parent_active,
            branch_matched: false,
            current_active: false,
            indeterminate: parent_indeterminate,
        };
    }
    let raw_name = rest.trim();
    if raw_name.is_empty() || contains_dynamic_make_call(raw_name) {
        return MakeCondFrame {
            parent_active: true,
            branch_matched: false,
            current_active: false,
            indeterminate: true,
        };
    }
    let var_name = expand_make_vars(raw_name, vars, 0).trim().to_string();
    if var_name.is_empty() || var_name.contains('$') {
        return MakeCondFrame {
            parent_active: true,
            branch_matched: false,
            current_active: false,
            indeterminate: true,
        };
    }
    let is_defined = vars.get(&var_name).is_some_and(|v| !v.trim().is_empty());
    let matched = if negate { !is_defined } else { is_defined };
    MakeCondFrame {
        parent_active: true,
        branch_matched: matched,
        current_active: matched,
        indeterminate: false,
    }
}

fn parse_ifeq_args(rest: &str) -> Option<(&str, &str, bool)> {
    let trimmed = rest.trim();
    if let Some(inner_start) = trimmed.strip_prefix('(') {
        let (inside, consumed) = extract_balanced(inner_start, '(', ')')?;
        if !inner_start[consumed..].trim().is_empty() {
            return None;
        }
        let mut depth = 0usize;
        for (idx, ch) in inside.char_indices() {
            match ch {
                '(' | '{' => depth += 1,
                ')' | '}' => depth = depth.saturating_sub(1),
                ',' if depth == 0 => {
                    let a = inside[..idx].trim();
                    let b = inside[idx + 1..].trim();
                    return Some((a, b, true));
                }
                _ => {}
            }
        }
        return None;
    }

    fn parse_quoted(s: &str) -> Option<(&str, &str)> {
        let s = s.trim_start();
        let quote = s.chars().next().filter(|&c| c == '\'' || c == '"')?;
        let after = &s[quote.len_utf8()..];
        let end = after.find(quote)?;
        Some((&after[..end], &after[end + quote.len_utf8()..]))
    }
    let (a, rem) = parse_quoted(trimmed)?;
    let (b, tail) = parse_quoted(rem)?;
    if !tail.trim().is_empty() {
        return None;
    }
    Some((a, b, false))
}

fn contains_dynamic_make_call(expr: &str) -> bool {
    const DYNAMIC_FUNCS: &[&str] = &[
        "shell",
        "wildcard",
        "eval",
        "call",
        "foreach",
        "if",
        "or",
        "and",
        "origin",
        "flavor",
        "realpath",
        "abspath",
        "file",
        "value",
        "filter",
        "filter-out",
        "patsubst",
        "word",
        "words",
        "wordlist",
        "firstword",
        "lastword",
        "dir",
    ];
    let bytes = expr.as_bytes();
    let mut i = 0usize;
    while i + 2 < bytes.len() {
        if bytes[i] == b'$' && (bytes[i + 1] == b'(' || bytes[i + 1] == b'{') {
            let tail = &expr[i + 2..];
            for func in DYNAMIC_FUNCS {
                if let Some(after) = tail.strip_prefix(func)
                    && after.chars().next().is_some_and(char::is_whitespace)
                {
                    return true;
                }
            }
        }
        i += 1;
    }
    false
}

fn is_compile_affecting_make_var(name: &str) -> bool {
    matches!(
        name,
        "C_SOURCES"
            | "CSRCS"
            | "SRC"
            | "SRCS"
            | "CXX_SOURCES"
            | "CPP_SOURCES"
            | "CXXSRCS"
            | "CPPSRCS"
            | "ASM_SOURCES"
            | "AS_SOURCES"
            | "ASMSRCS"
            | "CFLAGS"
            | "CXXFLAGS"
            | "CPPFLAGS"
            | "ASFLAGS"
            | "EXTRA_CFLAGS"
            | "C_DEFS"
            | "CDEFS"
            | "DEFS"
            | "CXX_DEFS"
            | "CPP_DEFS"
            | "AS_DEFS"
            | "ASM_DEFS"
            | "C_INCLUDES"
            | "CINCLUDES"
            | "INCLUDES"
            | "CXX_INCLUDES"
            | "CPP_INCLUDES"
            | "AS_INCLUDES"
            | "ASM_INCLUDES"
            | "CPU"
            | "FPU"
            | "FLOAT-ABI"
            | "MCU"
            | "OPT"
            | "DEBUG"
            | "CC"
            | "CXX"
            | "PREFIX"
            | "GCC_PATH"
    )
}

fn is_benign_depfile_include(rest: &str) -> bool {
    let trimmed = rest.trim();
    !trimmed.is_empty()
        && (trimmed.contains("*.d)") || trimmed.ends_with(".d") || trimmed.ends_with(".d\""))
}

fn normalize_make_target_token(raw: &str) -> String {
    let trimmed = raw.trim().trim_matches('"');
    let unified = trimmed.replace('\\', "/");
    unified.strip_prefix("./").unwrap_or(&unified).to_string()
}

fn resolve_per_goal_elf_outputs(
    goals: &[String],
    rule_prereqs: &BTreeMap<String, Vec<String>>,
) -> BTreeMap<String, PathBuf> {
    let mut out = BTreeMap::new();
    for goal in goals {
        let start = normalize_make_target_token(goal);
        if start.is_empty() {
            continue;
        }
        let mut visited: BTreeSet<String> = BTreeSet::new();
        let mut queue: VecDeque<String> = VecDeque::new();
        let mut elf_paths: Vec<PathBuf> = Vec::new();
        let mut elf_keys: BTreeSet<String> = BTreeSet::new();

        visited.insert(start.clone());
        queue.push_back(start);

        while let Some(node) = queue.pop_front() {
            if node.to_ascii_lowercase().ends_with(".elf") {
                let norm_path = normalize_make_rel_path(&node);
                let dedup_key = norm_path
                    .to_string_lossy()
                    .replace('\\', "/")
                    .to_ascii_lowercase();
                if !norm_path.as_os_str().is_empty() && elf_keys.insert(dedup_key) {
                    elf_paths.push(norm_path);
                }
            }
            if let Some(prereqs) = rule_prereqs.get(&node) {
                for p in prereqs {
                    if visited.insert(p.clone()) {
                        queue.push_back(p.clone());
                    }
                }
            }
        }

        if elf_paths.len() == 1 {
            out.insert(goal.clone(), elf_paths.remove(0));
        }
    }
    out
}

fn collect_make_paths(
    vars: &BTreeMap<String, String>,
    keys: &[&str],
    allowed_exts: &[&str],
) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for key in keys {
        let Some(raw) = vars.get(*key) else {
            continue;
        };
        let expanded = expand_make_vars(raw, vars, 0);
        for tok in tokenize_command_flags(&expanded) {
            if tok.contains('$') {
                continue;
            }
            let path = normalize_make_rel_path(&tok);
            let matches_ext = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|ext| allowed_exts.iter().any(|a| ext.eq_ignore_ascii_case(a)));
            if matches_ext && !out.contains(&path) {
                out.push(path);
            }
        }
    }
    out
}

fn collect_make_defines(
    vars: &BTreeMap<String, String>,
    keys: &[&str],
    extra_flags: &str,
) -> Vec<String> {
    let mut out = Vec::new();
    for key in keys {
        if let Some(raw) = vars.get(*key) {
            let expanded = expand_make_vars(raw, vars, 0);
            extract_d_tokens(&expanded, &mut out);
        }
    }
    extract_d_tokens(extra_flags, &mut out);
    out
}

fn extract_d_tokens(text: &str, out: &mut Vec<String>) {
    let tokens = tokenize_command_flags(text);
    let mut i = 0usize;
    while i < tokens.len() {
        let tok = &tokens[i];
        if tok == "-D" {
            if i + 1 < tokens.len() && !tokens[i + 1].starts_with('-') {
                let d = tokens[i + 1].trim().to_string();
                if !d.is_empty() && !out.contains(&d) {
                    out.push(d);
                }
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if let Some(d) = tok.strip_prefix("-D")
            && !d.is_empty()
        {
            let d_str = d.to_string();
            if !out.contains(&d_str) {
                out.push(d_str);
            }
        }
        i += 1;
    }
}

fn collect_make_includes(
    vars: &BTreeMap<String, String>,
    keys: &[&str],
    extra_flags: &str,
) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for key in keys {
        if let Some(raw) = vars.get(*key) {
            let expanded = expand_make_vars(raw, vars, 0);
            extract_i_tokens(&expanded, &mut out);
        }
    }
    extract_i_tokens(extra_flags, &mut out);
    out
}

fn extract_i_tokens(text: &str, out: &mut Vec<PathBuf>) {
    let tokens = tokenize_command_flags(text);
    let mut i = 0usize;
    while i < tokens.len() {
        let tok = &tokens[i];
        if tok == "-I" {
            if i + 1 < tokens.len() && !tokens[i + 1].starts_with('-') {
                let mut dir = normalize_make_rel_path(&tokens[i + 1]);
                if dir.as_os_str().is_empty() {
                    dir = PathBuf::from(".");
                }
                if !out.contains(&dir) {
                    out.push(dir);
                }
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if let Some(raw_dir) = tok.strip_prefix("-I")
            && !raw_dir.is_empty()
        {
            let mut dir = normalize_make_rel_path(raw_dir);
            if dir.as_os_str().is_empty() {
                dir = PathBuf::from(".");
            }
            if !out.contains(&dir) {
                out.push(dir);
            }
        }
        i += 1;
    }
}

fn filter_extra_compile_flags(flags_raw: &str) -> Vec<String> {
    let tokens = tokenize_command_flags(flags_raw);
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < tokens.len() {
        let tok = &tokens[i];
        if matches!(tok.as_str(), "-D" | "-I" | "-MF" | "-MT" | "-MQ" | "-o") {
            if i + 1 < tokens.len() && !tokens[i + 1].starts_with('-') {
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if tok.starts_with("-D")
            || tok.starts_with("-I")
            || tok.starts_with("-mcpu=")
            || tok == "-mthumb"
            || tok.starts_with("-mfpu=")
            || tok.starts_with("-mfloat-abi=")
            || tok.starts_with("-march=")
            || tok == "-MMD"
            || tok == "-MD"
            || tok == "-MP"
            || tok.starts_with("-MF")
            || tok.starts_with("-Wa,")
        {
            i += 1;
            continue;
        }
        out.push(tok.clone());
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const CUBEMX_MAKEFILE_FIXTURE: &str = r#"##########################################################################################################################
# File automatically-generated by tool: [projectgenerator] version: [4.4.0] date: [Fri Dec 12 01:00:00 CST 2026]
##########################################################################################################################

TARGET = stm32f103_cubemx_demo
DEBUG = 1
OPT = -Og
BUILD_DIR = build

C_SOURCES =  \
Core/Src/main.c \
Core/Src/stm32f1xx_it.c \
Drivers/STM32F1xx_HAL_Driver/Src/stm32f1xx_hal.c

ASM_SOURCES =  \
startup_stm32f103xb.s

CPU = -mcpu=cortex-m3
MCU = $(CPU) -mthumb $(FPU) $(FLOAT-ABI)

C_DEFS =  \
-DUSE_HAL_DRIVER \
-DSTM32F103xB

C_INCLUDES =  \
-ICore/Inc \
-IDrivers/STM32F1xx_HAL_Driver/Inc \
-IDrivers/CMSIS/Include

CFLAGS += $(MCU) $(C_DEFS) $(C_INCLUDES) $(OPT) -Wall -fdata-sections -ffunction-sections
CFLAGS += -MMD -MP -MF"$(@:%.o=%.d)"

LDSCRIPT = STM32F103C8Tx_FLASH.ld

all: $(BUILD_DIR)/$(TARGET).elf $(BUILD_DIR)/$(TARGET).hex $(BUILD_DIR)/$(TARGET).bin

$(BUILD_DIR)/$(TARGET).elf: $(OBJECTS) Makefile
	$(CC) $(OBJECTS) $(LDFLAGS) -o $@

clean:
	-rm -fR $(BUILD_DIR)
"#;

    #[test]
    fn parses_cubemx_makefile_and_builds_clangd_database() {
        let proj = parse_makefile_str(CUBEMX_MAKEFILE_FIXTURE, "Makefile").expect("parse Makefile");
        assert!(proj.is_cubemx);
        assert_eq!(proj.target_name.as_deref(), Some("stm32f103_cubemx_demo"));
        assert_eq!(proj.build_dir_from_makefile, PathBuf::from("build"));
        assert_eq!(
            proj.elf_path_from_makefile,
            Some(PathBuf::from("build").join("stm32f103_cubemx_demo.elf"))
        );
        assert_eq!(proj.default_goal(), "all");
        assert!(proj.has_clean_goal);
        assert_eq!(proj.c_sources.len(), 3);
        assert_eq!(proj.asm_sources.len(), 1);
        assert_eq!(
            proj.c_defines,
            vec!["USE_HAL_DRIVER".to_string(), "STM32F103xB".to_string()]
        );
        assert_eq!(proj.c_includes.len(), 3);
        assert!(proj.cpu_flags.contains(&"-mcpu=cortex-m3".to_string()));
        assert!(proj.cpu_flags.contains(&"-mthumb".to_string()));

        let plan = build_makefile_clangd_database(
            &proj,
            Path::new(r"E:\demo"),
            Path::new(r"E:\demo\.pinara\derived\make-all"),
            Some(Path::new(
                r"E:\Toolchains\Arm GNU Toolchain arm-none-eabi\bin\arm-none-eabi-gcc.exe",
            )),
        );
        assert_eq!(plan.origin, DerivedDatabaseOrigin::Makefile);
        assert_eq!(plan.entries.len(), 3);
        assert!(
            plan.entries[0]
                .arguments
                .contains(&"-DUSE_HAL_DRIVER".to_string())
        );
        assert!(
            !plan.entries[0]
                .arguments
                .iter()
                .any(|a| a.starts_with("-MF"))
        );
    }
}
