use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use encoding_rs::{GB18030, UTF_16BE, UTF_16LE};
use serde::{Deserialize, Serialize};

use crate::build::normalize_relative_project_file;
use crate::diagnostics::normalize_lexical_path;

const MAX_XML_DEPTH: usize = 64;

/// Keil ARM compiler generation selected by a `<Target>` (`<uAC6>` & `<pCCUsed>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeilCompilerKind {
    /// Arm Compiler 5 (`armcc` / `armasm`, `<uAC6>0</uAC6>`).
    Ac5,
    /// Arm Compiler 6 (`armclang`, `<uAC6>1</uAC6>`).
    Ac6,
}

impl KeilCompilerKind {
    pub const fn badge_label(self) -> &'static str {
        match self {
            Self::Ac5 => "AC5",
            Self::Ac6 => "AC6",
        }
    }
}

/// Output artifact kind declared by a Keil `<Target>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeilOutputKind {
    /// Executable firmware image (`.axf` / `.elf`); eligible for flash & debug.
    Executable,
    /// Static library (`.lib`); flash & debug must be disabled (§3.2.1).
    StaticLibrary,
}

impl KeilOutputKind {
    pub const fn is_executable(self) -> bool {
        matches!(self, Self::Executable)
    }
}

/// Cortex-M / ARM processor core extracted from `<Cpu>` / `<AdsCpuType>` / `<Device>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeilCoreKind {
    CortexM0,
    CortexM0Plus,
    CortexM3,
    CortexM4,
    CortexM7,
    CortexM23,
    CortexM33,
    CortexM55,
    CortexM85,
    Other(String),
}

/// FPU capability extracted from `<Cpu>` (`FPU2` / `FPU3`) and `<RvdsVP>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeilFpuKind {
    #[default]
    None,
    SinglePrecision,
    DoublePrecision,
}

/// Contiguous address range parsed from `<Cpu>` (`IROM(...)` / `IRAM(...)`) or `<OnChipMemories>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeilMemoryRange {
    pub start: u64,
    pub size: u64,
}

/// Structured CPU & on-chip memory summary for a Keil `<Target>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeilCpuSummary {
    pub core: KeilCoreKind,
    pub fpu: KeilFpuKind,
    pub big_endian: bool,
    pub clock_hz: Option<u64>,
    pub irom: Option<KeilMemoryRange>,
    pub iram: Option<KeilMemoryRange>,
    pub raw_cpu: Option<String>,
}

/// Custom user command slot in `<BeforeCompile>`, `<BeforeMake>`, or `<AfterMake>`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeilBuildHook {
    pub run_prog1: bool,
    pub prog1_command: String,
    pub run_prog2: bool,
    pub prog2_command: String,
}

impl KeilBuildHook {
    pub fn active_commands(&self) -> Vec<&str> {
        let mut cmds = Vec::new();
        if self.run_prog1 && !self.prog1_command.trim().is_empty() {
            cmds.push(self.prog1_command.trim());
        }
        if self.run_prog2 && !self.prog2_command.trim().is_empty() {
            cmds.push(self.prog2_command.trim());
        }
        cmds
    }

    pub fn has_active_commands(&self) -> bool {
        !self.active_commands().is_empty()
    }
}

/// Keil `<FileType>` classification in `.uvprojx`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeilFileType {
    CSource,
    AsmSource,
    Object,
    Library,
    Header,
    Custom,
    CppSource,
    ImageOrText,
    Unknown(u8),
}

impl KeilFileType {
    pub const fn from_code(code: u8) -> Self {
        match code {
            1 => Self::CSource,
            2 => Self::AsmSource,
            3 => Self::Object,
            4 => Self::Library,
            5 => Self::Header,
            6 | 9 => Self::Custom,
            7 | 8 => Self::CppSource,
            _ => Self::Unknown(code),
        }
    }

    pub fn infer_from_path_if_unknown(self, path: &Path) -> Self {
        if !matches!(self, Self::Unknown(_)) {
            return self;
        }
        match path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .as_deref()
        {
            Some("c") => Self::CSource,
            Some("cpp" | "cc" | "cxx") => Self::CppSource,
            Some("s" | "asm") => Self::AsmSource,
            Some("h" | "hpp" | "hh") => Self::Header,
            Some("lib" | "a") => Self::Library,
            Some("o" | "obj") => Self::Object,
            _ => self,
        }
    }
}

/// Per-group or per-file C/C++/ASM option overrides (`2` in `.uvprojx` XML means inherit).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeilFileCompileOptions {
    /// `Some(false)` when `<IncludeInBuild>0</IncludeInBuild>`, `Some(true)` when `1`, `None` when inherited (`2` or omitted).
    pub include_in_build: Option<bool>,
    pub custom_argument: Option<String>,
    pub optim: Option<u8>,
    pub o_time: Option<bool>,
    pub one_elf_section_per_func: Option<bool>,
    pub strict: Option<bool>,
    pub c99: Option<bool>,
    pub gnu: Option<bool>,
    pub plain_char_signed: Option<bool>,
    pub short_enums: Option<bool>,
    pub short_wchar: Option<bool>,
    pub v6_rtti: Option<bool>,
    pub execute_only: Option<bool>,
    #[serde(default)]
    pub ropi: Option<bool>,
    #[serde(default)]
    pub rwpi: Option<bool>,
    #[serde(default)]
    pub lto_enabled: Option<bool>,
    #[serde(default)]
    pub always_build: Option<bool>,
    #[serde(default)]
    pub use_clang_assembler: Option<bool>,
    pub v6_lang: Option<u8>,
    pub v6_lang_p: Option<u8>,
    pub c_defines: Vec<String>,
    pub c_undefines: Vec<String>,
    /// Normalized relative to `.uvprojx` directory (or absolute if absolute in `.uvprojx`).
    pub c_include_paths: Vec<PathBuf>,
    pub c_misc_controls: String,
    pub asm_defines: Vec<String>,
    pub asm_undefines: Vec<String>,
    pub asm_include_paths: Vec<PathBuf>,
    pub asm_misc_controls: String,
}

/// Raw file entry inside a `<Group>` in `.uvprojx`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UvprojxSourceFile {
    pub file_name: String,
    pub file_type: KeilFileType,
    pub raw_file_path: String,
    /// Path relative to the `.uvprojx` directory (normalized `/` or `\`, preserving absolute if external).
    pub path_from_uvprojx_dir: PathBuf,
    pub options: KeilFileCompileOptions,
}

/// `<Group>` inside a Keil `<Target>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UvprojxGroup {
    pub group_name: String,
    pub options: KeilFileCompileOptions,
    pub files: Vec<UvprojxSourceFile>,
}

/// Effective flattened source/object/library file for a specific `<Target>` after evaluating
/// group-level and file-level `<IncludeInBuild>` inheritance and merging compiler options.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeilResolvedSourceFile {
    pub group_name: String,
    pub file_name: String,
    pub file_type: KeilFileType,
    /// Path relative to the `.uvprojx` directory (or absolute if outside).
    pub path_from_uvprojx_dir: PathBuf,
    pub included_in_build: bool,
    pub custom_argument: Option<String>,
    pub optim: u8,
    pub o_time: bool,
    pub one_elf_section_per_func: bool,
    pub strict: bool,
    pub c99: bool,
    pub gnu: bool,
    pub plain_char_signed: bool,
    pub short_enums: bool,
    pub short_wchar: bool,
    pub v6_rtti: bool,
    pub execute_only: bool,
    #[serde(default)]
    pub ropi: bool,
    #[serde(default)]
    pub rwpi: bool,
    #[serde(default)]
    pub lto_enabled: bool,
    #[serde(default)]
    pub always_build: bool,
    #[serde(default)]
    pub use_clang_assembler: bool,
    pub v6_lang: u8,
    pub v6_lang_p: u8,
    pub defines: Vec<String>,
    pub undefines: Vec<String>,
    pub include_paths: Vec<PathBuf>,
    pub misc_controls: String,
    pub asm_defines: Vec<String>,
    pub asm_undefines: Vec<String>,
    pub asm_include_paths: Vec<PathBuf>,
    pub asm_misc_controls: String,
}

/// RTE component entry under `<RTE><components>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeilRteComponent {
    pub cclass: String,
    pub cgroup: String,
    pub csub: Option<String>,
    pub cvendor: String,
    pub cversion: String,
    pub generator: Option<String>,
    pub package_vendor: Option<String>,
    pub package_name: Option<String>,
    pub package_version: Option<String>,
    /// `true` when `<targetInfos>` contains at least one `<targetInfo>` element.
    pub has_target_infos: bool,
    /// Target names for which this component is active (excludes `excluded="1"`).
    pub active_targets: Vec<String>,
}

impl KeilRteComponent {
    pub fn is_active_for_target(&self, target_name: &str) -> bool {
        if !self.has_target_infos {
            true
        } else {
            self.active_targets
                .iter()
                .any(|t| t == target_name || t.eq_ignore_ascii_case(target_name))
        }
    }

    /// Returns `true` for pure header-only `CMSIS::CORE` components without an external generator.
    pub fn is_header_only_cmsis_core(&self) -> bool {
        self.generator
            .as_deref()
            .is_none_or(|g| g.trim().is_empty())
            && self.cclass.eq_ignore_ascii_case("CMSIS")
            && self.cgroup.eq_ignore_ascii_case("CORE")
            && self.csub.as_deref().is_none_or(|s| s.trim().is_empty())
    }
}

/// RTE project-local file entry under `<RTE><files>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeilRteFile {
    pub category: String,
    pub instance_path: PathBuf,
    pub has_target_infos: bool,
    pub active_targets: Vec<String>,
}

impl KeilRteFile {
    pub fn is_active_for_target(&self, target_name: &str) -> bool {
        if !self.has_target_infos {
            true
        } else {
            self.active_targets
                .iter()
                .any(|t| t == target_name || t.eq_ignore_ascii_case(target_name))
        }
    }
}

/// Parsed representation of one `<Target>` in a Keil `.uvprojx` file (§3.2.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UvprojxTarget {
    pub target_name: String,
    pub toolset_name: String,
    pub device: String,
    pub vendor: String,
    pub pack_id: Option<String>,
    pub pack_url: Option<String>,
    pub cpu: KeilCpuSummary,
    pub compiler: KeilCompilerKind,
    /// Optional `<pCCUsed>` tag (e.g. `"5060750::V5.06 update 6 (build 750)::ARMCC"`).
    pub compiler_used_tag: Option<String>,
    pub output_kind: KeilOutputKind,
    /// Output directory relative to `.uvprojx` parent directory (e.g. `"Objects"`).
    pub output_dir_from_uvprojx: PathBuf,
    /// Raw `<OutputName>` / `<NameOfExecutable>` stem or filename.
    pub output_name: String,
    /// Exact artifact path relative to `.uvprojx` parent directory (e.g. `"Objects/Demo.axf"` or `"Objects/Demo.lib"`).
    pub artifact_path_from_uvprojx: PathBuf,
    pub listing_dir_from_uvprojx: Option<PathBuf>,
    pub create_hex: bool,
    pub debug_info_enabled: bool,
    pub use_microlib: bool,
    pub optim: u8,
    pub o_time: bool,
    pub one_elf_section_per_func: bool,
    pub strict: bool,
    pub c99: bool,
    pub gnu: bool,
    pub plain_char_signed: bool,
    pub short_enums: bool,
    pub short_wchar: bool,
    pub v6_rtti: bool,
    pub execute_only: bool,
    pub ropi: bool,
    pub rwpi: bool,
    pub lto_enabled: bool,
    pub v6_lang: u8,
    pub v6_lang_p: u8,
    /// `uClangAs` / assembler mode (`true` when AC6 uses `armclang` integrated assembler).
    pub use_clang_assembler: bool,
    pub c_defines: Vec<String>,
    pub c_undefines: Vec<String>,
    /// Include directories relative to `.uvprojx` directory (or absolute).
    pub c_include_paths: Vec<PathBuf>,
    pub c_misc_controls: String,
    pub asm_defines: Vec<String>,
    pub asm_undefines: Vec<String>,
    pub asm_include_paths: Vec<PathBuf>,
    pub asm_misc_controls: String,
    pub use_target_memory_layout: bool,
    pub no_stdlib: bool,
    pub use_linker_input_file: bool,
    pub linker_include_libs: String,
    pub linker_disabled_warnings: Vec<String>,
    /// Scatter file `.sct` relative to `.uvprojx` directory (when specified).
    pub scatter_file_from_uvprojx: Option<PathBuf>,
    pub linker_misc_controls: String,
    pub before_compile: KeilBuildHook,
    pub before_make: KeilBuildHook,
    pub after_make: KeilBuildHook,
    pub groups: Vec<UvprojxGroup>,
}

impl UvprojxTarget {
    pub fn is_executable(&self) -> bool {
        self.output_kind.is_executable()
    }

    /// Resolves the exact absolute output artifact path (`.axf` or `.lib`) given the `.uvprojx` directory.
    pub fn resolve_artifact_abs_path(&self, uvprojx_dir: &Path) -> PathBuf {
        resolve_against_base(uvprojx_dir, &self.artifact_path_from_uvprojx)
    }

    /// Resolves the output directory absolute path given the `.uvprojx` directory.
    pub fn resolve_output_dir_abs_path(&self, uvprojx_dir: &Path) -> PathBuf {
        resolve_against_base(uvprojx_dir, &self.output_dir_from_uvprojx)
    }

    /// Resolves the optional `.sct` scatter file absolute path given the `.uvprojx` directory.
    pub fn resolve_scatter_abs_path(&self, uvprojx_dir: &Path) -> Option<PathBuf> {
        self.scatter_file_from_uvprojx
            .as_ref()
            .map(|rel| resolve_against_base(uvprojx_dir, rel))
    }

    /// Extracts numeric `__ARMCC_VERSION` hint from `<pCCUsed>` (e.g. `5060750` or `6220000`) if valid.
    pub fn pcc_used_version_code(&self) -> Option<u32> {
        let raw = self.compiler_used_tag.as_deref()?;
        let head = raw.split("::").next()?.trim();
        let code = head.parse::<u32>().ok()?;
        (code >= 5_000_000).then_some(code)
    }

    /// Flattens all files across `<Groups>` and target-matching `<RTE><files>` with effective
    /// `<IncludeInBuild>` and merged Target -> Group -> File compiler options.
    pub fn resolved_files(&self, rte_files: &[KeilRteFile]) -> Vec<KeilResolvedSourceFile> {
        let mut out = Vec::new();
        for group in &self.groups {
            let group_included = group.options.include_in_build.unwrap_or(true);
            for file in &group.files {
                let included = if !group_included {
                    false
                } else {
                    file.options.include_in_build.unwrap_or(true)
                };

                let (defines, undefines) = merge_scoped_keil_macros(
                    (&self.c_defines, &self.c_undefines),
                    (&group.options.c_defines, &group.options.c_undefines),
                    (&file.options.c_defines, &file.options.c_undefines),
                );

                let mut include_paths = self.c_include_paths.clone();
                extend_unique_paths(&mut include_paths, &group.options.c_include_paths);
                extend_unique_paths(&mut include_paths, &file.options.c_include_paths);

                let misc_controls = join_misc_controls(&[
                    &self.c_misc_controls,
                    &group.options.c_misc_controls,
                    &file.options.c_misc_controls,
                ]);

                let (asm_defines, asm_undefines) = merge_scoped_keil_macros(
                    (&self.asm_defines, &self.asm_undefines),
                    (&group.options.asm_defines, &group.options.asm_undefines),
                    (&file.options.asm_defines, &file.options.asm_undefines),
                );

                let mut asm_include_paths = self.asm_include_paths.clone();
                extend_unique_paths(&mut asm_include_paths, &group.options.asm_include_paths);
                extend_unique_paths(&mut asm_include_paths, &file.options.asm_include_paths);

                let asm_misc_controls = join_misc_controls(&[
                    &self.asm_misc_controls,
                    &group.options.asm_misc_controls,
                    &file.options.asm_misc_controls,
                ]);

                out.push(KeilResolvedSourceFile {
                    group_name: group.group_name.clone(),
                    file_name: file.file_name.clone(),
                    file_type: file.file_type,
                    path_from_uvprojx_dir: file.path_from_uvprojx_dir.clone(),
                    included_in_build: included,
                    custom_argument: file
                        .options
                        .custom_argument
                        .clone()
                        .or_else(|| group.options.custom_argument.clone()),
                    optim: file
                        .options
                        .optim
                        .or(group.options.optim)
                        .unwrap_or(self.optim),
                    o_time: file
                        .options
                        .o_time
                        .or(group.options.o_time)
                        .unwrap_or(self.o_time),
                    one_elf_section_per_func: file
                        .options
                        .one_elf_section_per_func
                        .or(group.options.one_elf_section_per_func)
                        .unwrap_or(self.one_elf_section_per_func),
                    strict: file
                        .options
                        .strict
                        .or(group.options.strict)
                        .unwrap_or(self.strict),
                    c99: file.options.c99.or(group.options.c99).unwrap_or(self.c99),
                    gnu: file.options.gnu.or(group.options.gnu).unwrap_or(self.gnu),
                    plain_char_signed: file
                        .options
                        .plain_char_signed
                        .or(group.options.plain_char_signed)
                        .unwrap_or(self.plain_char_signed),
                    short_enums: file
                        .options
                        .short_enums
                        .or(group.options.short_enums)
                        .unwrap_or(self.short_enums),
                    short_wchar: file
                        .options
                        .short_wchar
                        .or(group.options.short_wchar)
                        .unwrap_or(self.short_wchar),
                    v6_rtti: file
                        .options
                        .v6_rtti
                        .or(group.options.v6_rtti)
                        .unwrap_or(self.v6_rtti),
                    execute_only: file
                        .options
                        .execute_only
                        .or(group.options.execute_only)
                        .unwrap_or(self.execute_only),
                    ropi: file
                        .options
                        .ropi
                        .or(group.options.ropi)
                        .unwrap_or(self.ropi),
                    rwpi: file
                        .options
                        .rwpi
                        .or(group.options.rwpi)
                        .unwrap_or(self.rwpi),
                    lto_enabled: file
                        .options
                        .lto_enabled
                        .or(group.options.lto_enabled)
                        .unwrap_or(self.lto_enabled),
                    always_build: file
                        .options
                        .always_build
                        .or(group.options.always_build)
                        .unwrap_or(false),
                    use_clang_assembler: file
                        .options
                        .use_clang_assembler
                        .or(group.options.use_clang_assembler)
                        .unwrap_or(self.use_clang_assembler),
                    v6_lang: file
                        .options
                        .v6_lang
                        .or(group.options.v6_lang)
                        .unwrap_or(self.v6_lang),
                    v6_lang_p: file
                        .options
                        .v6_lang_p
                        .or(group.options.v6_lang_p)
                        .unwrap_or(self.v6_lang_p),
                    defines,
                    undefines,
                    include_paths,
                    misc_controls,
                    asm_defines,
                    asm_undefines,
                    asm_include_paths,
                    asm_misc_controls,
                });
            }
        }

        // Append active `<RTE><files>` sources (e.g. `RTE\Device\...\system_stm32*.c` / `startup_*.s`)
        for rte in rte_files {
            if !rte.is_active_for_target(&self.target_name) {
                continue;
            }
            let cat_lower = rte.category.to_ascii_lowercase();
            let inferred_type = match cat_lower.as_str() {
                "sourcec" => KeilFileType::CSource,
                "sourcecpp" => KeilFileType::CppSource,
                "sourceasm" => KeilFileType::AsmSource,
                "library" => KeilFileType::Library,
                "header" => KeilFileType::Header,
                "source" => KeilFileType::Unknown(0).infer_from_path_if_unknown(&rte.instance_path),
                _ => continue,
            };
            if matches!(
                inferred_type,
                KeilFileType::CSource
                    | KeilFileType::CppSource
                    | KeilFileType::AsmSource
                    | KeilFileType::Library
                    | KeilFileType::Object
            ) {
                let file_name = rte
                    .instance_path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| rte.instance_path.display().to_string());
                let mut include_paths = self.c_include_paths.clone();
                if let Some(parent) = rte.instance_path.parent()
                    && !parent.as_os_str().is_empty()
                {
                    extend_unique_paths(&mut include_paths, &[parent.to_path_buf()]);
                }
                out.push(KeilResolvedSourceFile {
                    group_name: "RTE".to_string(),
                    file_name,
                    file_type: inferred_type,
                    path_from_uvprojx_dir: rte.instance_path.clone(),
                    included_in_build: true,
                    custom_argument: None,
                    optim: self.optim,
                    o_time: self.o_time,
                    one_elf_section_per_func: self.one_elf_section_per_func,
                    strict: self.strict,
                    c99: self.c99,
                    gnu: self.gnu,
                    plain_char_signed: self.plain_char_signed,
                    short_enums: self.short_enums,
                    short_wchar: self.short_wchar,
                    v6_rtti: self.v6_rtti,
                    execute_only: self.execute_only,
                    ropi: self.ropi,
                    rwpi: self.rwpi,
                    lto_enabled: self.lto_enabled,
                    always_build: false,
                    use_clang_assembler: self.use_clang_assembler,
                    v6_lang: self.v6_lang,
                    v6_lang_p: self.v6_lang_p,
                    defines: self.c_defines.clone(),
                    undefines: self.c_undefines.clone(),
                    include_paths,
                    misc_controls: self.c_misc_controls.clone(),
                    asm_defines: self.asm_defines.clone(),
                    asm_undefines: self.asm_undefines.clone(),
                    asm_include_paths: self.asm_include_paths.clone(),
                    asm_misc_controls: self.asm_misc_controls.clone(),
                });
            }
        }

        out
    }
}

/// Complete read-only model of a Keil `.uvprojx` project file (§3.2.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UvprojxProject {
    /// Workspace-relative `.uvprojx` path (e.g. `"MDK-ARM/Demo.uvprojx"`).
    pub project_file: PathBuf,
    pub schema_version: Option<String>,
    pub targets: Vec<UvprojxTarget>,
    pub rte_components: Vec<KeilRteComponent>,
    pub rte_files: Vec<KeilRteFile>,
}

impl UvprojxProject {
    pub fn find_target(&self, name: &str) -> Option<&UvprojxTarget> {
        self.targets
            .iter()
            .find(|t| t.target_name == name)
            .or_else(|| {
                self.targets
                    .iter()
                    .find(|t| t.target_name.eq_ignore_ascii_case(name))
            })
    }

    pub fn default_target(&self) -> Option<&UvprojxTarget> {
        self.targets
            .iter()
            .find(|t| t.is_executable())
            .or_else(|| self.targets.first())
    }
}

fn resolve_against_base(base_dir: &Path, rel_or_abs: &Path) -> PathBuf {
    let raw = rel_or_abs.to_string_lossy();
    let is_abs = crate::diagnostics::starts_with_windows_drive(&raw)
        || raw.starts_with("\\\\")
        || rel_or_abs.is_absolute();
    if is_abs {
        normalize_lexical_path(rel_or_abs)
    } else {
        normalize_lexical_path(&base_dir.join(rel_or_abs))
    }
}

/// Decodes `.uvprojx` XML bytes supporting UTF-8 (with or without BOM), UTF-16 LE/BE BOM,
/// and GBK / GB2312 / GB18030 XML prolog declarations or fallback.
pub fn decode_uvprojx_xml_bytes(bytes: &[u8]) -> Result<String, String> {
    if bytes.is_empty() {
        return Err(crate::tr!("core.keil.err_empty_uvprojx").to_string());
    }
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return match std::str::from_utf8(rest) {
            Ok(s) => Ok(s.to_string()),
            Err(_) => {
                let (cow, _, _) = GB18030.decode(rest);
                Ok(cow.into_owned())
            }
        };
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let (cow, _, _) = UTF_16LE.decode(rest);
        return Ok(cow.into_owned());
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let (cow, _, _) = UTF_16BE.decode(rest);
        return Ok(cow.into_owned());
    }

    let prolog_ascii: String = bytes
        .iter()
        .take(256)
        .map(|&b| if b.is_ascii() { b as char } else { ' ' })
        .collect();
    let declared_gbk = extract_xml_prolog_encoding(&prolog_ascii).is_some_and(|enc| {
        let lower = enc.to_ascii_lowercase();
        lower.contains("gbk")
            || lower.contains("gb2312")
            || lower.contains("gb18030")
            || lower.contains("936")
    });

    if declared_gbk {
        let (cow, _, had_errors) = GB18030.decode(bytes);
        if !had_errors {
            return Ok(cow.into_owned());
        }
        if let Ok(utf8) = std::str::from_utf8(bytes) {
            return Ok(utf8.to_string());
        }
        return Ok(cow.into_owned());
    }

    if let Ok(utf8) = std::str::from_utf8(bytes) {
        return Ok(utf8.to_string());
    }

    let (cow, _, _) = GB18030.decode(bytes);
    Ok(cow.into_owned())
}

fn extract_xml_prolog_encoding(prolog: &str) -> Option<&str> {
    let trimmed = prolog.trim_start();
    if !trimmed.starts_with("<?xml") {
        return None;
    }
    let end = trimmed.find("?>")?;
    let header = &trimmed[..end];
    let lower = header.to_ascii_lowercase();
    let idx = lower.find("encoding")?;
    let after = header[idx + "encoding".len()..].trim_start();
    let after_eq = after.strip_prefix('=')?.trim_start();
    let quote = after_eq.chars().next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let inner = &after_eq[1..];
    let close = inner.find(quote)?;
    Some(inner[..close].trim())
}

/// Strictly read-only `.uvprojx` parser from raw file bytes (UTF-8 / BOM / GBK).
pub fn parse_uvprojx_bytes(
    bytes: &[u8],
    project_file: impl Into<PathBuf>,
) -> Result<UvprojxProject, String> {
    let xml = decode_uvprojx_xml_bytes(bytes)?;
    parse_uvprojx_str(&xml, project_file)
}

/// Strictly read-only `.uvprojx` parser from decoded XML text.
pub fn parse_uvprojx_str(
    xml: &str,
    project_file: impl Into<PathBuf>,
) -> Result<UvprojxProject, String> {
    let nodes = parse_xml_document(xml)?;
    let project_node = nodes
        .iter()
        .find(|n| n.name.eq_ignore_ascii_case("Project"))
        .ok_or_else(|| crate::tr!("core.keil.err_missing_project_root").to_string())?;

    let schema_version = project_node.child_text("SchemaVersion");
    let mut targets = Vec::new();
    if let Some(targets_node) = project_node.child("Targets") {
        for target_node in targets_node.children_named("Target") {
            targets.push(parse_target_node(target_node));
        }
    }
    if targets.is_empty() {
        return Err(crate::tr!("core.keil.err_no_targets").to_string());
    }

    let (rte_components, rte_files) = match project_node.child("RTE") {
        Some(rte_node) => parse_rte_node(rte_node),
        None => (Vec::new(), Vec::new()),
    };

    Ok(UvprojxProject {
        project_file: normalize_relative_project_file(&project_file.into()),
        schema_version,
        targets,
        rte_components,
        rte_files,
    })
}

fn parse_target_node(node: &XmlElement) -> UvprojxTarget {
    let target_name = node
        .child_text("TargetName")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Target 1".to_string());
    let toolset_name = node
        .child_text("ToolsetName")
        .unwrap_or_else(|| "ARM-ADS".to_string());

    let target_opt = node.child("TargetOption");
    let common_opt = target_opt.and_then(|o| o.child("TargetCommonOption"));
    let arm_ads = target_opt.and_then(|o| o.child("TargetArmAds"));
    let arm_misc = arm_ads.and_then(|a| a.child("ArmAdsMisc"));
    let cads = arm_ads.and_then(|a| a.child("Cads"));
    let aads = arm_ads.and_then(|a| a.child("Aads"));
    let ldads = arm_ads.and_then(|a| a.child("LDads"));

    // `<pCCUsed>` and `<uAC6>` appear directly under `<Target>` in µVision 5.25+, or `<TargetOption>`.
    let compiler_used_tag = node
        .child_text("pCCUsed")
        .or_else(|| target_opt.and_then(|o| o.child_text("pCCUsed")))
        .filter(|s| !s.is_empty());
    let u_ac6 = node
        .child_u8("uAC6")
        .or_else(|| target_opt.and_then(|o| o.child_u8("uAC6")));
    let compiler = match u_ac6 {
        Some(1) => KeilCompilerKind::Ac6,
        Some(0) => KeilCompilerKind::Ac5,
        _ => {
            if compiler_used_tag
                .as_deref()
                .is_some_and(|t| t.to_ascii_uppercase().contains("ARMCLANG") || t.starts_with('6'))
            {
                KeilCompilerKind::Ac6
            } else {
                KeilCompilerKind::Ac5
            }
        }
    };

    let device = common_opt
        .and_then(|c| c.child_text("Device"))
        .unwrap_or_default();
    let vendor = common_opt
        .and_then(|c| c.child_text("Vendor"))
        .unwrap_or_default();
    let pack_id = common_opt
        .and_then(|c| c.child_text("PackID"))
        .filter(|s| !s.is_empty());
    let pack_url = common_opt
        .and_then(|c| c.child_text("PackURL"))
        .filter(|s| !s.is_empty());

    let raw_cpu = common_opt
        .and_then(|c| c.child_text("Cpu"))
        .filter(|s| !s.is_empty());
    let ads_cpu_type = arm_misc
        .and_then(|m| m.child_text("AdsCpuType"))
        .filter(|s| !s.is_empty());
    let rvds_vp = arm_misc.and_then(|m| m.child_u8("RvdsVP"));
    let ocm = arm_misc.and_then(|m| m.child("OnChipMemories"));
    let cpu = parse_cpu_summary(
        raw_cpu.as_deref(),
        ads_cpu_type.as_deref(),
        &device,
        rvds_vp,
        ocm,
    );

    let create_lib = common_opt
        .and_then(|c| c.child_u8("CreateLib"))
        .unwrap_or(0)
        == 1;
    let create_exec = common_opt
        .and_then(|c| c.child_u8("CreateExecutable"))
        .unwrap_or(if create_lib { 0 } else { 1 })
        == 1;
    let output_kind = if create_lib && !create_exec {
        KeilOutputKind::StaticLibrary
    } else {
        KeilOutputKind::Executable
    };

    let output_dir_raw = common_opt
        .and_then(|c| c.child_text("OutputDirectory"))
        .unwrap_or_default();
    let output_dir_from_uvprojx = normalize_uvprojx_rel_dir(&output_dir_raw);

    let output_name = common_opt
        .and_then(|c| {
            c.child_text("OutputName")
                .filter(|s| !s.is_empty())
                .or_else(|| c.child_text("NameOfExecutable").filter(|s| !s.is_empty()))
        })
        .unwrap_or_else(|| target_name.clone());

    let default_ext = match output_kind {
        KeilOutputKind::Executable => "axf",
        KeilOutputKind::StaticLibrary => "lib",
    };
    let exe_file_name = ensure_artifact_extension(&output_name, default_ext, output_kind);
    let artifact_path_from_uvprojx = if output_dir_from_uvprojx.as_os_str().is_empty() {
        PathBuf::from(exe_file_name)
    } else {
        output_dir_from_uvprojx.join(exe_file_name)
    };

    let listing_dir_from_uvprojx = common_opt
        .and_then(|c| c.child_text("ListingPath"))
        .filter(|s| !s.is_empty())
        .map(|s| normalize_uvprojx_rel_dir(&s));
    let create_hex = common_opt
        .and_then(|c| c.child_u8("CreateHexFile"))
        .unwrap_or(0)
        == 1;
    let debug_info_enabled = common_opt
        .and_then(|c| c.child_u8("DebugInformation"))
        .unwrap_or(1)
        == 1;

    let use_microlib = arm_misc.and_then(|m| m.child_u8("useUlib")).unwrap_or(0) == 1;

    let optim = cads.and_then(|c| c.child_u8("Optim")).unwrap_or(1);
    let o_time = cads.and_then(|c| c.child_u8("oTime")).unwrap_or(0) == 1;
    let one_elf_section_per_func = cads.and_then(|c| c.child_u8("OneElfS")).unwrap_or(0) == 1;
    let strict = cads.and_then(|c| c.child_u8("Strict")).unwrap_or(0) == 1;
    let c99 = cads.and_then(|c| c.child_u8("uC99")).unwrap_or(0) == 1;
    let gnu = cads.and_then(|c| c.child_u8("uGnu")).unwrap_or(0) == 1;
    let plain_char_signed = cads.and_then(|c| c.child_u8("PlainCh")).unwrap_or(0) == 1;
    let short_enums = match compiler {
        KeilCompilerKind::Ac6 => cads.and_then(|c| c.child_u8("vShortEn")).unwrap_or(1) == 1,
        KeilCompilerKind::Ac5 => cads.and_then(|c| c.child_u8("EnumInt")).unwrap_or(0) == 0,
    };
    let short_wchar = match compiler {
        KeilCompilerKind::Ac6 => cads.and_then(|c| c.child_u8("vShortWch")).unwrap_or(1) == 1,
        KeilCompilerKind::Ac5 => true,
    };
    let v6_rtti = cads.and_then(|c| c.child_u8("v6Rtti")).unwrap_or(0) == 1;
    let execute_only = cads.and_then(|c| c.child_u8("useXO")).unwrap_or(0) == 1;
    let ropi = cads.and_then(|c| c.child_u8("Ropi")).unwrap_or(0) == 1
        || aads.and_then(|a| a.child_u8("Ropi")).unwrap_or(0) == 1
        || ldads.and_then(|l| l.child_u8("Ropi")).unwrap_or(0) == 1;
    let rwpi = cads.and_then(|c| c.child_u8("Rwpi")).unwrap_or(0) == 1
        || aads.and_then(|a| a.child_u8("Rwpi")).unwrap_or(0) == 1
        || ldads.and_then(|l| l.child_u8("Rwpi")).unwrap_or(0) == 1;
    let lto_enabled = arm_misc.and_then(|m| m.child_u8("uLtcg")).unwrap_or(0) == 1
        || cads.and_then(|c| c.child_u8("v6Lto")).unwrap_or(0) == 1;
    let v6_lang = cads.and_then(|c| c.child_u8("v6Lang")).unwrap_or(0);
    let v6_lang_p = cads.and_then(|c| c.child_u8("v6LangP")).unwrap_or(0);

    let (c_defines, c_undefines, c_include_paths, c_misc_controls) =
        parse_various_controls(cads.and_then(|c| c.child("VariousControls")));
    let (asm_defines, asm_undefines, asm_include_paths, asm_misc_controls) =
        parse_various_controls(aads.and_then(|a| a.child("VariousControls")));

    let clang_as_opt = aads
        .and_then(|a| a.child_u8("ClangAsOpt").or_else(|| a.child_u8("uClangAs")))
        .unwrap_or(if compiler == KeilCompilerKind::Ac6 {
            1
        } else {
            0
        });
    let use_clang_assembler = compiler == KeilCompilerKind::Ac6 && clang_as_opt != 0;

    let use_target_memory_layout = ldads.and_then(|l| l.child_u8("umfTarg")).unwrap_or(1) == 1;
    let no_stdlib = ldads.and_then(|l| l.child_u8("noStLib")).unwrap_or(0) == 1;
    let use_linker_input_file = ldads.and_then(|l| l.child_u8("useFile")).unwrap_or(0) == 1
        || ldads
            .and_then(|l| l.child_text("LinkerInputFile"))
            .is_some_and(|s| !s.trim().is_empty());
    let linker_include_libs = ldads
        .and_then(|l| l.child_text("IncludeLibs"))
        .unwrap_or_default();
    let linker_disabled_warnings = ldads
        .and_then(|l| l.child_text("DisabledWarnings"))
        .map(|s| split_keil_defines(&s))
        .unwrap_or_default();
    let scatter_file_from_uvprojx = ldads
        .and_then(|l| l.child_text("ScatterFile"))
        .filter(|s| !s.trim().is_empty())
        .map(|s| normalize_uvprojx_rel_file(&s));
    let linker_misc_controls = ldads.and_then(|l| l.child_text("Misc")).unwrap_or_default();

    let before_compile = parse_build_hook(common_opt.and_then(|c| c.child("BeforeCompile")));
    let before_make = parse_build_hook(common_opt.and_then(|c| c.child("BeforeMake")));
    let after_make = parse_build_hook(common_opt.and_then(|c| c.child("AfterMake")));

    let mut groups = Vec::new();
    if let Some(groups_node) = node.child("Groups") {
        for group_node in groups_node.children_named("Group") {
            groups.push(parse_group_node(group_node, compiler));
        }
    }

    UvprojxTarget {
        target_name,
        toolset_name,
        device,
        vendor,
        pack_id,
        pack_url,
        cpu,
        compiler,
        compiler_used_tag,
        output_kind,
        output_dir_from_uvprojx,
        output_name,
        artifact_path_from_uvprojx,
        listing_dir_from_uvprojx,
        create_hex,
        debug_info_enabled,
        use_microlib,
        optim,
        o_time,
        one_elf_section_per_func,
        strict,
        c99,
        gnu,
        plain_char_signed,
        short_enums,
        short_wchar,
        v6_rtti,
        execute_only,
        ropi,
        rwpi,
        lto_enabled,
        v6_lang,
        v6_lang_p,
        use_clang_assembler,
        c_defines,
        c_undefines,
        c_include_paths,
        c_misc_controls,
        asm_defines,
        asm_undefines,
        asm_include_paths,
        asm_misc_controls,
        use_target_memory_layout,
        no_stdlib,
        use_linker_input_file,
        linker_include_libs,
        linker_disabled_warnings,
        scatter_file_from_uvprojx,
        linker_misc_controls,
        before_compile,
        before_make,
        after_make,
        groups,
    }
}

fn parse_group_node(node: &XmlElement, compiler: KeilCompilerKind) -> UvprojxGroup {
    let group_name = node.child_text("GroupName").unwrap_or_default();
    let options = parse_option_overrides(node.child("GroupOption"), "GroupArmAds", compiler);
    let mut files = Vec::new();
    if let Some(files_node) = node.child("Files") {
        for file_node in files_node.children_named("File") {
            let raw_file_path = file_node.child_text("FilePath").unwrap_or_default();
            let path_from_uvprojx_dir = normalize_uvprojx_rel_file(&raw_file_path);
            let file_name = file_node
                .child_text("FileName")
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    path_from_uvprojx_dir
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                })
                .unwrap_or_default();
            let raw_type = file_node.child_u8("FileType").unwrap_or(0);
            let file_type = KeilFileType::from_code(raw_type)
                .infer_from_path_if_unknown(&path_from_uvprojx_dir);
            let file_opts =
                parse_option_overrides(file_node.child("FileOption"), "FileArmAds", compiler);
            files.push(UvprojxSourceFile {
                file_name,
                file_type,
                raw_file_path,
                path_from_uvprojx_dir,
                options: file_opts,
            });
        }
    }
    UvprojxGroup {
        group_name,
        options,
        files,
    }
}

fn parse_option_overrides(
    opt_node: Option<&XmlElement>,
    arm_ads_tag: &str,
    compiler: KeilCompilerKind,
) -> KeilFileCompileOptions {
    let Some(opt) = opt_node else {
        return KeilFileCompileOptions::default();
    };
    let common = opt.child("CommonProperty");
    // In `.uvprojx`, `0` = false, `1` = true, `2` = inherit from parent!
    let tri_bool = |parent: Option<&XmlElement>, tag: &str| -> Option<bool> {
        match parent.and_then(|p| p.child_u8(tag)) {
            Some(0) => Some(false),
            Some(1) => Some(true),
            _ => None,
        }
    };
    let include_in_build = tri_bool(common, "IncludeInBuild");
    let always_build = tri_bool(common, "AlwaysBuild");
    let custom_argument = opt
        .child_text("CustomArgument")
        .or_else(|| common.and_then(|c| c.child_text("CustomArgument")))
        .filter(|s| !s.trim().is_empty());

    let arm = opt.child(arm_ads_tag);
    let cads = arm.and_then(|a| a.child("Cads"));
    let aads = arm.and_then(|a| a.child("Aads"));

    // For `Optim` in GroupOption/FileOption, `0` = inherit from Target, `1..=7` = explicit level (shifted or direct: in Keil Group/File ArmAds, 0=inherit, >0 overrides).
    let optim = cads.and_then(|c| c.child_u8("Optim")).filter(|&v| v > 0);
    let v6_lang = cads.and_then(|c| c.child_u8("v6Lang")).filter(|&v| v > 0);
    let v6_lang_p = cads.and_then(|c| c.child_u8("v6LangP")).filter(|&v| v > 0);

    let (c_defines, c_undefines, c_include_paths, c_misc_controls) =
        parse_various_controls(cads.and_then(|c| c.child("VariousControls")));
    let (asm_defines, asm_undefines, asm_include_paths, asm_misc_controls) =
        parse_various_controls(aads.and_then(|a| a.child("VariousControls")));

    KeilFileCompileOptions {
        include_in_build,
        custom_argument,
        optim,
        o_time: tri_bool(cads, "oTime"),
        one_elf_section_per_func: tri_bool(cads, "OneElfS"),
        strict: tri_bool(cads, "Strict"),
        c99: tri_bool(cads, "uC99"),
        gnu: tri_bool(cads, "uGnu"),
        plain_char_signed: tri_bool(cads, "PlainCh"),
        short_enums: match compiler {
            KeilCompilerKind::Ac6 => tri_bool(cads, "vShortEn"),
            KeilCompilerKind::Ac5 => tri_bool(cads, "EnumInt").map(|enum_int| !enum_int),
        },
        short_wchar: match compiler {
            KeilCompilerKind::Ac6 => tri_bool(cads, "vShortWch"),
            KeilCompilerKind::Ac5 => None,
        },
        v6_rtti: tri_bool(cads, "v6Rtti"),
        execute_only: tri_bool(cads, "useXO"),
        ropi: tri_bool(cads, "Ropi").or_else(|| tri_bool(aads, "Ropi")),
        rwpi: tri_bool(cads, "Rwpi").or_else(|| tri_bool(aads, "Rwpi")),
        lto_enabled: tri_bool(cads, "v6Lto"),
        always_build,
        use_clang_assembler: if compiler == KeilCompilerKind::Ac6 {
            tri_bool(aads, "uClangAs").or_else(|| {
                match aads.and_then(|a| a.child_u8("ClangAsOpt")) {
                    Some(0) | None => None,
                    Some(1) => Some(false),
                    Some(_) => Some(true),
                }
            })
        } else {
            None
        },
        v6_lang,
        v6_lang_p,
        c_defines,
        c_undefines,
        c_include_paths,
        c_misc_controls,
        asm_defines,
        asm_undefines,
        asm_include_paths,
        asm_misc_controls,
    }
}

fn parse_rte_node(rte: &XmlElement) -> (Vec<KeilRteComponent>, Vec<KeilRteFile>) {
    let mut components = Vec::new();
    if let Some(comps_node) = rte.child("components") {
        for comp in comps_node.children_named("component") {
            let cclass = comp.attr("Cclass").unwrap_or("").trim().to_string();
            let cgroup = comp.attr("Cgroup").unwrap_or("").trim().to_string();
            if cclass.is_empty() && cgroup.is_empty() {
                continue;
            }
            let pkg = comp.child("package");
            let (has_target_infos, active_targets) =
                extract_rte_target_infos(comp.child("targetInfos"));
            components.push(KeilRteComponent {
                cclass,
                cgroup,
                csub: comp.attr("Csub").map(str::to_string),
                cvendor: comp.attr("Cvendor").unwrap_or("").to_string(),
                cversion: comp.attr("Cversion").unwrap_or("").to_string(),
                generator: comp
                    .attr("generator")
                    .filter(|s| !s.trim().is_empty())
                    .map(str::to_string),
                package_vendor: pkg.and_then(|p| p.attr("vendor")).map(str::to_string),
                package_name: pkg.and_then(|p| p.attr("name")).map(str::to_string),
                package_version: pkg.and_then(|p| p.attr("version")).map(str::to_string),
                has_target_infos,
                active_targets,
            });
        }
    }

    let mut files = Vec::new();
    if let Some(files_node) = rte.child("files") {
        for f in files_node.children_named("file") {
            let category = f.attr("category").unwrap_or("").to_string();
            let raw_inst = f
                .child_text("instance")
                .filter(|s| !s.is_empty())
                .or_else(|| f.attr("name").map(str::to_string))
                .unwrap_or_default();
            if raw_inst.is_empty() {
                continue;
            }
            let (has_target_infos, active_targets) =
                extract_rte_target_infos(f.child("targetInfos"));
            files.push(KeilRteFile {
                category,
                instance_path: normalize_uvprojx_rel_file(&raw_inst),
                has_target_infos,
                active_targets,
            });
        }
    }

    (components, files)
}

fn extract_rte_target_infos(target_infos: Option<&XmlElement>) -> (bool, Vec<String>) {
    let Some(ti_node) = target_infos else {
        return (false, Vec::new());
    };
    let mut saw_any = false;
    let mut active = Vec::new();
    for info in ti_node.children_named("targetInfo") {
        saw_any = true;
        let excluded = info
            .attr("excluded")
            .is_some_and(|v| v.trim() == "1" || v.eq_ignore_ascii_case("true"));
        if !excluded && let Some(name) = info.attr("name").filter(|s| !s.is_empty()) {
            active.push(name.to_string());
        }
    }
    (saw_any, active)
}

/// Pure-Rust CMSIS-Pack `.pdsc` `<devices>` extractor: resolves inherited `<compile define="..." header="..."/>`
/// attributes for `device_name` (matching `<device Dname="...">` or `<variant Dvariant="...">` case-insensitively).
pub fn parse_pdsc_device_compile_info(
    pdsc_xml: &str,
    device_name: &str,
) -> (Vec<String>, Vec<PathBuf>) {
    let needle = device_name.trim();
    if needle.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let Ok(roots) = parse_xml_document(pdsc_xml) else {
        return (Vec::new(), Vec::new());
    };
    let Some(pkg) = roots
        .iter()
        .find(|n| n.name.eq_ignore_ascii_case("package"))
    else {
        return (Vec::new(), Vec::new());
    };
    let Some(devices_node) = pkg.child("devices") else {
        return (Vec::new(), Vec::new());
    };

    let collect_compile_tags =
        |elem: &XmlElement, defines: &mut Vec<String>, header_dirs: &mut Vec<PathBuf>| {
            for comp in elem.children_named("compile") {
                if let Some(def_raw) = comp.attr("define") {
                    let parsed = split_keil_defines(def_raw);
                    extend_unique_strings(defines, &parsed);
                }
                if let Some(hdr_raw) = comp.attr("header") {
                    let norm = normalize_uvprojx_rel_file(hdr_raw);
                    if let Some(parent) = norm.parent()
                        && !parent.as_os_str().is_empty()
                    {
                        extend_unique_paths(header_dirs, &[parent.to_path_buf()]);
                    }
                }
            }
        };

    fn matches_device<'a>(dev: &'a XmlElement, needle: &str) -> Option<&'a XmlElement> {
        if dev
            .attr("Dname")
            .is_some_and(|d| d.trim().eq_ignore_ascii_case(needle))
        {
            return Some(dev);
        }
        dev.children_named("variant").find(|var| {
            var.attr("Dvariant")
                .is_some_and(|v| v.trim().eq_ignore_ascii_case(needle))
        })
    }

    for family in devices_node.children_named("family") {
        for dev in family.children_named("device") {
            if let Some(matched_leaf) = matches_device(dev, needle) {
                let mut defines = Vec::new();
                let mut header_dirs = Vec::new();
                collect_compile_tags(family, &mut defines, &mut header_dirs);
                collect_compile_tags(dev, &mut defines, &mut header_dirs);
                if !std::ptr::eq(matched_leaf, dev) {
                    collect_compile_tags(matched_leaf, &mut defines, &mut header_dirs);
                }
                return (defines, header_dirs);
            }
        }
        for sub in family.children_named("subFamily") {
            for dev in sub.children_named("device") {
                if let Some(matched_leaf) = matches_device(dev, needle) {
                    let mut defines = Vec::new();
                    let mut header_dirs = Vec::new();
                    collect_compile_tags(family, &mut defines, &mut header_dirs);
                    collect_compile_tags(sub, &mut defines, &mut header_dirs);
                    collect_compile_tags(dev, &mut defines, &mut header_dirs);
                    if !std::ptr::eq(matched_leaf, dev) {
                        collect_compile_tags(matched_leaf, &mut defines, &mut header_dirs);
                    }
                    return (defines, header_dirs);
                }
            }
        }
    }

    (Vec::new(), Vec::new())
}

fn parse_build_hook(node: Option<&XmlElement>) -> KeilBuildHook {
    let Some(n) = node else {
        return KeilBuildHook::default();
    };
    KeilBuildHook {
        run_prog1: n.child_u8("RunUserProg1").unwrap_or(0) == 1,
        prog1_command: n.child_text("UserProg1Name").unwrap_or_default(),
        run_prog2: n.child_u8("RunUserProg2").unwrap_or(0) == 1,
        prog2_command: n.child_text("UserProg2Name").unwrap_or_default(),
    }
}

fn parse_various_controls(
    vc: Option<&XmlElement>,
) -> (Vec<String>, Vec<String>, Vec<PathBuf>, String) {
    let Some(node) = vc else {
        return (Vec::new(), Vec::new(), Vec::new(), String::new());
    };
    let defines = node
        .child_text("Define")
        .map(|s| split_keil_defines(&s))
        .unwrap_or_default();
    let undefines = node
        .child_text("Undefine")
        .map(|s| split_keil_defines(&s))
        .unwrap_or_default();
    let includes = node
        .child_text("IncludePath")
        .map(|s| split_keil_include_paths(&s))
        .unwrap_or_default();
    let misc = node.child_text("MiscControls").unwrap_or_default();
    (defines, undefines, includes, misc)
}

fn merge_scoped_keil_macros(
    target_scope: (&[String], &[String]),
    group_scope: (&[String], &[String]),
    file_scope: (&[String], &[String]),
) -> (Vec<String>, Vec<String>) {
    fn macro_key(raw: &str) -> &str {
        raw.split('=').next().unwrap_or(raw).trim()
    }
    let mut defines: Vec<String> = Vec::new();
    let mut undefines: Vec<String> = Vec::new();

    for (scope_defs, scope_undefs) in [target_scope, group_scope, file_scope] {
        if !scope_defs.is_empty() {
            undefines.retain(|u| {
                let uk = u.trim();
                !scope_defs.iter().any(|d| macro_key(d) == uk)
            });
            for d in scope_defs {
                let dk = macro_key(d);
                if let Some(existing) = defines.iter_mut().find(|e| macro_key(e) == dk) {
                    *existing = d.clone();
                } else {
                    defines.push(d.clone());
                }
            }
        }
        if !scope_undefs.is_empty() {
            defines.retain(|d| {
                let dk = macro_key(d);
                !scope_undefs.iter().any(|u| u.trim() == dk)
            });
            extend_unique_strings(&mut undefines, scope_undefs);
        }
    }

    (defines, undefines)
}

/// Splits Keil `<Define>` / `<Undefine>` lists separated by commas, semicolons, or whitespace,
/// preserving quoted string values such as `APP_NAME="Demo, v1"`.
pub fn split_keil_defines(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    for ch in raw.chars() {
        if ch == '"' {
            in_quotes = !in_quotes;
            current.push(ch);
        } else if !in_quotes && (ch == ',' || ch == ';' || ch.is_whitespace()) {
            let trimmed = current.trim();
            if !trimmed.is_empty() {
                let clean = trimmed.strip_prefix("-D").unwrap_or(trimmed).to_string();
                if !clean.is_empty() && !out.contains(&clean) {
                    out.push(clean);
                }
            }
            current.clear();
        } else {
            current.push(ch);
        }
    }
    let trimmed = current.trim();
    if !trimmed.is_empty() {
        let clean = trimmed.strip_prefix("-D").unwrap_or(trimmed).to_string();
        if !clean.is_empty() && !out.contains(&clean) {
            out.push(clean);
        }
    }
    out
}

/// Splits semicolon-delimited Keil `<IncludePath>` entries and normalizes Windows/POSIX separators.
pub fn split_keil_include_paths(raw: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for part in raw.split(';') {
        let trimmed = part.trim().trim_matches('"');
        if trimmed.is_empty() {
            continue;
        }
        let norm = normalize_uvprojx_rel_dir(trimmed);
        let path = if norm.as_os_str().is_empty() {
            PathBuf::from(".")
        } else {
            norm
        };
        if !out.contains(&path) {
            out.push(path);
        }
    }
    out
}

fn normalize_uvprojx_rel_dir(raw: &str) -> PathBuf {
    let trimmed = raw.trim().trim_matches('"');
    if trimmed.is_empty() || trimmed == "." || trimmed == "./" || trimmed == ".\\" {
        return PathBuf::new();
    }
    let unified = trimmed.replace('\\', "/");
    let stripped = unified.strip_prefix("./").unwrap_or(&unified);
    let stripped = stripped.trim_end_matches('/');
    if crate::diagnostics::starts_with_windows_drive(stripped) || stripped.starts_with("//") {
        normalize_lexical_path(Path::new(trimmed))
    } else {
        normalize_lexical_path(Path::new(stripped))
    }
}

fn normalize_uvprojx_rel_file(raw: &str) -> PathBuf {
    let trimmed = raw.trim().trim_matches('"');
    let unified = trimmed.replace('\\', "/");
    let stripped = unified.strip_prefix("./").unwrap_or(&unified);
    if crate::diagnostics::starts_with_windows_drive(stripped) || stripped.starts_with("//") {
        normalize_lexical_path(Path::new(trimmed))
    } else {
        normalize_lexical_path(Path::new(stripped))
    }
}

fn ensure_artifact_extension(name: &str, default_ext: &str, kind: KeilOutputKind) -> String {
    let file_only = Path::new(name.trim())
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| name.trim().to_string());
    if let Some(ext) = Path::new(&file_only).extension().and_then(|e| e.to_str()) {
        let lower = ext.to_ascii_lowercase();
        let recognized = match kind {
            KeilOutputKind::Executable => matches!(lower.as_str(), "axf" | "elf" | "out"),
            KeilOutputKind::StaticLibrary => matches!(lower.as_str(), "lib" | "a"),
        };
        if recognized {
            return file_only;
        }
    }
    format!("{file_only}.{default_ext}")
}

fn parse_cpu_summary(
    raw_cpu: Option<&str>,
    ads_cpu_type: Option<&str>,
    device: &str,
    rvds_vp: Option<u8>,
    ocm: Option<&XmlElement>,
) -> KeilCpuSummary {
    let cpu_text = raw_cpu.unwrap_or("");
    let core_source = extract_cputype_token(cpu_text)
        .or_else(|| ads_cpu_type.map(|s| s.trim_matches('"').to_string()))
        .unwrap_or_else(|| infer_core_from_device(device));

    let core_lower = core_source.to_ascii_lowercase();
    let core = if core_lower.contains("cortex-m0+") || core_lower.contains("cortex-m0plus") {
        KeilCoreKind::CortexM0Plus
    } else if core_lower.contains("cortex-m0") {
        KeilCoreKind::CortexM0
    } else if core_lower.contains("cortex-m33") {
        KeilCoreKind::CortexM33
    } else if core_lower.contains("cortex-m23") {
        KeilCoreKind::CortexM23
    } else if core_lower.contains("cortex-m3") {
        KeilCoreKind::CortexM3
    } else if core_lower.contains("cortex-m4") {
        KeilCoreKind::CortexM4
    } else if core_lower.contains("cortex-m7") {
        KeilCoreKind::CortexM7
    } else if core_lower.contains("cortex-m55") {
        KeilCoreKind::CortexM55
    } else if core_lower.contains("cortex-m85") {
        KeilCoreKind::CortexM85
    } else {
        KeilCoreKind::Other(core_source)
    };

    // Detect FPU from `<RvdsVP>` (0=none, 1/2=SP FPU, 3=DP FPU) or `<Cpu>` (`FPU3` = DP, `FPU2`/`FPU` = SP).
    let upper_cpu = cpu_text.to_ascii_uppercase();
    let fpu = match rvds_vp {
        Some(3) => KeilFpuKind::DoublePrecision,
        Some(1 | 2) => KeilFpuKind::SinglePrecision,
        Some(0) if !upper_cpu.contains("FPU") => KeilFpuKind::None,
        _ => {
            if upper_cpu.contains("FPU3") || upper_cpu.contains("DP_FPU") {
                KeilFpuKind::DoublePrecision
            } else if upper_cpu.contains("FPU2")
                || upper_cpu.contains("SP_FPU")
                || upper_cpu.contains("FPU(")
            {
                KeilFpuKind::SinglePrecision
            } else {
                KeilFpuKind::None
            }
        }
    };

    let big_endian = upper_cpu.contains("EBIG");
    let clock_hz = extract_paren_value(cpu_text, "CLOCK").and_then(|v| v.parse::<u64>().ok());
    let irom = extract_paren_value(cpu_text, "IROM")
        .and_then(|v| parse_memory_range_expr(&v))
        .or_else(|| parse_ocm_range(ocm, "OCR_RVCT4").or_else(|| parse_ocm_range(ocm, "IROM")));
    let iram = extract_paren_value(cpu_text, "IRAM")
        .and_then(|v| parse_memory_range_expr(&v))
        .or_else(|| parse_ocm_range(ocm, "OCR_RVCT9").or_else(|| parse_ocm_range(ocm, "IRAM")));

    KeilCpuSummary {
        core,
        fpu,
        big_endian,
        clock_hz,
        irom,
        iram,
        raw_cpu: raw_cpu.map(str::to_string),
    }
}

fn extract_cputype_token(cpu_text: &str) -> Option<String> {
    let raw = extract_paren_value(cpu_text, "CPUTYPE")?;
    let clean = raw.trim().trim_matches('"');
    (!clean.is_empty()).then(|| clean.to_string())
}

fn extract_paren_value(text: &str, key: &str) -> Option<String> {
    let upper = text.to_ascii_uppercase();
    let needle = format!("{}((", key.to_ascii_uppercase());
    let _ = needle;
    let prefix = format!("{}(", key.to_ascii_uppercase());
    let start = upper.find(&prefix)?;
    let rest = &text[start + prefix.len()..];
    let close = rest.find(')')?;
    Some(rest[..close].trim().to_string())
}

fn parse_memory_range_expr(expr: &str) -> Option<KeilMemoryRange> {
    if let Some((start_s, size_s)) = expr.split_once(',') {
        let start = parse_hex_or_dec_u64(start_s)?;
        let size = parse_hex_or_dec_u64(size_s)?;
        return (size > 0).then_some(KeilMemoryRange { start, size });
    }
    if let Some((start_s, end_s)) = expr.split_once('-') {
        let start = parse_hex_or_dec_u64(start_s)?;
        let end = parse_hex_or_dec_u64(end_s)?;
        if end >= start {
            return Some(KeilMemoryRange {
                start,
                size: (end - start).saturating_add(1),
            });
        }
    }
    None
}

fn parse_ocm_range(ocm: Option<&XmlElement>, tag: &str) -> Option<KeilMemoryRange> {
    let node = ocm?.child(tag)?;
    let start = parse_hex_or_dec_u64(&node.child_text("StartAddress")?)?;
    let size = parse_hex_or_dec_u64(&node.child_text("Size")?)?;
    (size > 0).then_some(KeilMemoryRange { start, size })
}

fn parse_hex_or_dec_u64(raw: &str) -> Option<u64> {
    let s = raw.trim();
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16).ok()
    } else {
        s.parse::<u64>().ok()
    }
}

fn infer_core_from_device(device: &str) -> String {
    let upper = device.to_ascii_uppercase();
    if upper.starts_with("STM32F0")
        || upper.starts_with("STM32G0")
        || upper.starts_with("STM32L0")
        || upper.starts_with("STM32C0")
    {
        if upper.starts_with("STM32G0")
            || upper.starts_with("STM32L0")
            || upper.starts_with("STM32C0")
        {
            "Cortex-M0+".to_string()
        } else {
            "Cortex-M0".to_string()
        }
    } else if upper.starts_with("STM32F1")
        || upper.starts_with("STM32F2")
        || upper.starts_with("STM32L1")
    {
        "Cortex-M3".to_string()
    } else if upper.starts_with("STM32F3")
        || upper.starts_with("STM32F4")
        || upper.starts_with("STM32G4")
        || upper.starts_with("STM32L4")
        || upper.starts_with("STM32WB")
        || upper.starts_with("STM32WL")
    {
        "Cortex-M4".to_string()
    } else if upper.starts_with("STM32F7") || upper.starts_with("STM32H7") {
        "Cortex-M7".to_string()
    } else if upper.starts_with("STM32L5")
        || upper.starts_with("STM32U5")
        || upper.starts_with("STM32H5")
    {
        "Cortex-M33".to_string()
    } else {
        "Cortex-M3".to_string()
    }
}

fn extend_unique_strings(dest: &mut Vec<String>, extra: &[String]) {
    for item in extra {
        if !dest.contains(item) {
            dest.push(item.clone());
        }
    }
}

fn extend_unique_paths(dest: &mut Vec<PathBuf>, extra: &[PathBuf]) {
    for item in extra {
        if !dest.contains(item) {
            dest.push(item.clone());
        }
    }
}

fn join_misc_controls(parts: &[&str]) -> String {
    parts
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

// ---------------------------------------------------------------------------
// Minimal Zero-Dependency Pure-Rust XML Element Tree Parser
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct XmlElement {
    name: String,
    attrs: BTreeMap<String, String>,
    text: String,
    children: Vec<XmlElement>,
}

impl XmlElement {
    fn child(&self, name: &str) -> Option<&XmlElement> {
        self.children
            .iter()
            .find(|c| c.name.eq_ignore_ascii_case(name))
    }

    fn children_named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a XmlElement> {
        self.children
            .iter()
            .filter(move |c| c.name.eq_ignore_ascii_case(name))
    }

    fn child_text(&self, name: &str) -> Option<String> {
        self.child(name).map(|c| c.text.trim().to_string())
    }

    fn child_u8(&self, name: &str) -> Option<u8> {
        self.child_text(name)?.parse::<u8>().ok()
    }

    fn attr(&self, key: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.as_str())
    }
}

fn parse_xml_document(input: &str) -> Result<Vec<XmlElement>, String> {
    let mut roots = Vec::new();
    let mut stack: Vec<XmlElement> = Vec::new();
    let bytes = input.as_bytes();
    let mut pos = 0usize;

    while pos < bytes.len() {
        if let Some(lt_rel) = input[pos..].find('<') {
            let text_slice = &input[pos..pos + lt_rel];
            if !text_slice.is_empty()
                && let Some(top) = stack.last_mut()
            {
                top.text.push_str(&unescape_xml_entities(text_slice));
            }
            pos += lt_rel;
        } else {
            let tail = &input[pos..];
            if !tail.is_empty()
                && let Some(top) = stack.last_mut()
            {
                top.text.push_str(&unescape_xml_entities(tail));
            }
            break;
        }

        let rest = &input[pos..];
        if rest.starts_with("<!--") {
            let end = rest.find("-->").ok_or_else(|| {
                crate::tr!("core.keil.err_xml_syntax", detail = "unclosed comment")
            })?;
            pos += end + 3;
            continue;
        }
        if rest.starts_with("<![CDATA[") {
            let end = rest
                .find("]]>")
                .ok_or_else(|| crate::tr!("core.keil.err_xml_syntax", detail = "unclosed CDATA"))?;
            let cdata = &rest[9..end];
            if let Some(top) = stack.last_mut() {
                top.text.push_str(cdata);
            }
            pos += end + 3;
            continue;
        }
        if rest.starts_with("<?") {
            let end = rest
                .find("?>")
                .ok_or_else(|| crate::tr!("core.keil.err_xml_syntax", detail = "unclosed PI"))?;
            pos += end + 2;
            continue;
        }
        if rest.starts_with("<!") {
            let adv = skip_xml_declaration_or_doctype(rest).ok_or_else(|| {
                crate::tr!("core.keil.err_xml_syntax", detail = "unclosed declaration")
            })?;
            pos += adv;
            continue;
        }

        let tag_end = find_tag_close(rest)
            .ok_or_else(|| crate::tr!("core.keil.err_xml_syntax", detail = "unclosed XML tag"))?;
        let tag_inner = rest[1..tag_end].trim();
        pos += tag_end + 1;

        if let Some(close_name) = tag_inner.strip_prefix('/') {
            let close_name = close_name.trim();
            let popped = stack.pop().ok_or_else(|| {
                crate::tr!(
                    "core.keil.err_xml_syntax",
                    detail = format!("unexpected closing tag </{close_name}>")
                )
            })?;
            if !popped.name.eq_ignore_ascii_case(close_name) {
                return Err(crate::tr!(
                    "core.keil.err_xml_syntax",
                    detail = format!(
                        "mismatched closing tag: expected </{}>, got </{close_name}>",
                        popped.name
                    )
                ));
            }
            if let Some(parent) = stack.last_mut() {
                parent.children.push(popped);
            } else {
                roots.push(popped);
            }
        } else {
            let self_closing = tag_inner.ends_with('/');
            let body = if self_closing {
                tag_inner[..tag_inner.len() - 1].trim()
            } else {
                tag_inner
            };
            let (name, attrs) = parse_tag_name_and_attrs(body)?;
            let elem = XmlElement {
                name,
                attrs,
                text: String::new(),
                children: Vec::new(),
            };
            if self_closing {
                if let Some(parent) = stack.last_mut() {
                    parent.children.push(elem);
                } else {
                    roots.push(elem);
                }
            } else {
                if stack.len() >= MAX_XML_DEPTH {
                    return Err(crate::tr!(
                        "core.keil.err_xml_depth_exceeded",
                        max = MAX_XML_DEPTH
                    ));
                }
                stack.push(elem);
            }
        }
    }

    if let Some(unclosed) = stack.last() {
        return Err(crate::tr!(
            "core.keil.err_xml_syntax",
            detail = format!("unclosed tag <{}>", unclosed.name)
        ));
    }

    Ok(roots)
}

fn skip_xml_declaration_or_doctype(s: &str) -> Option<usize> {
    let mut depth = 0usize;
    let mut quote: Option<char> = None;
    for (idx, ch) in s.char_indices() {
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => quote = Some(ch),
            '<' | '[' => depth += 1,
            ']' => depth = depth.saturating_sub(1),
            '>' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(idx + 1);
                }
            }
            _ => {}
        }
    }
    None
}

fn find_tag_close(s: &str) -> Option<usize> {
    let mut quote: Option<char> = None;
    for (idx, ch) in s.char_indices().skip(1) {
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => quote = Some(ch),
            '>' => return Some(idx),
            _ => {}
        }
    }
    None
}

fn parse_tag_name_and_attrs(body: &str) -> Result<(String, BTreeMap<String, String>), String> {
    let mut chars = body.char_indices().peekable();
    let mut name_end = body.len();
    while let Some(&(idx, ch)) = chars.peek() {
        if ch.is_whitespace() {
            name_end = idx;
            break;
        }
        chars.next();
    }
    let raw_name = body[..name_end].trim();
    let local_name = raw_name
        .rsplit_once(':')
        .map(|(_, local)| local)
        .unwrap_or(raw_name);
    if local_name.is_empty() {
        return Err(crate::tr!(
            "core.keil.err_xml_syntax",
            detail = "empty tag name"
        ));
    }

    let mut attrs = BTreeMap::new();
    let mut rest = body[name_end..].trim();
    while !rest.is_empty() {
        let Some(eq_idx) = rest.find('=') else {
            break;
        };
        let key = rest[..eq_idx].trim();
        let after_eq = rest[eq_idx + 1..].trim_start();
        let Some(quote) = after_eq.chars().next() else {
            break;
        };
        if quote != '"' && quote != '\'' {
            break;
        }
        let val_rest = &after_eq[1..];
        let close_q = val_rest.find(quote).ok_or_else(|| {
            crate::tr!(
                "core.keil.err_xml_syntax",
                detail = format!("unclosed attribute {key}")
            )
        })?;
        let val = unescape_xml_entities(&val_rest[..close_q]);
        if !key.is_empty() {
            attrs.insert(key.to_string(), val);
        }
        rest = val_rest[close_q + 1..].trim_start();
    }

    Ok((local_name.to_string(), attrs))
}

fn unescape_xml_entities(raw: &str) -> String {
    if !raw.contains('&') {
        return raw.to_string();
    }
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        if let Some(semi) = after.find(';') {
            let entity = &after[..semi];
            let decoded = match entity {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                    u32::from_str_radix(&entity[2..], 16)
                        .ok()
                        .and_then(char::from_u32)
                }
                _ if entity.starts_with('#') => {
                    entity[1..].parse::<u32>().ok().and_then(char::from_u32)
                }
                _ => None,
            };
            if let Some(ch) = decoded {
                out.push(ch);
            } else {
                out.push('&');
                out.push_str(entity);
                out.push(';');
            }
            rest = &after[semi + 1..];
        } else {
            out.push('&');
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const MULTI_TARGET_FIXTURE: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="no" ?>
<Project xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" xsi:noNamespaceSchemaLocation="project_projx.xsd">
  <SchemaVersion>2.1</SchemaVersion>
  <Header>### uVision Project, (C) Keil Software</Header>
  <Targets>
    <Target>
      <TargetName>STM32F103_AC6</TargetName>
      <ToolsetNumber>0x4</ToolsetNumber>
      <ToolsetName>ARM-ADS</ToolsetName>
      <pCCUsed>6220000::V6.22::ARMCLANG</pCCUsed>
      <uAC6>1</uAC6>
      <TargetOption>
        <TargetCommonOption>
          <Device>STM32F103C8</Device>
          <Vendor>STMicroelectronics</Vendor>
          <PackID>Keil.STM32F1xx_DFP.2.4.1</PackID>
          <Cpu>IRAM(0x20000000,0x00005000) IROM(0x08000000,0x00010000) CPUTYPE("Cortex-M3") CLOCK(12000000) ELITTLE</Cpu>
          <OutputDirectory>.\Objects\</OutputDirectory>
          <OutputName>demo_f103</OutputName>
          <CreateExecutable>1</CreateExecutable>
          <CreateLib>0</CreateLib>
          <CreateHexFile>1</CreateHexFile>
          <DebugInformation>1</DebugInformation>
          <BeforeMake>
            <RunUserProg1>0</RunUserProg1>
            <UserProg1Name>pre.bat</UserProg1Name>
          </BeforeMake>
        </TargetCommonOption>
        <TargetArmAds>
          <ArmAdsMisc>
            <useUlib>1</useUlib>
          </ArmAdsMisc>
          <Cads>
            <Optim>2</Optim>
            <OneElfS>1</OneElfS>
            <v6Lang>3</v6Lang>
            <VariousControls>
              <MiscControls>-Wno-unused-parameter</MiscControls>
              <Define>USE_HAL_DRIVER, STM32F103xB</Define>
              <Undefine></Undefine>
              <IncludePath>..\Core\Inc;..\Drivers\CMSIS\Include</IncludePath>
            </VariousControls>
          </Cads>
          <Aads>
            <ClangAsOpt>1</ClangAsOpt>
            <VariousControls>
              <MiscControls></MiscControls>
              <Define></Define>
              <Undefine></Undefine>
              <IncludePath></IncludePath>
            </VariousControls>
          </Aads>
          <LDads>
            <umfTarg>0</umfTarg>
            <ScatterFile>.\demo_f103.sct</ScatterFile>
            <Misc></Misc>
          </LDads>
        </TargetArmAds>
      </TargetOption>
      <Groups>
        <Group>
          <GroupName>Application/User</GroupName>
          <Files>
            <File>
              <FileName>main.c</FileName>
              <FileType>1</FileType>
              <FilePath>..\Core\Src\main.c</FilePath>
              <FileOption>
                <CommonProperty>
                  <IncludeInBuild>2</IncludeInBuild>
                </CommonProperty>
                <FileArmAds>
                  <Cads>
                    <VariousControls>
                      <MiscControls>-O0</MiscControls>
                      <Define>FILE_LOCAL_MACRO=1</Define>
                      <Undefine></Undefine>
                      <IncludePath>..\Board\Inc</IncludePath>
                    </VariousControls>
                  </Cads>
                </FileArmAds>
              </FileOption>
            </File>
            <File>
              <FileName>legacy_unused.c</FileName>
              <FileType>1</FileType>
              <FilePath>..\Core\Src\legacy_unused.c</FilePath>
              <FileOption>
                <CommonProperty>
                  <IncludeInBuild>0</IncludeInBuild>
                </CommonProperty>
              </FileOption>
            </File>
          </Files>
        </Group>
        <Group>
          <GroupName>DisabledGroup</GroupName>
          <GroupOption>
            <CommonProperty>
              <IncludeInBuild>0</IncludeInBuild>
            </CommonProperty>
          </GroupOption>
          <Files>
            <File>
              <FileName>skip_me.c</FileName>
              <FileType>1</FileType>
              <FilePath>..\Core\Src\skip_me.c</FilePath>
            </File>
          </Files>
        </Group>
      </Groups>
    </Target>
    <Target>
      <TargetName>DSP_StaticLib_AC5</TargetName>
      <ToolsetNumber>0x4</ToolsetNumber>
      <ToolsetName>ARM-ADS</ToolsetName>
      <pCCUsed>5060960::V5.06 update 7 (build 960)::ARMCC</pCCUsed>
      <uAC6>0</uAC6>
      <TargetOption>
        <TargetCommonOption>
          <Device>STM32F407VETx</Device>
          <Vendor>STMicroelectronics</Vendor>
          <Cpu>IRAM(0x20000000-0x2001FFFF) IROM(0x08000000-0x0807FFFF) CPUTYPE("Cortex-M4") FPU2 CLOCK(168000000) ELITTLE</Cpu>
          <OutputDirectory>.\LibOut\</OutputDirectory>
          <NameOfExecutable>alg_core</NameOfExecutable>
          <CreateExecutable>0</CreateExecutable>
          <CreateLib>1</CreateLib>
          <AfterMake>
            <RunUserProg1>1</RunUserProg1>
            <UserProg1Name>copy_lib.bat</UserProg1Name>
          </AfterMake>
        </TargetCommonOption>
        <TargetArmAds>
          <Cads>
            <uC99>1</uC99>
            <VariousControls>
              <MiscControls>--diag_suppress=177</MiscControls>
              <Define>ARM_MATH_CM4</Define>
              <IncludePath>..\DSP\Inc</IncludePath>
            </VariousControls>
          </Cads>
        </TargetArmAds>
      </TargetOption>
      <Groups>
        <Group>
          <GroupName>DSP</GroupName>
          <Files>
            <File>
              <FileName>fft.c</FileName>
              <FileType>1</FileType>
              <FilePath>..\DSP\Src\fft.c</FilePath>
            </File>
          </Files>
        </Group>
      </Groups>
    </Target>
  </Targets>
</Project>
"#;

    #[test]
    fn parses_multi_target_ac6_ac5_exclusions_overrides_and_static_lib() {
        let proj =
            parse_uvprojx_str(MULTI_TARGET_FIXTURE, "MDK-ARM/Demo.uvprojx").expect("parse uvprojx");
        assert_eq!(proj.project_file, PathBuf::from("MDK-ARM/Demo.uvprojx"));
        assert_eq!(proj.targets.len(), 2);

        let t0 = &proj.targets[0];
        assert_eq!(t0.target_name, "STM32F103_AC6");
        assert_eq!(t0.compiler, KeilCompilerKind::Ac6);
        assert!(t0.is_executable());
        assert!(t0.use_microlib);
        assert_eq!(t0.cpu.core, KeilCoreKind::CortexM3);
        assert_eq!(t0.cpu.fpu, KeilFpuKind::None);
        assert_eq!(
            t0.cpu.irom,
            Some(KeilMemoryRange {
                start: 0x0800_0000,
                size: 0x1_0000
            })
        );
        assert_eq!(
            t0.artifact_path_from_uvprojx,
            PathBuf::from("Objects").join("demo_f103.axf")
        );
        assert_eq!(
            t0.scatter_file_from_uvprojx,
            Some(PathBuf::from("demo_f103.sct"))
        );
        assert!(!t0.before_make.has_active_commands());

        let resolved = t0.resolved_files(&proj.rte_files);
        assert_eq!(resolved.len(), 3);
        assert!(resolved[0].included_in_build);
        assert_eq!(resolved[0].file_name, "main.c");
        assert!(resolved[0].defines.contains(&"USE_HAL_DRIVER".to_string()));
        assert!(
            resolved[0]
                .defines
                .contains(&"FILE_LOCAL_MACRO=1".to_string())
        );
        assert_eq!(resolved[0].include_paths.len(), 3);
        assert_eq!(resolved[0].misc_controls, "-Wno-unused-parameter -O0");
        assert!(!resolved[1].included_in_build);
        assert!(!resolved[2].included_in_build);

        let t1 = &proj.targets[1];
        assert_eq!(t1.target_name, "DSP_StaticLib_AC5");
        assert_eq!(t1.compiler, KeilCompilerKind::Ac5);
        assert!(!t1.is_executable());
        assert_eq!(t1.output_kind, KeilOutputKind::StaticLibrary);
        assert_eq!(t1.cpu.core, KeilCoreKind::CortexM4);
        assert_eq!(t1.cpu.fpu, KeilFpuKind::SinglePrecision);
        assert_eq!(
            t1.cpu.irom,
            Some(KeilMemoryRange {
                start: 0x0800_0000,
                size: 0x8_0000
            })
        );
        assert_eq!(
            t1.artifact_path_from_uvprojx,
            PathBuf::from("LibOut").join("alg_core.lib")
        );
        assert!(t1.after_make.has_active_commands());
    }

    #[test]
    fn parses_gbk_encoded_uvprojx_with_chinese_groups_and_paths() {
        let xml_utf8 = r#"<?xml version="1.0" encoding="GB2312"?>
<Project>
  <Targets>
    <Target>
      <TargetName>电机控制_主控</TargetName>
      <uAC6>0</uAC6>
      <TargetOption>
        <TargetCommonOption>
          <Device>STM32F103C8</Device>
          <OutputDirectory>.\输出目录\</OutputDirectory>
          <OutputName>电机固件</OutputName>
        </TargetCommonOption>
      </TargetOption>
      <Groups>
        <Group>
          <GroupName>应用层/中文分组</GroupName>
          <Files>
            <File>
              <FileName>主程序.c</FileName>
              <FileType>1</FileType>
              <FilePath>..\源码 目录\主程序.c</FilePath>
            </File>
          </Files>
        </Group>
      </Groups>
    </Target>
  </Targets>
</Project>"#;
        let (gbk_bytes, _, had_err) = GB18030.encode(xml_utf8);
        assert!(!had_err);
        let proj = parse_uvprojx_bytes(&gbk_bytes, "项目/电机.uvprojx").expect("parse GBK uvprojx");
        assert_eq!(proj.targets[0].target_name, "电机控制_主控");
        assert_eq!(
            proj.targets[0].artifact_path_from_uvprojx,
            PathBuf::from("输出目录").join("电机固件.axf")
        );
        assert_eq!(proj.targets[0].groups[0].group_name, "应用层/中文分组");
        assert_eq!(proj.targets[0].groups[0].files[0].file_name, "主程序.c");
    }

    #[test]
    fn handles_empty_rte_excluded_target_infos_and_pdsc_device_defines() {
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<Project>
  <Targets>
    <Target>
      <TargetName>AC6_Debug</TargetName>
      <uAC6>1</uAC6>
      <TargetOption>
        <TargetCommonOption>
          <Device>STM32F103C8</Device>
          <OutputDirectory>.\build\</OutputDirectory>
          <OutputName>app</OutputName>
        </TargetCommonOption>
        <TargetArmAds>
          <Cads><vShortEn>1</vShortEn><vShortWch>1</vShortWch></Cads>
          <LDads><noStLib>1</noStLib></LDads>
        </TargetArmAds>
      </TargetOption>
      <Groups />
    </Target>
  </Targets>
  <RTE>
    <apis />
    <components>
      <component Cclass="RTOS" Cgroup="Core" Cvendor="ARM" Cversion="1.0.0">
        <targetInfos>
          <targetInfo excluded="1" name="AC6_Debug" />
        </targetInfos>
      </component>
      <component Cclass="CMSIS" Cgroup="CORE" Cvendor="ARM" Cversion="6.1.0">
        <targetInfos>
          <targetInfo name="AC6_Debug" />
        </targetInfos>
      </component>
    </components>
    <files />
  </RTE>
</Project>"#;
        let proj = parse_uvprojx_str(xml, "demo.uvprojx").expect("parse rte uvprojx");
        assert!(proj.targets[0].no_stdlib);
        assert!(proj.targets[0].short_enums);
        assert!(proj.targets[0].short_wchar);
        assert_eq!(proj.rte_components.len(), 2);
        assert!(!proj.rte_components[0].is_active_for_target("AC6_Debug"));
        assert!(proj.rte_components[1].is_active_for_target("AC6_Debug"));
        assert!(proj.rte_components[1].is_header_only_cmsis_core());

        let pdsc = r#"<?xml version="1.0" encoding="UTF-8"?>
<package>
  <devices>
    <family Dfamily="STM32F1 Series">
      <subFamily DsubFamily="STM32F103">
        <device Dname="STM32F103C8">
          <compile header="Device/Include/stm32f10x.h" define="STM32F10X_MD"/>
        </device>
      </subFamily>
    </family>
  </devices>
</package>"#;
        let (defs, hdr_dirs) = parse_pdsc_device_compile_info(pdsc, "STM32F103C8");
        assert_eq!(defs, vec!["STM32F10X_MD".to_string()]);
        assert_eq!(hdr_dirs, vec![PathBuf::from("Device/Include")]);
    }
}
