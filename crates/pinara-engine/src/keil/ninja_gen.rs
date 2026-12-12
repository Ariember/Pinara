use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime};

use pinara_core::{
    BuildFailureKind, BuildLogStream, BuildStage, BuildStatus, BuildTargetIdentity,
    DiagnosticCollection, DiagnosticSeverity, DiagnosticToolchainHint, FilePathKey,
    KeilCompilerKind, KeilCoreKind, KeilCpuSummary, KeilFileType, KeilFpuKind, KeilOutputKind,
    KeilResolvedSourceFile, PinaraError, ProcessExitStatus, ProcessRequest, ProviderToolchainPaths,
    UvprojxProject, UvprojxTarget, strip_windows_verbatim_prefix, tokenize_command_flags,
};
use tokio::sync::mpsc;

use super::KeilBuildRequest;
use super::uv4_runner::{
    extract_keil_or_make_diagnostics, finalize_keil_artifact_and_summary, make_keil_failure,
    make_keil_outcome, refresh_keil_request_from_disk, run_keil_uv4_pipeline,
};
use crate::cmake::build::{first_diagnostic_or_tail, run_process_with_batched_logs};
use crate::cmake::{
    BuildDirLockRegistry, BuildEvent, BuildLogBatch, BuildLogChunk, BuildRunOutcome,
};
use crate::lsp::{
    derived_target_dir, effective_cmsis_pack_root, resolve_cmsis_pack_device_compile_info_sync,
    resolve_cmsis_pack_include_dirs_sync,
};
use crate::persistence::current_unix_ms;
use crate::process::CancelToken;

/// Result of static pre-flight admission for Keil Derived Ninja (`B2-06`, §3.2.2 & Red Line #8).
#[derive(Debug, Clone)]
pub enum KeilNinjaAdmission {
    /// Target satisfies all pure compile/link invariants and all required binaries exist.
    Admitted(Box<KeilNinjaPlan>),
    /// Target uses features requiring µVision (`UV4 -b`) or lacks required Ninja/compiler binaries.
    /// Must route to `UV4 -b` *before* starting Ninja — NEVER after Ninja starts and fails.
    FallbackToUv4 { reasons: Vec<String> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NinjaUnitRule {
    CompileC,
    CompileCpp,
    AssembleWithCompiler,
    AssembleWithArmasm,
}

#[derive(Debug, Clone)]
struct NinjaCompileUnit {
    rule: NinjaUnitRule,
    source_abs: PathBuf,
    /// Relative to `ninja_dir` (e.g. `"obj/0000_main.o"`).
    object_rel: String,
    flags: Vec<String>,
}

/// Complete, isolated `.pinara/derived/<slug>/ninja/` build graph specification (`B2-06`).
#[derive(Debug, Clone)]
pub struct KeilNinjaPlan {
    pub target_identity: BuildTargetIdentity,
    pub uvprojx_dir: PathBuf,
    pub ninja_dir: PathBuf,
    pub build_ninja_path: PathBuf,
    pub output_axf_rel: String,
    pub output_axf_abs: PathBuf,
    pub ninja_executable: PathBuf,
    pub compiler_executable: PathBuf,
    pub armasm_executable: Option<PathBuf>,
    pub armlink_executable: PathBuf,
    pub compiler_kind: KeilCompilerKind,
    /// Actual `.sct` scatter file consumed by `armlink --scatter` (either user's real `.sct` or `derived_target.sct`),
    /// tracked as a Ninja implicit input on the `link` edge so scatter layout edits always trigger relinking.
    pub scatter_path_abs: PathBuf,
    pub generated_scatter: Option<(PathBuf, String)>,
    units: Vec<NinjaCompileUnit>,
    extra_link_inputs_abs: Vec<PathBuf>,
    link_flags: Vec<String>,
}

/// Evaluates whether a Keil `<Target>` qualifies for isolated Derived Ninja acceleration (`B2-06`).
///
/// Purely static/read-only check executed *before* spawning Ninja:
/// rejects pre/post build scripts, static libraries, RTE external generators, custom per-file commands,
/// unmapped legacy `armasm` or CPU architectures, missing `.sct` & `IROM`/`IRAM` layout, or missing
/// `ninja`/`armclang`(`armcc`)/`armlink` executables.
pub fn evaluate_keil_ninja_admission(
    workspace_root: &Path,
    project: &UvprojxProject,
    target: &UvprojxTarget,
    toolchains: &ProviderToolchainPaths,
) -> KeilNinjaAdmission {
    let mut reasons = Vec::new();
    let clean_ws = strip_windows_verbatim_prefix(workspace_root);
    let uvprojx_abs = clean_ws.join(&project.project_file);
    let uvprojx_dir = uvprojx_abs
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| clean_ws.clone());

    if target.before_compile.has_active_commands() {
        reasons.push(pinara_core::tr!(
            "engine.providers.ninja_user_script",
            hook = "BeforeCompile"
        ));
    }
    if target.before_make.has_active_commands() {
        reasons.push(pinara_core::tr!(
            "engine.providers.ninja_user_script",
            hook = "BeforeMake"
        ));
    }
    if target.after_make.has_active_commands() {
        reasons.push(pinara_core::tr!(
            "engine.providers.ninja_user_script",
            hook = "AfterMake"
        ));
    }
    if target.output_kind != KeilOutputKind::Executable {
        reasons.push(pinara_core::tr!("engine.providers.ninja_static_library").to_string());
    }
    if target.ropi || target.rwpi {
        reasons.push(pinara_core::tr!("engine.providers.ninja_ropi").to_string());
    }
    if target.lto_enabled {
        reasons.push(pinara_core::tr!("engine.providers.ninja_lto").to_string());
    }
    if target.execute_only {
        reasons.push(pinara_core::tr!("engine.providers.ninja_xo").to_string());
    }
    if target.use_linker_input_file {
        reasons.push(pinara_core::tr!("engine.providers.ninja_linker_input").to_string());
    }
    if !target.linker_include_libs.trim().is_empty() {
        reasons.push(pinara_core::tr!("engine.providers.ninja_include_libs").to_string());
    }

    for comp in &project.rte_components {
        if !comp.is_active_for_target(&target.target_name) {
            continue;
        }
        if comp
            .generator
            .as_ref()
            .is_some_and(|g| !g.trim().is_empty())
        {
            reasons.push(pinara_core::tr!(
                "engine.providers.ninja_external_generator",
                class = comp.cclass,
                group = comp.cgroup
            ));
        } else if !comp.is_header_only_cmsis_core() {
            reasons.push(pinara_core::tr!(
                "engine.providers.ninja_pack_resolution",
                class = comp.cclass,
                group = comp.cgroup
            ));
        }
    }

    let is_ac6 = target.compiler == KeilCompilerKind::Ac6;
    let armlink_cpu = map_cpu_for_armlink(&target.cpu);
    if armlink_cpu.is_none() {
        reasons.push(pinara_core::tr!(
            "engine.providers.ninja_unmapped_cpu",
            tool = "armlink",
            cpu = target.cpu.core
        ));
    }
    let armcc_cpu = if is_ac6 {
        None
    } else {
        let mapped = map_cpu_for_armcc(&target.cpu);
        if mapped.is_none() {
            reasons.push(pinara_core::tr!(
                "engine.providers.ninja_unmapped_cpu",
                tool = "armcc",
                cpu = target.cpu.core
            ));
        }
        mapped
    };

    let identity = BuildTargetIdentity::for_keil(&project.project_file, &target.target_name);
    let ninja_dir = derived_target_dir(&clean_ws, &identity).join("ninja");

    let mut generated_scatter: Option<(PathBuf, String)> = None;
    let scatter_abs = if let Some(explicit_sct) = target.resolve_scatter_abs_path(&uvprojx_dir) {
        if explicit_sct.is_file() {
            Some(explicit_sct)
        } else if target.use_target_memory_layout
            && let Some(sct_text) = synthesize_default_scatter(&target.cpu)
        {
            let gen_path = ninja_dir.join("derived_target.sct");
            generated_scatter = Some((gen_path.clone(), sct_text));
            Some(gen_path)
        } else {
            reasons.push(pinara_core::tr!(
                "engine.providers.ninja_scatter_missing",
                path = explicit_sct.display()
            ));
            None
        }
    } else if target.use_target_memory_layout
        && let Some(sct_text) = synthesize_default_scatter(&target.cpu)
    {
        let gen_path = ninja_dir.join("derived_target.sct");
        generated_scatter = Some((gen_path.clone(), sct_text));
        Some(gen_path)
    } else {
        reasons.push(pinara_core::tr!("engine.providers.ninja_no_layout").to_string());
        None
    };

    let ninja_exe = toolchains
        .ninja_executable
        .as_ref()
        .filter(|p| p.is_file())
        .cloned();
    if ninja_exe.is_none() {
        reasons.push(pinara_core::tr!(
            "engine.providers.ninja_tool_missing",
            tool = "ninja"
        ));
    }

    let pcc_hint = target.compiler_used_tag.as_deref();
    let compiler_exe = if is_ac6 {
        toolchains
            .effective_armclang(pcc_hint)
            .filter(|p| p.is_file())
    } else {
        toolchains.effective_armcc(pcc_hint).filter(|p| p.is_file())
    };
    if compiler_exe.is_none() {
        reasons.push(pinara_core::tr!(
            "engine.providers.ninja_compiler_missing",
            compiler = target.compiler.badge_label()
        ));
    }

    let armlink_exe = toolchains
        .effective_armlink_with_hint(is_ac6, pcc_hint)
        .filter(|p| p.is_file());
    if armlink_exe.is_none() {
        reasons.push(pinara_core::tr!(
            "engine.providers.ninja_tool_missing",
            tool = "Keil armlink"
        ));
    }

    let armasm_exe = toolchains
        .effective_armasm_with_hint(is_ac6, pcc_hint)
        .filter(|p| p.is_file());

    let pack_root = effective_cmsis_pack_root(toolchains);
    let (device_defines, pdsc_header_dirs) =
        resolve_cmsis_pack_device_compile_info_sync(pack_root.as_deref(), target);
    let mut pack_includes =
        resolve_cmsis_pack_include_dirs_sync(pack_root.as_deref(), project, target);
    for extra_dir in pdsc_header_dirs {
        let key = FilePathKey::from_path(&extra_dir);
        if !pack_includes
            .iter()
            .any(|existing| FilePathKey::from_path(existing) == key)
        {
            pack_includes.push(extra_dir);
        }
    }

    let resolved_files = target.resolved_files(&project.rte_files);
    let mut units = Vec::new();
    let mut extra_link_inputs_abs = Vec::new();

    for (idx, file) in resolved_files
        .iter()
        .filter(|f| f.included_in_build)
        .enumerate()
    {
        let src_abs = resolve_against_uvprojx(&uvprojx_dir, &file.path_from_uvprojx_dir);
        let ft = file.file_type.infer_from_path_if_unknown(&src_abs);

        if file.execute_only {
            reasons.push(pinara_core::tr!(
                "engine.providers.ninja_file_override",
                option = "Execute-Only (<useXO>)",
                file = file.file_name
            ));
            continue;
        }
        if file.ropi || file.rwpi {
            reasons.push(pinara_core::tr!(
                "engine.providers.ninja_file_override",
                option = "ROPI/RWPI (<Ropi>/<Rwpi>)",
                file = file.file_name
            ));
            continue;
        }
        if file.lto_enabled {
            reasons.push(pinara_core::tr!(
                "engine.providers.ninja_file_override",
                option = "LTO (<v6Lto>)",
                file = file.file_name
            ));
            continue;
        }
        if file.always_build {
            reasons.push(pinara_core::tr!(
                "engine.providers.ninja_file_override",
                option = "AlwaysBuild (<AlwaysBuild>1)",
                file = file.file_name
            ));
            continue;
        }
        if ft == KeilFileType::Custom
            || file
                .custom_argument
                .as_ref()
                .is_some_and(|s| !s.trim().is_empty())
        {
            reasons.push(pinara_core::tr!(
                "engine.providers.ninja_custom_command",
                file = file.file_name
            ));
            continue;
        }

        match ft {
            KeilFileType::CSource | KeilFileType::CppSource => {
                if !src_abs.is_file() {
                    reasons.push(pinara_core::tr!(
                        "engine.providers.ninja_no_source",
                        path = src_abs.display()
                    ));
                    continue;
                }
                let is_cpp = ft == KeilFileType::CppSource;
                let flags_res = if is_ac6 {
                    build_ac6_compile_flags(
                        target,
                        file,
                        is_cpp,
                        &uvprojx_dir,
                        &pack_includes,
                        &device_defines,
                    )
                } else {
                    build_ac5_compile_flags(
                        target,
                        file,
                        is_cpp,
                        armcc_cpu.unwrap_or("Cortex-M4"),
                        &uvprojx_dir,
                        &pack_includes,
                        &device_defines,
                    )
                };
                match flags_res {
                    Ok(flags) => {
                        units.push(NinjaCompileUnit {
                            rule: if is_cpp {
                                NinjaUnitRule::CompileCpp
                            } else {
                                NinjaUnitRule::CompileC
                            },
                            object_rel: format!("obj/{idx:04}_{}.o", sanitize_stem(&src_abs)),
                            source_abs: src_abs,
                            flags,
                        });
                    }
                    Err(reason) => {
                        reasons.push(reason);
                    }
                }
            }
            KeilFileType::AsmSource => {
                if !src_abs.is_file() {
                    reasons.push(pinara_core::tr!(
                        "engine.providers.ninja_no_assembly",
                        path = src_abs.display()
                    ));
                    continue;
                }
                if is_ac6 && file.use_clang_assembler {
                    match build_ac6_asm_flags(target, file, &uvprojx_dir, &pack_includes) {
                        Ok(flags) => {
                            units.push(NinjaCompileUnit {
                                rule: NinjaUnitRule::AssembleWithCompiler,
                                object_rel: format!("obj/{idx:04}_{}.o", sanitize_stem(&src_abs)),
                                source_abs: src_abs,
                                flags,
                            });
                        }
                        Err(reason) => {
                            reasons.push(reason);
                        }
                    }
                } else if armasm_exe.is_some() && armlink_cpu.is_some() {
                    match build_armasm_flags(
                        target,
                        file,
                        armlink_cpu.unwrap_or("Cortex-M4"),
                        &uvprojx_dir,
                    ) {
                        Ok(flags) => {
                            units.push(NinjaCompileUnit {
                                rule: NinjaUnitRule::AssembleWithArmasm,
                                object_rel: format!("obj/{idx:04}_{}.o", sanitize_stem(&src_abs)),
                                source_abs: src_abs,
                                flags,
                            });
                        }
                        Err(reason) => {
                            reasons.push(reason);
                        }
                    }
                } else {
                    reasons.push(pinara_core::tr!(
                        "engine.providers.ninja_no_armasm",
                        file = file.file_name
                    ));
                }
            }
            KeilFileType::Object | KeilFileType::Library => {
                if !src_abs.is_file() {
                    reasons.push(pinara_core::tr!(
                        "engine.providers.ninja_no_object",
                        path = src_abs.display()
                    ));
                    continue;
                }
                extra_link_inputs_abs.push(src_abs);
            }
            KeilFileType::Header | KeilFileType::ImageOrText => {}
            KeilFileType::Custom => unreachable!(),
            KeilFileType::Unknown(code) => {
                reasons.push(pinara_core::tr!(
                    "engine.providers.ninja_unknown_type",
                    code = code,
                    file = file.file_name
                ));
            }
        }
    }

    if units.is_empty() && extra_link_inputs_abs.is_empty() {
        reasons.push(pinara_core::tr!("engine.providers.ninja_empty").to_string());
    }

    let link_flags = if let (Some(cpu_str), Some(sct_path)) = (armlink_cpu, scatter_abs.as_deref())
    {
        match build_armlink_flags(target, cpu_str, sct_path, &uvprojx_dir) {
            Ok(flags) => flags,
            Err(reason) => {
                reasons.push(reason);
                Vec::new()
            }
        }
    } else {
        Vec::new()
    };

    if !reasons.is_empty() {
        return KeilNinjaAdmission::FallbackToUv4 { reasons };
    }

    let output_filename = target
        .artifact_path_from_uvprojx
        .file_name()
        .map(|f| f.to_string_lossy().into_owned())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format!("{}.axf", sanitize_stem(Path::new(&target.target_name))));
    let output_axf_rel = format!("out/{output_filename}");
    let output_axf_abs = ninja_dir.join("out").join(&output_filename);
    let scatter_path_abs = scatter_abs.expect("checked above");

    KeilNinjaAdmission::Admitted(Box::new(KeilNinjaPlan {
        target_identity: identity,
        uvprojx_dir,
        build_ninja_path: ninja_dir.join("build.ninja"),
        ninja_dir,
        output_axf_rel,
        output_axf_abs,
        ninja_executable: ninja_exe.expect("checked above"),
        compiler_executable: compiler_exe.expect("checked above"),
        armasm_executable: armasm_exe,
        armlink_executable: armlink_exe.expect("checked above"),
        compiler_kind: target.compiler,
        scatter_path_abs,
        generated_scatter,
        units,
        extra_link_inputs_abs,
        link_flags,
    }))
}

/// Materializes `<workspace>/.pinara/derived/<slug>/ninja/build.ninja` (and optional `derived_target.sct`)
/// isolated completely from Keil µVision's `Objects/` directory (`B2-06`).
pub fn generate_keil_build_ninja(plan: &KeilNinjaPlan) -> Result<PathBuf, PinaraError> {
    std::fs::create_dir_all(plan.ninja_dir.join("obj")).map_err(|source| PinaraError::FileIo {
        path: plan.ninja_dir.clone(),
        source,
    })?;
    std::fs::create_dir_all(plan.ninja_dir.join("out")).map_err(|source| PinaraError::FileIo {
        path: plan.ninja_dir.clone(),
        source,
    })?;

    if let Some((sct_path, sct_body)) = &plan.generated_scatter {
        let unchanged = std::fs::read(sct_path)
            .ok()
            .is_some_and(|existing| existing == sct_body.as_bytes());
        if !unchanged {
            std::fs::write(sct_path, sct_body.as_bytes()).map_err(|source| {
                PinaraError::FileIo {
                    path: sct_path.clone(),
                    source,
                }
            })?;
        }
    }

    let mut out = String::with_capacity(4096);
    out.push_str("# Auto-generated by Pinara v0.2 (B2-06 Keil Derived Ninja)\n");
    out.push_str("ninja_required_version = 1.5\n\n");

    out.push_str(&format!(
        "cc_bin = {}\n",
        escape_ninja_var_value(&plan.compiler_executable.to_string_lossy())
    ));
    if let Some(asm_bin) = &plan.armasm_executable {
        out.push_str(&format!(
            "asm_bin = {}\n",
            escape_ninja_var_value(&asm_bin.to_string_lossy())
        ));
    }
    out.push_str(&format!(
        "link_bin = {}\n\n",
        escape_ninja_var_value(&plan.armlink_executable.to_string_lossy())
    ));

    // Note: Windows `ninja.exe` automatically quotes `$in` and `$out` when paths contain spaces;
    // wrapping `$in` / `$out` in explicit quotes causes `""path with space""` double-quoting failures.
    match plan.compiler_kind {
        KeilCompilerKind::Ac6 => {
            out.push_str("rule cc\n");
            out.push_str("  depfile = $out.d\n");
            out.push_str("  deps = gcc\n");
            out.push_str("  command = \"$cc_bin\" $cflags -MD -MF \"$out.d\" -c $in -o $out\n");
            out.push_str("  description = AC6 $out\n\n");
        }
        KeilCompilerKind::Ac5 => {
            out.push_str("rule cc\n");
            out.push_str("  depfile = $out.d\n");
            out.push_str("  deps = gcc\n");
            out.push_str(
                "  command = \"$cc_bin\" $cflags --depend_format=unix_escaped --depend=\"$out.d\" -c $in -o $out\n",
            );
            out.push_str("  description = AC5 $out\n\n");
        }
    }

    if plan.armasm_executable.is_some() {
        out.push_str("rule asm\n");
        out.push_str("  depfile = $out.d\n");
        out.push_str("  deps = gcc\n");
        out.push_str(
            "  command = \"$asm_bin\" $asflags --depend_format=unix_escaped --depend=\"$out.d\" $in -o $out\n",
        );
        out.push_str("  description = ARMASM $out\n\n");
    }

    out.push_str("rule link\n");
    out.push_str("  command = \"$link_bin\" $ldflags $in -o $out\n");
    out.push_str("  description = ARMLINK $out\n\n");

    let mut link_inputs_ninja =
        Vec::with_capacity(plan.units.len() + plan.extra_link_inputs_abs.len());

    for unit in &plan.units {
        let escaped_out = escape_ninja_build_path(&unit.object_rel);
        let src_norm = unit.source_abs.to_string_lossy().replace('\\', "/");
        let escaped_in = escape_ninja_build_path(&src_norm);
        let joined_flags = format_shell_args_for_ninja(&unit.flags);

        match unit.rule {
            NinjaUnitRule::CompileC
            | NinjaUnitRule::CompileCpp
            | NinjaUnitRule::AssembleWithCompiler => {
                out.push_str(&format!("build {escaped_out}: cc {escaped_in}\n"));
                out.push_str(&format!("  cflags = {joined_flags}\n"));
            }
            NinjaUnitRule::AssembleWithArmasm => {
                out.push_str(&format!("build {escaped_out}: asm {escaped_in}\n"));
                out.push_str(&format!("  asflags = {joined_flags}\n"));
            }
        }
        link_inputs_ninja.push(escaped_out);
    }

    for extra in &plan.extra_link_inputs_abs {
        let norm = extra.to_string_lossy().replace('\\', "/");
        link_inputs_ninja.push(escape_ninja_build_path(&norm));
    }

    let escaped_axf = escape_ninja_build_path(&plan.output_axf_rel);
    let sct_norm = plan.scatter_path_abs.to_string_lossy().replace('\\', "/");
    let escaped_sct = escape_ninja_build_path(&sct_norm);
    let joined_ldflags = format_shell_args_for_ninja(&plan.link_flags);
    out.push_str(&format!(
        "\nbuild {escaped_axf}: link {} | {escaped_sct}\n",
        link_inputs_ninja.join(" ")
    ));
    out.push_str(&format!("  ldflags = {joined_ldflags}\n"));
    out.push_str(&format!("\ndefault {escaped_axf}\n"));

    let ninja_unchanged = std::fs::read(&plan.build_ninja_path)
        .ok()
        .is_some_and(|existing| existing == out.as_bytes());
    if !ninja_unchanged {
        std::fs::write(&plan.build_ninja_path, out.as_bytes()).map_err(|source| {
            PinaraError::FileIo {
                path: plan.build_ninja_path.clone(),
                source,
            }
        })?;
    }
    Ok(plan.build_ninja_path.clone())
}

/// Runs the `B2-06` Keil Derived Ninja pipeline:
/// - Performs static pre-flight admission *before* starting Ninja;
/// - If pre-flight admission fails, explicitly logs reasons and routes to `UV4 -b` before Ninja starts;
/// - Once Ninja is admitted and started, **NEVER** silently falls back or re-runs `UV4 -b` on failure (Red Line #8).
pub async fn run_keil_derived_ninja_pipeline(
    request: KeilBuildRequest,
    lock_registry: BuildDirLockRegistry,
    cancel: CancelToken,
    event_tx: mpsc::UnboundedSender<BuildEvent>,
    log_tx: mpsc::Sender<BuildLogBatch>,
) -> BuildRunOutcome {
    let clean_ws = strip_windows_verbatim_prefix(&request.workspace_root);
    let identity =
        BuildTargetIdentity::for_keil(&request.project.project_file, &request.target.target_name);
    let started_wall_ms = current_unix_ms();
    let started_mono = Instant::now();

    if !request.trust_state.is_trusted() {
        let _ = event_tx.send(BuildEvent::PhaseChanged(BuildStage::Preflight));
        let headline = pinara_core::tr!("engine.providers.err_workspace_untrusted").to_string();
        let outcome = make_keil_failure(
            &request,
            identity,
            derived_target_dir(
                &clean_ws,
                &BuildTargetIdentity::for_keil(
                    &request.project.project_file,
                    &request.target.target_name,
                ),
            ),
            BuildFailureKind::ConfigureFailed,
            headline,
            started_wall_ms,
            started_mono,
            String::new(),
            None,
            None,
            DiagnosticCollection::default(),
            0,
        );
        let _ = event_tx.send(BuildEvent::Finished(Box::new(outcome.clone())));
        return outcome;
    }

    let request = match refresh_keil_request_from_disk(&request).await {
        Ok(refreshed) => refreshed,
        Err(headline) => {
            let _ = event_tx.send(BuildEvent::PhaseChanged(BuildStage::Preflight));
            let _ = log_tx.try_send(BuildLogBatch {
                chunks: vec![BuildLogChunk {
                    stage: BuildStage::Preflight,
                    stream: BuildLogStream::System,
                    text_lossy: headline.clone(),
                    timestamp_ms: current_unix_ms(),
                }],
                dropped_chunks: 0,
            });
            let outcome = make_keil_failure(
                &request,
                identity.clone(),
                derived_target_dir(&clean_ws, &identity),
                BuildFailureKind::ConfigureFailed,
                headline,
                started_wall_ms,
                started_mono,
                String::new(),
                None,
                None,
                DiagnosticCollection::default(),
                0,
            );
            let _ = event_tx.send(BuildEvent::Finished(Box::new(outcome.clone())));
            return outcome;
        }
    };
    let identity =
        BuildTargetIdentity::for_keil(&request.project.project_file, &request.target.target_name);

    // Static pre-flight admission BEFORE starting Ninja
    let ws_for_admit = clean_ws.clone();
    let proj_for_admit = request.project.clone();
    let tgt_for_admit = request.target.clone();
    let tc_for_admit = request.toolchains.clone();
    let admission = tokio::task::spawn_blocking(move || {
        evaluate_keil_ninja_admission(
            &ws_for_admit,
            &proj_for_admit,
            &tgt_for_admit,
            &tc_for_admit,
        )
    })
    .await
    .unwrap_or_else(|e| KeilNinjaAdmission::FallbackToUv4 {
        reasons: vec![e.to_string()],
    });

    let plan = match admission {
        KeilNinjaAdmission::Admitted(plan) => *plan,
        KeilNinjaAdmission::FallbackToUv4 { reasons } => {
            let reason_text = reasons.join("; ");
            let has_uv4 = request
                .toolchains
                .uv4_executable
                .as_ref()
                .is_some_and(|p| p.is_file());
            if has_uv4 {
                let _ = log_tx.try_send(BuildLogBatch {
                    chunks: vec![BuildLogChunk {
                        stage: BuildStage::Preflight,
                        stream: BuildLogStream::System,
                        text_lossy: pinara_core::tr!(
                            "engine.providers.ninja_admission_fallback",
                            target = &request.target.target_name,
                            reasons = &reason_text
                        ),
                        timestamp_ms: current_unix_ms(),
                    }],
                    dropped_chunks: 0,
                });
                return run_keil_uv4_pipeline(request, lock_registry, cancel, event_tx, log_tx)
                    .await;
            }

            let headline = pinara_core::tr!(
                "engine.providers.ninja_admission_failed_no_uv4",
                reasons = &reason_text
            );
            let _ = log_tx.try_send(BuildLogBatch {
                chunks: vec![BuildLogChunk {
                    stage: BuildStage::Preflight,
                    stream: BuildLogStream::System,
                    text_lossy: headline.clone(),
                    timestamp_ms: current_unix_ms(),
                }],
                dropped_chunks: 0,
            });
            let outcome = make_keil_failure(
                &request,
                identity,
                derived_target_dir(
                    &clean_ws,
                    &BuildTargetIdentity::for_keil(
                        &request.project.project_file,
                        &request.target.target_name,
                    ),
                ),
                BuildFailureKind::ConfigureFailed,
                headline,
                started_wall_ms,
                started_mono,
                String::new(),
                None,
                None,
                DiagnosticCollection::default(),
                0,
            );
            let _ = event_tx.send(BuildEvent::Finished(Box::new(outcome.clone())));
            return outcome;
        }
    };

    // Once admitted, execute strictly via Ninja — NEVER fallback to UV4 after this point (Red Line #8)!
    let outcome = run_admitted_keil_ninja_inner(
        &request,
        plan,
        identity,
        started_wall_ms,
        started_mono,
        lock_registry,
        cancel,
        &event_tx,
        log_tx,
    )
    .await;
    let _ = event_tx.send(BuildEvent::Finished(Box::new(outcome.clone())));
    outcome
}

#[allow(clippy::too_many_arguments)]
async fn run_admitted_keil_ninja_inner(
    request: &KeilBuildRequest,
    plan: KeilNinjaPlan,
    identity: BuildTargetIdentity,
    started_wall_ms: u64,
    started_mono: Instant,
    lock_registry: BuildDirLockRegistry,
    cancel: CancelToken,
    event_tx: &mpsc::UnboundedSender<BuildEvent>,
    log_tx: mpsc::Sender<BuildLogBatch>,
) -> BuildRunOutcome {
    let _ = event_tx.send(BuildEvent::PhaseChanged(BuildStage::Preflight));
    let _guard = match lock_registry.try_acquire(
        &plan.ninja_dir,
        request.task_id,
        format!(
            "Keil-Ninja {} ({})",
            request.action.label(),
            request.target.target_name
        ),
    ) {
        Ok(g) => g,
        Err(PinaraError::BuildDirBusy {
            active_task_id,
            active_operation,
            ..
        }) => {
            let headline = pinara_core::tr!(
                "engine.cmake.build_dir_busy",
                build_dir = plan.ninja_dir.display(),
                task_id = active_task_id,
                operation = active_operation
            );
            return make_keil_failure(
                request,
                identity,
                plan.ninja_dir,
                BuildFailureKind::BuildDirBusy,
                headline,
                started_wall_ms,
                started_mono,
                String::new(),
                None,
                None,
                DiagnosticCollection::default(),
                0,
            );
        }
        Err(err) => {
            return make_keil_failure(
                request,
                identity,
                plan.ninja_dir,
                BuildFailureKind::ConfigureFailed,
                err.to_string(),
                started_wall_ms,
                started_mono,
                String::new(),
                None,
                None,
                DiagnosticCollection::default(),
                0,
            );
        }
    };

    if cancel.is_cancelled() {
        return make_keil_outcome(
            request,
            identity,
            plan.ninja_dir,
            BuildStatus::Cancelled {
                stage: BuildStage::Preflight,
            },
            started_wall_ms,
            started_mono,
            String::new(),
            None,
            0,
        );
    }

    if request.action.clean_first() {
        for name in ["obj", "out"] {
            let path = plan.ninja_dir.join(name);
            if let Err(source) = tokio::fs::remove_dir_all(&path).await
                && source.kind() != std::io::ErrorKind::NotFound
            {
                return make_keil_failure(
                    request,
                    identity,
                    plan.ninja_dir,
                    BuildFailureKind::ConfigureFailed,
                    PinaraError::FileIo { path, source }.to_string(),
                    started_wall_ms,
                    started_mono,
                    String::new(),
                    None,
                    None,
                    DiagnosticCollection::default(),
                    0,
                );
            }
        }
    }

    let plan_for_write = plan.clone();
    let gen_res = tokio::task::spawn_blocking(move || generate_keil_build_ninja(&plan_for_write))
        .await
        .map_err(|e| e.to_string())
        .and_then(|r| r.map_err(|e| e.to_string()));
    if let Err(err_msg) = gen_res {
        return make_keil_failure(
            request,
            identity,
            plan.ninja_dir,
            BuildFailureKind::ConfigureFailed,
            err_msg,
            started_wall_ms,
            started_mono,
            String::new(),
            None,
            None,
            DiagnosticCollection::default(),
            0,
        );
    }

    let pre_build_mtime: Option<SystemTime> = std::fs::metadata(&plan.output_axf_abs)
        .ok()
        .and_then(|m| m.modified().ok());
    let pre_build_flash_img = crate::cmake::build::inspect_pre_build_flash_image(
        request.flash_config.as_ref(),
        &strip_windows_verbatim_prefix(&request.workspace_root),
        &plan.ninja_dir,
        cancel.clone(),
        started_mono.checked_add(request.build_timeout),
    )
    .await;

    let _ = event_tx.send(BuildEvent::PhaseChanged(BuildStage::Build));
    let jobs = request.parallel_jobs.max(1).to_string();
    let args = vec![
        OsString::from("-C"),
        plan.ninja_dir.as_os_str().to_os_string(),
        OsString::from("-j"),
        OsString::from(&jobs),
    ];
    let cmd_display = format!(
        "\"{}\" -C \"{}\" -j {}",
        plan.ninja_executable.display(),
        plan.ninja_dir.display(),
        jobs
    );

    let _ = log_tx.try_send(BuildLogBatch {
        chunks: vec![BuildLogChunk {
            stage: BuildStage::Build,
            stream: BuildLogStream::System,
            text_lossy: pinara_core::tr!(
                "engine.providers.ninja_log_start",
                task_id = request.task_id.0,
                ninja_file = plan.build_ninja_path.display(),
                cmd = &cmd_display
            ),
            timestamp_ms: current_unix_ms(),
        }],
        dropped_chunks: 0,
    });

    let mut proc_req = ProcessRequest::new(
        request.task_id,
        plan.ninja_executable.clone(),
        plan.ninja_dir.clone(),
    )
    .args(args)
    .timeout(Some(request.build_timeout));
    proc_req.workspace_id = request.workspace_id;
    proc_req.workspace_epoch = request.workspace_epoch;
    let (proc_res, mut total_dropped_chunks) = run_process_with_batched_logs(
        proc_req,
        BuildStage::Build,
        request.log_batch_interval,
        cancel.clone(),
        log_tx.clone(),
        0,
    )
    .await;

    let hint = match plan.compiler_kind {
        KeilCompilerKind::Ac5 => DiagnosticToolchainHint::KeilAc5,
        KeilCompilerKind::Ac6 => DiagnosticToolchainHint::KeilAc6,
    };

    match proc_res.status {
        ProcessExitStatus::Cancelled => {
            return make_keil_outcome(
                request,
                identity,
                plan.ninja_dir,
                BuildStatus::Cancelled {
                    stage: BuildStage::Build,
                },
                started_wall_ms,
                started_mono,
                cmd_display,
                Some(proc_res),
                total_dropped_chunks,
            );
        }
        ProcessExitStatus::TimedOut => {
            return make_keil_outcome(
                request,
                identity,
                plan.ninja_dir,
                BuildStatus::TimedOut {
                    stage: BuildStage::Build,
                },
                started_wall_ms,
                started_mono,
                cmd_display,
                Some(proc_res),
                total_dropped_chunks,
            );
        }
        ProcessExitStatus::SpawnFailed(ref msg) => {
            let headline = pinara_core::tr!(
                "core.build.classify_spawn_failed",
                stage = BuildStage::Build.label(),
                err = msg
            );
            return make_keil_failure(
                request,
                identity,
                plan.ninja_dir,
                BuildFailureKind::SpawnFailed,
                headline,
                started_wall_ms,
                started_mono,
                cmd_display,
                None,
                Some(proc_res),
                DiagnosticCollection::default(),
                total_dropped_chunks,
            );
        }
        ProcessExitStatus::Terminated => {
            let diagnostics = extract_keil_or_make_diagnostics(
                strip_windows_verbatim_prefix(&request.workspace_root),
                plan.uvprojx_dir.clone(),
                plan.ninja_dir.clone(),
                &proc_res.stdout,
                &proc_res.stderr,
                true,
                hint,
            )
            .await;
            let headline = pinara_core::tr!(
                "core.build.classify_terminated",
                stage = BuildStage::Build.label()
            );
            return make_keil_failure(
                request,
                identity,
                plan.ninja_dir,
                BuildFailureKind::CompileFailed,
                headline,
                started_wall_ms,
                started_mono,
                cmd_display,
                None,
                Some(proc_res),
                diagnostics,
                total_dropped_chunks,
            );
        }
        ProcessExitStatus::Exited(code) if code != 0 => {
            let diagnostics = extract_keil_or_make_diagnostics(
                strip_windows_verbatim_prefix(&request.workspace_root),
                plan.uvprojx_dir.clone(),
                plan.ninja_dir.clone(),
                &proc_res.stdout,
                &proc_res.stderr,
                true,
                hint,
            )
            .await;
            let detail = first_diagnostic_or_tail(&diagnostics, &proc_res.stdout, &proc_res.stderr);
            let has_link_err = diagnostics.items.iter().any(|d| {
                d.phase == pinara_core::DiagnosticPhase::Link
                    && d.severity == DiagnosticSeverity::Error
            });
            let headline = pinara_core::tr!(
                "engine.providers.ninja_failed_headline",
                code = code,
                detail = detail
            );
            let _ = log_tx.try_send(BuildLogBatch {
                chunks: vec![BuildLogChunk {
                    stage: BuildStage::Build,
                    stream: BuildLogStream::System,
                    text_lossy: headline.clone(),
                    timestamp_ms: current_unix_ms(),
                }],
                dropped_chunks: 0,
            });
            return make_keil_failure(
                request,
                identity,
                plan.ninja_dir,
                if has_link_err {
                    BuildFailureKind::LinkFailed
                } else {
                    BuildFailureKind::CompileFailed
                },
                headline,
                started_wall_ms,
                started_mono,
                cmd_display,
                Some(code),
                Some(proc_res),
                diagnostics,
                total_dropped_chunks,
            );
        }
        ProcessExitStatus::Exited(_) => {}
    }

    let diagnostics = extract_keil_or_make_diagnostics(
        strip_windows_verbatim_prefix(&request.workspace_root),
        plan.uvprojx_dir,
        plan.ninja_dir.clone(),
        &proc_res.stdout,
        &proc_res.stderr,
        false,
        hint,
    )
    .await;
    let has_warnings = diagnostics.warning_count() > 0;

    finalize_keil_artifact_and_summary(
        request,
        identity,
        plan.ninja_dir,
        plan.output_axf_abs,
        pre_build_mtime,
        pre_build_flash_img,
        has_warnings,
        Some(0),
        started_wall_ms,
        started_mono,
        cmd_display,
        proc_res,
        diagnostics,
        cancel,
        &mut total_dropped_chunks,
        event_tx,
        &log_tx,
    )
    .await
}

fn map_cpu_for_armlink(cpu: &KeilCpuSummary) -> Option<&'static str> {
    match &cpu.core {
        KeilCoreKind::CortexM0 => Some("Cortex-M0"),
        KeilCoreKind::CortexM0Plus => Some("Cortex-M0+"),
        KeilCoreKind::CortexM3 => Some("Cortex-M3"),
        KeilCoreKind::CortexM4 => match cpu.fpu {
            KeilFpuKind::None => Some("Cortex-M4"),
            KeilFpuKind::SinglePrecision | KeilFpuKind::DoublePrecision => Some("Cortex-M4.fp.sp"),
        },
        KeilCoreKind::CortexM7 => match cpu.fpu {
            KeilFpuKind::None => Some("Cortex-M7"),
            KeilFpuKind::SinglePrecision => Some("Cortex-M7.fp.sp"),
            KeilFpuKind::DoublePrecision => Some("Cortex-M7.fp.dp"),
        },
        KeilCoreKind::CortexM23 => Some("Cortex-M23"),
        KeilCoreKind::CortexM33 => match cpu.fpu {
            KeilFpuKind::None => Some("Cortex-M33.no_fp"),
            KeilFpuKind::SinglePrecision | KeilFpuKind::DoublePrecision => Some("Cortex-M33"),
        },
        KeilCoreKind::CortexM55 => Some("Cortex-M55"),
        KeilCoreKind::CortexM85 => Some("Cortex-M85"),
        KeilCoreKind::Other(_) => None,
    }
}

fn map_cpu_for_armcc(cpu: &KeilCpuSummary) -> Option<&'static str> {
    match &cpu.core {
        KeilCoreKind::CortexM0 => Some("Cortex-M0"),
        KeilCoreKind::CortexM0Plus => Some("Cortex-M0+"),
        KeilCoreKind::CortexM3 => Some("Cortex-M3"),
        KeilCoreKind::CortexM4 => match cpu.fpu {
            KeilFpuKind::None => Some("Cortex-M4"),
            KeilFpuKind::SinglePrecision | KeilFpuKind::DoublePrecision => Some("Cortex-M4.fp"),
        },
        KeilCoreKind::CortexM7 => match cpu.fpu {
            KeilFpuKind::None => Some("Cortex-M7"),
            KeilFpuKind::SinglePrecision => Some("Cortex-M7.fp.sp"),
            KeilFpuKind::DoublePrecision => Some("Cortex-M7.fp.dp"),
        },
        KeilCoreKind::CortexM23
        | KeilCoreKind::CortexM33
        | KeilCoreKind::CortexM55
        | KeilCoreKind::CortexM85
        | KeilCoreKind::Other(_) => None,
    }
}

fn synthesize_default_scatter(cpu: &KeilCpuSummary) -> Option<String> {
    let irom = cpu.irom.filter(|m| m.size > 0)?;
    let iram = cpu.iram.filter(|m| m.size > 0)?;
    Some(format!(
        "LR_IROM1 0x{rom_base:08X} 0x{rom_size:08X} {{\n  ER_IROM1 0x{rom_base:08X} 0x{rom_size:08X} {{\n   *.o (RESET, +First)\n   *(InRoot$$Sections)\n   .ANY (+RO)\n   .ANY (+XO)\n  }}\n  RW_IRAM1 0x{ram_base:08X} 0x{ram_size:08X} {{\n   .ANY (+RW +ZI)\n  }}\n}}\n",
        rom_base = irom.start,
        rom_size = irom.size,
        ram_base = iram.start,
        ram_size = iram.size,
    ))
}

fn map_keil_cpu_to_armclang_flags(cpu: &KeilCpuSummary) -> Vec<String> {
    let mut flags = vec!["--target=arm-arm-none-eabi".to_string()];
    match &cpu.core {
        KeilCoreKind::CortexM0 => {
            flags.push("-mcpu=cortex-m0".to_string());
        }
        KeilCoreKind::CortexM0Plus => {
            flags.push("-mcpu=cortex-m0plus".to_string());
        }
        KeilCoreKind::CortexM3 => {
            flags.push("-mcpu=cortex-m3".to_string());
        }
        KeilCoreKind::CortexM4 => {
            flags.push("-mcpu=cortex-m4".to_string());
            match cpu.fpu {
                KeilFpuKind::None => {
                    flags.push("-mfpu=none".to_string());
                    flags.push("-mfloat-abi=soft".to_string());
                }
                KeilFpuKind::SinglePrecision | KeilFpuKind::DoublePrecision => {
                    flags.push("-mfpu=fpv4-sp-d16".to_string());
                    flags.push("-mfloat-abi=hard".to_string());
                }
            }
        }
        KeilCoreKind::CortexM7 => {
            flags.push("-mcpu=cortex-m7".to_string());
            match cpu.fpu {
                KeilFpuKind::None => {
                    flags.push("-mfpu=none".to_string());
                    flags.push("-mfloat-abi=soft".to_string());
                }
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
            flags.push("-mcpu=cortex-m23".to_string());
        }
        KeilCoreKind::CortexM33 => {
            flags.push("-mcpu=cortex-m33".to_string());
            match cpu.fpu {
                KeilFpuKind::None => {
                    flags.push("-mfpu=none".to_string());
                    flags.push("-mfloat-abi=soft".to_string());
                }
                KeilFpuKind::SinglePrecision | KeilFpuKind::DoublePrecision => {
                    flags.push("-mfpu=fpv5-sp-d16".to_string());
                    flags.push("-mfloat-abi=hard".to_string());
                }
            }
        }
        KeilCoreKind::CortexM55 => {
            flags.push("-mcpu=cortex-m55".to_string());
        }
        KeilCoreKind::CortexM85 => {
            flags.push("-mcpu=cortex-m85".to_string());
        }
        KeilCoreKind::Other(_) => {
            flags.push("-mcpu=cortex-m3".to_string());
        }
    }
    if cpu.big_endian {
        flags.push("-mbig-endian".to_string());
    } else {
        flags.push("-mlittle-endian".to_string());
    }
    flags
}

fn push_implicit_device_defines(
    flags: &mut Vec<String>,
    device_defines: &[String],
    file: &KeilResolvedSourceFile,
) {
    for dev_def in device_defines {
        let dev_key = dev_def.split('=').next().unwrap_or(dev_def).trim();
        let already_set = file
            .defines
            .iter()
            .any(|d| d.split('=').next().unwrap_or(d).trim() == dev_key)
            || file.undefines.iter().any(|u| u.trim() == dev_key);
        if !dev_key.is_empty() && !already_set {
            flags.push(format!("-D{dev_def}"));
        }
    }
}

fn finish_compile_flags(
    mut flags: Vec<String>,
    target: &UvprojxTarget,
    file: &KeilResolvedSourceFile,
    uvprojx_dir: &Path,
    pack_includes: &[PathBuf],
    device_defines: &[String],
    context: &str,
) -> Result<Vec<String>, String> {
    if target.use_microlib {
        flags.push("-D__MICROLIB".to_string());
    }
    let search_inc_dirs: Vec<_> = file
        .include_paths
        .iter()
        .map(|inc| resolve_against_uvprojx(uvprojx_dir, inc))
        .chain(pack_includes.iter().cloned())
        .collect();
    for dir in &search_inc_dirs {
        flags.push("-I".to_string());
        flags.push(dir.to_string_lossy().replace('\\', "/"));
    }
    push_implicit_device_defines(&mut flags, device_defines, file);
    for def in &file.defines {
        flags.push(format!("-D{def}"));
    }
    for undef in &file.undefines {
        flags.push(format!("-U{undef}"));
    }
    let mapped_misc = map_and_validate_keil_misc_flags(
        &file.misc_controls,
        uvprojx_dir,
        &search_inc_dirs,
        &pinara_core::tr!(
            "engine.providers.ninja_misc_context",
            tool = context,
            file = file.file_name
        ),
        false,
    )?;
    flags.extend(mapped_misc);
    Ok(flags)
}

fn build_ac6_compile_flags(
    target: &UvprojxTarget,
    file: &KeilResolvedSourceFile,
    is_cpp: bool,
    uvprojx_dir: &Path,
    pack_includes: &[PathBuf],
    device_defines: &[String],
) -> Result<Vec<String>, String> {
    let mut flags = map_keil_cpu_to_armclang_flags(&target.cpu);
    if is_cpp {
        flags.push("-xc++".to_string());
        flags.push(
            match file.v6_lang_p {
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
            }
            .to_string(),
        );
        flags.push("-fno-exceptions".to_string());
    } else {
        flags.push("-xc".to_string());
        let std_flag = match file.v6_lang {
            1 => "-std=c90",
            2 => "-std=gnu90",
            3 => "-std=c99",
            4 => "-std=gnu99",
            5 => "-std=c11",
            6 => "-std=gnu11",
            _ => {
                if file.c99 {
                    if file.gnu { "-std=gnu99" } else { "-std=c99" }
                } else {
                    "-std=gnu11"
                }
            }
        };
        flags.push(std_flag.to_string());
    }
    flags.push(if file.v6_rtti { "-frtti" } else { "-fno-rtti" }.to_string());
    flags.push(
        if file.plain_char_signed {
            "-fsigned-char"
        } else {
            "-funsigned-char"
        }
        .to_string(),
    );
    flags.push(
        if file.short_enums {
            "-fshort-enums"
        } else {
            "-fno-short-enums"
        }
        .to_string(),
    );
    flags.push(
        if file.short_wchar {
            "-fshort-wchar"
        } else {
            "-fno-short-wchar"
        }
        .to_string(),
    );
    if target.debug_info_enabled {
        flags.push("-gdwarf-4".to_string());
    }
    flags.push(
        match file.optim {
            0 | 1 => "-O0",
            2 => "-O1",
            3 => "-O2",
            4 => "-O3",
            5 => "-Ofast",
            6 => "-Os",
            _ => "-Oz",
        }
        .to_string(),
    );
    if file.one_elf_section_per_func {
        // Match µVision `<OneElfS>1`: only `-ffunction-sections` (never `-fdata-sections`).
        flags.push("-ffunction-sections".to_string());
    }
    finish_compile_flags(
        flags,
        target,
        file,
        uvprojx_dir,
        pack_includes,
        device_defines,
        "C/C++",
    )
}

fn build_ac6_asm_flags(
    target: &UvprojxTarget,
    file: &KeilResolvedSourceFile,
    uvprojx_dir: &Path,
    pack_includes: &[PathBuf],
) -> Result<Vec<String>, String> {
    let mut flags = map_keil_cpu_to_armclang_flags(&target.cpu);
    flags.push("-masm=auto".to_string());
    if target.debug_info_enabled {
        flags.push("-gdwarf-4".to_string());
    }
    if target.use_microlib && !file.asm_undefines.iter().any(|u| u.trim() == "__MICROLIB") {
        flags.push("-D__MICROLIB".to_string());
    }
    for def in &file.asm_defines {
        flags.push(format!("-D{def}"));
    }
    for undef in &file.asm_undefines {
        flags.push(format!("-U{undef}"));
    }
    let mut search_inc_dirs =
        Vec::with_capacity(file.asm_include_paths.len() + pack_includes.len());
    for inc in &file.asm_include_paths {
        let abs = resolve_against_uvprojx(uvprojx_dir, inc);
        flags.push("-I".to_string());
        flags.push(abs.to_string_lossy().replace('\\', "/"));
        search_inc_dirs.push(abs);
    }
    for pack_inc in pack_includes {
        flags.push("-I".to_string());
        flags.push(pack_inc.to_string_lossy().replace('\\', "/"));
        search_inc_dirs.push(pack_inc.clone());
    }
    let mapped_misc = map_and_validate_keil_misc_flags(
        &file.asm_misc_controls,
        uvprojx_dir,
        &search_inc_dirs,
        &pinara_core::tr!(
            "engine.providers.ninja_misc_context",
            tool = "ASM",
            file = file.file_name
        ),
        false,
    )?;
    flags.extend(mapped_misc);
    Ok(flags)
}

fn build_ac5_compile_flags(
    target: &UvprojxTarget,
    file: &KeilResolvedSourceFile,
    is_cpp: bool,
    armcc_cpu: &str,
    uvprojx_dir: &Path,
    pack_includes: &[PathBuf],
    device_defines: &[String],
) -> Result<Vec<String>, String> {
    let opt_level = match file.optim {
        0 | 1 => 0,
        2 => 1,
        3 => 2,
        _ => 3,
    };
    let mut flags = Vec::with_capacity(24);
    if is_cpp {
        flags.push("--cpp".to_string());
    } else if file.c99 {
        flags.push("--c99".to_string());
    }
    if file.gnu {
        flags.push("--gnu".to_string());
    }
    flags.push(format!("--cpu={armcc_cpu}"));
    if target.debug_info_enabled {
        flags.push("-g".to_string());
    }
    flags.push(format!("-O{opt_level}"));
    if file.o_time {
        flags.push("-Otime".to_string());
    }
    if file.strict {
        flags.push("--strict".to_string());
    }
    if file.plain_char_signed {
        flags.push("--signed_chars".to_string());
    }
    if !file.short_enums {
        flags.push("--enum_is_int".to_string());
    }
    flags.push("--apcs=interwork".to_string());
    if file.one_elf_section_per_func {
        flags.push("--split_sections".to_string());
    }
    finish_compile_flags(
        flags,
        target,
        file,
        uvprojx_dir,
        pack_includes,
        device_defines,
        "AC5",
    )
}

fn build_armasm_flags(
    target: &UvprojxTarget,
    file: &KeilResolvedSourceFile,
    armlink_cpu: &str,
    uvprojx_dir: &Path,
) -> Result<Vec<String>, String> {
    if file
        .asm_undefines
        .iter()
        .any(|u| !u.trim().is_empty() && u.trim() != "__MICROLIB")
    {
        return Err(pinara_core::tr!(
            "engine.providers.ninja_armasm_undefine",
            file = file.file_name
        ));
    }
    let mut flags = vec![
        format!("--cpu={armlink_cpu}"),
        "--apcs=interwork".to_string(),
    ];
    if target.debug_info_enabled {
        flags.push("-g".to_string());
    }
    if target.use_microlib && !file.asm_undefines.iter().any(|u| u.trim() == "__MICROLIB") {
        flags.push("--pd".to_string());
        flags.push("__MICROLIB SETA 1".to_string());
    }
    for def in &file.asm_defines {
        let (k, v) = def.split_once('=').unwrap_or((def.as_str(), "1"));
        flags.push("--pd".to_string());
        flags.push(format!("{} SETA {}", k.trim(), v.trim()));
    }
    let mut search_inc_dirs = Vec::with_capacity(file.asm_include_paths.len());
    for inc in &file.asm_include_paths {
        let abs = resolve_against_uvprojx(uvprojx_dir, inc);
        flags.push("-I".to_string());
        flags.push(abs.to_string_lossy().replace('\\', "/"));
        search_inc_dirs.push(abs);
    }
    let mapped_misc = map_and_validate_keil_misc_flags(
        &file.asm_misc_controls,
        uvprojx_dir,
        &search_inc_dirs,
        &pinara_core::tr!(
            "engine.providers.ninja_misc_context",
            tool = "armasm",
            file = file.file_name
        ),
        false,
    )?;
    flags.extend(mapped_misc);
    Ok(flags)
}

fn build_armlink_flags(
    target: &UvprojxTarget,
    armlink_cpu: &str,
    scatter_abs: &Path,
    uvprojx_dir: &Path,
) -> Result<Vec<String>, String> {
    let mut flags = vec![format!("--cpu={armlink_cpu}")];
    if target.use_microlib {
        flags.push("--library_type=microlib".to_string());
    }
    if target.no_stdlib {
        flags.push("--noscanlib".to_string());
    }
    flags.extend([
        "--strict".to_string(),
        "--scatter".to_string(),
        scatter_abs.to_string_lossy().replace('\\', "/"),
    ]);
    if !target.linker_disabled_warnings.is_empty() {
        flags.push(format!(
            "--diag_suppress={}",
            target.linker_disabled_warnings.join(",")
        ));
    }
    flags.extend([
        "--summary_stderr".to_string(),
        "--info".to_string(),
        "summarysizes".to_string(),
    ]);
    let mapped_misc = map_and_validate_keil_misc_flags(
        &target.linker_misc_controls,
        uvprojx_dir,
        &[],
        pinara_core::tr!("engine.providers.ninja_linker_misc"),
        true,
    )?;
    flags.extend(mapped_misc);
    Ok(flags)
}

/// Maps cwd-relative path options in Keil `<MiscControls>` / `<Misc>` against `uvprojx_dir`
/// (since `ninja.exe` executes from `.pinara/derived/<slug>/ninja`) and rejects unmapped
/// response-file / LTO / CMSE / path-bearing flags pre-flight before Ninja starts (`P2-4`).
fn map_and_validate_keil_misc_flags(
    raw_misc: &str,
    uvprojx_dir: &Path,
    search_include_dirs: &[PathBuf],
    context_label: &str,
    is_linker: bool,
) -> Result<Vec<String>, String> {
    let tokens = tokenize_command_flags(raw_misc);
    let mut out = Vec::with_capacity(tokens.len());
    let mut i = 0usize;

    let resolve_forced_include_file = |raw_file: &str| -> Result<String, String> {
        let trimmed = raw_file.trim().trim_matches('"');
        if trimmed.is_empty() {
            return Err(pinara_core::tr!(
                "engine.providers.ninja_include_empty",
                context = context_label
            ));
        }
        let p = Path::new(trimmed);
        if p.is_absolute() || pinara_core::starts_with_windows_drive(trimmed) {
            let norm = pinara_core::normalize_lexical_path(p);
            if norm.is_file() {
                return Ok(norm.to_string_lossy().replace('\\', "/"));
            }
            return Err(pinara_core::tr!(
                "engine.providers.ninja_include_missing",
                file = norm.display(),
                context = context_label
            ));
        }
        // Check `.uvprojx` directory and configured `-I` search directories
        let cand_uv = resolve_against_uvprojx(uvprojx_dir, p);
        if cand_uv.is_file() {
            return Ok(cand_uv.to_string_lossy().replace('\\', "/"));
        }
        for dir in search_include_dirs {
            let cand_inc = pinara_core::normalize_lexical_path(&dir.join(p));
            if cand_inc.is_file() {
                return Ok(cand_inc.to_string_lossy().replace('\\', "/"));
            }
        }
        Err(pinara_core::tr!(
            "engine.providers.ninja_relative_include",
            file = trimmed,
            context = context_label
        ))
    };

    let looks_like_unmapped_file_or_rel_path = |val: &str| -> bool {
        let v = val.trim().trim_matches('"');
        if v.is_empty() {
            return false;
        }
        if v.contains('/') || v.contains('\\') || v.contains("..") {
            return true;
        }
        let lower = v.to_ascii_lowercase();
        [
            ".h", ".hpp", ".inc", ".sct", ".ld", ".o", ".obj", ".lib", ".a", ".def", ".via",
            ".fed", ".txt", ".cfg",
        ]
        .iter()
        .any(|ext| lower.ends_with(ext))
    };

    while i < tokens.len() {
        let tok = tokens[i].as_str();
        let lower = tok.to_ascii_lowercase();

        // 1. Response / steering files (`@file`, `--via`) and unmapped build-model / output-redirecting flags
        if tok.starts_with('@')
            || lower == "--via"
            || lower.starts_with("--via=")
            || lower == "--feedback"
            || lower.starts_with("--feedback=")
            || lower == "--symdefs"
            || lower.starts_with("--symdefs=")
            || lower == "--edit"
            || lower.starts_with("--edit=")
            || lower == "--import_cmse_lib_out"
            || lower.starts_with("--import_cmse_lib_out=")
            || lower == "-mcmse"
            || lower == "--scatter"
            || lower.starts_with("--scatter=")
            || lower == "-flto"
            || lower.starts_with("-flto=")
            || lower == "--lto"
            || matches!(
                lower.as_str(),
                "-fropi"
                    | "-frwpi"
                    | "--ropi"
                    | "--rwpi"
                    | "--execute_only"
                    | "-mexecute-only"
                    | "-o"
                    | "--output"
                    | "-mf"
                    | "-md"
                    | "-mmd"
                    | "--depend"
                    | "--omf_browse"
                    | "--list_dir"
                    | "--asm_dir"
                    | "--obj_dir"
                    | "-xclang"
            )
            || lower.starts_with("--output=")
            || lower.starts_with("--depend=")
            || lower.starts_with("--omf_browse=")
            || lower.starts_with("--list=")
            || lower.starts_with("--map=")
            || lower.starts_with("--list_dir=")
            || lower.starts_with("--asm_dir=")
            || lower.starts_with("--obj_dir=")
            || lower.starts_with("-save-temps")
            || lower.starts_with("-fprofile")
            || lower.starts_with("-fcoverage")
            || lower.starts_with("-fplugin")
            || lower.starts_with("-wl,")
            || lower.starts_with("-wa,")
        {
            return Err(pinara_core::tr!(
                "engine.providers.ninja_unmapped_option",
                option = tok,
                context = context_label
            ));
        }

        // 2. Explicitly mapped forced-include file options (`-include`, `--include`, `--preinclude`, `-imacros`)
        if matches!(
            lower.as_str(),
            "-include" | "--include" | "-imacros" | "--imacros"
        ) {
            let Some(next) = tokens.get(i + 1) else {
                return Err(pinara_core::tr!(
                    "engine.providers.ninja_missing_argument",
                    option = tok,
                    context = context_label
                ));
            };
            let resolved = resolve_forced_include_file(next)?;
            out.push(if lower.contains("imacros") {
                "-imacros".to_string()
            } else {
                "-include".to_string()
            });
            out.push(resolved);
            i += 2;
            continue;
        }
        if let Some(arg) = tok.strip_prefix("--include=") {
            let resolved = resolve_forced_include_file(arg)?;
            out.push("-include".to_string());
            out.push(resolved);
            i += 1;
            continue;
        }
        if let Some(arg) = tok.strip_prefix("--imacros=") {
            let resolved = resolve_forced_include_file(arg)?;
            out.push("-imacros".to_string());
            out.push(resolved);
            i += 1;
            continue;
        }
        if lower == "--preinclude" {
            let Some(next) = tokens.get(i + 1) else {
                return Err(pinara_core::tr!(
                    "engine.providers.ninja_missing_argument",
                    option = tok,
                    context = context_label
                ));
            };
            let resolved = resolve_forced_include_file(next)?;
            out.push("--preinclude".to_string());
            out.push(resolved);
            i += 2;
            continue;
        }
        if tok.len() > "--preinclude=".len() && lower.starts_with("--preinclude=") {
            let resolved = resolve_forced_include_file(&tok["--preinclude=".len()..])?;
            out.push(format!("--preinclude={resolved}"));
            i += 1;
            continue;
        }

        // 3. Explicitly mapped directory-path options (`-I`, `-isystem`, `-iquote`, `-idirafter`, `-L`, `--userlibpath`)
        if matches!(
            tok,
            "-I" | "-isystem" | "-iquote" | "-idirafter" | "-L" | "--userlibpath"
        ) {
            let Some(next) = tokens.get(i + 1) else {
                return Err(pinara_core::tr!(
                    "engine.providers.ninja_missing_directory",
                    option = tok,
                    context = context_label
                ));
            };
            let resolved = resolve_against_uvprojx(uvprojx_dir, Path::new(next))
                .to_string_lossy()
                .replace('\\', "/");
            out.push(tok.to_string());
            out.push(resolved);
            i += 2;
            continue;
        }
        let mut handled_attached_dir = false;
        for prefix in ["-I", "-isystem", "-L"] {
            if let Some(rel_dir) = tok.strip_prefix(prefix)
                && !rel_dir.is_empty()
                && (prefix != "-L" || is_linker)
            {
                let resolved = resolve_against_uvprojx(uvprojx_dir, Path::new(rel_dir))
                    .to_string_lossy()
                    .replace('\\', "/");
                out.push(prefix.to_string());
                out.push(resolved);
                i += 1;
                handled_attached_dir = true;
                break;
            }
        }
        if handled_attached_dir {
            continue;
        }
        if tok.len() > "--userlibpath=".len() && lower.starts_with("--userlibpath=") {
            let rel_dir = &tok["--userlibpath=".len()..];
            let resolved = resolve_against_uvprojx(uvprojx_dir, Path::new(rel_dir))
                .to_string_lossy()
                .replace('\\', "/");
            out.push(format!("--userlibpath={resolved}"));
            i += 1;
            continue;
        }

        // 4. Two-token known non-path options (`-D <def>`, `-U <def>`, `--pd <expr>`, `--entry <sym>`, `--keep <sym>`, `--info <topic>`, `--diag_* <list>`)
        if matches!(
            lower.as_str(),
            "-d" | "-u"
                | "-x"
                | "--cpu"
                | "--pd"
                | "--diag_suppress"
                | "--diag_warning"
                | "--diag_error"
                | "--diag_remark"
                | "--entry"
                | "--keep"
                | "--first"
                | "--last"
                | "--info"
        ) && let Some(next) = tokens.get(i + 1)
        {
            out.push(tok.to_string());
            out.push(next.clone());
            i += 2;
            continue;
        }

        // 5. Reject bare positional arguments or unmapped `--key=path` options carrying file/path values
        if !tok.starts_with('-') {
            return Err(pinara_core::tr!(
                "engine.providers.ninja_unmapped_argument",
                option = tok,
                context = context_label
            ));
        }
        if !tok.starts_with("-D")
            && !tok.starts_with("-U")
            && let Some((_, rhs)) = tok.split_once('=')
            && looks_like_unmapped_file_or_rel_path(rhs)
        {
            return Err(pinara_core::tr!(
                "engine.providers.ninja_unmapped_path",
                option = tok,
                context = context_label
            ));
        }

        out.push(tok.to_string());
        i += 1;
    }

    Ok(out)
}

fn resolve_against_uvprojx(uvprojx_dir: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() {
        pinara_core::normalize_lexical_path(path)
    } else {
        pinara_core::normalize_lexical_path(&uvprojx_dir.join(path))
    }
}

fn sanitize_stem(path: &Path) -> String {
    let raw = path
        .file_stem()
        .map(|s| s.to_string_lossy())
        .unwrap_or_default();
    let mut out = String::with_capacity(raw.len().min(32));
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-') {
            out.push(ch);
        } else {
            out.push('_');
        }
        if out.len() >= 32 {
            break;
        }
    }
    if out.is_empty() {
        "unit".to_string()
    } else {
        out
    }
}

/// Escapes a path for Ninja `build <out>: <rule> <in>` lines (`$` -> `$$`, `:` -> `$:`, ` ` -> `$ `).
pub fn escape_ninja_build_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len() + 8);
    for ch in path.chars() {
        match ch {
            '$' => out.push_str("$$"),
            ':' => out.push_str("$:"),
            ' ' => out.push_str("$ "),
            _ => out.push(ch),
        }
    }
    out
}

fn escape_ninja_var_value(val: &str) -> String {
    val.replace('$', "$$")
}

fn format_shell_args_for_ninja(args: &[String]) -> String {
    let mut parts = Vec::with_capacity(args.len());
    for arg in args {
        let escaped_dollar = escape_ninja_var_value(arg);
        if escaped_dollar.is_empty()
            || escaped_dollar
                .chars()
                .any(|c| c.is_whitespace() || matches!(c, '"' | '(' | ')' | '&'))
        {
            let inner = escaped_dollar.replace('"', "\\\"");
            parts.push(format!("\"{inner}\""));
        } else {
            parts.push(escaped_dollar);
        }
    }
    parts.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_windows_drive_colons_and_spaces_for_ninja_build_edges() {
        assert_eq!(
            escape_ninja_build_path("E:/My Workspace/Core/Src/main.c"),
            "E$:/My$ Workspace/Core/Src/main.c"
        );
    }
}
