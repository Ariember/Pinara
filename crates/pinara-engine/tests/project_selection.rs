use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use pinara_core::{BuildProviderKind, DiscoveredProjectEntry, ProjectConfig};
use pinara_engine::{
    persistence::ProjectConfigStore,
    process::CancelToken,
    project_inspect::{WorkspaceProjectInspection, inspect_workspace_project_readonly},
};

fn workspace(label: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let path = std::env::temp_dir().join(format!(
        "pinara-selection-{label}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&path).unwrap();
    path
}

async fn inspect(root: &Path, entry: Option<DiscoveredProjectEntry>) -> WorkspaceProjectInspection {
    inspect_workspace_project_readonly(root.to_path_buf(), entry, None, CancelToken::new())
        .await
        .unwrap()
}

#[tokio::test]
async fn readonly_inspection_keeps_the_default_project_entry_implicit() {
    let root = workspace("implicit-entry");
    std::fs::create_dir_all(root.join(".pinara")).unwrap();
    std::fs::write(root.join("CMakeLists.txt"), "project(app C)\n").unwrap();
    std::fs::write(
        root.join(".pinara/project.toml"),
        "[device]\nchip = \"stm32f103_md\"\n",
    )
    .unwrap();
    let first = inspect(&root, None).await;
    assert_eq!(first.project_config, first.cmake.project_config);
    assert!(first.project_config.build.project_file.is_none());
    let selected = first.active_entry.unwrap();
    let again = inspect(&root, Some(selected.clone())).await;
    assert_eq!(again.project_config, first.project_config);

    std::fs::remove_file(root.join("CMakeLists.txt")).unwrap();
    std::fs::write(root.join("Makefile"), "all:\n\t@echo app\n").unwrap();
    let missing = inspect(&root, Some(selected)).await;
    assert!(missing.entry_selection_missing);
    assert!(missing.active_entry.is_none());
    assert_eq!(missing.project_config, first.project_config);
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn missing_project_entry_never_selects_the_remaining_project() {
    let root = workspace("entries");
    std::fs::write(root.join("Makefile"), "TARGET = app\nall:\n\t@echo app\n").unwrap();
    let first = inspect(&root, None).await;
    assert_eq!(
        first.active_entry.unwrap().project_file,
        PathBuf::from("Makefile")
    );
    assert!(!first.entry_selection_missing);

    for provider in [BuildProviderKind::Makefile, BuildProviderKind::KeilUvprojx] {
        let mut config = ProjectConfig::default();
        config.build.set_provider_kind(provider);
        config.build.project_file = Some("deleted/project".into());
        config.build.target = Some("chosen".into());
        ProjectConfigStore::for_workspace(&root)
            .save(&config)
            .await
            .unwrap();
        let before = std::fs::read(root.join(".pinara/project.toml")).unwrap();

        let missing = inspect(&root, None).await;
        assert!(missing.entry_selection_missing);
        assert!(missing.active_entry.is_none());
        assert!(!missing.ambiguous_entries);
        assert_eq!(missing.project_config.build, config.build);
        assert_eq!(
            std::fs::read(root.join(".pinara/project.toml")).unwrap(),
            before
        );

        let recovered = inspect(
            &root,
            Some(DiscoveredProjectEntry::new(
                BuildProviderKind::Makefile,
                "Makefile",
            )),
        )
        .await;
        assert!(!recovered.entry_selection_missing);
        assert_eq!(recovered.selected_makefile_goal.as_deref(), Some("all"));
    }

    let explicit_missing = inspect(
        &root,
        Some(DiscoveredProjectEntry::new(
            BuildProviderKind::Makefile,
            "removed/Makefile",
        )),
    )
    .await;
    assert!(explicit_missing.entry_selection_missing);
    assert!(explicit_missing.active_entry.is_none());
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn missing_provider_without_project_file_never_switches_provider() {
    let root = workspace("provider");
    std::fs::write(root.join("Makefile"), "all:\n\t@echo app\n").unwrap();
    let mut config = ProjectConfig::default();
    config
        .build
        .set_provider_kind(BuildProviderKind::KeilUvprojx);
    ProjectConfigStore::for_workspace(&root)
        .save(&config)
        .await
        .unwrap();
    let result = inspect(&root, None).await;
    assert!(result.entry_selection_missing);
    assert!(result.active_entry.is_none());
    assert_eq!(
        result.project_config.build.provider_kind(),
        Some(BuildProviderKind::KeilUvprojx)
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn missing_persisted_cmake_preset_remains_selected() {
    let root = workspace("preset");
    std::fs::write(root.join("CMakeLists.txt"), "project(app C)\n").unwrap();
    std::fs::write(
        root.join("CMakePresets.json"),
        r#"{"version":3,"configurePresets":[{"name":"available","generator":"Ninja","binaryDir":"${sourceDir}/build"}]}"#,
    ).unwrap();
    let mut config = ProjectConfig::default();
    config.build.configure_preset = Some("deleted".into());
    config.build.target = Some("original".into());
    ProjectConfigStore::for_workspace(&root)
        .save(&config)
        .await
        .unwrap();
    let result = inspect(&root, None).await;
    assert_eq!(result.cmake.selected_preset.as_deref(), Some("deleted"));
    assert_eq!(
        result.project_config.build.configure_preset.as_deref(),
        Some("deleted")
    );
    assert_eq!(
        result.project_config.build.target.as_deref(),
        Some("original")
    );
    assert!(result.cmake.effective_build_dir.is_none());
    assert!(result.cmake.cached_file_api.is_none());
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn missing_keil_target_and_makefile_goal_remain_selected() {
    for (provider, file, contents) in [
        (
            BuildProviderKind::KeilUvprojx,
            "firmware.uvprojx",
            "<Project><Targets><Target><TargetName>Debug</TargetName></Target></Targets></Project>",
        ),
        (
            BuildProviderKind::Makefile,
            "Makefile",
            "TARGET = app\nall: build/app.elf\nbuild/app.elf:\n",
        ),
    ] {
        let root = workspace(provider.as_str());
        std::fs::write(root.join(file), contents).unwrap();
        let first = inspect(&root, None).await;
        let default = match provider {
            BuildProviderKind::KeilUvprojx => first.selected_keil_target.clone().unwrap(),
            _ => first.selected_makefile_goal.clone().unwrap(),
        };
        let mut config = first.project_config;
        config.build.target = Some("deleted".into());
        ProjectConfigStore::for_workspace(&root)
            .save(&config)
            .await
            .unwrap();

        let missing = inspect(&root, None).await;
        assert_eq!(
            missing.project_config.build.target.as_deref(),
            Some("deleted")
        );
        assert_eq!(
            match provider {
                BuildProviderKind::KeilUvprojx => missing.selected_keil_target.as_deref(),
                _ => missing.selected_makefile_goal.as_deref(),
            },
            Some("deleted")
        );
        assert!(missing.cached_derived_compile_db.is_none());
        assert!(!missing.entry_selection_missing);

        config.build.target = Some(default.clone());
        ProjectConfigStore::for_workspace(&root)
            .save(&config)
            .await
            .unwrap();
        let recovered = inspect(&root, None).await;
        assert_eq!(
            recovered.project_config.build.target.as_deref(),
            Some(default.as_str())
        );
        std::fs::remove_dir_all(root).unwrap();
    }
}
