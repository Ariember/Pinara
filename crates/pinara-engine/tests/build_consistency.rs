#![cfg(windows)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use pinara_core::{
    BuildActionKind, BuildFailureKind, BuildStatus, CompilerFamily, CompilerProfileSpec,
    ConfigureDecision, KeilBuildBackendMode, ProviderToolchainPaths, TaskId, ToolPathSource,
    WorkspaceEpoch, WorkspaceId, WorkspaceTrustState, parse_makefile_str, parse_uvprojx_str,
};
use pinara_engine::{
    cmake::{
        BuildDirIsolationPolicy, BuildDirLockRegistry, BuildFrontend, BuildRunOutcome,
        CmakeBuildRequest, CmakeConfigureRequest, ResolvedGnuToolchain,
        assess_configure_necessity_sync, assess_configure_necessity_with_toolchain_sync,
        configure_preset_and_read_file_api, load_cmake_presets_sync, read_file_api_reply_sync,
        run_cmake_build_pipeline, set_cmake_cache_reader_hook,
    },
    keil::{
        KeilBuildRequest, KeilNinjaAdmission, evaluate_keil_ninja_admission,
        run_keil_derived_ninja_pipeline,
    },
    makefile::{MakefileBuildRequest, run_makefile_build_pipeline},
    process::CancelToken,
};
use serde_json::json;
use tokio::sync::mpsc;

static NEXT_DIR: AtomicU64 = AtomicU64::new(1);

fn workspace(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "pinara-build-consistency-{label}-{}-{}",
        std::process::id(),
        NEXT_DIR.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn host_tool(names: &[&str]) -> PathBuf {
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .find_map(|dir| {
            names
                .iter()
                .map(|name| dir.join(name))
                .find(|path| path.is_file())
        })
        .unwrap_or_else(|| {
            panic!(
                "Windows build baseline requires {} on PATH",
                names.join(" or ")
            )
        })
}

fn write_presets(root: &Path, binary_dir: &str) {
    std::fs::write(
        root.join("CMakeLists.txt"),
        "cmake_minimum_required(VERSION 3.20)\nproject(preset_identity NONE)\n",
    )
    .unwrap();
    std::fs::write(
        root.join("CMakePresets.json"),
        json!({
            "version": 6,
            "configurePresets": [
                {
                    "name": "Debug",
                    "generator": "Ninja",
                    "binaryDir": binary_dir,
                    "cacheVariables": { "CMAKE_BUILD_TYPE": "Debug" }
                },
                {
                    "name": "Release",
                    "generator": "Ninja",
                    "binaryDir": binary_dir,
                    "cacheVariables": { "FEATURE_ONLY_RELEASE": "ON" }
                }
            ]
        })
        .to_string(),
    )
    .unwrap();
}

#[tokio::test]
async fn cmake_shared_binary_dir_blocks_both_preset_switch_directions() {
    for (first, second) in [("Debug", "Release"), ("Release", "Debug")] {
        let root = workspace(first);
        write_presets(&root, "${sourceDir}/shared");
        let catalog = load_cmake_presets_sync(&root).unwrap();
        let first_preset = catalog.find_configure_preset(first).unwrap().clone();
        let second_preset = catalog.find_configure_preset(second).unwrap().clone();
        let build_dir = first_preset.binary_dir.as_ref().unwrap();
        let configure_request = CmakeConfigureRequest {
            task_id: TaskId(1),
            workspace_id: WorkspaceId(1),
            workspace_epoch: WorkspaceEpoch(1),
            frontend: BuildFrontend::Cmake(host_tool(&["cmake.exe"])),
            source_dir: root.clone(),
            preset: first_preset.clone(),
            timeout: Duration::from_secs(30),
        };
        let configured =
            configure_preset_and_read_file_api(configure_request.clone(), CancelToken::new(), None)
                .await
                .unwrap();
        assert!(configured.process_result.is_success(), "{configured:?}");
        assert!(configured.snapshot.is_some(), "{configured:?}");
        let cache_reads = Arc::new(AtomicUsize::new(0));
        let reads = cache_reads.clone();
        let watched_cache = build_dir.join("CMakeCache.txt");
        set_cmake_cache_reader_hook(Some(Arc::new(move |path| {
            if path == watched_cache.as_path() {
                reads.fetch_add(1, Ordering::Relaxed);
            }
            std::fs::read_to_string(path)
        })));
        let decision = assess_configure_necessity_sync(&root, &first_preset);
        set_cmake_cache_reader_hook(None);
        assert_eq!(decision, ConfigureDecision::UpToDate);
        assert_eq!(cache_reads.load(Ordering::Relaxed), 1);
        let cache_before = std::fs::read(build_dir.join("CMakeCache.txt")).unwrap();

        let (events, _receiver) = mpsc::unbounded_channel();
        let (logs, _receiver) = mpsc::channel(32);
        let outcome = run_cmake_build_pipeline(
            CmakeBuildRequest::new(
                TaskId(2),
                WorkspaceId(1),
                WorkspaceEpoch(1),
                BuildActionKind::Build,
                root.join("must-not-launch.exe"),
                root.clone(),
                second_preset.clone(),
            ),
            BuildDirLockRegistry::new(),
            CancelToken::new(),
            events,
            logs,
        )
        .await;
        assert!(matches!(
            outcome.summary.status,
            BuildStatus::Failed {
                kind: BuildFailureKind::BuildDirIncompatible,
                ..
            }
        ));
        assert!(outcome.configure_result.is_none());
        assert!(outcome.build_result.is_none());
        assert!(read_file_api_reply_sync(&root, build_dir, Some(second.into())).is_err());

        let mut conflicting_configure = configure_request;
        conflicting_configure.preset = second_preset;
        assert!(
            configure_preset_and_read_file_api(conflicting_configure, CancelToken::new(), None)
                .await
                .is_err()
        );
        assert_eq!(
            std::fs::read(build_dir.join("CMakeCache.txt")).unwrap(),
            cache_before
        );
        assert_eq!(
            assess_configure_necessity_sync(&root, &first_preset),
            ConfigureDecision::UpToDate
        );

        // An old reply without ownership must not be relabelled after a newer configure.
        let reply_dir = build_dir.join(".cmake/api/v1/reply");
        for entry in std::fs::read_dir(&reply_dir).unwrap() {
            let path = entry.unwrap().path();
            if path
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("cache-v2-")
            {
                let mut cache: serde_json::Value =
                    serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
                cache["entries"]
                    .as_array_mut()
                    .unwrap()
                    .retain(|entry| entry["name"].as_str() != Some("PINARA_CONFIGURE_PRESET"));
                std::fs::write(path, cache.to_string()).unwrap();
            }
        }
        assert!(read_file_api_reply_sync(&root, build_dir, Some(first.into())).is_err());
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn cmake_auto_and_already_isolated_directories_reject_conflicting_owners() {
    let root = workspace("cmake-isolation");
    write_presets(&root, "${sourceDir}/shared");
    let catalog = load_cmake_presets_sync(&root).unwrap();
    let debug = catalog.find_configure_preset("Debug").unwrap();
    let release = catalog.find_configure_preset("Release").unwrap();
    let compiler = root.join("suite/bin/arm-none-eabi-gcc.exe");
    let profile = CompilerProfileSpec {
        profile_id: "suite".into(),
        family: CompilerFamily::ArmGnu,
        root_dir: root.join("suite"),
        compiler_c: compiler.clone(),
        compiler_cxx: None,
        assembler: compiler.clone(),
        linker: compiler.clone(),
        objcopy_or_fromelf: None,
        detected_version: "1".into(),
        raw_version_line: "1".into(),
        system_include_dirs: Vec::new(),
        source: ToolPathSource::ExtraSearchDir,
    };
    for policy in [
        BuildDirIsolationPolicy::Auto,
        BuildDirIsolationPolicy::AlwaysIsolate,
    ] {
        let toolchain = ResolvedGnuToolchain::new(Some(profile.clone()), None, policy);
        let dir = toolchain.resolve_effective_build_dir(debug).unwrap();
        assert_eq!(toolchain.resolve_effective_build_dir(release).unwrap(), dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("CMakeCache.txt"),
            format!(
                "PINARA_CONFIGURE_PRESET:INTERNAL=Debug\nCMAKE_C_COMPILER:FILEPATH={}\n",
                compiler.display()
            ),
        )
        .unwrap();
        assert!(matches!(
            assess_configure_necessity_with_toolchain_sync(
                &root,
                release,
                Some(&dir),
                Some(&toolchain)
            ),
            ConfigureDecision::IncompatibleBuildDir { .. }
        ));
    }

    let base = debug.binary_dir.as_ref().unwrap();
    std::fs::write(
        base.join("CMakeCache.txt"),
        "CMAKE_BUILD_TYPE:STRING=Debug\n",
    )
    .unwrap();
    for preset in [debug, release] {
        assert!(matches!(
            assess_configure_necessity_sync(&root, preset),
            ConfigureDecision::IncompatibleBuildDir { .. }
        ));
    }
    let isolated = root.join("Release-suite");
    std::fs::create_dir_all(&isolated).unwrap();
    std::fs::write(
        isolated.join("CMakeCache.txt"),
        "CMAKE_BUILD_TYPE:STRING=Release\n",
    )
    .unwrap();
    assert!(!matches!(
        assess_configure_necessity_with_toolchain_sync(&root, release, Some(&isolated), None),
        ConfigureDecision::IncompatibleBuildDir { .. }
    ));
    let shared_isolation = root.join("shared-suite");
    std::fs::write(
        shared_isolation.join("CMakeCache.txt"),
        "CMAKE_BUILD_TYPE:STRING=Debug\n",
    )
    .unwrap();
    assert!(matches!(
        assess_configure_necessity_with_toolchain_sync(
            &root,
            release,
            Some(&shared_isolation),
            None
        ),
        ConfigureDecision::IncompatibleBuildDir { .. }
    ));
    write_presets(&root, "${sourceDir}/build");
    let catalog = load_cmake_presets_sync(&root).unwrap();
    let preset = catalog.find_configure_preset("Release").unwrap();
    let dedicated = pinara_engine::cmake::isolated_build_dir_for_profile(
        preset.binary_dir.as_deref().unwrap(),
        &preset.name,
        "suite",
    );
    std::fs::create_dir_all(&dedicated).unwrap();
    std::fs::write(
        dedicated.join("CMakeCache.txt"),
        "CMAKE_BUILD_TYPE:STRING=Release\n",
    )
    .unwrap();
    assert!(!matches!(
        assess_configure_necessity_with_toolchain_sync(&root, preset, Some(&dedicated), None),
        ConfigureDecision::IncompatibleBuildDir { .. }
    ));
    std::fs::remove_dir_all(root).unwrap();
}

fn arm_elf(marker: u8) -> Vec<u8> {
    let mut bytes = vec![0; 64];
    bytes[..7].copy_from_slice(&[0x7f, b'E', b'L', b'F', 1, 1, 1]);
    bytes[16..18].copy_from_slice(&2u16.to_le_bytes());
    bytes[18..20].copy_from_slice(&40u16.to_le_bytes());
    bytes[20..24].copy_from_slice(&1u32.to_le_bytes());
    bytes[40..42].copy_from_slice(&52u16.to_le_bytes());
    bytes[60] = marker;
    bytes
}

async fn run_make(request: MakefileBuildRequest) -> BuildRunOutcome {
    let (events, _receiver) = mpsc::unbounded_channel();
    let (logs, _receiver) = mpsc::channel(64);
    run_makefile_build_pipeline(
        request,
        BuildDirLockRegistry::new(),
        CancelToken::new(),
        events,
        logs,
    )
    .await
}

fn make_request(root: &Path, body: &str, make: PathBuf) -> MakefileBuildRequest {
    MakefileBuildRequest {
        task_id: TaskId(1),
        workspace_id: WorkspaceId(1),
        workspace_epoch: WorkspaceEpoch(1),
        trust_state: WorkspaceTrustState::Trusted,
        action: BuildActionKind::Build,
        workspace_root: root.to_path_buf(),
        project: parse_makefile_str(body, "Makefile").unwrap(),
        goal: "all".into(),
        toolchains: ProviderToolchainPaths {
            gnu_make_executable: Some(make),
            ..Default::default()
        },
        make_variables: BTreeMap::new(),
        parallel_jobs: 1,
        build_timeout: Duration::from_secs(30),
        log_batch_interval: Duration::from_millis(10),
        artifact_store: None,
        memory_layout: Default::default(),
        flash_config: None,
    }
}

#[tokio::test]
async fn makefile_changed_inputs_rebuild_across_sessions_and_failed_switches() {
    let root = workspace("make-inputs");
    let body = r#"SHELL := cmd.exe
TARGET = demo
BUILD_DIR = build
C_SOURCES = main.c
MODE ?= A
all: $(BUILD_DIR)/$(TARGET).elf
$(BUILD_DIR)/$(TARGET).elf: main.c | $(BUILD_DIR)
	@copy /Y "$(MODE).elf" "$@" >nul
	@powershell.exe -NoProfile -Command "(Get-Item -LiteralPath '$@').LastWriteTimeUtc = [DateTime]::UtcNow"
	@if exist fail.flag exit /b 1
	@echo built >> recipes.log
$(BUILD_DIR):
	@mkdir "$(BUILD_DIR)"
clean:
	@echo unexpected-clean >> clean.log
.PHONY: all clean
"#;
    std::fs::write(root.join("Makefile"), body).unwrap();
    std::fs::write(root.join("main.c"), "int main(void) { return 0; }\n").unwrap();
    std::fs::write(root.join("A.elf"), arm_elf(1)).unwrap();
    std::fs::write(root.join("B.elf"), arm_elf(2)).unwrap();
    std::fs::create_dir_all(root.join("build")).unwrap();
    std::fs::write(root.join("build/demo.elf"), arm_elf(2)).unwrap();
    std::fs::write(root.join("build/user.keep"), "keep").unwrap();
    for suite in ["suite-a", "suite-b"] {
        std::fs::create_dir_all(root.join(suite)).unwrap();
        std::fs::write(
            root.join(suite).join("arm-none-eabi-gcc.exe"),
            "unused test compiler",
        )
        .unwrap();
    }
    let mut request = make_request(&root, body, host_tool(&["make.exe", "mingw32-make.exe"]));
    request.toolchains.arm_gcc_executable = Some(root.join("suite-a/arm-none-eabi-gcc.exe"));
    for (step, expected_recipes, marker) in [(0, 1, 1), (1, 1, 1), (2, 2, 1), (3, 3, 2), (4, 4, 1)]
    {
        if step == 2 {
            request.toolchains.arm_gcc_executable =
                Some(root.join("suite-b/arm-none-eabi-gcc.exe"));
        } else if step == 3 {
            request.make_variables.insert("MODE".into(), "B".into());
        } else if step == 4 {
            request.make_variables.remove("MODE");
        }
        let outcome = run_make(request.clone()).await;
        assert!(outcome.summary.status.is_success(), "{outcome:?}");
        assert!(outcome.summary.verified_elf.is_some());
        assert_eq!(
            std::fs::read(root.join("build/demo.elf")).unwrap(),
            arm_elf(marker)
        );
        assert_eq!(
            std::fs::read_to_string(root.join("recipes.log"))
                .unwrap()
                .lines()
                .count(),
            expected_recipes
        );
        assert!(!root.join("clean.log").exists());
        assert_eq!(
            std::fs::read_to_string(root.join("build/user.keep")).unwrap(),
            "keep"
        );
        let marker = std::fs::read(root.join("build/.pinara-make-inputs.sha256")).unwrap();
        assert_eq!(marker.len(), 64);
        assert!(marker.iter().all(u8::is_ascii_hexdigit));
        assert!(!root.join("build/.pinara-make-inputs.json").exists());
    }

    request.make_variables.insert("MODE".into(), "B".into());
    std::fs::write(root.join("fail.flag"), "fail after replacing output").unwrap();
    let failed = run_make(request.clone()).await;
    assert!(matches!(failed.summary.status, BuildStatus::Failed { .. }));
    assert!(failed.summary.verified_elf.is_none());
    std::fs::remove_file(root.join("fail.flag")).unwrap();
    request.make_variables.remove("MODE");
    let recovered = run_make(request.clone()).await;
    assert!(recovered.summary.status.is_success(), "{recovered:?}");
    assert_eq!(
        std::fs::read(root.join("build/demo.elf")).unwrap(),
        arm_elf(1)
    );
    assert_eq!(
        std::fs::read_to_string(root.join("recipes.log"))
            .unwrap()
            .lines()
            .count(),
        5
    );
    std::fs::write(
        root.join("build/.pinara-make-inputs.sha256"),
        vec![b'x'; 1024 * 1024],
    )
    .unwrap();
    let repaired = run_make(request).await;
    assert!(repaired.summary.status.is_success(), "{repaired:?}");
    assert_eq!(
        std::fs::metadata(root.join("build/.pinara-make-inputs.sha256"))
            .unwrap()
            .len(),
        64
    );
    assert_eq!(
        std::fs::read_to_string(root.join("build/user.keep")).unwrap(),
        "keep"
    );
    std::fs::remove_dir_all(root).unwrap();
}

const MAKE_VALIDATION_BODY: &str = "TARGET = demo
BUILD_DIR = build
all: $(BUILD_DIR)/$(TARGET).elf
$(BUILD_DIR)/$(TARGET).elf:
	@rem firmware recipe
utility:
	@rem utility recipe
clean:
	@rem clean recipe
.PHONY: all utility clean
";

#[tokio::test]
async fn makefile_forced_rebuild_rejects_unchanged_elf_and_unverifiable_markers() {
    let root = workspace("make-验证-😀");
    std::fs::write(root.join("Makefile"), MAKE_VALIDATION_BODY).unwrap();
    std::fs::write(root.join("fixture.bin"), arm_elf(1)).unwrap();
    let make = root.join("make.cmd");
    std::fs::write(
        &make,
        "@echo off\r\nif not exist build mkdir build\r\ncopy /Y fixture.bin build\\demo.elf >nul\r\nexit /b 0\r\n",
    )
    .unwrap();
    let mut request = make_request(&root, MAKE_VALIDATION_BODY, make.clone());
    let first = run_make(request.clone()).await;
    assert!(first.summary.status.is_success(), "{first:?}");
    let marker_path = root.join("build/.pinara-make-inputs.sha256");
    let valid_marker = std::fs::read(&marker_path).unwrap();
    assert_eq!(valid_marker.len(), 64);

    std::fs::write(&make, "@exit /b 0\r\n").unwrap();
    let incremental = run_make(request.clone()).await;
    assert!(incremental.summary.status.is_success(), "{incremental:?}");
    assert_eq!(
        incremental.summary.verified_elf.unwrap().mtime_changed,
        Some(false)
    );

    request
        .make_variables
        .insert("MODE".into(), "changed".into());
    let changed = run_make(request.clone()).await;
    assert!(matches!(
        changed.summary.status,
        BuildStatus::Failed {
            kind: BuildFailureKind::ArtifactVerificationFailed,
            ..
        }
    ));
    assert_eq!(changed.summary.exit_code, Some(0));
    assert!(changed.summary.verified_elf.is_none());
    assert!(changed.summary.artifact.is_none());
    assert!(!marker_path.exists());

    request.make_variables.clear();
    for marker in [
        None,
        Some(Vec::new()),
        Some("😀".repeat(17).into_bytes()),
        Some(vec![b'x'; 1024 * 1024]),
    ] {
        if let Some(bytes) = marker {
            std::fs::write(&marker_path, bytes).unwrap();
        }
        let rejected = run_make(request.clone()).await;
        assert!(matches!(
            rejected.summary.status,
            BuildStatus::Failed {
                kind: BuildFailureKind::ArtifactVerificationFailed,
                ..
            }
        ));
        assert_eq!(rejected.summary.exit_code, Some(0));
        assert!(rejected.summary.verified_elf.is_none());
        assert!(!marker_path.exists());
    }

    std::fs::write(&marker_path, valid_marker).unwrap();
    request.action = BuildActionKind::RebuildCleanFirst;
    let no_op_clean = run_make(request.clone()).await;
    assert!(matches!(
        no_op_clean.summary.status,
        BuildStatus::Failed {
            kind: BuildFailureKind::ArtifactVerificationFailed,
            ..
        }
    ));
    assert!(!marker_path.exists());
    std::fs::write(
        &make,
        "@echo off\r\nif \"%~5\"==\"clean\" (\r\n del /q build\\demo.elf\r\n exit /b 0\r\n)\r\ncopy /Y fixture.bin build\\demo.elf >nul\r\nexit /b 0\r\n",
    )
    .unwrap();
    let clean_rebuild = run_make(request).await;
    assert!(
        clean_rebuild.summary.status.is_success(),
        "{clean_rebuild:?}"
    );
    assert_eq!(std::fs::read(&marker_path).unwrap().len(), 64);
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn makefile_missing_outputs_and_utility_goals_do_not_create_build_state() {
    let root = workspace("make-no-output");
    std::fs::write(root.join("Makefile"), MAKE_VALIDATION_BODY).unwrap();
    let make = root.join("make.cmd");
    std::fs::write(&make, "@exit /b 0\r\n").unwrap();
    let mut request = make_request(&root, MAKE_VALIDATION_BODY, make);
    let build = root.join("build");
    let marker = build.join(".pinara-make-inputs.sha256");
    for action in [BuildActionKind::Build, BuildActionKind::RebuildCleanFirst] {
        request.action = action;
        let missing = run_make(request.clone()).await;
        assert!(matches!(
            missing.summary.status,
            BuildStatus::Failed {
                kind: BuildFailureKind::ArtifactVerificationFailed,
                ..
            }
        ));
        assert!(!build.exists());
    }

    std::fs::create_dir(&build).unwrap();
    for invalid in [None, Some(Vec::new()), Some(b"invalid ELF".to_vec())] {
        if let Some(bytes) = invalid {
            std::fs::write(build.join("demo.elf"), bytes).unwrap();
        }
        let failed = run_make(request.clone()).await;
        assert!(matches!(
            failed.summary.status,
            BuildStatus::Failed {
                kind: BuildFailureKind::ArtifactVerificationFailed,
                ..
            }
        ));
        assert!(failed.summary.verified_elf.is_none());
        assert!(!marker.exists());
    }
    std::fs::remove_file(build.join("demo.elf")).unwrap();
    assert_eq!(std::fs::read_dir(&build).unwrap().count(), 0);
    std::fs::remove_dir(&build).unwrap();

    request.action = BuildActionKind::Build;
    request.goal = "utility".into();
    let utility = run_make(request.clone()).await;
    assert!(utility.summary.status.is_success(), "{utility:?}");
    assert!(utility.summary.verified_elf.is_none());
    assert!(utility.summary.artifact.is_none());
    assert!(!build.exists());

    // The parser exposes clean only through clean-first.
    request.goal = "clean".into();
    let clean = run_make(request).await;
    assert!(matches!(
        clean.summary.status,
        BuildStatus::Failed {
            kind: BuildFailureKind::ConfigureFailed,
            ..
        }
    ));
    assert!(clean.build_result.is_none());
    assert!(!build.exists());
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn makefile_changed_contents_with_preserved_mtime_are_verified_before_marking() {
    let root = workspace("make-preserved-mtime");
    std::fs::write(root.join("Makefile"), MAKE_VALIDATION_BODY).unwrap();
    let build = root.join("build");
    std::fs::create_dir(&build).unwrap();
    std::fs::write(build.join("demo.elf"), arm_elf(1)).unwrap();
    std::fs::write(root.join("fixture.bin"), arm_elf(2)).unwrap();
    let script = r#"$path = Join-Path $PWD 'build/demo.elf'
$modified = (Get-Item -LiteralPath $path).LastWriteTimeUtc
[System.IO.File]::WriteAllBytes($path, [System.IO.File]::ReadAllBytes((Join-Path $PWD 'fixture.bin')))
(Get-Item -LiteralPath $path).LastWriteTimeUtc = $modified
"#;
    std::fs::write(root.join("update.ps1"), script).unwrap();
    let make = root.join("make.cmd");
    std::fs::write(&make, "@echo off\r\npowershell.exe -NoProfile -ExecutionPolicy Bypass -File update.ps1\r\nexit /b %errorlevel%\r\n").unwrap();
    let request = make_request(&root, MAKE_VALIDATION_BODY, make);
    let outcome = run_make(request.clone()).await;
    assert!(outcome.summary.status.is_success(), "{outcome:?}");
    assert_eq!(
        outcome.summary.verified_elf.unwrap().mtime_changed,
        Some(false)
    );
    assert_eq!(std::fs::read(build.join("demo.elf")).unwrap(), arm_elf(2));
    assert_eq!(
        std::fs::metadata(build.join(".pinara-make-inputs.sha256"))
            .unwrap()
            .len(),
        64
    );

    // Snapshot failure must also leave the input marker invalid.
    let mut request = request;
    request
        .make_variables
        .insert("MODE".into(), "another".into());
    std::fs::write(root.join("fixture.bin"), arm_elf(3)).unwrap();
    let blocked_store = root.join("not-a-directory");
    std::fs::write(&blocked_store, "keep").unwrap();
    request.artifact_store = Some(pinara_engine::persistence::ArtifactStore::new(
        blocked_store,
    ));
    let failed = run_make(request).await;
    assert!(matches!(
        failed.summary.status,
        BuildStatus::Failed {
            kind: BuildFailureKind::ArtifactSnapshotFailed,
            ..
        }
    ));
    assert!(!build.join(".pinara-make-inputs.sha256").exists());
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn keil_clean_first_stops_on_directory_errors_and_allows_missing_directories() {
    for blocked in [Some("obj"), Some("out"), None] {
        let root = workspace("keil-clean");
        std::fs::write(root.join("main.c"), "int main(void) { return 0; }").unwrap();
        let xml = r#"<Project><Targets><Target>
<TargetName>App</TargetName><uAC6>0</uAC6>
<TargetOption><TargetCommonOption>
<Device>STM32F103C8</Device>
<Cpu>IRAM(0x20000000,0x5000) IROM(0x08000000,0x10000) CPUTYPE("Cortex-M3") CLOCK(8000000) ELITTLE</Cpu>
<OutputDirectory>.\Objects\</OutputDirectory><OutputName>App</OutputName>
<CreateExecutable>1</CreateExecutable><CreateLib>0</CreateLib>
</TargetCommonOption><TargetArmAds>
<ArmAdsMisc><AdsCpuType>"Cortex-M3"</AdsCpuType><umfTarg>1</umfTarg></ArmAdsMisc>
<LDads><umfTarg>1</umfTarg></LDads>
</TargetArmAds></TargetOption>
<Groups><Group><GroupName>Source</GroupName><Files><File>
<FileName>main.c</FileName><FileType>1</FileType><FilePath>main.c</FilePath>
</File></Files></Group></Groups>
</Target></Targets></Project>"#;
        std::fs::write(root.join("App.uvprojx"), xml).unwrap();
        let project = parse_uvprojx_str(xml, "App.uvprojx").unwrap();
        let tool = root.join("sentinel.cmd");
        std::fs::write(
            &tool,
            format!(
                "@echo off\r\necho called > \"{}\"\r\nexit /b 1\r\n",
                root.join("invoked").display()
            ),
        )
        .unwrap();
        let toolchains = ProviderToolchainPaths {
            armcc_executable: Some(tool.clone()),
            armlink_executable: Some(tool.clone()),
            ninja_executable: Some(tool.clone()),
            uv4_executable: Some(tool),
            ..Default::default()
        };
        let target = project.find_target("App").unwrap().clone();
        let KeilNinjaAdmission::Admitted(plan) =
            evaluate_keil_ninja_admission(&root, &project, &target, &toolchains)
        else {
            panic!("test target must qualify for Derived Ninja");
        };
        if let Some(name) = blocked {
            std::fs::create_dir_all(&plan.ninja_dir).unwrap();
            std::fs::write(plan.ninja_dir.join(name), "not a directory").unwrap();
        }
        let (events, _receiver) = mpsc::unbounded_channel();
        let (logs, _receiver) = mpsc::channel(64);
        let outcome = run_keil_derived_ninja_pipeline(
            KeilBuildRequest {
                task_id: TaskId(1),
                workspace_id: WorkspaceId(1),
                workspace_epoch: WorkspaceEpoch(1),
                trust_state: WorkspaceTrustState::Trusted,
                action: BuildActionKind::RebuildCleanFirst,
                backend_mode: KeilBuildBackendMode::DerivedNinja,
                workspace_root: root.clone(),
                project,
                target,
                toolchains,
                parallel_jobs: 1,
                build_timeout: Duration::from_secs(30),
                log_batch_interval: Duration::from_millis(10),
                artifact_store: None,
                memory_layout: Default::default(),
                flash_config: None,
            },
            BuildDirLockRegistry::new(),
            CancelToken::new(),
            events,
            logs,
        )
        .await;
        assert!(matches!(outcome.summary.status, BuildStatus::Failed { .. }));
        if let Some(name) = blocked {
            assert!(matches!(
                outcome.summary.status,
                BuildStatus::Failed {
                    kind: BuildFailureKind::ConfigureFailed,
                    ..
                }
            ));
            assert!(outcome.build_result.is_none());
            assert!(!root.join("invoked").exists());
            assert!(!plan.build_ninja_path.exists());
            assert_eq!(
                std::fs::read_to_string(plan.ninja_dir.join(name)).unwrap(),
                "not a directory"
            );
        } else {
            assert!(
                root.join("invoked").exists(),
                "missing output directories must allow Ninja to start"
            );
            assert!(outcome.build_result.is_some());
        }
        std::fs::remove_dir_all(root).unwrap();
    }
}
