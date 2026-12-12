use std::path::{Path, PathBuf};

use gpui_kit::{Context, PathPromptOptions, Window};
use pinara_core::{
    BuildActionKind, BuildArtifact, BuildProviderKind, BuildTargetIdentity, CompilerFamily,
    DiscoveredProjectEntry, FilePathKey, HostToolKind, KeilBuildBackendMode, KeilCompilerKind,
    PinaraError, ProviderToolchainPaths, TaskId, ToolKind, UvprojxTarget, WorkspaceEpoch,
    WorkspaceId, strip_windows_verbatim_prefix, tr,
};
use pinara_engine::{
    cmake::{
        BuildEvent, BuildLogBatch, CmakeBuildRequest, DEFAULT_LOG_BATCH_INTERVAL,
        run_cmake_build_pipeline,
    },
    keil::{DEFAULT_KEIL_BUILD_TIMEOUT, KeilBuildRequest, run_keil_build_pipeline},
    lsp::{
        derived_target_dir, generate_keil_derived_clangd_db_versioned,
        generate_makefile_derived_clangd_db_versioned, next_derived_db_generation,
    },
    makefile::{DEFAULT_MAKEFILE_BUILD_TIMEOUT, MakefileBuildRequest, run_makefile_build_pipeline},
    persistence::LocalProjectConfigStore,
    process::CancelToken,
};
use tokio::sync::mpsc;

use super::PinaraWorkbench;

/// Machine-local toolchain path slot persisted exclusively in `<workspace>/.pinara/local.toml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalToolchainField {
    Uv4Executable,
    ArmclangExecutable,
    ArmccExecutable,
    ArmlinkExecutable,
    CmsisPackRoot,
    GnuMakeExecutable,
    ArmGccExecutable,
    NinjaExecutable,
}

impl LocalToolchainField {
    pub const fn is_directory(self) -> bool {
        matches!(self, Self::CmsisPackRoot)
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Uv4Executable => "UV4.exe",
            Self::ArmclangExecutable => "armclang",
            Self::ArmccExecutable => "armcc",
            Self::ArmlinkExecutable => "armlink",
            Self::CmsisPackRoot => "CMSIS-Pack",
            Self::GnuMakeExecutable => "GNU Make",
            Self::ArmGccExecutable => "arm-none-eabi-gcc",
            Self::NinjaExecutable => "ninja",
        }
    }
}

/// Classifies a project description file (`*.uvprojx`, `Makefile`/`GNUmakefile`, `CMakeLists.txt`)
/// and infers `(workspace_root, DiscoveredProjectEntry)`.
pub fn classify_direct_project_file(
    file_path: &Path,
    existing_workspace_root: Option<&Path>,
) -> Option<(PathBuf, DiscoveredProjectEntry)> {
    let clean_file = strip_windows_verbatim_prefix(file_path);
    let file_name = clean_file.file_name()?.to_string_lossy();
    let ext_lower = clean_file
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase());

    let provider = if ext_lower.as_deref() == Some("uvprojx") {
        BuildProviderKind::KeilUvprojx
    } else if file_name.eq_ignore_ascii_case("Makefile")
        || file_name.eq_ignore_ascii_case("GNUmakefile")
    {
        BuildProviderKind::Makefile
    } else if file_name.eq_ignore_ascii_case("CMakeLists.txt") {
        BuildProviderKind::Cmake
    } else {
        return None;
    };

    let parent_dir = clean_file.parent()?.to_path_buf();

    // If the file already resides inside the currently open workspace root, keep that workspace root.
    if let Some(existing_root) = existing_workspace_root {
        let clean_existing = strip_windows_verbatim_prefix(existing_root);
        if let Ok(rel) = clean_file.strip_prefix(&clean_existing)
            && !rel.as_os_str().is_empty()
        {
            return Some((
                clean_existing,
                DiscoveredProjectEntry::new(provider, rel.to_path_buf()),
            ));
        }
    }

    // For Keil `.uvprojx`, CubeMX and MDK projects conventionally sit in `<root>/MDK-ARM/*.uvprojx`
    // or `<root>/Project/*.uvprojx` while `Core/` & `Drivers/` sit in `<root>/`.
    if provider == BuildProviderKind::KeilUvprojx
        && let Some(dir_name) = parent_dir.file_name().and_then(|n| n.to_str())
        && matches!(
            dir_name.to_ascii_lowercase().as_str(),
            "mdk-arm" | "project" | "projects" | "keil" | "uvision" | "arm"
        )
        && let Some(grandparent) = parent_dir.parent()
        && let Ok(rel) = clean_file.strip_prefix(grandparent)
    {
        return Some((
            grandparent.to_path_buf(),
            DiscoveredProjectEntry::new(provider, rel.to_path_buf()),
        ));
    }

    let rel = clean_file
        .strip_prefix(&parent_dir)
        .unwrap_or_else(|_| Path::new(file_name.as_ref()))
        .to_path_buf();
    Some((parent_dir, DiscoveredProjectEntry::new(provider, rel)))
}

impl PinaraWorkbench {
    /// Authoritative active build provider (`B2-01`).
    /// Returns `None` when no workspace is open or when multiple coexisting build files have not been resolved yet.
    pub fn active_build_provider(&self) -> Option<BuildProviderKind> {
        self.workspace.as_ref()?;
        self.cmake_project.active_provider_kind()
    }

    /// Authoritative active project entry (`CMakeLists.txt`, `Makefile`, or `*.uvprojx`), if resolved.
    pub fn active_project_entry(&self) -> Option<&DiscoveredProjectEntry> {
        if self.cmake_project.ambiguous_entries || self.cmake_project.entry_selection_missing {
            return None;
        }
        let active_kind = self.cmake_project.active_provider_kind()?;
        self.cmake_project.active_entry.as_ref().filter(|e| {
            e.provider == active_kind
                || (active_kind == BuildProviderKind::EspIdf
                    && e.provider == BuildProviderKind::Cmake)
        })
    }

    /// Authoritative provider-agnostic `BuildTargetIdentity` consumed across build, artifact capture,
    /// flash, debug, and `clangd` binding (`B2-01`).
    pub fn active_build_target_identity(&self) -> Option<BuildTargetIdentity> {
        self.workspace.as_ref()?;
        if self.cmake_project.ambiguous_entries || self.cmake_project.entry_selection_missing {
            return None;
        }
        if matches!(
            self.active_build_provider(),
            Some(BuildProviderKind::Cmake | BuildProviderKind::EspIdf)
        ) && (!self
            .cmake_project
            .active_configure_preset()
            .is_some_and(|p| p.is_selectable())
            || (self.cmake_project.selected_target.is_some()
                && self.cmake_project.file_api.is_some()
                && self.cmake_project.active_target_model().is_none()))
        {
            return None;
        }
        match self.active_build_provider()? {
            BuildProviderKind::KeilUvprojx => {
                let proj = self.cmake_project.keil_project.as_ref()?;
                if let Some(entry) = self.active_project_entry()
                    && !entry.matches_entry(BuildProviderKind::KeilUvprojx, &proj.project_file)
                {
                    return None;
                }
                let target = self.cmake_project.active_keil_target()?;
                Some(BuildTargetIdentity::for_keil(
                    proj.project_file.clone(),
                    &target.target_name,
                ))
            }
            BuildProviderKind::Makefile => {
                let proj = self.cmake_project.makefile_project.as_ref()?;
                if let Some(entry) = self.active_project_entry()
                    && !entry.matches_entry(BuildProviderKind::Makefile, &proj.project_file)
                {
                    return None;
                }
                let goal = self.cmake_project.active_makefile_goal()?;
                Some(BuildTargetIdentity::for_makefile(
                    proj.project_file.clone(),
                    goal,
                ))
            }
            BuildProviderKind::EspIdf => {
                let preset = self.cmake_project.selected_preset.as_deref()?;
                Some(BuildTargetIdentity::for_esp_idf(
                    preset,
                    self.cmake_project.selected_target.as_deref(),
                ))
            }
            BuildProviderKind::Cmake => {
                let preset = self.cmake_project.selected_preset.as_deref()?;
                Some(BuildTargetIdentity::for_cmake(
                    preset,
                    self.cmake_project.selected_target.as_deref(),
                ))
            }
        }
    }

    /// Returns `true` when the active build target produces a flashable/debuggable executable image
    /// (returns `false` for Keil `<CreateLib>1` static libraries and Makefile non-`.elf` utility goals).
    pub fn active_target_is_executable(&self) -> bool {
        match self.active_build_provider() {
            Some(BuildProviderKind::KeilUvprojx) => self
                .cmake_project
                .active_keil_target()
                .is_some_and(UvprojxTarget::is_executable),
            Some(BuildProviderKind::Makefile) => self
                .cmake_project
                .makefile_project
                .as_ref()
                .zip(self.cmake_project.active_makefile_goal())
                .is_some_and(|(proj, goal)| proj.goal_produces_elf(goal)),
            Some(BuildProviderKind::Cmake | BuildProviderKind::EspIdf) => self
                .cmake_project
                .file_api
                .as_ref()
                .map(|_| self.cmake_project.active_target_model().is_some())
                .unwrap_or(true),
            None => false,
        }
    }

    /// Returns the verified `BuildArtifact` from the latest successful (including warning-only UV4 exit `1`)
    /// build run iff it matches `active_build_target_identity()`.
    /// Never returns stale firmware from a failed/cancelled run or from a different target/provider.
    pub fn active_artifact_for_current_target(&self) -> Option<&BuildArtifact> {
        let identity = self.active_build_target_identity()?;
        if !self.active_target_is_executable() {
            return None;
        }
        self.build_panel
            .last_run
            .as_ref()
            .filter(|run| run.status.is_success())
            .and_then(|run| run.artifact.as_ref())
            .filter(|art| art.matches_target_identity(&identity))
    }

    /// Explicit `T2` toolchain integration boundary:
    /// merges per-workspace `.pinara/local.toml` overrides with `T2-01..04` resolved compiler profiles,
    /// Keil MDK (`UV4.exe`, AC5, AC6), GNU Make, Ninja, and CMSIS-Pack roots from one consistent source.
    pub fn resolved_provider_toolchains(&self) -> ProviderToolchainPaths {
        let target_name = self.active_toolchain_target_name();
        let target_ref = target_name.as_deref();

        // An explicit project binding or local pin takes precedence over the implicit family.
        let selection = |family| {
            let selected = self.resolve_toolchain_for_target(target_ref, family);
            let profile = selected.resolved_profile.filter(|p| p.family == family);
            let preferred = selected
                .requirement
                .preferred_version_prefix
                .filter(|_| selected.requirement.family == family);
            let version = if !selected.satisfies_requirement && preferred.is_some() {
                preferred
            } else {
                profile
                    .as_ref()
                    .map(|p| p.detected_version.clone())
                    .or(preferred)
            };
            (profile, version)
        };
        let (gnu, gnu_version) = selection(CompilerFamily::ArmGnu);
        let (ac6, ac6_version) = selection(CompilerFamily::KeilAc6);
        let (ac5, ac5_version) = selection(CompilerFamily::KeilAc5);

        let is_ac5_active = self
            .cmake_project
            .active_keil_target()
            .is_some_and(|t| t.compiler == KeilCompilerKind::Ac5);
        let active_keil_prof = if is_ac5_active {
            ac5.as_ref()
        } else {
            ac6.as_ref()
        };

        let uv4_executable = self
            .ready_host_tool_path(HostToolKind::KeilUv4)
            .or_else(|| {
                self.tools_settings
                    .report
                    .as_ref()
                    .and_then(|r| r.keil_mdk.as_ref())
                    .and_then(|m| m.uv4_executable.clone())
            });
        let gnu_make_executable = self.ready_host_tool_path(HostToolKind::GnuMake);
        let ninja_executable = self.ready_tool_path(ToolKind::Ninja);

        let discovered_pack_roots: Vec<PathBuf> = self
            .cmsis_pack_index()
            .map(|idx| idx.roots.iter().map(|r| r.path.clone()).collect())
            .unwrap_or_default();
        let cmsis_pack_root = self.cmsis_pack_index().and_then(|idx| {
            idx.roots
                .iter()
                .find(|r| r.pack_count > 0)
                .or_else(|| idx.roots.first())
                .map(|r| r.path.clone())
        });

        let local_compiler_override = target_ref
            .and_then(|t| {
                self.cmake_project
                    .local_config
                    .compiler_path_overrides
                    .get(t)
            })
            .or_else(|| {
                self.cmake_project
                    .local_config
                    .compiler_path_overrides
                    .get("default")
            })
            .cloned();

        let mut t2_fallbacks = ProviderToolchainPaths {
            uv4_executable,
            armclang_executable: ac6.as_ref().map(|p| p.compiler_c.clone()),
            armcc_executable: ac5.as_ref().map(|p| p.compiler_c.clone()),
            armasm_executable: active_keil_prof.map(|p| p.assembler.clone()),
            armlink_executable: active_keil_prof.map(|p| p.linker.clone()),
            fromelf_executable: active_keil_prof.and_then(|p| p.objcopy_or_fromelf.clone()),
            cmsis_pack_root,
            gnu_make_executable,
            arm_gcc_executable: gnu
                .as_ref()
                .map(|p| p.compiler_c.clone())
                .or_else(|| self.ready_tool_path(ToolKind::ArmGcc)),
            ninja_executable,
            selected_gnu_profile_id: gnu.as_ref().map(|p| p.profile_id.clone()),
            selected_gnu_version: gnu_version,
            selected_ac6_profile_id: ac6.as_ref().map(|p| p.profile_id.clone()),
            selected_ac6_version: ac6_version,
            selected_ac5_profile_id: ac5.as_ref().map(|p| p.profile_id.clone()),
            selected_ac5_version: ac5_version,
            discovered_pack_roots,
            keil_system_includes_override: active_keil_prof
                .map(|p| p.system_include_dirs.clone())
                .unwrap_or_default(),
            ..Default::default()
        };

        if let Some(override_c) = local_compiler_override {
            t2_fallbacks.keil_system_includes_override.clear();
            match self.active_build_provider() {
                Some(BuildProviderKind::KeilUvprojx) if is_ac5_active => {
                    t2_fallbacks.armcc_executable = Some(override_c);
                }
                Some(BuildProviderKind::KeilUvprojx) => {
                    t2_fallbacks.armclang_executable = Some(override_c);
                }
                _ => {
                    t2_fallbacks.arm_gcc_executable = Some(override_c);
                }
            }
        }

        self.cmake_project
            .local_config
            .toolchains
            .with_fallbacks(&t2_fallbacks)
    }

    /// Validates whether the active provider has a selected entry, target/preset, and required tool binaries.
    pub fn active_provider_build_preflight(&self) -> Result<(), String> {
        if self.workspace.is_none() {
            return Err(tr!("workbench.build.build_open_project_first").to_string());
        }
        if self.cmake_project.ambiguous_entries {
            return Err(tr!("workbench.build.build_ambiguous_entry_blocked").to_string());
        }
        if self.cmake_project.entry_selection_missing {
            return Err(tr!("panels.cmake.select_entry_placeholder").to_string());
        }
        if self.cmake_project.configuring || self.cmake_project.inspecting {
            return Err(tr!("devices.flash.err_wait_configure_or_build").to_string());
        }
        match self.active_build_provider() {
            Some(BuildProviderKind::KeilUvprojx) => {
                if let Some(err) = &self.cmake_project.keil_parse_error {
                    return Err(err.clone());
                }
                let Some(proj) = &self.cmake_project.keil_project else {
                    return Err(tr!("devices.flash.err_wait_configure_or_build").to_string());
                };
                if let Some(entry) = self.active_project_entry()
                    && !entry.matches_entry(BuildProviderKind::KeilUvprojx, &proj.project_file)
                {
                    return Err(tr!("devices.flash.err_wait_configure_or_build").to_string());
                }
                if self.cmake_project.active_keil_target().is_none() {
                    return Err(tr!(
                        "engine.providers.keil_target_missing_on_disk",
                        path = proj.project_file.display(),
                        target = self
                            .cmake_project
                            .selected_keil_target
                            .as_deref()
                            .unwrap_or_default()
                    ));
                }
                // The background runner checks files and resolves compiler paths under MDK.
                let tc = self.resolved_provider_toolchains();
                if tc.uv4_executable.is_none()
                    && (self.cmake_project.active_keil_backend_mode() == KeilBuildBackendMode::Uv4
                        || tc.ninja_executable.is_none())
                {
                    return Err(tr!("engine.providers.uv4_missing_executable").to_string());
                }
                Ok(())
            }
            Some(BuildProviderKind::Makefile) => {
                if let Some(err) = &self.cmake_project.makefile_parse_error {
                    return Err(err.clone());
                }
                let Some(proj) = &self.cmake_project.makefile_project else {
                    return Err(tr!("workbench.build.build_open_project_first").to_string());
                };
                if let Some(entry) = self.active_project_entry()
                    && !entry.matches_entry(BuildProviderKind::Makefile, &proj.project_file)
                {
                    return Err(tr!("devices.flash.err_wait_configure_or_build").to_string());
                }
                if self.cmake_project.active_makefile_goal().is_none() {
                    return Err(tr!(
                        "engine.providers.make_goal_missing_on_disk",
                        path = proj.project_file.display(),
                        goal = self
                            .cmake_project
                            .selected_makefile_goal
                            .as_deref()
                            .unwrap_or_default()
                    ));
                }
                let tc = self.resolved_provider_toolchains();
                if tc.gnu_make_executable.is_none() {
                    return Err(tr!("engine.providers.make_missing_executable").to_string());
                }
                Ok(())
            }
            Some(BuildProviderKind::Cmake | BuildProviderKind::EspIdf) | None => {
                self.build_frontend().map_err(str::to_string)?;
                if !self
                    .cmake_project
                    .active_configure_preset()
                    .is_some_and(|p| p.is_selectable() && p.binary_dir.is_some())
                {
                    return Err(tr!("workbench.build.build_preset_missing").to_string());
                }
                if let Some(target) = self.cmake_project.selected_target.as_deref()
                    && self.cmake_project.file_api.is_some()
                    && self.cmake_project.active_target_model().is_none()
                {
                    return Err(tr!(
                        "engine.cmake.selected_target_missing",
                        target = target,
                        preset = self
                            .cmake_project
                            .selected_preset
                            .as_deref()
                            .unwrap_or_default(),
                        config = tr!("engine.cmake.single_configuration")
                    ));
                }
                Ok(())
            }
        }
    }

    pub fn can_trigger_active_build(&self) -> bool {
        self.active_provider_build_preflight().is_ok()
    }

    /// Opens a native file dialog to pick `.uvprojx`, `Makefile`, or `CMakeLists.txt` directly.
    pub fn prompt_open_project_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let prompt = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(tr!("workbench.build.prompt_open_project_file").into()),
        });
        let view = cx.entity();
        cx.spawn_in(window, async move |_, window| {
            let path = prompt.await.ok()?.ok()??.into_iter().next()?;
            let _ = window.update(|window, cx| {
                view.update(cx, |this, cx| {
                    this.open_project_file(path, window, cx);
                });
            });
            Some(())
        })
        .detach();
    }

    /// Directly opens a `.uvprojx`, `Makefile`, or `CMakeLists.txt` project file from the workbench,
    /// inferring the workspace root when appropriate and activating that exact project entry (`B2-01`).
    pub fn open_project_file(
        &mut self,
        file_path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let existing_ws = self.workspace.as_ref().map(|w| w.root_path.as_path());
        let Some((target_ws_root, entry)) = classify_direct_project_file(&file_path, existing_ws)
        else {
            let msg = tr!(
                "workbench.build.unsupported_project_file",
                path = file_path.display()
            );
            self.status_notice = msg.clone();
            self.push_log(msg);
            cx.notify();
            return;
        };

        let same_workspace = self.workspace.as_ref().is_some_and(|w| {
            FilePathKey::from_path(&w.root_path) == FilePathKey::from_path(&target_ws_root)
        });

        self.open_cmake_project_panel(window, cx);
        if same_workspace {
            self.select_project_entry(entry, true, window, cx);
        } else {
            self.open_folder(target_ws_root, window, cx);
            // Set right after `open_folder`'s `reset_for_workspace` and restart the read-only scan
            // with `explicit_entry_override` so multi-entry or ESP-IDF file opens resolve accurately.
            self.cmake_project.explicit_entry_override = Some(entry);
            self.refresh_cmake_workspace_readonly(window, cx);
            cx.notify();
        }
    }

    /// Bumps selection epoch, invalidates pending untrusted workflow/build intents, and cancels
    /// any in-flight CubeMX background sync whenever the user switches build entry, preset, or target.
    pub(crate) fn on_project_selection_mutated(&mut self) {
        self.cmake_project.selection_epoch = self.cmake_project.selection_epoch.saturating_add(1);
        self.invalidate_pending_trust_requests();
        self.cancel_in_flight_cubemx_sync();
    }

    /// Explicitly selects a discovered project entry (`CMakeLists.txt`, `Makefile`, or `*.uvprojx`),
    /// activating the new entry atomically with its parsed project/Target when the read-only scan
    /// completes (blocking builds while `inspecting == true`) and optionally persisting the matched
    /// entry + Target into `.pinara/project.toml` (§3.1 #1 & P2-1).
    pub fn select_project_entry(
        &mut self,
        entry: DiscoveredProjectEntry,
        persist_now: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let entry_changed = self.cmake_project.ambiguous_entries
            || !self
                .cmake_project
                .active_entry
                .as_ref()
                .is_some_and(|cur| cur.matches_entry(entry.provider, &entry.project_file));
        if entry_changed {
            if self.is_workflow_running() {
                self.on_workflow_target_switched_mid_run(cx);
            }
            self.on_project_selection_mutated();
        }
        if self.build_panel.running || self.build_panel.pending_build_after_save.is_some() {
            self.cancel_build_with_reason(
                tr!(
                    "workbench.build.entry_selected_notice",
                    label = &entry.display_label
                ),
                cx,
            );
        }
        if let Some(cancel) = self.cmake_project.active_configure_cancel.take() {
            cancel.cancel();
        }
        self.cmake_project.configuring = false;
        self.cmake_project.explicit_entry_override = Some(entry.clone());
        self.cmake_project.persist_project_config_after_inspect |= persist_now;
        let notice = tr!(
            "workbench.build.entry_selected_notice",
            label = &entry.display_label
        );
        self.status_notice = notice.clone();
        self.cmake_project.last_notice = Some(notice);

        self.refresh_cmake_workspace_readonly(window, cx);
    }

    pub fn select_keil_target(
        &mut self,
        target_name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(target) = self
            .cmake_project
            .keil_project
            .as_ref()
            .and_then(|p| p.find_target(&target_name))
            .cloned()
        else {
            return;
        };

        let target_changed = self
            .cmake_project
            .active_keil_target()
            .map(|t| t.target_name.as_str())
            != Some(target.target_name.as_str());
        if target_changed {
            if self.is_workflow_running() {
                self.on_workflow_target_switched_mid_run(cx);
            }
            self.on_project_selection_mutated();
        }
        if self.build_panel.running || self.build_panel.pending_build_after_save.is_some() {
            self.cancel_build_with_reason(
                tr!(
                    "workbench.build.build_cancelled_target_switch",
                    target = &target.target_name
                ),
                cx,
            );
        }

        self.cmake_project.selected_keil_target = Some(target.target_name.clone());
        self.cmake_project.project_config.build.target = Some(target.target_name.clone());
        self.cmake_project.derived_compile_db = None;
        self.cmake_project.recompute_dirty();
        let notice = tr!(
            "workbench.build.keil_target_selected_notice",
            target = &target.target_name,
            compiler = target.compiler.badge_label()
        );
        self.cmake_project.last_notice = Some(notice.clone());
        self.status_notice = notice;
        self.refresh_derived_clangd_database_if_trusted(window, cx);
        cx.notify();
    }

    pub fn set_keil_backend_mode(&mut self, mode: KeilBuildBackendMode, cx: &mut Context<Self>) {
        self.cmake_project.project_config.build.keil_backend = Some(mode);
        self.cmake_project.recompute_dirty();
        let notice = tr!(
            "workbench.build.keil_backend_selected_notice",
            backend = mode.label()
        );
        self.cmake_project.last_notice = Some(notice.clone());
        self.status_notice = notice;
        cx.notify();
    }

    pub fn select_makefile_goal(
        &mut self,
        goal: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self
            .cmake_project
            .makefile_project
            .as_ref()
            .is_some_and(|project| project.goals.contains(&goal))
        {
            return;
        }
        let goal_changed = self.cmake_project.active_makefile_goal() != Some(goal.as_str());
        if goal_changed {
            if self.is_workflow_running() {
                self.on_workflow_target_switched_mid_run(cx);
            }
            self.on_project_selection_mutated();
        }
        if self.build_panel.running || self.build_panel.pending_build_after_save.is_some() {
            self.cancel_build_with_reason(
                tr!(
                    "workbench.build.build_cancelled_target_switch",
                    target = &goal
                ),
                cx,
            );
        }
        self.cmake_project.selected_makefile_goal = Some(goal.clone());
        self.cmake_project.project_config.build.target = Some(goal.clone());
        self.cmake_project.derived_compile_db = None;
        self.cmake_project.recompute_dirty();
        let notice = tr!(
            "workbench.build.makefile_goal_selected_notice",
            goal = &goal
        );
        self.cmake_project.last_notice = Some(notice.clone());
        self.status_notice = notice;
        self.refresh_derived_clangd_database_if_trusted(window, cx);
        cx.notify();
    }

    pub fn prompt_pick_local_toolchain_path(
        &mut self,
        field: LocalToolchainField,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let is_dir = field.is_directory();
        let prompt_title = if is_dir {
            tr!("workbench.build.prompt_pick_pack_dir").to_string()
        } else {
            tr!("workbench.build.prompt_pick_tool_exe", tool = field.label())
        };
        let prompt = cx.prompt_for_paths(PathPromptOptions {
            files: !is_dir,
            directories: is_dir,
            multiple: false,
            prompt: Some(prompt_title.into()),
        });
        let view = cx.entity();
        cx.spawn_in(window, async move |_, window| {
            let path = prompt.await.ok()?.ok()??.into_iter().next()?;
            let _ = window.update(|window, cx| {
                view.update(cx, |this, cx| {
                    this.set_local_toolchain_path(field, Some(path), true, window, cx);
                });
            });
            Some(())
        })
        .detach();
    }

    /// Updates a machine-local toolchain path in `.pinara/local.toml` (never in `.pinara/project.toml`)
    /// and refreshes derived `compile_commands.json` when the workspace is trusted.
    pub fn set_local_toolchain_path(
        &mut self,
        field: LocalToolchainField,
        value: Option<PathBuf>,
        persist_now: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let clean_val = value.map(|p| strip_windows_verbatim_prefix(&p));
        let tc = &mut self.cmake_project.local_config.toolchains;
        match field {
            LocalToolchainField::Uv4Executable => tc.uv4_executable = clean_val,
            LocalToolchainField::ArmclangExecutable => tc.armclang_executable = clean_val,
            LocalToolchainField::ArmccExecutable => tc.armcc_executable = clean_val,
            LocalToolchainField::ArmlinkExecutable => tc.armlink_executable = clean_val,
            LocalToolchainField::CmsisPackRoot => tc.cmsis_pack_root = clean_val,
            LocalToolchainField::GnuMakeExecutable => tc.gnu_make_executable = clean_val,
            LocalToolchainField::ArmGccExecutable => tc.arm_gcc_executable = clean_val,
            LocalToolchainField::NinjaExecutable => tc.ninja_executable = clean_val,
        }
        if matches!(
            field,
            LocalToolchainField::ArmGccExecutable | LocalToolchainField::NinjaExecutable
        ) {
            self.cmake_project.toolchain_verification = None;
        }
        self.cmake_project.recompute_dirty();
        if persist_now {
            self.save_local_project_config(window, cx);
        }
        self.refresh_derived_clangd_database_if_trusted(window, cx);
        cx.notify();
    }

    /// Single authoritative atomic writer for `<workspace>/.pinara/local.toml`.
    /// Preserves all sections (`target_toolchain_profiles`, `[toolchains]`, `probe_serial`, unknown tables)
    /// and queues a follow-up save if another local mutation arrives while an I/O save is in flight.
    pub fn save_local_project_config(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.save_local_project_config_inner(false, window, cx);
    }

    pub(super) fn save_local_project_config_inner(
        &mut self,
        recheck_cmake_preset_on_done: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(root) = self.workspace.as_ref().map(|w| w.root_path.clone()) else {
            return;
        };
        if self.cmake_project.saving_local_config {
            self.cmake_project.pending_resave_local_config = true;
            self.cmake_project.pending_resave_recheck_cmake |= recheck_cmake_preset_on_done;
            return;
        }
        let cfg = self.cmake_project.local_config.clone();
        let ws_epoch = self.workspace_epoch;
        self.cmake_project.saving_local_config = true;
        cx.notify();

        let store = LocalProjectConfigStore::for_workspace(&root);
        let handle = self.runtime.handle();
        let (tx, rx) = tokio::sync::oneshot::channel();
        handle.spawn(async move {
            let res = store.save_toolchain(&cfg).await;
            let _ = tx.send((cfg, res));
        });

        let io_id = self.alloc_io_task_id();
        let task = cx.spawn_in(window, async move |this, window| {
            let Ok((saved_cfg, result)) = rx.await else {
                return;
            };
            let _ = this.update_in(window, |this, window, cx| {
                this.io_tasks.remove(&io_id);
                if this.workspace_epoch != ws_epoch {
                    return;
                }
                this.cmake_project.saving_local_config = false;
                let has_pending_resave =
                    std::mem::take(&mut this.cmake_project.pending_resave_local_config);
                let next_recheck =
                    std::mem::take(&mut this.cmake_project.pending_resave_recheck_cmake);

                match result {
                    Ok(path) => {
                        let unchanged_since_snapshot = this.cmake_project.local_config == saved_cfg;
                        this.cmake_project.saved_local_config = saved_cfg.clone();
                        if unchanged_since_snapshot && !has_pending_resave {
                            this.cmake_project.local_config = saved_cfg;
                        }
                        this.cmake_project.local_config_existed = true;
                        this.cmake_project.local_config_error = None;
                        this.cmake_project.recompute_dirty();
                        let notice =
                            tr!("workbench.build.local_config_saved", path = path.display());
                        this.cmake_project.last_notice = Some(notice.clone());
                        this.status_notice = notice.clone();
                        this.push_log(notice);

                        if recheck_cmake_preset_on_done
                            && !has_pending_resave
                            && matches!(
                                this.active_build_provider(),
                                Some(BuildProviderKind::Cmake | BuildProviderKind::EspIdf) | None
                            )
                            && let Some(preset_name) = this.cmake_project.selected_preset.clone()
                        {
                            this.select_cmake_preset(preset_name, window, cx);
                        }
                    }
                    Err(err) => {
                        let msg = tr!("workbench.build.local_config_save_failed", err = err);
                        this.cmake_project.local_config_error = Some(msg.clone());
                        this.status_notice = msg.clone();
                        this.push_log(tr!("workbench.build.log_error", msg = msg));
                    }
                }

                if has_pending_resave && this.cmake_project.local_config_dirty {
                    this.save_local_project_config_inner(
                        recheck_cmake_preset_on_done || next_recheck,
                        window,
                        cx,
                    );
                }
                cx.notify();
            });
        });
        self.io_tasks.insert(io_id, task);
    }

    /// Trust-gated materialization of `.pinara/derived/<slug>/compile_commands.json` (`L2-01`):
    /// - Strictly no-op on disk when `trust_state` is `Untrusted` (merely reconciles LSP to `SyntaxHighlightOnly`);
    /// - When `Trusted` and active provider is Keil `.uvprojx` or `Makefile`, generates the sanitized
    ///   derived compilation database (+ AC5 shim when AC5) in the background and binds `clangd`.
    pub fn refresh_derived_clangd_database_if_trusted(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.refresh_derived_clangd_database_if_trusted_headless(cx);
    }

    pub(crate) fn refresh_derived_clangd_database_if_trusted_headless(
        &mut self,
        cx: &mut Context<Self>,
    ) {
        self.cmake_project.derived_db_epoch = self.cmake_project.derived_db_epoch.saturating_add(1);
        self.cmake_project.generating_derived_db = false;
        if !self.cmake_project.trust_state.is_trusted()
            || self.cmake_project.ambiguous_entries
            || self.cmake_project.entry_selection_missing
            || self.active_build_target_identity().is_none()
        {
            self.cmake_project.derived_compile_db = None;
            self.reconcile_lsp_session(false, cx);
            return;
        }
        let Some(root) = self.workspace.as_ref().map(|w| w.root_path.clone()) else {
            return;
        };

        enum JobKind {
            Keil {
                project: Box<pinara_core::UvprojxProject>,
                target: Box<pinara_core::UvprojxTarget>,
                toolchains: Box<ProviderToolchainPaths>,
                generation: u64,
            },
            Makefile {
                project: Box<pinara_core::MakefileProject>,
                goal: String,
                arm_gcc: Option<PathBuf>,
                generation: u64,
            },
        }

        let job = match self.active_build_provider() {
            Some(BuildProviderKind::KeilUvprojx) => {
                let (Some(project), Some(target)) = (
                    self.cmake_project.keil_project.clone(),
                    self.cmake_project.active_keil_target().cloned(),
                ) else {
                    self.reconcile_lsp_session(false, cx);
                    return;
                };
                if let Some(entry) = self.active_project_entry()
                    && !entry.matches_entry(BuildProviderKind::KeilUvprojx, &project.project_file)
                {
                    self.reconcile_lsp_session(false, cx);
                    return;
                }
                let identity =
                    BuildTargetIdentity::for_keil(&project.project_file, &target.target_name);
                let generation = next_derived_db_generation(&derived_target_dir(&root, &identity));
                JobKind::Keil {
                    project: Box::new(project),
                    target: Box::new(target),
                    toolchains: Box::new(self.resolved_provider_toolchains()),
                    generation,
                }
            }
            Some(BuildProviderKind::Makefile) => {
                let Some(project) = self.cmake_project.makefile_project.clone() else {
                    self.reconcile_lsp_session(false, cx);
                    return;
                };
                if let Some(entry) = self.active_project_entry()
                    && !entry.matches_entry(BuildProviderKind::Makefile, &project.project_file)
                {
                    self.reconcile_lsp_session(false, cx);
                    return;
                }
                let Some(goal) = self
                    .cmake_project
                    .active_makefile_goal()
                    .map(str::to_string)
                else {
                    self.reconcile_lsp_session(false, cx);
                    return;
                };
                let identity = BuildTargetIdentity::for_makefile(&project.project_file, &goal);
                let generation = next_derived_db_generation(&derived_target_dir(&root, &identity));
                let arm_gcc = self.resolved_provider_toolchains().arm_gcc_executable;
                JobKind::Makefile {
                    project: Box::new(project),
                    goal,
                    arm_gcc,
                    generation,
                }
            }
            _ => {
                self.reconcile_lsp_session(false, cx);
                return;
            }
        };

        let db_epoch = self.cmake_project.derived_db_epoch;
        let sel_epoch = self.cmake_project.selection_epoch;
        let ws_epoch = self.workspace_epoch;
        self.cmake_project.generating_derived_db = true;
        self.cmake_project.derived_db_error = None;
        cx.notify();

        let handle = self.runtime.handle();
        let (tx, rx) = tokio::sync::oneshot::channel();
        handle.spawn(async move {
            let res = match job {
                JobKind::Keil {
                    project,
                    target,
                    toolchains,
                    generation,
                } => {
                    generate_keil_derived_clangd_db_versioned(
                        root,
                        *project,
                        *target,
                        *toolchains,
                        generation,
                    )
                    .await
                }
                JobKind::Makefile {
                    project,
                    goal,
                    arm_gcc,
                    generation,
                } => {
                    generate_makefile_derived_clangd_db_versioned(
                        root,
                        *project,
                        goal,
                        arm_gcc,
                        Default::default(),
                        generation,
                    )
                    .await
                }
            };
            let _ = tx.send(res);
        });

        let task = cx.spawn(async move |this, cx| {
            let Ok(res) = rx.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if this.workspace_epoch != ws_epoch
                    || this.cmake_project.derived_db_epoch != db_epoch
                    || this.cmake_project.selection_epoch != sel_epoch
                {
                    return;
                }
                this.cmake_project.generating_derived_db = false;
                match res {
                    Ok(snapshot) => {
                        this.push_log(tr!(
                            "workbench.build.derived_db_generated_log",
                            target = snapshot.target_identity.display_summary(),
                            count = snapshot.compile_commands.entry_count,
                            path = snapshot.compile_commands.path.display()
                        ));
                        this.cmake_project.derived_db_error = None;
                        this.cmake_project.derived_compile_db = Some(snapshot);
                    }
                    Err(PinaraError::Cancelled(_)) => {}
                    Err(err) => {
                        this.cmake_project.derived_compile_db = None;
                        this.cmake_project.derived_db_error = Some(err.to_string());
                        this.push_log(tr!("workbench.build.derived_db_failed_log", err = err));
                    }
                }
                let force_restart = this.lsp_state.status.is_active();
                this.reconcile_lsp_session(force_restart, cx);
                cx.notify();
            });
        });
        self.cmake_project.derived_db_task = task;
    }

    /// Returns `(banner_preset_label, banner_target_label, active_build_dir)` for UI build banners & summaries.
    pub(super) fn active_build_banner_labels(&self) -> (String, String, PathBuf) {
        let ws_root = self
            .workspace
            .as_ref()
            .map(|w| w.root_path.clone())
            .unwrap_or_default();
        match self.active_build_provider() {
            Some(BuildProviderKind::KeilUvprojx) => {
                if let (Some(proj), Some(target)) = (
                    &self.cmake_project.keil_project,
                    self.cmake_project.active_keil_target(),
                ) {
                    let uvprojx_dir = ws_root
                        .join(&proj.project_file)
                        .parent()
                        .map(Path::to_path_buf)
                        .unwrap_or_else(|| ws_root.clone());
                    let bld = target.resolve_output_dir_abs_path(&uvprojx_dir);
                    return (
                        format!("Keil ({})", target.compiler.badge_label()),
                        target.target_name.clone(),
                        bld,
                    );
                }
                ("Keil".to_string(), String::new(), ws_root)
            }
            Some(BuildProviderKind::Makefile) => {
                if let Some(proj) = &self.cmake_project.makefile_project {
                    let make_dir = ws_root
                        .join(&proj.project_file)
                        .parent()
                        .map(Path::to_path_buf)
                        .unwrap_or_else(|| ws_root.clone());
                    let goal = self
                        .cmake_project
                        .active_makefile_goal()
                        .unwrap_or("all")
                        .to_string();
                    return (
                        format!("Makefile ({goal})"),
                        proj.target_name.clone().unwrap_or_else(|| goal.clone()),
                        proj.resolve_build_dir_abs(&make_dir),
                    );
                }
                ("Makefile".to_string(), "all".to_string(), ws_root)
            }
            _ => {
                let preset = self
                    .cmake_project
                    .selected_preset
                    .clone()
                    .unwrap_or_default();
                let target = self
                    .cmake_project
                    .selected_target
                    .clone()
                    .unwrap_or_else(|| tr!("workbench.build.default_exec_target").to_string());
                let bld = self
                    .cmake_project
                    .active_configure_preset()
                    .and_then(|p| {
                        self.build_frontend()
                            .ok()
                            .and_then(|fe| fe.effective_build_dir(p))
                            .or_else(|| p.binary_dir.clone())
                    })
                    .unwrap_or(ws_root);
                (preset, target, bld)
            }
        }
    }

    /// Spawns the background build pipeline matching `active_build_provider()` on `self.runtime`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn spawn_active_provider_build_job(
        &self,
        task_id: TaskId,
        ws_id: WorkspaceId,
        ws_epoch: WorkspaceEpoch,
        action: BuildActionKind,
        workspace_root: PathBuf,
        cancel: CancelToken,
        event_tx: mpsc::UnboundedSender<BuildEvent>,
        log_tx: mpsc::Sender<BuildLogBatch>,
    ) -> bool {
        if self.active_provider_build_preflight().is_err() {
            return false;
        }
        let locks = self.runtime.build_dir_locks();
        let handle = self.runtime.handle();
        let memory_layout = self
            .active_target_chip()
            .map(|c| pinara_core::MemoryLayoutSpec::from_target_chip(&c))
            .unwrap_or_default();

        match self.active_build_provider() {
            Some(BuildProviderKind::KeilUvprojx) => {
                let (Some(project), Some(target)) = (
                    self.cmake_project.keil_project.clone(),
                    self.cmake_project.active_keil_target().cloned(),
                ) else {
                    return false;
                };
                if let Some(entry) = self.active_project_entry()
                    && !entry.matches_entry(BuildProviderKind::KeilUvprojx, &project.project_file)
                {
                    return false;
                }
                let req = KeilBuildRequest {
                    task_id,
                    workspace_id: ws_id,
                    workspace_epoch: ws_epoch,
                    trust_state: self.cmake_project.trust_state,
                    action,
                    backend_mode: self.cmake_project.active_keil_backend_mode(),
                    workspace_root,
                    project,
                    target,
                    toolchains: self.resolved_provider_toolchains(),
                    parallel_jobs: self.build_panel.parallel_jobs,
                    build_timeout: DEFAULT_KEIL_BUILD_TIMEOUT,
                    log_batch_interval: DEFAULT_LOG_BATCH_INTERVAL,
                    artifact_store: Some(self.artifact_store.clone()),
                    memory_layout,
                    flash_config: self.cmake_project.project_config.flash.clone(),
                };
                handle.spawn(async move {
                    let _ = run_keil_build_pipeline(req, locks, cancel, event_tx, log_tx).await;
                });
                true
            }
            Some(BuildProviderKind::Makefile) => {
                let Some(project) = self.cmake_project.makefile_project.clone() else {
                    return false;
                };
                if let Some(entry) = self.active_project_entry()
                    && !entry.matches_entry(BuildProviderKind::Makefile, &project.project_file)
                {
                    return false;
                }
                let Some(goal) = self
                    .cmake_project
                    .active_makefile_goal()
                    .map(str::to_string)
                else {
                    return false;
                };
                let req = MakefileBuildRequest {
                    task_id,
                    workspace_id: ws_id,
                    workspace_epoch: ws_epoch,
                    trust_state: self.cmake_project.trust_state,
                    action,
                    workspace_root,
                    project,
                    goal,
                    toolchains: self.resolved_provider_toolchains(),
                    make_variables: Default::default(),
                    parallel_jobs: self.build_panel.parallel_jobs,
                    build_timeout: DEFAULT_MAKEFILE_BUILD_TIMEOUT,
                    log_batch_interval: DEFAULT_LOG_BATCH_INTERVAL,
                    artifact_store: Some(self.artifact_store.clone()),
                    memory_layout,
                    flash_config: self.cmake_project.project_config.flash.clone(),
                };
                handle.spawn(async move {
                    let _ = run_makefile_build_pipeline(req, locks, cancel, event_tx, log_tx).await;
                });
                true
            }
            Some(BuildProviderKind::Cmake | BuildProviderKind::EspIdf) | None => {
                let Ok(frontend) = self.build_frontend() else {
                    return false;
                };
                let Some(preset) = self.cmake_project.active_configure_preset().cloned() else {
                    return false;
                };
                let matching_build_preset = self.cmake_project.presets.as_ref().and_then(|cat| {
                    cat.build_presets_for_configure(&preset.name)
                        .into_iter()
                        .find(|bp| bp.condition_status.is_enabled())
                        .cloned()
                });
                let mut req = CmakeBuildRequest::new(
                    task_id,
                    ws_id,
                    ws_epoch,
                    action,
                    frontend,
                    workspace_root,
                    preset,
                );
                req.build_preset = matching_build_preset;
                req.target_name = self.cmake_project.selected_target.clone();
                req.parallel_jobs = self.build_panel.parallel_jobs;
                req.artifact_store = Some(self.artifact_store.clone());
                req.memory_layout = memory_layout;
                req.flash_config = self.cmake_project.project_config.flash.clone();
                handle.spawn(async move {
                    let _ = run_cmake_build_pipeline(req, locks, cancel, event_tx, log_tx).await;
                });
                true
            }
        }
    }
}

#[cfg(test)]
#[path = "providers/tests/selection.rs"]
mod selection_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::TestAppContext;
    use pinara_core::{
        BuildStatus, DerivedDatabaseOrigin, LspLifecycleStatus, WorkspaceTrustState,
    };
    use pinara_engine::EngineRuntime;

    use crate::app::tests::{pump_until, unique_test_dir};
    use crate::workbench::WorkbenchConfig;

    pub(super) fn write_sample_keil_workspace(root: &Path) {
        std::fs::create_dir_all(root.join("MDK-ARM/Objects")).unwrap();
        std::fs::create_dir_all(root.join("Core/Src")).unwrap();
        std::fs::create_dir_all(root.join("Core/Inc")).unwrap();
        std::fs::write(
            root.join("Core/Src/main.c"),
            "int main(void) { return 0; }\n",
        )
        .unwrap();
        std::fs::write(
            root.join("MDK-ARM/Demo.uvprojx"),
            r#"<?xml version="1.0" encoding="UTF-8" standalone="no" ?>
<Project>
  <SchemaVersion>2.1</SchemaVersion>
  <Targets>
    <Target>
      <TargetName>App_AC5</TargetName>
      <ToolsetName>ARM-ADS</ToolsetName>
      <uAC6>0</uAC6>
      <TargetOption>
        <TargetCommonOption>
          <Device>STM32F407VGTx</Device>
          <Cpu>IRAM(0x20000000,0x20000) IROM(0x08000000,0x100000) CPUTYPE("Cortex-M4") FPU2 ELITTLE</Cpu>
          <OutputDirectory>.\Objects\</OutputDirectory>
          <OutputName>DemoApp</OutputName>
          <CreateExecutable>1</CreateExecutable>
          <CreateLib>0</CreateLib>
        </TargetCommonOption>
      </TargetOption>
      <Groups>
        <Group>
          <GroupName>App</GroupName>
          <Files>
            <File>
              <FileName>main.c</FileName>
              <FileType>1</FileType>
              <FilePath>..\Core\Src\main.c</FilePath>
            </File>
          </Files>
        </Group>
      </Groups>
    </Target>
    <Target>
      <TargetName>CoreLib_AC6</TargetName>
      <ToolsetName>ARM-ADS</ToolsetName>
      <uAC6>1</uAC6>
      <TargetOption>
        <TargetCommonOption>
          <Device>STM32F407VGTx</Device>
          <Cpu>IRAM(0x20000000,0x20000) IROM(0x08000000,0x100000) CPUTYPE("Cortex-M4") FPU2 ELITTLE</Cpu>
          <OutputDirectory>.\Objects\</OutputDirectory>
          <OutputName>CoreLib</OutputName>
          <CreateExecutable>0</CreateExecutable>
          <CreateLib>1</CreateLib>
        </TargetCommonOption>
      </TargetOption>
      <Groups>
        <Group>
          <GroupName>Lib</GroupName>
          <Files>
            <File>
              <FileName>main.c</FileName>
              <FileType>1</FileType>
              <FilePath>..\Core\Src\main.c</FilePath>
            </File>
          </Files>
        </Group>
      </Groups>
    </Target>
  </Targets>
</Project>"#,
        )
        .unwrap();
    }

    fn minimal_arm32_elf() -> Vec<u8> {
        let mut b = vec![0u8; 64];
        b[0..4].copy_from_slice(&[0x7F, b'E', b'L', b'F']);
        b[4] = 1;
        b[5] = 1;
        b[6] = 1;
        b[16..18].copy_from_slice(&2u16.to_le_bytes());
        b[18..20].copy_from_slice(&40u16.to_le_bytes());
        b[20..24].copy_from_slice(&1u32.to_le_bytes());
        b[40..42].copy_from_slice(&52u16.to_le_bytes());
        b
    }

    #[gpui_kit::test]
    fn coexisting_entries_require_selection_and_gate_derived_db_on_trust(cx: &mut TestAppContext) {
        cx.background_executor.allow_parking();
        let root = unique_test_dir("v02-coexist-ui");
        let project = root.join("project");
        write_sample_keil_workspace(&project);
        std::fs::write(project.join("Demo.ioc"), "Mcu.Family=STM32F4\n").unwrap();
        std::fs::write(
            project.join("CMakeLists.txt"),
            "cmake_minimum_required(VERSION 3.22)\nproject(Demo C)\n",
        )
        .unwrap();
        std::fs::write(
            project.join("Makefile"),
            "TARGET = demo\nall:\n\t@echo ok\n",
        )
        .unwrap();

        let fake_uv4 = root.join("fake_uv4.cmd");
        std::fs::write(&fake_uv4, "@echo off\r\nexit /b 0\r\n").unwrap();

        let (wb, vcx) = cx.add_window_view(|window, cx| {
            gpui_kit::init(cx);
            gpui_kit::base::set_reduce_motion_preference(
                gpui_kit::base::ReduceMotionPreference::Reduce,
                cx,
            );
            PinaraWorkbench::new_with_config(
                EngineRuntime::new().unwrap(),
                Some(project.clone()),
                None,
                WorkbenchConfig {
                    config_dir: Some(root.join("config")),
                    auto_probe_tools_on_startup: false,
                    ..Default::default()
                },
                window,
                cx,
            )
        });

        pump_until(vcx, 1200, |cx| {
            wb.read_with(cx, |w, _| {
                !w.cmake_project.inspecting && w.cmake_project.discovered_entries.len() == 3
            })
        });

        // Ambiguous coexistence: refuses to guess active provider or create `.pinara/` files!
        vcx.update(|window, cx| {
            wb.update(cx, |w, cx| {
                assert!(w.cmake_project.ambiguous_entries);
                assert!(w.active_build_provider().is_none());
                assert!(w.active_build_target_identity().is_none());
                assert!(w.flash_inputs().is_err());
                assert!(!project.join(".pinara").exists());

                // User explicitly selects Keil `.uvprojx` and configures local `UV4.exe` while STILL Untrusted
                w.select_project_entry(
                    DiscoveredProjectEntry::new(
                        BuildProviderKind::KeilUvprojx,
                        "MDK-ARM/Demo.uvprojx",
                    ),
                    true,
                    window,
                    cx,
                );
                w.set_local_toolchain_path(
                    LocalToolchainField::Uv4Executable,
                    Some(fake_uv4.clone()),
                    true,
                    window,
                    cx,
                );
            });
        });

        pump_until(vcx, 1200, |cx| {
            wb.read_with(cx, |w, _| {
                !w.cmake_project.inspecting
                    && !w.cmake_project.saving_project_config
                    && !w.cmake_project.saving_local_config
                    && w.cmake_project.keil_project.is_some()
            })
        });

        // Verify `.pinara/project.toml` vs `.pinara/local.toml` separation AND untrusted zero-derived-DB gate!
        let proj_toml = std::fs::read_to_string(project.join(".pinara/project.toml")).unwrap();
        let local_toml = std::fs::read_to_string(project.join(".pinara/local.toml")).unwrap();
        assert!(proj_toml.contains("keil-uvprojx"));
        assert!(!proj_toml.contains("fake_uv4.cmd"));
        assert!(local_toml.contains("fake_uv4.cmd"));
        assert!(
            !project.join(".pinara/derived").exists(),
            "untrusted workspace must NEVER materialize .pinara/derived/"
        );

        vcx.update(|window, cx| {
            wb.update(cx, |w, cx| {
                assert_eq!(w.lsp_state.status, LspLifecycleStatus::SyntaxHighlightOnly);
                // Now explicitly trust workspace -> derived compile_commands.json materializes immediately!
                w.apply_workspace_trust_choice(WorkspaceTrustState::Trusted, false, window, cx);
            });
        });

        pump_until(vcx, 1200, |cx| {
            wb.read_with(cx, |w, _| {
                !w.cmake_project.generating_derived_db
                    && w.cmake_project.derived_compile_db.is_some()
            })
        });

        vcx.update(|_, cx| {
            wb.read_with(cx, |w, _| {
                let snap = w.cmake_project.derived_compile_db.as_ref().unwrap();
                assert_eq!(snap.origin, DerivedDatabaseOrigin::KeilAc5);
                assert!(snap.compile_commands.path.is_file());
            });
        });
    }

    #[cfg(windows)]
    #[gpui_kit::test]
    fn direct_open_uvprojx_builds_warning_exit1_artifact_and_blocks_static_lib_flash(
        cx: &mut TestAppContext,
    ) {
        cx.background_executor.allow_parking();
        let root = unique_test_dir("v02-direct-keil-ui");
        let project = root.join("project");
        write_sample_keil_workspace(&project);

        let elf_fixture = root.join("arm32.bin");
        std::fs::write(&elf_fixture, minimal_arm32_elf()).unwrap();
        let fake_uv4 = root.join("uv4_warn1.cmd");
        std::fs::write(
            &fake_uv4,
            format!(
                "@echo off\r\n\
                 set LOGFILE=\r\n\
                 :lp\r\n\
                 if \"%~1\"==\"\" goto go\r\n\
                 if /I \"%~1\"==\"-o\" goto grab\r\n\
                 shift\r\n\
                 goto lp\r\n\
                 :grab\r\n\
                 set LOGFILE=%~2\r\n\
                 shift\r\n\
                 shift\r\n\
                 goto lp\r\n\
                 :go\r\n\
                 echo ..\\Core\\Src\\main.c^(1^): warning:  #177-D: unused > \"%LOGFILE%\"\r\n\
                 copy /Y \"{}\" \".\\Objects\\DemoApp.axf\" >nul\r\n\
                 exit /b 1\r\n",
                elf_fixture.display()
            ),
        )
        .unwrap();

        let (wb, vcx) = cx.add_window_view(|window, cx| {
            gpui_kit::init(cx);
            gpui_kit::base::set_reduce_motion_preference(
                gpui_kit::base::ReduceMotionPreference::Reduce,
                cx,
            );
            PinaraWorkbench::new_with_config(
                EngineRuntime::new().unwrap(),
                None,
                None,
                WorkbenchConfig {
                    config_dir: Some(root.join("config")),
                    artifact_cache_dir: Some(root.join("artifacts")),
                    auto_probe_tools_on_startup: false,
                    ..Default::default()
                },
                window,
                cx,
            )
        });

        // Directly open `MDK-ARM/Demo.uvprojx` from an empty workbench!
        vcx.update(|window, cx| {
            wb.update(cx, |w, cx| {
                w.open_project_file(project.join("MDK-ARM/Demo.uvprojx"), window, cx);
            });
        });

        pump_until(vcx, 1200, |cx| {
            wb.read_with(cx, |w, _| {
                !w.cmake_project.inspecting && w.cmake_project.keil_project.is_some()
            })
        });

        vcx.update(|window, cx| {
            wb.update(cx, |w, cx| {
                assert_eq!(w.workspace_root_path(), Some(project.as_path()));
                assert_eq!(
                    w.active_build_provider(),
                    Some(BuildProviderKind::KeilUvprojx)
                );
                w.set_local_toolchain_path(
                    LocalToolchainField::Uv4Executable,
                    Some(fake_uv4.clone()),
                    true,
                    window,
                    cx,
                );
                w.trust_and_run_build(BuildActionKind::Build, window, cx);
            });
        });

        pump_until(vcx, 1500, |cx| {
            wb.read_with(cx, |w, _| !w.is_building() && w.last_build_run().is_some())
        });

        vcx.update(|window, cx| {
            wb.update(cx, |w, cx| {
                let run = w.last_build_run().unwrap();
                assert_eq!(run.status, BuildStatus::SucceededWithWarnings);
                assert!(
                    w.active_artifact_for_current_target().is_some(),
                    "exit 1 warning-only Keil build must produce flash-ready active artifact"
                );
                assert!(w.active_target_is_executable());

                // Switch to static library target `CoreLib_AC6`: flash/artifact admission must reject!
                w.select_keil_target("CoreLib_AC6".to_string(), window, cx);
                assert!(!w.active_target_is_executable());
                assert!(w.active_artifact_for_current_target().is_none());
                let flash_err = w.flash_inputs().unwrap_err();
                assert!(
                    flash_err.contains(".lib")
                        || flash_err.contains("静态库")
                        || flash_err.contains("static library"),
                    "unexpected flash rejection message for static lib: {flash_err}"
                );
            });
        });
    }

    #[cfg(windows)]
    #[gpui_kit::test]
    #[ignore = "requires Keil MDK with AC5, AC6 and device packs at E:/Keil_v5"]
    fn t2_auto_discovers_host_keil_v5_ac5_ac6_packs_and_wires_providers_derived_db_and_atomic_local_toml(
        cx: &mut TestAppContext,
    ) {
        use pinara_core::{KeilMdkStatus, ProjectToolchainBinding};

        cx.background_executor.allow_parking();
        let host_keil_root = Path::new(r"E:\Keil_v5");
        assert!(
            host_keil_root.join("TOOLS.INI").is_file(),
            "expected host Keil MDK installation at E:/Keil_v5 on this integration machine"
        );

        let root = unique_test_dir("v02-t2-host-keil-v5-wiring");
        let project = root.join("project");
        write_sample_keil_workspace(&project);

        // Pre-seed `.pinara/local.toml` with device/serial settings AND an unknown custom table,
        // but ZERO toolchain paths or profile overrides — proving T2 discovers E:/Keil_v5 automatically
        // without asking the user to enter paths manually, and atomic local.toml updates preserve all sections!
        std::fs::create_dir_all(project.join(".pinara")).unwrap();
        std::fs::write(
            project.join(".pinara/local.toml"),
            "probe_serial = \"STLINK-KEEP-001\"\n\n[device_local]\nlast_port = \"COM9\"\n",
        )
        .unwrap();

        let (wb, vcx) = cx.add_window_view(|window, cx| {
            gpui_kit::init(cx);
            gpui_kit::base::set_reduce_motion_preference(
                gpui_kit::base::ReduceMotionPreference::Reduce,
                cx,
            );
            PinaraWorkbench::new_with_config(
                EngineRuntime::new().unwrap(),
                Some(project.clone()),
                None,
                WorkbenchConfig {
                    config_dir: Some(root.join("config")),
                    artifact_cache_dir: Some(root.join("artifacts")),
                    auto_probe_tools_on_startup: true,
                    ..Default::default()
                },
                window,
                cx,
            )
        });

        pump_until(vcx, 2500, |cx| {
            wb.read_with(cx, |w, _| {
                !w.is_tools_probing()
                    && w.tools_probe_report().is_some()
                    && !w.cmake_project.inspecting
                    && w.cmake_project.keil_project.is_some()
            })
        });

        // 1. Verify T2 automatically discovered E:/Keil_v5/ARM/ARM_Compiler_5.06u7, ARMCLANG, ARM/Packs, and UV4.exe
        //    with zero manual configuration and zero TOOLS.INI license leaks.
        let (ac5_profile_id, ac6_profile_id) = vcx.update(|_, cx| {
            wb.read_with(cx, |w, _| {
                let report = w.tools_probe_report().expect("probe report ready");
                let debug_dump = format!("{report:?}");
                assert!(
                    !debug_dump.contains("LIC0="),
                    "TOOLS.INI license fields must never be retained in probe report"
                );

                let mdk = report.keil_mdk.as_ref().expect("E:/Keil_v5 discovered");
                assert_eq!(mdk.status, KeilMdkStatus::ReadyBoth);
                assert_eq!(
                    FilePathKey::from_path(&mdk.root_dir),
                    FilePathKey::from_path(host_keil_root)
                );
                let uv4 = w
                    .ready_host_tool_path(HostToolKind::KeilUv4)
                    .expect("UV4.exe ready");
                assert_eq!(
                    FilePathKey::from_path(&uv4),
                    FilePathKey::from_path(&PathBuf::from(r"E:\Keil_v5\UV4\UV4.exe"))
                );

                let ac5_profiles = w.discovered_compiler_profiles(Some(CompilerFamily::KeilAc5));
                let ac5 = ac5_profiles
                    .iter()
                    .find(|p| {
                        FilePathKey::from_path(&p.root_dir)
                            == FilePathKey::from_path(Path::new(
                                r"E:\Keil_v5\ARM\ARM_Compiler_5.06u7",
                            ))
                    })
                    .expect("discovered E:/Keil_v5/ARM/ARM_Compiler_5.06u7");
                assert!(
                    ac5.detected_version.starts_with("5.06"),
                    "unexpected AC5 version: {}",
                    ac5.detected_version
                );

                let ac6_profiles = w.discovered_compiler_profiles(Some(CompilerFamily::KeilAc6));
                let ac6 = ac6_profiles
                    .iter()
                    .find(|p| {
                        FilePathKey::from_path(&p.root_dir)
                            == FilePathKey::from_path(Path::new(r"E:\Keil_v5\ARM\ARMCLANG"))
                    })
                    .expect("discovered E:/Keil_v5/ARM/ARMCLANG");
                assert!(
                    !ac6.detected_version.is_empty(),
                    "expected non-empty AC6 version"
                );

                let packs = w.cmsis_pack_index().expect("pack index ready");
                assert!(
                    packs.roots.iter().any(|r| {
                        FilePathKey::from_path(&r.path)
                            == FilePathKey::from_path(Path::new(r"E:\Keil_v5\ARM\Packs"))
                    }),
                    "expected E:/Keil_v5/ARM/Packs in discovered pack roots: {:?}",
                    packs.roots
                );
                assert!(
                    packs.total_pack_count() > 0,
                    "expected real .pdsc packages indexed from E:/Keil_v5/ARM/Packs"
                );

                // Provider preflight & resolved toolchains immediately pass for App_AC5 with ZERO manual input!
                assert_eq!(w.active_provider_build_preflight(), Ok(()));
                let sel_ac5 = w.active_target_toolchain_selection();
                assert_eq!(sel_ac5.requirement.family, CompilerFamily::KeilAc5);
                let tc = w.resolved_provider_toolchains();
                assert_eq!(
                    tc.uv4_executable.as_deref().map(FilePathKey::from_path),
                    Some(FilePathKey::from_path(Path::new(r"E:\Keil_v5\UV4\UV4.exe")))
                );
                assert_eq!(
                    tc.armcc_executable.as_deref().map(FilePathKey::from_path),
                    Some(FilePathKey::from_path(Path::new(
                        r"E:\Keil_v5\ARM\ARM_Compiler_5.06u7\bin\armcc.exe"
                    )))
                );
                assert!(
                    tc.discovered_pack_roots.iter().any(|p| {
                        FilePathKey::from_path(p)
                            == FilePathKey::from_path(Path::new(r"E:\Keil_v5\ARM\Packs"))
                    }),
                    "resolved_provider_toolchains must propagate E:/Keil_v5/ARM/Packs"
                );

                (ac5.profile_id.clone(), ac6.profile_id.clone())
            })
        });

        // 2. Trust workspace -> derived compile_commands.json for App_AC5 automatically includes
        //    E:/Keil_v5/ARM/ARM_Compiler_5.06u7/include + E:/Keil_v5/ARM/Packs CMSIS headers!
        vcx.update(|window, cx| {
            wb.update(cx, |w, cx| {
                w.apply_workspace_trust_choice(WorkspaceTrustState::Trusted, false, window, cx);
            });
        });
        pump_until(vcx, 1500, |cx| {
            wb.read_with(cx, |w, _| {
                !w.cmake_project.generating_derived_db
                    && w.cmake_project.derived_compile_db.is_some()
            })
        });
        vcx.update(|_, cx| {
            wb.read_with(cx, |w, _| {
                let db_path = &w
                    .cmake_project
                    .derived_compile_db
                    .as_ref()
                    .unwrap()
                    .compile_commands
                    .path;
                let db_json = std::fs::read_to_string(db_path).unwrap();
                let db_lower = db_json.replace("\\\\", "/").to_ascii_lowercase();
                assert!(
                    db_lower.contains("e:/keil_v5/arm/arm_compiler_5.06u7/include"),
                    "AC5 derived compile_commands.json must include E:/Keil_v5/ARM/ARM_Compiler_5.06u7/include, got: {db_json}"
                );
                assert!(
                    db_lower.contains("__armcc_version=506"),
                    "AC5 derived compile_commands.json must inject probed __ARMCC_VERSION, got: {db_json}"
                );
            });
        });

        // 3. Switch to AC6 target (`CoreLib_AC6`), lock portable version requirement in project.toml,
        //    and fire BOTH target profile pin AND local toolchain override back-to-back into local.toml!
        vcx.update(|window, cx| {
            wb.update(cx, |w, cx| {
                w.select_keil_target("CoreLib_AC6".to_string(), window, cx);
                w.set_project_toolchain_requirement(
                    Some("CoreLib_AC6".to_string()),
                    Some(ProjectToolchainBinding {
                        family: CompilerFamily::KeilAc6,
                        preferred_version_prefix: Some("6.".to_string()),
                        required_packs: Vec::new(),
                    }),
                    cx,
                );
                w.save_project_config(window, cx);
                w.select_target_local_toolchain_profile(
                    Some("App_AC5".to_string()),
                    Some(ac5_profile_id.clone()),
                    window,
                    cx,
                );
                w.select_target_local_toolchain_profile(
                    Some("CoreLib_AC6".to_string()),
                    Some(ac6_profile_id.clone()),
                    window,
                    cx,
                );
                w.set_local_toolchain_path(
                    LocalToolchainField::CmsisPackRoot,
                    Some(PathBuf::from(r"E:\Keil_v5\ARM\Packs")),
                    true,
                    window,
                    cx,
                );
            });
        });
        pump_until(vcx, 1500, |cx| {
            wb.read_with(cx, |w, _| {
                !w.cmake_project.generating_derived_db
                    && !w.cmake_project.saving_project_config
                    && !w.cmake_project.saving_local_config
                    && !w.cmake_project.local_config_dirty
                    && w.cmake_project
                        .derived_compile_db
                        .as_ref()
                        .is_some_and(|s| s.origin == DerivedDatabaseOrigin::KeilAc6)
            })
        });

        vcx.update(|_, cx| {
            wb.read_with(cx, |w, _| {
                let paths = w.resolved_provider_toolchains();
                assert_eq!(paths.selected_ac6_profile_id.as_deref(), Some(ac6_profile_id.as_str()));
                assert!(paths.selected_ac5_profile_id.is_none());
                assert!(paths.selected_gnu_profile_id.is_none());
                assert!(paths.armcc_executable.is_none());
                assert_ne!(paths.arm_gcc_executable, paths.armclang_executable);
                let db_path = &w
                    .cmake_project
                    .derived_compile_db
                    .as_ref()
                    .unwrap()
                    .compile_commands
                    .path;
                let db_json = std::fs::read_to_string(db_path).unwrap();
                let db_lower = db_json.replace("\\\\", "/").to_ascii_lowercase();
                assert!(
                    db_lower.contains("e:/keil_v5/arm/armclang/include"),
                    "AC6 derived compile_commands.json must include E:/Keil_v5/ARM/ARMCLANG/include, got: {db_json}"
                );
            });
        });

        // 4. Verify `.pinara/project.toml` is strictly portable (zero host paths) and `.pinara/local.toml`
        //    atomically retained ALL sections (`probe_serial`, `target_toolchain_profiles`, `[toolchains]`, `[device_local]`)!
        let proj_toml = std::fs::read_to_string(project.join(".pinara/project.toml")).unwrap();
        assert!(
            !proj_toml.to_ascii_lowercase().contains("keil_v5"),
            "project.toml must never persist machine-local paths: {proj_toml}"
        );
        let loaded_proj = wb.read_with(vcx, |w, _| {
            w.runtime
                .handle()
                .block_on(
                    pinara_engine::persistence::ProjectConfigStore::for_workspace(&project).load(),
                )
                .expect("load saved project.toml")
        });
        loaded_proj
            .config
            .validate()
            .expect("saved project.toml must pass portable validation");
        assert_eq!(
            loaded_proj
                .config
                .build
                .target_toolchains
                .get("CoreLib_AC6")
                .map(|b| b.family),
            Some(CompilerFamily::KeilAc6)
        );

        let local_toml = std::fs::read_to_string(project.join(".pinara/local.toml")).unwrap();
        assert!(
            local_toml.contains("probe_serial = \"STLINK-KEEP-001\""),
            "local.toml lost probe_serial: {local_toml}"
        );
        assert!(
            local_toml.contains(&format!("App_AC5 = \"{ac5_profile_id}\""))
                && local_toml.contains(&format!("CoreLib_AC6 = \"{ac6_profile_id}\"")),
            "local.toml lost queued target_toolchain_profiles updates: {local_toml}"
        );
        assert!(
            local_toml.contains("[toolchains]") && local_toml.contains("cmsis_pack_root"),
            "local.toml lost [toolchains] section: {local_toml}"
        );
        assert!(
            local_toml.contains("[device_local]") && local_toml.contains("last_port = \"COM9\""),
            "local.toml lost unknown [device_local] section: {local_toml}"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(windows)]
    #[gpui_kit::test]
    fn keil_ac6_real_path_paren_line_and_header_diagnostics_navigate_with_f8(
        cx: &mut TestAppContext,
    ) {
        cx.background_executor.allow_parking();
        let root = unique_test_dir("v02-keil-ac6-f8-nav");
        let project = root.join("project");
        std::fs::create_dir_all(project.join("Core/Src")).unwrap();
        std::fs::create_dir_all(project.join("Core/Inc")).unwrap();
        std::fs::create_dir_all(project.join("build/ac6_debug")).unwrap();

        let mut hdr_lines = Vec::new();
        for i in 1..=21 {
            hdr_lines.push(format!("/* header line {i} */"));
        }
        hdr_lines.push("int broken_hdr_decl = 1;".to_string());
        std::fs::write(
            project.join("Core/Inc/pinara_f103.h"),
            hdr_lines.join("\n") + "\n",
        )
        .unwrap();

        let mut src_lines = vec![
            "/* main line 1 */".to_string(),
            "#include \"pinara_f103.h\"".to_string(),
        ];
        for i in 3..=34 {
            src_lines.push(format!("/* main line {i} */"));
        }
        src_lines.push("int main(void) { int unused_warning_probe = 0; return 0; }".to_string());
        std::fs::write(project.join("Core/Src/main.c"), src_lines.join("\n") + "\n").unwrap();

        let uvprojx_xml = r#"<?xml version="1.0" encoding="utf-8"?>
<Project>
  <SchemaVersion>2.1</SchemaVersion>
  <Targets>
    <Target>
      <TargetName>AC6_Debug</TargetName>
      <ToolsetName>ARM-ADS</ToolsetName>
      <pCCUsed>6240000::V6.24::.\ARMCLANG</pCCUsed>
      <uAC6>1</uAC6>
      <TargetOption>
        <TargetCommonOption>
          <Device>STM32F103C8</Device>
          <OutputDirectory>.\build\ac6_debug\</OutputDirectory>
          <OutputName>pinara_f103_ac6</OutputName>
          <CreateExecutable>1</CreateExecutable>
          <CreateLib>0</CreateLib>
        </TargetCommonOption>
      </TargetOption>
      <Groups>
        <Group>
          <GroupName>Core</GroupName>
          <Files>
            <File>
              <FileName>main.c</FileName>
              <FileType>1</FileType>
              <FilePath>.\Core\Src\main.c</FilePath>
            </File>
          </Files>
        </Group>
      </Groups>
    </Target>
  </Targets>
</Project>"#;
        std::fs::write(project.join("pinara_f103_keil.uvprojx"), uvprojx_xml).unwrap();

        // Emits verbatim UV4 v5.43 + ArmClang v6.24 `-o` log lines (`path(line): warning/error` + chained header error)
        let uv4_ac6_log_stub = root.join("uv4_ac6_diag.cmd");
        std::fs::write(
            &uv4_ac6_log_stub,
            "@echo off\r\n\
             set LOGFILE=\r\n\
             :lp\r\n\
             if \"%~1\"==\"\" goto go\r\n\
             if /I \"%~1\"==\"-o\" goto grab\r\n\
             shift\r\n\
             goto lp\r\n\
             :grab\r\n\
             set LOGFILE=%~2\r\n\
             shift\r\n\
             shift\r\n\
             goto lp\r\n\
             :go\r\n\
             echo *** Using Compiler 'V6.24', folder: 'E:\\Keil_v5\\ARM\\ARMCLANG\\Bin' > \"%LOGFILE%\"\r\n\
             echo Build target 'AC6_Debug' >> \"%LOGFILE%\"\r\n\
             echo Core/Src/main.c^(2^): warning: In file included from..../Core/Inc\\pinara_f103.h^(22^): error: illegal initializer ^(only variables can be initialized^) >> \"%LOGFILE%\"\r\n\
             echo Core/Src/main.c^(35^): warning: unused variable 'unused_warning_probe' [-Wunused-variable] >> \"%LOGFILE%\"\r\n\
             echo \".\\build\\ac6_debug\\pinara_f103_ac6.axf\" - 1 Error^(s^), 1 Warning^(s^). >> \"%LOGFILE%\"\r\n\
             exit /b 2\r\n",
        )
        .unwrap();

        let (wb, vcx) = cx.add_window_view(|window, cx| {
            gpui_kit::init(cx);
            gpui_kit::base::set_reduce_motion_preference(
                gpui_kit::base::ReduceMotionPreference::Reduce,
                cx,
            );
            PinaraWorkbench::new_with_config(
                EngineRuntime::new().unwrap(),
                Some(project.clone()),
                None,
                WorkbenchConfig {
                    config_dir: Some(root.join("config")),
                    artifact_cache_dir: Some(root.join("artifacts")),
                    auto_probe_tools_on_startup: false,
                    ..Default::default()
                },
                window,
                cx,
            )
        });

        pump_until(vcx, 1200, |cx| {
            wb.read_with(cx, |w, _| {
                !w.cmake_project.inspecting && w.cmake_project.keil_project.is_some()
            })
        });

        vcx.update(|window, cx| {
            wb.update(cx, |w, cx| {
                w.set_local_toolchain_path(
                    LocalToolchainField::Uv4Executable,
                    Some(uv4_ac6_log_stub.clone()),
                    true,
                    window,
                    cx,
                );
                w.trust_and_run_build(BuildActionKind::Build, window, cx);
            });
        });

        pump_until(vcx, 1500, |cx| {
            wb.read_with(cx, |w, _| !w.is_building() && w.last_build_run().is_some())
        });

        // First F8 press -> navigates to Error in `Core/Inc/pinara_f103.h` line 22!
        vcx.update(|window, cx| {
            wb.update(cx, |w, cx| {
                assert_eq!(w.build_panel.diagnostics.collection.error_count(), 1);
                assert_eq!(w.build_panel.diagnostics.collection.warning_count(), 1);
                assert!(
                    w.build_panel.diagnostics.collection.items.iter().all(|d| d
                        .source
                        .badge_label()
                        == "AC6"
                        && d.is_navigable())
                );
                w.navigate_next_diagnostic(true, window, cx);
            });
        });

        pump_until(vcx, 1200, |cx| {
            wb.read_with(cx, |w, _| {
                w.build_panel.diagnostics.pending_navigation.is_none()
                    && w.active_tab().is_some_and(|t| {
                        FilePathKey::from_path(&t.meta.path)
                            == FilePathKey::from_path(&project.join("Core/Inc/pinara_f103.h"))
                    })
            })
        });

        vcx.update(|window, cx| {
            wb.update(cx, |w, cx| {
                let tab = w.active_tab().expect("opened pinara_f103.h");
                assert_eq!(tab.editor.cursor_position(cx).line + 1, 22);

                // Second F8 press -> navigates to Warning in `Core/Src/main.c` line 35!
                w.navigate_next_diagnostic(true, window, cx);
            });
        });

        pump_until(vcx, 1200, |cx| {
            wb.read_with(cx, |w, _| {
                w.build_panel.diagnostics.pending_navigation.is_none()
                    && w.active_tab().is_some_and(|t| {
                        FilePathKey::from_path(&t.meta.path)
                            == FilePathKey::from_path(&project.join("Core/Src/main.c"))
                    })
            })
        });

        vcx.update(|_, cx| {
            wb.read_with(cx, |w, cx| {
                let tab = w.active_tab().expect("opened main.c");
                assert_eq!(tab.editor.cursor_position(cx).line + 1, 35);
            });
        });
    }
}
