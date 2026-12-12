use super::*;
use crate::app::flash::tests::{
    build_synthetic_arm_elf, inject_admitted_build_artifact, make_tool_entry,
    write_device_test_presets,
};
use crate::app::tests::{pump_until, unique_test_dir};
use crate::workbench::WorkbenchConfig;
use gpui_kit::{TestAppContext, VisualTestContext};
use pinara_core::{
    BuildProviderKind, DiscoveredProjectEntry, ToolKind, ToolchainProbeReport, WorkspaceTrustState,
};
use pinara_engine::EngineRuntime;

fn ioc_workbench<'a>(
    tag: &str,
    cx: &'a mut TestAppContext,
) -> (PathBuf, Entity<PinaraWorkbench>, &'a mut VisualTestContext) {
    cx.background_executor.allow_parking();
    let root = unique_test_dir(tag);
    let project = root.join("project");
    for (folder, chip) in [("a", "STM32F103C8Tx"), ("b", "STM32F103CBTx")] {
        std::fs::create_dir_all(project.join(folder)).unwrap();
        std::fs::write(
            project.join(folder).join("Board.ioc"),
            format!("Mcu.UserName={chip}\n"),
        )
        .unwrap();
    }
    std::fs::write(
        project.join("CMakeLists.txt"),
        "cmake_minimum_required(VERSION 3.22)\nproject(firmware C)\n",
    )
    .unwrap();
    write_device_test_presets(&project);
    let (wb, vcx) = cx.add_window_view(|window, cx| {
        gpui_kit::init(cx);
        PinaraWorkbench::new_with_config(
            EngineRuntime::new().unwrap(),
            Some(project),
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
            w.cubemx_state.scan_cancel.is_none()
                && w.cubemx_state.inferred_ioc_chips.len() == 2
                && !w.cmake_project.inspecting
        })
    });
    (root, wb, vcx)
}

#[gpui_kit::test]
fn ioc_selection_requires_unique_match_and_drives_flash_and_debug(cx: &mut TestAppContext) {
    let (root, wb, vcx) = ioc_workbench("ioc-selection", cx);
    let image = build_synthetic_arm_elf(&[(0x0800_0000, &vec![0x33; 96 * 1024])]);
    vcx.update(|_, cx| {
        wb.update(cx, |w, cx| {
            assert!(w.active_target_chip().is_none());
            assert!(w.render_toolbar_cubemx_button(cx).is_some());
            assert!(w.render_sidebar_cubemx_card(cx).is_some());
            w.cmake_project.trust_state = WorkspaceTrustState::Trusted;
            let mut report = ToolchainProbeReport::new(1, 1);
            report.entries.insert(
                ToolKind::OpenOcd,
                make_tool_entry(
                    ToolKind::OpenOcd,
                    root.join("openocd.exe"),
                    Some(root.join("scripts")),
                ),
            );
            report.entries.insert(
                ToolKind::ArmGdb,
                make_tool_entry(ToolKind::ArmGdb, root.join("arm-none-eabi-gdb.exe"), None),
            );
            w.tools_settings.report = Some(report);
            inject_admitted_build_artifact(w, &root.join("firmware.elf"), &image, "ioc-image");
            w.select_workspace_ioc(PathBuf::from("a/Board.ioc"), cx);
            assert_eq!(w.active_target_chip().unwrap().flash_size_kib(), Some(64));
            assert!(w.flash_inputs().is_err());
            assert!(
                w.debug_preflight_for_mode(&DebugMode::Launch { stop_at: None })
                    .is_err()
            );
            w.select_workspace_ioc(PathBuf::from("b/Board.ioc"), cx);
            assert_eq!(w.flash_inputs().unwrap().1.flash_size_kib(), Some(128));
            assert_eq!(
                w.debug_preflight_for_mode(&DebugMode::Launch { stop_at: None })
                    .unwrap()
                    .1
                    .flash_size_kib(),
                Some(128)
            );

            w.cmake_project
                .project_config
                .device
                .get_or_insert_default()
                .chip = Some("STM32F103C8Tx".into());
            assert_eq!(w.active_target_chip().unwrap().flash_size_kib(), Some(64));
            w.cmake_project.project_config.device = None;
            w.on_project_selection_mutated();
            w.cmake_project.active_entry = Some(DiscoveredProjectEntry::new(
                BuildProviderKind::Cmake,
                "a/MDK-ARM/CMakeLists.txt",
            ));
            assert_eq!(w.active_ioc_relative_path(), Some(Path::new("a/Board.ioc")));
            assert_eq!(w.active_target_chip().unwrap().flash_size_kib(), Some(64));
            w.on_project_selection_mutated();
            w.cmake_project.active_entry = Some(DiscoveredProjectEntry::new(
                BuildProviderKind::Cmake,
                "b/CMakeLists.txt",
            ));
            assert_eq!(w.active_target_chip().unwrap().flash_size_kib(), Some(128));

            w.cubemx_state
                .detected_ioc_files
                .push(PathBuf::from("b/Other.ioc"));
            assert!(
                w.active_target_chip().is_none(),
                "two files in the associated directory are ambiguous"
            );
            w.select_workspace_ioc(PathBuf::from("b/Other.ioc"), cx);
            assert!(
                w.active_target_chip().is_none(),
                "an unparsed selected IOC must not fall back to another file"
            );
            w.cubemx_state.selected_ioc = None;
            w.cmake_project.active_entry = None;
            assert!(w.active_target_chip().is_none());
            w.cubemx_state.detected_ioc_files = vec![PathBuf::from("a/Board.ioc")];
            assert_eq!(w.active_target_chip().unwrap().flash_size_kib(), Some(64));
        })
    });
}

#[gpui_kit::test]
fn ioc_switch_rejects_stale_scan_and_svd_load_results(cx: &mut TestAppContext) {
    let (root, wb, vcx) = ioc_workbench("ioc-stale", cx);
    let svd_path = root.join("old.svd");
    std::fs::write(
        &svd_path,
        "<device><name>STM32F103</name><size>32</size><peripherals></peripherals></device>",
    )
    .unwrap();
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.select_workspace_ioc(PathBuf::from("a/Board.ioc"), cx);
            w.select_local_svd_path(svd_path.clone(), false, window, cx);
            let seq = w.debug_panel.inspection.svd.load_seq;
            let pending = CancelToken::new();
            w.debug_panel.inspection.svd.discover_cancel = Some(pending.clone());
            w.select_workspace_ioc(PathBuf::from("b/Board.ioc"), cx);
            assert!(pending.is_cancelled());
            assert_ne!(seq, w.debug_panel.inspection.svd.load_seq);
            assert!(!w.debug_panel.inspection.svd.loading);
            assert_eq!(w.current_mcu_svd_hint().as_deref(), Some("STM32F103CBTx"));
            w.refresh_workspace_ioc_files(cx);
            w.select_workspace_ioc(PathBuf::from("a/Board.ioc"), cx);
            w.refresh_workspace_ioc_files(cx);
            w.select_workspace_ioc(PathBuf::from("b/Board.ioc"), cx);
        })
    });
    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| w.cubemx_state.scan_cancel.is_none())
    });
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            assert_eq!(w.active_target_chip().unwrap().flash_size_kib(), Some(128));
            assert!(w.debug_panel.inspection.svd.catalog.is_none());
            assert!(w.debug_panel.inspection.svd.error.is_none());
            w.select_local_svd_path(svd_path.clone(), true, window, cx);
        })
    });
    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| !w.debug_panel.inspection.svd.loading)
    });
    vcx.update(|_, cx| {
        wb.update(cx, |w, cx| {
            assert!(w.debug_panel.inspection.svd.catalog.is_some());
            w.select_workspace_ioc(PathBuf::from("a/Board.ioc"), cx);
            assert!(w.debug_panel.inspection.svd.catalog.is_none());
            assert_eq!(
                w.debug_panel.inspection.svd.user_override_path.as_ref(),
                Some(&svd_path)
            );
            assert_eq!(w.current_mcu_svd_hint().as_deref(), Some("STM32F103C8Tx"));
        })
    });
}
