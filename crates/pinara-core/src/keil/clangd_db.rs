use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::diagnostics::normalize_lexical_path;
use crate::keil::uvprojx::{
    KeilCompilerKind, KeilCoreKind, KeilCpuSummary, KeilFileType, KeilFpuKind, UvprojxProject,
    UvprojxTarget,
};
use crate::workspace::{FilePathKey, strip_windows_verbatim_prefix};

/// Filename of the optional AC5 keyword/intrinsic compatibility shim written into `.pinara/derived/<slug>/`.
pub const KEIL_AC5_CLANGD_SHIM_FILENAME: &str = "pinara_ac5_clangd_shim.h";

/// Origin of a `.pinara/derived/<slug>/compile_commands.json` database (§4.1 #3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DerivedDatabaseOrigin {
    KeilAc5,
    KeilAc6,
    Makefile,
}

impl DerivedDatabaseOrigin {
    pub const fn is_keil(self) -> bool {
        matches!(self, Self::KeilAc5 | Self::KeilAc6)
    }

    pub fn badge_label(self) -> &'static str {
        match self {
            Self::KeilAc5 | Self::KeilAc6 => crate::tr!("core.lsp.derived_badge_keil"),
            Self::Makefile => crate::tr!("core.lsp.derived_badge_makefile"),
        }
    }

    pub fn boundary_notice(self) -> &'static str {
        match self {
            Self::KeilAc5 | Self::KeilAc6 => crate::tr!("core.lsp.derived_notice_keil"),
            Self::Makefile => crate::tr!("core.lsp.derived_notice_makefile"),
        }
    }
}

/// One JSON entry in `compile_commands.json` using the unambiguous `arguments` array format.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DerivedCompileCommandEntry {
    pub directory: String,
    pub file: String,
    pub arguments: Vec<String>,
}

/// Pure domain output produced for `.pinara/derived/<slug>/compile_commands.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DerivedCompileDatabasePlan {
    pub origin: DerivedDatabaseOrigin,
    pub derived_dir: PathBuf,
    pub compile_commands_path: PathBuf,
    pub entries: Vec<DerivedCompileCommandEntry>,
    /// Optional AC5 pre-include shim (`(shim_file_path, shim_c_header_source)`).
    pub ac5_shim_file: Option<(PathBuf, String)>,
    /// Strictly confirmed `--query-driver` compiler paths (NEVER contains `armcc.exe` or `*`).
    pub query_drivers: Vec<PathBuf>,
}

impl DerivedCompileDatabasePlan {
    pub fn to_json_pretty(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(&self.entries)
    }
}

/// Inputs for generating a Keil AC5 / AC6 derived `compile_commands.json` (§4.1).
#[derive(Debug, Clone)]
pub struct KeilClangdDbInput<'a> {
    pub project: &'a UvprojxProject,
    pub target: &'a UvprojxTarget,
    /// Absolute directory containing the `.uvprojx` file (e.g. `<workspace>/MDK-ARM`).
    pub uvprojx_dir: &'a Path,
    /// Target-specific derived directory (`<workspace>/.pinara/derived/<slug>`).
    pub derived_dir: &'a Path,
    /// System include directories from the local AC5 or AC6 installation (`<AC5_OR_AC6>/include`).
    pub compiler_system_includes: &'a [PathBuf],
    /// Include directories resolved from local CMSIS-Pack / DFP packages.
    pub pack_include_dirs: &'a [PathBuf],
    /// Implicit device preprocessor defines resolved from the matching DFP `.pdsc` `<compile define="..."/>`.
    pub device_defines: &'a [String],
    /// Optional numeric `__ARMCC_VERSION` override probed from local compiler (e.g. `5060960` or `6220000`).
    pub probed_armcc_version_code: Option<u32>,
    /// Whether to generate and pre-include `pinara_ac5_clangd_shim.h` for AC5 targets.
    pub enable_ac5_shim: bool,
}

/// Maps a Keil `<Target>` CPU + FPU specification into standard Clang target triple and architecture flags (§4.1 #1).
pub fn map_keil_cpu_to_clang_flags(cpu: &KeilCpuSummary) -> Vec<String> {
    let mut flags = Vec::with_capacity(5);
    match &cpu.core {
        KeilCoreKind::CortexM0 => {
            flags.push("--target=thumbv6m-none-eabi".to_string());
            flags.push("-mcpu=cortex-m0".to_string());
            flags.push("-mfloat-abi=soft".to_string());
        }
        KeilCoreKind::CortexM0Plus => {
            flags.push("--target=thumbv6m-none-eabi".to_string());
            flags.push("-mcpu=cortex-m0plus".to_string());
            flags.push("-mfloat-abi=soft".to_string());
        }
        KeilCoreKind::CortexM3 => {
            flags.push("--target=thumbv7m-none-eabi".to_string());
            flags.push("-mcpu=cortex-m3".to_string());
            flags.push("-mfloat-abi=soft".to_string());
        }
        KeilCoreKind::CortexM4 => {
            flags.push("--target=thumbv7em-none-eabi".to_string());
            flags.push("-mcpu=cortex-m4".to_string());
            match cpu.fpu {
                KeilFpuKind::None => flags.push("-mfloat-abi=soft".to_string()),
                KeilFpuKind::SinglePrecision | KeilFpuKind::DoublePrecision => {
                    flags.push("-mfpu=fpv4-sp-d16".to_string());
                    flags.push("-mfloat-abi=hard".to_string());
                }
            }
        }
        KeilCoreKind::CortexM7 => {
            flags.push("--target=thumbv7em-none-eabi".to_string());
            flags.push("-mcpu=cortex-m7".to_string());
            match cpu.fpu {
                KeilFpuKind::None => flags.push("-mfloat-abi=soft".to_string()),
                KeilFpuKind::SinglePrecision => {
                    flags.push("-mfpu=fpv5-sp-d16".to_string());
                    flags.push("-mfloat-abi=hard".to_string());
                }
                KeilFpuKind::DoublePrecision => {
                    flags.push("-mfpu=fpv5-d16".to_string());
                    flags.push("-mfloat-abi=hard".to_string());
                }
            }
        }
        KeilCoreKind::CortexM23 => {
            flags.push("--target=thumbv8m.base-none-eabi".to_string());
            flags.push("-mcpu=cortex-m23".to_string());
            flags.push("-mfloat-abi=soft".to_string());
        }
        KeilCoreKind::CortexM33 => {
            flags.push("--target=thumbv8m.main-none-eabi".to_string());
            flags.push("-mcpu=cortex-m33".to_string());
            match cpu.fpu {
                KeilFpuKind::None => flags.push("-mfloat-abi=soft".to_string()),
                KeilFpuKind::SinglePrecision | KeilFpuKind::DoublePrecision => {
                    flags.push("-mfpu=fpv5-sp-d16".to_string());
                    flags.push("-mfloat-abi=hard".to_string());
                }
            }
        }
        KeilCoreKind::CortexM55 => {
            flags.push("--target=thumbv8.1m.main-none-eabi".to_string());
            flags.push("-mcpu=cortex-m55".to_string());
        }
        KeilCoreKind::CortexM85 => {
            flags.push("--target=thumbv8.1m.main-none-eabi".to_string());
            flags.push("-mcpu=cortex-m85".to_string());
        }
        KeilCoreKind::Other(_) => {
            flags.push("--target=thumbv7m-none-eabi".to_string());
            flags.push("-mcpu=cortex-m3".to_string());
        }
    }
    if cpu.big_endian {
        flags.push("-mbig-endian".to_string());
    }
    flags
}

/// Sanitizes raw Keil `<MiscControls>` flags for `clangd`, stripping incompatible `armcc` switches
/// (`--cpu`, `--apcs`, `--strict`, `-Otime`, `-Ospace`, `--split_sections`, `--diag_suppress`,
/// `--diag_error`, `--feedback`, `--xref`, `--omf_browse`, `--depend`, etc.) while preserving valid Clang flags (§4.1 #2).
pub fn sanitize_keil_flags_for_clangd(
    raw_misc: &str,
    compiler: KeilCompilerKind,
    is_cpp: bool,
    uvprojx_dir: &Path,
) -> Vec<String> {
    let tokens = tokenize_command_flags(raw_misc);
    let mut out = Vec::new();
    let mut i = 0usize;

    while i < tokens.len() {
        let tok = tokens[i].as_str();
        let lower = tok.to_ascii_lowercase();

        // Single-token or `--key=value` armcc-proprietary flags to drop
        let drop_prefixes = [
            "--cpu=",
            "--apcs=",
            "--diag_suppress=",
            "--diag_error=",
            "--diag_warning=",
            "--diag_remark=",
            "--diag_style=",
            "--feedback=",
            "--omf_browse=",
            "--depend=",
            "--depend_format=",
            "--list=",
            "--list_dir=",
            "--asm_dir=",
            "--obj_dir=",
            "--library_interface=",
            "--library_type=",
            "--locale=",
        ];
        if drop_prefixes.iter().any(|p| lower.starts_with(p)) {
            i += 1;
            continue;
        }

        // Two-token `--key <val>` armcc-proprietary flags to drop along with their value token
        let drop_with_arg = [
            "--cpu",
            "--apcs",
            "--diag_suppress",
            "--diag_error",
            "--diag_warning",
            "--diag_remark",
            "--diag_style",
            "--feedback",
            "--omf_browse",
            "--depend",
            "--depend_format",
            "--list_dir",
            "--asm_dir",
            "--obj_dir",
            "--library_interface",
            "--library_type",
            "--locale",
        ];
        if drop_with_arg.contains(&lower.as_str()) {
            i += if i + 1 < tokens.len() && !tokens[i + 1].starts_with('-') {
                2
            } else {
                1
            };
            continue;
        }

        // Standalone armcc / armclang switches unsupported by clangd
        if matches!(
            lower.as_str(),
            "--strict"
                | "--no_strict"
                | "-otime"
                | "-ospace"
                | "--split_sections"
                | "--xref"
                | "--thumb"
                | "--arm"
                | "--li"
                | "--bi"
                | "--interleave"
                | "--list"
                | "--asm"
                | "--no_depend_system_headers"
                | "--multibyte_chars"
                | "--signed_chars"
                | "--unsigned_chars"
                | "-fno-ropi"
                | "-fno-rwpi"
                | "-fropi"
                | "-frwpi"
                | "-warmcc-pragma-push-pop"
                | "-wno-armcc-pragma-push-pop"
                | "-wno-packed"
        ) {
            if lower == "--signed_chars" {
                out.push("-fsigned-char".to_string());
            } else if lower == "--unsigned_chars" {
                out.push("-funsigned-char".to_string());
            }
            i += 1;
            continue;
        }

        // Convert `--preinclude=<file>` / `--preinclude <file>` / `-include <file>` / `--include=<file>`
        // / `-imacros <file>` / `--imacros=<file>` to paths normalized against `uvprojx_dir`.
        if let Some(inc_file) = tok
            .strip_prefix("--preinclude=")
            .or_else(|| tok.strip_prefix("--include="))
        {
            let resolved = resolve_include_against(uvprojx_dir, Path::new(inc_file));
            out.push("-include".to_string());
            out.push(resolved.to_string_lossy().into_owned());
            i += 1;
            continue;
        }
        if matches!(lower.as_str(), "--preinclude" | "-include" | "--include")
            && i + 1 < tokens.len()
        {
            let resolved = resolve_include_against(uvprojx_dir, Path::new(&tokens[i + 1]));
            out.push("-include".to_string());
            out.push(resolved.to_string_lossy().into_owned());
            i += 2;
            continue;
        }
        if let Some(mac_file) = tok.strip_prefix("--imacros=") {
            let resolved = resolve_include_against(uvprojx_dir, Path::new(mac_file));
            out.push("-imacros".to_string());
            out.push(resolved.to_string_lossy().into_owned());
            i += 1;
            continue;
        }
        if matches!(lower.as_str(), "-imacros" | "--imacros") && i + 1 < tokens.len() {
            let resolved = resolve_include_against(uvprojx_dir, Path::new(&tokens[i + 1]));
            out.push("-imacros".to_string());
            out.push(resolved.to_string_lossy().into_owned());
            i += 2;
            continue;
        }

        // Map AC5 dialect standard flags
        if lower == "--c99" {
            if !is_cpp {
                out.push("-std=c99".to_string());
            }
            i += 1;
            continue;
        }
        if lower == "--gnu" {
            out.push("-fms-extensions".to_string());
            i += 1;
            continue;
        }
        if lower == "--cpp11" {
            if is_cpp {
                out.push("-std=c++11".to_string());
            }
            i += 1;
            continue;
        }
        if lower == "--cpp" {
            i += 1;
            continue;
        }

        // Normalize relative `-I<dir>`, `-I <dir>`, `-isystem <dir>`, `-iquote <dir>`, `-idirafter <dir>` against `uvprojx_dir`
        if matches!(tok, "-I" | "-isystem" | "-iquote" | "-idirafter") && i + 1 < tokens.len() {
            let resolved = resolve_include_against(uvprojx_dir, Path::new(&tokens[i + 1]));
            out.push(tok.to_string());
            out.push(resolved.to_string_lossy().into_owned());
            i += 2;
            continue;
        }
        if let Some(rel_inc) = tok.strip_prefix("-isystem")
            && !rel_inc.is_empty()
        {
            let resolved = resolve_include_against(uvprojx_dir, Path::new(rel_inc));
            out.push("-isystem".to_string());
            out.push(resolved.to_string_lossy().into_owned());
            i += 1;
            continue;
        }
        if let Some(rel_inc) = tok.strip_prefix("-I")
            && !rel_inc.is_empty()
        {
            let resolved = resolve_include_against(uvprojx_dir, Path::new(rel_inc));
            out.push(format!("-I{}", resolved.display()));
            i += 1;
            continue;
        }

        // In AC5 mode, ignore unknown double-dash `--...` armcc flags rather than breaking clangd AST
        if compiler == KeilCompilerKind::Ac5
            && tok.starts_with("--")
            && !tok.starts_with("--target=")
        {
            i += 1;
            continue;
        }

        out.push(tok.to_string());
        i += 1;
    }

    out
}

/// Content of `.pinara/derived/<slug>/pinara_ac5_clangd_shim.h` (§4.1 #2).
///
/// Guarded strictly under `#ifdef __clang__`, avoids function-like macro collisions with
/// Clang's `<arm_acle.h>` and CMSIS `cmsis_clang.h`, and ensures legacy AC5 code using
/// `__weak`, `__packed`, `__irq`, `__align`, and ACLE intrinsics parses without false red squiggles.
pub fn keil_ac5_clangd_shim_contents() -> String {
    r#"/* Auto-generated by Pinara in .pinara/derived/ for clangd AC5 compatibility.
 * Never included during real UV4 / armcc builds; user source files remain untouched.
 */
#ifndef PINARA_AC5_CLANGD_SHIM_H
#define PINARA_AC5_CLANGD_SHIM_H

#ifdef __clang__

#ifndef __weak
#define __weak __attribute__((weak))
#endif

#ifndef __packed
#define __packed __attribute__((packed))
#endif

#ifndef __irq
#define __irq
#endif

#ifndef __value_in_regs
#define __value_in_regs
#endif

#ifndef __pure
#define __pure __attribute__((const))
#endif

#ifndef __inline
#define __inline inline
#endif

#ifndef __forceinline
#define __forceinline __attribute__((always_inline)) inline
#endif

#ifndef __align
#define __align(x) __attribute__((aligned(x)))
#endif

#ifndef __INTADDR__
#define __INTADDR__(expr) ((unsigned int)(expr))
#endif

#ifndef __promise
#define __promise(expr) ((void)0)
#endif

#ifndef __softfp
#define __softfp
#endif

#if defined(__has_include)
#if defined(__ARM_ACLE) && __has_include(<arm_acle.h>)
#include <arm_acle.h>
#endif
#endif

#ifndef __ARM_ACLE_H
static __inline__ void __attribute__((__always_inline__)) __nop(void) { __builtin_arm_nop(); }
static __inline__ void __attribute__((__always_inline__)) __wfi(void) { __builtin_arm_wfi(); }
static __inline__ void __attribute__((__always_inline__)) __wfe(void) { __builtin_arm_wfe(); }
static __inline__ void __attribute__((__always_inline__)) __sev(void) { __builtin_arm_sev(); }
#endif

static __inline__ unsigned int __attribute__((__always_inline__)) __current_sp(void) {
    return 0U;
}

static __inline__ unsigned int __attribute__((__always_inline__)) __current_pc(void) {
    return 0U;
}

static __inline__ unsigned int __attribute__((__always_inline__)) __return_address(void) {
    return 0U;
}

#endif /* __clang__ */
#endif /* PINARA_AC5_CLANGD_SHIM_H */
"#
    .to_string()
}

/// Builds a sanitized `compile_commands.json` plan for a Keil `.uvprojx` `<Target>` (§4.1).
///
/// Strictly enforces Red Line #4: NEVER places `armcc.exe` into `query_drivers`.
pub fn build_keil_clangd_database(input: KeilClangdDbInput<'_>) -> DerivedCompileDatabasePlan {
    let clean_uvprojx_dir = strip_windows_verbatim_prefix(input.uvprojx_dir);
    let clean_derived_dir = strip_windows_verbatim_prefix(input.derived_dir);
    let compile_commands_path = clean_derived_dir.join("compile_commands.json");

    let origin = match input.target.compiler {
        KeilCompilerKind::Ac5 => DerivedDatabaseOrigin::KeilAc5,
        KeilCompilerKind::Ac6 => DerivedDatabaseOrigin::KeilAc6,
    };

    let ac5_shim_file = if input.target.compiler == KeilCompilerKind::Ac5 && input.enable_ac5_shim {
        Some((
            clean_derived_dir.join(KEIL_AC5_CLANGD_SHIM_FILENAME),
            keil_ac5_clangd_shim_contents(),
        ))
    } else {
        None
    };

    let default_version_code = match input.target.compiler {
        KeilCompilerKind::Ac5 => 5_060_960,
        KeilCompilerKind::Ac6 => 6_220_000,
    };
    let version_code = input
        .probed_armcc_version_code
        .or_else(|| input.target.pcc_used_version_code())
        .unwrap_or(default_version_code);

    let arch_flags = map_keil_cpu_to_clang_flags(&input.target.cpu);
    let resolved_files = input.target.resolved_files(&input.project.rte_files);

    // Deduplicate system + pack include dirs while preserving order
    let mut system_includes = Vec::new();
    let mut seen_sys = Vec::new();
    for dir in input
        .compiler_system_includes
        .iter()
        .chain(input.pack_include_dirs.iter())
    {
        let clean = strip_windows_verbatim_prefix(dir);
        let key = FilePathKey::from_path(&clean);
        if !seen_sys.contains(&key) {
            seen_sys.push(key);
            system_includes.push(clean);
        }
    }

    let mut entries = Vec::new();
    let dir_str = clean_uvprojx_dir.to_string_lossy().into_owned();

    for src in resolved_files {
        if !src.included_in_build {
            continue;
        }
        let is_cpp = match src.file_type {
            KeilFileType::CSource => false,
            KeilFileType::CppSource => true,
            _ => continue,
        };

        let abs_file = resolve_include_against(&clean_uvprojx_dir, &src.path_from_uvprojx_dir);
        let file_str = abs_file.to_string_lossy().into_owned();

        let mut args = Vec::with_capacity(32);
        args.push(if is_cpp {
            "clang++".to_string()
        } else {
            "clang".to_string()
        });
        args.extend(arch_flags.iter().cloned());
        args.push("-Wno-unknown-warning-option".to_string());

        // Language standard
        if let Some(std_flag) = resolve_keil_std_flag(
            input.target.compiler,
            is_cpp,
            src.c99,
            src.gnu,
            src.v6_lang,
            src.v6_lang_p,
        ) {
            args.push(std_flag.to_string());
        }

        // ARM ABI & `.uvprojx` char/enum/wchar options
        args.push(
            if src.plain_char_signed {
                "-fsigned-char"
            } else {
                "-funsigned-char"
            }
            .to_string(),
        );
        args.push(
            if src.short_enums {
                "-fshort-enums"
            } else {
                "-fno-short-enums"
            }
            .to_string(),
        );
        args.push(
            if src.short_wchar {
                "-fshort-wchar"
            } else {
                "-fno-short-wchar"
            }
            .to_string(),
        );
        if is_cpp && !src.v6_rtti {
            args.push("-fno-rtti".to_string());
        }

        // Compiler identity macros (§4.1 #2)
        match input.target.compiler {
            KeilCompilerKind::Ac5 => {
                args.push("-fms-extensions".to_string());
                args.push("-D__CC_ARM=1".to_string());
                args.push(format!("-D__ARMCC_VERSION={version_code}"));
                args.push("-D__arm__=1".to_string());
                args.push("-D__THUMB__=1".to_string());
            }
            KeilCompilerKind::Ac6 => {
                args.push(format!("-D__ARMCC_VERSION={version_code}"));
                args.push(format!("-D__ARMCLANG_VERSION={version_code}"));
            }
        }
        if input.target.use_microlib {
            args.push("-D__MICROLIB=1".to_string());
        }

        // System & CMSIS-Pack include paths
        for sys_inc in &system_includes {
            args.push("-isystem".to_string());
            args.push(sys_inc.to_string_lossy().into_owned());
        }

        // Project / Group / File include paths
        let mut seen_inc = Vec::new();
        for inc in &src.include_paths {
            let resolved = resolve_include_against(&clean_uvprojx_dir, inc);
            let key = FilePathKey::from_path(&resolved);
            if !seen_inc.contains(&key) {
                seen_inc.push(key);
                args.push(format!("-I{}", resolved.display()));
            }
        }

        // Implicit DFP `.pdsc` device defines (e.g. `STM32F10X_MD`) unless explicitly defined/undefined
        for dev_def in input.device_defines {
            let dev_key = dev_def.split('=').next().unwrap_or(dev_def).trim();
            let already_set = src
                .defines
                .iter()
                .any(|d| d.split('=').next().unwrap_or(d).trim() == dev_key)
                || src.undefines.iter().any(|u| u.trim() == dev_key);
            if !dev_key.is_empty() && !already_set {
                args.push(format!("-D{dev_def}"));
            }
        }

        // Project / Group / File defines & undefines
        for def in &src.defines {
            args.push(format!("-D{def}"));
        }
        for undef in &src.undefines {
            args.push(format!("-U{undef}"));
        }

        // Optional AC5 compatibility shim header
        if let Some((shim_path, _)) = &ac5_shim_file {
            args.push("-include".to_string());
            args.push(shim_path.to_string_lossy().into_owned());
        }

        // Sanitized misc controls
        let extra = sanitize_keil_flags_for_clangd(
            &src.misc_controls,
            input.target.compiler,
            is_cpp,
            &clean_uvprojx_dir,
        );
        args.extend(extra);

        args.push("-c".to_string());
        args.push(file_str.clone());

        entries.push(DerivedCompileCommandEntry {
            directory: dir_str.clone(),
            file: file_str,
            arguments: args,
        });
    }

    DerivedCompileDatabasePlan {
        origin,
        derived_dir: clean_derived_dir,
        compile_commands_path,
        entries,
        ac5_shim_file,
        // Red Line #4: Never pass armcc.exe to clangd --query-driver; system headers are injected explicitly via -isystem.
        query_drivers: Vec::new(),
    }
}

fn resolve_keil_std_flag(
    compiler: KeilCompilerKind,
    is_cpp: bool,
    c99: bool,
    gnu: bool,
    v6_lang: u8,
    v6_lang_p: u8,
) -> Option<&'static str> {
    match compiler {
        KeilCompilerKind::Ac5 => {
            if is_cpp {
                Some("-std=gnu++03")
            } else if c99 {
                Some(if gnu { "-std=gnu99" } else { "-std=c99" })
            } else {
                Some(if gnu { "-std=gnu90" } else { "-std=c90" })
            }
        }
        KeilCompilerKind::Ac6 => {
            if is_cpp {
                Some(match v6_lang_p {
                    1 => "-std=c++98",
                    2 => "-std=gnu++98",
                    3 => "-std=c++11",
                    4 => "-std=gnu++11",
                    5 => "-std=c++14",
                    6 => "-std=c++03",
                    7 => "-std=gnu++14",
                    8 => "-std=c++17",
                    9 => "-std=gnu++17",
                    _ => "-std=gnu++14",
                })
            } else {
                Some(match v6_lang {
                    1 => "-std=c90",
                    2 => "-std=gnu90",
                    3 => "-std=c99",
                    4 => "-std=gnu99",
                    5 => "-std=c11",
                    6 => "-std=gnu11",
                    _ => "-std=gnu11",
                })
            }
        }
    }
}

fn resolve_include_against(base_dir: &Path, path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    let is_abs = crate::diagnostics::starts_with_windows_drive(&raw)
        || raw.starts_with("\\\\")
        || path.is_absolute();
    if is_abs {
        normalize_lexical_path(path)
    } else {
        normalize_lexical_path(&base_dir.join(path))
    }
}

/// Structured representation of a Keil `UV4.exe -o` compiler invocation banner line
/// (e.g. `*** Using Compiler 'V6.24', folder: 'E:\Keil_v5\ARM\ARMCLANG\Bin'`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Uv4CompilerBanner {
    pub raw_line: String,
    pub family: Option<KeilCompilerKind>,
    pub version_label: Option<String>,
    pub version_code: Option<u32>,
    pub folder: Option<PathBuf>,
}

/// Parses a numeric `__ARMCC_VERSION` code (`6MMppbb` for AC6, `5MMbbbb` for AC5) from compiler
/// `--version` / `--vsn` output, `UV4` banner text, or `<pCCUsed>` version strings.
pub fn parse_keil_armcc_version_code(text: &str, expected_kind: KeilCompilerKind) -> Option<u32> {
    let expected_major = match expected_kind {
        KeilCompilerKind::Ac5 => 5u32,
        KeilCompilerKind::Ac6 => 6u32,
    };

    // 1. Direct `#define __ARMCC_VERSION <7-digit>` or `<pCCUsed>` 7-digit prefix
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("#define __ARMCC_VERSION")
            && let Some(tok) = rest.split_whitespace().next()
            && let Ok(code) = tok.parse::<u32>()
            && code / 1_000_000 == expected_major
        {
            return Some(code);
        }
        if let Some((head, _)) = trimmed.split_once("::")
            && let Ok(code) = head.trim().parse::<u32>()
            && code / 1_000_000 == expected_major
        {
            return Some(code);
        }
    }

    let parse_line_for_kind = |line: &str| -> Option<u32> {
        let build_num = extract_keil_build_number(line);
        for raw_tok in line.split(|c: char| {
            c.is_whitespace() || matches!(c, '\'' | '"' | ',' | ';' | '(' | ')' | '[' | ']')
        }) {
            let clean = raw_tok.trim().trim_start_matches(['v', 'V']);
            if clean.is_empty() {
                continue;
            }
            if let Ok(code) = clean.parse::<u32>()
                && code / 1_000_000 == expected_major
            {
                return Some(code);
            }
            let ver_core = clean.split_once('u').map(|(head, _)| head).unwrap_or(clean);
            let mut segs = ver_core.split('.');
            let Some(maj_str) = segs.next() else {
                continue;
            };
            let Some(min_str) = segs.next() else {
                continue;
            };
            let Ok(maj) = maj_str.parse::<u32>() else {
                continue;
            };
            if maj != expected_major {
                continue;
            }
            let min_digits: String = min_str.chars().take_while(char::is_ascii_digit).collect();
            if min_digits.is_empty() {
                continue;
            }
            let Ok(minor) = min_digits.parse::<u32>() else {
                continue;
            };
            return match expected_kind {
                KeilCompilerKind::Ac6 => {
                    let patch = segs
                        .next()
                        .and_then(|p| {
                            let d: String = p.chars().take_while(char::is_ascii_digit).collect();
                            (!d.is_empty()).then(|| d.parse::<u32>().ok())?
                        })
                        .unwrap_or(0);
                    Some(maj * 1_000_000 + minor.min(99) * 10_000 + patch.min(99) * 100)
                }
                KeilCompilerKind::Ac5 => {
                    let bld = build_num.unwrap_or(0);
                    Some(maj * 1_000_000 + minor.min(99) * 10_000 + bld.min(9999))
                }
            };
        }
        None
    };

    // 2. Prefer `Component:` lines in real `armclang --version` / `armcc --vsn` output
    //    so `Product: MDK Plus 5.43` never shadows `Component: Arm Compiler ...`
    for line in text.lines() {
        let lower = line.trim_start().to_ascii_lowercase();
        if lower.starts_with("component:")
            && let Some(code) = parse_line_for_kind(line)
        {
            return Some(code);
        }
    }

    // 3. Scan remaining lines skipping `Product:` lines
    for line in text.lines() {
        let lower = line.trim_start().to_ascii_lowercase();
        if lower.starts_with("product:") {
            continue;
        }
        if let Some(code) = parse_line_for_kind(line) {
            return Some(code);
        }
    }

    None
}

fn extract_keil_build_number(text: &str) -> Option<u32> {
    let lower = text.to_ascii_lowercase();
    let idx = lower.find("build")?;
    let after = &text[idx + "build".len()..];
    let digits: String = after
        .trim_start_matches(|c: char| c.is_whitespace() || c == ':' || c == '#')
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    (!digits.is_empty()).then(|| digits.parse::<u32>().ok())?
}

/// Returns `true` when two `__ARMCC_VERSION` codes belong to the same Keil compiler release
/// (ignoring AC6's internal 2-digit build suffix such as `6240002` vs `6240000`, while detecting
/// same-family release drift such as AC6 `6.24` vs `6.19` or AC5 `5.06 build 960` vs `build 750`).
pub fn keil_version_codes_compatible(a: u32, b: u32, kind: KeilCompilerKind) -> bool {
    if a / 1_000_000 != b / 1_000_000 {
        return false;
    }
    match kind {
        KeilCompilerKind::Ac6 => a / 100 == b / 100,
        KeilCompilerKind::Ac5 => {
            if !a.is_multiple_of(10_000) && !b.is_multiple_of(10_000) {
                a == b
            } else {
                a / 10_000 == b / 10_000
            }
        }
    }
}

/// Formats a numeric `__ARMCC_VERSION` code into a concise human-readable release string.
pub fn format_keil_version_code(code: u32, kind: KeilCompilerKind) -> String {
    let maj = code / 1_000_000;
    let min = (code / 10_000) % 100;
    match kind {
        KeilCompilerKind::Ac6 => {
            let patch = (code / 100) % 100;
            if patch > 0 {
                format!("AC6 V{maj}.{min}.{patch}")
            } else {
                format!("AC6 V{maj}.{min}")
            }
        }
        KeilCompilerKind::Ac5 => {
            let build = code % 10_000;
            if build > 0 {
                format!("AC5 V{maj}.{min:02} (build {build})")
            } else {
                format!("AC5 V{maj}.{min:02}")
            }
        }
    }
}

/// Parses a `UV4.exe -o` compiler banner line into family, version label/code, and compiler folder.
pub fn parse_uv4_compiler_banner(line: &str) -> Option<Uv4CompilerBanner> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();

    let mut version_label = None;
    let mut folder = None;
    if let Some(using_idx) = lower.find("using compiler") {
        let after_using = &trimmed[using_idx + "using compiler".len()..];
        if let Some(q1) = after_using.find('\'') {
            let rest = &after_using[q1 + 1..];
            if let Some(q2) = rest.find('\'') {
                let ver = rest[..q2].trim();
                if !ver.is_empty() {
                    version_label = Some(ver.to_string());
                }
            }
        }
    }
    if let Some(folder_idx) = lower.find("folder:") {
        let after_folder = &trimmed[folder_idx + "folder:".len()..];
        if let Some(q1) = after_folder.find('\'') {
            let rest = &after_folder[q1 + 1..];
            if let Some(q2) = rest.find('\'') {
                let dir_str = rest[..q2].trim();
                if !dir_str.is_empty() {
                    folder = Some(strip_windows_verbatim_prefix(Path::new(dir_str)));
                }
            }
        }
    }

    let family = if version_label
        .as_deref()
        .is_some_and(|v| v.trim_start_matches(['v', 'V']).starts_with("6."))
        || lower.contains("armclang")
        || lower.contains("'v6.")
    {
        Some(KeilCompilerKind::Ac6)
    } else if version_label
        .as_deref()
        .is_some_and(|v| v.trim_start_matches(['v', 'V']).starts_with("5."))
        || lower.contains("armcc")
        || lower.contains("arm_compiler_5")
        || lower.contains("'v5.")
    {
        Some(KeilCompilerKind::Ac5)
    } else {
        None
    };

    if family.is_none() && version_label.is_none() && folder.is_none() {
        return None;
    }

    let version_code = family.and_then(|fam| {
        version_label
            .as_deref()
            .and_then(|v| parse_keil_armcc_version_code(v, fam))
            .or_else(|| parse_keil_armcc_version_code(trimmed, fam))
    });

    Some(Uv4CompilerBanner {
        raw_line: trimmed.to_string(),
        family,
        version_label,
        version_code,
        folder,
    })
}

pub fn tokenize_command_flags(raw: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;

    for ch in raw.chars() {
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            } else {
                cur.push(ch);
            }
        } else if ch == '"' || ch == '\'' {
            quote = Some(ch);
        } else if ch.is_whitespace() {
            if !cur.is_empty() {
                tokens.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(ch);
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keil::uvprojx::parse_uvprojx_str;

    #[test]
    fn maps_all_cortex_m_cores_and_fpus_to_exact_clang_triples() {
        let mk = |core: KeilCoreKind, fpu: KeilFpuKind| KeilCpuSummary {
            core,
            fpu,
            big_endian: false,
            clock_hz: None,
            irom: None,
            iram: None,
            raw_cpu: None,
        };

        assert_eq!(
            map_keil_cpu_to_clang_flags(&mk(KeilCoreKind::CortexM0Plus, KeilFpuKind::None)),
            vec![
                "--target=thumbv6m-none-eabi",
                "-mcpu=cortex-m0plus",
                "-mfloat-abi=soft"
            ]
        );
        assert_eq!(
            map_keil_cpu_to_clang_flags(&mk(KeilCoreKind::CortexM3, KeilFpuKind::None)),
            vec![
                "--target=thumbv7m-none-eabi",
                "-mcpu=cortex-m3",
                "-mfloat-abi=soft"
            ]
        );
        assert_eq!(
            map_keil_cpu_to_clang_flags(&mk(KeilCoreKind::CortexM4, KeilFpuKind::None)),
            vec![
                "--target=thumbv7em-none-eabi",
                "-mcpu=cortex-m4",
                "-mfloat-abi=soft"
            ]
        );
        assert_eq!(
            map_keil_cpu_to_clang_flags(&mk(KeilCoreKind::CortexM4, KeilFpuKind::SinglePrecision)),
            vec![
                "--target=thumbv7em-none-eabi",
                "-mcpu=cortex-m4",
                "-mfpu=fpv4-sp-d16",
                "-mfloat-abi=hard"
            ]
        );
        assert_eq!(
            map_keil_cpu_to_clang_flags(&mk(KeilCoreKind::CortexM7, KeilFpuKind::DoublePrecision)),
            vec![
                "--target=thumbv7em-none-eabi",
                "-mcpu=cortex-m7",
                "-mfpu=fpv5-d16",
                "-mfloat-abi=hard"
            ]
        );
        assert_eq!(
            map_keil_cpu_to_clang_flags(&mk(KeilCoreKind::CortexM33, KeilFpuKind::SinglePrecision)),
            vec![
                "--target=thumbv8m.main-none-eabi",
                "-mcpu=cortex-m33",
                "-mfpu=fpv5-sp-d16",
                "-mfloat-abi=hard"
            ]
        );
    }

    #[test]
    fn strips_armcc_proprietary_flags_injects_identity_macros_and_never_uses_armcc_query_driver() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<Project>
  <Targets>
    <Target>
      <TargetName>F103_StdLib</TargetName>
      <pCCUsed>5060960::V5.06 update 7 (build 960)::ARMCC</pCCUsed>
      <uAC6>0</uAC6>
      <TargetOption>
        <TargetCommonOption>
          <Device>STM32F103C8</Device>
          <Cpu>IRAM(0x20000000,0x5000) IROM(0x08000000,0x10000) CPUTYPE("Cortex-M3") ELITTLE</Cpu>
          <OutputDirectory>.\Obj\</OutputDirectory>
          <OutputName>app</OutputName>
        </TargetCommonOption>
        <TargetArmAds>
          <ArmAdsMisc><useUlib>1</useUlib></ArmAdsMisc>
          <Cads>
            <uC99>1</uC99>
            <VariousControls>
              <MiscControls>--cpu Cortex-M3 --apcs=interwork --strict -Otime --split_sections --diag_suppress=177,550 --feedback=fb.txt --omf_browse .\Obj\main.crf --depend .\Obj\main.d -Wall</MiscControls>
              <Define>STM32F10X_MD, USE_STDPERIPH_DRIVER</Define>
              <IncludePath>..\User;..\Libraries\CMSIS</IncludePath>
            </VariousControls>
          </Cads>
        </TargetArmAds>
      </TargetOption>
      <Groups>
        <Group>
          <GroupName>User</GroupName>
          <Files>
            <File>
              <FileName>main.c</FileName>
              <FileType>1</FileType>
              <FilePath>..\User\main.c</FilePath>
            </File>
            <File>
              <FileName>startup.s</FileName>
              <FileType>2</FileType>
              <FilePath>..\User\startup.s</FilePath>
            </File>
          </Files>
        </Group>
      </Groups>
    </Target>
  </Targets>
</Project>"#;
        let proj = parse_uvprojx_str(xml, "Project/app.uvprojx").unwrap();
        let target = &proj.targets[0];
        let plan = build_keil_clangd_database(KeilClangdDbInput {
            project: &proj,
            target,
            uvprojx_dir: Path::new(r"E:\demo\Project"),
            derived_dir: Path::new(r"E:\demo\.pinara\derived\keil-f103"),
            compiler_system_includes: &[PathBuf::from(r"E:\Keil_v5\ARM\ARMCC\include")],
            pack_include_dirs: &[PathBuf::from(
                r"E:\Keil_v5\ARM\PACK\ARM\CMSIS\5.9.0\CMSIS\Core\Include",
            )],
            device_defines: &["STM32F10X_MD".to_string()],
            probed_armcc_version_code: None,
            enable_ac5_shim: true,
        });

        assert_eq!(plan.origin, DerivedDatabaseOrigin::KeilAc5);
        assert!(
            plan.query_drivers.is_empty(),
            "AC5 must never pass query_drivers"
        );
        assert!(plan.ac5_shim_file.is_some());
        assert_eq!(plan.entries.len(), 1);
        let args = &plan.entries[0].arguments;
        assert!(args.contains(&"--target=thumbv7m-none-eabi".to_string()));
        assert!(args.contains(&"-mcpu=cortex-m3".to_string()));
        assert!(args.contains(&"-D__CC_ARM=1".to_string()));
        assert!(args.contains(&"-D__ARMCC_VERSION=5060960".to_string()));
        assert!(args.contains(&"-D__MICROLIB=1".to_string()));
        assert!(args.contains(&"-Wall".to_string()));
        assert!(!args.iter().any(|a| a.contains("--apcs")
            || a.contains("--diag_suppress")
            || a.contains("-Otime")
            || a.contains("--split_sections")
            || a.contains("--omf_browse")
            || a.contains("--depend")));
    }
}
