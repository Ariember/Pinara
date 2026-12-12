use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::workspace::{
    DEFAULT_IGNORED_DIRS, FilePathKey, relative_path_components, strip_windows_verbatim_prefix,
};

/// Default quiet-window debounce (milliseconds) for coalescing STM32CubeMX code-generation bursts.
pub const DEFAULT_CUBEMX_DEBOUNCE_MS: u64 = 800;

/// Role of a changed workspace file within an STM32CubeMX project layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CubeMxFileRole {
    /// `<Project>.ioc` hardware pinout / clock / peripheral specification.
    IocSpec,
    /// Build descriptor regenerated or updated by CubeMX (`cmake/stm32cubemx/**`,
    /// `CMakeLists.txt`, `CMakePresets.json`, `Makefile`, `*.uvprojx`, linker scripts).
    BuildDescriptor,
    /// Generated firmware headers/sources/startup files under `Core/`, `Drivers/`, `Middlewares/`, etc.
    GeneratedSource,
}

/// Returns `true` when `path` has a `.ioc` file extension (case-insensitive).
pub fn is_ioc_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("ioc"))
}

/// Resolves deduplicated absolute CubeMX project root directories from workspace-relative `.ioc` paths.
///
/// For example, `"Demo.ioc"` resolves to `workspace_root`, while `"Board/Demo.ioc"` resolves to
/// `workspace_root.join("Board")`.
pub fn ioc_project_roots_from_relative_iocs(
    workspace_root: &Path,
    relative_iocs: &[PathBuf],
) -> Vec<PathBuf> {
    let clean_ws = strip_windows_verbatim_prefix(workspace_root);
    let mut seen = HashSet::new();
    let mut roots = Vec::new();
    for rel in relative_iocs {
        if !is_ioc_path(rel) {
            continue;
        }
        let parent = rel.parent().unwrap_or_else(|| Path::new(""));
        let candidate = if parent.as_os_str().is_empty() {
            clean_ws.clone()
        } else {
            clean_ws.join(parent)
        };
        let clean_candidate = strip_windows_verbatim_prefix(&candidate);
        if seen.insert(FilePathKey::from_path(&clean_candidate)) {
            roots.push(clean_candidate);
        }
    }
    roots
}

/// Classifies a filesystem path inside `workspace_root` against all discovered `.ioc` project roots
/// (root-level or 1st-level subdirectory CubeMX projects).
///
/// - `.ioc` files (at workspace root or 1st-level subdirectory) and `cmake/stm32cubemx/**` are always
///   recognized even before the `.ioc` scan has completed.
/// - `Core/`, `Drivers/`, `CMakeLists.txt`, `Makefile`, `*.uvprojx`, `startup_*.s`, etc. are classified
///   relative to each discovered `.ioc` project root in `ioc_project_roots`.
/// - Build output directories, `.git`, `.pinara`, and atomic `.pinara-tmp-*` files are strictly excluded.
pub fn classify_cubemx_path_for_project_roots(
    workspace_root: &Path,
    changed_path: &Path,
    ioc_project_roots: &[PathBuf],
) -> Option<CubeMxFileRole> {
    let segs = relative_path_components(workspace_root, changed_path)?;
    if segs.is_empty() {
        return None;
    }

    let file_name = segs.last()?.as_str();
    if file_name.contains(".pinara-tmp-") {
        return None;
    }

    for dir_seg in &segs[..segs.len().saturating_sub(1)] {
        if is_excluded_cubemx_dir_segment(dir_seg) {
            return None;
        }
    }

    let ext_lower = Path::new(file_name)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);

    if ext_lower.as_deref() == Some("ioc") && segs.len() <= 2 {
        return Some(CubeMxFileRole::IocSpec);
    }

    if (segs.len() >= 3
        && segs[0].eq_ignore_ascii_case("cmake")
        && segs[1].eq_ignore_ascii_case("stm32cubemx"))
        || (segs.len() >= 4
            && segs[1].eq_ignore_ascii_case("cmake")
            && segs[2].eq_ignore_ascii_case("stm32cubemx"))
    {
        return Some(CubeMxFileRole::BuildDescriptor);
    }

    for project_root in ioc_project_roots {
        if let Some(role) = classify_within_cubemx_project_root(
            project_root,
            changed_path,
            file_name,
            ext_lower.as_deref(),
        ) {
            return Some(role);
        }
    }

    None
}

fn classify_within_cubemx_project_root(
    project_root: &Path,
    changed_path: &Path,
    file_name: &str,
    ext_lower: Option<&str>,
) -> Option<CubeMxFileRole> {
    let segs = relative_path_components(project_root, changed_path)?;
    if segs.is_empty() {
        return None;
    }

    for dir_seg in &segs[..segs.len().saturating_sub(1)] {
        if is_excluded_cubemx_dir_segment(dir_seg) {
            return None;
        }
    }

    if segs.len() == 1
        && (file_name.eq_ignore_ascii_case("CMakeLists.txt")
            || file_name.eq_ignore_ascii_case("CMakePresets.json")
            || file_name.eq_ignore_ascii_case("Makefile")
            || file_name.eq_ignore_ascii_case("GNUmakefile"))
    {
        return Some(CubeMxFileRole::BuildDescriptor);
    }

    if matches!(ext_lower, Some("uvprojx" | "ld" | "sct" | "icf")) {
        return Some(CubeMxFileRole::BuildDescriptor);
    }

    if segs.len() == 1
        && file_name.to_ascii_lowercase().starts_with("startup_")
        && matches!(ext_lower, Some("s" | "asm"))
    {
        return Some(CubeMxFileRole::GeneratedSource);
    }

    if segs.len() >= 2
        && is_cubemx_generated_top_dir(&segs[0])
        && is_cubemx_code_or_build_file(file_name, ext_lower)
    {
        if file_name.eq_ignore_ascii_case("CMakeLists.txt")
            || file_name.eq_ignore_ascii_case("Makefile")
            || file_name.eq_ignore_ascii_case("GNUmakefile")
        {
            return Some(CubeMxFileRole::BuildDescriptor);
        }
        return Some(CubeMxFileRole::GeneratedSource);
    }

    None
}

/// Classifies a filesystem path inside `workspace_root` when the `.ioc` sits at `workspace_root`.
pub fn classify_cubemx_workspace_path(
    workspace_root: &Path,
    changed_path: &Path,
    workspace_has_ioc: bool,
) -> Option<CubeMxFileRole> {
    if workspace_has_ioc {
        classify_cubemx_path_for_project_roots(
            workspace_root,
            changed_path,
            std::slice::from_ref(&workspace_root.to_path_buf()),
        )
    } else {
        classify_cubemx_path_for_project_roots(workspace_root, changed_path, &[])
    }
}

fn is_excluded_cubemx_dir_segment(segment: &str) -> bool {
    if segment.eq_ignore_ascii_case(".pinara")
        || segment.eq_ignore_ascii_case("Objects")
        || segment.eq_ignore_ascii_case("Listings")
    {
        return true;
    }
    let lower = segment.to_ascii_lowercase();
    if lower == "build"
        || lower.starts_with("build-")
        || lower.starts_with("build_")
        || lower.starts_with("cmake-build-")
    {
        return true;
    }
    DEFAULT_IGNORED_DIRS
        .iter()
        .any(|ignored| segment.eq_ignore_ascii_case(ignored))
}

fn is_cubemx_generated_top_dir(segment: &str) -> bool {
    const GENERATED_TOP_DIRS: &[&str] = &[
        "Core",
        "Drivers",
        "Inc",
        "Src",
        "Startup",
        "System",
        "Middlewares",
        "USB_DEVICE",
        "USB_HOST",
        "USBX",
        "FATFS",
        "FileX",
        "LWIP",
        "NetXDuo",
        "FREERTOS",
        "ThreadX",
        "AZURE_RTOS",
        "TouchGFX",
        "MDK-ARM",
        "EWARM",
        "STM32CubeIDE",
    ];
    GENERATED_TOP_DIRS
        .iter()
        .any(|d| segment.eq_ignore_ascii_case(d))
}

fn is_cubemx_code_or_build_file(file_name: &str, ext_lower: Option<&str>) -> bool {
    file_name.eq_ignore_ascii_case("CMakeLists.txt")
        || file_name.eq_ignore_ascii_case("Makefile")
        || file_name.eq_ignore_ascii_case("GNUmakefile")
        || matches!(
            ext_lower,
            Some(
                "c" | "cc"
                    | "cpp"
                    | "cxx"
                    | "h"
                    | "hh"
                    | "hpp"
                    | "hxx"
                    | "s"
                    | "asm"
                    | "inc"
                    | "cmake"
                    | "ld"
                    | "sct"
                    | "icf"
                    | "uvprojx"
            )
        )
}

/// Coalesced summary of an STM32CubeMX code-generation burst settled over the debounce window.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CubeMxRegenerationBatch {
    pub ioc_files: Vec<PathBuf>,
    pub build_descriptors: Vec<PathBuf>,
    pub generated_sources: Vec<PathBuf>,
    pub first_observed_ms: u64,
    pub settled_at_ms: u64,
}

impl CubeMxRegenerationBatch {
    pub fn record_path(&mut self, path: PathBuf, role: CubeMxFileRole, observed_ms: u64) {
        if self.first_observed_ms == 0 || (observed_ms > 0 && observed_ms < self.first_observed_ms)
        {
            self.first_observed_ms = observed_ms;
        }
        if observed_ms > self.settled_at_ms {
            self.settled_at_ms = observed_ms;
        }
        let target_vec = match role {
            CubeMxFileRole::IocSpec => &mut self.ioc_files,
            CubeMxFileRole::BuildDescriptor => &mut self.build_descriptors,
            CubeMxFileRole::GeneratedSource => &mut self.generated_sources,
        };
        let key = FilePathKey::from_path(&path);
        if !target_vec
            .iter()
            .any(|existing| FilePathKey::from_path(existing) == key)
        {
            target_vec.push(path);
        }
    }

    pub fn merge_from(&mut self, newer: CubeMxRegenerationBatch) {
        for p in newer.ioc_files {
            self.record_path(p, CubeMxFileRole::IocSpec, newer.first_observed_ms);
        }
        for p in newer.build_descriptors {
            self.record_path(p, CubeMxFileRole::BuildDescriptor, newer.first_observed_ms);
        }
        for p in newer.generated_sources {
            self.record_path(p, CubeMxFileRole::GeneratedSource, newer.first_observed_ms);
        }
        if newer.settled_at_ms > self.settled_at_ms {
            self.settled_at_ms = newer.settled_at_ms;
        }
    }

    pub fn is_empty(&self) -> bool {
        self.ioc_files.is_empty()
            && self.build_descriptors.is_empty()
            && self.generated_sources.is_empty()
    }

    pub fn total_changed_count(&self) -> usize {
        let mut unique = HashSet::new();
        for p in self.all_paths() {
            unique.insert(FilePathKey::from_path(p));
        }
        unique.len()
    }

    pub fn all_paths(&self) -> impl Iterator<Item = &PathBuf> {
        self.ioc_files
            .iter()
            .chain(&self.build_descriptors)
            .chain(&self.generated_sources)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_ioc_and_cubemx_generated_trees_while_filtering_build_and_non_cubemx() {
        let root = Path::new(r"E:\projects\f103_demo");

        // .ioc and cmake/stm32cubemx are recognized even before workspace_has_ioc flips true
        assert_eq!(
            classify_cubemx_workspace_path(root, &root.join("F103_Demo.ioc"), false),
            Some(CubeMxFileRole::IocSpec)
        );
        assert_eq!(
            classify_cubemx_workspace_path(
                root,
                &root.join(r"cmake\stm32cubemx\CMakeLists.txt"),
                false,
            ),
            Some(CubeMxFileRole::BuildDescriptor)
        );

        // Plain non-CubeMX workspace ignores Core/Src/main.c
        assert_eq!(
            classify_cubemx_workspace_path(root, &root.join(r"Core\Src\main.c"), false),
            None
        );

        // CubeMX workspace recognizes Core/, Drivers/, Makefile, .uvprojx, and startup assembly
        assert_eq!(
            classify_cubemx_workspace_path(root, &root.join(r"Core\Src\usart.c"), true),
            Some(CubeMxFileRole::GeneratedSource)
        );
        assert_eq!(
            classify_cubemx_workspace_path(
                root,
                &root.join(r"Drivers\STM32F1xx_HAL_Driver\Src\stm32f1xx_hal_uart.c"),
                true,
            ),
            Some(CubeMxFileRole::GeneratedSource)
        );
        assert_eq!(
            classify_cubemx_workspace_path(root, &root.join("Makefile"), true),
            Some(CubeMxFileRole::BuildDescriptor)
        );
        assert_eq!(
            classify_cubemx_workspace_path(root, &root.join(r"MDK-ARM\F103_Demo.uvprojx"), true),
            Some(CubeMxFileRole::BuildDescriptor)
        );
        assert_eq!(
            classify_cubemx_workspace_path(root, &root.join("startup_stm32f103xb.s"), true),
            Some(CubeMxFileRole::GeneratedSource)
        );

        // Build dirs, .pinara, .git, and atomic temp files are always ignored
        for ignored in [
            root.join(r"build\Debug\CMakeLists.txt"),
            root.join(r"build-debug\Core\Src\main.c"),
            root.join(r".pinara\derived\compile_commands.json"),
            root.join(r"MDK-ARM\Objects\demo.c"),
            root.join(r"Core\Src\.main.c.pinara-tmp-1234-1"),
        ] {
            assert_eq!(
                classify_cubemx_workspace_path(root, &ignored, true),
                None,
                "must ignore {}",
                ignored.display()
            );
        }
    }

    #[test]
    fn regeneration_batch_deduplicates_case_insensitively_and_merges_deferred_bursts() {
        let mut first = CubeMxRegenerationBatch::default();
        first.record_path(
            PathBuf::from(r"E:\Demo\Demo.ioc"),
            CubeMxFileRole::IocSpec,
            100,
        );
        first.record_path(
            PathBuf::from(r"e:\demo\demo.IOC"),
            CubeMxFileRole::IocSpec,
            120,
        );
        first.record_path(
            PathBuf::from(r"E:\Demo\Core\Src\main.c"),
            CubeMxFileRole::GeneratedSource,
            150,
        );
        assert_eq!(first.total_changed_count(), 2);
        assert_eq!(first.first_observed_ms, 100);
        assert_eq!(first.settled_at_ms, 150);

        let mut second = CubeMxRegenerationBatch::default();
        second.record_path(
            PathBuf::from(r"E:\Demo\cmake\stm32cubemx\CMakeLists.txt"),
            CubeMxFileRole::BuildDescriptor,
            400,
        );
        second.settled_at_ms = 900;
        first.merge_from(second);

        assert_eq!(first.total_changed_count(), 3);
        assert_eq!(first.first_observed_ms, 100);
        assert_eq!(first.settled_at_ms, 900);
    }

    #[test]
    fn classifies_first_level_subdirectory_ioc_project_roots_without_false_positives() {
        let ws = Path::new(r"E:\projects\multi_repo");
        let roots = ioc_project_roots_from_relative_iocs(ws, &[PathBuf::from(r"Board\Demo.ioc")]);
        assert_eq!(roots, vec![PathBuf::from(r"E:\projects\multi_repo\Board")]);

        assert_eq!(
            classify_cubemx_path_for_project_roots(ws, &ws.join(r"Board\Core\Src\usart.c"), &roots,),
            Some(CubeMxFileRole::GeneratedSource)
        );
        assert_eq!(
            classify_cubemx_path_for_project_roots(ws, &ws.join(r"Board\Makefile"), &roots),
            Some(CubeMxFileRole::BuildDescriptor)
        );
        assert_eq!(
            classify_cubemx_path_for_project_roots(
                ws,
                &ws.join(r"Board\MDK-ARM\Demo.uvprojx"),
                &roots,
            ),
            Some(CubeMxFileRole::BuildDescriptor)
        );
        assert_eq!(
            classify_cubemx_path_for_project_roots(
                ws,
                &ws.join(r"Board\cmake\stm32cubemx\CMakeLists.txt"),
                &roots,
            ),
            Some(CubeMxFileRole::BuildDescriptor)
        );
        assert_eq!(
            classify_cubemx_path_for_project_roots(
                ws,
                &ws.join(r"Board\startup_stm32f103xb.s"),
                &roots,
            ),
            Some(CubeMxFileRole::GeneratedSource)
        );
        // Unrelated sibling directory without an `.ioc` must NOT be classified as CubeMX generated
        assert_eq!(
            classify_cubemx_path_for_project_roots(
                ws,
                &ws.join(r"HostTool\Core\Src\tool.c"),
                &roots,
            ),
            None
        );
        assert_eq!(
            classify_cubemx_path_for_project_roots(
                ws,
                &ws.join(r"Board\build\Core\Src\usart.c"),
                &roots,
            ),
            None
        );
    }
}
