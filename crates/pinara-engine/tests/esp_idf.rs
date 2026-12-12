use std::path::{Path, PathBuf};

use pinara_core::{BuildActionKind, TaskId, WorkspaceEpoch, WorkspaceId};
use pinara_engine::cmake::{
    BuildDirLockRegistry, BuildFrontend, CmakeBuildRequest, esp_idf::EspIdf,
    inspect_cmake_workspace_readonly, run_cmake_build_pipeline,
};
use pinara_engine::process::CancelToken;
use tokio::sync::mpsc;

#[tokio::test]
async fn inspect_idf_without_presets_or_an_installed_sdk() {
    let root = prepare_fixture("inspect");
    let info = inspect_cmake_workspace_readonly(root.clone(), CancelToken::new())
        .await
        .unwrap();
    assert!(info.project_config.build.is_esp_idf());
    assert!(!info.presets.has_project_presets);
    assert_eq!(info.selected_preset.as_deref(), Some("ESP-IDF"));
    assert_eq!(
        info.presets.default_configure_preset().unwrap().binary_dir,
        Some(info.source_dir.join("build"))
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn explicit_provider_overrides_detection_and_comments_are_ignored() {
    let root = std::env::temp_dir().join(format!("pinara-idf-detect-{}", std::process::id()));
    std::fs::create_dir_all(root.join(".pinara")).unwrap();
    let import = "include(\"$ENV{IDF_PATH}/tools/cmake/project.cmake\")";
    std::fs::write(
        root.join("CMakeLists.txt"),
        format!("# {import}\nmessage([=[{import}]=])"),
    )
    .unwrap();
    let inspect = || inspect_cmake_workspace_readonly(root.clone(), CancelToken::new());
    assert!(!inspect().await.unwrap().project_config.build.is_esp_idf());
    std::fs::write(
        root.join(".pinara/project.toml"),
        "[build]\nprovider='esp-idf'\n",
    )
    .unwrap();
    assert!(inspect().await.unwrap().project_config.build.is_esp_idf());
    std::fs::write(root.join("CMakeLists.txt"), import).unwrap();
    std::fs::write(
        root.join(".pinara/project.toml"),
        "[build]\nprovider='cmake'\n",
    )
    .unwrap();
    assert!(!inspect().await.unwrap().project_config.build.is_esp_idf());
    std::fs::write(root.join(".pinara/project.toml"), "name='existing-project'").unwrap();
    assert!(inspect().await.unwrap().project_config.build.is_esp_idf());
    assert!(!root.join("build").exists());
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
#[ignore = "run from an activated ESP-IDF terminal"]
async fn build_firmware_with_real_idf() {
    let idf = EspIdf::from_environment().expect("activate ESP-IDF");
    let root = prepare_fixture("build");
    verify_build(&root, idf).await;
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn explicit_installation_must_exist_even_with_an_active_environment() {
    let catalog = pinara_engine::cmake::esp_idf::EspIdfInstallations::default();
    let error = catalog
        .resolve(Some("missing-sdk"), CancelToken::new())
        .await
        .unwrap_err();
    assert!(error.contains("missing-sdk"));
}

#[cfg(windows)]
#[tokio::test]
#[ignore = "requires two Windows ESP-IDF Installation Manager SDKs"]
async fn switch_installed_sdks_in_one_project() {
    let catalog = pinara_engine::cmake::esp_idf::EspIdfInstallations::discover()
        .await
        .unwrap();
    assert!(catalog.idf_installed.len() >= 2, "install two EIM SDKs");
    let root = prepare_fixture("sdk");
    let mut build_dirs = std::collections::HashSet::new();
    for entry in &catalog.idf_installed {
        let sdk = catalog
            .resolve(Some(&entry.id), CancelToken::new())
            .await
            .unwrap();
        let dir = sdk.build_dir(&root);
        assert!(build_dirs.insert(dir.clone()));
        verify_build(&root, sdk).await;
        let description: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.join("project_description.json")).unwrap())
                .unwrap();
        let actual = Path::new(description["idf_path"].as_str().unwrap());
        assert_eq!(
            std::fs::canonicalize(actual).unwrap(),
            std::fs::canonicalize(&entry.path).unwrap()
        );
        println!(
            "Built {} with ESP-IDF {} ({})",
            description["project_name"],
            entry.name,
            actual.display()
        );
    }
    std::fs::remove_dir_all(root).unwrap();
}

fn prepare_fixture(tag: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "pidf-{tag}-{}-{}",
        std::process::id(),
        pinara_engine::persistence::current_unix_ms()
    ));
    std::fs::create_dir_all(root.join("main")).unwrap();
    std::fs::write(
        root.join("CMakeLists.txt"),
        "cmake_minimum_required(VERSION 3.16)\ninclude(\"$ENV{IDF_PATH}/tools/cmake/project.cmake\")\nproject(pinara_esp)\n",
    )
    .unwrap();
    std::fs::write(
        root.join("main/CMakeLists.txt"),
        "idf_component_register(SRCS \"main.c\")\n",
    )
    .unwrap();
    std::fs::write(root.join("main/main.c"), "void app_main(void) {}\n").unwrap();
    root
}

async fn verify_build(root: &Path, idf: EspIdf) {
    let build_dir = idf.build_dir(root);
    let info = pinara_engine::cmake::inspect_cmake_workspace_with_sdk(
        root.to_path_buf(),
        Some(&idf),
        CancelToken::new(),
    )
    .await
    .unwrap();
    assert!(!build_dir.exists());
    let mut req = CmakeBuildRequest::new(
        TaskId(1),
        WorkspaceId(1),
        WorkspaceEpoch(1),
        BuildActionKind::Build,
        BuildFrontend::EspIdf(idf),
        root.to_path_buf(),
        info.presets.default_configure_preset().unwrap().clone(),
    );
    req.artifact_store = Some(pinara_engine::persistence::ArtifactStore::new(
        root.join("snapshots"),
    ));
    let (events, _events) = mpsc::unbounded_channel();
    let (logs, _logs) = mpsc::channel(64);
    let outcome = run_cmake_build_pipeline(
        req,
        BuildDirLockRegistry::new(),
        CancelToken::new(),
        events,
        logs,
    )
    .await;
    assert!(
        outcome.summary.status.is_success(),
        "{:?}\n{:?}",
        outcome.summary.status,
        outcome
            .build_result
            .as_ref()
            .or(outcome.configure_result.as_ref())
            .map(|r| (r.stdout_lossy(), r.stderr_lossy()))
    );
    let snapshot = outcome.file_api.unwrap();
    assert!(snapshot.compile_commands.is_ready_for_clangd());
    let target = std::env::var("IDF_TARGET").unwrap_or_else(|_| "esp32".to_owned());
    assert_eq!(snapshot.cache_summary.get("IDF_TARGET"), Some(&target));
    let elf = outcome.summary.verified_elf.unwrap();
    assert!(elf.path.ends_with("pinara_esp.elf"));
    match target.as_str() {
        "esp32" => assert_eq!(elf.machine_name, "Xtensa"),
        "esp32c3" => assert_eq!(elf.machine_name, "RISC-V"),
        _ => (),
    }
    assert!(
        outcome
            .summary
            .artifact
            .unwrap()
            .snapshot_elf_path
            .is_file()
    );
    for file in [
        "pinara_esp.bin",
        "partition_table/partition-table.bin",
        "bootloader/bootloader.bin",
        "flasher_args.json",
    ] {
        assert!(build_dir.join(file).is_file(), "{file}");
    }
}
