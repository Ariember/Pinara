use std::collections::VecDeque;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::{
    FilePathKey, OutputStream, ProcessExitStatus, TaskId, WorkspaceEpoch, WorkspaceId, sha256_hex,
    strip_windows_verbatim_prefix,
};

/// Default maximum buffered lines in `BoundedLogBuffer`.
pub const DEFAULT_BUILD_LOG_MAX_LINES: usize = 20_000;
/// Default maximum buffered UTF-8 bytes in `BoundedLogBuffer` (4 MiB).
pub const DEFAULT_BUILD_LOG_MAX_BYTES: usize = 4 * 1024 * 1024;
/// Maximum characters per rendered log line segment to prevent pathological single-line layout costs.
pub const DEFAULT_BUILD_LOG_MAX_CHARS_PER_LINE: usize = 2_048;

/// Build provider kind across CMake, ESP-IDF, Keil `.uvprojx`, and Makefile (v0.2 §3.1).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub enum BuildProviderKind {
    #[default]
    #[serde(rename = "cmake")]
    Cmake,
    #[serde(rename = "esp-idf", alias = "esp_idf")]
    EspIdf,
    #[serde(rename = "keil-uvprojx", alias = "keil_uvprojx", alias = "keil")]
    KeilUvprojx,
    #[serde(rename = "makefile", alias = "make")]
    Makefile,
}

impl BuildProviderKind {
    pub const ALL: &'static [BuildProviderKind] =
        &[Self::Cmake, Self::EspIdf, Self::KeilUvprojx, Self::Makefile];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cmake => "cmake",
            Self::EspIdf => "esp-idf",
            Self::KeilUvprojx => "keil-uvprojx",
            Self::Makefile => "makefile",
        }
    }

    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "cmake" => Some(Self::Cmake),
            "esp-idf" | "esp_idf" => Some(Self::EspIdf),
            "keil-uvprojx" | "keil_uvprojx" | "keil" | "uvprojx" => Some(Self::KeilUvprojx),
            "makefile" | "make" | "gnu-make" => Some(Self::Makefile),
            _ => None,
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Cmake => crate::tr!("core.build.provider_cmake"),
            Self::EspIdf => crate::tr!("core.build.provider_esp_idf"),
            Self::KeilUvprojx => crate::tr!("core.build.provider_keil_uvprojx"),
            Self::Makefile => crate::tr!("core.build.provider_makefile"),
        }
    }

    pub const fn short_badge(self) -> &'static str {
        match self {
            Self::Cmake => "CMake",
            Self::EspIdf => "ESP-IDF",
            Self::KeilUvprojx => "Keil",
            Self::Makefile => "Make",
        }
    }

    pub const fn default_project_file(self) -> &'static str {
        match self {
            Self::Cmake | Self::EspIdf => "CMakeLists.txt",
            Self::KeilUvprojx => "",
            Self::Makefile => "Makefile",
        }
    }
}

/// Execution backend mode for Keil `.uvprojx` targets (§3.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeilBuildBackendMode {
    /// P0 default: `UV4.exe -b` preserving 100% native Keil project fidelity.
    #[default]
    Uv4,
    /// P1 opt-in: isolated `.pinara/derived/<target>/build.ninja` invoking `armclang`/`armcc` + `armlink`,
    /// gated by pre-flight static admission (never silently re-runs UV4 once Ninja starts).
    DerivedNinja,
}

impl KeilBuildBackendMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Uv4 => crate::tr!("core.build.keil_backend_uv4"),
            Self::DerivedNinja => crate::tr!("core.build.keil_backend_derived_ninja"),
        }
    }
}

/// Canonicalizes a workspace-relative project file path to forward-slash segments without `./`.
pub fn normalize_relative_project_file(path: &Path) -> PathBuf {
    let raw = strip_windows_verbatim_prefix(path)
        .to_string_lossy()
        .replace('\\', "/");
    let parts: Vec<&str> = raw
        .split('/')
        .filter(|seg| !seg.is_empty() && *seg != ".")
        .collect();
    PathBuf::from(parts.join("/"))
}

/// Uniquely identifies one buildable firmware target across build systems (v0.2 §3.1).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct BuildTargetIdentity {
    pub provider: BuildProviderKind,
    /// Project description file relative to the workspace root
    /// (e.g. `"CMakeLists.txt"`, `"MDK-ARM/Demo.uvprojx"`, `"Makefile"`).
    pub project_file: PathBuf,
    /// Target or build configuration key:
    /// - CMake / ESP-IDF: `"<preset>::<target>"`
    /// - Keil `.uvprojx`: `"<TargetName>"`
    /// - Makefile: `"<goal>"`
    pub target_key: String,
}

impl BuildTargetIdentity {
    pub fn new(
        provider: BuildProviderKind,
        project_file: impl Into<PathBuf>,
        target_key: impl Into<String>,
    ) -> Self {
        let raw_file = project_file.into();
        let normalized_file = if raw_file.as_os_str().is_empty() {
            PathBuf::from(provider.default_project_file())
        } else {
            normalize_relative_project_file(&raw_file)
        };
        Self {
            provider,
            project_file: normalized_file,
            target_key: target_key.into(),
        }
    }

    pub fn for_cmake(preset: &str, target: Option<&str>) -> Self {
        Self::for_cmake_with_file("CMakeLists.txt", preset, target)
    }

    pub fn for_cmake_with_file(
        project_file: impl Into<PathBuf>,
        preset: &str,
        target: Option<&str>,
    ) -> Self {
        Self::new(
            BuildProviderKind::Cmake,
            project_file,
            format!("{}::{}", preset, target.unwrap_or("")),
        )
    }

    pub fn for_esp_idf(preset: &str, target: Option<&str>) -> Self {
        Self::new(
            BuildProviderKind::EspIdf,
            "CMakeLists.txt",
            format!("{}::{}", preset, target.unwrap_or("")),
        )
    }

    pub fn for_keil(project_file: impl Into<PathBuf>, target_name: &str) -> Self {
        Self::new(BuildProviderKind::KeilUvprojx, project_file, target_name)
    }

    pub fn for_makefile(project_file: impl Into<PathBuf>, goal: &str) -> Self {
        let clean_goal = if goal.trim().is_empty() {
            "all"
        } else {
            goal.trim()
        };
        Self::new(BuildProviderKind::Makefile, project_file, clean_goal)
    }

    /// Case-insensitive (on Windows) project file + exact provider + target key comparison.
    pub fn matches(&self, other: &Self) -> bool {
        self.provider == other.provider
            && FilePathKey::from_path(&self.project_file)
                == FilePathKey::from_path(&other.project_file)
            && self.target_key == other.target_key
    }

    /// Human-readable summary for flash/debug/LSP/build banners.
    pub fn display_summary(&self) -> String {
        let file = self.project_file.to_string_lossy().replace('\\', "/");
        if file.is_empty() {
            format!("{} · {}", self.provider.short_badge(), self.target_key)
        } else {
            format!(
                "{} ({file}) · {}",
                self.provider.short_badge(),
                self.target_key
            )
        }
    }

    /// Deterministic, filesystem-safe directory name under `.pinara/derived/<slug>`.
    pub fn derived_dir_slug(&self) -> String {
        let canonical = format!(
            "{}|{}|{}",
            self.provider.as_str(),
            FilePathKey::from_path(&self.project_file).as_str(),
            self.target_key
        );
        let hash = sha256_hex(canonical.as_bytes());
        let short_hash = &hash[..8];
        let sanitize = |s: &str| -> String {
            let mut out = String::with_capacity(s.len().min(32));
            for ch in s.chars() {
                if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') {
                    out.push(ch);
                } else if !out.ends_with('_') {
                    out.push('_');
                }
                if out.len() >= 32 {
                    break;
                }
            }
            let trimmed = out.trim_matches('_');
            if trimmed.is_empty() {
                "target".to_string()
            } else {
                trimmed.to_string()
            }
        };
        format!(
            "{}-{}-{}",
            self.provider.as_str(),
            sanitize(&self.target_key),
            short_hash
        )
    }
}

/// Candidate project entry discovered during read-only workspace inspection (§3.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredProjectEntry {
    pub provider: BuildProviderKind,
    /// Relative to workspace root (e.g. `"CMakeLists.txt"`, `"MDK-ARM/Demo.uvprojx"`, `"Makefile"`).
    pub project_file: PathBuf,
    pub display_label: String,
}

impl DiscoveredProjectEntry {
    pub fn new(provider: BuildProviderKind, project_file: impl Into<PathBuf>) -> Self {
        let norm = normalize_relative_project_file(&project_file.into());
        let file_str = norm.to_string_lossy().replace('\\', "/");
        let display_label = format!("{} — {file_str}", provider.short_badge());
        Self {
            provider,
            project_file: norm,
            display_label,
        }
    }

    pub fn matches_entry(&self, provider: BuildProviderKind, project_file: &Path) -> bool {
        self.provider == provider && self.matches_project_file(project_file)
    }

    pub fn matches_project_file(&self, project_file: &Path) -> bool {
        let norm = normalize_relative_project_file(project_file);
        FilePathKey::from_path(&self.project_file) == FilePathKey::from_path(&norm)
    }
}

/// Explicit machine-local toolchain path overrides for CMake, Keil, and Makefile providers.
///
/// Serves as the explicit integration boundary with `T2` (`CompilerProfileSpec` / `HostToolKind`):
/// persisted only in `.pinara/local.toml`, never written into shared `.pinara/project.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderToolchainPaths {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uv4_executable: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub armclang_executable: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub armcc_executable: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub armasm_executable: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub armlink_executable: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fromelf_executable: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cmsis_pack_root: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gnu_make_executable: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arm_gcc_executable: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ninja_executable: Option<PathBuf>,
    /// Runtime-resolved T2 profile metadata (never serialized into `[toolchains]` in `.pinara/local.toml`).
    #[serde(skip)]
    pub selected_gnu_profile_id: Option<String>,
    #[serde(skip)]
    pub selected_gnu_version: Option<String>,
    #[serde(skip)]
    pub selected_ac6_profile_id: Option<String>,
    #[serde(skip)]
    pub selected_ac6_version: Option<String>,
    #[serde(skip)]
    pub selected_ac5_profile_id: Option<String>,
    #[serde(skip)]
    pub selected_ac5_version: Option<String>,
    #[serde(skip)]
    pub discovered_pack_roots: Vec<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cmake_executable: Option<PathBuf>,
    /// Optional verified `__ARMCC_VERSION` code attached from a `T2` `CompilerProfileSpec`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub armclang_version_code: Option<u32>,
    /// Optional verified `__ARMCC_VERSION` code attached from a `T2` `CompilerProfileSpec`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub armcc_version_code: Option<u32>,
    /// Optional system include directories attached from a `T2` `CompilerProfileSpec`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keil_system_includes_override: Vec<PathBuf>,
}

impl ProviderToolchainPaths {
    /// True when no explicit machine-local path override is stored in `[toolchains]`.
    pub fn is_empty(&self) -> bool {
        self.uv4_executable.is_none()
            && self.armclang_executable.is_none()
            && self.armcc_executable.is_none()
            && self.armasm_executable.is_none()
            && self.armlink_executable.is_none()
            && self.fromelf_executable.is_none()
            && self.cmsis_pack_root.is_none()
            && self.gnu_make_executable.is_none()
            && self.arm_gcc_executable.is_none()
            && self.ninja_executable.is_none()
            && self.cmake_executable.is_none()
            && self.armcc_version_code.is_none()
            && self.armclang_version_code.is_none()
            && self.keil_system_includes_override.is_empty()
    }
    pub fn keil_version_code(&self, kind: crate::keil::KeilCompilerKind) -> Option<u32> {
        match kind {
            crate::keil::KeilCompilerKind::Ac5 => self.armcc_version_code,
            crate::keil::KeilCompilerKind::Ac6 => self.armclang_version_code,
        }
    }

    /// Integration hook for `T2`: fills any unset fields from `fallback` (e.g. T2 discovered profiles
    /// or `ToolchainProbeReport`) while keeping explicit `.pinara/local.toml` choices authoritative.
    pub fn with_fallbacks(&self, fallback: &ProviderToolchainPaths) -> ProviderToolchainPaths {
        let has_path =
            |opt: &Option<PathBuf>| opt.as_ref().is_some_and(|p| !p.as_os_str().is_empty());
        let pick = |primary: &Option<PathBuf>, secondary: &Option<PathBuf>| -> Option<PathBuf> {
            primary
                .as_ref()
                .filter(|p| !p.as_os_str().is_empty())
                .cloned()
                .or_else(|| {
                    secondary
                        .as_ref()
                        .filter(|p| !p.as_os_str().is_empty())
                        .cloned()
                })
        };
        let pick_str = |primary: &Option<String>, secondary: &Option<String>| -> Option<String> {
            primary
                .as_ref()
                .filter(|s| !s.trim().is_empty())
                .cloned()
                .or_else(|| secondary.as_ref().filter(|s| !s.trim().is_empty()).cloned())
        };
        let discovered_pack_roots = if !self.discovered_pack_roots.is_empty() {
            self.discovered_pack_roots.clone()
        } else {
            fallback.discovered_pack_roots.clone()
        };
        let armclang_overridden = has_path(&self.armclang_executable);
        let armcc_overridden = has_path(&self.armcc_executable);
        let keil_system_includes_override = if !self.keil_system_includes_override.is_empty() {
            self.keil_system_includes_override.clone()
        } else if !armclang_overridden && !armcc_overridden {
            fallback.keil_system_includes_override.clone()
        } else {
            Vec::new()
        };

        ProviderToolchainPaths {
            uv4_executable: pick(&self.uv4_executable, &fallback.uv4_executable),
            armclang_executable: pick(&self.armclang_executable, &fallback.armclang_executable),
            armcc_executable: pick(&self.armcc_executable, &fallback.armcc_executable),
            armasm_executable: if armclang_overridden || armcc_overridden {
                self.armasm_executable
                    .as_ref()
                    .filter(|p| !p.as_os_str().is_empty())
                    .cloned()
            } else {
                pick(&self.armasm_executable, &fallback.armasm_executable)
            },
            armlink_executable: if armclang_overridden || armcc_overridden {
                self.armlink_executable
                    .as_ref()
                    .filter(|p| !p.as_os_str().is_empty())
                    .cloned()
            } else {
                pick(&self.armlink_executable, &fallback.armlink_executable)
            },
            fromelf_executable: if armclang_overridden || armcc_overridden {
                self.fromelf_executable
                    .as_ref()
                    .filter(|p| !p.as_os_str().is_empty())
                    .cloned()
            } else {
                pick(&self.fromelf_executable, &fallback.fromelf_executable)
            },
            cmsis_pack_root: pick(&self.cmsis_pack_root, &fallback.cmsis_pack_root),
            gnu_make_executable: pick(&self.gnu_make_executable, &fallback.gnu_make_executable),
            arm_gcc_executable: pick(&self.arm_gcc_executable, &fallback.arm_gcc_executable),
            ninja_executable: pick(&self.ninja_executable, &fallback.ninja_executable),
            selected_gnu_profile_id: pick_str(
                &self.selected_gnu_profile_id,
                &fallback.selected_gnu_profile_id,
            ),
            selected_gnu_version: pick_str(
                &self.selected_gnu_version,
                &fallback.selected_gnu_version,
            ),
            selected_ac6_profile_id: pick_str(
                &self.selected_ac6_profile_id,
                &fallback.selected_ac6_profile_id,
            ),
            selected_ac6_version: pick_str(
                &self.selected_ac6_version,
                &fallback.selected_ac6_version,
            ),
            selected_ac5_profile_id: pick_str(
                &self.selected_ac5_profile_id,
                &fallback.selected_ac5_profile_id,
            ),
            selected_ac5_version: pick_str(
                &self.selected_ac5_version,
                &fallback.selected_ac5_version,
            ),
            discovered_pack_roots,
            cmake_executable: pick(&self.cmake_executable, &fallback.cmake_executable),
            armclang_version_code: if armclang_overridden {
                self.armclang_version_code
            } else {
                self.armclang_version_code
                    .or(fallback.armclang_version_code)
            },
            armcc_version_code: if armcc_overridden {
                self.armcc_version_code
            } else {
                self.armcc_version_code.or(fallback.armcc_version_code)
            },
            keil_system_includes_override,
        }
    }

    /// Infers `<MDK_ROOT>/ARM` directory purely from configured binary paths without reading `TOOLS.INI`.
    pub fn inferred_mdk_arm_dir(&self) -> Option<PathBuf> {
        if let Some(uv4) = self
            .uv4_executable
            .as_ref()
            .filter(|p| !p.as_os_str().is_empty())
            && let Some(mdk_root) = uv4.parent().and_then(Path::parent)
        {
            let arm_dir = mdk_root.join("ARM");
            if arm_dir.is_dir() {
                return Some(strip_windows_verbatim_prefix(&arm_dir));
            }
        }
        for comp in [&self.armclang_executable, &self.armcc_executable] {
            if let Some(exe) = comp.as_ref().filter(|p| !p.as_os_str().is_empty())
                && let Some(arm_dir) = exe.parent().and_then(Path::parent).and_then(Path::parent)
                && arm_dir
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.eq_ignore_ascii_case("ARM"))
                && arm_dir.is_dir()
            {
                return Some(strip_windows_verbatim_prefix(arm_dir));
            }
        }
        None
    }

    /// Resolves `armclang.exe`, checking explicit `armclang_executable` first, then `<MDK_ROOT>/ARM`
    /// using optional `.uvprojx` `<pCCUsed>` subfolder hint (e.g. `6240000::V6.24::.\ARMCLANG`).
    pub fn effective_armclang(&self, pcc_used_hint: Option<&str>) -> Option<PathBuf> {
        if let Some(clang) = self
            .armclang_executable
            .as_ref()
            .filter(|p| !p.as_os_str().is_empty())
        {
            return Some(clang.clone());
        }
        let arm_dir = self.inferred_mdk_arm_dir()?;
        #[cfg(windows)]
        let exe_name = "armclang.exe";
        #[cfg(not(windows))]
        let exe_name = "armclang";

        if let Some(sub) = extract_pcc_used_subdir(pcc_used_hint) {
            let hinted = arm_dir.join(sub).join("bin").join(exe_name);
            if hinted.is_file() {
                return Some(strip_windows_verbatim_prefix(&hinted));
            }
        }
        let default_ac6 = arm_dir.join("ARMCLANG").join("bin").join(exe_name);
        default_ac6
            .is_file()
            .then(|| strip_windows_verbatim_prefix(&default_ac6))
    }

    /// Resolves `armcc.exe`, checking explicit `armcc_executable` first, then `<MDK_ROOT>/ARM`
    /// using optional `.uvprojx` `<pCCUsed>` subfolder hint (e.g. `5060960::...::.\ARM_Compiler_5.06u7`).
    pub fn effective_armcc(&self, pcc_used_hint: Option<&str>) -> Option<PathBuf> {
        if let Some(cc) = self
            .armcc_executable
            .as_ref()
            .filter(|p| !p.as_os_str().is_empty())
        {
            return Some(cc.clone());
        }
        let arm_dir = self.inferred_mdk_arm_dir()?;
        #[cfg(windows)]
        let exe_name = "armcc.exe";
        #[cfg(not(windows))]
        let exe_name = "armcc";

        if let Some(sub) = extract_pcc_used_subdir(pcc_used_hint) {
            let hinted = arm_dir.join(sub).join("Bin").join(exe_name);
            if hinted.is_file() {
                return Some(strip_windows_verbatim_prefix(&hinted));
            }
        }
        let classic = arm_dir.join("ARMCC").join("Bin").join(exe_name);
        if classic.is_file() {
            return Some(strip_windows_verbatim_prefix(&classic));
        }
        let mut subdirs: Vec<PathBuf> = std::fs::read_dir(&arm_dir)
            .ok()?
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.is_dir()
                    && p.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
                        let lower = n.to_ascii_lowercase();
                        lower.starts_with("arm_compiler_5") || lower.starts_with("armcc")
                    })
            })
            .collect();
        subdirs.sort();
        while let Some(dir) = subdirs.pop() {
            let cand = dir.join("Bin").join(exe_name);
            if cand.is_file() {
                return Some(strip_windows_verbatim_prefix(&cand));
            }
        }
        None
    }

    /// Resolves `armlink.exe`, checking explicit `armlink_executable` first, then sibling of compiler binary.
    pub fn effective_armlink(&self, prefer_ac6: bool) -> Option<PathBuf> {
        self.effective_armlink_with_hint(prefer_ac6, None)
    }

    /// Resolves `armlink.exe` with an optional `.uvprojx` `<pCCUsed>` subfolder hint.
    pub fn effective_armlink_with_hint(
        &self,
        prefer_ac6: bool,
        pcc_used_hint: Option<&str>,
    ) -> Option<PathBuf> {
        if let Some(link) = self
            .armlink_executable
            .as_ref()
            .filter(|p| !p.as_os_str().is_empty())
        {
            return Some(link.clone());
        }
        let compiler = if prefer_ac6 {
            self.effective_armclang(pcc_used_hint)
        } else {
            self.effective_armcc(pcc_used_hint)
        }?;
        let bin_dir = compiler.parent()?;
        #[cfg(windows)]
        let cand = bin_dir.join("armlink.exe");
        #[cfg(not(windows))]
        let cand = bin_dir.join("armlink");
        cand.is_file().then_some(cand)
    }

    /// Resolves `armasm.exe`, checking explicit `armasm_executable` first, then sibling of compiler binary.
    pub fn effective_armasm(&self, prefer_ac6: bool) -> Option<PathBuf> {
        self.effective_armasm_with_hint(prefer_ac6, None)
    }

    /// Resolves `armasm.exe` with an optional `.uvprojx` `<pCCUsed>` subfolder hint.
    pub fn effective_armasm_with_hint(
        &self,
        prefer_ac6: bool,
        pcc_used_hint: Option<&str>,
    ) -> Option<PathBuf> {
        if let Some(asm) = self
            .armasm_executable
            .as_ref()
            .filter(|p| !p.as_os_str().is_empty())
        {
            return Some(asm.clone());
        }
        let compiler = if prefer_ac6 {
            self.effective_armclang(pcc_used_hint)
        } else {
            self.effective_armcc(pcc_used_hint)
        }?;
        let bin_dir = compiler.parent()?;
        #[cfg(windows)]
        let cand = bin_dir.join("armasm.exe");
        #[cfg(not(windows))]
        let cand = bin_dir.join("armasm");
        cand.is_file().then_some(cand)
    }

    /// Infers `<AC6_ROOT>/include` (and `include/libcxx` if present) from explicit or MDK-inferred `armclang`.
    pub fn ac6_system_include_dirs(&self) -> Vec<PathBuf> {
        self.ac6_system_include_dirs_with_hint(None)
    }

    /// Infers `<AC6_ROOT>/include` using optional `<pCCUsed>` hint.
    pub fn ac6_system_include_dirs_with_hint(&self, pcc_used_hint: Option<&str>) -> Vec<PathBuf> {
        let explicit_dirs: Vec<PathBuf> = self
            .keil_system_includes_override
            .iter()
            .filter(|p| p.is_dir())
            .map(|p| strip_windows_verbatim_prefix(p))
            .collect();
        if !explicit_dirs.is_empty() {
            return explicit_dirs;
        }
        let Some(clang) = self.effective_armclang(pcc_used_hint) else {
            return Vec::new();
        };
        let Some(root) = clang.parent().and_then(Path::parent) else {
            return Vec::new();
        };
        let mut dirs = Vec::new();
        let inc = root.join("include");
        if inc.is_dir() {
            dirs.push(strip_windows_verbatim_prefix(&inc));
        }
        let libcxx = inc.join("libcxx");
        if libcxx.is_dir() {
            dirs.push(strip_windows_verbatim_prefix(&libcxx));
        }
        dirs
    }

    /// Infers `<AC5_ROOT>/include` from explicit or MDK-inferred `armcc`.
    pub fn ac5_system_include_dirs(&self) -> Vec<PathBuf> {
        self.ac5_system_include_dirs_with_hint(None)
    }

    /// Infers `<AC5_ROOT>/include` using optional `<pCCUsed>` hint.
    pub fn ac5_system_include_dirs_with_hint(&self, pcc_used_hint: Option<&str>) -> Vec<PathBuf> {
        let explicit_dirs: Vec<PathBuf> = self
            .keil_system_includes_override
            .iter()
            .filter(|p| p.is_dir())
            .map(|p| strip_windows_verbatim_prefix(p))
            .collect();
        if !explicit_dirs.is_empty() {
            return explicit_dirs;
        }
        let Some(cc) = self.effective_armcc(pcc_used_hint) else {
            return Vec::new();
        };
        let Some(root) = cc.parent().and_then(Path::parent) else {
            return Vec::new();
        };
        let inc = root.join("include");
        if inc.is_dir() {
            vec![strip_windows_verbatim_prefix(&inc)]
        } else {
            Vec::new()
        }
    }
}

fn extract_pcc_used_subdir(pcc_used_hint: Option<&str>) -> Option<&str> {
    let raw = pcc_used_hint?.trim();
    let (_, tail) = raw.rsplit_once("::")?;
    let clean = tail
        .trim()
        .trim_start_matches(".\\")
        .trim_start_matches("./")
        .trim_matches(['\\', '/']);
    if clean.is_empty()
        || clean.contains("..")
        || clean.contains(':')
        || clean.contains(['\\', '/'])
    {
        return None;
    }
    Some(clean)
}

/// Computes the initial build parallelism budget (`min(logical_cpus, 4)`, at least 1).
pub fn default_parallel_jobs(available_parallelism: usize) -> usize {
    available_parallelism.clamp(1, 4)
}

/// User-triggered CMake configure/build action kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BuildActionKind {
    ConfigureOnly,
    Build,
    ConfigureAndBuild,
    RebuildCleanFirst,
}

impl BuildActionKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::ConfigureOnly => crate::tr!("core.build.action_configure_only"),
            Self::Build => crate::tr!("core.build.action_build"),
            Self::ConfigureAndBuild => crate::tr!("core.build.action_configure_and_build"),
            Self::RebuildCleanFirst => crate::tr!("core.build.action_rebuild_clean_first"),
        }
    }

    pub fn forces_configure(self) -> bool {
        matches!(self, Self::ConfigureOnly | Self::ConfigureAndBuild)
    }

    pub fn runs_build_step(self) -> bool {
        !matches!(self, Self::ConfigureOnly)
    }

    pub fn clean_first(self) -> bool {
        matches!(self, Self::RebuildCleanFirst)
    }
}

/// Strategy for handling unsaved workspace documents when a build is triggered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnsavedFilesPolicy {
    /// Automatically atomically save modified documents inside the active workspace before building.
    #[default]
    SaveWorkspaceModified,
    /// Do not save modified documents before building (build disk contents as-is).
    SkipSave,
}

impl UnsavedFilesPolicy {
    pub fn label(self) -> &'static str {
        match self {
            Self::SaveWorkspaceModified => crate::tr!("core.build.unsaved_save_workspace_modified"),
            Self::SkipSave => crate::tr!("core.build.unsaved_skip_save"),
        }
    }
}

/// Ordered pipeline stage for configure/build tasks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BuildStage {
    #[default]
    Idle,
    SavingUnsaved,
    Preflight,
    Configure,
    FileApi,
    Build,
    VerifyOutput,
    Completed,
}

impl BuildStage {
    pub fn label(self) -> &'static str {
        match self {
            Self::Idle => crate::tr!("core.build.stage_idle"),
            Self::SavingUnsaved => crate::tr!("core.build.stage_saving_unsaved"),
            Self::Preflight => crate::tr!("core.build.stage_preflight"),
            Self::Configure => crate::tr!("core.build.stage_configure"),
            Self::FileApi => crate::tr!("core.build.stage_file_api"),
            Self::Build => crate::tr!("core.build.stage_build"),
            Self::VerifyOutput => crate::tr!("core.build.stage_verify_output"),
            Self::Completed => crate::tr!("core.build.stage_completed"),
        }
    }

    pub fn short_tag(self) -> &'static str {
        match self {
            Self::Idle => "sys",
            Self::SavingUnsaved => "save",
            Self::Preflight => "pre",
            Self::Configure => "cfg",
            Self::FileApi => "api",
            Self::Build => "build",
            Self::VerifyOutput => "elf",
            Self::Completed => "done",
        }
    }
}

/// Structured failure classification separating configure, compile, link, lock, and cancel failures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BuildFailureKind {
    UnsavedSaveFailed,
    BuildDirBusy,
    BuildDirIncompatible,
    ConfigureFailed,
    CompileFailed,
    LinkFailed,
    ArtifactVerificationFailed,
    ArtifactSnapshotFailed,
    Cancelled,
    TimedOut,
    SpawnFailed,
}

impl BuildFailureKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::UnsavedSaveFailed => crate::tr!("core.build.failure_unsaved_save_failed"),
            Self::BuildDirBusy => crate::tr!("core.build.failure_build_dir_busy"),
            Self::BuildDirIncompatible => crate::tr!("core.build.failure_build_dir_incompatible"),
            Self::ConfigureFailed => crate::tr!("core.build.failure_configure_failed"),
            Self::CompileFailed => crate::tr!("core.build.failure_compile_failed"),
            Self::LinkFailed => crate::tr!("core.build.failure_link_failed"),
            Self::ArtifactVerificationFailed => {
                crate::tr!("core.build.failure_artifact_verification_failed")
            }
            Self::ArtifactSnapshotFailed => {
                crate::tr!("core.build.failure_artifact_snapshot_failed")
            }
            Self::Cancelled => crate::tr!("core.build.failure_cancelled"),
            Self::TimedOut => crate::tr!("core.build.failure_timed_out"),
            Self::SpawnFailed => crate::tr!("core.build.failure_spawn_failed"),
        }
    }
}

/// Overall lifecycle status of a configure/build run.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum BuildStatus {
    #[default]
    Idle,
    Running {
        stage: BuildStage,
    },
    Succeeded,
    /// Build succeeded with compiler/linker warnings (e.g. Keil `UV4.exe` exit code `1`).
    /// Produces a valid `.axf`/`.elf` snapshot eligible for flash and debug (§3.2.1).
    SucceededWithWarnings,
    Failed {
        kind: BuildFailureKind,
        headline: String,
    },
    Cancelled {
        stage: BuildStage,
    },
    TimedOut {
        stage: BuildStage,
    },
}

impl BuildStatus {
    pub fn is_running(&self) -> bool {
        matches!(self, Self::Running { .. })
    }

    pub fn is_success(&self) -> bool {
        matches!(self, Self::Succeeded | Self::SucceededWithWarnings)
    }

    pub fn short_label(&self) -> String {
        match self {
            Self::Idle => crate::tr!("core.build.stage_idle").to_string(),
            Self::Running { stage } => {
                crate::tr!("core.build.status_running", stage = stage.label())
            }
            Self::Succeeded => crate::tr!("core.build.status_succeeded").to_string(),
            Self::SucceededWithWarnings => {
                crate::tr!("core.build.status_succeeded_with_warnings").to_string()
            }
            Self::Failed { kind, .. } => kind.label().to_string(),
            Self::Cancelled { stage } => {
                crate::tr!("core.build.status_cancelled", stage = stage.label())
            }
            Self::TimedOut { stage } => {
                crate::tr!("core.build.status_timed_out", stage = stage.label())
            }
        }
    }
}

/// Assessment of whether `cmake --preset` configure is required before running `cmake --build`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConfigureDecision {
    /// Existing build directory is compatible and up-to-date; incremental build can skip configure.
    UpToDate,
    /// Build directory needs (re-)configure in-place.
    NeedsConfigure { reason: String },
    /// Existing `CMakeCache.txt` was generated with an incompatible source dir, generator, or toolchain.
    /// Pinara must NEVER auto-delete the old directory; it stops and reports the exact incompatibility.
    IncompatibleBuildDir { reason: String },
}

/// Basic header metadata parsed directly from the first 20+ bytes of an ELF binary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ElfHeaderInfo {
    pub is_64bit: bool,
    pub little_endian: bool,
    pub machine: u16,
    pub machine_name: String,
}

/// Verification summary for a build target's primary ELF output (pre-B-03 artifact verification).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ElfFormatSummary {
    pub path: PathBuf,
    pub byte_len: u64,
    pub is_64bit: bool,
    pub little_endian: bool,
    pub machine: u16,
    pub machine_name: String,
    /// `Some(false)` indicates an incremental no-op build where the ELF timestamp did not change.
    pub mtime_changed: Option<bool>,
}

/// Parses the standard ELF identification and `e_machine` fields without external crates.
pub fn parse_elf_header_bytes(bytes: &[u8]) -> Option<ElfHeaderInfo> {
    if bytes.len() < 20 || &bytes[0..4] != b"\x7fELF" {
        return None;
    }
    let is_64bit = match bytes[4] {
        1 => false,
        2 => true,
        _ => return None,
    };
    let little_endian = match bytes[5] {
        1 => true,
        2 => false,
        _ => return None,
    };
    let machine = if little_endian {
        u16::from_le_bytes([bytes[18], bytes[19]])
    } else {
        u16::from_be_bytes([bytes[18], bytes[19]])
    };
    Some(ElfHeaderInfo {
        is_64bit,
        little_endian,
        machine,
        machine_name: elf_machine_name(machine).to_string(),
    })
}

pub fn elf_machine_name(machine: u16) -> &'static str {
    match machine {
        3 => "x86",
        40 => "ARM",
        62 => "x86-64",
        94 => "Xtensa",
        183 => "AArch64",
        243 => "RISC-V",
        _ => "Unknown",
    }
}

/// Classifies a non-successful process execution into a structured failure kind and 1-line headline.
///
/// Strictly treats any non-zero exit code as failure even if stdout prints "success".
pub fn classify_build_failure(
    stage: BuildStage,
    status: &ProcessExitStatus,
    stdout: &str,
    stderr: &str,
) -> (BuildFailureKind, String) {
    match status {
        ProcessExitStatus::Cancelled => (
            BuildFailureKind::Cancelled,
            crate::tr!("core.build.classify_cancelled", stage = stage.label()),
        ),
        ProcessExitStatus::TimedOut => (
            BuildFailureKind::TimedOut,
            crate::tr!("core.build.classify_timed_out", stage = stage.label()),
        ),
        ProcessExitStatus::SpawnFailed(err) => (
            BuildFailureKind::SpawnFailed,
            crate::tr!(
                "core.build.classify_spawn_failed",
                stage = stage.label(),
                err = err
            ),
        ),
        ProcessExitStatus::Terminated => (
            if stage == BuildStage::Configure {
                BuildFailureKind::ConfigureFailed
            } else {
                BuildFailureKind::CompileFailed
            },
            crate::tr!("core.build.classify_terminated", stage = stage.label()),
        ),
        ProcessExitStatus::Exited(code) => {
            if stage == BuildStage::Configure {
                let snippet = first_matching_line(
                    stderr,
                    stdout,
                    &["CMake Error", "FATAL_ERROR", "error:", "Error"],
                )
                .or_else(|| first_non_empty_line(stderr, stdout))
                .unwrap_or_default();
                let headline = if snippet.is_empty() {
                    crate::tr!("core.build.classify_configure_failed_code", code = code)
                } else {
                    crate::tr!(
                        "core.build.classify_configure_failed_detail",
                        code = code,
                        snippet = snippet
                    )
                };
                return (BuildFailureKind::ConfigureFailed, headline);
            }

            // Detect linker / memory overflow errors first (retain exact region/section text).
            if let Some(link_line) = first_matching_line(
                stderr,
                stdout,
                &[
                    "overflowed by",
                    "will not fit in region",
                    "undefined reference to",
                    "multiple definition of",
                    "cannot find -l",
                    "collect2.exe:",
                    "collect2:",
                    "ld.exe:",
                    "ld:",
                    "error: l6",
                    "fatal error: l6",
                    "LNK2019",
                    "LNK1120",
                ],
            ) {
                return (
                    BuildFailureKind::LinkFailed,
                    crate::tr!(
                        "core.build.classify_link_failed_detail",
                        code = code,
                        line = link_line
                    ),
                );
            }

            let compile_line = first_matching_line(
                stderr,
                stdout,
                &[
                    "fatal error:",
                    ": error:",
                    "error:  #",
                    "error: #",
                    "error: a1",
                    "error:",
                    "ninja: error:",
                    "*** ",
                    "FAILED:",
                ],
            )
            .or_else(|| first_non_empty_line(stderr, stdout))
            .unwrap_or_default();

            let headline = if compile_line.is_empty() {
                crate::tr!("core.build.classify_compile_failed_code", code = code)
            } else {
                crate::tr!(
                    "core.build.classify_compile_failed_detail",
                    code = code,
                    line = compile_line
                )
            };
            (BuildFailureKind::CompileFailed, headline)
        }
    }
}

fn first_matching_line(primary: &str, secondary: &str, needles: &[&str]) -> Option<String> {
    for source in [primary, secondary] {
        for raw in source.lines() {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            let lower = trimmed.to_ascii_lowercase();
            if needles
                .iter()
                .any(|n| lower.contains(&n.to_ascii_lowercase()))
            {
                return Some(truncate_headline(trimmed, 220));
            }
        }
    }
    None
}

fn first_non_empty_line(primary: &str, secondary: &str) -> Option<String> {
    for source in [primary, secondary] {
        for raw in source.lines() {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                return Some(truncate_headline(trimmed, 220));
            }
        }
    }
    None
}

fn truncate_headline(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let collected: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{collected}...")
    } else {
        collected
    }
}

/// Complete record of a single configure/build execution (basis for B-03 `BuildArtifact`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildRunSummary {
    pub task_id: TaskId,
    pub workspace_id: WorkspaceId,
    pub workspace_epoch: WorkspaceEpoch,
    pub action: BuildActionKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_identity: Option<BuildTargetIdentity>,
    pub preset_name: String,
    pub target_name: Option<String>,
    pub build_dir: PathBuf,
    pub parallel_jobs: usize,
    pub configured_this_run: bool,
    pub status: BuildStatus,
    pub started_at_ms: u64,
    pub finished_at_ms: u64,
    pub duration_ms: u64,
    pub command_line_display: String,
    pub exit_code: Option<i32>,
    pub verified_elf: Option<ElfFormatSummary>,
    /// Snapshot record; `Some` only for successful runs whose ELF was snapshotted (B-03).
    pub artifact: Option<crate::artifact::BuildArtifact>,
    pub source_modified_during_build: bool,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
    pub job_cleanup_error: Option<String>,
}

/// Stream source for a structured build log line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BuildLogStream {
    Stdout,
    Stderr,
    System,
}

impl From<OutputStream> for BuildLogStream {
    fn from(stream: OutputStream) -> Self {
        match stream {
            OutputStream::Stdout => Self::Stdout,
            OutputStream::Stderr => Self::Stderr,
        }
    }
}

/// Single bounded build log line displayed in the Build Output panel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildLogEntry {
    pub seq: u64,
    pub stage: BuildStage,
    pub stream: BuildLogStream,
    pub text: String,
    pub timestamp_ms: u64,
}

/// Shared classification for build filtering and row highlighting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuildLogSeverity {
    Normal,
    Success,
    Warning,
    Error,
}

impl BuildLogSeverity {
    pub fn is_alert(self) -> bool {
        matches!(self, Self::Warning | Self::Error)
    }
}

pub const BUILD_LOG_ERROR_TERMS: &[&str] = &[
    "error",
    "fatal",
    "failed",
    "undefined reference",
    "multiple definition",
    "overflowed",
    "[incompatible]",
    "[conflict]",
    "错误",
    "失败",
    "[不兼容]",
    "[互斥]",
];
pub const BUILD_LOG_WARNING_TERMS: &[&str] = &["warning", "警告", "告警"];

/// Matches message terms in ASCII-lowercased text, excluding filenames, flags and zero counts.
pub fn build_log_term_ranges<'a>(
    lower: &'a str,
    term: &'a str,
) -> impl Iterator<Item = std::ops::Range<usize>> + 'a {
    lower.match_indices(term).filter_map(move |(start, _)| {
        let mut end = start + term.len();
        if matches!(term, "error" | "warning") {
            if lower[end..].starts_with("(s)") {
                end += 3;
            } else if lower[end..].starts_with('s') {
                end += 1;
            }
        }
        let prefix = &lower[..start];
        let suffix = &lower[end..];
        let token_byte =
            |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'/' | b'\\');
        if prefix.bytes().next_back().is_some_and(|byte| {
            matches!(byte, b'.' | b'/' | b'\\') || (term.is_ascii() && token_byte(byte))
        }) || suffix.bytes().next().is_some_and(|byte| {
            matches!(byte, b'/' | b'\\') || (term.is_ascii() && token_byte(byte))
        }) || suffix
            .strip_prefix('.')
            .and_then(|rest| rest.bytes().next())
            .is_some_and(token_byte)
        {
            return None;
        }
        if matches!(term, "error" | "warning" | "错误" | "警告" | "告警")
            && prefix
                .split_whitespace()
                .next_back()
                .is_some_and(|count| count.bytes().all(|byte| byte == b'0'))
        {
            return None;
        }
        Some(start..end)
    })
}

pub fn classify_build_line_severity(body: &str, is_stderr: bool) -> BuildLogSeverity {
    let lower = body.to_ascii_lowercase();
    if BUILD_LOG_ERROR_TERMS
        .iter()
        .any(|term| build_log_term_ranges(&lower, term).next().is_some())
    {
        return BuildLogSeverity::Error;
    }
    if BUILD_LOG_WARNING_TERMS
        .iter()
        .any(|term| build_log_term_ranges(&lower, term).next().is_some())
    {
        return BuildLogSeverity::Warning;
    }
    if is_stderr {
        // Stderr also carries filenames, compiler flags and zero-count summaries.
        let has_non_alert_term = BUILD_LOG_ERROR_TERMS
            .iter()
            .chain(BUILD_LOG_WARNING_TERMS)
            .any(|term| lower.contains(*term));
        return if has_non_alert_term
            || lower.contains("note:")
            || body.contains("附注：")
            || body.contains("附注:")
        {
            BuildLogSeverity::Normal
        } else {
            BuildLogSeverity::Error
        };
    }
    if body.contains("Configuring done")
        || body.contains("Generating done")
        || body.contains("Build files have been written")
        || body.contains("Linking C executable")
        || body.contains("Linking CXX executable")
        || body.contains("成功")
        || lower.contains("succeeded")
    {
        return BuildLogSeverity::Success;
    }
    BuildLogSeverity::Normal
}

/// Capacity limits for `BoundedLogBuffer`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogBufferLimits {
    pub max_lines: usize,
    pub max_bytes: usize,
    pub max_chars_per_line: usize,
}

impl Default for LogBufferLimits {
    fn default() -> Self {
        Self {
            max_lines: DEFAULT_BUILD_LOG_MAX_LINES,
            max_bytes: DEFAULT_BUILD_LOG_MAX_BYTES,
            max_chars_per_line: DEFAULT_BUILD_LOG_MAX_CHARS_PER_LINE,
        }
    }
}

#[derive(Debug, Clone, Default)]
struct PendingLogLine {
    text: String,
    chars: usize,
}

/// Bounded ring buffer for streaming configure/build logs with explicit eviction and gap accounting.
///
/// Enforces both `max_lines` and `max_bytes`, splits ultra-long lines on valid UTF-8 boundaries,
/// reassembles partial chunks across pipe reads, and records every dropped line/chunk so the UI
/// never presents a truncated log as complete.
#[derive(Debug, Clone)]
pub struct BoundedLogBuffer {
    limits: LogBufferLimits,
    entries: VecDeque<BuildLogEntry>,
    severities: VecDeque<BuildLogSeverity>,
    alert_sequences: VecDeque<u64>,
    total_bytes: usize,
    next_seq: u64,
    dropped_lines: u64,
    dropped_bytes: u64,
    channel_dropped_chunks: u64,
    build_dropped_chunks: u64,
    pending_stdout: PendingLogLine,
    pending_stderr: PendingLogLine,
}

impl Default for BoundedLogBuffer {
    fn default() -> Self {
        Self::new(LogBufferLimits::default())
    }
}

impl BoundedLogBuffer {
    pub fn new(limits: LogBufferLimits) -> Self {
        let safe_limits = LogBufferLimits {
            max_lines: limits.max_lines.max(1),
            max_bytes: limits.max_bytes.max(64),
            max_chars_per_line: limits.max_chars_per_line.max(16),
        };
        Self {
            limits: safe_limits,
            entries: VecDeque::new(),
            severities: VecDeque::new(),
            alert_sequences: VecDeque::new(),
            total_bytes: 0,
            next_seq: 1,
            dropped_lines: 0,
            dropped_bytes: 0,
            channel_dropped_chunks: 0,
            build_dropped_chunks: 0,
            pending_stdout: PendingLogLine::default(),
            pending_stderr: PendingLogLine::default(),
        }
    }

    pub fn limits(&self) -> LogBufferLimits {
        self.limits
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    pub fn dropped_lines(&self) -> u64 {
        self.dropped_lines
    }

    pub fn dropped_bytes(&self) -> u64 {
        self.dropped_bytes
    }

    pub fn channel_dropped_chunks(&self) -> u64 {
        self.channel_dropped_chunks
    }

    pub fn has_gaps(&self) -> bool {
        self.dropped_lines > 0 || self.dropped_bytes > 0 || self.channel_dropped_chunks > 0
    }

    pub fn entries(&self) -> &VecDeque<BuildLogEntry> {
        &self.entries
    }

    pub fn classified_entries(
        &self,
    ) -> impl DoubleEndedIterator<Item = (&BuildLogEntry, BuildLogSeverity)> {
        self.entries.iter().zip(self.severities.iter().copied())
    }

    /// Alert lookup is proportional to matching rows, even when most history is ordinary output.
    pub fn alert_entries(&self) -> impl DoubleEndedIterator<Item = &BuildLogEntry> {
        self.classified_alert_entries().map(|(entry, _)| entry)
    }

    pub fn classified_alert_entries(
        &self,
    ) -> impl DoubleEndedIterator<Item = (&BuildLogEntry, BuildLogSeverity)> {
        let first_seq = self
            .entries
            .front()
            .map_or(self.next_seq, |entry| entry.seq);
        self.alert_sequences.iter().map(move |seq| {
            let index = (seq - first_seq) as usize;
            (&self.entries[index], self.severities[index])
        })
    }

    /// The output pane keeps earlier runs until the user clears it.
    pub fn begin_build(&mut self) {
        self.build_dropped_chunks = 0;
    }

    /// Batches and the final event can arrive out of order on separate channels.
    pub fn reconcile_channel_dropped(&mut self, total: u64) {
        if total > self.build_dropped_chunks {
            self.record_channel_dropped(total - self.build_dropped_chunks);
            self.build_dropped_chunks = total;
        }
    }

    pub fn record_channel_dropped(&mut self, dropped_chunks: u64) {
        self.channel_dropped_chunks = self.channel_dropped_chunks.saturating_add(dropped_chunks);
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.severities.clear();
        self.alert_sequences.clear();
        self.total_bytes = 0;
        self.dropped_lines = 0;
        self.dropped_bytes = 0;
        self.channel_dropped_chunks = 0;
        self.build_dropped_chunks = 0;
        self.pending_stdout = PendingLogLine::default();
        self.pending_stderr = PendingLogLine::default();
    }

    /// Pushes a complete Pinara system line (e.g. command header, phase transition, summary).
    pub fn push_system(&mut self, stage: BuildStage, text: impl Into<String>, timestamp_ms: u64) {
        let raw = text.into();
        for line in raw.replace("\r\n", "\n").split('\n') {
            self.push_segmented_line(stage, BuildLogStream::System, line, timestamp_ms);
        }
    }

    /// Appends a raw streamed text chunk from stdout/stderr, reassembling partial lines across chunks.
    pub fn push_chunk(
        &mut self,
        stage: BuildStage,
        stream: BuildLogStream,
        chunk: &str,
        timestamp_ms: u64,
    ) {
        if chunk.is_empty() {
            return;
        }
        if stream == BuildLogStream::System {
            self.push_system(stage, chunk, timestamp_ms);
            return;
        }

        let mut pending = match stream {
            BuildLogStream::Stdout => std::mem::take(&mut self.pending_stdout),
            BuildLogStream::Stderr => std::mem::take(&mut self.pending_stderr),
            BuildLogStream::System => unreachable!(),
        };
        // Only scan the new chunk. The pending prefix has already been counted.
        let mut start = 0;
        let mut just_segmented = false;
        let mut chars = chunk.char_indices().peekable();
        while let Some((idx, ch)) = chars.next() {
            let terminator = matches!(ch, '\r' | '\n');
            if !terminator {
                pending.chars += 1;
                just_segmented = false;
                if pending.chars < self.limits.max_chars_per_line {
                    continue;
                }
            }

            // A newline immediately following a full segment in this chunk isn't a blank line.
            if !just_segmented {
                let end = if terminator { idx } else { idx + ch.len_utf8() };
                pending.text.push_str(&chunk[start..end]);
                self.push_single_entry(
                    stage,
                    stream,
                    std::mem::take(&mut pending.text),
                    timestamp_ms,
                );
            }
            start = idx + ch.len_utf8();
            if ch == '\r' && chars.next_if(|(_, c)| *c == '\n').is_some() {
                start += 1;
            }
            pending.chars = 0;
            just_segmented = !terminator;
        }
        pending.text.push_str(&chunk[start..]);
        match stream {
            BuildLogStream::Stdout => self.pending_stdout = pending,
            BuildLogStream::Stderr => self.pending_stderr = pending,
            BuildLogStream::System => unreachable!(),
        }
    }

    /// Flushes any unterminated partial stdout/stderr lines at the end of a stage or build run.
    pub fn flush_pending(&mut self, stage: BuildStage, timestamp_ms: u64) {
        if !self.pending_stdout.text.is_empty() {
            let pending = std::mem::take(&mut self.pending_stdout);
            self.push_single_entry(stage, BuildLogStream::Stdout, pending.text, timestamp_ms);
        }
        if !self.pending_stderr.text.is_empty() {
            let pending = std::mem::take(&mut self.pending_stderr);
            self.push_single_entry(stage, BuildLogStream::Stderr, pending.text, timestamp_ms);
        }
    }

    /// Joins all buffered lines (used by diagnostics / tests).
    pub fn joined_text(&self) -> String {
        self.entries
            .iter()
            .map(|e| e.text.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn push_segmented_line(
        &mut self,
        stage: BuildStage,
        stream: BuildLogStream,
        line: &str,
        timestamp_ms: u64,
    ) {
        let max_chars = self.limits.max_chars_per_line;
        if line.chars().count() <= max_chars {
            self.push_single_entry(stage, stream, line.to_string(), timestamp_ms);
            return;
        }

        let mut rest = line;
        while !rest.is_empty() {
            let split = nth_char_byte_idx(rest, max_chars);
            let piece = &rest[..split];
            self.push_single_entry(stage, stream, piece.to_string(), timestamp_ms);
            rest = &rest[split..];
        }
    }

    fn push_single_entry(
        &mut self,
        stage: BuildStage,
        stream: BuildLogStream,
        mut text: String,
        timestamp_ms: u64,
    ) {
        // Ensure a single line never exceeds `max_bytes` alone.
        if text.len() > self.limits.max_bytes {
            let mut end = self.limits.max_bytes;
            while end > 0 && !text.is_char_boundary(end) {
                end -= 1;
            }
            self.dropped_bytes = self.dropped_bytes.saturating_add((text.len() - end) as u64);
            text.truncate(end);
        }

        let entry_bytes = text.len();
        while !self.entries.is_empty()
            && (self.entries.len() >= self.limits.max_lines
                || self.total_bytes.saturating_add(entry_bytes) > self.limits.max_bytes)
        {
            if let Some(evicted) = self.entries.pop_front() {
                self.severities.pop_front();
                if self.alert_sequences.front() == Some(&evicted.seq) {
                    self.alert_sequences.pop_front();
                }
                let evicted_len = evicted.text.len();
                self.total_bytes = self.total_bytes.saturating_sub(evicted_len);
                self.dropped_lines = self.dropped_lines.saturating_add(1);
                self.dropped_bytes = self.dropped_bytes.saturating_add(evicted_len as u64);
            }
        }

        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        let severity = classify_build_line_severity(&text, stream == BuildLogStream::Stderr);
        self.severities.push_back(severity);
        if severity.is_alert() {
            self.alert_sequences.push_back(seq);
        }
        self.total_bytes = self.total_bytes.saturating_add(entry_bytes);
        self.entries.push_back(BuildLogEntry {
            seq,
            stage,
            stream,
            text,
            timestamp_ms,
        });
    }
}

fn nth_char_byte_idx(s: &str, max_chars: usize) -> usize {
    match s.char_indices().nth(max_chars) {
        Some((idx, _)) => idx,
        None => s.len(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cumulative_channel_loss_reconciliation_is_idempotent() {
        let mut buffer = BoundedLogBuffer::default();
        for count in [1, 2, 2, 0, 1] {
            buffer.reconcile_channel_dropped(count);
        }
        assert_eq!(buffer.channel_dropped_chunks(), 2);
        buffer.begin_build();
        buffer.reconcile_channel_dropped(1);
        buffer.reconcile_channel_dropped(1);
        assert_eq!(buffer.channel_dropped_chunks(), 3);
        buffer.clear();
        buffer.reconcile_channel_dropped(1);
        assert_eq!(buffer.channel_dropped_chunks(), 1);
    }

    #[test]
    fn build_severity_ignores_zero_summaries_paths_and_flags_but_keeps_diagnostics() {
        for text in [
            "0 Error(s), 0 Warning(s).",
            ".\\Objects\\Demo.axf - 0 Error(s), 0 Warning(s).",
            "0 errors",
            "0 errors, 0 warnings generated.",
            "compiling error.c...",
            "arm-none-eabi-gcc -Werror -Wfatal-errors -c src/error.c",
            "C:\\project\\include\\warning.h",
            "src/warning.h:12: note: included here",
            "fatal_error_count = 0",
        ] {
            for stderr in [false, true] {
                assert_eq!(
                    classify_build_line_severity(text, stderr),
                    BuildLogSeverity::Normal,
                    "{text}"
                );
            }
        }
        for (text, expected) in [
            ("0 Error(s), 2 Warning(s).", BuildLogSeverity::Warning),
            ("2 Error(s), 0 Warning(s).", BuildLogSeverity::Error),
            ("10 errors", BuildLogSeverity::Error),
            ("fatal", BuildLogSeverity::Error),
            ("Build failed.", BuildLogSeverity::Error),
            ("compiler error", BuildLogSeverity::Error),
            ("bare warning", BuildLogSeverity::Warning),
            (
                "\"src/error.c\", line 12: Error: #20: identifier is undefined",
                BuildLogSeverity::Error,
            ),
            (
                "\"src/warning.h\", line 3: Warning: #223-D: function declared implicitly",
                BuildLogSeverity::Warning,
            ),
            (
                "src/error.c:12:3: error: expected ';'",
                BuildLogSeverity::Error,
            ),
            (
                "src/warning.h:3:1: warning: unused variable [-Wunused-variable]",
                BuildLogSeverity::Warning,
            ),
            (
                "Error: L6218E: Undefined symbol main",
                BuildLogSeverity::Error,
            ),
            (
                "Warning: L6314W: No section matches pattern",
                BuildLogSeverity::Warning,
            ),
            ("main.c:3: 错误：缺少分号", BuildLogSeverity::Error),
            ("main.c:3: 警告：未使用变量", BuildLogSeverity::Warning),
            ("构建失败", BuildLogSeverity::Error),
            ("警告C4013：函数未定义", BuildLogSeverity::Warning),
        ] {
            for stderr in [false, true] {
                assert_eq!(
                    classify_build_line_severity(text, stderr),
                    expected,
                    "{text}"
                );
            }
        }
    }

    #[test]
    fn bounded_log_alert_index_matches_classification_across_eviction_and_clear() {
        let mut buffer = BoundedLogBuffer::new(LogBufferLimits {
            max_lines: 4,
            max_bytes: 256,
            max_chars_per_line: 128,
        });
        for (stream, text, expected) in [
            (
                BuildLogStream::Stdout,
                "compiler error",
                BuildLogSeverity::Error,
            ),
            (BuildLogStream::Stdout, "fatal", BuildLogSeverity::Error),
            (BuildLogStream::Stdout, "FAILED", BuildLogSeverity::Error),
            (
                BuildLogStream::Stdout,
                "警告：未使用变量",
                BuildLogSeverity::Warning,
            ),
            (
                BuildLogStream::Stdout,
                "linker: multiple definition of main",
                BuildLogSeverity::Error,
            ),
            (
                BuildLogStream::Stdout,
                "WARNING without colon",
                BuildLogSeverity::Warning,
            ),
            (
                BuildLogStream::Stderr,
                "main.c:1: note: declared here",
                BuildLogSeverity::Normal,
            ),
            (
                BuildLogStream::Stderr,
                "main.c:1: 附注：先前声明",
                BuildLogSeverity::Normal,
            ),
            (
                BuildLogStream::Stderr,
                "unrecognized diagnostic",
                BuildLogSeverity::Error,
            ),
            (
                BuildLogStream::Stdout,
                "ordinary output",
                BuildLogSeverity::Normal,
            ),
        ] {
            assert_eq!(
                classify_build_line_severity(text, stream == BuildLogStream::Stderr),
                expected
            );
            buffer.push_chunk(BuildStage::Build, stream, &format!("{text}\n"), 1);
            let expected: Vec<_> = buffer
                .entries()
                .iter()
                .filter(|entry| {
                    classify_build_line_severity(
                        &entry.text,
                        entry.stream == BuildLogStream::Stderr,
                    )
                    .is_alert()
                })
                .map(|entry| entry.seq)
                .collect();
            for (entry, severity) in buffer.classified_entries() {
                assert_eq!(
                    severity,
                    classify_build_line_severity(
                        &entry.text,
                        entry.stream == BuildLogStream::Stderr
                    )
                );
            }
            assert_eq!(buffer.classified_entries().count(), buffer.len());
            assert!(
                buffer
                    .classified_alert_entries()
                    .all(|(_, severity)| severity.is_alert())
            );
            assert_eq!(
                buffer
                    .alert_entries()
                    .map(|entry| entry.seq)
                    .collect::<Vec<_>>(),
                expected
            );
            assert_eq!(
                buffer
                    .alert_entries()
                    .rev()
                    .map(|entry| entry.seq)
                    .collect::<Vec<_>>(),
                expected.into_iter().rev().collect::<Vec<_>>()
            );
        }
        assert!(buffer.has_gaps());
        buffer.record_channel_dropped(3);
        buffer.clear();
        assert_eq!(buffer.alert_entries().count(), 0);
        assert_eq!(buffer.classified_entries().count(), 0);
        assert!(!buffer.has_gaps());
        buffer.push_system(BuildStage::Build, "warning after clear", 2);
        assert_eq!(
            buffer.alert_entries().next().unwrap().text,
            "warning after clear"
        );
    }

    #[test]
    fn bounded_log_alert_index_preserves_byte_eviction_and_truncation_gaps() {
        let mut buffer = BoundedLogBuffer::new(LogBufferLimits {
            max_lines: 100,
            max_bytes: 64,
            max_chars_per_line: 128,
        });
        buffer.push_system(BuildStage::Build, "error before eviction", 1);
        buffer.push_system(BuildStage::Build, "a".repeat(64), 2);
        assert_eq!(buffer.alert_entries().count(), 0);
        assert_eq!(buffer.dropped_lines(), 1);
        buffer.clear();
        buffer.push_system(BuildStage::Build, format!("警告{}", "中".repeat(30)), 3);
        assert_eq!(buffer.total_bytes(), 63);
        assert_eq!(
            buffer.classified_entries().next().unwrap().1,
            BuildLogSeverity::Warning
        );
        assert_eq!(buffer.dropped_bytes(), 33);
        assert_eq!(buffer.dropped_lines(), 0);
        assert!(buffer.has_gaps());
        assert_eq!(buffer.alert_entries().count(), 1);
    }

    #[test]
    fn bounded_log_buffer_enforces_line_and_byte_limits_with_gap_tracking() {
        let mut buf = BoundedLogBuffer::new(LogBufferLimits {
            max_lines: 4,
            max_bytes: 120,
            max_chars_per_line: 32,
        });

        for i in 1..=6 {
            buf.push_system(BuildStage::Build, format!("line-{i}"), i as u64);
        }
        assert_eq!(buf.len(), 4);
        assert_eq!(buf.dropped_lines(), 2);
        assert!(buf.has_gaps());
        assert_eq!(buf.entries().front().unwrap().text, "line-3");
        assert_eq!(buf.entries().back().unwrap().text, "line-6");

        // Enforce byte cap even when line count is below max_lines.
        let mut byte_buf = BoundedLogBuffer::new(LogBufferLimits {
            max_lines: 100,
            max_bytes: 80,
            max_chars_per_line: 64,
        });
        for _ in 0..5 {
            byte_buf.push_system(BuildStage::Build, "012345678901234567890123456789", 1);
        }
        assert!(byte_buf.total_bytes() <= 80);
        assert!(byte_buf.dropped_lines() >= 3);
        assert!(byte_buf.dropped_bytes() >= 90);
    }

    #[test]
    fn bounded_log_buffer_reassembles_partial_chunks_and_segments_long_utf8_lines() {
        let mut buf = BoundedLogBuffer::new(LogBufferLimits {
            max_lines: 20,
            max_bytes: 4096,
            max_chars_per_line: 16,
        });

        buf.push_chunk(BuildStage::Build, BuildLogStream::Stdout, "[1/2] 编译 ", 10);
        assert_eq!(buf.len(), 0);
        buf.push_chunk(
            BuildStage::Build,
            BuildLogStream::Stdout,
            "main.c\r\n完成",
            11,
        );
        assert_eq!(buf.len(), 1);
        assert_eq!(buf.entries()[0].text, "[1/2] 编译 main.c");

        buf.flush_pending(BuildStage::Build, 12);
        assert_eq!(buf.len(), 2);
        assert_eq!(buf.entries()[1].text, "完成");

        // Ultra-long Chinese line without newline gets split cleanly on char boundaries.
        let long_cn = "中文日志".repeat(10); // 40 chars -> 16 + 16 + 8
        buf.push_chunk(BuildStage::Build, BuildLogStream::Stderr, &long_cn, 13);
        buf.flush_pending(BuildStage::Build, 14);
        assert_eq!(buf.len(), 5);
        assert_eq!(buf.entries()[2].text.chars().count(), 16);
        assert_eq!(buf.entries()[3].text.chars().count(), 16);
        assert_eq!(buf.entries()[4].text.chars().count(), 8);
    }

    #[test]
    fn bounded_log_buffer_preserves_chunk_boundaries_and_independent_tails() {
        let mut buf = BoundedLogBuffer::new(LogBufferLimits {
            max_chars_per_line: 16,
            ..LogBufferLimits::default()
        });
        let part = "aé中😀".repeat(2);
        let full = part.repeat(2);
        buf.push_chunk(BuildStage::Configure, BuildLogStream::Stdout, &part, 1);
        buf.push_chunk(BuildStage::Configure, BuildLogStream::Stderr, "错误", 2);
        assert!(buf.is_empty());
        buf.push_chunk(BuildStage::Build, BuildLogStream::Stdout, &part, 3);
        assert_eq!(buf.len(), 1);
        // Same-chunk CRLF ends a full segment once. Across chunks CR and LF each end a line.
        buf.push_chunk(
            BuildStage::Build,
            BuildLogStream::Stdout,
            &format!("\n{full}\r\n\r"),
            4,
        );
        buf.push_chunk(BuildStage::Build, BuildLogStream::Stdout, "\n尾", 5);
        buf.flush_pending(BuildStage::Build, 6);
        let entries: Vec<_> = buf
            .entries()
            .iter()
            .map(|e| (e.text.as_str(), e.stream, e.timestamp_ms))
            .collect();
        use BuildLogStream::{Stderr, Stdout};
        assert_eq!(
            entries,
            [
                (full.as_str(), Stdout, 3),
                ("", Stdout, 4),
                (full.as_str(), Stdout, 4),
                ("", Stdout, 4),
                ("", Stdout, 5),
                ("尾", Stdout, 6),
                ("错误", Stderr, 6)
            ]
        );
        assert!(buf.entries().iter().all(|e| e.stage == BuildStage::Build));
    }

    #[test]
    fn bounded_log_buffer_large_chunks_keep_exact_eviction_counts() {
        let mut buf = BoundedLogBuffer::new(LogBufferLimits {
            max_lines: 8,
            max_chars_per_line: 16,
            ..LogBufferLimits::default()
        });
        let line = "aé中😀".repeat(4);
        let chunk = format!("{}{}尾", "中😀\r\n".repeat(7000), line.repeat(1600));
        buf.push_chunk(BuildStage::Build, BuildLogStream::Stdout, &chunk, 1);
        assert_eq!(buf.len(), 8);
        assert!(buf.entries().iter().all(|e| e.text == line));
        assert_eq!(buf.dropped_lines(), 8592);
        assert_eq!(
            buf.dropped_bytes(),
            (7000 * "中😀".len() + 1592 * line.len()) as u64
        );
        buf.flush_pending(BuildStage::Build, 2);
        assert_eq!(buf.entries().back().unwrap().text, "尾");
        assert_eq!(buf.dropped_lines(), 8593);
    }

    #[test]
    fn parses_arm_elf_header_and_rejects_non_elf() {
        let mut arm_le = [0u8; 24];
        arm_le[0..4].copy_from_slice(b"\x7fELF");
        arm_le[4] = 1; // ELFCLASS32
        arm_le[5] = 1; // ELFDATA2LSB
        arm_le[18..20].copy_from_slice(&40u16.to_le_bytes()); // EM_ARM

        let info = parse_elf_header_bytes(&arm_le).expect("valid ARM ELF");
        assert!(!info.is_64bit);
        assert!(info.little_endian);
        assert_eq!(info.machine, 40);
        assert_eq!(info.machine_name, "ARM");

        assert!(parse_elf_header_bytes(b"NOT_AN_ELF_FILE_12345678").is_none());
        assert!(parse_elf_header_bytes(b"\x7fELF\x01").is_none());
    }

    #[test]
    fn classifies_configure_compile_link_and_overflow_failures_distinctly() {
        let (cfg_kind, cfg_msg) = classify_build_failure(
            BuildStage::Configure,
            &ProcessExitStatus::Exited(1),
            "",
            "CMake Error at CMakeLists.txt:3 (message):\n  broken preset\n",
        );
        assert_eq!(cfg_kind, BuildFailureKind::ConfigureFailed);
        assert!(cfg_msg.contains("CMake Error"));

        let (cmp_kind, cmp_msg) = classify_build_failure(
            BuildStage::Build,
            &ProcessExitStatus::Exited(1),
            "Build SUCCESS (fake text)\n",
            "main.c:12:5: error: expected ';' before '}' token\n",
        );
        assert_eq!(cmp_kind, BuildFailureKind::CompileFailed);
        assert!(cmp_msg.contains("expected ';'"));

        let (lnk_kind, lnk_msg) = classify_build_failure(
            BuildStage::Build,
            &ProcessExitStatus::Exited(1),
            "",
            "arm-none-eabi/bin/ld.exe: pinara_minimal.elf section `.text' will not fit in region `FLASH'\n",
        );
        assert_eq!(lnk_kind, BuildFailureKind::LinkFailed);
        assert!(lnk_msg.contains("FLASH"));
        assert!(lnk_msg.contains(".text"));

        let (cancel_kind, _) =
            classify_build_failure(BuildStage::Build, &ProcessExitStatus::Cancelled, "", "");
        assert_eq!(cancel_kind, BuildFailureKind::Cancelled);
    }

    #[test]
    fn default_parallel_jobs_clamps_between_one_and_four() {
        assert_eq!(default_parallel_jobs(0), 1);
        assert_eq!(default_parallel_jobs(1), 1);
        assert_eq!(default_parallel_jobs(2), 2);
        assert_eq!(default_parallel_jobs(4), 4);
        assert_eq!(default_parallel_jobs(32), 4);
    }
}
