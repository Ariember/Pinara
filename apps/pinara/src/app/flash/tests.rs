mod config;

use std::path::Path;

use gpui_kit::{Entity, TestAppContext, VisualTestContext, test::TestWindowExt as _};
use pinara_core::{BuildActionKind, FlashStepOutcome};
use pinara_engine::{EngineRuntime, persistence::FlashRecordStore};

use super::PinaraWorkbench;
use crate::app::tests::{pump_until, unique_test_dir};
use crate::panels::build_output::ResultsTab;
use crate::workbench::WorkbenchConfig;

pub(in crate::app) fn click(vcx: &mut VisualTestContext, selector: &'static str) {
    vcx.update(|window, cx| {
        window.render_frame(cx);
        window.click(selector, cx);
    });
}

pub(in crate::app) fn open_fixture_panel(
    wb: &Entity<PinaraWorkbench>,
    vcx: &mut VisualTestContext,
    selector: &'static str,
) {
    match selector {
        "btn-toolbar-flash" => vcx.update(|_, cx| {
            wb.update(cx, |w, cx| w.open_results_tab(ResultsTab::Flash, cx));
        }),
        "btn-toolbar-debug" => vcx.update(|_, cx| {
            wb.update(cx, |w, cx| w.open_results_tab(ResultsTab::Debug, cx));
        }),
        _ => click(vcx, selector),
    }
    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| {
            w.active_target_chip().is_some()
                && w.active_probe_selector().is_ok()
                && w.flash_panel.probe_check.cancel.is_none()
        })
    });
}

pub(in crate::app) fn f103_workbench<'a>(
    tag: &str,
    cx: &'a mut TestAppContext,
) -> (Entity<PinaraWorkbench>, &'a mut VisualTestContext) {
    cx.background_executor.allow_parking();
    let root = unique_test_dir(tag);
    let project = root.join("project");
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/projects/stm32f103_minimal_c");
    std::fs::create_dir_all(project.join(".pinara")).unwrap();
    for entry in std::fs::read_dir(fixture).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_file() {
            std::fs::copy(entry.path(), project.join(entry.file_name())).unwrap();
        }
    }
    let profile =
        std::env::var("PINARA_TEST_F103_PROFILE").unwrap_or_else(|_| "stm32f103_md_stlink".into());
    assert!(matches!(
        profile.as_str(),
        "stm32f103_md_stlink" | "stm32f103_md_cmsis_dap"
    ));
    std::fs::write(
        project.join(".pinara/project.toml"),
        format!("[device]\nprofile = \"{profile}\"\n"),
    )
    .unwrap();
    let store = FlashRecordStore::new(root.join("records"));
    let (wb, vcx) = cx.add_window_view(|window, cx| {
        gpui_kit::init(cx);
        gpui_kit::base::set_reduce_motion_preference(
            gpui_kit::base::ReduceMotionPreference::Reduce,
            cx,
        );
        let mut wb = PinaraWorkbench::new_with_config(
            EngineRuntime::new().unwrap(),
            Some(project.clone()),
            None,
            WorkbenchConfig {
                config_dir: Some(root.join("config")),
                artifact_cache_dir: Some(root.join("artifacts")),
                ..Default::default()
            },
            window,
            cx,
        );
        wb.flash_store = store.clone();
        wb
    });
    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| {
            w.cmake_preset_catalog().is_some()
                && w.is_workspace_trust_modal_open()
                && !w.is_tools_probing()
                && w.tools_probe_report().is_some()
        })
    });
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            assert!(w.flash_inputs().is_err());
            w.trust_and_run_build(BuildActionKind::Build, window, cx);
        })
    });
    pump_until(vcx, 1500, |cx| {
        wb.read_with(cx, |w, _| !w.is_building() && w.last_build_run().is_some())
    });
    (wb, vcx)
}

#[gpui_kit::test]
fn probe_success_notice_keeps_telemetry_and_expires_outside_flash_panel(cx: &mut TestAppContext) {
    use pinara_core::{ParsedOpenOcdOutput, TaskId, WorkspaceEpoch, WorkspaceId};
    use pinara_engine::flash::ProbeCheckOutcome;
    use std::time::Duration;
    cx.background_executor.allow_parking();
    let root = unique_test_dir("probe-notice");
    let (wb, vcx) = cx.add_window_view(|window, cx| {
        gpui_kit::init(cx);
        PinaraWorkbench::new_with_config(
            EngineRuntime::new().unwrap(),
            None,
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
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.settings_ui.config.show_build_flash_success = false;
            w.notices.error("previous failure".into());
            let probe =
                pinara_core::ProbeSelector::with_serial(pinara_core::ProbeKind::StLink, "F103");
            w.set_test_probe_inventory(pinara_engine::flash::ProbeInventory {
                probes: vec![probe.clone()],
                ..Default::default()
            });
            w.finish_probe_check(super::maintenance::openocd_reading(&ProbeCheckOutcome {
                task_id: TaskId(1),
                workspace_id: WorkspaceId(1),
                workspace_epoch: WorkspaceEpoch(1),
                connected: true,
                failure_kind: None,
                failure_message: None,
                parsed_output: ParsedOpenOcdOutput {
                    target_voltage_v: Some(3.21),
                    swd_dpidr: Some("0x1ba01477".into()),
                    device_id: Some("0x00006410".into()),
                    flash_size_kib: Some(64),
                    ..Default::default()
                },
                process_result: None,
                duration_ms: 446,
            }));
            assert_eq!(
                w.detected_boards(),
                [(probe, "ID 0x00006410 · 64 KiB".to_owned())]
            );
            cx.notify();
        });
        window.render_frame(cx);
        let notice = window.find("operation-notice-2");
        assert!(notice.visible());
        for field in ["446 ms", "0x1ba01477", "0x00006410", "64 KiB", "3.21 V"] {
            assert!(notice.label().unwrap().contains(field));
        }
        let viewport = window.viewport_size();
        assert!(notice.bounds().center().x > viewport.width / 2.);
        assert!(notice.bounds().center().y > viewport.height / 2.);
        window.click("dismiss-notice-1", cx);
        window.render_frame(cx);
        assert!(window.try_find("operation-notice-1").is_none());
        assert!(window.find("operation-notice-2").visible());
    });
    vcx.executor().advance_clock(Duration::from_secs(4));
    vcx.run_until_parked();
    vcx.update(|window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("operation-notice-2").is_none());
    });
}

#[gpui_kit::test]
fn long_flash_log_keeps_the_current_stage_visible(cx: &mut TestAppContext) {
    use pinara_core::FlashStage;
    use pinara_engine::process::CancelToken;

    cx.background_executor.allow_parking();
    let root = unique_test_dir("flash-log");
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
                auto_probe_tools_on_startup: false,
                ..Default::default()
            },
            window,
            cx,
        )
    });
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.open_results_tab(ResultsTab::Flash, cx);
            w.flash_panel.cancel = Some(CancelToken::new());
            w.flash_panel.stage = Some(FlashStage::ResettingTarget);
            w.flash_panel.live_log = "Info : device id = 0x00006410\r\n".repeat(100);
            w.flash_panel
                .live_log
                .push_str("** Verified OK **\n** Resetting Target **");
        });
        window.render_frame(cx);
        let status = window.find("flash-status");
        assert!(status.visible());
        assert_eq!(status.label(), Some(FlashStage::ResettingTarget.label()));
    });
}

#[gpui_kit::test]
fn esp_project_uses_idf_panels_before_trust(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let root = unique_test_dir("esp-ui");
    let project = root.join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(
        project.join("CMakeLists.txt"),
        "include(\"$ENV{IDF_PATH}/tools/cmake/project.cmake\")\n",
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
                auto_probe_tools_on_startup: false,
                ..Default::default()
            },
            window,
            cx,
        )
    });
    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| w.selected_cmake_preset() == Some("ESP-IDF"))
    });
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.apply_workspace_trust_choice(
                pinara_core::WorkspaceTrustState::Untrusted,
                false,
                window,
                cx,
            );
            w.trigger_build(BuildActionKind::Build, window, cx);
            assert_eq!(w.build_trust_gate_pending(), Some(BuildActionKind::Build));
            assert!(w.flash_inputs().is_err());
            w.dismiss_build_trust_gate(cx);
            w.open_results_tab(ResultsTab::Flash, cx);
        })
    });
    click(vcx, "esp-flash-start");
    assert!(wb.read_with(vcx, |w, _| w.flash_panel.task.is_none()));
    vcx.update(|_, cx| wb.update(cx, |w, cx| w.open_results_tab(ResultsTab::Debug, cx)));
    let terminal_count = wb.read_with(vcx, |w, _| w.terminal_panel.tabs.len());
    click(vcx, "esp-gdb");
    assert_eq!(
        wb.read_with(vcx, |w, _| w.terminal_panel.tabs.len()),
        terminal_count
    );
    assert!(!project.join("build").exists());
}

#[gpui_kit::test]
#[ignore = "writes the F103 fixture to a connected STM32F103 (64 KiB) via ST-LINK"]
fn f02_workbench_flash_stm32f103(cx: &mut TestAppContext) {
    let (wb, vcx) = f103_workbench("f02", cx);
    let store = wb.read_with(vcx, |w, _| w.flash_store.clone());
    let artifact = wb.read_with(vcx, |w, _| {
        w.flash_inputs().expect("flash current target").0.clone()
    });
    let project = artifact.workspace_root.clone();
    open_fixture_panel(&wb, vcx, "btn-toolbar-flash");
    assert_eq!(
        wb.read_with(vcx, |w, _| w.results_tab),
        Some(ResultsTab::Flash)
    );
    click(vcx, "flash-start-button");
    assert!(
        wb.read_with(vcx, |w, _| w.flash_panel.task.is_some()),
        "start button must dispatch flash"
    );
    pump_until(vcx, 1500, |cx| {
        wb.read_with(cx, |w, _| w.flash_panel.latest.is_some())
    });
    let record = wb.read_with(vcx, |w, _| w.flash_panel.latest.clone().unwrap());
    assert!(record.is_verified_success(), "{record:?}");
    assert_eq!(record.reset_outcome, FlashStepOutcome::Succeeded);
    assert_eq!(record.artifact_id, artifact.artifact_id);
    assert_eq!(record.elf_sha256, artifact.elf_sha256);
    assert!(
        record
            .backend_log_tail
            .iter()
            .any(|line| line.contains("Verified OK"))
    );
    assert_eq!(
        store.latest_for_workspace_sync(&project).unwrap(),
        Some(record.clone())
    );
    eprintln!(
        "{}: {} ms, {} V, {:?}, ELF {}",
        record.record_id,
        record.duration_ms,
        record.observed_voltage_v.unwrap(),
        record.observed_device_id,
        artifact.snapshot_elf_path.display()
    );
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.open_folder(project.clone(), window, cx);
            assert!(w.flash_panel.latest.is_none());
        })
    });
    pump_until(vcx, 600, |cx| {
        wb.read_with(cx, |w, _| w.flash_panel.latest.as_ref() == Some(&record))
    });
}

#[gpui_kit::test]
fn v02_multi_probe_modal_binds_local_toml_without_dirtying_project_toml(cx: &mut TestAppContext) {
    use pinara_core::{ConnectedProbe, ProbeKind, ProbeSelector, SupportTier};
    use pinara_engine::flash::ProbeInventory;

    cx.background_executor.allow_parking();
    let root = unique_test_dir("v02-multi-probe-ui");
    let project = root.join("project");
    std::fs::create_dir_all(project.join(".pinara")).unwrap();
    std::fs::write(
        project.join("CMakeLists.txt"),
        "cmake_minimum_required(VERSION 3.22)\nproject(p C)\n",
    )
    .unwrap();
    // Decoupled chip config in project.toml (no hardcoded probe kind!)
    std::fs::write(
        project.join(".pinara/project.toml"),
        "[device]\nchip = \"stm32f103_md\"\n",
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
                auto_probe_tools_on_startup: false,
                ..Default::default()
            },
            window,
            cx,
        )
    });
    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| w.active_target_chip().is_some())
    });

    assert!(!wb.read_with(vcx, |w, _| w.cmake_project.project_config_dirty));
    // Inject 2 physical USB probes: 1 ST-LINK + 1 CMSIS-DAP with mixed-case raw_serial
    let stlink = ConnectedProbe {
        selector: ProbeSelector::with_serial(ProbeKind::StLink, "37FF71064E57343680D91143"),
        vendor_id: 0x0483,
        product_id: 0x3748,
        product_name: Some("STM32 STLink".into()),
        container_id: None,
        usb_topology_key: None,
        interfaces: Vec::new(),
        associated_com_ports: Vec::new(),
    };
    let daplink = ConnectedProbe {
        selector: ProbeSelector::with_serial(ProbeKind::CmsisDap, "DaP-7f3a9B"),
        vendor_id: 0x0D28,
        product_id: 0x0204,
        product_name: Some("DAPLink CMSIS-DAP".into()),
        container_id: None,
        usb_topology_key: None,
        interfaces: Vec::new(),
        associated_com_ports: vec!["COM9".into()],
    };

    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.dismiss_workspace_trust_modal(cx);
            w.apply_workspace_trust_choice(
                pinara_core::WorkspaceTrustState::Trusted,
                false,
                window,
                cx,
            );
            w.results_tab = Some(ResultsTab::Flash);
            w.flash_panel.probes.inventory = Some(ProbeInventory::from_connected(
                vec![stlink, daplink],
                vec![],
            ));
            // Without local.toml choice, active_probe_selector must require user selection
            assert!(w.active_probe_selector().is_err());
            let picked =
                w.ensure_probe_or_prompt(super::probes::PendingProbeAction::ProbeCheck, cx);
            assert!(picked.is_none());
            assert!(w.is_probe_picker_modal_open());
        });
        window.render_frame(cx);
    });

    // Select option 1 (CMSIS-DAP DaP-7f3a9B) in the modal and confirm
    click(vcx, "probe-modal-option-1");
    click(vcx, "probe-modal-confirm");

    pump_until(vcx, 600, |cx| {
        project.join(".pinara/local.toml").is_file()
            && wb.read_with(cx, |w, _| !w.is_probe_picker_modal_open())
    });

    let active = wb.read_with(vcx, |w, _| w.active_probe_selector().unwrap());
    assert_eq!(active.probe_kind, ProbeKind::CmsisDap);
    assert_eq!(active.raw_serial_str(), Some("DaP-7f3a9B"));

    // Honest triple tier: stm32f103_md + CMSIS-DAP -> Experimental (whereas ST-LINK is Verified)
    let chip = wb.read_with(vcx, |w, _| w.active_target_chip().unwrap());
    assert_eq!(
        chip.support_tier_for(active.probe_kind, pinara_core::DeviceBackendKind::OpenOcd),
        SupportTier::Experimental
    );
    // Shared project.toml must NOT be dirtied by local probe selection!
    assert!(!wb.read_with(vcx, |w, _| w.cmake_project.project_config_dirty));
    assert_eq!(
        std::fs::read_to_string(project.join(".pinara/project.toml")).unwrap(),
        "[device]\nchip = \"stm32f103_md\"\n"
    );
    let local_toml = std::fs::read_to_string(project.join(".pinara/local.toml")).unwrap();
    assert!(local_toml.contains("DaP-7f3a9B"), "{local_toml}");
}

#[gpui_kit::test]
fn v02_stlink_maintenance_modal_enforces_two_step_checkbox_gate(cx: &mut TestAppContext) {
    use pinara_core::{
        ConnectedProbe, DeviceBackendToolCandidate, DeviceBackendToolKind, ProbeKind,
        ProbeSelector, StLinkMaintenanceAction, ToolPathSource, ToolchainProbeReport,
    };
    use pinara_engine::flash::ProbeInventory;

    cx.background_executor.allow_parking();
    let root = unique_test_dir("v02-stlink-maint-ui");
    let project = root.join("project");
    std::fs::create_dir_all(project.join(".pinara")).unwrap();
    std::fs::write(
        project.join("CMakeLists.txt"),
        "cmake_minimum_required(VERSION 3.22)\nproject(p C)\n",
    )
    .unwrap();
    std::fs::write(
        project.join(".pinara/project.toml"),
        "[device]\nchip = \"stm32f103_md\"\n",
    )
    .unwrap();

    let cube_log = root.join("cube_maint.log");
    let state_json = root.join("cube_state.json");
    std::fs::write(
        &state_json,
        r#"{"sn": "37FF71064E57343680D91143", "dev_id": "0x414", "dev_name": "STM32F103 High-density", "flash_kib": 512}"#,
    )
    .unwrap();
    let fake_cube = write_test_python_shim(
        &root,
        "STM32_Programmer_CLI",
        &format!(
            r#"import sys, json
with open(r"{log}", "a", encoding="utf-8") as lf:
    lf.write(" ".join(sys.argv[1:]) + "\n")
with open(r"{state}", "r", encoding="utf-8") as sf:
    st = json.load(sf)
args = " ".join(sys.argv[1:])
req_sn = None
for a in sys.argv[1:]:
    if "sn=" in a:
        for part in a.split():
            if part.startswith("sn="):
                req_sn = part[3:]
if req_sn is None or req_sn != st["sn"]:
    print("Error: ST-LINK error (DEV_CONNECT_ERR)")
    sys.exit(1)
print("ST-LINK SN  : " + st["sn"])
print("Device ID   : " + st["dev_id"])
print("Device name : " + st["dev_name"])
print(f"Flash size  : {{st['flash_kib']}} KBytes")
print("RDP         : 0xAA (Level 0, no protection)")
if "-e" in sys.argv:
    print("Mass erase successfully achieved")
elif "-rdu" in sys.argv:
    print("Readout Unprotect achieved successfully")
sys.exit(0)
"#,
            log = cube_log.display(),
            state = state_json.display(),
        ),
    );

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
        wb.read_with(cx, |w, _| w.active_target_chip().is_some())
    });

    let stlink = ConnectedProbe {
        selector: ProbeSelector::with_serial(ProbeKind::StLink, "37FF71064E57343680D91143"),
        vendor_id: 0x0483,
        product_id: 0x3748,
        product_name: Some("STM32 STLink".into()),
        container_id: None,
        usb_topology_key: None,
        interfaces: Vec::new(),
        associated_com_ports: Vec::new(),
    };

    // 1. Negative case A: Connected MCU Device ID (0x414) mismatches configured stm32f103_md (0x410).
    // Auto-inspect fails, session stays None, lease is released, and destructive selection is blocked.
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.dismiss_workspace_trust_modal(cx);
            w.apply_workspace_trust_choice(
                pinara_core::WorkspaceTrustState::Trusted,
                false,
                window,
                cx,
            );
            let mut report = ToolchainProbeReport::new(0, 0);
            report.device_backend_tools.insert(
                DeviceBackendToolKind::Stm32CubeProgrammerCli,
                DeviceBackendToolCandidate {
                    kind: DeviceBackendToolKind::Stm32CubeProgrammerCli,
                    executable: fake_cube.clone(),
                    source: ToolPathSource::PathEnv,
                    available: true,
                    version: Some("2.21.0".into()),
                    auxiliary_dir: None,
                    error_detail: None,
                },
            );
            w.tools_settings.report = Some(report);
            w.flash_panel.probes.inventory =
                Some(ProbeInventory::from_connected(vec![stlink], vec![]));
            w.open_stlink_maintenance_modal(window, cx);
            assert!(w.is_stlink_maintenance_modal_open());
        });
        window.render_frame(cx);
    });
    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| {
            w.flash_panel
                .maintenance_modal
                .as_ref()
                .is_some_and(|m| m.task.is_none() && !m.inspecting_target)
        })
    });
    wb.read_with(vcx, |w, _| {
        let m = w.flash_panel.maintenance_modal.as_ref().unwrap();
        assert!(m.session.is_none());
        assert_eq!(
            w.notices.latest_error(),
            Some(m.outcome.as_ref().unwrap().summary_message.as_str())
        );
        assert!(w.runtime.device_locks().active_leases().is_empty());
    });
    click(vcx, "stlink-maint-select-erase");
    wb.read_with(vcx, |w, _| {
        let m = w.flash_panel.maintenance_modal.as_ref().unwrap();
        assert!(m.pending_destructive.is_none());
    });

    // 2. Now connect matching 0x410 MCU -> re-read succeeds and holds lease continuously while modal is open.
    std::fs::write(
        &state_json,
        r#"{"sn": "37FF71064E57343680D91143", "dev_id": "0x410", "dev_name": "STM32F103 Medium-density", "flash_kib": 64}"#,
    )
    .unwrap();
    click(vcx, "stlink-maint-read-info");
    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| {
            w.flash_panel
                .maintenance_modal
                .as_ref()
                .is_some_and(|m| m.session.is_some() && m.task.is_none())
        })
    });
    assert_eq!(
        wb.read_with(vcx, |w, _| w.runtime.device_locks().active_leases().len()),
        1
    );

    // Step 1: Choosing Mass Erase enters pending confirmation with checkbox UNCHECKED
    click(vcx, "stlink-maint-select-erase");
    wb.read_with(vcx, |w, _| {
        let m = w.flash_panel.maintenance_modal.as_ref().unwrap();
        assert_eq!(
            m.pending_destructive,
            Some(StLinkMaintenanceAction::MassErase)
        );
        assert!(!m.destructive_confirmed);
        assert!(m.task.is_none());
    });

    // Clicking execute while checkbox is unchecked MUST NOT start any task
    click(vcx, "stlink-maint-confirm-execute");
    wb.read_with(vcx, |w, _| {
        let m = w.flash_panel.maintenance_modal.as_ref().unwrap();
        assert!(m.task.is_none());
        assert!(m.session.is_some());
    });

    // Step 2: Checking confirmation checkbox unlocks the destructive execute button
    click(vcx, "stlink-maint-confirm-checkbox");
    wb.read_with(vcx, |w, _| {
        let m = w.flash_panel.maintenance_modal.as_ref().unwrap();
        assert!(m.destructive_confirmed);
    });

    // Negative case B: Probe/target swapped AFTER confirmation before clicking execute -> pre-exec recheck aborts!
    std::fs::write(
        &state_json,
        r#"{"sn": "37FF9999_SWAPPED", "dev_id": "0x410", "dev_name": "STM32F103 Medium-density", "flash_kib": 64}"#,
    )
    .unwrap();
    click(vcx, "stlink-maint-confirm-execute");
    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| {
            w.flash_panel
                .maintenance_modal
                .as_ref()
                .is_some_and(|m| m.task.is_none() && m.outcome.is_some())
        })
    });
    wb.read_with(vcx, |w, _| {
        let m = w.flash_panel.maintenance_modal.as_ref().unwrap();
        assert!(!m.outcome.as_ref().unwrap().succeeded);
        assert_eq!(
            w.notices.latest_error(),
            Some(m.outcome.as_ref().unwrap().summary_message.as_str())
        );
        assert!(w.runtime.device_locks().active_leases().is_empty());
    });

    // Negative case C: Re-inspect matching target, arm RDP0 confirmation, then cancel/close modal -> lease released, zero destructive calls!
    std::fs::write(
        &state_json,
        r#"{"sn": "37FF71064E57343680D91143", "dev_id": "0x410", "dev_name": "STM32F103 Medium-density", "flash_kib": 64}"#,
    )
    .unwrap();
    click(vcx, "stlink-maint-read-info");
    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| {
            w.flash_panel
                .maintenance_modal
                .as_ref()
                .is_some_and(|m| m.session.is_some() && m.task.is_none())
        })
    });
    click(vcx, "stlink-maint-select-rdp0");
    click(vcx, "stlink-maint-confirm-checkbox");
    click(vcx, "stlink-maint-close-btn");
    assert!(!wb.read_with(vcx, |w, _| w.is_stlink_maintenance_modal_open()));
    assert!(wb.read_with(vcx, |w, _| {
        w.runtime.device_locks().active_leases().is_empty()
    }));

    let calls = std::fs::read_to_string(&cube_log).unwrap();
    assert!(
        !calls.contains("-e all") && !calls.contains("-rdu"),
        "zero destructive commands may be dispatched across mismatch, swap, or cancel:\n{calls}"
    );
}

#[cfg(windows)]
fn write_test_python_shim(dir: &Path, stem: &str, py_code: &str) -> std::path::PathBuf {
    let py_path = dir.join(format!("{stem}_impl.py"));
    std::fs::write(&py_path, py_code).expect("write python shim script");
    let cmd_path = dir.join(format!("{stem}.cmd"));
    std::fs::write(
        &cmd_path,
        format!(
            "@echo off\r\npython -u \"{}\" %*\r\nexit /b %ERRORLEVEL%\r\n",
            py_path.display()
        ),
    )
    .expect("write python cmd wrapper");
    cmd_path
}

pub(in crate::app) fn build_synthetic_arm_elf(phdrs: &[(u32, &[u8])]) -> Vec<u8> {
    const EHDR_SIZE: usize = 52;
    const PHDR_SIZE: usize = 32;
    const SHDR_SIZE: usize = 40;
    const PT_LOAD: u32 = 1;
    const SHT_PROGBITS: u32 = 1;
    const SHT_STRTAB: u32 = 3;

    // Minimal DWARF v4 CU header so source-debug readiness passes cleanly.
    let mut debug_info = Vec::new();
    debug_info.extend_from_slice(&8u32.to_le_bytes());
    debug_info.extend_from_slice(&4u16.to_le_bytes());
    debug_info.extend_from_slice(&0u32.to_le_bytes());
    debug_info.push(4);
    debug_info.push(1); // DW_TAG_compile_unit
    let debug_abbrev = [1, 0x11, 0, 0, 0, 0];
    // DWARF v4 main.c line table, including an executable row at 0x08000040.
    let debug_line = b"\x29\0\0\0\x04\0\x16\0\0\0\x02\x01\x01\xfb\x0e\x05\0\x01\x01\x01\0main.c\0\0\0\0\0\0\x05\x02\x40\0\0\x08\x01\x02\x02\0\x01\x01";

    let phoff = EHDR_SIZE;
    let mut cursor = phoff + phdrs.len() * PHDR_SIZE;
    let mut ph_offsets = Vec::with_capacity(phdrs.len());
    for (_, data) in phdrs {
        while !cursor.is_multiple_of(4) {
            cursor += 1;
        }
        ph_offsets.push(cursor as u32);
        cursor += data.len();
    }

    let sections: [(&str, u32, &[u8]); 3] = [
        (".debug_abbrev", SHT_PROGBITS, &debug_abbrev),
        (".debug_info", SHT_PROGBITS, &debug_info),
        (".debug_line", SHT_PROGBITS, debug_line),
    ];
    let mut shstrtab = vec![0u8];
    let mut sec_meta = Vec::new();
    for (name, sh_type, data) in sections {
        while !cursor.is_multiple_of(4) {
            cursor += 1;
        }
        let name_off = shstrtab.len() as u32;
        shstrtab.extend_from_slice(name.as_bytes());
        shstrtab.push(0);
        let data_off = cursor as u32;
        cursor += data.len();
        sec_meta.push((name_off, sh_type, data_off, data.len() as u32, data));
    }
    let shstr_name_off = shstrtab.len() as u32;
    shstrtab.extend_from_slice(b".shstrtab\0");
    while !cursor.is_multiple_of(4) {
        cursor += 1;
    }
    let shstr_off = cursor as u32;
    cursor += shstrtab.len();
    while !cursor.is_multiple_of(4) {
        cursor += 1;
    }
    let shoff = cursor as u32;
    let shnum = (sec_meta.len() + 2) as u16;
    let shstrndx = (sec_meta.len() + 1) as u16;
    let mut buf = vec![0u8; cursor + (shnum as usize) * SHDR_SIZE];

    buf[0..4].copy_from_slice(b"\x7fELF");
    buf[4] = 1;
    buf[5] = 1;
    buf[6] = 1;
    buf[16..18].copy_from_slice(&2u16.to_le_bytes());
    buf[18..20].copy_from_slice(&40u16.to_le_bytes());
    buf[20..24].copy_from_slice(&1u32.to_le_bytes());
    buf[24..28].copy_from_slice(&0x0800_0001u32.to_le_bytes());
    buf[28..32].copy_from_slice(&(phoff as u32).to_le_bytes());
    buf[32..36].copy_from_slice(&shoff.to_le_bytes());
    buf[40..42].copy_from_slice(&(EHDR_SIZE as u16).to_le_bytes());
    buf[42..44].copy_from_slice(&(PHDR_SIZE as u16).to_le_bytes());
    buf[44..46].copy_from_slice(&(phdrs.len() as u16).to_le_bytes());
    buf[46..48].copy_from_slice(&(SHDR_SIZE as u16).to_le_bytes());
    buf[48..50].copy_from_slice(&shnum.to_le_bytes());
    buf[50..52].copy_from_slice(&shstrndx.to_le_bytes());

    for (i, (addr, data)) in phdrs.iter().enumerate() {
        let base = phoff + i * PHDR_SIZE;
        let off = ph_offsets[i];
        let len = data.len() as u32;
        buf[base..base + 4].copy_from_slice(&PT_LOAD.to_le_bytes());
        buf[base + 4..base + 8].copy_from_slice(&off.to_le_bytes());
        buf[base + 8..base + 12].copy_from_slice(&addr.to_le_bytes());
        buf[base + 12..base + 16].copy_from_slice(&addr.to_le_bytes());
        buf[base + 16..base + 20].copy_from_slice(&len.to_le_bytes());
        buf[base + 20..base + 24].copy_from_slice(&len.to_le_bytes());
        buf[base + 24..base + 28].copy_from_slice(&5u32.to_le_bytes());
        buf[base + 28..base + 32].copy_from_slice(&4u32.to_le_bytes());
        buf[off as usize..off as usize + data.len()].copy_from_slice(data);
    }

    for (i, (name_off, sh_type, data_off, len, data)) in sec_meta.iter().enumerate() {
        buf[*data_off as usize..*data_off as usize + data.len()].copy_from_slice(data);
        let sh = shoff as usize + (i + 1) * SHDR_SIZE;
        buf[sh..sh + 4].copy_from_slice(&name_off.to_le_bytes());
        buf[sh + 4..sh + 8].copy_from_slice(&sh_type.to_le_bytes());
        buf[sh + 16..sh + 20].copy_from_slice(&data_off.to_le_bytes());
        buf[sh + 20..sh + 24].copy_from_slice(&len.to_le_bytes());
        buf[sh + 32..sh + 36].copy_from_slice(&1u32.to_le_bytes());
    }
    buf[shstr_off as usize..shstr_off as usize + shstrtab.len()].copy_from_slice(&shstrtab);
    let shstr_hdr = shoff as usize + (shstrndx as usize) * SHDR_SIZE;
    buf[shstr_hdr..shstr_hdr + 4].copy_from_slice(&shstr_name_off.to_le_bytes());
    buf[shstr_hdr + 4..shstr_hdr + 8].copy_from_slice(&SHT_STRTAB.to_le_bytes());
    buf[shstr_hdr + 16..shstr_hdr + 20].copy_from_slice(&shstr_off.to_le_bytes());
    buf[shstr_hdr + 20..shstr_hdr + 24].copy_from_slice(&(shstrtab.len() as u32).to_le_bytes());
    buf[shstr_hdr + 32..shstr_hdr + 36].copy_from_slice(&1u32.to_le_bytes());
    buf
}

pub(in crate::app) fn write_device_test_presets(project: &Path) {
    std::fs::write(
        project.join("CMakePresets.json"),
        r#"{"version":3,"configurePresets":[{"name":"Debug","generator":"Ninja","binaryDir":"${sourceDir}/build"}]}"#,
    )
    .unwrap();
}

pub(in crate::app) fn inject_admitted_build_artifact(
    w: &mut PinaraWorkbench,
    elf_path: &Path,
    elf_bytes: &[u8],
    art_id: &str,
) -> pinara_core::BuildArtifact {
    use pinara_core::{
        BuildRunSummary, BuildStatus, DiagnosticsSummary, SourceStateSummary, TaskId,
    };
    use pinara_engine::persistence::ArtifactCaptureInput;

    std::fs::write(elf_path, elf_bytes).unwrap();
    let ws_root = w.workspace_root_path().unwrap().to_path_buf();
    let ws_id = w.workspace.as_ref().unwrap().workspace_id;
    let art = w
        .artifact_store
        .capture_with_program_image_sync(
            ArtifactCaptureInput {
                target_identity: None,
                artifact_id: art_id.into(),
                workspace_root: ws_root.clone(),
                target_id: Some("firmware".into()),
                target_name: Some("firmware".into()),
                build_configuration: None,
                configure_preset: "Debug".into(),
                toolchain_fingerprint: "test-tc".into(),
                configuration_digest: "cfg".into(),
                build_directory: ws_root.join("build"),
                original_elf_path: elf_path.to_path_buf(),
                build_started_at_ms: 100,
                build_finished_at_ms: 200,
                source_state: SourceStateSummary::default(),
                diagnostics: DiagnosticsSummary::default(),
                memory_layout: pinara_core::MemoryLayoutSpec::default(),
                raw_build_output: None,
                flash_image: None,
            },
            None,
        )
        .expect("capture synthetic artifact");
    w.cmake_project.selected_preset = Some("Debug".into());
    w.cmake_project.selected_target = Some("firmware".into());
    w.cmake_project.configuring = false;
    w.cmake_project.inspecting = false;
    let summary = BuildRunSummary {
        target_identity: Some(art.effective_target_identity()),
        task_id: TaskId(1),
        workspace_id: ws_id,
        workspace_epoch: w.workspace_epoch,
        action: BuildActionKind::Build,
        preset_name: "Debug".into(),
        target_name: Some("firmware".into()),
        build_dir: ws_root.join("build"),
        parallel_jobs: 2,
        configured_this_run: false,
        status: BuildStatus::Succeeded,
        started_at_ms: 100,
        finished_at_ms: 200,
        duration_ms: 100,
        command_line_display: "cmake --build".into(),
        exit_code: Some(0),
        verified_elf: None,
        artifact: Some(art.clone()),
        source_modified_during_build: false,
        stdout_truncated: false,
        stderr_truncated: false,
        job_cleanup_error: None,
    };
    w.build_panel.last_run = Some(summary.clone());
    w.build_panel.last_successful_build = Some(summary);
    assert_eq!(
        w.active_artifact_for_current_target()
            .map(|artifact| artifact.artifact_id.as_str()),
        Some(art_id),
        "the injected artifact must be admitted for the current preset and target"
    );
    art
}

pub(in crate::app) fn make_tool_entry(
    kind: pinara_core::ToolKind,
    exe: std::path::PathBuf,
    scripts_dir: Option<std::path::PathBuf>,
) -> pinara_core::ToolDetectionEntry {
    use pinara_core::{ToolCandidate, ToolDetectionEntry, ToolPathSource, ToolProbeStatus};
    let cand = ToolCandidate {
        kind,
        path: exe,
        source: ToolPathSource::PathEnv,
        status: ToolProbeStatus::Available,
        version: Some("1.0.0".into()),
        version_line: Some("1.0.0".into()),
        raw_output_preview: "1.0.0".into(),
        duration_ms: 1,
        extra_note: None,
        scripts_dir,
    };
    ToolDetectionEntry {
        kind,
        configured_path: None,
        active: Some(cand.clone()),
        candidates: vec![cand],
        version_drift: None,
    }
}

#[gpui_kit::test]
fn p1_1_and_p1_2_cross_workspace_probe_hint_requires_confirmation_and_blocks_duplicate_serials(
    cx: &mut TestAppContext,
) {
    use pinara_core::{ConnectedProbe, ProbeKind, ProbeSelector};
    use pinara_engine::flash::ProbeInventory;

    cx.background_executor.allow_parking();
    let root = unique_test_dir("p1-1-cross-ws");
    let ws_a = root.join("workspace_a");
    let ws_b = root.join("workspace_b");
    for ws in [&ws_a, &ws_b] {
        std::fs::create_dir_all(ws.join(".pinara")).unwrap();
        write_device_test_presets(ws);
        std::fs::write(
            ws.join("CMakeLists.txt"),
            "cmake_minimum_required(VERSION 3.22)\nproject(p C)\n",
        )
        .unwrap();
        std::fs::write(
            ws.join(".pinara/project.toml"),
            "[device]\nchip = \"stm32f103_md\"\n",
        )
        .unwrap();
    }

    let (wb, vcx) = cx.add_window_view(|window, cx| {
        gpui_kit::init(cx);
        gpui_kit::base::set_reduce_motion_preference(
            gpui_kit::base::ReduceMotionPreference::Reduce,
            cx,
        );
        PinaraWorkbench::new_with_config(
            EngineRuntime::new().unwrap(),
            Some(ws_a.clone()),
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
            w.active_target_chip().is_some() && w.flash_panel.probes.local_config_loaded
        })
    });

    let probe_1 = ConnectedProbe {
        selector: ProbeSelector::with_serial(ProbeKind::StLink, "37FF0001_FIRST"),
        vendor_id: 0x0483,
        product_id: 0x3748,
        product_name: Some("ST-LINK #1".into()),
        container_id: Some("{11111111-1111-1111-1111-111111111111}".into()),
        usb_topology_key: Some("usb:1:2.1".into()),
        interfaces: Vec::new(),
        associated_com_ports: Vec::new(),
    };
    let probe_2 = ConnectedProbe {
        selector: ProbeSelector::with_serial(ProbeKind::StLink, "37FF0002_SECOND"),
        vendor_id: 0x0483,
        product_id: 0x3748,
        product_name: Some("ST-LINK #2".into()),
        container_id: Some("{22222222-2222-2222-2222-222222222222}".into()),
        usb_topology_key: Some("usb:1:2.2".into()),
        interfaces: Vec::new(),
        associated_com_ports: Vec::new(),
    };

    // Workspace A selects probe_1 (option 0) -> persists to ws_a/.pinara/local.toml AND global probe_serials.
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.dismiss_workspace_trust_modal(cx);
            w.apply_workspace_trust_choice(
                pinara_core::WorkspaceTrustState::Trusted,
                false,
                window,
                cx,
            );
            w.flash_panel.probes.inventory = Some(ProbeInventory::from_connected(
                vec![probe_1.clone(), probe_2.clone()],
                vec![],
            ));
            assert!(
                w.ensure_probe_or_prompt(super::probes::PendingProbeAction::ProbeCheck, cx)
                    .is_none()
            );
            assert!(w.is_probe_picker_modal_open());
        });
        window.render_frame(cx);
    });
    click(vcx, "probe-modal-option-0");
    click(vcx, "probe-modal-confirm");
    pump_until(vcx, 800, |cx| {
        ws_a.join(".pinara/local.toml").is_file()
            && wb.read_with(cx, |w, _| !w.is_probe_picker_modal_open())
    });
    assert_eq!(
        wb.read_with(vcx, |w, _| {
            w.settings_ui
                .config
                .probe_serials
                .get(&ProbeKind::StLink)
                .cloned()
        }),
        Some("37FF0001_FIRST".to_string())
    );

    // Switch to Workspace B (no local.toml), with [probe_2, probe_1] connected.
    // Global probe_serials MUST NOT skip Workspace B confirmation; modal must open with option 1 preselected!
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.open_folder(ws_b.clone(), window, cx);
        });
    });
    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| {
            w.active_target_chip().is_some() && w.flash_panel.probes.local_config_loaded
        })
    });
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.dismiss_workspace_trust_modal(cx);
            w.apply_workspace_trust_choice(
                pinara_core::WorkspaceTrustState::Trusted,
                false,
                window,
                cx,
            );
            w.flash_panel.probes.inventory = Some(ProbeInventory::from_connected(
                vec![probe_2.clone(), probe_1.clone()],
                vec![],
            ));
            assert!(
                w.active_probe_selector().is_err(),
                "Workspace B without local.toml must NOT auto-select Workspace A's global probe"
            );
            w.open_stlink_maintenance_modal(window, cx);
            assert!(
                !w.is_stlink_maintenance_modal_open(),
                "maintenance modal must wait for Workspace B probe confirmation"
            );
            assert!(w.is_probe_picker_modal_open());
            assert_eq!(
                w.flash_panel.probes.modal.as_ref().unwrap().selected_index,
                1,
                "global probe_serials should preselect probe_1 at index 1 as a hint"
            );
        });
        window.render_frame(cx);
    });

    // Workspace B selects probe_2 (option 0) and confirms -> persists ws_b/.pinara/local.toml.
    click(vcx, "probe-modal-option-0");
    click(vcx, "probe-modal-confirm");
    pump_until(vcx, 800, |cx| {
        ws_b.join(".pinara/local.toml").is_file()
            && wb.read_with(cx, |w, _| !w.is_probe_picker_modal_open())
    });
    vcx.update(|_, cx| {
        wb.update(cx, |w, cx| w.close_stlink_maintenance_modal(cx));
    });

    // Reopen Workspace A -> restores probe_1; reopen Workspace B -> restores probe_2!
    vcx.update(|window, cx| wb.update(cx, |w, cx| w.open_folder(ws_a.clone(), window, cx)));
    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| w.flash_panel.probes.local_config_loaded)
    });
    vcx.update(|_, cx| {
        wb.update(cx, |w, _| {
            w.flash_panel.probes.inventory = Some(ProbeInventory::from_connected(
                vec![probe_2.clone(), probe_1.clone()],
                vec![],
            ));
            assert_eq!(
                w.active_probe_selector().unwrap().raw_serial_str(),
                Some("37FF0001_FIRST")
            );
        });
    });

    vcx.update(|window, cx| wb.update(cx, |w, cx| w.open_folder(ws_b.clone(), window, cx)));
    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| w.flash_panel.probes.local_config_loaded)
    });
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.dismiss_workspace_trust_modal(cx);
            w.apply_workspace_trust_choice(
                pinara_core::WorkspaceTrustState::Trusted,
                false,
                window,
                cx,
            );
            w.flash_panel.probes.inventory = Some(ProbeInventory::from_connected(
                vec![probe_2.clone(), probe_1.clone()],
                vec![],
            ));
            assert_eq!(
                w.active_probe_selector().unwrap().raw_serial_str(),
                Some("37FF0002_SECOND")
            );

            // P1-2 GPUI gate: two distinct physical probes sharing the same serial must block
            // maintenance and flash dispatch instead of collapsing or guessing!
            let dup_a = ConnectedProbe {
                selector: ProbeSelector::with_serial(ProbeKind::StLink, "37FF0002_SECOND"),
                usb_topology_key: Some("usb:1:3.1".into()),
                container_id: Some("{AAAAAAAA-AAAA-AAAA-AAAA-AAAAAAAAAAAA}".into()),
                ..probe_2.clone()
            };
            let dup_b = ConnectedProbe {
                selector: ProbeSelector::with_serial(ProbeKind::StLink, "37ff0002_second"),
                usb_topology_key: Some("usb:1:3.2".into()),
                container_id: Some("{BBBBBBBB-BBBB-BBBB-BBBB-BBBBBBBBBBBB}".into()),
                ..probe_2.clone()
            };
            w.flash_panel.probes.inventory =
                Some(ProbeInventory::from_connected(vec![dup_a, dup_b], vec![]));
            assert!(w.active_probe_selector().is_err());
            inject_admitted_build_artifact(
                w,
                &root.join("dup_fw.elf"),
                &build_synthetic_arm_elf(&[(0x0800_0000, &[0x11; 64])]),
                "art-dup",
            );
            w.start_flash(window, cx);
            assert!(w.flash_panel.task.is_none());
            assert!(w.flash_panel.warning.is_some());
            w.open_stlink_maintenance_modal(window, cx);
            assert!(!w.is_stlink_maintenance_modal_open());
        });
    });
}

#[cfg(windows)]
#[gpui_kit::test]
fn p2_1_gpui_pack_only_part_routes_to_pyocd_flash_and_debug_and_rejects_substring_uid(
    cx: &mut TestAppContext,
) {
    use pinara_core::{
        ConnectedProbe, DeviceBackendToolCandidate, DeviceBackendToolKind, FlashFailureKind,
        FlashStatus, ProbeKind, ProbeSelector, ToolKind, ToolPathSource, ToolchainProbeReport,
    };
    use pinara_engine::debug::{DebugMode, DebugState, StopPolicy};
    use pinara_engine::flash::ProbeInventory;

    cx.background_executor.allow_parking();
    let root = unique_test_dir("p2-1-gpui-pack");
    let project = root.join("project");
    std::fs::create_dir_all(project.join(".pinara")).unwrap();
    write_device_test_presets(&project);
    std::fs::write(
        project.join("CMakeLists.txt"),
        "cmake_minimum_required(VERSION 3.22)\nproject(u5 C)\n",
    )
    .unwrap();
    let pack_file = project.join("Keil.STM32U5xx_DFP.pack");
    std::fs::write(&pack_file, b"PK\x03\x04fake-pack").unwrap();
    // Pack-only part number with NO built-in OpenOCD family entry!
    std::fs::write(
        project.join(".pinara/project.toml"),
        "[device]\nchip = \"STM32U575ZITx\"\npack = \"Keil.STM32U5xx_DFP.pack\"\n",
    )
    .unwrap();

    let pyocd_log = root.join("pyocd_gpui.log");
    let cfg_json = root.join("pyocd_gpui_cfg.json");
    std::fs::write(&cfg_json, r#"{"uids": ["DaP-U5-01"]}"#).unwrap();

    let pyocd_shim = write_test_python_shim(
        &root,
        "pyocd",
        &format!(
            r#"import sys, json, re, socket
with open(r"{log}", "a", encoding="utf-8") as lf:
    lf.write(" ".join(sys.argv[1:]) + "\n")
with open(r"{cfg}", "r", encoding="utf-8") as cf:
    cfg = json.load(cf)
sub = sys.argv[1] if len(sys.argv) > 1 else ""
if sub == "json":
    print(json.dumps({{"pyocd_version": "0.36.0", "status": 0, "boards": [{{"unique_id": u}} for u in cfg["uids"]]}}))
    sys.exit(0)
elif sub == "flash":
    print("0000500 I Erased 8192 bytes (1 sector), programmed 64 bytes (1 page) [loader]")
    sys.exit(0)
elif sub == "cmd":
    for i, a in enumerate(sys.argv):
        if a == "-c" and i + 1 < len(sys.argv):
            m = re.match(r'^savemem\s+0x([0-9A-Fa-f]+)\s+(\d+)\s+"([^"]+)"$', sys.argv[i + 1])
            if m:
                ln = int(m.group(2))
                with open(m.group(3), "wb") as out_f:
                    out_f.write(bytes([0x5A]) * ln)
    sys.exit(0)
elif sub == "reset":
    print("Resetting target")
    sys.exit(0)
elif sub == "gdbserver":
    port = int(sys.argv[sys.argv.index("--port") + 1])
    srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    srv.bind(("127.0.0.1", port))
    srv.listen(1)
    print(f"0000100 I GDB server started on port {{port}} [gdbserver]", flush=True)
    conn, _ = srv.accept()
    try:
        while conn.recv(1024):
            pass
    finally:
        conn.close()
        srv.close()
    sys.exit(0)
sys.exit(1)
"#,
            log = pyocd_log.display(),
            cfg = cfg_json.display(),
        ),
    );

    let gdb_shim = write_test_python_shim(
        &root,
        "arm-none-eabi-gdb",
        r#"import sys, re, socket
sock = None
print("(gdb)", flush=True)
for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    m = re.match(r"^(\d+)(.*)$", line)
    tok = m.group(1) if m else ""
    cmd = m.group(2).strip() if m else line
    if cmd.startswith("-target-select"):
        pm = re.search(r"127\.0\.0\.1:(\d+)", cmd)
        if pm:
            sock = socket.create_connection(("127.0.0.1", int(pm.group(1))), timeout=5)
        print(f"{tok}^connected", flush=True)
        print('*stopped,reason="signal-received",frame={addr="0x08000000",func="Reset_Handler",args=[]},thread-id="1",stopped-threads="all"', flush=True)
    elif cmd.startswith("-data-read-memory-bytes"):
        parts = cmd.split()
        ln = int(parts[-1])
        print(f'{tok}^done,memory=[{{begin="{parts[-2]}",offset="0x00000000",end="0x08000100",contents="' + ("5a" * ln) + '"}]', flush=True)
    elif cmd.startswith("-break-insert"):
        print(f'{tok}^done,bkpt={{number="1",type="hw breakpoint",disp="del",enabled="y",addr="0x08000010",func="main",file="main.c",fullname="E:/main.c",line="3"}}', flush=True)
    elif cmd.startswith("-exec-continue"):
        print(f"{tok}^running", flush=True)
        print('*running,thread-id="all"', flush=True)
        print('*stopped,reason="breakpoint-hit",disp="del",bkptno="1",frame={addr="0x08000010",func="main",args=[]},thread-id="1",stopped-threads="all"', flush=True)
    elif cmd.startswith("-stack-list-frames"):
        print(f"{tok}^done,stack=[]", flush=True)
    elif cmd.startswith("-data-list-register-names"):
        print(f"{tok}^done,register-names=[]", flush=True)
    elif cmd.startswith("-data-list-register-values"):
        print(f"{tok}^done,register-values=[]", flush=True)
    elif cmd.startswith("-stack-list-variables"):
        print(f"{tok}^done,variables=[]", flush=True)
    elif cmd.startswith("-target-disconnect") or cmd.startswith("-target-detach"):
        if sock is not None:
            sock.close()
            sock = None
        print(f"{tok}^done", flush=True)
    elif cmd.startswith("-gdb-exit"):
        if sock is not None:
            sock.close()
            sock = None
        print(f"{tok}^exit", flush=True)
        sys.exit(0)
    else:
        print(f"{tok}^done", flush=True)
"#,
    );

    let (wb, vcx) = cx.add_window_view(|window, cx| {
        gpui_kit::init(cx);
        gpui_kit::base::set_reduce_motion_preference(
            gpui_kit::base::ReduceMotionPreference::Reduce,
            cx,
        );
        let mut wb = PinaraWorkbench::new_with_config(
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
        );
        wb.flash_store = FlashRecordStore::new(root.join("records"));
        wb
    });
    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| w.active_target_chip().is_some())
    });

    let resolved_chip = wb.read_with(vcx, |w, _| w.active_target_chip().unwrap());
    assert_eq!(resolved_chip.chip_name, "STM32U575ZITx");
    assert_eq!(
        resolved_chip.pyocd_target.as_deref(),
        Some("stm32u575zitx"),
        "Pack-only part must preserve exact pyOCD target without 11-char truncation"
    );

    let dap = ConnectedProbe {
        selector: ProbeSelector::with_serial(ProbeKind::CmsisDap, "DaP-U5-01"),
        vendor_id: 0x0D28,
        product_id: 0x0204,
        product_name: Some("CMSIS-DAP".into()),
        container_id: None,
        usb_topology_key: Some("usb:1:4".into()),
        interfaces: Vec::new(),
        associated_com_ports: Vec::new(),
    };
    let elf_bytes = build_synthetic_arm_elf(&[(0x0800_0000, &[0x5A; 64])]);

    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.dismiss_workspace_trust_modal(cx);
            w.apply_workspace_trust_choice(
                pinara_core::WorkspaceTrustState::Trusted,
                false,
                window,
                cx,
            );
            let mut report = ToolchainProbeReport::new(1, 1);
            report.entries.insert(
                ToolKind::ArmGdb,
                make_tool_entry(ToolKind::ArmGdb, gdb_shim.clone(), None),
            );
            report.device_backend_tools.insert(
                DeviceBackendToolKind::PyOcd,
                DeviceBackendToolCandidate {
                    kind: DeviceBackendToolKind::PyOcd,
                    executable: pyocd_shim.clone(),
                    source: ToolPathSource::PathEnv,
                    available: true,
                    version: Some("0.36.0".into()),
                    auxiliary_dir: None,
                    error_detail: None,
                },
            );
            w.tools_settings.report = Some(report);
            w.flash_panel.probes.inventory =
                Some(ProbeInventory::from_connected(vec![dap], vec![]));
            inject_admitted_build_artifact(w, &root.join("u5.elf"), &elf_bytes, "art-u5");
            w.start_flash(window, cx);
        });
    });
    pump_until(vcx, 1500, |cx| {
        wb.read_with(cx, |w, _| {
            w.flash_panel.task.is_none() && w.flash_panel.latest.is_some()
        })
    });
    let flash_rec = wb.read_with(vcx, |w, _| w.flash_panel.latest.clone().unwrap());
    assert_eq!(flash_rec.status, FlashStatus::Succeeded, "{flash_rec:?}");
    assert!(flash_rec.is_verified_success());
    vcx.update(|window, cx| {
        window.render_frame(cx);
        assert!(window.find("build-flash-success").visible());
    });

    // GPUI Debug Launch on Pack-only STM32U575ZITx -> spawns pyocd gdbserver with exact target & pack!
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.start_debug(
                DebugMode::Launch {
                    stop_at: Some("main".into()),
                },
                window,
                cx,
            );
        });
    });
    pump_until(vcx, 1500, |cx| {
        wb.read_with(cx, |w, _| {
            assert!(
                w.debug_panel.has_active_session(),
                "{} / {}",
                w.debug_panel.test_error(),
                w.status_notice
            );
            w.debug_panel.test_state() == Some(DebugState::Halted)
        })
    });
    vcx.update(|_, cx| {
        wb.update(cx, |w, _| w.debug_panel.test_stop(StopPolicy::KeepHalted));
    });
    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| !w.debug_panel.has_active_session())
    });

    let logged = std::fs::read_to_string(&pyocd_log).unwrap();
    assert!(
        logged.contains("flash --no-config -t stm32u575zitx -u DaP-U5-01 --pack"),
        "{logged}"
    );
    assert!(
        logged.contains("gdbserver --no-config -O resume_on_disconnect=false"),
        "{logged}"
    );
    assert!(
        logged.contains("-t stm32u575zitx -u DaP-U5-01 --pack"),
        "{logged}"
    );

    // Negative case: Selected DaP-U5-01 vanishes, leaving ONLY superstring UID "0700-DaP-U5-01-EXTRA".
    // Both GPUI Flash and GPUI Debug Launch MUST refuse to connect instead of hitting pyOCD `-u` substring match!
    std::fs::write(&pyocd_log, "").unwrap();
    std::fs::write(&cfg_json, r#"{"uids": ["0700-DaP-U5-01-EXTRA"]}"#).unwrap();
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.flash_panel.latest = None;
            w.start_flash(window, cx);
        });
    });
    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| {
            w.flash_panel.task.is_none() && w.flash_panel.latest.is_some()
        })
    });
    let sub_rec = wb.read_with(vcx, |w, _| w.flash_panel.latest.clone().unwrap());
    assert_eq!(sub_rec.status, FlashStatus::Failed);
    assert_eq!(sub_rec.failure_kind, Some(FlashFailureKind::ProbeNotFound));

    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.start_debug(
                DebugMode::Launch {
                    stop_at: Some("main".into()),
                },
                window,
                cx,
            );
        });
    });
    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| !w.debug_panel.has_active_session())
    });
    let notice = wb.read_with(vcx, |w, _| w.status_notice.clone());
    assert!(notice.contains("0700-DaP-U5-01-EXTRA"), "{notice}");
    let sub_log = std::fs::read_to_string(&pyocd_log).unwrap();
    assert!(
        !sub_log.contains("flash ") && !sub_log.contains("gdbserver "),
        "neither flash nor gdbserver may launch when only a superstring UID exists:\n{sub_log}"
    );
}

#[cfg(windows)]
#[gpui_kit::test]
fn p2_3_and_p2_5_and_p2_6_gpui_split_preflight_exact_part_capacity_and_openocd_script_gate(
    cx: &mut TestAppContext,
) {
    use pinara_core::{
        ConnectedProbe, DeviceBackendKind, ProbeKind, ProbeSelector, SupportTier, ToolKind,
        ToolchainProbeReport,
    };
    use pinara_engine::debug::{DebugMode, DebugState, StopPolicy};
    use pinara_engine::flash::ProbeInventory;

    cx.background_executor.allow_parking();
    let root = unique_test_dir("p2-3-5-6-gpui");
    let project = root.join("project");
    std::fs::create_dir_all(project.join(".pinara")).unwrap();
    write_device_test_presets(&project);
    std::fs::write(
        project.join("CMakeLists.txt"),
        "cmake_minimum_required(VERSION 3.22)\nproject(h7 C)\n",
    )
    .unwrap();
    // P2-3: Auto mode with external_loader (.stldr) configured, NO CubeProgrammer installed,
    // ONLY OpenOCD (with valid scripts_dir) + Arm GDB installed!
    std::fs::write(
        project.join(".pinara/project.toml"),
        "[device]\nchip = \"stm32h7x\"\nexternal_loader = \"MT25TL01G.stldr\"\n",
    )
    .unwrap();

    let scripts_dir = root.join("openocd scripts");
    std::fs::create_dir_all(scripts_dir.join("target")).unwrap();
    std::fs::create_dir_all(scripts_dir.join("interface")).unwrap();

    let openocd_log = root.join("openocd_attach.log");
    let openocd_shim = write_test_python_shim(
        &root,
        "openocd",
        &format!(
            r#"import sys, re, socket
with open(r"{log}", "a", encoding="utf-8") as lf:
    lf.write(" ".join(sys.argv[1:]) + "\n")
port = 3333
for a in sys.argv[1:]:
    m = re.search(r"(?:gdb_port|-gdb-port)\s+(\d+)", a)
    if m:
        port = int(m.group(1))
srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
srv.bind(("127.0.0.1", port))
srv.listen(1)
print(f"Info : Listening on port {{port}} for gdb connections", file=sys.stderr, flush=True)
conn, _ = srv.accept()
try:
    while conn.recv(1024):
        pass
finally:
    conn.close()
    srv.close()
sys.exit(0)
"#,
            log = openocd_log.display()
        ),
    );

    let gdb_shim = write_test_python_shim(
        &root,
        "arm-none-eabi-gdb",
        r#"import sys, re, socket
sock = None
print("(gdb)", flush=True)
for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    m = re.match(r"^(\d+)(.*)$", line)
    tok = m.group(1) if m else ""
    cmd = m.group(2).strip() if m else line
    if cmd.startswith("-target-select"):
        pm = re.search(r"127\.0\.0\.1:(\d+)", cmd)
        if pm:
            sock = socket.create_connection(("127.0.0.1", int(pm.group(1))), timeout=5)
        print(f"{tok}^connected", flush=True)
        print('*stopped,reason="signal-received",frame={addr="0x08000010",func="main",args=[]},thread-id="1",stopped-threads="all"', flush=True)
    elif cmd.startswith("-stack-list-frames"):
        print(f"{tok}^done,stack=[]", flush=True)
    elif cmd.startswith("-data-list-register-names"):
        print(f"{tok}^done,register-names=[]", flush=True)
    elif cmd.startswith("-data-list-register-values"):
        print(f"{tok}^done,register-values=[]", flush=True)
    elif cmd.startswith("-stack-list-variables"):
        print(f"{tok}^done,variables=[]", flush=True)
    elif cmd.startswith("-target-disconnect") or cmd.startswith("-target-detach"):
        if sock is not None:
            sock.close()
            sock = None
        print(f"{tok}^done", flush=True)
    elif cmd.startswith("-gdb-exit"):
        if sock is not None:
            sock.close()
            sock = None
        print(f"{tok}^exit", flush=True)
        sys.exit(0)
    else:
        print(f"{tok}^done", flush=True)
"#,
    );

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
        wb.read_with(cx, |w, _| w.active_target_chip().is_some())
    });

    let stlink = ConnectedProbe {
        selector: ProbeSelector::with_serial(ProbeKind::StLink, "37FF71064E57343680D91143"),
        vendor_id: 0x0483,
        product_id: 0x3748,
        product_name: Some("STM32 STLink".into()),
        container_id: None,
        usb_topology_key: Some("usb:1:1".into()),
        interfaces: Vec::new(),
        associated_com_ports: Vec::new(),
    };

    // Artifact has an internal Flash segment AND an external QSPI segment at 0x9000_0000!
    let ext_elf =
        build_synthetic_arm_elf(&[(0x0800_0000, &[0x11; 64]), (0x9000_0000, &[0x22; 64])]);

    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.dismiss_workspace_trust_modal(cx);
            w.apply_workspace_trust_choice(
                pinara_core::WorkspaceTrustState::Trusted,
                false,
                window,
                cx,
            );
            let mut report = ToolchainProbeReport::new(1, 1);
            report.entries.insert(
                ToolKind::OpenOcd,
                make_tool_entry(
                    ToolKind::OpenOcd,
                    openocd_shim.clone(),
                    Some(scripts_dir.clone()),
                ),
            );
            report.entries.insert(
                ToolKind::ArmGdb,
                make_tool_entry(ToolKind::ArmGdb, gdb_shim.clone(), None),
            );
            w.tools_settings.report = Some(report);
            w.flash_panel.probes.inventory =
                Some(ProbeInventory::from_connected(vec![stlink.clone()], vec![]));
            inject_admitted_build_artifact(w, &root.join("h7_ext.elf"), &ext_elf, "art-h7-ext");

            // 1. Flash preflight requires CubeProgrammer (for .stldr) -> fails cleanly.
            assert!(w.flash_inputs().is_err());

            // 2. Launch preflight routes to OpenOCD (no external loader capability) -> fails BEFORE spawning OpenOCD!
            let launch_mode = DebugMode::Launch {
                stop_at: Some("main".into()),
            };
            assert!(w.debug_preflight_for_mode(&launch_mode).is_err());
            w.start_debug(launch_mode, window, cx);
            assert!(!w.debug_panel.has_active_session());
            assert!(!w.debug_panel.test_error().is_empty());

            // 3. Attach preflight & start_debug(AttachAndHalt) DO NOT require CubeProgrammer or external loader!
            w.debug_preflight_for_mode(&DebugMode::AttachAndHalt)
                .expect("attach should not need a flash loader");
            w.start_debug(DebugMode::AttachAndHalt, window, cx);
            assert!(w.debug_panel.has_active_session());
        });
    });
    assert!(
        !openocd_log.exists()
            || std::fs::read_to_string(&openocd_log)
                .unwrap_or_default()
                .lines()
                .count()
                <= 1
    );
    pump_until(vcx, 1500, |cx| {
        wb.read_with(cx, |w, _| {
            assert!(
                w.debug_panel.has_active_session(),
                "{} / {}",
                w.debug_panel.test_error(),
                w.status_notice
            );
            w.debug_panel.test_state() == Some(DebugState::Halted)
        })
    });

    // A debug session owns the probe. The failed check must be visible outside the flash tab.
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.settings_ui.config.show_build_flash_success = false;
            w.start_probe_check(window, cx);
            assert!(w.flash_panel.probe_check.task.is_some());
        });
    });
    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| w.flash_panel.probe_check.task.is_none())
    });
    vcx.update(|window, cx| {
        window.render_frame(cx);
        let notice = window.find("flash-warning");
        assert!(notice.visible());
        assert!(notice.label().unwrap().contains("37FF71064E57343680D91143"));
        let viewport = window.viewport_size();
        assert!(notice.bounds().center().x > viewport.width / 2.);
        assert!(notice.bounds().center().y > viewport.height / 2.);
        window.click("dismiss-flash-warning", cx);
    });
    assert!(wb.read_with(vcx, |w, _| w.flash_panel.warning.is_none()));

    vcx.update(|_, cx| {
        wb.update(cx, |w, _| w.debug_panel.test_stop(StopPolicy::KeepHalted));
    });
    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| !w.debug_panel.has_active_session())
    });

    // P2-5 GPUI consistency: 96 KiB ELF on STM32F103CBTx (128 KiB, Experimental) vs STM32F103C8Tx (64 KiB, Verified).
    let elf_96k = build_synthetic_arm_elf(&[(0x0800_0000, &vec![0x33; 96 * 1024])]);
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            let dev = w.cmake_project.project_config.device.as_mut().unwrap();
            dev.external_loader = None;
            dev.chip = Some("STM32F103CBTx".into());
            inject_admitted_build_artifact(w, &root.join("cb_96k.elf"), &elf_96k, "art-cb-96k");

            let cb_chip = w.active_target_chip().unwrap();
            assert_eq!(cb_chip.flash_size_kib(), Some(128));
            assert_eq!(
                cb_chip.support_tier_for(ProbeKind::StLink, DeviceBackendKind::OpenOcd),
                SupportTier::Experimental
            );
            assert!(
                w.flash_inputs().is_ok(),
                "CB (128 KiB) must admit 96 KiB ELF for Flash"
            );
            assert!(
                w.debug_preflight_for_mode(&DebugMode::Launch {
                    stop_at: Some("main".into())
                })
                .is_ok(),
                "CB (128 KiB) must admit 96 KiB ELF for Debug Launch"
            );

            // Switch to C8 (64 KiB, Verified) -> BOTH Flash and Debug Launch reject the same 96 KiB ELF!
            w.cmake_project.project_config.device.as_mut().unwrap().chip =
                Some("STM32F103C8Tx".into());
            let c8_chip = w.active_target_chip().unwrap();
            assert_eq!(c8_chip.flash_size_kib(), Some(64));
            assert_eq!(
                c8_chip.support_tier_for(ProbeKind::StLink, DeviceBackendKind::OpenOcd),
                SupportTier::Verified
            );
            assert!(w.flash_inputs().is_err());
            assert!(
                w.debug_preflight_for_mode(&DebugMode::Launch {
                    stop_at: Some("main".into())
                })
                .is_err()
            );

            // P2-6 GPUI OpenOCD missing scripts_dir gate across Flash, ProbeCheck, and Debug!
            let elf_1k = build_synthetic_arm_elf(&[(0x0800_0000, &[0x44; 1024])]);
            inject_admitted_build_artifact(w, &root.join("c8_1k.elf"), &elf_1k, "art-c8-1k");
            assert!(w.flash_inputs().is_ok());

            let mut no_scripts_report = ToolchainProbeReport::new(2, 2);
            no_scripts_report.entries.insert(
                ToolKind::OpenOcd,
                make_tool_entry(ToolKind::OpenOcd, openocd_shim.clone(), None),
            );
            no_scripts_report.entries.insert(
                ToolKind::ArmGdb,
                make_tool_entry(ToolKind::ArmGdb, gdb_shim.clone(), None),
            );
            w.tools_settings.report = Some(no_scripts_report);
            assert!(w.ready_openocd_installation().is_none());
            assert!(w.flash_inputs().is_err());
            assert!(
                w.debug_preflight_for_mode(&DebugMode::AttachAndHalt)
                    .is_err()
            );
            w.flash_panel.warning = None;
            w.start_probe_check(window, cx);
            assert!(w.flash_panel.probe_check.task.is_none());
            assert!(w.flash_panel.warning.is_some());
        });
    });
}

#[gpui_kit::test]
fn p2_4_gpui_local_toml_preserves_rapid_probe_and_backend_updates_and_protects_corrupt_or_future_files(
    cx: &mut TestAppContext,
) {
    use pinara_core::{DeviceBackendPreference, ProbeKind, ProbeSelector};

    cx.background_executor.allow_parking();
    let root = unique_test_dir("p2-4-gpui-local-toml");
    let ws_ok = root.join("ws_ok");
    let ws_corrupt = root.join("ws_corrupt");
    let ws_future = root.join("ws_future");
    for ws in [&ws_ok, &ws_corrupt, &ws_future] {
        std::fs::create_dir_all(ws.join(".pinara")).unwrap();
        std::fs::write(
            ws.join("CMakeLists.txt"),
            "cmake_minimum_required(VERSION 3.22)\nproject(p C)\n",
        )
        .unwrap();
        std::fs::write(
            ws.join(".pinara/project.toml"),
            "[device]\nchip = \"stm32f103_md\"\n",
        )
        .unwrap();
    }
    let corrupt_raw = "this = [is not valid toml\n";
    std::fs::write(ws_corrupt.join(".pinara/local.toml"), corrupt_raw).unwrap();
    let future_raw = "schema_version = 99\nfuture_field = \"must_not_be_clobbered\"\n";
    std::fs::write(ws_future.join(".pinara/local.toml"), future_raw).unwrap();

    let (wb, vcx) = cx.add_window_view(|window, cx| {
        gpui_kit::init(cx);
        gpui_kit::base::set_reduce_motion_preference(
            gpui_kit::base::ReduceMotionPreference::Reduce,
            cx,
        );
        PinaraWorkbench::new_with_config(
            EngineRuntime::new().unwrap(),
            Some(ws_ok.clone()),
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
        wb.read_with(cx, |w, _| w.flash_panel.probes.local_config_loaded)
    });

    // 1. Rapid consecutive updates in ws_ok: bind probe + switch backend preference in the same turn,
    // then reopen workspace and confirm BOTH selections survived on disk!
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.bind_workspace_probe(
                ProbeSelector::with_serial(ProbeKind::StLink, "37FF77778888"),
                Some(window),
                cx,
            );
            w.set_local_backend_preference(DeviceBackendPreference::CubeProgrammerCli, cx);
        });
    });
    pump_until(vcx, 1000, |_| {
        std::fs::read_to_string(ws_ok.join(".pinara/local.toml"))
            .is_ok_and(|s| s.contains("37FF77778888") && s.contains("cube_programmer_cli"))
    });

    // 2. Open ws_corrupt -> warning reported, subsequent probe/backend edits MUST NOT overwrite corrupt file!
    vcx.update(|window, cx| wb.update(cx, |w, cx| w.open_folder(ws_corrupt.clone(), window, cx)));
    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| w.flash_panel.probes.local_config_loaded)
    });
    wb.read_with(vcx, |w, _| {
        assert!(w.flash_panel.probes.local_config_blocked_error.is_some());
        assert!(w.flash_panel.warning.is_some());
    });
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.bind_workspace_probe(
                ProbeSelector::with_serial(ProbeKind::CmsisDap, "DaP-CLOBBER"),
                Some(window),
                cx,
            );
            w.set_local_backend_preference(DeviceBackendPreference::OpenOcd, cx);
        });
    });
    assert_eq!(
        std::fs::read_to_string(ws_corrupt.join(".pinara/local.toml")).unwrap(),
        corrupt_raw
    );

    // 3. Open ws_future (schema_version = 99) -> warning reported, subsequent edits MUST NOT overwrite future file!
    vcx.update(|window, cx| wb.update(cx, |w, cx| w.open_folder(ws_future.clone(), window, cx)));
    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| w.flash_panel.probes.local_config_loaded)
    });
    wb.read_with(vcx, |w, _| {
        assert!(w.flash_panel.probes.local_config_blocked_error.is_some());
        assert!(w.flash_panel.warning.is_some());
    });
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.bind_workspace_probe(
                ProbeSelector::with_serial(ProbeKind::CmsisDap, "DaP-CLOBBER-2"),
                Some(window),
                cx,
            );
            w.set_local_backend_preference(DeviceBackendPreference::PyOcdPack, cx);
        });
    });
    assert_eq!(
        std::fs::read_to_string(ws_future.join(".pinara/local.toml")).unwrap(),
        future_raw
    );

    // 4. Reopen ws_ok -> verify both probe and backend override are restored intact!
    vcx.update(|window, cx| wb.update(cx, |w, cx| w.open_folder(ws_ok.clone(), window, cx)));
    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| w.flash_panel.probes.local_config_loaded)
    });
    wb.read_with(vcx, |w, _| {
        let remembered = w
            .flash_panel
            .probes
            .local_config
            .remembered_selector()
            .unwrap();
        assert_eq!(remembered.probe_kind, ProbeKind::StLink);
        assert_eq!(remembered.raw_serial_str(), Some("37FF77778888"));
        assert_eq!(
            w.effective_backend_preference(),
            DeviceBackendPreference::CubeProgrammerCli
        );
    });
}
