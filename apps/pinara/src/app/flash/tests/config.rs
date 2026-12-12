use super::*;
use pinara_core::{
    DeviceBackendPreference, OpenOcdInstallation, ProbeKind, ProbeSelector, ToolchainProbeReport,
    WorkspaceTrustState,
};
use pinara_engine::flash::ProbeInventory;
use std::path::PathBuf;

fn flash_workspace<'a>(
    cx: &'a mut TestAppContext,
    tag: &str,
) -> (PathBuf, Entity<PinaraWorkbench>, &'a mut VisualTestContext) {
    cx.background_executor.allow_parking();
    let root = unique_test_dir(tag);
    let project = root.join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(
        project.join("CMakeLists.txt"),
        "cmake_minimum_required(VERSION 3.22)\nproject(test C)\n",
    )
    .unwrap();
    write_device_test_presets(&project);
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
        wb.read_with(cx, |w, _| {
            w.can_configure_flash()
                && w.cmake_project.presets.is_some()
                && w.flash_panel.probes.local_config_loaded
        })
    });
    vcx.update(|_, cx| {
        wb.update(cx, |w, cx| {
            w.dismiss_workspace_trust_modal(cx);
            w.cmake_project.trust_state = WorkspaceTrustState::Trusted;
            w.results_tab = Some(ResultsTab::Flash);
            let mut report = ToolchainProbeReport::new(1, 1);
            report.openocd = Some(OpenOcdInstallation {
                executable: root.join("openocd.exe"),
                scripts_dir: Some(root.join("scripts")),
                target_scripts: vec![
                    "target/nordic/nrf52.cfg".into(),
                    "target/rp2040.cfg".into(),
                    "target/stm32u5x.cfg".into(),
                ],
                version: "0.12".into(),
            });
            w.tools_settings.report = Some(report);
            w.set_test_probe_inventory(ProbeInventory::default());
            cx.notify();
        })
    });
    (root, wb, vcx)
}

#[gpui_kit::test]
fn flash_config_saves_toolchain_target_and_options_only_on_confirm(cx: &mut TestAppContext) {
    let (root, wb, vcx) = flash_workspace(cx, "flash-dialog");
    let project = root.join("project/.pinara/project.toml");
    let local = root.join("project/.pinara/local.toml");
    click(vcx, "flash-configure");
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            let form = w.flash_panel.config.as_mut().unwrap();
            form.chip
                .update(cx, |i, cx| i.set_value("STM32U575ZITx", window, cx));
        });
        window.render_frame(cx);
        let script = window.find("flash-target-script");
        assert!(
            script
                .value()
                .is_some_and(|v| v.contains("target/stm32u5x.cfg"))
        );
        wb.update(cx, |w, _| {
            w.flash_panel.config.as_mut().unwrap().backend = DeviceBackendPreference::PyOcdPack;
        });
    });
    click(vcx, "flash-config-cancel");
    assert!(!project.exists() && !local.exists());
    wb.read_with(vcx, |w, _| {
        assert!(w.active_target_chip().is_none());
        assert_eq!(
            w.effective_backend_preference(),
            DeviceBackendPreference::Auto
        );
        assert!(w.detected_boards().is_empty());
    });
    click(vcx, "flash-configure");
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            let form = w.flash_panel.config.as_mut().unwrap();
            form.chip
                .update(cx, |i, cx| i.set_value("Pico", window, cx));
            form.speed
                .update(cx, |i, cx| i.set_value("2000", window, cx));
            form.timeout
                .update(cx, |i, cx| i.set_value("2", window, cx));
            form.backend = DeviceBackendPreference::OpenOcd;
        });
    });
    click(vcx, "flash-target-script");
    vcx.update(|window, cx| {
        window.render_frame(cx);
        assert_eq!(window.find("flash-target-script").expanded(), Some(true));
        window.input("rp2040", cx);
    });
    // Select confirms the filtered row in a deferred GPUI update.
    vcx.run_until_parked();
    vcx.update(|window, cx| window.press("enter", cx));
    vcx.run_until_parked();
    vcx.update(|window, cx| {
        window.render_frame(cx);
        assert_eq!(window.find("flash-target-script").expanded(), Some(false));
        assert_eq!(
            window.find("flash-target-script").value(),
            Some("target/rp2040.cfg")
        );
    });
    click(vcx, "flash-tab-download");
    click(vcx, "flash-config-verify");
    click(vcx, "flash-config-reset");
    click(vcx, "flash-config-save");
    assert!(!project.exists() && !local.exists());
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            assert!(w.is_flash_config_open() && w.active_target_chip().is_none());
            let form = w.flash_panel.config.as_ref().unwrap();
            form.timeout
                .update(cx, |i, cx| i.set_value("45", window, cx));
        })
    });
    click(vcx, "flash-config-save");
    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| {
            !w.is_saving_project_config() && local.exists() && project.exists()
        })
    });
    wb.read_with(vcx, |w, _| {
        assert!(!w.is_flash_config_open());
        let chip = w.active_target_chip().unwrap();
        assert_eq!(chip.chip_name, "Pico");
        assert_eq!(chip.adapter_speed_khz, Some(2000));
        assert_eq!(chip.target_script, "target/rp2040.cfg");
        assert!(
            w.detected_boards().is_empty(),
            "project settings are not hardware discoveries"
        );
        let cfg = w.cmake_project.project_config.flash.as_ref().unwrap();
        assert!(!cfg.verify && !cfg.run_after_flash);
        assert_eq!(cfg.timeout_secs, 45);
        let selector = ProbeSelector::with_serial(ProbeKind::CmsisDap, "test-probe");
        let plan = pinara_core::build_openocd_flash_plan(
            &chip.to_device_profile(ProbeKind::CmsisDap, pinara_core::DeviceBackendKind::OpenOcd),
            &selector,
            &root.join("firmware.elf"),
            &cfg.options(None),
            &[],
        )
        .unwrap();
        assert!(plan.args.iter().any(|arg| arg == "adapter speed 2000"));
        assert!(plan.args.iter().any(|arg| arg == "target/rp2040.cfg"));
        let command = plan.args.last().unwrap();
        assert!(!command.contains("verify") && !command.contains("reset"));
    });
    let saved = std::fs::read_to_string(&project).unwrap();
    for field in [
        "Pico",
        "target/rp2040.cfg",
        "verify = false",
        "run_after_flash = false",
        "timeout_secs = 45",
        "adapter_speed_khz = 2000",
    ] {
        assert!(saved.contains(field), "missing {field} in {saved}");
    }
    assert!(!saved.contains("backend_override"));
    assert!(std::fs::read_to_string(local).unwrap().contains("open_ocd"));
    click(vcx, "flash-configure");
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            let image = build_synthetic_arm_elf(&[(0x0800_0000, &[0x44; 100])]);
            inject_admitted_build_artifact(
                w,
                &root.join("firmware.elf"),
                &image,
                "flash-config-fixture",
            );
            let form = w.flash_panel.config.as_ref().unwrap();
            assert_eq!(
                form.script.read(cx).selected_value().unwrap(),
                "target/rp2040.cfg"
            );
            form.image
                .update(cx, |i, cx| i.set_value("signed.bin", window, cx));
        })
    });
    click(vcx, "flash-config-save");
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            assert!(w.is_flash_config_open() && w.active_artifact_for_current_target().is_some());
            w.flash_panel
                .config
                .as_ref()
                .unwrap()
                .address
                .update(cx, |i, cx| i.set_value("0x08004000", window, cx));
        })
    });
    click(vcx, "flash-config-save");
    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| !w.is_saving_project_config())
    });
    wb.read_with(vcx, |w, _| {
        assert!(!w.is_flash_config_open());
        assert!(w.active_artifact_for_current_target().is_none());
        assert_eq!(
            w.cmake_project
                .project_config
                .flash
                .as_ref()
                .unwrap()
                .image_base_address,
            Some(0x08004000)
        );
    });
}

#[cfg(windows)]
#[gpui_kit::test]
fn board_picker_requires_target_evidence_and_forgets_failed_or_removed_probes(
    cx: &mut TestAppContext,
) {
    use pinara_core::{DeviceBackendToolCandidate, DeviceBackendToolKind, ToolPathSource};
    let (root, wb, vcx) = flash_workspace(cx, "board-discovery");
    let log = root.join("probe.log");
    let cube = write_test_python_shim(
        &root,
        "cube",
        &format!(
            r#"
import sys
with open(r"{log}", "a") as f:
    f.write(" ".join(sys.argv[1:]) + "\n")
sn = next(a[3:] for a in sys.argv if a.startswith("sn="))
print("ST-LINK SN  : " + sn)
print("Device ID   : 0x410")
print("Device name : STM32F103 Medium-density")
print("Flash size  : 64 KBytes")
"#,
            log = log.display()
        ),
    );
    let first = ProbeSelector::with_serial(ProbeKind::StLink, "ABC123");
    let second = ProbeSelector::with_serial(ProbeKind::StLink, "DEF456");
    let inventory = |probes| ProbeInventory {
        probes,
        ..Default::default()
    };
    vcx.update(|_, cx| {
        wb.update(cx, |w, cx| {
            let kind = DeviceBackendToolKind::Stm32CubeProgrammerCli;
            w.tools_settings
                .report
                .as_mut()
                .unwrap()
                .device_backend_tools
                .insert(
                    kind,
                    DeviceBackendToolCandidate {
                        kind,
                        executable: cube,
                        source: ToolPathSource::ConfiguredManual,
                        available: true,
                        version: None,
                        auxiliary_dir: None,
                        error_detail: None,
                    },
                );
            w.set_test_probe_inventory(inventory(vec![first.clone(), second.clone()]));
            w.bind_workspace_probe(first.clone(), None, cx);
            assert!(w.active_target_chip().is_none());
            assert!(w.detected_boards().is_empty());
            assert!(w.probe_check_available().is_ok());
        })
    });
    assert!(!log.exists());
    for probe in [&first, &second] {
        vcx.update(|_, cx| wb.update(cx, |w, cx| w.bind_workspace_probe(probe.clone(), None, cx)));
        vcx.update(|_, cx| wb.update(cx, |w, cx| w.open_results_tab(ResultsTab::Flash, cx)));
        pump_until(vcx, 1200, |cx| {
            wb.read_with(cx, |w, _| {
                w.flash_panel.probes.inventory.is_some() && w.flash_panel.probe_check.task.is_none()
            })
        });
    }
    let commands = std::fs::read_to_string(&log).unwrap();
    assert_eq!(
        commands.lines().collect::<Vec<_>>(),
        [
            "-c port=SWD sn=ABC123 mode=HOTPLUG",
            "-c port=SWD sn=DEF456 mode=HOTPLUG"
        ]
    );
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            let boards = w.detected_boards();
            assert_eq!(boards.len(), 2, "{:?}", w.flash_panel.warning);
            assert_eq!(boards[0].0, first);
            assert_eq!(boards[1].0, second);
            assert!(boards[0].1.contains("STM32F103") && boards[0].1.contains("64 KiB"));
            let chip = w.active_target_chip().unwrap();
            assert_eq!(chip.target_script, "target/stm32f1x.cfg");
            assert_eq!(chip.flash_size_kib(), Some(64));
            assert_eq!(chip.expected_device_id.as_deref(), Some("0x410"));
            assert!(chip.pyocd_target.is_none() && chip.ram_size_kib().is_none());
            assert!(w.cmake_project.project_config.device.is_none());
            w.cmake_project.project_config.device = Some(pinara_core::ProjectDeviceConfig {
                chip: Some("STM32F103CBTx".into()),
                ..Default::default()
            });
            assert_eq!(w.active_target_chip().unwrap().flash_size_kib(), Some(128));
            w.cmake_project.project_config.device = None;
            w.store_probe_inventory(inventory(vec![second.clone()]));
            assert_eq!(w.detected_boards(), boards[1..]);
            w.store_probe_inventory(inventory(vec![first.clone(), second.clone()]));
            assert_eq!(w.detected_boards(), boards[1..]);
            std::fs::write(root.join("cube_impl.py"), "print('ST-LINK SN  : DEF456')\n").unwrap();
            w.start_probe_check(window, cx);
            assert!(w.detected_boards().is_empty());
        })
    });
    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| w.flash_panel.probe_check.task.is_none())
    });
    wb.read_with(vcx, |w, _| {
        assert!(w.detected_boards().is_empty());
        assert!(w.active_target_chip().is_none());
        assert!(w.flash_panel.warning.is_some());
        assert!(w.runtime.device_locks().active_leases().is_empty());
    });
}

#[gpui_kit::test]
#[ignore = "requires one ST-LINK, CubeProgrammer, OpenOCD and a 64 KiB STM32F1"]
fn live_stlink_auto_detects_f1_without_project_configuration(cx: &mut TestAppContext) {
    let (root, wb, vcx) = flash_workspace(cx, "live-auto-detect");
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.tools_settings.report = None;
            w.set_test_probe_enumerator(std::sync::Arc::new(|| {
                Box::pin(pinara_engine::flash::enumerate_probes())
            }));
            w.start_toolchain_probe(window, cx);
            w.open_results_tab(ResultsTab::Flash, cx);
        });
    });
    pump_until(vcx, 3000, |cx| {
        wb.read_with(cx, |w, _| {
            w.tools_settings.report.is_some()
                && w.flash_panel.probes.inventory.is_some()
                && w.flash_panel.probe_check.task.is_none()
        })
    });
    wb.read_with(vcx, |w, _| {
        assert!(w.ready_cube_programmer_path().is_some());
        assert!(
            w.active_probe_selector().is_ok(),
            "ST-LINK unavailable: {:?}",
            w.flash_panel.probes.inventory
        );
        let chip = w
            .active_target_chip()
            .unwrap_or_else(|| panic!("{:?} {:?}", w.detected_boards(), w.flash_panel.warning));
        assert_eq!(chip.target_script, "target/stm32f1x.cfg");
        assert_eq!(chip.flash_size_kib(), Some(64));
        assert_eq!(chip.expected_device_id.as_deref(), Some("0x410"));
        w.validate_openocd_target(&chip).unwrap();
        assert!(!root.join("project/.pinara/project.toml").exists());
    });
}
