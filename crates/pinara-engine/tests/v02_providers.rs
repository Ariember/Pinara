use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use pinara_core::{
    BUILD_ARTIFACT_SCHEMA_VERSION, BuildActionKind, BuildArtifact, BuildFailureKind,
    BuildProviderKind, BuildStage, BuildStatus, BuildTargetIdentity, DerivedDatabaseOrigin,
    DiagnosticSeverity, DiagnosticSource, DiagnosticsSummary, DocumentId, ElfDebugInfo,
    KeilBuildBackendMode, LspBindingPlan, LspOpenDocument, LspPosition, LspPositionEncoding,
    LspSessionId, ProviderToolchainPaths, SourceStateSummary, TaskId, TextEncoding, WorkspaceEpoch,
    WorkspaceId, WorkspaceTrustState, parse_makefile_str, parse_uvprojx_str, plan_clangd_binding,
    plan_derived_clangd_binding, sha256_hex,
};
use pinara_engine::{
    cmake::{
        BuildDirLockRegistry, BuildEvent, BuildLogBatch, CmakeBuildRequest,
        DEFAULT_LOG_BATCH_INTERVAL, run_cmake_build_pipeline,
    },
    keil::{
        DEFAULT_KEIL_BUILD_TIMEOUT, KeilBuildRequest, KeilNinjaAdmission,
        detect_uv4_invoked_compiler_line, evaluate_keil_ninja_admission, run_keil_build_pipeline,
        run_keil_derived_ninja_pipeline,
    },
    lsp::{
        LspFeatureOutcome, LspService, LspServiceEvent, LspStartSessionRequest,
        generate_keil_derived_clangd_db, generate_makefile_derived_clangd_db,
    },
    makefile::{
        DEFAULT_MAKEFILE_BUILD_TIMEOUT, MakefileBuildRequest, build_locked_makefile_path_env,
        run_makefile_build_pipeline,
    },
    persistence::{ArtifactStore, ProjectConfigStore, ProjectLocalConfigStore},
    process::CancelToken,
    project_inspect::inspect_workspace_project_readonly,
};
use tokio::sync::mpsc;

static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(1);

fn unique_temp_dir(label: &str) -> PathBuf {
    let id = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "pinara-v02-providers-{label}-{}-{id}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp test dir");
    dir
}

/// Builds a minimal valid 32-bit Little-Endian ARM (`EM_ARM = 40`) ELF binary for artifact tests.
fn minimal_arm_elf32_bytes() -> Vec<u8> {
    let mut bytes = vec![0u8; 64];
    // 0x7F 'E' 'L' 'F'
    bytes[0..4].copy_from_slice(&[0x7F, b'E', b'L', b'F']);
    bytes[4] = 1; // EI_CLASS = ELFCLASS32
    bytes[5] = 1; // EI_DATA = ELFDATA2LSB
    bytes[6] = 1; // EI_VERSION = EV_CURRENT
    // e_type = ET_EXEC (2)
    bytes[16..18].copy_from_slice(&2u16.to_le_bytes());
    // e_machine = EM_ARM (40)
    bytes[18..20].copy_from_slice(&40u16.to_le_bytes());
    // e_version = 1
    bytes[20..24].copy_from_slice(&1u32.to_le_bytes());
    // e_ehsize = 52
    bytes[40..42].copy_from_slice(&52u16.to_le_bytes());
    bytes
}

fn sample_two_target_uvprojx_xml(with_before_make_hook: bool) -> String {
    let run_before = if with_before_make_hook { "1" } else { "0" };
    let prog_before = if with_before_make_hook {
        "python pre_gen.py"
    } else {
        ""
    };
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="no" ?>
<Project xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" xsi:noNamespaceSchemaLocation="project_projx.xsd">
  <SchemaVersion>2.1</SchemaVersion>
  <Header>### uVision Project, (C) Keil Software</Header>
  <Targets>
    <Target>
      <TargetName>App_AC5</TargetName>
      <ToolsetNumber>0x4</ToolsetNumber>
      <ToolsetName>ARM-ADS</ToolsetName>
      <pCCUsed>5060750::V5.06 update 6 (build 750)::ARMCC</pCCUsed>
      <uAC6>0</uAC6>
      <TargetOption>
        <TargetCommonOption>
          <Device>STM32F407VGTx</Device>
          <Vendor>STMicroelectronics</Vendor>
          <PackID>Keil.STM32F4xx_DFP.2.17.1</PackID>
          <Cpu>IRAM(0x20000000,0x00020000) IROM(0x08000000,0x00100000) CPUTYPE("Cortex-M4") FPU2 CLOCK(12000000) ELITTLE</Cpu>
          <OutputDirectory>.\Objects\</OutputDirectory>
          <OutputName>DemoApp</OutputName>
          <CreateExecutable>1</CreateExecutable>
          <CreateLib>0</CreateLib>
          <DebugInformation>1</DebugInformation>
          <BeforeMake>
            <RunUserProg1>{run_before}</RunUserProg1>
            <UserProg1Name>{prog_before}</UserProg1Name>
          </BeforeMake>
        </TargetCommonOption>
        <TargetArmAds>
          <ArmAdsMisc>
            <AdsCpuType>"Cortex-M4"</AdsCpuType>
            <RvdsVP>2</RvdsVP>
            <umfTarg>1</umfTarg>
          </ArmAdsMisc>
          <Cads>
            <Optim>1</Optim>
            <uC99>1</uC99>
            <uGnu>1</uGnu>
            <VariousControls>
              <MiscControls>--c99 --cpu Cortex-M4.fp --apcs=interwork --split_sections --diag_suppress=177</MiscControls>
              <Define>USE_HAL_DRIVER,STM32F407xx</Define>
              <Undefine></Undefine>
              <IncludePath>..\Core\Inc</IncludePath>
            </VariousControls>
          </Cads>
          <LDads>
            <umfTarg>1</umfTarg>
            <ScatterFile>.\demo.sct</ScatterFile>
          </LDads>
        </TargetArmAds>
      </TargetOption>
      <Groups>
        <Group>
          <GroupName>Application</GroupName>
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
      <ToolsetNumber>0x4</ToolsetNumber>
      <ToolsetName>ARM-ADS</ToolsetName>
      <uAC6>1</uAC6>
      <TargetOption>
        <TargetCommonOption>
          <Device>STM32F407VGTx</Device>
          <Vendor>STMicroelectronics</Vendor>
          <Cpu>IRAM(0x20000000,0x00020000) IROM(0x08000000,0x00100000) CPUTYPE("Cortex-M4") FPU2 ELITTLE</Cpu>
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
</Project>"#
    )
}

#[tokio::test]
async fn b2_01_legacy_cmake_artifact_compat_and_multi_entry_coexistence() {
    // 1. Legacy v0.1 BuildArtifact JSON (no `target_identity` field) deserializes cleanly
    //    and synthesizes a deterministic CMake `BuildTargetIdentity`.
    let legacy = BuildArtifact {
        schema_version: BUILD_ARTIFACT_SCHEMA_VERSION,
        artifact_id: "art-legacy-1".to_string(),
        workspace_root: PathBuf::from("E:/demo"),
        target_identity: None,
        target_id: Some("app::@6890427a1f51a3e7e1df".to_string()),
        target_name: Some("demo.elf".to_string()),
        configure_preset: "arm-debug".to_string(),
        toolchain_fingerprint: "fp".to_string(),
        configuration_digest: "cfg".to_string(),
        build_directory: PathBuf::from("E:/demo/build/arm-debug"),
        original_elf_path: PathBuf::from("E:/demo/build/arm-debug/demo.elf"),
        snapshot_elf_path: PathBuf::from("E:/cache/demo.elf"),
        elf_sha256: "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".to_string(),
        elf_byte_len: 4096,
        build_started_at_ms: 100,
        build_finished_at_ms: 200,
        debug_info: ElfDebugInfo {
            sections_parsed: true,
            has_debug_info: true,
            has_debug_line: true,
            split_debug_reference: false,
            ..Default::default()
        },
        source_state: SourceStateSummary::default(),
        diagnostics: DiagnosticsSummary::default(),
        build_configuration: None,
        memory_usage: None,
        program_image: None,
        load_segments: Vec::new(),
    };
    let mut json_val = serde_json::to_value(&legacy).expect("to json");
    json_val
        .as_object_mut()
        .expect("obj")
        .remove("target_identity");
    let raw_v01_json = serde_json::to_string(&json_val).expect("serialize v0.1 json");
    assert!(!raw_v01_json.contains("target_identity"));

    let parsed_legacy: BuildArtifact =
        serde_json::from_str(&raw_v01_json).expect("deserialize v0.1 BuildArtifact");
    assert!(parsed_legacy.target_identity.is_none());
    assert!(
        parsed_legacy.matches_target_identity(&BuildTargetIdentity::for_cmake(
            "arm-debug",
            Some("demo.elf")
        ))
    );
    assert!(
        !parsed_legacy.matches_target_identity(&BuildTargetIdentity::for_keil(
            "MDK-ARM/Demo.uvprojx",
            "demo.elf"
        ))
    );
    let mut current = parsed_legacy.clone();
    current.target_identity = Some(parsed_legacy.effective_target_identity());
    assert!(current.matches_target_of(&parsed_legacy));
    current.target_identity.as_mut().unwrap().project_file = "sub/CMakeLists.txt".into();
    assert!(!current.matches_target_of(&parsed_legacy));

    // 2. Coexisting `.ioc` + `CMakeLists.txt` + `Makefile` + `MDK-ARM/Demo.uvprojx`:
    //    read-only inspection discovers all build systems, refuses silent guessing, and writes zero files.
    let ws = unique_temp_dir("coexist");
    std::fs::create_dir_all(ws.join("MDK-ARM")).unwrap();
    std::fs::create_dir_all(ws.join("Core/Src")).unwrap();
    std::fs::create_dir_all(ws.join("Core/Inc")).unwrap();
    std::fs::write(ws.join("Demo.ioc"), "Mcu.Family=STM32F4\n").unwrap();
    std::fs::write(
        ws.join("CMakeLists.txt"),
        "cmake_minimum_required(VERSION 3.22)\nproject(Demo C)\n",
    )
    .unwrap();
    std::fs::write(
        ws.join("Makefile"),
        "TARGET = demo\nBUILD_DIR = build\nC_SOURCES = Core/Src/main.c\nall: $(BUILD_DIR)/$(TARGET).elf\n",
    )
    .unwrap();
    std::fs::write(ws.join("Core/Src/main.c"), "int main(void) { return 0; }\n").unwrap();
    std::fs::write(
        ws.join("MDK-ARM/Demo.uvprojx"),
        sample_two_target_uvprojx_xml(false),
    )
    .unwrap();

    let first_scan = inspect_workspace_project_readonly(ws.clone(), None, None, CancelToken::new())
        .await
        .expect("readonly scan");
    assert_eq!(first_scan.discovered_entries.len(), 3);
    assert!(first_scan.ambiguous_entries);
    assert!(first_scan.active_entry.is_none());
    assert!(
        !ws.join(".pinara").exists(),
        "read-only inspection must never create .pinara files silently"
    );

    // 3. Persist user's explicit entry selection to `.pinara/project.toml` and machine-local paths to `.pinara/local.toml`.
    let mut cfg = first_scan.project_config.clone();
    cfg.build.set_provider_kind(BuildProviderKind::KeilUvprojx);
    cfg.build.project_file = Some("MDK-ARM/Demo.uvprojx".to_string());
    cfg.build.target = Some("CoreLib_AC6".to_string());
    cfg.build.keil_backend = Some(KeilBuildBackendMode::DerivedNinja);
    ProjectConfigStore::for_workspace(&ws)
        .save(&cfg)
        .await
        .expect("save project.toml");

    let mut local_cfg = pinara_core::ProjectLocalConfig::default();
    local_cfg.toolchains.uv4_executable = Some(PathBuf::from("E:/Keil_v5/UV4/UV4.exe"));
    ProjectLocalConfigStore::for_workspace(&ws)
        .save(&local_cfg)
        .await
        .expect("save local.toml");

    let project_toml_text =
        std::fs::read_to_string(ws.join(".pinara/project.toml")).expect("read project.toml");
    assert!(
        !project_toml_text.contains("UV4.exe"),
        "shared .pinara/project.toml must never leak machine-local absolute paths"
    );

    let second_scan =
        inspect_workspace_project_readonly(ws.clone(), None, None, CancelToken::new())
            .await
            .expect("second readonly scan");
    assert!(!second_scan.ambiguous_entries);
    let active = second_scan.active_entry.expect("resolved active entry");
    assert_eq!(active.provider, BuildProviderKind::KeilUvprojx);
    assert_eq!(active.project_file, PathBuf::from("MDK-ARM/Demo.uvprojx"));
    assert_eq!(
        second_scan.selected_keil_target.as_deref(),
        Some("CoreLib_AC6")
    );
    assert_eq!(
        second_scan.local_config.toolchains.uv4_executable,
        Some(PathBuf::from("E:/Keil_v5/UV4/UV4.exe"))
    );

    let _ = std::fs::remove_dir_all(&ws);
}

#[cfg(windows)]
#[tokio::test]
async fn b2_03_uv4_runner_exit_codes_warning_success_stale_axf_rejection_and_diagnostics() {
    let ws = unique_temp_dir("uv4-runner");
    let mdk_dir = ws.join("MDK-ARM");
    std::fs::create_dir_all(mdk_dir.join("Objects")).unwrap();
    std::fs::create_dir_all(ws.join("Core/Src")).unwrap();
    std::fs::create_dir_all(ws.join("Core/Inc")).unwrap();
    std::fs::write(
        ws.join("Core/Src/main.c"),
        "int main(void) {\n    int unused_x = 1;\n    return 0;\n}\n",
    )
    .unwrap();
    std::fs::write(
        mdk_dir.join("demo.sct"),
        "LR_IROM1 0x08000000 0x10000 {\n  ER_IROM1 0x08000000 0x10000 { *.o (RESET, +First) }\n}\n",
    )
    .unwrap();
    let xml = sample_two_target_uvprojx_xml(false);
    std::fs::write(mdk_dir.join("Demo.uvprojx"), &xml).unwrap();

    // Test double strictly inside tests/ simulating `UV4.exe -b/-r <proj> -t <target> -j0 -o <log>`
    let fake_uv4 = ws.join("fake_uv4.cmd");
    let elf_fixture_file = ws.join("fixture_arm32.bin");
    std::fs::write(&elf_fixture_file, minimal_arm_elf32_bytes()).unwrap();
    let mode_file = ws.join("uv4_mode.txt");

    let script = format!(
        "@echo off\r\n\
         setlocal EnableDelayedExpansion\r\n\
         set LOGFILE=\r\n\
         :loop\r\n\
         if \"%~1\"==\"\" goto after_args\r\n\
         if /I \"%~1\"==\"-o\" goto grab_log\r\n\
         shift\r\n\
         goto loop\r\n\
         :grab_log\r\n\
         set LOGFILE=%~2\r\n\
         shift\r\n\
         shift\r\n\
         goto loop\r\n\
         :after_args\r\n\
         set /p MODE=<\"{}\"\r\n\
         if \"!MODE!\"==\"WARN_OK\" goto mode_warn_ok\r\n\
         if \"!MODE!\"==\"ERR_WITH_STALE_AXF\" goto mode_err_stale\r\n\
         if \"!MODE!\"==\"MISSING_DFP\" goto mode_missing_dfp\r\n\
         if \"!MODE!\"==\"STATIC_LIB_OK\" goto mode_static_lib\r\n\
         if \"!MODE!\"==\"SLEEP_CANCEL\" goto mode_sleep_cancel\r\n\
         exit /b 0\r\n\
         :mode_warn_ok\r\n\
         echo *** Using Compiler 'V5.06 update 6 ^(build 750^)', folder: 'C:\\Keil\\ARM\\ARMCC\\Bin'> \"!LOGFILE!\"\r\n\
         echo ..\\Core\\Src\\main.c^(2^): warning:  #177-D: variable \"unused_x\" was declared but never referenced>> \"!LOGFILE!\"\r\n\
         echo linking...>> \"!LOGFILE!\"\r\n\
         echo \".\\Objects\\DemoApp.axf\" - 0 Error^(s^), 1 Warning^(s^).>> \"!LOGFILE!\"\r\n\
         copy /Y \"{}\" \".\\Objects\\DemoApp.axf\" >nul\r\n\
         echo SIGNED> \".\\Objects\\DemoApp.bin\"\r\n\
         exit /b 1\r\n\
         :mode_err_stale\r\n\
         echo *** Using Compiler 'V5.06 update 6 ^(build 750^)', folder: 'C:\\Keil\\ARM\\ARMCC\\Bin'> \"!LOGFILE!\"\r\n\
         echo ..\\Core\\Src\\main.c^(3^): error:  #20: identifier \"bad_sym\" is undefined>> \"!LOGFILE!\"\r\n\
         echo .\\demo.sct^(2^): error: L6236E: No section matches selector - no section to be FIRST/LAST.>> \"!LOGFILE!\"\r\n\
         echo .\\Objects\\DemoApp.axf: Error: L6406E: No space in execution regions with .ANY selector matching main.o^(.bss^).>> \"!LOGFILE!\"\r\n\
         echo .\\Objects\\DemoApp.axf: Error: L6407E: Sections of aggregate size 0x1200 bytes could not fit into .ANY selector^(s^) in ER_IROM1.>> \"!LOGFILE!\"\r\n\
         exit /b 2\r\n\
         :mode_missing_dfp\r\n\
         echo Error: Device not found> \"!LOGFILE!\"\r\n\
         exit /b 12\r\n\
         :mode_static_lib\r\n\
         echo creating Library... > \"!LOGFILE!\"\r\n\
         echo ARCHIVE > \".\\Objects\\CoreLib.lib\"\r\n\
         exit /b 0\r\n\
         :mode_sleep_cancel\r\n\
         echo Building long target... > \"!LOGFILE!\"\r\n\
         ping -n 20 127.0.0.1 >nul\r\n\
         exit /b 0\r\n",
        mode_file.display(),
        elf_fixture_file.display()
    );
    std::fs::write(&fake_uv4, script).unwrap();

    let project = parse_uvprojx_str(&xml, "MDK-ARM/Demo.uvprojx").expect("parse uvprojx");
    let target_ac5 = project.find_target("App_AC5").unwrap().clone();
    let target_lib = project.find_target("CoreLib_AC6").unwrap().clone();
    let artifact_store = ArtifactStore::new(ws.join("artifacts"));
    let locks = BuildDirLockRegistry::new();
    let toolchains = ProviderToolchainPaths {
        uv4_executable: Some(fake_uv4.clone()),
        ..ProviderToolchainPaths::default()
    };

    let make_req = |task_no: u64, tgt: pinara_core::UvprojxTarget| KeilBuildRequest {
        task_id: TaskId(task_no),
        workspace_id: WorkspaceId(1),
        workspace_epoch: WorkspaceEpoch(1),
        trust_state: WorkspaceTrustState::Trusted,
        action: BuildActionKind::Build,
        backend_mode: KeilBuildBackendMode::Uv4,
        workspace_root: ws.clone(),
        project: project.clone(),
        target: tgt,
        toolchains: toolchains.clone(),
        parallel_jobs: 2,
        build_timeout: DEFAULT_KEIL_BUILD_TIMEOUT,
        log_batch_interval: DEFAULT_LOG_BATCH_INTERVAL,
        artifact_store: Some(artifact_store.clone()),
        memory_layout: Default::default(),
        flash_config: None,
    };

    // Case A: Exit code 1 (warnings only) MUST succeed and capture `.axf` snapshot (Red Line #2)!
    std::fs::write(&mode_file, "WARN_OK").unwrap();
    let (ev_tx, _ev_rx) = mpsc::unbounded_channel::<BuildEvent>();
    let (log_tx, _log_rx) = mpsc::channel::<BuildLogBatch>(64);
    let mut req = make_req(1, target_ac5.clone());
    req.flash_config = Some(pinara_core::ProjectFlashConfig {
        image_path: Some("DemoApp.bin".into()),
        image_base_address: Some(0x0800_0000),
        ..Default::default()
    });
    let warn_outcome = run_keil_build_pipeline(
        req.clone(),
        locks.clone(),
        CancelToken::new(),
        ev_tx,
        log_tx,
    )
    .await;
    assert_eq!(
        warn_outcome.summary.status,
        BuildStatus::SucceededWithWarnings
    );
    assert!(warn_outcome.summary.status.is_success());
    let captured_art = warn_outcome
        .summary
        .artifact
        .as_ref()
        .expect("exit code 1 must capture .axf BuildArtifact");
    assert!(
        captured_art.matches_target_identity(&BuildTargetIdentity::for_keil(
            "MDK-ARM/Demo.uvprojx",
            "App_AC5"
        ))
    );
    assert_eq!(warn_outcome.diagnostics.warning_count(), 1);
    assert_eq!(
        warn_outcome.diagnostics.items[0].source,
        DiagnosticSource::KeilAc5
    );
    assert_eq!(
        warn_outcome.diagnostics.items[0].source.badge_label(),
        "AC5"
    );
    assert!(warn_outcome.diagnostics.items[0].path_exists);
    assert_eq!(captured_art.write_image_base_address(), Some(0x0800_0000));
    let image = captured_art.program_image.as_ref().unwrap();
    assert_eq!(
        std::fs::read_to_string(&image.snapshot_image_path)
            .unwrap()
            .trim(),
        "SIGNED"
    );
    assert_ne!(image.snapshot_image_path, captured_art.snapshot_elf_path);

    // A successful compile must not bind an old, unpaired image or fall back to AXF.
    std::fs::write(ws.join("old.bin"), b"old").unwrap();
    req.task_id = TaskId(6);
    req.flash_config.as_mut().unwrap().image_path = Some("old.bin".into());
    let (ev_tx, _ev_rx) = mpsc::unbounded_channel();
    let (log_tx, _log_rx) = mpsc::channel(64);
    let stale =
        run_keil_build_pipeline(req, locks.clone(), CancelToken::new(), ev_tx, log_tx).await;
    assert!(matches!(
        stale.summary.status,
        BuildStatus::Failed {
            kind: BuildFailureKind::ArtifactSnapshotFailed,
            ..
        }
    ));
    assert!(stale.summary.artifact.is_none());

    // UV4 sometimes reports success without relinking after a same-second edit.
    std::fs::write(&mode_file, "NO_RELINK").unwrap();
    let axf = mdk_dir.join("Objects/DemoApp.axf");
    std::fs::File::options()
        .write(true)
        .open(&axf)
        .unwrap()
        .set_modified(std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000))
        .unwrap();
    let (ev_tx, _ev_rx) = mpsc::unbounded_channel();
    let (log_tx, _log_rx) = mpsc::channel(64);
    let unchanged = run_keil_build_pipeline(
        make_req(7, target_ac5.clone()),
        locks.clone(),
        CancelToken::new(),
        ev_tx,
        log_tx,
    )
    .await;
    assert!(
        matches!(
            unchanged.summary.status,
            BuildStatus::Failed {
                kind: BuildFailureKind::ArtifactVerificationFailed,
                ..
            }
        ),
        "{:?}",
        unchanged.summary.status
    );
    assert!(unchanged.summary.artifact.is_none());

    // Case B: Exit code 2 with residual `Objects/DemoApp.axf` still on disk MUST fail and NEVER capture stale `.axf`!
    assert!(mdk_dir.join("Objects/DemoApp.axf").is_file());
    std::fs::write(&mode_file, "ERR_WITH_STALE_AXF").unwrap();
    let (ev_tx, _ev_rx) = mpsc::unbounded_channel();
    let (log_tx, _log_rx) = mpsc::channel(64);
    let err_outcome = run_keil_build_pipeline(
        make_req(2, target_ac5.clone()),
        locks.clone(),
        CancelToken::new(),
        ev_tx,
        log_tx,
    )
    .await;
    assert!(matches!(
        err_outcome.summary.status,
        BuildStatus::Failed {
            kind: BuildFailureKind::LinkFailed,
            ..
        }
    ));
    assert!(
        err_outcome.summary.artifact.is_none(),
        "exit >= 2 must strictly refuse capturing residual .axf on disk"
    );
    assert!(err_outcome.summary.verified_elf.is_none());
    assert!(
        err_outcome
            .diagnostics
            .items
            .iter()
            .any(|d| d.source == DiagnosticSource::KeilAc5 && d.code.as_deref() == Some("#20"))
    );
    assert!(
        err_outcome.diagnostics.items.iter().any(|d| {
            d.source == DiagnosticSource::ArmLink
                && d.source.badge_label() == "armlink"
                && d.path_exists
                && d.resolved_path
                    .as_ref()
                    .is_some_and(|p| p.ends_with("demo.sct"))
        }),
        "scatter (.sct) linker diagnostic must resolve to MDK-ARM/demo.sct for F8 navigation"
    );
    assert!(
        err_outcome
            .diagnostics
            .items
            .iter()
            .any(|d| d.memory_overflow.is_some()),
        "L6406E + L6407E must coalesce into structured memory overflow diagnostic"
    );

    // Case C: Exit code 12 -> missing DFP device support pack
    std::fs::write(&mode_file, "MISSING_DFP").unwrap();
    let (ev_tx, _ev_rx) = mpsc::unbounded_channel();
    let (log_tx, _log_rx) = mpsc::channel(64);
    let dfp_outcome = run_keil_build_pipeline(
        make_req(3, target_ac5.clone()),
        locks.clone(),
        CancelToken::new(),
        ev_tx,
        log_tx,
    )
    .await;
    match &dfp_outcome.summary.status {
        BuildStatus::Failed {
            kind: BuildFailureKind::ConfigureFailed,
            headline,
        } => {
            assert!(headline.contains("STM32F407VGTx") || headline.contains("12"));
        }
        other => panic!("expected ConfigureFailed for exit 12, got {other:?}"),
    }

    // Case D: Static library target (<CreateLib>1) succeeds without producing a flashable BuildArtifact
    std::fs::write(&mode_file, "STATIC_LIB_OK").unwrap();
    let (ev_tx, _ev_rx) = mpsc::unbounded_channel();
    let (log_tx, _log_rx) = mpsc::channel(64);
    let lib_outcome = run_keil_build_pipeline(
        make_req(4, target_lib),
        locks.clone(),
        CancelToken::new(),
        ev_tx,
        log_tx,
    )
    .await;
    assert_eq!(lib_outcome.summary.status, BuildStatus::Succeeded);
    assert!(
        lib_outcome.summary.artifact.is_none(),
        "static library target must not emit flashable firmware BuildArtifact"
    );

    // Case E: Cancellation cleans up UV4 process tree via Windows Job Object
    std::fs::write(&mode_file, "SLEEP_CANCEL").unwrap();
    let cancel = CancelToken::new();
    let cancel_trigger = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(150)).await;
        cancel_trigger.cancel();
    });
    let (ev_tx, _ev_rx) = mpsc::unbounded_channel();
    let (log_tx, _log_rx) = mpsc::channel(64);
    let cancel_outcome =
        run_keil_build_pipeline(make_req(5, target_ac5), locks, cancel, ev_tx, log_tx).await;
    assert!(matches!(
        cancel_outcome.summary.status,
        BuildStatus::Cancelled {
            stage: BuildStage::Build
        }
    ));
    assert!(cancel_outcome.summary.job_cleanup_error.is_none());

    let _ = std::fs::remove_dir_all(&ws);
}

fn find_host_binary(candidates: &[&str]) -> Option<PathBuf> {
    for raw in candidates {
        let p = PathBuf::from(raw);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

#[tokio::test]
async fn b2_04_makefile_locked_path_real_arm_gcc_build_and_stale_elf_rejection() {
    let ws = unique_temp_dir("makefile-build");
    std::fs::write(ws.join("main.c"), "int main(void) { return 0; }\n").unwrap();

    let makefile_body = "\
##########################################################################################################################
# File automatically-generated by tool: [projectgenerator] version: [4.2.0] STM32CubeMX
##########################################################################################################################
TARGET = f103_make_demo
BUILD_DIR = build
C_SOURCES = main.c
CPU = -mcpu=cortex-m3
MCU = $(CPU) -mthumb
CFLAGS = $(MCU) -O0 -g3 -gdwarf-4 -Wall -ffunction-sections -fdata-sections
LDFLAGS = $(MCU) -nostdlib -Wl,-e,main,-Ttext=0x08000000,--gc-sections

OBJECTS = $(addprefix $(BUILD_DIR)/,$(notdir $(C_SOURCES:.c=.o)))

all: $(BUILD_DIR)/$(TARGET).elf

$(BUILD_DIR)/%.o: %.c | $(BUILD_DIR)
\tarm-none-eabi-gcc -c $(CFLAGS) $< -o $@

$(BUILD_DIR)/$(TARGET).elf: $(OBJECTS)
\tarm-none-eabi-gcc $(OBJECTS) $(LDFLAGS) -o $@
\tarm-none-eabi-objcopy -O ihex $@ $(BUILD_DIR)/$(TARGET).hex

$(BUILD_DIR):
\tmkdir \"$(BUILD_DIR)\"

clean:
\tif exist \"$(BUILD_DIR)\" rmdir /s /q \"$(BUILD_DIR)\"

.PHONY: all clean
";
    std::fs::write(ws.join("Makefile"), makefile_body).unwrap();
    let parsed = parse_makefile_str(makefile_body, "Makefile").expect("parse Makefile");
    assert!(parsed.is_cubemx);
    assert_eq!(parsed.target_name.as_deref(), Some("f103_make_demo"));
    assert_eq!(
        parsed.elf_path_from_makefile,
        Some(PathBuf::from("build/f103_make_demo.elf"))
    );

    let make_exe = find_host_binary(&["E:/Toolchains/mingw64/bin/mingw32-make.exe"]);
    let gcc_exe = find_host_binary(&[
        "E:/Toolchains/Arm GNU Toolchain arm-none-eabi/bin/arm-none-eabi-gcc.exe",
    ]);

    let toolchains = ProviderToolchainPaths {
        gnu_make_executable: make_exe.clone(),
        arm_gcc_executable: gcc_exe.clone(),
        ..ProviderToolchainPaths::default()
    };

    if let (Some(make_bin), Some(gcc_bin)) = (&make_exe, &gcc_exe) {
        let locked_path = build_locked_makefile_path_env(&toolchains).expect("locked PATH");
        let split: Vec<PathBuf> = std::env::split_paths(&locked_path).collect();
        assert_eq!(split[0], gcc_bin.parent().unwrap());
        assert_eq!(split[1], make_bin.parent().unwrap());

        let artifact_store = ArtifactStore::new(ws.join("artifacts"));
        let locks = BuildDirLockRegistry::new();

        // 1. Untrusted workspace must refuse running Make
        let (ev_tx, _ev_rx) = mpsc::unbounded_channel();
        let (log_tx, _log_rx) = mpsc::channel(64);
        let untrusted_out = run_makefile_build_pipeline(
            MakefileBuildRequest {
                task_id: TaskId(1),
                workspace_id: WorkspaceId(1),
                workspace_epoch: WorkspaceEpoch(1),
                trust_state: WorkspaceTrustState::Untrusted,
                action: BuildActionKind::Build,
                workspace_root: ws.clone(),
                project: parsed.clone(),
                goal: "all".to_string(),
                toolchains: toolchains.clone(),
                make_variables: Default::default(),
                parallel_jobs: 2,
                build_timeout: DEFAULT_MAKEFILE_BUILD_TIMEOUT,
                log_batch_interval: DEFAULT_LOG_BATCH_INTERVAL,
                artifact_store: Some(artifact_store.clone()),
                memory_layout: Default::default(),
                flash_config: None,
            },
            locks.clone(),
            CancelToken::new(),
            ev_tx,
            log_tx,
        )
        .await;
        assert!(matches!(
            untrusted_out.summary.status,
            BuildStatus::Failed { .. }
        ));
        assert!(!ws.join("build").exists());

        // 2. Trusted workspace runs real `mingw32-make.exe` + `arm-none-eabi-gcc.exe` and snapshots DWARF `.elf`!
        let (ev_tx, _ev_rx) = mpsc::unbounded_channel();
        let (log_tx, _log_rx) = mpsc::channel(64);
        let ok_out = run_makefile_build_pipeline(
            MakefileBuildRequest {
                task_id: TaskId(2),
                workspace_id: WorkspaceId(1),
                workspace_epoch: WorkspaceEpoch(1),
                trust_state: WorkspaceTrustState::Trusted,
                action: BuildActionKind::RebuildCleanFirst,
                workspace_root: ws.clone(),
                project: parsed.clone(),
                goal: "all".to_string(),
                toolchains: toolchains.clone(),
                make_variables: Default::default(),
                parallel_jobs: 2,
                build_timeout: DEFAULT_MAKEFILE_BUILD_TIMEOUT,
                log_batch_interval: DEFAULT_LOG_BATCH_INTERVAL,
                artifact_store: Some(artifact_store.clone()),
                memory_layout: Default::default(),
                flash_config: Some(pinara_core::ProjectFlashConfig {
                    image_path: Some("f103_make_demo.hex".into()),
                    ..Default::default()
                }),
            },
            locks.clone(),
            CancelToken::new(),
            ev_tx,
            log_tx,
        )
        .await;
        assert!(
            ok_out.summary.status.is_success(),
            "real Makefile build failed: {:?}",
            ok_out.summary.status
        );
        let art = ok_out
            .summary
            .artifact
            .as_ref()
            .expect("captured Makefile ELF artifact");
        assert!(art.supports_full_source_debug());
        let image = art
            .program_image
            .as_ref()
            .expect("Makefile HEX paired with ELF");
        assert_eq!(image.format, pinara_core::FlashImageFormat::IntelHex);
        assert_eq!(
            std::fs::read(&image.snapshot_image_path).unwrap(),
            std::fs::read(ws.join("build/f103_make_demo.hex")).unwrap()
        );
        let usage = art
            .memory_usage
            .as_ref()
            .expect("Makefile ELF memory analysis");
        assert!(usage.flash_used_bytes > 0);
        assert_eq!(art.build_configuration.as_deref(), Some("all"));
        assert!(art.matches_target_identity(&BuildTargetIdentity::for_makefile("Makefile", "all")));

        // 3. Introduce compile error in `main.c` while old `build/f103_make_demo.elf` remains on disk:
        //    remove `build/main.o` so GNU Make doesn't skip recompiling due to 1-second timestamp granularity,
        //    while keeping `build/f103_make_demo.elf` on disk to prove stale `.elf` is NEVER captured!
        assert!(ws.join("build/f103_make_demo.elf").is_file());
        let _ = std::fs::remove_file(ws.join("build/main.o"));
        std::fs::write(
            ws.join("main.c"),
            "int main(void) { return missing_ident; }\n",
        )
        .unwrap();
        let (ev_tx, _ev_rx) = mpsc::unbounded_channel();
        let (log_tx, _log_rx) = mpsc::channel(64);
        let fail_out = run_makefile_build_pipeline(
            MakefileBuildRequest {
                task_id: TaskId(3),
                workspace_id: WorkspaceId(1),
                workspace_epoch: WorkspaceEpoch(1),
                trust_state: WorkspaceTrustState::Trusted,
                action: BuildActionKind::Build,
                workspace_root: ws,
                project: parsed,
                goal: "all".to_string(),
                toolchains,
                make_variables: Default::default(),
                parallel_jobs: 2,
                build_timeout: DEFAULT_MAKEFILE_BUILD_TIMEOUT,
                log_batch_interval: DEFAULT_LOG_BATCH_INTERVAL,
                artifact_store: Some(artifact_store),
                memory_layout: Default::default(),
                flash_config: None,
            },
            locks,
            CancelToken::new(),
            ev_tx,
            log_tx,
        )
        .await;
        assert!(matches!(
            fail_out.summary.status,
            BuildStatus::Failed {
                kind: BuildFailureKind::CompileFailed,
                ..
            }
        ));
        assert!(fail_out.summary.artifact.is_none());
        assert!(fail_out.diagnostics.items.iter().any(|d| {
            d.source == DiagnosticSource::Compiler
                && d.severity == DiagnosticSeverity::Error
                && d.path_exists
        }));
    }
}

#[cfg(windows)]
#[tokio::test]
async fn b2_06_derived_ninja_preflight_fallback_and_strict_no_post_start_uv4_rerun() {
    let ws = unique_temp_dir("keil-ninja");
    let mdk_dir = ws.join("MDK-ARM");
    std::fs::create_dir_all(mdk_dir.join("Objects")).unwrap();
    std::fs::create_dir_all(ws.join("Core/Src")).unwrap();
    std::fs::create_dir_all(ws.join("Core/Inc")).unwrap();
    std::fs::write(ws.join("Core/Src/main.c"), "int main(void) { return 0; }\n").unwrap();
    std::fs::write(
        mdk_dir.join("demo.sct"),
        "LR_IROM1 0x08000000 0x10000 { ER_IROM1 0x08000000 0x10000 { *.o (+RO) } }\n",
    )
    .unwrap();

    let uv4_marker = ws.join("uv4_invoked.marker");
    let elf_fixture_file = ws.join("fixture_arm32.bin");
    std::fs::write(&elf_fixture_file, minimal_arm_elf32_bytes()).unwrap();

    // Sentinel UV4 double: writes `uv4_invoked.marker` whenever UV4 is called
    let fake_uv4 = ws.join("sentinel_uv4.cmd");
    std::fs::write(
        &fake_uv4,
        format!(
            "@echo off\r\necho CALLED > \"{}\"\r\ncopy /Y \"{}\" \".\\Objects\\DemoApp.axf\" >nul\r\nexit /b 0\r\n",
            uv4_marker.display(),
            elf_fixture_file.display()
        ),
    )
    .unwrap();

    // Compiler/linker doubles for testing Derived Ninja execution & failure isolation with real `ninja.exe`
    let cc_fail_flag = ws.join("cc_should_fail.flag");
    let fake_armcc = ws.join("fake_armcc.cmd");
    std::fs::write(
        &fake_armcc,
        format!(
            "@echo off\r\n\
             setlocal EnableDelayedExpansion\r\n\
             set OUTFILE=\r\n\
             set SRCFILE=\r\n\
             :loop\r\n\
             if \"%~1\"==\"\" goto run\r\n\
             if \"%~1\"==\"-o\" (\r\n\
                 set OUTFILE=%~2\r\n\
                 shift\r\n\
                 shift\r\n\
                 goto loop\r\n\
             )\r\n\
             if \"%~1\"==\"-c\" (\r\n\
                 set SRCFILE=%~2\r\n\
                 shift\r\n\
                 shift\r\n\
                 goto loop\r\n\
             )\r\n\
             shift\r\n\
             goto loop\r\n\
             :run\r\n\
             if exist \"{}\" (\r\n\
                 echo \"!SRCFILE!\", line 1: Error:  #20: identifier \"ninja_boom\" is undefined 1>&2\r\n\
                 exit /b 1\r\n\
             )\r\n\
             echo OBJ > \"!OUTFILE!\"\r\n\
             exit /b 0\r\n",
            cc_fail_flag.display()
        ),
    )
    .unwrap();

    let fake_armlink = ws.join("fake_armlink.cmd");
    std::fs::write(
        &fake_armlink,
        format!(
            "@echo off\r\n\
             setlocal EnableDelayedExpansion\r\n\
             set OUTFILE=\r\n\
             :loop\r\n\
             if \"%~1\"==\"\" goto run\r\n\
             if \"%~1\"==\"-o\" (\r\n\
                 set OUTFILE=%~2\r\n\
                 shift\r\n\
                 shift\r\n\
                 goto loop\r\n\
             )\r\n\
             shift\r\n\
             goto loop\r\n\
             :run\r\n\
             copy /Y \"{}\" \"!OUTFILE!\" >nul\r\n\
             exit /b 0\r\n",
            elf_fixture_file.display()
        ),
    )
    .unwrap();

    let Some(ninja_exe) = find_host_binary(&[
        "C:/Users/Administrator/AppData/Local/Microsoft/WinGet/Links/ninja.exe",
    ]) else {
        let _ = std::fs::remove_dir_all(&ws);
        return;
    };

    let toolchains = ProviderToolchainPaths {
        uv4_executable: Some(fake_uv4),
        armcc_executable: Some(fake_armcc),
        armlink_executable: Some(fake_armlink),
        ninja_executable: Some(ninja_exe),
        ..ProviderToolchainPaths::default()
    };

    // 1. Pre-flight rejection (`BeforeMake` script active): routes to UV4 BEFORE Ninja starts!
    let xml_with_hook = sample_two_target_uvprojx_xml(true);
    std::fs::write(mdk_dir.join("Demo.uvprojx"), &xml_with_hook).unwrap();
    let proj_hook = parse_uvprojx_str(&xml_with_hook, "MDK-ARM/Demo.uvprojx").unwrap();
    let tgt_hook = proj_hook.find_target("App_AC5").unwrap().clone();
    match evaluate_keil_ninja_admission(&ws, &proj_hook, &tgt_hook, &toolchains) {
        KeilNinjaAdmission::FallbackToUv4 { reasons } => {
            assert!(reasons.iter().any(|r| r.contains("BeforeMake")));
        }
        KeilNinjaAdmission::Admitted(_) => panic!("must reject active BeforeMake hook pre-flight"),
    }

    let (ev_tx, _ev_rx) = mpsc::unbounded_channel();
    let (log_tx, _log_rx) = mpsc::channel(64);
    let preflight_fb_out = run_keil_derived_ninja_pipeline(
        KeilBuildRequest {
            task_id: TaskId(10),
            workspace_id: WorkspaceId(1),
            workspace_epoch: WorkspaceEpoch(1),
            trust_state: WorkspaceTrustState::Trusted,
            action: BuildActionKind::Build,
            backend_mode: KeilBuildBackendMode::DerivedNinja,
            workspace_root: ws.clone(),
            project: proj_hook,
            target: tgt_hook,
            toolchains: toolchains.clone(),
            parallel_jobs: 2,
            build_timeout: DEFAULT_KEIL_BUILD_TIMEOUT,
            log_batch_interval: DEFAULT_LOG_BATCH_INTERVAL,
            artifact_store: None,
            memory_layout: Default::default(),
            flash_config: None,
        },
        BuildDirLockRegistry::new(),
        CancelToken::new(),
        ev_tx,
        log_tx,
    )
    .await;
    assert!(preflight_fb_out.summary.status.is_success());
    assert!(
        uv4_marker.exists(),
        "pre-flight admission rejection must route to UV4 before Ninja starts"
    );
    assert!(
        !ws.join(".pinara/derived").exists(),
        "pre-flight rejection must not materialize build.ninja"
    );

    // Clear UV4 sentinel & remove UV4 Objects/DemoApp.axf so we prove Ninja isolation!
    std::fs::remove_file(&uv4_marker).unwrap();
    let _ = std::fs::remove_file(mdk_dir.join("Objects/DemoApp.axf"));

    // 2. Pure target admitted to Derived Ninja: builds in `.pinara/derived/<slug>/ninja/` without touching `MDK-ARM/Objects/`!
    let xml_pure = sample_two_target_uvprojx_xml(false);
    std::fs::write(mdk_dir.join("Demo.uvprojx"), &xml_pure).unwrap();
    let proj_pure = parse_uvprojx_str(&xml_pure, "MDK-ARM/Demo.uvprojx").unwrap();
    let tgt_pure = proj_pure.find_target("App_AC5").unwrap().clone();

    let (ev_tx, _ev_rx) = mpsc::unbounded_channel();
    let (log_tx, _log_rx) = mpsc::channel(64);
    let ninja_ok_out = run_keil_derived_ninja_pipeline(
        KeilBuildRequest {
            task_id: TaskId(11),
            workspace_id: WorkspaceId(1),
            workspace_epoch: WorkspaceEpoch(1),
            trust_state: WorkspaceTrustState::Trusted,
            action: BuildActionKind::Build,
            backend_mode: KeilBuildBackendMode::DerivedNinja,
            workspace_root: ws.clone(),
            project: proj_pure.clone(),
            target: tgt_pure.clone(),
            toolchains: toolchains.clone(),
            parallel_jobs: 2,
            build_timeout: DEFAULT_KEIL_BUILD_TIMEOUT,
            log_batch_interval: DEFAULT_LOG_BATCH_INTERVAL,
            artifact_store: Some(ArtifactStore::new(ws.join("artifacts"))),
            memory_layout: Default::default(),
            flash_config: None,
        },
        BuildDirLockRegistry::new(),
        CancelToken::new(),
        ev_tx,
        log_tx,
    )
    .await;
    assert_eq!(ninja_ok_out.summary.status, BuildStatus::Succeeded);
    assert!(
        !uv4_marker.exists(),
        "admitted Derived Ninja build must not invoke UV4"
    );
    assert!(
        !mdk_dir.join("Objects/DemoApp.axf").exists(),
        "Derived Ninja output must stay strictly isolated from UV4 Objects/ directory"
    );
    assert!(ninja_ok_out.summary.artifact.is_some());

    // 3. CRITICAL RED LINE #8: Once Derived Ninja is admitted and fails during compilation,
    //    it MUST fail directly and NEVER silently fall back to `UV4 -b`!
    std::fs::write(&cc_fail_flag, "FAIL").unwrap();
    let (ev_tx, _ev_rx) = mpsc::unbounded_channel();
    let (log_tx, _log_rx) = mpsc::channel(64);
    let ninja_fail_out = run_keil_derived_ninja_pipeline(
        KeilBuildRequest {
            task_id: TaskId(12),
            workspace_id: WorkspaceId(1),
            workspace_epoch: WorkspaceEpoch(1),
            trust_state: WorkspaceTrustState::Trusted,
            action: BuildActionKind::RebuildCleanFirst,
            backend_mode: KeilBuildBackendMode::DerivedNinja,
            workspace_root: ws.clone(),
            project: proj_pure,
            target: tgt_pure,
            toolchains,
            parallel_jobs: 2,
            build_timeout: DEFAULT_KEIL_BUILD_TIMEOUT,
            log_batch_interval: DEFAULT_LOG_BATCH_INTERVAL,
            artifact_store: None,
            memory_layout: Default::default(),
            flash_config: None,
        },
        BuildDirLockRegistry::new(),
        CancelToken::new(),
        ev_tx,
        log_tx,
    )
    .await;
    assert!(matches!(
        ninja_fail_out.summary.status,
        BuildStatus::Failed {
            kind: BuildFailureKind::CompileFailed,
            ..
        }
    ));
    assert!(
        !uv4_marker.exists(),
        "Red Line #8 violated: Derived Ninja failure after start MUST NEVER silently re-run UV4!"
    );
    assert!(
        ninja_fail_out
            .diagnostics
            .items
            .iter()
            .any(|d| d.source == DiagnosticSource::KeilAc5 && d.code.as_deref() == Some("#20"))
    );

    let _ = std::fs::remove_dir_all(&ws);
}

#[tokio::test]
async fn l2_01_derived_clangd_database_ac5_sanitization_and_real_clangd_session() {
    let ws = unique_temp_dir("l2-01-clangd");
    std::fs::create_dir_all(ws.join("MDK-ARM")).unwrap();
    std::fs::create_dir_all(ws.join("Core/Inc")).unwrap();
    std::fs::create_dir_all(ws.join("Core/Src")).unwrap();

    let header_path = ws.join("Core/Inc/board_uart.h");
    std::fs::write(
        &header_path,
        "#ifndef BOARD_UART_H\n\
         #define BOARD_UART_H\n\
         typedef struct {\n\
             volatile unsigned int CR;\n\
             volatile unsigned int DR;\n\
         } BoardUart_t;\n\
         static inline unsigned int board_uart_read(BoardUart_t *u) { return u->DR; }\n\
         #endif\n",
    )
    .unwrap();

    let main_c_path = ws.join("Core/Src/main.c");
    let main_c_text = "\
#include \"board_uart.h\"
#ifndef __CC_ARM
#error \"AC5 macro __CC_ARM must be injected for clangd\"
#endif
#if (__ARMCC_VERSION < 5000000)
#error \"AC5 __ARMCC_VERSION must be injected\"
#endif

void USART1_IRQHandler(void) __irq {
    __nop();
}

int main(void) {
    BoardUart_t uart = {0, 42};
    return (int)board_uart_read(&uart);
}
";
    std::fs::write(&main_c_path, main_c_text).unwrap();

    // Dummy `armcc.exe` path to prove Red Line #4 (`armcc.exe` is strictly excluded from `--query-driver`)
    let fake_armcc_exe = ws.join("armcc.exe");
    std::fs::write(&fake_armcc_exe, b"MZ").unwrap();

    let xml = sample_two_target_uvprojx_xml(false);
    std::fs::write(ws.join("MDK-ARM/Demo.uvprojx"), &xml).unwrap();
    let proj = parse_uvprojx_str(&xml, "MDK-ARM/Demo.uvprojx").unwrap();
    let target = proj.find_target("App_AC5").unwrap().clone();

    let snap = generate_keil_derived_clangd_db(
        ws.clone(),
        proj,
        target,
        ProviderToolchainPaths {
            armcc_executable: Some(fake_armcc_exe),
            ..ProviderToolchainPaths::default()
        },
    )
    .await
    .expect("generate derived AC5 compile_commands.json");

    assert_eq!(snap.origin, DerivedDatabaseOrigin::KeilAc5);
    assert!(snap.compile_commands.is_ready_for_clangd());
    assert_eq!(snap.compile_commands.entry_count, 1);
    assert!(
        snap.query_drivers.is_empty(),
        "Red Line #4: armcc.exe must NEVER enter clangd --query-driver"
    );

    let db_json = std::fs::read_to_string(&snap.compile_commands.path).unwrap();
    assert!(db_json.contains("--target=thumbv7em-none-eabi"));
    assert!(db_json.contains("-D__CC_ARM=1"));
    assert!(db_json.contains("pinara_ac5_clangd_shim.h"));
    assert!(!db_json.contains("--split_sections"));
    assert!(!db_json.contains("--apcs=interwork"));
    assert!(!db_json.contains("--diag_suppress"));

    // Makefile derived database check
    let make_proj = parse_makefile_str(
        "TARGET = demo\nBUILD_DIR = build\nC_SOURCES = Core/Src/main.c\nC_INCLUDES = -ICore/Inc\nCFLAGS = -mcpu=cortex-m4 -mthumb -DUSE_MAKE=1\n",
        "Makefile",
    )
    .unwrap();
    let make_snap =
        generate_makefile_derived_clangd_db(ws.clone(), make_proj, "all".to_string(), None)
            .await
            .expect("generate derived Makefile compile_commands.json");
    assert_eq!(make_snap.origin, DerivedDatabaseOrigin::Makefile);
    assert!(make_snap.compile_commands.is_ready_for_clangd());

    // Untrusted workspace must refuse binding clangd even if snapshot exists
    let active_id = BuildTargetIdentity::for_keil("MDK-ARM/Demo.uvprojx", "App_AC5");
    let untrusted_plan = plan_derived_clangd_binding(
        &ws,
        WorkspaceTrustState::Untrusted,
        Some(Path::new("C:/Program Files/LLVM/bin/clangd.exe")),
        Some(&snap),
        Some(&active_id),
    );
    assert!(matches!(untrusted_plan, LspBindingPlan::Unavailable(_)));

    // Real local `clangd.exe` end-to-end verification (when installed on host)
    if let Some(clangd_bin) = find_host_binary(&["C:/Program Files/LLVM/bin/clangd.exe"]) {
        let ready = match plan_derived_clangd_binding(
            &ws,
            WorkspaceTrustState::Trusted,
            Some(&clangd_bin),
            Some(&snap),
            Some(&active_id),
        ) {
            LspBindingPlan::Ready(r) => r,
            other => panic!("expected Ready derived clangd binding, got {other:?}"),
        };
        assert_eq!(ready.derived_origin, Some(DerivedDatabaseOrigin::KeilAc5));

        let proc_cfg = ready.config.into_process_config().expect("process config");
        assert!(
            !proc_cfg
                .args
                .iter()
                .any(|a| a.to_string_lossy().to_ascii_lowercase().contains("armcc"))
        );

        let (service, mut events) = LspService::spawn(&tokio::runtime::Handle::current());
        service.start_session(LspStartSessionRequest {
            session_id: LspSessionId(1),
            workspace_id: WorkspaceId(1),
            workspace_epoch: WorkspaceEpoch(1),
            workspace_root: ws.clone(),
            config: proc_cfg,
            target_key: Some(ready.target_key),
            preferred_encodings: vec![LspPositionEncoding::Utf16],
        });

        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        let mut initialized = false;
        while tokio::time::Instant::now() < deadline {
            if let Ok(Some(evt)) = tokio::time::timeout(Duration::from_secs(5), events.recv()).await
                && matches!(evt, LspServiceEvent::Initialized { .. })
            {
                initialized = true;
                break;
            }
        }
        assert!(initialized, "real clangd failed to initialize");

        service.open_document(LspOpenDocument {
            document_id: DocumentId(1),
            path: main_c_path.clone(),
            encoding: TextEncoding::Utf8 { bom: false },
            document_version: 1,
            text: main_c_text.to_string(),
            language_id_override: None,
        });

        // Wait for clangd publishDiagnostics on `main.c` and assert 0 errors on AC5 keywords/macros!
        let diag_deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        let mut received_diags = None;
        while tokio::time::Instant::now() < diag_deadline {
            if let Ok(Some(evt)) = tokio::time::timeout(Duration::from_secs(5), events.recv()).await
                && let LspServiceEvent::DiagnosticsPublished { params, .. } = evt
            {
                received_diags = Some(params.diagnostics);
                break;
            }
        }
        let diags =
            received_diags.expect("clangd must publish diagnostics for opened Keil AC5 file");
        let errors: Vec<_> = diags
            .iter()
            .filter(|d| d.severity == pinara_core::LspDiagnosticSeverity::Error)
            .collect();
        assert!(
            errors.is_empty(),
            "Keil AC5 file with __CC_ARM + __irq + __nop() must produce 0 clangd errors, got: {errors:?}"
        );

        // Request go-to-definition on `board_uart_read` (line index 14, char 20) -> jumps to `board_uart.h`!
        let def = service
            .request_definition(
                DocumentId(1),
                LspPosition::new(14, 20),
                Some(Duration::from_secs(10)),
                None,
            )
            .await
            .expect("request_definition");
        match def {
            LspFeatureOutcome::Fresh { value: locs, .. } => {
                assert!(
                    locs.iter()
                        .any(|l| { l.target_uri.to_ascii_lowercase().contains("board_uart.h") }),
                    "expected go-to-definition to resolve Core/Inc/board_uart.h, got: {locs:?}",
                );
            }
            other => panic!("expected Fresh definition outcome from real clangd, got {other:?}"),
        }

        service.stop_session().await;
    }

    let _ = std::fs::remove_dir_all(&ws);
}

fn repo_root_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root")
        .to_path_buf()
}

fn copy_dir_recursive(src: &Path, dst: &Path) {
    std::fs::create_dir_all(dst).expect("create dst dir");
    for entry in std::fs::read_dir(src).expect("read src dir") {
        let entry = entry.expect("dir entry");
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if matches!(
            name_str.as_ref(),
            "build" | "Objects" | "Listings" | ".pinara"
        ) {
            continue;
        }
        let src_path = entry.path();
        let dst_path = dst.join(&name);
        if src_path.is_dir() {
            copy_dir_recursive(&src_path, &dst_path);
        } else {
            std::fs::copy(&src_path, &dst_path).expect("copy fixture file");
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Elf32LoadSegment {
    p_vaddr: u32,
    p_paddr: u32,
    p_memsz: u32,
    bytes: Vec<u8>,
}

fn extract_elf32_load_segments(elf: &[u8]) -> Vec<Elf32LoadSegment> {
    assert!(elf.len() >= 52, "ELF too short: {}", elf.len());
    assert_eq!(&elf[0..4], b"\x7FELF");
    assert_eq!(elf[4], 1, "expected ELFCLASS32");
    assert_eq!(elf[5], 1, "expected ELFDATA2LSB");
    let e_phoff = u32::from_le_bytes(elf[28..32].try_into().unwrap()) as usize;
    let e_phentsize = u16::from_le_bytes(elf[42..44].try_into().unwrap()) as usize;
    let e_phnum = u16::from_le_bytes(elf[44..46].try_into().unwrap()) as usize;
    assert!(e_phentsize >= 32);

    let mut segments = Vec::new();
    for i in 0..e_phnum {
        let off = e_phoff + i * e_phentsize;
        let ph = &elf[off..off + 32];
        let p_type = u32::from_le_bytes(ph[0..4].try_into().unwrap());
        if p_type != 1 {
            // PT_LOAD == 1
            continue;
        }
        let p_offset = u32::from_le_bytes(ph[4..8].try_into().unwrap()) as usize;
        let p_vaddr = u32::from_le_bytes(ph[8..12].try_into().unwrap());
        let p_paddr = u32::from_le_bytes(ph[12..16].try_into().unwrap());
        let p_filesz = u32::from_le_bytes(ph[16..20].try_into().unwrap()) as usize;
        let p_memsz = u32::from_le_bytes(ph[20..24].try_into().unwrap());
        if p_filesz == 0 && p_memsz == 0 {
            continue;
        }
        segments.push(Elf32LoadSegment {
            p_vaddr,
            p_paddr,
            p_memsz,
            bytes: elf[p_offset..p_offset + p_filesz].to_vec(),
        });
    }
    segments.sort_by_key(|s| (s.p_paddr, s.p_vaddr));
    segments
}

#[cfg(windows)]
#[tokio::test]
#[ignore = "requires local reference projects in fixtures/projects and Keil UV4"]
async fn real_uv4_three_targets_normal_warning_stale_error_incremental_and_cancel() {
    let Some(uv4_exe) = find_host_binary(&["E:/Keil_v5/UV4/UV4.exe", "C:/Keil_v5/UV4/UV4.exe"])
    else {
        return;
    };

    let root = unique_temp_dir("real-uv4-3targets");
    let ws = root.join("stm32f103_keil_c");
    copy_dir_recursive(
        &repo_root_dir().join("fixtures/projects/stm32f103_keil_c"),
        &ws,
    );

    let uvprojx_path = ws.join("pinara_f103_keil.uvprojx");
    let original_uvprojx_bytes = std::fs::read(&uvprojx_path).unwrap();
    let original_uvprojx_sha = sha256_hex(&original_uvprojx_bytes);
    let original_main_c = std::fs::read_to_string(ws.join("Core/Src/main.c")).unwrap();
    let original_hdr = std::fs::read_to_string(ws.join("Core/Inc/pinara_f103.h")).unwrap();

    // Read-only production workspace inspection
    let inspection = inspect_workspace_project_readonly(ws.clone(), None, None, CancelToken::new())
        .await
        .expect("inspect keil fixture");
    assert_eq!(
        inspection.active_entry.as_ref().map(|e| e.provider),
        Some(BuildProviderKind::KeilUvprojx)
    );
    let project = inspection.keil_project.expect("parsed UvprojxProject");
    assert_eq!(project.targets.len(), 3);

    let toolchains = ProviderToolchainPaths {
        uv4_executable: Some(uv4_exe),
        ..ProviderToolchainPaths::default()
    };
    let artifact_store = ArtifactStore::new(root.join("artifacts"));
    let locks = BuildDirLockRegistry::new();
    let mut task_seq = 100u64;

    // 1. Clean normal build (`exit 0`) across all 3 real targets: AC5_Debug, AC6_Debug, AC6_CustomSCT
    for (target_name, expected_banner_substr) in [
        ("AC5_Debug", "v5."),
        ("AC6_Debug", "v6."),
        ("AC6_CustomSCT", "v6."),
    ] {
        task_seq += 1;
        let target = project.find_target(target_name).expect(target_name).clone();
        let (ev_tx, _ev_rx) = mpsc::unbounded_channel();
        let (log_tx, mut log_rx) = mpsc::channel(128);
        let t0 = std::time::Instant::now();
        let out = run_keil_build_pipeline(
            KeilBuildRequest {
                task_id: TaskId(task_seq),
                workspace_id: WorkspaceId(1),
                workspace_epoch: WorkspaceEpoch(1),
                trust_state: WorkspaceTrustState::Trusted,
                action: BuildActionKind::RebuildCleanFirst,
                backend_mode: KeilBuildBackendMode::Uv4,
                workspace_root: ws.clone(),
                project: project.clone(),
                target: target.clone(),
                toolchains: toolchains.clone(),
                parallel_jobs: 2,
                build_timeout: DEFAULT_KEIL_BUILD_TIMEOUT,
                log_batch_interval: DEFAULT_LOG_BATCH_INTERVAL,
                artifact_store: Some(artifact_store.clone()),
                memory_layout: Default::default(),
                flash_config: None,
            },
            locks.clone(),
            CancelToken::new(),
            ev_tx,
            log_tx,
        )
        .await;
        let clean_ms = t0.elapsed().as_millis();

        let mut sys_logs = String::new();
        while let Ok(batch) = log_rx.try_recv() {
            for ch in batch.chunks {
                sys_logs.push_str(&ch.text_lossy);
                sys_logs.push('\n');
            }
        }
        println!("[B2-03 UV4] {target_name} clean rebuild: {clean_ms} ms");

        assert_eq!(
            out.summary.status,
            BuildStatus::Succeeded,
            "UV4 clean build failed on {target_name}: {sys_logs}"
        );
        assert_eq!(out.diagnostics.error_count(), 0);
        assert_eq!(out.diagnostics.warning_count(), 0);
        let art = out
            .summary
            .artifact
            .as_ref()
            .expect("captured UV4 .axf artifact");
        assert!(art.supports_full_source_debug());
        let usage = art.memory_usage.as_ref().expect("Keil AXF memory analysis");
        assert!(usage.flash_used_bytes > 0);
        assert!(usage.armlink_program_size.is_some());
        assert!(art.matches_target_identity(&BuildTargetIdentity::for_keil(
            "pinara_f103_keil.uvprojx",
            target_name
        )));

        let build_stdout = String::from_utf8_lossy(
            &out.build_result
                .as_ref()
                .map(|r| r.stdout.clone())
                .unwrap_or_default(),
        )
        .into_owned();
        let banner =
            detect_uv4_invoked_compiler_line(&build_stdout).expect("UV4 compiler banner detected");
        assert!(
            banner.to_ascii_lowercase().contains(expected_banner_substr),
            "unexpected UV4 banner for {target_name}: {banner}"
        );
    }

    // 2. Incremental no-op build via UV4 (`-b`) on AC6_Debug
    {
        task_seq += 1;
        let target = project.find_target("AC6_Debug").unwrap().clone();
        let (ev_tx, _ev_rx) = mpsc::unbounded_channel();
        let (log_tx, _log_rx) = mpsc::channel(128);
        let t0 = std::time::Instant::now();
        let inc_out = run_keil_build_pipeline(
            KeilBuildRequest {
                task_id: TaskId(task_seq),
                workspace_id: WorkspaceId(1),
                workspace_epoch: WorkspaceEpoch(1),
                trust_state: WorkspaceTrustState::Trusted,
                action: BuildActionKind::Build,
                backend_mode: KeilBuildBackendMode::Uv4,
                workspace_root: ws.clone(),
                project: project.clone(),
                target,
                toolchains: toolchains.clone(),
                parallel_jobs: 2,
                build_timeout: DEFAULT_KEIL_BUILD_TIMEOUT,
                log_batch_interval: DEFAULT_LOG_BATCH_INTERVAL,
                artifact_store: Some(artifact_store.clone()),
                memory_layout: Default::default(),
                flash_config: None,
            },
            locks.clone(),
            CancelToken::new(),
            ev_tx,
            log_tx,
        )
        .await;
        println!(
            "[B2-03 UV4] AC6_Debug incremental (-b) build: {} ms",
            t0.elapsed().as_millis()
        );
        assert_eq!(inc_out.summary.status, BuildStatus::Succeeded);
        assert!(inc_out.summary.artifact.is_some());
    }

    // 3. Intentional warning-only build (`UV4` exit code 1 -> `SucceededWithWarnings` + fresh `.axf`)
    std::fs::write(
        ws.join("Core/Src/main.c"),
        format!("#define PINARA_TRIGGER_WARNING 1\n{original_main_c}"),
    )
    .unwrap();
    for (target_name, expected_source) in [
        ("AC5_Debug", DiagnosticSource::KeilAc5),
        ("AC6_Debug", DiagnosticSource::KeilAc6),
        ("AC6_CustomSCT", DiagnosticSource::KeilAc6),
    ] {
        task_seq += 1;
        let target = project.find_target(target_name).unwrap().clone();
        let (ev_tx, _ev_rx) = mpsc::unbounded_channel();
        let (log_tx, _log_rx) = mpsc::channel(128);
        let warn_out = run_keil_build_pipeline(
            KeilBuildRequest {
                task_id: TaskId(task_seq),
                workspace_id: WorkspaceId(1),
                workspace_epoch: WorkspaceEpoch(1),
                trust_state: WorkspaceTrustState::Trusted,
                action: BuildActionKind::Build,
                backend_mode: KeilBuildBackendMode::Uv4,
                workspace_root: ws.clone(),
                project: project.clone(),
                target,
                toolchains: toolchains.clone(),
                parallel_jobs: 2,
                build_timeout: DEFAULT_KEIL_BUILD_TIMEOUT,
                log_batch_interval: DEFAULT_LOG_BATCH_INTERVAL,
                artifact_store: Some(artifact_store.clone()),
                memory_layout: Default::default(),
                flash_config: None,
            },
            locks.clone(),
            CancelToken::new(),
            ev_tx,
            log_tx,
        )
        .await;
        assert_eq!(
            warn_out.summary.status,
            BuildStatus::SucceededWithWarnings,
            "UV4 warning-only build on {target_name} must succeed with warnings"
        );
        assert!(
            warn_out.summary.artifact.is_some(),
            "UV4 exit 1 on {target_name} MUST capture fresh .axf"
        );
        assert!(
            warn_out.diagnostics.items.iter().any(|d| {
                d.source == expected_source
                    && d.severity == DiagnosticSeverity::Warning
                    && d.is_navigable()
                    && d.resolved_path.as_deref().is_some_and(|p| {
                        p.ends_with("Core/Src/main.c") || p.ends_with(r"Core\Src\main.c")
                    })
            }),
            "expected navigable warning diagnostic for {target_name}, got: {:?}",
            warn_out.diagnostics.items
        );
    }

    // 4. Intentional error build (`UV4` exit code 2) while residual `.axf` from previous build remains on disk!
    //    Also inject a header error in `Core/Inc/pinara_f103.h` to verify UV4 AC6 single-line `In file included from...` unwrapping.
    std::fs::write(
        ws.join("Core/Inc/pinara_f103.h"),
        format!("{original_hdr}\ntypedef int pinara_bad_hdr_typedef_init = 1;\n"),
    )
    .unwrap();
    std::fs::write(
        ws.join("Core/Src/main.c"),
        format!("#define PINARA_TRIGGER_ERROR 1\n{original_main_c}"),
    )
    .unwrap();

    for (target_name, expected_source) in [
        ("AC5_Debug", DiagnosticSource::KeilAc5),
        ("AC6_Debug", DiagnosticSource::KeilAc6),
        ("AC6_CustomSCT", DiagnosticSource::KeilAc6),
    ] {
        let target = project.find_target(target_name).unwrap().clone();
        let residual_axf = target.resolve_artifact_abs_path(&ws);
        assert!(
            residual_axf.is_file(),
            "precondition: residual .axf must exist on disk before failing build ({})",
            residual_axf.display()
        );

        task_seq += 1;
        let (ev_tx, _ev_rx) = mpsc::unbounded_channel();
        let (log_tx, _log_rx) = mpsc::channel(128);
        let err_out = run_keil_build_pipeline(
            KeilBuildRequest {
                task_id: TaskId(task_seq),
                workspace_id: WorkspaceId(1),
                workspace_epoch: WorkspaceEpoch(1),
                trust_state: WorkspaceTrustState::Trusted,
                action: BuildActionKind::Build,
                backend_mode: KeilBuildBackendMode::Uv4,
                workspace_root: ws.clone(),
                project: project.clone(),
                target,
                toolchains: toolchains.clone(),
                parallel_jobs: 2,
                build_timeout: DEFAULT_KEIL_BUILD_TIMEOUT,
                log_batch_interval: DEFAULT_LOG_BATCH_INTERVAL,
                artifact_store: Some(artifact_store.clone()),
                memory_layout: Default::default(),
                flash_config: None,
            },
            locks.clone(),
            CancelToken::new(),
            ev_tx,
            log_tx,
        )
        .await;
        assert!(
            matches!(
                err_out.summary.status,
                BuildStatus::Failed {
                    kind: BuildFailureKind::CompileFailed,
                    ..
                }
            ),
            "expected CompileFailed on {target_name}, got: {:?}",
            err_out.summary.status
        );
        assert!(
            err_out.summary.artifact.is_none(),
            "Red Line #2: failed UV4 build on {target_name} MUST NEVER capture residual .axf on disk!"
        );
        assert!(
            err_out.diagnostics.items.iter().any(|d| {
                d.source == expected_source
                    && d.severity == DiagnosticSeverity::Error
                    && d.is_navigable()
                    && d.resolved_path.as_deref().is_some_and(|p| {
                        p.ends_with("Core/Inc/pinara_f103.h")
                            || p.ends_with(r"Core\Inc\pinara_f103.h")
                    })
            }),
            "expected navigable header error in Core/Inc/pinara_f103.h for {target_name}, got: {:?}",
            err_out.diagnostics.items
        );
        assert!(
            err_out.diagnostics.items.iter().any(|d| {
                d.source == expected_source
                    && d.severity == DiagnosticSeverity::Error
                    && d.is_navigable()
                    && d.resolved_path.as_deref().is_some_and(|p| {
                        p.ends_with("Core/Src/main.c") || p.ends_with(r"Core\Src\main.c")
                    })
            }),
            "expected navigable source error in Core/Src/main.c for {target_name}, got: {:?}",
            err_out.diagnostics.items
        );
    }

    // 5. Restore clean sources and verify mid-flight cancellation (`CancelToken` + Windows Job Object) on real `UV4.exe`
    std::fs::write(ws.join("Core/Inc/pinara_f103.h"), &original_hdr).unwrap();
    std::fs::write(ws.join("Core/Src/main.c"), &original_main_c).unwrap();
    {
        task_seq += 1;
        let target = project.find_target("AC6_Debug").unwrap().clone();
        let cancel = CancelToken::new();
        let cancel_trigger = cancel.clone();
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let (log_tx, _log_rx) = mpsc::channel(128);
        tokio::spawn(async move {
            while let Some(ev) = ev_rx.recv().await {
                if matches!(ev, BuildEvent::PhaseChanged(BuildStage::Build)) {
                    tokio::time::sleep(Duration::from_millis(25)).await;
                    cancel_trigger.cancel();
                    break;
                }
            }
        });
        let cancel_out = run_keil_build_pipeline(
            KeilBuildRequest {
                task_id: TaskId(task_seq),
                workspace_id: WorkspaceId(1),
                workspace_epoch: WorkspaceEpoch(1),
                trust_state: WorkspaceTrustState::Trusted,
                action: BuildActionKind::RebuildCleanFirst,
                backend_mode: KeilBuildBackendMode::Uv4,
                workspace_root: ws.clone(),
                project: project.clone(),
                target,
                toolchains,
                parallel_jobs: 2,
                build_timeout: DEFAULT_KEIL_BUILD_TIMEOUT,
                log_batch_interval: DEFAULT_LOG_BATCH_INTERVAL,
                artifact_store: None,
                memory_layout: Default::default(),
                flash_config: None,
            },
            locks,
            cancel,
            ev_tx,
            log_tx,
        )
        .await;
        assert!(
            matches!(cancel_out.summary.status, BuildStatus::Cancelled { .. }),
            "expected real UV4 build to cancel cleanly, got: {:?}",
            cancel_out.summary.status
        );
        assert!(cancel_out.summary.artifact.is_none());
        if let Some(res) = &cancel_out.build_result {
            assert!(
                res.job_cleanup_error.is_none(),
                "Windows Job Object cleanup error: {:?}",
                res.job_cleanup_error
            );
        }
    }

    // 6. Strict invariance: `.uvprojx` bytes must remain 100% untouched across all inspections, builds, and cancellation!
    let after_uvprojx_bytes = std::fs::read(&uvprojx_path).unwrap();
    assert_eq!(
        sha256_hex(&after_uvprojx_bytes),
        original_uvprojx_sha,
        ".uvprojx content was mutated during provider operations!"
    );

    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(windows)]
#[tokio::test]
#[ignore = "requires local reference projects in fixtures/projects and Keil UV4"]
async fn real_keil_derived_ninja_full_incremental_timings_and_elf_pt_load_parity_with_uv4() {
    let Some(uv4_exe) = find_host_binary(&["E:/Keil_v5/UV4/UV4.exe", "C:/Keil_v5/UV4/UV4.exe"])
    else {
        return;
    };
    let Some(ninja_exe) = find_host_binary(&[
        "C:/Users/Administrator/AppData/Local/Microsoft/WinGet/Links/ninja.exe",
        "C:/Program Files/CMake/bin/ninja.exe",
    ]) else {
        return;
    };

    // Use a directory path containing spaces to verify Windows `ninja.exe` space-path quoting & AC5 depfiles!
    let root = unique_temp_dir("real-keil-ninja");
    let ws = root.join("keil space workspace").join("stm32f103_keil_c");
    copy_dir_recursive(
        &repo_root_dir().join("fixtures/projects/stm32f103_keil_c"),
        &ws,
    );

    // Configure ONLY `uv4_executable` + `ninja_executable` to verify zero-TOOLS.INI auto-linking of
    // `armcc.exe`, `armclang.exe`, `armlink.exe`, and `ARM/Packs`!
    let toolchains = ProviderToolchainPaths {
        uv4_executable: Some(uv4_exe),
        ninja_executable: Some(ninja_exe),
        ..ProviderToolchainPaths::default()
    };

    let uvprojx_xml = std::fs::read_to_string(ws.join("pinara_f103_keil.uvprojx")).unwrap();
    let project = parse_uvprojx_str(&uvprojx_xml, "pinara_f103_keil.uvprojx").unwrap();

    // A. Verify empty `<RTE>` tags, excluded `<targetInfo excluded="1"/>`, and header-only `CMSIS::CORE`
    //    NEVER block Derived Ninja admission!
    {
        let xml_empty_and_excluded_rte = uvprojx_xml.replace(
            "</Targets>",
            "</Targets>\n  <RTE>\n    <apis />\n    <components>\n      <component Cclass=\"CMSIS\" Cgroup=\"CORE\" Cvendor=\"ARM\" Cversion=\"6.1.0\">\n        <targetInfos>\n          <targetInfo name=\"AC6_Debug\" />\n        </targetInfos>\n      </component>\n      <component Cclass=\"CMSIS\" Cgroup=\"RTOS2\" Csub=\"Keil RTX5\" Cvendor=\"ARM\" Cversion=\"5.9.0\">\n        <targetInfos>\n          <targetInfo excluded=\"1\" name=\"AC6_Debug\" />\n        </targetInfos>\n      </component>\n    </components>\n    <files />\n  </RTE>",
        );
        let proj_rte_ok =
            parse_uvprojx_str(&xml_empty_and_excluded_rte, "pinara_f103_keil.uvprojx").unwrap();
        let tgt_ok = proj_rte_ok.find_target("AC6_Debug").unwrap();
        assert!(
            matches!(
                evaluate_keil_ninja_admission(&ws, &proj_rte_ok, tgt_ok, &toolchains),
                KeilNinjaAdmission::Admitted(_)
            ),
            "empty <RTE>, header-only CMSIS::CORE, and excluded RTOS2 component must NOT block Derived Ninja"
        );
    }

    // B. Verify unsupported targets (`<Ropi>1`, `<v6Lto>1`, active `CMSIS::RTOS2`) reject pre-flight with explicit reasons!
    {
        let xml_ropi = uvprojx_xml.replacen("<Ropi>0</Ropi>", "<Ropi>1</Ropi>", 1);
        let proj_ropi = parse_uvprojx_str(&xml_ropi, "pinara_f103_keil.uvprojx").unwrap();
        match evaluate_keil_ninja_admission(&ws, &proj_ropi, &proj_ropi.targets[0], &toolchains) {
            KeilNinjaAdmission::FallbackToUv4 { reasons } => {
                assert!(reasons.iter().any(|r| r.contains("ROPI/RWPI")));
            }
            KeilNinjaAdmission::Admitted(_) => panic!("ROPI target must route to UV4 pre-flight"),
        }

        let xml_active_rtos = uvprojx_xml.replace(
            "</Targets>",
            "</Targets>\n  <RTE><components><component Cclass=\"CMSIS\" Cgroup=\"RTOS2\" Cvendor=\"ARM\" Cversion=\"5.9.0\"><targetInfos><targetInfo name=\"AC6_Debug\"/></targetInfos></component></components></RTE>",
        );
        let proj_rtos = parse_uvprojx_str(&xml_active_rtos, "pinara_f103_keil.uvprojx").unwrap();
        let tgt_rtos = proj_rtos.find_target("AC6_Debug").unwrap();
        match evaluate_keil_ninja_admission(&ws, &proj_rtos, tgt_rtos, &toolchains) {
            KeilNinjaAdmission::FallbackToUv4 { reasons } => {
                assert!(reasons.iter().any(|r| r.contains("CMSIS::RTOS2")));
            }
            KeilNinjaAdmission::Admitted(_) => {
                panic!("active CMSIS::RTOS2 component must route to UV4 pre-flight")
            }
        }
    }

    // C. Full & incremental timing + ELF32 interrupt vector table & PT_LOAD byte-for-byte parity vs real UV4.exe
    let locks = BuildDirLockRegistry::new();
    let artifact_store = ArtifactStore::new(root.join("artifacts"));
    let original_main_c = std::fs::read_to_string(ws.join("Core/Src/main.c")).unwrap();
    let mut task_seq = 200u64;

    for (target_name, expected_pt_load_count) in [
        ("AC5_Debug", 1usize),
        ("AC6_Debug", 1usize),
        ("AC6_CustomSCT", 2usize),
    ] {
        let target = project.find_target(target_name).unwrap().clone();

        // 1) UV4 clean build
        task_seq += 1;
        let (ev_tx, _ev_rx) = mpsc::unbounded_channel();
        let (log_tx, _log_rx) = mpsc::channel(128);
        let t_uv4_full = std::time::Instant::now();
        let uv4_out = run_keil_build_pipeline(
            KeilBuildRequest {
                task_id: TaskId(task_seq),
                workspace_id: WorkspaceId(1),
                workspace_epoch: WorkspaceEpoch(1),
                trust_state: WorkspaceTrustState::Trusted,
                action: BuildActionKind::RebuildCleanFirst,
                backend_mode: KeilBuildBackendMode::Uv4,
                workspace_root: ws.clone(),
                project: project.clone(),
                target: target.clone(),
                toolchains: toolchains.clone(),
                parallel_jobs: 2,
                build_timeout: DEFAULT_KEIL_BUILD_TIMEOUT,
                log_batch_interval: DEFAULT_LOG_BATCH_INTERVAL,
                artifact_store: Some(artifact_store.clone()),
                memory_layout: Default::default(),
                flash_config: None,
            },
            locks.clone(),
            CancelToken::new(),
            ev_tx,
            log_tx,
        )
        .await;
        let uv4_full_ms = t_uv4_full.elapsed().as_millis();
        assert_eq!(uv4_out.summary.status, BuildStatus::Succeeded);
        let uv4_axf_path = uv4_out
            .summary
            .artifact
            .as_ref()
            .unwrap()
            .snapshot_elf_path
            .clone();
        let uv4_elf_bytes = std::fs::read(&uv4_axf_path).unwrap();

        // 2) UV4 incremental build
        task_seq += 1;
        let (ev_tx, _ev_rx) = mpsc::unbounded_channel();
        let (log_tx, _log_rx) = mpsc::channel(128);
        let t_uv4_inc = std::time::Instant::now();
        let uv4_inc = run_keil_build_pipeline(
            KeilBuildRequest {
                task_id: TaskId(task_seq),
                workspace_id: WorkspaceId(1),
                workspace_epoch: WorkspaceEpoch(1),
                trust_state: WorkspaceTrustState::Trusted,
                action: BuildActionKind::Build,
                backend_mode: KeilBuildBackendMode::Uv4,
                workspace_root: ws.clone(),
                project: project.clone(),
                target: target.clone(),
                toolchains: toolchains.clone(),
                parallel_jobs: 2,
                build_timeout: DEFAULT_KEIL_BUILD_TIMEOUT,
                log_batch_interval: DEFAULT_LOG_BATCH_INTERVAL,
                artifact_store: Some(artifact_store.clone()),
                memory_layout: Default::default(),
                flash_config: None,
            },
            locks.clone(),
            CancelToken::new(),
            ev_tx,
            log_tx,
        )
        .await;
        let uv4_inc_ms = t_uv4_inc.elapsed().as_millis();
        assert_eq!(uv4_inc.summary.status, BuildStatus::Succeeded);

        // 3) Opt-in Derived Ninja clean build
        task_seq += 1;
        let (ev_tx, _ev_rx) = mpsc::unbounded_channel();
        let (log_tx, mut log_rx) = mpsc::channel(128);
        let t_ninja_full = std::time::Instant::now();
        let ninja_out = run_keil_build_pipeline(
            KeilBuildRequest {
                task_id: TaskId(task_seq),
                workspace_id: WorkspaceId(1),
                workspace_epoch: WorkspaceEpoch(1),
                trust_state: WorkspaceTrustState::Trusted,
                action: BuildActionKind::RebuildCleanFirst,
                backend_mode: KeilBuildBackendMode::DerivedNinja,
                workspace_root: ws.clone(),
                project: project.clone(),
                target: target.clone(),
                toolchains: toolchains.clone(),
                parallel_jobs: 2,
                build_timeout: DEFAULT_KEIL_BUILD_TIMEOUT,
                log_batch_interval: DEFAULT_LOG_BATCH_INTERVAL,
                artifact_store: Some(artifact_store.clone()),
                memory_layout: Default::default(),
                flash_config: None,
            },
            locks.clone(),
            CancelToken::new(),
            ev_tx,
            log_tx,
        )
        .await;
        let ninja_full_ms = t_ninja_full.elapsed().as_millis();
        let mut ninja_logs = String::new();
        while let Ok(batch) = log_rx.try_recv() {
            for ch in batch.chunks {
                ninja_logs.push_str(&ch.text_lossy);
                ninja_logs.push('\n');
            }
        }
        assert_eq!(
            ninja_out.summary.status,
            BuildStatus::Succeeded,
            "Derived Ninja clean build failed on {target_name}: {ninja_logs}"
        );
        assert!(
            ninja_out
                .summary
                .build_dir
                .to_string_lossy()
                .contains(".pinara"),
            "Derived Ninja must build inside .pinara/derived/<slug>/ninja, got: {}",
            ninja_out.summary.build_dir.display()
        );
        let ninja_axf_path = ninja_out
            .summary
            .artifact
            .as_ref()
            .unwrap()
            .snapshot_elf_path
            .clone();
        let ninja_elf_bytes = std::fs::read(&ninja_axf_path).unwrap();

        // 4) Derived Ninja incremental no-op build
        task_seq += 1;
        let (ev_tx, _ev_rx) = mpsc::unbounded_channel();
        let (log_tx, _log_rx) = mpsc::channel(128);
        let t_ninja_noop = std::time::Instant::now();
        let ninja_noop = run_keil_build_pipeline(
            KeilBuildRequest {
                task_id: TaskId(task_seq),
                workspace_id: WorkspaceId(1),
                workspace_epoch: WorkspaceEpoch(1),
                trust_state: WorkspaceTrustState::Trusted,
                action: BuildActionKind::Build,
                backend_mode: KeilBuildBackendMode::DerivedNinja,
                workspace_root: ws.clone(),
                project: project.clone(),
                target: target.clone(),
                toolchains: toolchains.clone(),
                parallel_jobs: 2,
                build_timeout: DEFAULT_KEIL_BUILD_TIMEOUT,
                log_batch_interval: DEFAULT_LOG_BATCH_INTERVAL,
                artifact_store: Some(artifact_store.clone()),
                memory_layout: Default::default(),
                flash_config: None,
            },
            locks.clone(),
            CancelToken::new(),
            ev_tx,
            log_tx,
        )
        .await;
        let ninja_noop_ms = t_ninja_noop.elapsed().as_millis();
        assert_eq!(ninja_noop.summary.status, BuildStatus::Succeeded);

        // 5) Derived Ninja 1-file incremental recompile (touch `Core/Src/main.c` with trailing comment, then restore)
        std::fs::write(
            ws.join("Core/Src/main.c"),
            format!("{original_main_c}\n/* incremental touch */\n"),
        )
        .unwrap();
        task_seq += 1;
        let (ev_tx, _ev_rx) = mpsc::unbounded_channel();
        let (log_tx, _log_rx) = mpsc::channel(128);
        let t_ninja_touch = std::time::Instant::now();
        let ninja_touch = run_keil_build_pipeline(
            KeilBuildRequest {
                task_id: TaskId(task_seq),
                workspace_id: WorkspaceId(1),
                workspace_epoch: WorkspaceEpoch(1),
                trust_state: WorkspaceTrustState::Trusted,
                action: BuildActionKind::Build,
                backend_mode: KeilBuildBackendMode::DerivedNinja,
                workspace_root: ws.clone(),
                project: project.clone(),
                target: target.clone(),
                toolchains: toolchains.clone(),
                parallel_jobs: 2,
                build_timeout: DEFAULT_KEIL_BUILD_TIMEOUT,
                log_batch_interval: DEFAULT_LOG_BATCH_INTERVAL,
                artifact_store: None,
                memory_layout: Default::default(),
                flash_config: None,
            },
            locks.clone(),
            CancelToken::new(),
            ev_tx,
            log_tx,
        )
        .await;
        let ninja_touch_ms = t_ninja_touch.elapsed().as_millis();
        assert_eq!(ninja_touch.summary.status, BuildStatus::Succeeded);
        std::fs::write(ws.join("Core/Src/main.c"), &original_main_c).unwrap();

        // 6) Compare ELF32 interrupt vector table & all PT_LOAD segments byte-for-byte!
        let uv4_segs = extract_elf32_load_segments(&uv4_elf_bytes);
        let ninja_segs = extract_elf32_load_segments(&ninja_elf_bytes);
        assert_eq!(uv4_segs.len(), expected_pt_load_count);
        assert_eq!(ninja_segs.len(), expected_pt_load_count);

        let initial_sp = u32::from_le_bytes(ninja_segs[0].bytes[0..4].try_into().unwrap());
        let reset_vec = u32::from_le_bytes(ninja_segs[0].bytes[4..8].try_into().unwrap());
        assert_eq!(initial_sp, 0x2000_5000, "STM32F103 initial MSP mismatch");
        assert_eq!(reset_vec & 1, 1, "Reset_Handler must have Thumb bit set");
        assert_eq!(
            &uv4_segs[0].bytes[0..64],
            &ninja_segs[0].bytes[0..64],
            "16-entry Cortex-M3 vector table mismatch on {target_name}"
        );
        if target_name == "AC6_CustomSCT" {
            let sct_banner =
                u32::from_le_bytes(ninja_segs[0].bytes[0x40..0x44].try_into().unwrap());
            assert_eq!(sct_banner, 0x5343_5431);
            assert_eq!(ninja_segs[1].p_paddr, 0x0800_0400);
        }

        for (seg_idx, (u_seg, n_seg)) in uv4_segs.iter().zip(ninja_segs.iter()).enumerate() {
            println!(
                "[B2-06 PARITY] {target_name} PT_LOAD[{seg_idx}] paddr=0x{:08X} filesz=0x{:X} memsz=0x{:X} sha256={}",
                n_seg.p_paddr,
                n_seg.bytes.len(),
                n_seg.p_memsz,
                sha256_hex(&n_seg.bytes)
            );
            assert_eq!(
                u_seg, n_seg,
                "PT_LOAD[{seg_idx}] bytes/headers differ between UV4 and Derived Ninja on {target_name}"
            );
        }

        println!(
            "[B2-06 TIMING] {target_name}: UV4(full={uv4_full_ms}ms, inc={uv4_inc_ms}ms) vs DerivedNinja(full={ninja_full_ms}ms, noop={ninja_noop_ms}ms, 1file={ninja_touch_ms}ms)"
        );
    }

    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(windows)]
#[tokio::test]
#[ignore = "requires local reference projects in fixtures/projects and Keil UV4"]
async fn real_cmake_makefile_and_keil_clangd_cross_file_navigation_and_macros() {
    let Some(clangd_bin) = find_host_binary(&["C:/Program Files/LLVM/bin/clangd.exe"]) else {
        return;
    };
    let Some(cmake_bin) = find_host_binary(&["C:/Program Files/CMake/bin/cmake.exe"]) else {
        return;
    };
    let Some(ninja_bin) = find_host_binary(&[
        "C:/Users/Administrator/AppData/Local/Microsoft/WinGet/Links/ninja.exe",
        "C:/Program Files/CMake/bin/ninja.exe",
    ]) else {
        return;
    };
    let Some(arm_gcc_bin) = find_host_binary(&[
        "E:/Toolchains/Arm GNU Toolchain arm-none-eabi/bin/arm-none-eabi-gcc.exe",
    ]) else {
        return;
    };
    let Some(make_bin) = find_host_binary(&[
        "E:/Toolchains/mingw64/bin/mingw32-make.exe",
        "C:/msys64/mingw64/bin/mingw32-make.exe",
    ]) else {
        return;
    };
    let Some(uv4_bin) = find_host_binary(&["E:/Keil_v5/UV4/UV4.exe", "C:/Keil_v5/UV4/UV4.exe"])
    else {
        return;
    };

    let root = unique_temp_dir("real-l2-01-all-providers");
    let locks = BuildDirLockRegistry::new();

    // Helper to wait for `Initialized` and `DiagnosticsPublished` on `LspService`
    async fn start_clangd_and_open(
        ws: &Path,
        ready: Box<pinara_core::LspBindingReady>,
        doc_path: &Path,
        doc_text: &str,
        session_num: u64,
    ) -> (
        pinara_engine::lsp::LspServiceHandle,
        Vec<pinara_core::LspPublishedDiagnostic>,
    ) {
        let proc_cfg = ready.config.into_process_config().expect("clangd config");
        let (service, mut events) = LspService::spawn(&tokio::runtime::Handle::current());
        service.start_session(LspStartSessionRequest {
            session_id: LspSessionId(session_num),
            workspace_id: WorkspaceId(1),
            workspace_epoch: WorkspaceEpoch(1),
            workspace_root: ws.to_path_buf(),
            config: proc_cfg,
            target_key: Some(ready.target_key),
            preferred_encodings: vec![LspPositionEncoding::Utf16],
        });

        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        let mut initialized = false;
        while tokio::time::Instant::now() < deadline {
            if let Ok(Some(evt)) = tokio::time::timeout(Duration::from_secs(5), events.recv()).await
                && matches!(evt, LspServiceEvent::Initialized { .. })
            {
                initialized = true;
                break;
            }
        }
        assert!(
            initialized,
            "clangd session {session_num} failed to initialize"
        );

        service.open_document(LspOpenDocument {
            document_id: DocumentId(1),
            path: doc_path.to_path_buf(),
            encoding: TextEncoding::Utf8 { bom: false },
            document_version: 1,
            text: doc_text.to_string(),
            language_id_override: None,
        });

        let diag_deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        let mut diags = None;
        while tokio::time::Instant::now() < diag_deadline {
            if let Ok(Some(evt)) = tokio::time::timeout(Duration::from_secs(5), events.recv()).await
                && let LspServiceEvent::DiagnosticsPublished { params, .. } = evt
            {
                diags = Some(params.diagnostics);
                break;
            }
        }
        (service, diags.expect("clangd diagnostics published"))
    }

    // =========================================================================
    // 1. Real CMake (`stm32f103_minimal_c`, preset `LiveWatchRtt`) + `clangd`
    // =========================================================================
    {
        let cmake_ws = root.join("stm32f103_minimal_c");
        copy_dir_recursive(
            &repo_root_dir().join("fixtures/projects/stm32f103_minimal_c"),
            &cmake_ws,
        );
        let insp =
            inspect_workspace_project_readonly(cmake_ws.clone(), None, None, CancelToken::new())
                .await
                .expect("inspect cmake fixture");
        assert_eq!(
            insp.active_entry.as_ref().map(|e| e.provider),
            Some(BuildProviderKind::Cmake)
        );
        let preset = insp
            .cmake
            .presets
            .find_configure_preset("LiveWatchRtt")
            .expect("LiveWatchRtt preset")
            .clone();
        let build_preset = insp
            .cmake
            .presets
            .build_presets_for_configure("LiveWatchRtt")
            .into_iter()
            .next()
            .cloned();

        let mut req = CmakeBuildRequest::new(
            TaskId(301),
            WorkspaceId(1),
            WorkspaceEpoch(1),
            BuildActionKind::ConfigureAndBuild,
            cmake_bin.clone(),
            cmake_ws.clone(),
            preset,
        );
        req.build_preset = build_preset;
        req.parallel_jobs = 2;
        req.extra_path_dirs = vec![
            ninja_bin.parent().unwrap().to_path_buf(),
            arm_gcc_bin.parent().unwrap().to_path_buf(),
        ];
        let (ev_tx, _ev_rx) = mpsc::unbounded_channel();
        let (log_tx, _log_rx) = mpsc::channel(128);
        let cmake_out =
            run_cmake_build_pipeline(req, locks.clone(), CancelToken::new(), ev_tx, log_tx).await;
        assert_eq!(cmake_out.summary.status, BuildStatus::Succeeded);
        let file_api = cmake_out.file_api.expect("CMake File API snapshot");

        let ready = match plan_clangd_binding(
            &cmake_ws,
            WorkspaceTrustState::Trusted,
            Some(&clangd_bin),
            Some(&arm_gcc_bin),
            Some(&file_api),
            Some("LiveWatchRtt"),
            None,
        ) {
            LspBindingPlan::Ready(r) => r,
            other => panic!("expected CMake Ready clangd binding, got {other:?}"),
        };

        let main_c_path = cmake_ws.join("main.c");
        let main_c_text = std::fs::read_to_string(&main_c_path).unwrap();
        let (service, diags) =
            start_clangd_and_open(&cmake_ws, ready, &main_c_path, &main_c_text, 301).await;
        let errs: Vec<_> = diags
            .iter()
            .filter(|d| d.severity == pinara_core::LspDiagnosticSeverity::Error)
            .collect();
        assert!(errs.is_empty(), "CMake main.c clangd errors: {errs:?}");

        // Hover on `PINARA_F103_DIAG_ON_TICK` (line 28 -> 0-based 27, col 14) verifies `PINARA_F103_DIAG_MODE=1` macro!
        let hover = service
            .request_hover(
                DocumentId(1),
                LspPosition::new(27, 14),
                Some(Duration::from_secs(10)),
                None,
            )
            .await
            .unwrap();
        match hover {
            LspFeatureOutcome::Fresh {
                value: Some(info), ..
            } => {
                assert!(
                    info.contents_markdown.contains("pinara_diag_on_tick"),
                    "LiveWatchRtt preset must activate PINARA_F103_DIAG_MODE=1 branch, got hover: {}",
                    info.contents_markdown
                );
            }
            other => panic!("expected Fresh CMake macro hover, got {other:?}"),
        }

        // Cross-file definition jump: `PINARA_F103_DIAG_ON_TICK` -> `pinara_f103_diag.h`
        let def = service
            .request_definition(
                DocumentId(1),
                LspPosition::new(27, 14),
                Some(Duration::from_secs(10)),
                None,
            )
            .await
            .unwrap();
        match def {
            LspFeatureOutcome::Fresh { value: locs, .. } => {
                assert!(
                    locs.iter().any(|l| l
                        .target_uri
                        .to_ascii_lowercase()
                        .contains("pinara_f103_diag.h")),
                    "expected CMake definition jump to pinara_f103_diag.h, got: {locs:?}"
                );
            }
            other => panic!("expected Fresh CMake definition, got {other:?}"),
        }
        service.stop_session().await;
    }

    // =========================================================================
    // 2. Real Makefile (`stm32f103_makefile_c`) build + derived `clangd`
    // =========================================================================
    {
        let make_ws = root.join("stm32f103_makefile_c");
        copy_dir_recursive(
            &repo_root_dir().join("fixtures/projects/stm32f103_makefile_c"),
            &make_ws,
        );
        let insp =
            inspect_workspace_project_readonly(make_ws.clone(), None, None, CancelToken::new())
                .await
                .expect("inspect makefile fixture");
        assert_eq!(
            insp.active_entry.as_ref().map(|e| e.provider),
            Some(BuildProviderKind::Makefile)
        );
        let make_proj = insp.makefile_project.expect("parsed MakefileProject");
        // Verify `-MF"$(@:%.o=%.d)"` did NOT swallow `-ffreestanding` or any subsequent flag!
        assert!(
            !make_proj
                .c_flags
                .iter()
                .any(|f| f == "-MF" || f.starts_with("-MF")),
            "empty -MF dependency flag must be stripped cleanly: {:?}",
            make_proj.c_flags
        );
        assert!(make_proj.c_flags.contains(&"-ffreestanding".to_string()));

        let make_tc = ProviderToolchainPaths {
            gnu_make_executable: Some(make_bin),
            arm_gcc_executable: Some(arm_gcc_bin.clone()),
            ..ProviderToolchainPaths::default()
        };
        let (ev_tx, _ev_rx) = mpsc::unbounded_channel();
        let (log_tx, _log_rx) = mpsc::channel(128);
        let make_out = run_makefile_build_pipeline(
            MakefileBuildRequest {
                task_id: TaskId(302),
                workspace_id: WorkspaceId(1),
                workspace_epoch: WorkspaceEpoch(1),
                trust_state: WorkspaceTrustState::Trusted,
                action: BuildActionKind::RebuildCleanFirst,
                workspace_root: make_ws.clone(),
                project: make_proj.clone(),
                goal: "all".to_string(),
                toolchains: make_tc,
                make_variables: Default::default(),
                parallel_jobs: 2,
                build_timeout: DEFAULT_MAKEFILE_BUILD_TIMEOUT,
                log_batch_interval: DEFAULT_LOG_BATCH_INTERVAL,
                artifact_store: Some(ArtifactStore::new(root.join("make_artifacts"))),
                memory_layout: Default::default(),
                flash_config: None,
            },
            locks.clone(),
            CancelToken::new(),
            ev_tx,
            log_tx,
        )
        .await;
        assert_eq!(make_out.summary.status, BuildStatus::Succeeded);
        assert!(
            make_out
                .summary
                .artifact
                .as_ref()
                .is_some_and(BuildArtifact::supports_full_source_debug)
        );

        let make_db = generate_makefile_derived_clangd_db(
            make_ws.clone(),
            make_proj,
            "all".to_string(),
            Some(arm_gcc_bin.clone()),
        )
        .await
        .expect("generate makefile derived db");
        let active_id = BuildTargetIdentity::for_makefile("Makefile", "all");
        let ready = match plan_derived_clangd_binding(
            &make_ws,
            WorkspaceTrustState::Trusted,
            Some(&clangd_bin),
            Some(&make_db),
            Some(&active_id),
        ) {
            LspBindingPlan::Ready(r) => r,
            other => panic!("expected Makefile Ready clangd binding, got {other:?}"),
        };

        let main_c_path = make_ws.join("Core/Src/main.c");
        let main_c_text = std::fs::read_to_string(&main_c_path).unwrap();
        let (service, diags) =
            start_clangd_and_open(&make_ws, ready, &main_c_path, &main_c_text, 302).await;
        let errs: Vec<_> = diags
            .iter()
            .filter(|d| d.severity == pinara_core::LspDiagnosticSeverity::Error)
            .collect();
        assert!(errs.is_empty(), "Makefile main.c clangd errors: {errs:?}");

        // Hover & cross-file definition on `PINARA_BOOT_MAGIC` (line 5 -> 0-based 4, col 38) -> `Core/Inc/main.h`
        let hover = service
            .request_hover(
                DocumentId(1),
                LspPosition::new(4, 38),
                Some(Duration::from_secs(10)),
                None,
            )
            .await
            .unwrap();
        match hover {
            LspFeatureOutcome::Fresh {
                value: Some(info), ..
            } => {
                assert!(
                    info.contents_markdown.contains("0x50494E41"),
                    "unexpected Makefile PINARA_BOOT_MAGIC hover: {}",
                    info.contents_markdown
                );
            }
            other => panic!("expected Fresh Makefile macro hover, got {other:?}"),
        }
        let def = service
            .request_definition(
                DocumentId(1),
                LspPosition::new(4, 38),
                Some(Duration::from_secs(10)),
                None,
            )
            .await
            .unwrap();
        match def {
            LspFeatureOutcome::Fresh { value: locs, .. } => {
                assert!(
                    locs.iter().any(|l| l
                        .target_uri
                        .to_ascii_lowercase()
                        .contains("core/inc/main.h")),
                    "expected Makefile definition jump to Core/Inc/main.h, got: {locs:?}"
                );
            }
            other => panic!("expected Fresh Makefile definition, got {other:?}"),
        }
        service.stop_session().await;
    }

    // =========================================================================
    // 3. Real Keil (`stm32f103_keil_c`: `AC5_Debug` + Pack `stm32f10x.h` & `AC6_CustomSCT`) + `clangd`
    // =========================================================================
    {
        let keil_ws = root.join("stm32f103_keil_c");
        copy_dir_recursive(
            &repo_root_dir().join("fixtures/projects/stm32f103_keil_c"),
            &keil_ws,
        );
        let insp =
            inspect_workspace_project_readonly(keil_ws.clone(), None, None, CancelToken::new())
                .await
                .expect("inspect keil fixture");
        let keil_proj = insp.keil_project.expect("parsed UvprojxProject");
        let keil_tc = ProviderToolchainPaths {
            uv4_executable: Some(uv4_bin),
            ..ProviderToolchainPaths::default()
        };

        // 3a) Keil `AC5_Debug` (including real CMSIS-Pack `stm32f10x.h` + `.pdsc` `STM32F10X_MD`)
        let ac5_target = keil_proj.find_target("AC5_Debug").unwrap().clone();
        let ac5_db = generate_keil_derived_clangd_db(
            keil_ws.clone(),
            keil_proj.clone(),
            ac5_target,
            keil_tc.clone(),
        )
        .await
        .expect("generate Keil AC5 derived db");
        assert!(ac5_db.query_drivers.is_empty());
        let ac5_json = std::fs::read_to_string(&ac5_db.compile_commands.path).unwrap();
        assert!(
            ac5_json.contains("-DSTM32F10X_MD"),
            "DFP .pdsc implicit device macro STM32F10X_MD must be injected: {ac5_json}"
        );
        assert!(
            !ac5_json.contains("-Wno-unknown-Warning-option"),
            "must use lowercase -Wno-unknown-warning-option"
        );

        let ac5_id = BuildTargetIdentity::for_keil("pinara_f103_keil.uvprojx", "AC5_Debug");
        let ac5_ready = match plan_derived_clangd_binding(
            &keil_ws,
            WorkspaceTrustState::Trusted,
            Some(&clangd_bin),
            Some(&ac5_db),
            Some(&ac5_id),
        ) {
            LspBindingPlan::Ready(r) => r,
            other => panic!("expected Keil AC5 Ready clangd binding, got {other:?}"),
        };

        let main_c_path = keil_ws.join("Core/Src/main.c");
        let base_main_c = std::fs::read_to_string(&main_c_path).unwrap();
        let ac5_probe_text = format!(
            "{base_main_c}\n#include \"stm32f10x.h\"\nuint32_t pinara_ac5_pack_probe(void) {{ return RCC->APB2ENR & RCC_APB2ENR_IOPCEN; }}\n"
        );
        let (ac5_srv, ac5_diags) =
            start_clangd_and_open(&keil_ws, ac5_ready, &main_c_path, &ac5_probe_text, 303).await;
        let ac5_errs: Vec<_> = ac5_diags
            .iter()
            .filter(|d| d.severity == pinara_core::LspDiagnosticSeverity::Error)
            .collect();
        assert!(
            ac5_errs.is_empty(),
            "Keil AC5 + CMSIS 6 + DFP stm32f10x.h must have 0 clangd errors, got: {ac5_errs:?}"
        );

        // Hover on `PINARA_NOP` (line 21 -> 0-based 20, col 12) confirms `#if defined(__CC_ARM)` -> `__nop()`
        let ac5_hover = ac5_srv
            .request_hover(
                DocumentId(1),
                LspPosition::new(20, 12),
                Some(Duration::from_secs(10)),
                None,
            )
            .await
            .unwrap();
        match ac5_hover {
            LspFeatureOutcome::Fresh {
                value: Some(info), ..
            } => {
                assert!(
                    info.contents_markdown.contains("__nop"),
                    "AC5 target must activate __CC_ARM branch (__nop), got: {}",
                    info.contents_markdown
                );
            }
            other => panic!("expected Fresh Keil AC5 hover, got {other:?}"),
        }

        // Cross-file definition jump: `PINARA_BOOT_MAGIC` -> `Core/Inc/pinara_f103.h`
        let ac5_def = ac5_srv
            .request_definition(
                DocumentId(1),
                LspPosition::new(3, 38),
                Some(Duration::from_secs(10)),
                None,
            )
            .await
            .unwrap();
        match ac5_def {
            LspFeatureOutcome::Fresh { value: locs, .. } => {
                assert!(
                    locs.iter()
                        .any(|l| l.target_uri.to_ascii_lowercase().contains("pinara_f103.h")),
                    "expected Keil AC5 definition jump to Core/Inc/pinara_f103.h, got: {locs:?}"
                );
            }
            other => panic!("expected Fresh Keil AC5 definition, got {other:?}"),
        }

        // Cross-file definition jump into DFP Pack header `stm32f10x.h` on `RCC_APB2ENR_IOPCEN`!
        let probe_line_idx = ac5_probe_text
            .lines()
            .position(|l| l.contains("RCC_APB2ENR_IOPCEN"))
            .unwrap() as u32;
        let probe_col_idx = ac5_probe_text
            .lines()
            .nth(probe_line_idx as usize)
            .unwrap()
            .find("RCC_APB2ENR_IOPCEN")
            .unwrap() as u32
            + 4;
        let pack_def = ac5_srv
            .request_definition(
                DocumentId(1),
                LspPosition::new(probe_line_idx, probe_col_idx),
                Some(Duration::from_secs(10)),
                None,
            )
            .await
            .unwrap();
        match pack_def {
            LspFeatureOutcome::Fresh { value: locs, .. } => {
                assert!(
                    locs.iter()
                        .any(|l| l.target_uri.to_ascii_lowercase().contains("stm32f10x.h")),
                    "expected definition jump into Keil Pack stm32f10x.h, got: {locs:?}"
                );
            }
            other => panic!("expected Fresh Keil Pack definition, got {other:?}"),
        }
        ac5_srv.stop_session().await;

        // 3b) Keil `AC6_CustomSCT` (`PINARA_CUSTOM_SCT` defined, `__CC_ARM` NOT defined)
        let ac6_target = keil_proj.find_target("AC6_CustomSCT").unwrap().clone();
        let ac6_db =
            generate_keil_derived_clangd_db(keil_ws.clone(), keil_proj, ac6_target, keil_tc)
                .await
                .expect("generate Keil AC6_CustomSCT derived db");
        let ac6_id = BuildTargetIdentity::for_keil("pinara_f103_keil.uvprojx", "AC6_CustomSCT");
        let ac6_ready = match plan_derived_clangd_binding(
            &keil_ws,
            WorkspaceTrustState::Trusted,
            Some(&clangd_bin),
            Some(&ac6_db),
            Some(&ac6_id),
        ) {
            LspBindingPlan::Ready(r) => r,
            other => panic!("expected Keil AC6_CustomSCT Ready clangd binding, got {other:?}"),
        };

        let (ac6_srv, ac6_diags) =
            start_clangd_and_open(&keil_ws, ac6_ready, &main_c_path, &base_main_c, 304).await;
        let ac6_errs: Vec<_> = ac6_diags
            .iter()
            .filter(|d| d.severity == pinara_core::LspDiagnosticSeverity::Error)
            .collect();
        assert!(
            ac6_errs.is_empty(),
            "Keil AC6_CustomSCT main.c must have 0 clangd errors, got: {ac6_errs:?}"
        );

        // Hover on `PINARA_NOP` (line 21 -> 0-based 20, col 12) confirms AC6 `#else` -> `__asm volatile("nop")`
        let ac6_hover = ac6_srv
            .request_hover(
                DocumentId(1),
                LspPosition::new(20, 12),
                Some(Duration::from_secs(10)),
                None,
            )
            .await
            .unwrap();
        match ac6_hover {
            LspFeatureOutcome::Fresh {
                value: Some(info), ..
            } => {
                assert!(
                    info.contents_markdown.contains("__asm"),
                    "AC6 target must activate #else branch (__asm volatile(\"nop\")), got: {}",
                    info.contents_markdown
                );
            }
            other => panic!("expected Fresh Keil AC6 hover, got {other:?}"),
        }

        // Go-to-definition on `g_fast_step_seed` (line 40 -> 0-based 39, col 54) proves `#if defined(PINARA_CUSTOM_SCT)` is active!
        let sct_def = ac6_srv
            .request_definition(
                DocumentId(1),
                LspPosition::new(39, 54),
                Some(Duration::from_secs(10)),
                None,
            )
            .await
            .unwrap();
        match sct_def {
            LspFeatureOutcome::Fresh { value: locs, .. } => {
                assert!(
                    locs.iter()
                        .any(|l| l.target_selection_range.start.line == 12),
                    "expected g_fast_step_seed definition at line 13 (0-based 12), got: {locs:?}"
                );
            }
            other => panic!("expected Fresh PINARA_CUSTOM_SCT definition, got {other:?}"),
        }
        ac6_srv.stop_session().await;
    }

    let _ = std::fs::remove_dir_all(&root);
}
