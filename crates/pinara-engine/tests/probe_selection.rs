use pinara_core::{
    AppSettings, FlashOptions, ProbeKind, ProbeSelector, build_openocd_flash_plan,
    find_device_profile, flash::build_openocd_debug_args,
};
use std::path::Path;

#[test]
fn selects_one_or_restores_an_unambiguous_serial_of_the_requested_kind() {
    let kind = ProbeKind::CmsisDap;
    let first = ProbeSelector::with_serial(kind, "Dap-aB");
    let second = ProbeSelector::with_serial(kind, "DAP-AB");
    let stlink = ProbeSelector::with_serial(ProbeKind::StLink, "DAP-AB");
    let mut inventory = pinara_engine::flash::ProbeInventory::default();
    assert!(inventory.select(kind, None).is_err());
    inventory.probes.extend([first.clone(), stlink]);
    assert_eq!(inventory.select(kind, None), Ok(&first));
    inventory.warnings.push((kind, "occupied".into()));
    assert!(inventory.select(kind, None).is_err());
    assert_eq!(inventory.select(kind, Some("Dap-aB")), Ok(&first));
    inventory.warnings.clear();
    inventory.probes.extend([second, ProbeSelector::any(kind)]);
    assert!(inventory.select(kind, None).is_err());
    assert!(inventory.select(kind, Some("gone")).is_err());
    let mut settings = AppSettings::default();
    settings.probe_serials.insert(kind, "Dap-aB".into());
    let saved: AppSettings = toml::from_str(&toml::to_string(&settings).unwrap()).unwrap();
    let remembered = saved.probe_serials[&kind].as_str();
    assert_eq!(inventory.select(kind, Some(remembered)), Ok(&first));
    inventory.probes.push(first);
    assert!(inventory.select(kind, Some(remembered)).is_err());
}

#[test]
fn flash_and_debug_pass_the_same_case_sensitive_serial_and_target_script() {
    for (board, target) in [
        ("stm32f103_md", "stm32f1x"),
        ("stm32f4x", "stm32f4x"),
        ("stm32g4x", "stm32g4x"),
        ("stm32h7x", "stm32h7x"),
    ] {
        for (adapter, kind, serial) in [
            ("cmsis_dap", ProbeKind::CmsisDap, "Dap-aB"),
            ("stlink", ProbeKind::StLink, "ABC123"),
        ] {
            let profile = find_device_profile(&format!("{board}_{adapter}")).unwrap();
            let selector = ProbeSelector::with_serial(kind, serial);
            let flash = build_openocd_flash_plan(
                &profile,
                &selector,
                Path::new("test.elf"),
                &FlashOptions::default(),
                &[],
            )
            .unwrap();
            let debug = build_openocd_debug_args(&profile, &selector, 4123).unwrap();
            for args in [&flash.args, &debug] {
                assert!(args.contains(&format!("adapter serial \"{serial}\"")));
                assert!(args.contains(&format!("target/{target}.cfg")));
                assert!(
                    args.iter()
                        .any(|arg| arg == kind.default_interface_script().unwrap())
                );
            }
            assert!(
                debug
                    .iter()
                    .any(|arg| arg.contains("-gdb-port 4123 -work-area-backup 1"))
            );
            assert!(debug.iter().any(|arg| arg.contains("-event gdb-detach")));
        }
    }
}

#[test]
fn cmsis_dap_leases_use_case_insensitive_match_key_while_preserving_raw_serial() {
    use pinara_core::{DeviceOperationKind, TaskId, WorkspaceId};
    use pinara_engine::flash::DeviceLockRegistry;
    let registry = DeviceLockRegistry::new();
    let acquire = |serial: &str| {
        registry.try_acquire(
            &ProbeSelector::with_serial(ProbeKind::CmsisDap, serial),
            TaskId(1),
            WorkspaceId(1),
            DeviceOperationKind::Debug,
            "debug",
        )
    };
    let first = acquire("Dap-aB").unwrap();
    assert_eq!(first.info().probe_serial.as_deref(), Some("Dap-aB"));
    // Uppercased PnP reference to the same physical probe must conflict via `match_key()`
    assert!(acquire("DAP-AB").is_err());
    assert!(acquire("Dap-aB").is_err());
    // A second physical CMSIS-DAP probe with a distinct serial runs concurrently
    let _second = acquire("Dap-cD").unwrap();
}

#[tokio::test]
#[ignore = "requires at least one attached USB debug probe"]
async fn enumerates_connected_usb_probes() {
    let probes = pinara_engine::flash::enumerate_probes().await.unwrap();
    assert!(!probes.probes.is_empty(), "{:?}", probes.warnings);
    for probe in probes.probes {
        println!("{}", probe.display_label());
    }
}

#[test]
#[ignore = "requires xPack OpenOCD on PATH; only loads scripts, never connects to a board"]
fn openocd_configures_the_debug_cpu_for_each_profile() {
    for profile in pinara_core::builtin_device_profiles() {
        let selector = ProbeSelector::with_serial(profile.probe_kind, "Dap-aB");
        let args = build_openocd_debug_args(&profile, &selector, 43210).unwrap();
        let result = std::process::Command::new("openocd")
            .args(args)
            .args(["-c", r#"echo "CHECK=[target current],[[target current] cget -gdb-port],[[target current] cget -work-area-backup]"; shutdown"#])
            .output().unwrap();
        let output = format!(
            "{}{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        let cpu = match profile.target_script.as_str() {
            "target/stm32f1x.cfg" => "stm32f1x.cpu",
            "target/stm32f4x.cfg" => "stm32f4x.cpu",
            "target/stm32g4x.cfg" => "stm32g4x.cpu",
            "target/stm32h7x.cfg" => "stm32h7x.cpu0",
            script => panic!("missing debug CPU expectation for {script}"),
        };
        assert!(
            result.status.success() && output.contains(&format!("CHECK={cpu},43210,1")),
            "{}: {output}",
            profile.id
        );
    }
}
