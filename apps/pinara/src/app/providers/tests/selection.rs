use super::*;
use gpui_kit::TestAppContext;
use pinara_core::{WorkflowIntent, parse_makefile_str};
use pinara_engine::EngineRuntime;

use crate::app::tests::{pump_until, unique_test_dir};
use crate::panels::cmake_project::CmakeProjectState;
use crate::workbench::WorkbenchConfig;

#[test]
fn target_accessors_default_only_when_no_selection_exists() {
    let mut state = CmakeProjectState::new();
    state.keil_project = Some(
        pinara_core::parse_uvprojx_str(
            "<Project><Targets><Target><TargetName>Debug</TargetName></Target></Targets></Project>",
            PathBuf::from("firmware.uvprojx"),
        )
        .unwrap(),
    );
    let first_target = state.active_keil_target().unwrap().target_name.clone();
    state.selected_keil_target = Some("deleted".into());
    assert!(state.active_keil_target().is_none());
    state.selected_keil_target = Some(first_target.clone());
    assert_eq!(
        state.active_keil_target().unwrap().target_name,
        first_target
    );

    state.makefile_project = Some(
        parse_makefile_str(
            "TARGET = app\nall: build/app.elf\nbuild/app.elf:\n",
            PathBuf::from("Makefile"),
        )
        .unwrap(),
    );
    assert_eq!(state.active_makefile_goal(), Some("all"));
    state.selected_makefile_goal = Some("deleted".into());
    assert!(state.active_makefile_goal().is_none());
    state
        .project_config
        .build
        .set_provider_kind(BuildProviderKind::Makefile);
    assert!(state.status_bar_summary().contains("deleted"));
    state.selected_makefile_goal = Some("all".into());
    assert_eq!(state.active_makefile_goal(), Some("all"));
}

#[gpui_kit::test]
fn missing_selections_block_workflows_and_explicit_reselection_recovers(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let root = unique_test_dir("missing-selections");
    let project = root.join("project");
    super::tests::write_sample_keil_workspace(&project);
    let (wb, vcx) = cx.add_window_view(|window, cx| {
        gpui_kit::init(cx);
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
            !w.cmake_project.inspecting && w.cmake_project.keil_project.is_some()
        })
    });

    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.cmake_project.local_config.toolchains.uv4_executable = Some(root.join("UV4.exe"));
            assert_eq!(
                w.cmake_project.active_keil_target().unwrap().target_name,
                "App_AC5"
            );
            w.select_keil_target("CoreLib_AC6".into(), window, cx);
        });
    });
    let uvprojx = project.join("MDK-ARM/Demo.uvprojx");
    let text = std::fs::read_to_string(&uvprojx).unwrap();
    std::fs::write(&uvprojx, text.replace("CoreLib_AC6", "Renamed")).unwrap();
    vcx.update(|window, cx| wb.update(cx, |w, cx| w.refresh_cmake_workspace_readonly(window, cx)));
    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| !w.cmake_project.inspecting)
    });

    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            assert_eq!(
                w.cmake_project.selected_keil_target.as_deref(),
                Some("CoreLib_AC6")
            );
            assert!(w.cmake_project.active_keil_target().is_none());
            assert!(w.active_provider_build_preflight().is_err());
            assert!(w.active_build_target_identity().is_none());
            assert!(w.active_artifact_for_current_target().is_none());
            for intent in [
                WorkflowIntent::Build,
                WorkflowIntent::FlashAndRun,
                WorkflowIntent::DebugMain,
            ] {
                w.cmake_project.trust_state = pinara_core::WorkspaceTrustState::Trusted;
                w.trigger_workflow_intent(intent, window, cx);
                assert!(!w.is_workflow_running());
                assert!(!w.is_building());
                assert!(!w.last_workflow_outcome().unwrap().succeeded);
            }
            w.cmake_project.trust_state = pinara_core::WorkspaceTrustState::Untrusted;
            w.select_keil_target("App_AC5".into(), window, cx);
            assert!(w.active_provider_build_preflight().is_ok());
            assert!(w.active_build_target_identity().is_some());
        });
    });

    std::fs::write(
        project.join("Makefile"),
        "TARGET = app\nall: firmware\nfirmware: build/app.elf\nbuild/app.elf:\n",
    )
    .unwrap();
    std::fs::remove_file(&uvprojx).unwrap();
    vcx.update(|window, cx| wb.update(cx, |w, cx| w.refresh_cmake_workspace_readonly(window, cx)));
    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| !w.cmake_project.inspecting)
    });
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            assert!(w.cmake_project.entry_selection_missing);
            assert!(w.cmake_project.active_entry.is_none());
            assert_eq!(
                w.cmake_project
                    .explicit_entry_override
                    .as_ref()
                    .unwrap()
                    .project_file,
                PathBuf::from("MDK-ARM/Demo.uvprojx")
            );
            assert!(w.active_provider_build_preflight().is_err());
            assert!(w.active_build_target_identity().is_none());
            w.select_project_entry(
                DiscoveredProjectEntry::new(BuildProviderKind::Makefile, "Makefile"),
                false,
                window,
                cx,
            );
        });
    });
    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| !w.cmake_project.inspecting)
    });
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            assert!(!w.cmake_project.entry_selection_missing);
            assert_eq!(w.cmake_project.active_makefile_goal(), Some("all"));
            w.cmake_project.local_config.toolchains.gnu_make_executable =
                Some(root.join("make.exe"));
            w.select_makefile_goal("firmware".into(), window, cx);
            assert_eq!(w.cmake_project.active_makefile_goal(), Some("firmware"));
            assert!(w.active_provider_build_preflight().is_ok());
        });
    });
    std::fs::write(
        project.join("Makefile"),
        "TARGET = app\nall:\n\t@echo app\n",
    )
    .unwrap();
    vcx.update(|window, cx| wb.update(cx, |w, cx| w.refresh_cmake_workspace_readonly(window, cx)));
    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| !w.cmake_project.inspecting)
    });
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            assert_eq!(
                w.cmake_project.selected_makefile_goal.as_deref(),
                Some("firmware")
            );
            assert!(w.cmake_project.active_makefile_goal().is_none());
            assert!(w.active_provider_build_preflight().is_err());
            assert!(w.active_build_target_identity().is_none());
            for intent in [
                WorkflowIntent::Build,
                WorkflowIntent::FlashAndRun,
                WorkflowIntent::DebugMain,
            ] {
                w.cmake_project.trust_state = pinara_core::WorkspaceTrustState::Trusted;
                w.trigger_workflow_intent(intent, window, cx);
                assert!(!w.is_workflow_running());
                assert!(!w.is_building());
                assert!(!w.last_workflow_outcome().unwrap().succeeded);
            }
            w.cmake_project.trust_state = pinara_core::WorkspaceTrustState::Untrusted;
            w.select_makefile_goal("all".into(), window, cx);
            assert_eq!(w.cmake_project.active_makefile_goal(), Some("all"));
            assert!(w.active_provider_build_preflight().is_ok());
            w.select_makefile_goal("deleted".into(), window, cx);
            assert_eq!(w.cmake_project.active_makefile_goal(), Some("all"));
        });
    });
}

#[gpui_kit::test]
fn unsaved_selection_stays_dirty_after_readonly_refresh(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let root = unique_test_dir("unsaved-selection-baseline");
    let project = root.join("project");
    super::tests::write_sample_keil_workspace(&project);
    let (wb, vcx) = cx.add_window_view(|window, cx| {
        gpui_kit::init(cx);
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
            !w.cmake_project.inspecting && w.cmake_project.keil_project.is_some()
        })
    });
    let saved = wb.read_with(vcx, |w, _| {
        assert!(!w.cmake_project.project_config_dirty);
        w.cmake_project.saved_project_config.clone()
    });
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.select_keil_target("CoreLib_AC6".into(), window, cx);
            assert!(w.cmake_project.project_config_dirty);
            w.refresh_cmake_workspace_readonly(window, cx);
        });
    });
    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| !w.cmake_project.inspecting)
    });
    wb.read_with(vcx, |w, _| {
        assert_eq!(w.cmake_project.saved_project_config, saved);
        assert_eq!(
            w.cmake_project.selected_keil_target.as_deref(),
            Some("CoreLib_AC6")
        );
        assert!(w.cmake_project.project_config_dirty);
    });
    assert!(!project.join(".pinara/project.toml").exists());
}

fn write_cmake_reply(root: &Path, preset: &str, target: &str) {
    let build = root.join("build").join(preset);
    let reply = build.join(".cmake/api/v1/reply");
    std::fs::create_dir_all(&reply).unwrap();
    let source = root.to_string_lossy().replace('\\', "/");
    let build_path = build.to_string_lossy().replace('\\', "/");
    for (name, value) in [
        (
            "index-test.json",
            r#"{
            "cmake": {"generator": {"name": "Ninja"}},
            "reply": {"client-pinara": {"query.json": {"responses": [
                {"kind": "codemodel", "jsonFile": "codemodel.json"}
            ]}}}
        }"#
            .to_string(),
        ),
        (
            "codemodel.json",
            format!(
                r#"{{
            "paths": {{"source": {source:?}, "build": {build_path:?}}},
            "configurations": [{{"name": "Debug", "targets": [{{"jsonFile": "target.json"}}]}}]
        }}"#
            ),
        ),
        (
            "target.json",
            format!(r#"{{"id": {target:?}, "name": {target:?}, "type": "EXECUTABLE"}}"#),
        ),
    ] {
        std::fs::write(reply.join(name), value).unwrap();
    }
}

#[test]
fn cmake_file_api_updates_preserve_an_existing_target_selection() {
    let root = unique_test_dir("cmake-file-api-selection");
    write_cmake_reply(&root, "Debug", "available");
    let snapshot = pinara_engine::cmake::read_file_api_reply_sync(
        &root,
        &root.join("build/Debug"),
        Some("Debug".into()),
    )
    .unwrap()
    .unwrap();
    let mut state = CmakeProjectState::new();
    assert_eq!(
        state.resolve_target_selection(&snapshot).as_deref(),
        Some("available")
    );
    state.selected_target = Some("removed".into());
    state.project_config.build.target = Some("removed".into());
    state.selected_target = state.resolve_target_selection(&snapshot);
    state.file_api = Some(snapshot.clone());
    assert_eq!(state.selected_target.as_deref(), Some("removed"));
    assert_eq!(
        state.project_config.build.target.as_deref(),
        Some("removed")
    );
    assert!(state.active_target_model().is_none());

    state.selected_target = Some("available".into());
    assert_eq!(
        state.resolve_target_selection(&snapshot).as_deref(),
        Some("available")
    );
    assert!(state.active_target_model().is_some());
}

#[gpui_kit::test]
fn cmake_refresh_and_preset_switch_preserve_missing_target(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let root = unique_test_dir("cmake-missing-selection");
    let project = root.join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(project.join("CMakeLists.txt"), "project(app C)\n").unwrap();
    std::fs::write(
        project.join("CMakePresets.json"),
        r#"{
        "version": 3,
        "configurePresets": [
            {"name": "First", "generator": "Ninja", "binaryDir": "${sourceDir}/build/First"},
            {"name": "Second", "generator": "Ninja", "binaryDir": "${sourceDir}/build/Second"}
        ]
    }"#,
    )
    .unwrap();
    write_cmake_reply(&project, "First", "original");
    write_cmake_reply(&project, "Second", "replacement");

    let (wb, vcx) = cx.add_window_view(|window, cx| {
        gpui_kit::init(cx);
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
            !w.cmake_project.inspecting && w.cmake_project.file_api.is_some()
        })
    });
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            assert_eq!(w.cmake_project.selected_target.as_deref(), Some("original"));
            assert!(w.cmake_project.project_config.build.project_file.is_none());
            w.select_cmake_preset("Second".into(), window, cx);
        });
    });
    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| {
            w.cmake_project
                .file_api
                .as_ref()
                .is_some_and(|snap| snap.configure_preset.as_deref() == Some("Second"))
        })
    });
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            assert_eq!(w.cmake_project.selected_target.as_deref(), Some("original"));
            assert_eq!(
                w.cmake_project.project_config.build.target.as_deref(),
                Some("original")
            );
            assert!(w.cmake_project.active_target_model().is_none());
            assert!(w.active_build_target_identity().is_none());
            w.select_cmake_target("replacement".into(), window, cx);
            assert_eq!(
                w.cmake_project.selected_target.as_deref(),
                Some("replacement")
            );
            assert!(w.active_build_target_identity().is_some());
        });
    });
    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| w.io_tasks.is_empty())
    });
    write_cmake_reply(&project, "Second", "another");
    vcx.update(|window, cx| wb.update(cx, |w, cx| w.refresh_cmake_workspace_readonly(window, cx)));
    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| {
            !w.cmake_project.inspecting && w.cmake_project.file_api.is_some()
        })
    });
    vcx.update(|_, cx| {
        wb.read_with(cx, |w, _| {
            assert_eq!(w.cmake_project.selected_preset.as_deref(), Some("Second"));
            assert_eq!(
                w.cmake_project.selected_target.as_deref(),
                Some("replacement")
            );
            assert!(w.cmake_project.active_target_model().is_none());
            assert!(w.active_build_target_identity().is_none());
        });
    });
    std::fs::write(
        project.join("CMakePresets.json"),
        r#"{
        "version": 3,
        "configurePresets": [
            {"name": "First", "generator": "Ninja", "binaryDir": "${sourceDir}/build/First"}
        ]
    }"#,
    )
    .unwrap();
    vcx.update(|window, cx| wb.update(cx, |w, cx| w.refresh_cmake_workspace_readonly(window, cx)));
    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| {
            !w.cmake_project.inspecting && w.io_tasks.is_empty()
        })
    });
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            assert_eq!(w.cmake_project.selected_preset.as_deref(), Some("Second"));
            assert!(w.cmake_project.active_configure_preset().is_none());
            assert!(w.active_build_target_identity().is_none());
            w.select_cmake_preset("First".into(), window, cx);
            assert_eq!(w.cmake_project.selected_preset.as_deref(), Some("First"));
        });
    });
}
