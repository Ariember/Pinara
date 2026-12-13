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
async fn editor_database_is_independent_of_file_api_and_never_grants_trust() {
    use pinara_core::{
        LspBindingPlan, WorkspaceTrustState, lsp_features::plan_editor_clangd_binding,
    };

    let root = workspace("editor-db");
    let build = root.join("build");
    std::fs::create_dir(&build).unwrap();
    let exe = root.join("bin/clangd");
    let plan = |trust, db| plan_editor_clangd_binding(&root, trust, Some(&exe), db);
    let trusted = Some(WorkspaceTrustState::Trusted);
    let commands = r#"[{"directory":".","file":"main.c","arguments":["cc","-c","main.c"]}]"#;
    std::fs::write(build.join("compile_commands.json"), commands).unwrap();
    std::fs::write(root.join("compile_commands.json"), "[]").unwrap();
    let info = inspect(&root, None).await;
    assert!(info.cmake.cached_file_api.is_none());
    let db = info.editor_compile_db.as_ref();
    let LspBindingPlan::Ready(bound) = plan(trusted, db) else {
        panic!("editor database")
    };
    assert_eq!(bound.config.compile_commands_dir.as_ref(), Some(&build));
    assert_eq!(bound.compile_commands_entry_count, 1);
    assert!(bound.query_drivers.is_empty());
    assert!(matches!(plan(Some(WorkspaceTrustState::Untrusted), db),
        LspBindingPlan::Unavailable(reason) if reason.requires_trust));
    let LspBindingPlan::Ready(loose) = plan(None, db) else {
        panic!("loose file")
    };
    assert!(loose.compile_commands_dir.is_none());
    assert!(!loose.config.background_index);
    assert!(
        loose
            .config
            .into_process_config()
            .unwrap()
            .args
            .iter()
            .any(|a| a == "--enable-config=false")
    );

    std::fs::write(root.join("compile_commands.json"), commands).unwrap();
    let next = inspect(&root, None).await;
    assert_eq!(
        next.editor_compile_db.unwrap().path,
        root.join("compile_commands.json")
    );
    std::fs::write(root.join("compile_commands.json"), "invalid").unwrap();
    std::fs::write(build.join("compile_commands.json"), "[]").unwrap();
    let empty = inspect(&root, None).await;
    assert!(empty.editor_compile_db.is_none());
    let LspBindingPlan::Ready(basic) = plan(trusted, None) else {
        panic!("basic mode")
    };
    assert_ne!(basic.target_key, bound.target_key);
    assert!(basic.compile_commands_dir.is_none());
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn esp_editor_queries_only_installed_drivers_used_by_the_database() {
    use pinara_core::{
        LspBindingPlan, WorkspaceTrustState, lsp_features::plan_editor_clangd_binding,
    };
    use pinara_engine::cmake::esp_idf::EspIdf;
    use serde_json::json;

    let root = workspace("esp-editor");
    let tools = root.join("test tools");
    let bin = tools.join("tools/xtensa-esp-elf/v1/xtensa-esp-elf/bin");
    std::fs::create_dir_all(&bin).unwrap();
    let sdk = EspIdf::new(
        tools.join("python"),
        tools.join("idf.py"),
        "test",
        None,
        std::sync::Arc::new(
            [(
                "IDF_TOOLS_PATH".into(),
                tools.to_string_lossy().into_owned(),
            )]
            .into(),
        ),
    );
    let suffix = std::env::consts::EXE_SUFFIX;
    let gcc = bin.join(format!("xtensa-esp32s3-elf-gcc{suffix}"));
    let gxx = bin.join(format!("xtensa-esp32s3-elf-g++{suffix}"));
    let impostor = root.join(gcc.file_name().unwrap());
    for path in [&gcc, &gxx, &impostor] {
        std::fs::write(path, "").unwrap();
    }
    let cmake = root.join("CMakeLists.txt");
    std::fs::write(
        &cmake,
        "include($ENV{IDF_PATH}/tools/cmake/project.cmake)\nproject(app)",
    )
    .unwrap();
    let db = root.join("compile_commands.json");
    let commands = json!([
        {"directory":root,"file":"a.c","command":format!("\"{}\" -c a.c", gcc.display())},
        {"directory":root,"file":"b.cpp","arguments":[gxx,"-c","b.cpp"]},
        {"directory":root,"file":"other.c","arguments":[impostor,"-c","other.c"]},
        {"directory":root,"file":"c.cpp","arguments":[gxx,"-c","c.cpp"]},
    ]);
    std::fs::write(&db, commands.to_string()).unwrap();
    let inspect_db = async || {
        inspect_workspace_project_readonly(root.clone(), None, Some(&sdk), CancelToken::new())
            .await
            .unwrap()
            .editor_compile_db
            .unwrap()
    };
    let clangd = tools.join("clangd");
    let plan = |trust, db| plan_editor_clangd_binding(&root, trust, Some(&clangd), Some(db));
    let trusted = Some(WorkspaceTrustState::Trusted);
    let first = inspect_db().await;
    let LspBindingPlan::Ready(bound) = plan(trusted, &first) else {
        panic!("ESP-IDF binding")
    };
    assert_eq!(bound.config.query_drivers, [gxx.clone(), gcc.clone()]);
    assert!(matches!(plan(Some(WorkspaceTrustState::Untrusted), &first),
        LspBindingPlan::Unavailable(reason) if reason.requires_trust));
    let LspBindingPlan::Ready(loose) = plan(None, &first) else {
        panic!("loose file")
    };
    assert!(loose.config.query_drivers.is_empty());
    std::fs::remove_file(&gxx).unwrap();
    let next = inspect_db().await;
    let LspBindingPlan::Ready(changed) = plan(trusted, &next) else {
        panic!("changed SDK")
    };
    assert_eq!(changed.config.query_drivers, [gcc]);
    assert_ne!(changed.target_key, bound.target_key);
    std::fs::write(cmake, "project(app)").unwrap();
    assert!(inspect_db().await.editor_query_drivers.is_empty());
    std::fs::remove_dir_all(root).unwrap();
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
