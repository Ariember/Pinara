use std::collections::BTreeSet;
use std::fmt;

use crate::tools::ToolKind;

/// Default wall-clock timeout (seconds) for an external quick-install command
/// (large toolchains such as LLVM or Arm GNU Toolchain can take several minutes).
pub const DEFAULT_INSTALL_TIMEOUT_SECS: u64 = 600;

/// Maximum number of recent cleaned log lines retained per install job for UI tooltips/previews.
pub const MAX_INSTALL_RECENT_LINES: usize = 24;

/// Built-in formatter binaries supported by Pinara's quick-install recipes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FormatterTool {
    ClangFormat,
    CmakeFormat,
    Rustfmt,
    Ruff,
    Black,
    Gofmt,
    Prettier,
}

impl FormatterTool {
    pub const ALL: &'static [FormatterTool] = &[
        FormatterTool::ClangFormat,
        FormatterTool::CmakeFormat,
        FormatterTool::Rustfmt,
        FormatterTool::Ruff,
        FormatterTool::Black,
        FormatterTool::Gofmt,
        FormatterTool::Prettier,
    ];

    pub const fn id(self) -> &'static str {
        match self {
            FormatterTool::ClangFormat => "clang-format",
            FormatterTool::CmakeFormat => "cmake-format",
            FormatterTool::Rustfmt => "rustfmt",
            FormatterTool::Ruff => "ruff",
            FormatterTool::Black => "black",
            FormatterTool::Gofmt => "gofmt",
            FormatterTool::Prettier => "prettier",
        }
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            FormatterTool::ClangFormat => "clang-format",
            FormatterTool::CmakeFormat => "cmake-format",
            FormatterTool::Rustfmt => "rustfmt",
            FormatterTool::Ruff => "Ruff",
            FormatterTool::Black => "Black",
            FormatterTool::Gofmt => "gofmt",
            FormatterTool::Prettier => "Prettier",
        }
    }

    /// Maps a built-in formatter preset id or executable stem to a `FormatterTool`.
    pub fn from_program_or_id(value: &str) -> Option<Self> {
        let lower = value.trim().to_ascii_lowercase();
        let stem = lower
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(&lower)
            .trim_end_matches(".exe")
            .trim_end_matches(".cmd")
            .trim_end_matches(".bat");
        match stem {
            "clang-format" => Some(Self::ClangFormat),
            "cmake-format" => Some(Self::CmakeFormat),
            "rustfmt" => Some(Self::Rustfmt),
            "ruff" => Some(Self::Ruff),
            "black" => Some(Self::Black),
            "gofmt" => Some(Self::Gofmt),
            "prettier" => Some(Self::Prettier),
            _ => None,
        }
    }
}

/// Unified quick-install target covering toolchains, language server (`clangd`), and formatters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum InstallTarget {
    Tool(ToolKind),
    Formatter(FormatterTool),
}

impl InstallTarget {
    pub fn id(self) -> String {
        match self {
            InstallTarget::Tool(kind) => format!("tool-{}", kind.id()),
            InstallTarget::Formatter(fmt) => format!("fmt-{}", fmt.id()),
        }
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            InstallTarget::Tool(kind) => kind.display_name(),
            InstallTarget::Formatter(fmt) => fmt.display_name(),
        }
    }

    /// Official upstream download or installation page used as a fallback link.
    pub const fn official_download_url(self) -> &'static str {
        match self {
            InstallTarget::Tool(ToolKind::Cmake) => "https://cmake.org/download/",
            InstallTarget::Tool(ToolKind::Ninja) => "https://github.com/ninja-build/ninja/releases",
            InstallTarget::Tool(ToolKind::ArmGcc | ToolKind::ArmGdb) => {
                "https://developer.arm.com/downloads/-/arm-gnu-toolchain-downloads"
            }
            InstallTarget::Tool(ToolKind::Clangd)
            | InstallTarget::Formatter(FormatterTool::ClangFormat) => "https://releases.llvm.org/",
            InstallTarget::Tool(ToolKind::OpenOcd) => {
                "https://github.com/xpack-dev-tools/openocd-xpack/releases"
            }
            InstallTarget::Formatter(FormatterTool::CmakeFormat) => {
                "https://pypi.org/project/cmakelang/"
            }
            InstallTarget::Formatter(FormatterTool::Rustfmt) => "https://rustup.rs/",
            InstallTarget::Formatter(FormatterTool::Ruff) => {
                "https://docs.astral.sh/ruff/installation/"
            }
            InstallTarget::Formatter(FormatterTool::Black) => "https://pypi.org/project/black/",
            InstallTarget::Formatter(FormatterTool::Gofmt) => "https://go.dev/dl/",
            InstallTarget::Formatter(FormatterTool::Prettier) => "https://prettier.io/docs/install",
        }
    }

    /// Whether completing this target should trigger a toolchain re-probe (`tools.toml` / `clangd`).
    pub const fn affects_toolchain(self) -> bool {
        matches!(self, InstallTarget::Tool(_))
    }

    /// Whether completing this target should trigger a formatter availability re-probe.
    pub const fn affects_formatters(self) -> bool {
        matches!(
            self,
            InstallTarget::Formatter(_) | InstallTarget::Tool(ToolKind::Clangd)
        )
    }
}

/// Supported local package managers used by Pinara's quick-install backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PackageManagerKind {
    Winget,
    Uv,
    Pip,
    Npm,
    Rustup,
    Scoop,
    Choco,
}

impl PackageManagerKind {
    pub const ALL: &'static [PackageManagerKind] = &[
        PackageManagerKind::Winget,
        PackageManagerKind::Uv,
        PackageManagerKind::Pip,
        PackageManagerKind::Npm,
        PackageManagerKind::Rustup,
        PackageManagerKind::Scoop,
        PackageManagerKind::Choco,
    ];

    pub const fn id(self) -> &'static str {
        match self {
            PackageManagerKind::Winget => "winget",
            PackageManagerKind::Uv => "uv",
            PackageManagerKind::Pip => "pip",
            PackageManagerKind::Npm => "npm",
            PackageManagerKind::Rustup => "rustup",
            PackageManagerKind::Scoop => "scoop",
            PackageManagerKind::Choco => "choco",
        }
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            PackageManagerKind::Winget => "WinGet",
            PackageManagerKind::Uv => "uv",
            PackageManagerKind::Pip => "pip",
            PackageManagerKind::Npm => "npm",
            PackageManagerKind::Rustup => "rustup",
            PackageManagerKind::Scoop => "Scoop",
            PackageManagerKind::Choco => "Chocolatey",
        }
    }
}

impl fmt::Display for PackageManagerKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.display_name())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InstallNoteKind {
    OfficialMsi,
    NinjaPortable,
    ArmGnuBundle,
    LlvmBundle,
    OpenOcdScripts,
    ClangFormatUv,
    ClangFormatPip,
    LlvmFullSuite,
    CmakeFormatUv,
    CmakeFormatPip,
    RustfmtComponent,
    GoToolchain,
    PrettierGlobal,
}

impl InstallNoteKind {
    fn text(self) -> &'static str {
        match self {
            Self::OfficialMsi => crate::tr!("core.install.note_official_msi"),
            Self::NinjaPortable => crate::tr!("core.install.note_ninja_portable"),
            Self::ArmGnuBundle => crate::tr!("core.install.note_arm_gnu_bundle"),
            Self::LlvmBundle => crate::tr!("core.install.note_llvm_bundle"),
            Self::OpenOcdScripts => crate::tr!("core.install.note_openocd_scripts"),
            Self::ClangFormatUv => crate::tr!("core.install.note_clang_format_uv"),
            Self::ClangFormatPip => crate::tr!("core.install.note_clang_format_pip"),
            Self::LlvmFullSuite => crate::tr!("core.install.note_llvm_full_suite"),
            Self::CmakeFormatUv => crate::tr!("core.install.note_cmake_format_uv"),
            Self::CmakeFormatPip => crate::tr!("core.install.note_cmake_format_pip"),
            Self::RustfmtComponent => crate::tr!("core.install.note_rustfmt_component"),
            Self::GoToolchain => crate::tr!("core.install.note_go_toolchain"),
            Self::PrettierGlobal => crate::tr!("core.install.note_prettier_global"),
        }
    }
}

/// A declarative, shell-free installation recipe for a target via a specific package manager.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InstallRecipe {
    pub id: &'static str,
    pub manager: PackageManagerKind,
    pub label: &'static str,
    pub package_spec: &'static str,
    /// Direct argv arguments passed to the package manager (no shell interpolation).
    pub args: &'static [&'static str],
    /// Optional concise note shown in dropdown/tooltip (e.g. shared bundle info).
    note_kind: Option<InstallNoteKind>,
    /// All targets satisfied when this recipe succeeds (including the primary target).
    pub provides: &'static [InstallTarget],
}

impl InstallRecipe {
    /// Returns the localized optional concise note shown in dropdowns and tooltips.
    pub fn note(&self) -> Option<&'static str> {
        self.note_kind.map(InstallNoteKind::text)
    }

    /// Human-readable command string for tooltips, logs, and clipboard copy.
    pub fn command_preview(&self) -> String {
        let mut parts = Vec::with_capacity(self.args.len() + 1);
        parts.push(self.manager.id().to_string());
        for &arg in self.args {
            if arg.contains(' ') {
                parts.push(format!("\"{arg}\""));
            } else {
                parts.push(arg.to_string());
            }
        }
        parts.join(" ")
    }

    pub fn provides_toolchain(&self) -> bool {
        self.provides.iter().any(|t| t.affects_toolchain())
    }

    pub fn provides_formatter(&self) -> bool {
        self.provides.iter().any(|t| t.affects_formatters())
    }
}

const PROVIDES_CMAKE: &[InstallTarget] = &[InstallTarget::Tool(ToolKind::Cmake)];
const PROVIDES_NINJA: &[InstallTarget] = &[InstallTarget::Tool(ToolKind::Ninja)];
const PROVIDES_ARM_GNU: &[InstallTarget] = &[
    InstallTarget::Tool(ToolKind::ArmGcc),
    InstallTarget::Tool(ToolKind::ArmGdb),
];
const PROVIDES_LLVM: &[InstallTarget] = &[
    InstallTarget::Tool(ToolKind::Clangd),
    InstallTarget::Formatter(FormatterTool::ClangFormat),
];
const PROVIDES_CLANG_FORMAT_ONLY: &[InstallTarget] =
    &[InstallTarget::Formatter(FormatterTool::ClangFormat)];
const PROVIDES_OPENOCD: &[InstallTarget] = &[InstallTarget::Tool(ToolKind::OpenOcd)];
const PROVIDES_CMAKE_FORMAT: &[InstallTarget] =
    &[InstallTarget::Formatter(FormatterTool::CmakeFormat)];
const PROVIDES_RUSTFMT: &[InstallTarget] = &[InstallTarget::Formatter(FormatterTool::Rustfmt)];
const PROVIDES_RUFF: &[InstallTarget] = &[InstallTarget::Formatter(FormatterTool::Ruff)];
const PROVIDES_BLACK: &[InstallTarget] = &[InstallTarget::Formatter(FormatterTool::Black)];
const PROVIDES_GOFMT: &[InstallTarget] = &[InstallTarget::Formatter(FormatterTool::Gofmt)];
const PROVIDES_PRETTIER: &[InstallTarget] = &[InstallTarget::Formatter(FormatterTool::Prettier)];

const RECIPES_CMAKE: &[InstallRecipe] = &[
    InstallRecipe {
        id: "cmake-winget",
        manager: PackageManagerKind::Winget,
        label: "WinGet (Kitware.CMake)",
        package_spec: "Kitware.CMake",
        args: &[
            "install",
            "--id",
            "Kitware.CMake",
            "-e",
            "--accept-package-agreements",
            "--accept-source-agreements",
        ],
        note_kind: Some(InstallNoteKind::OfficialMsi),
        provides: PROVIDES_CMAKE,
    },
    InstallRecipe {
        id: "cmake-scoop",
        manager: PackageManagerKind::Scoop,
        label: "Scoop (cmake)",
        package_spec: "cmake",
        args: &["install", "cmake"],
        note_kind: None,
        provides: PROVIDES_CMAKE,
    },
    InstallRecipe {
        id: "cmake-choco",
        manager: PackageManagerKind::Choco,
        label: "Chocolatey (cmake)",
        package_spec: "cmake",
        args: &["install", "cmake", "-y"],
        note_kind: None,
        provides: PROVIDES_CMAKE,
    },
];

const RECIPES_NINJA: &[InstallRecipe] = &[
    InstallRecipe {
        id: "ninja-winget",
        manager: PackageManagerKind::Winget,
        label: "WinGet (Ninja-build.Ninja)",
        package_spec: "Ninja-build.Ninja",
        args: &[
            "install",
            "--id",
            "Ninja-build.Ninja",
            "-e",
            "--accept-package-agreements",
            "--accept-source-agreements",
        ],
        note_kind: Some(InstallNoteKind::NinjaPortable),
        provides: PROVIDES_NINJA,
    },
    InstallRecipe {
        id: "ninja-scoop",
        manager: PackageManagerKind::Scoop,
        label: "Scoop (ninja)",
        package_spec: "ninja",
        args: &["install", "ninja"],
        note_kind: None,
        provides: PROVIDES_NINJA,
    },
    InstallRecipe {
        id: "ninja-choco",
        manager: PackageManagerKind::Choco,
        label: "Chocolatey (ninja)",
        package_spec: "ninja",
        args: &["install", "ninja", "-y"],
        note_kind: None,
        provides: PROVIDES_NINJA,
    },
];

const RECIPES_ARM_GNU: &[InstallRecipe] = &[
    InstallRecipe {
        id: "arm-gnu-winget",
        manager: PackageManagerKind::Winget,
        label: "WinGet (Arm GNU Toolchain)",
        package_spec: "Arm.GnuArmEmbeddedToolchain",
        args: &[
            "install",
            "--id",
            "Arm.GnuArmEmbeddedToolchain",
            "-e",
            "--accept-package-agreements",
            "--accept-source-agreements",
        ],
        note_kind: Some(InstallNoteKind::ArmGnuBundle),
        provides: PROVIDES_ARM_GNU,
    },
    InstallRecipe {
        id: "arm-gnu-scoop",
        manager: PackageManagerKind::Scoop,
        label: "Scoop (gcc-arm-none-eabi)",
        package_spec: "gcc-arm-none-eabi",
        args: &["install", "gcc-arm-none-eabi"],
        note_kind: Some(InstallNoteKind::ArmGnuBundle),
        provides: PROVIDES_ARM_GNU,
    },
    InstallRecipe {
        id: "arm-gnu-choco",
        manager: PackageManagerKind::Choco,
        label: "Chocolatey (gcc-arm-embedded)",
        package_spec: "gcc-arm-embedded",
        args: &["install", "gcc-arm-embedded", "-y"],
        note_kind: Some(InstallNoteKind::ArmGnuBundle),
        provides: PROVIDES_ARM_GNU,
    },
];

const RECIPES_CLANGD: &[InstallRecipe] = &[
    InstallRecipe {
        id: "clangd-winget",
        manager: PackageManagerKind::Winget,
        label: "WinGet (LLVM.LLVM)",
        package_spec: "LLVM.LLVM",
        args: &[
            "install",
            "--id",
            "LLVM.LLVM",
            "-e",
            "--accept-package-agreements",
            "--accept-source-agreements",
        ],
        note_kind: Some(InstallNoteKind::LlvmBundle),
        provides: PROVIDES_LLVM,
    },
    InstallRecipe {
        id: "clangd-scoop",
        manager: PackageManagerKind::Scoop,
        label: "Scoop (llvm)",
        package_spec: "llvm",
        args: &["install", "llvm"],
        note_kind: Some(InstallNoteKind::LlvmBundle),
        provides: PROVIDES_LLVM,
    },
    InstallRecipe {
        id: "clangd-choco",
        manager: PackageManagerKind::Choco,
        label: "Chocolatey (llvm)",
        package_spec: "llvm",
        args: &["install", "llvm", "-y"],
        note_kind: Some(InstallNoteKind::LlvmBundle),
        provides: PROVIDES_LLVM,
    },
];

const RECIPES_OPENOCD: &[InstallRecipe] = &[
    InstallRecipe {
        id: "openocd-winget",
        manager: PackageManagerKind::Winget,
        label: "WinGet (xPack OpenOCD)",
        package_spec: "xpack-dev-tools.openocd-xpack",
        args: &[
            "install",
            "--id",
            "xpack-dev-tools.openocd-xpack",
            "-e",
            "--accept-package-agreements",
            "--accept-source-agreements",
        ],
        note_kind: Some(InstallNoteKind::OpenOcdScripts),
        provides: PROVIDES_OPENOCD,
    },
    InstallRecipe {
        id: "openocd-scoop",
        manager: PackageManagerKind::Scoop,
        label: "Scoop (openocd)",
        package_spec: "openocd",
        args: &["install", "openocd"],
        note_kind: None,
        provides: PROVIDES_OPENOCD,
    },
];

const RECIPES_CLANG_FORMAT: &[InstallRecipe] = &[
    InstallRecipe {
        id: "clang-format-uv",
        manager: PackageManagerKind::Uv,
        label: "uv tool (clang-format)",
        package_spec: "clang-format",
        args: &["tool", "install", "clang-format"],
        note_kind: Some(InstallNoteKind::ClangFormatUv),
        provides: PROVIDES_CLANG_FORMAT_ONLY,
    },
    InstallRecipe {
        id: "clang-format-pip",
        manager: PackageManagerKind::Pip,
        label: "pip (clang-format)",
        package_spec: "clang-format",
        args: &["install", "--user", "clang-format"],
        note_kind: Some(InstallNoteKind::ClangFormatPip),
        provides: PROVIDES_CLANG_FORMAT_ONLY,
    },
    InstallRecipe {
        id: "clang-format-winget",
        manager: PackageManagerKind::Winget,
        label: "WinGet (LLVM.LLVM)",
        package_spec: "LLVM.LLVM",
        args: &[
            "install",
            "--id",
            "LLVM.LLVM",
            "-e",
            "--accept-package-agreements",
            "--accept-source-agreements",
        ],
        note_kind: Some(InstallNoteKind::LlvmFullSuite),
        provides: PROVIDES_LLVM,
    },
    InstallRecipe {
        id: "clang-format-scoop",
        manager: PackageManagerKind::Scoop,
        label: "Scoop (llvm)",
        package_spec: "llvm",
        args: &["install", "llvm"],
        note_kind: Some(InstallNoteKind::LlvmBundle),
        provides: PROVIDES_LLVM,
    },
];

const RECIPES_CMAKE_FORMAT: &[InstallRecipe] = &[
    InstallRecipe {
        id: "cmake-format-uv",
        manager: PackageManagerKind::Uv,
        label: "uv tool (cmakelang)",
        package_spec: "cmakelang",
        args: &["tool", "install", "cmakelang"],
        note_kind: Some(InstallNoteKind::CmakeFormatUv),
        provides: PROVIDES_CMAKE_FORMAT,
    },
    InstallRecipe {
        id: "cmake-format-pip",
        manager: PackageManagerKind::Pip,
        label: "pip (cmakelang)",
        package_spec: "cmakelang",
        args: &["install", "--user", "cmakelang"],
        note_kind: Some(InstallNoteKind::CmakeFormatPip),
        provides: PROVIDES_CMAKE_FORMAT,
    },
];

const RECIPES_RUSTFMT: &[InstallRecipe] = &[InstallRecipe {
    id: "rustfmt-rustup",
    manager: PackageManagerKind::Rustup,
    label: "rustup component",
    package_spec: "rustfmt",
    args: &["component", "add", "rustfmt"],
    note_kind: Some(InstallNoteKind::RustfmtComponent),
    provides: PROVIDES_RUSTFMT,
}];

const RECIPES_RUFF: &[InstallRecipe] = &[
    InstallRecipe {
        id: "ruff-uv",
        manager: PackageManagerKind::Uv,
        label: "uv tool (ruff)",
        package_spec: "ruff",
        args: &["tool", "install", "ruff"],
        note_kind: None,
        provides: PROVIDES_RUFF,
    },
    InstallRecipe {
        id: "ruff-winget",
        manager: PackageManagerKind::Winget,
        label: "WinGet (astral-sh.ruff)",
        package_spec: "astral-sh.ruff",
        args: &[
            "install",
            "--id",
            "astral-sh.ruff",
            "-e",
            "--accept-package-agreements",
            "--accept-source-agreements",
        ],
        note_kind: None,
        provides: PROVIDES_RUFF,
    },
    InstallRecipe {
        id: "ruff-pip",
        manager: PackageManagerKind::Pip,
        label: "pip (ruff)",
        package_spec: "ruff",
        args: &["install", "--user", "ruff"],
        note_kind: None,
        provides: PROVIDES_RUFF,
    },
];

const RECIPES_BLACK: &[InstallRecipe] = &[
    InstallRecipe {
        id: "black-uv",
        manager: PackageManagerKind::Uv,
        label: "uv tool (black)",
        package_spec: "black",
        args: &["tool", "install", "black"],
        note_kind: None,
        provides: PROVIDES_BLACK,
    },
    InstallRecipe {
        id: "black-pip",
        manager: PackageManagerKind::Pip,
        label: "pip (black)",
        package_spec: "black",
        args: &["install", "--user", "black"],
        note_kind: None,
        provides: PROVIDES_BLACK,
    },
];

const RECIPES_GOFMT: &[InstallRecipe] = &[
    InstallRecipe {
        id: "gofmt-winget",
        manager: PackageManagerKind::Winget,
        label: "WinGet (GoLang.Go)",
        package_spec: "GoLang.Go",
        args: &[
            "install",
            "--id",
            "GoLang.Go",
            "-e",
            "--accept-package-agreements",
            "--accept-source-agreements",
        ],
        note_kind: Some(InstallNoteKind::GoToolchain),
        provides: PROVIDES_GOFMT,
    },
    InstallRecipe {
        id: "gofmt-scoop",
        manager: PackageManagerKind::Scoop,
        label: "Scoop (go)",
        package_spec: "go",
        args: &["install", "go"],
        note_kind: Some(InstallNoteKind::GoToolchain),
        provides: PROVIDES_GOFMT,
    },
];

const RECIPES_PRETTIER: &[InstallRecipe] = &[InstallRecipe {
    id: "prettier-npm",
    manager: PackageManagerKind::Npm,
    label: "npm (-g prettier)",
    package_spec: "prettier",
    args: &["install", "-g", "prettier"],
    note_kind: Some(InstallNoteKind::PrettierGlobal),
    provides: PROVIDES_PRETTIER,
}];

/// Returns all known recipes for `target` in default preference order.
pub fn recipes_for_target(target: InstallTarget) -> &'static [InstallRecipe] {
    match target {
        InstallTarget::Tool(ToolKind::Cmake) => RECIPES_CMAKE,
        InstallTarget::Tool(ToolKind::Ninja) => RECIPES_NINJA,
        InstallTarget::Tool(ToolKind::ArmGcc | ToolKind::ArmGdb) => RECIPES_ARM_GNU,
        InstallTarget::Tool(ToolKind::Clangd) => RECIPES_CLANGD,
        InstallTarget::Tool(ToolKind::OpenOcd) => RECIPES_OPENOCD,
        InstallTarget::Formatter(FormatterTool::ClangFormat) => RECIPES_CLANG_FORMAT,
        InstallTarget::Formatter(FormatterTool::CmakeFormat) => RECIPES_CMAKE_FORMAT,
        InstallTarget::Formatter(FormatterTool::Rustfmt) => RECIPES_RUSTFMT,
        InstallTarget::Formatter(FormatterTool::Ruff) => RECIPES_RUFF,
        InstallTarget::Formatter(FormatterTool::Black) => RECIPES_BLACK,
        InstallTarget::Formatter(FormatterTool::Gofmt) => RECIPES_GOFMT,
        InstallTarget::Formatter(FormatterTool::Prettier) => RECIPES_PRETTIER,
    }
}

/// Filters `recipes_for_target(target)` to those whose package manager is available on this host.
pub fn available_recipes_for_target(
    target: InstallTarget,
    available_managers: &BTreeSet<PackageManagerKind>,
) -> Vec<&'static InstallRecipe> {
    recipes_for_target(target)
        .iter()
        .filter(|r| available_managers.contains(&r.manager))
        .collect()
}

/// Picks the best available recipe for `target`, preferring the first available recipe in priority order.
pub fn recommended_recipe_for_target(
    target: InstallTarget,
    available_managers: &BTreeSet<PackageManagerKind>,
) -> Option<&'static InstallRecipe> {
    available_recipes_for_target(target, available_managers)
        .into_iter()
        .next()
}

/// Looks up a recipe by its stable `id` across a target's recipe list.
pub fn find_recipe_by_id(target: InstallTarget, recipe_id: &str) -> Option<&'static InstallRecipe> {
    recipes_for_target(target)
        .iter()
        .find(|r| r.id == recipe_id)
}

/// Monotonic identifier for stale-result protection across quick-install tasks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct InstallJobId(pub u64);

/// Final outcome of a quick-install command run in `pinara-engine`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallOutcome {
    Succeeded {
        already_installed: bool,
        duration_ms: u64,
        summary: String,
    },
    Failed {
        exit_code: Option<i32>,
        summary: String,
        detail: String,
    },
    TimedOut {
        timeout_secs: u64,
    },
    Cancelled,
    ManagerUnavailable {
        manager: PackageManagerKind,
        hint: String,
    },
}

/// WinGet HRESULT `0x8A15002B` (`APPINSTALLER_CLI_ERROR_UPDATE_NOT_APPLICABLE`),
/// returned when the package is already installed and up-to-date.
pub const WINGET_EXIT_ALREADY_INSTALLED: i32 = -1_978_335_189;

/// Evaluates whether a package manager exit code indicates success (or already installed).
pub fn classify_install_exit_code(manager: PackageManagerKind, code: i32) -> Option<bool> {
    if code == 0 {
        return Some(false);
    }
    if manager == PackageManagerKind::Winget && code == WINGET_EXIT_ALREADY_INSTALLED {
        return Some(true);
    }
    None
}

/// Strips ANSI escape sequences and carriage-return spinner noise from installer output chunks,
/// returning clean non-empty lines suitable for live UI progress indicators.
pub fn clean_install_output_lines(raw_chunk: &str) -> Vec<String> {
    let stripped = strip_ansi_escapes(raw_chunk);
    let mut lines = Vec::new();
    for segment in stripped.split(['\n', '\r']) {
        let trimmed = segment.trim();
        if trimmed.is_empty() || is_spinner_or_bar_noise(trimmed) {
            continue;
        }
        lines.push(trimmed.to_string());
    }
    lines
}

fn strip_ansi_escapes(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    // CSI sequence ends with a byte in 0x40..=0x7E
                    for next in chars.by_ref() {
                        if ('@'..='~').contains(&next) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    // OSC sequence ends with BEL (\x07) or ST (\x1b\\)
                    while let Some(next) = chars.next() {
                        if next == '\x07' {
                            break;
                        }
                        if next == '\x1b' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                _ => {}
            }
        } else if !ch.is_control() || ch == '\n' || ch == '\r' || ch == '\t' {
            out.push(ch);
        }
    }
    out
}

fn is_spinner_or_bar_noise(line: &str) -> bool {
    if matches!(line, "-" | "\\" | "|" | "/" | "…" | ".") {
        return true;
    }
    // Pure block-character progress bars emitted by WinGet (e.g. `███████░░░░░`)
    line.chars().all(|c| {
        matches!(
            c,
            ' ' | '-'
                | '='
                | '#'
                | '█'
                | '▓'
                | '▒'
                | '░'
                | '▏'
                | '▎'
                | '▍'
                | '▌'
                | '▋'
                | '▊'
                | '▉'
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_tool_and_formatter_has_recipes_and_official_url() {
        for &kind in ToolKind::ALL {
            let target = InstallTarget::Tool(kind);
            let recipes = recipes_for_target(target);
            assert!(
                !recipes.is_empty(),
                "expected at least one recipe for {:?}",
                target
            );
            assert!(target.official_download_url().starts_with("https://"));
            for recipe in recipes {
                assert!(
                    recipe.provides.contains(&target),
                    "recipe {} must list target {:?} in provides",
                    recipe.id,
                    target
                );
                assert!(!recipe.command_preview().is_empty());
            }
        }

        for &fmt in FormatterTool::ALL {
            let target = InstallTarget::Formatter(fmt);
            let recipes = recipes_for_target(target);
            assert!(
                !recipes.is_empty(),
                "expected at least one recipe for {:?}",
                target
            );
            assert!(target.official_download_url().starts_with("https://"));
            for recipe in recipes {
                assert!(
                    recipe.provides.contains(&target),
                    "recipe {} must list target {:?} in provides",
                    recipe.id,
                    target
                );
            }
        }
    }

    #[test]
    fn maps_formatter_program_names_and_filters_by_available_managers() {
        assert_eq!(
            FormatterTool::from_program_or_id("clang-format"),
            Some(FormatterTool::ClangFormat)
        );
        assert_eq!(
            FormatterTool::from_program_or_id(r"C:\Tools\cmake-format.exe"),
            Some(FormatterTool::CmakeFormat)
        );
        assert_eq!(
            FormatterTool::from_program_or_id("prettier.cmd"),
            Some(FormatterTool::Prettier)
        );
        assert_eq!(FormatterTool::from_program_or_id("unknown-tool"), None);

        let mut managers = BTreeSet::new();
        managers.insert(PackageManagerKind::Pip);
        managers.insert(PackageManagerKind::Winget);
        let rec = recommended_recipe_for_target(
            InstallTarget::Formatter(FormatterTool::ClangFormat),
            &managers,
        )
        .expect("should pick pip over winget when uv is absent");
        assert_eq!(rec.manager, PackageManagerKind::Pip);
        assert_eq!(rec.command_preview(), "pip install --user clang-format");
    }

    #[test]
    fn cleans_winget_ansi_and_spinner_noise_and_classifies_exit_codes() {
        let raw = "\x1b[32m-\r\\\r|\r/\r██████░░░░  45%\r\n已找到 LLVM [LLVM.LLVM]\r\n正在下载...\x1b[0m\r\n█████\r\n";
        let lines = clean_install_output_lines(raw);
        assert_eq!(
            lines,
            vec![
                "██████░░░░  45%".to_string(),
                "已找到 LLVM [LLVM.LLVM]".to_string(),
                "正在下载...".to_string()
            ]
        );

        assert_eq!(
            classify_install_exit_code(PackageManagerKind::Winget, 0),
            Some(false)
        );
        assert_eq!(
            classify_install_exit_code(PackageManagerKind::Winget, WINGET_EXIT_ALREADY_INSTALLED),
            Some(true)
        );
        assert_eq!(
            classify_install_exit_code(PackageManagerKind::Pip, WINGET_EXIT_ALREADY_INSTALLED),
            None
        );
    }
}
