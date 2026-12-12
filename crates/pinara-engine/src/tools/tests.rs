use super::*;
use std::time::{SystemTime, UNIX_EPOCH};

fn test_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "pinara-discovery-{tag}-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&root).unwrap();
    root
}

fn shim(dir: &Path, name: &str, body: &str) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let path = dir.join(name);
    std::fs::write(&path, format!("@echo off\r\n{body}\r\n")).unwrap();
    path
}

fn options(root: &Path) -> ToolDiscoveryOptions {
    ToolDiscoveryOptions {
        working_dir: root.to_path_buf(),
        search_path_env: Some(OsString::new()),
        extra_search_dirs: Vec::new(),
        include_system_common_dirs: false,
        include_cmd_shims: true,
        timeout: Duration::from_secs(2),
        probe_epoch: 1,
    }
}

#[tokio::test]
async fn cube_programmer_failed_probe_stays_unavailable_and_unknown_success_is_ready() {
    for (tag, body, ready, detail) in [
        (
            "exit",
            "echo STM32CubeProgrammer version: 2.21.0\r\nexit /b 7",
            false,
            "Exited(7)",
        ),
        ("timeout", ":wait\r\ngoto wait", false, "TimedOut"),
        (
            "unknown",
            "echo Unrecognized version banner\r\nexit /b 0",
            true,
            "",
        ),
    ] {
        let root = test_dir(tag);
        let exe = shim(&root.join("custom"), "STM32_Programmer_CLI.cmd", body);
        let mut config = UserToolsConfig::default();
        config.set_host_tool_path(HostToolKind::Stm32CubeProgrammerCli, Some(exe.clone()));
        let mut opts = options(&root);
        if tag == "timeout" {
            opts.timeout = Duration::from_millis(500);
        }
        let report = probe_toolchains(&config, opts, CancelToken::new()).await;
        let host = &report.host_tools[&HostToolKind::Stm32CubeProgrammerCli];
        let backend = &report.device_backend_tools[&DeviceBackendToolKind::Stm32CubeProgrammerCli];
        assert_eq!(host.available, ready, "{tag}");
        assert_eq!(backend.available, ready, "{tag}");
        assert_eq!(host.path.as_deref(), Some(exe.as_path()));
        assert_eq!(backend.executable, exe);
        assert_eq!(host.version, None);
        assert_eq!(backend.version, None);
        if !ready {
            assert!(host.detail.as_deref().unwrap().contains(detail), "{host:?}");
        }
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[tokio::test]
async fn device_backends_reuse_manual_tools_once_without_probing_path_decoys() {
    let root = test_dir("manual");
    let manual = root.join("manual");
    let decoys = root.join("path");
    let marker = root.join("manual.log");
    let decoy_marker = root.join("decoy.log");
    let mut config = UserToolsConfig::default();
    let pairs = [
        (
            HostToolKind::Stm32CubeProgrammerCli,
            DeviceBackendToolKind::Stm32CubeProgrammerCli,
            "STM32_Programmer_CLI.cmd",
            "STM32CubeProgrammer version: 2.21.0",
        ),
        (
            HostToolKind::PyOcd,
            DeviceBackendToolKind::PyOcd,
            "pyocd.cmd",
            "0.36.0",
        ),
    ];
    for (host, _, name, banner) in pairs {
        let path = shim(
            &manual,
            name,
            &format!("echo probe>>\"{}\"\r\necho {banner}", marker.display()),
        );
        shim(
            &decoys,
            name,
            &format!(
                "echo decoy>>\"{}\"\r\necho {banner}",
                decoy_marker.display()
            ),
        );
        config.set_host_tool_path(host, Some(path));
    }
    let mut opts = options(&root);
    opts.search_path_env = Some(std::env::join_paths([&decoys]).unwrap());
    let report = probe_toolchains(&config, opts.clone(), CancelToken::new()).await;
    for (host, backend, name, _) in pairs {
        let expected = manual.join(name);
        assert_eq!(report.ready_host_tool_path(host), Some(expected.as_path()));
        let candidate = report.ready_device_backend_tool(backend).unwrap();
        assert_eq!(candidate.executable, expected);
        assert_eq!(candidate.source, ToolPathSource::ConfiguredManual);
    }
    assert_eq!(std::fs::read_to_string(&marker).unwrap().lines().count(), 2);
    assert!(!decoy_marker.exists());

    for (host, _, _, _) in pairs {
        config.set_host_tool_path(host, Some(manual.join("missing.exe")));
    }
    let missing = probe_toolchains(&config, opts, CancelToken::new()).await;
    for (host, backend, _, _) in pairs {
        assert!(missing.ready_host_tool_path(host).is_none());
        assert!(missing.ready_device_backend_tool(backend).is_none());
    }
    assert!(!decoy_marker.exists());
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn device_backends_reuse_st_search_and_extra_directory_tools() {
    let root = test_dir("search");
    let st_bin = root.join("st/STM32CubeProgrammer/bin");
    let cli = shim(
        &st_bin,
        "STM32_Programmer_CLI.cmd",
        "echo STM32CubeProgrammer version: 2.21.0",
    );
    let loaders = st_bin.join("ExternalLoader");
    std::fs::create_dir_all(&loaders).unwrap();
    let pyocd = shim(&root.join("python"), "pyocd.cmd", "echo 0.36.0");
    let config = UserToolsConfig {
        st_search_dirs: vec![root.join("st")],
        extra_search_dirs: vec![root.join("python")],
        ..Default::default()
    };
    let report = probe_toolchains(&config, options(&root), CancelToken::new()).await;
    let cli_backend = report
        .ready_device_backend_tool(DeviceBackendToolKind::Stm32CubeProgrammerCli)
        .unwrap();
    assert_eq!(cli_backend.executable, cli);
    assert_eq!(cli_backend.auxiliary_dir.as_ref(), Some(&loaders));
    assert_eq!(
        report
            .ready_device_backend_tool(DeviceBackendToolKind::PyOcd)
            .unwrap()
            .executable,
        pyocd
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn windows_make_discovery_prefers_make_then_mingw32_make_in_path_and_extra_dirs() {
    let root = test_dir("make-names");
    for use_path in [true, false] {
        let dir = root.join(if use_path { "path" } else { "extra" });
        std::fs::create_dir_all(&dir).unwrap();
        let mingw = dir.join("mingw32-make.exe");
        std::fs::write(&mingw, b"").unwrap();
        let mut opts = options(&root);
        if use_path {
            opts.search_path_env = Some(std::env::join_paths([&dir]).unwrap());
        } else {
            opts.extra_search_dirs.push(dir.clone());
        }
        let config = UserToolsConfig::default();
        let eco = discover_local_ecosystem_readonly_sync(
            &config,
            &EcosystemScanOptions {
                include_system_common_dirs: false,
                ..Default::default()
            },
            &CancelToken::new(),
        );
        let make_path = |opts: &ToolDiscoveryOptions| {
            discover_extended_cli_host_seeds(&config, opts, &eco, None, &CancelToken::new())
                .into_iter()
                .find(|(kind, _, _)| *kind == HostToolKind::GnuMake)
                .unwrap()
                .1
        };
        assert_eq!(make_path(&opts), mingw);
        let make = dir.join("make.exe");
        std::fs::write(&make, b"").unwrap();
        assert_eq!(make_path(&opts), make);
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn automatic_device_discovery_tries_the_next_candidate_after_failure() {
    let root = test_dir("fallback");
    let bad = root.join("bad");
    let good = root.join("good");
    shim(&bad, "pyocd.cmd", "exit /b 7");
    let expected = shim(&good, "pyocd.cmd", "echo 0.36.0");
    let mut opts = options(&root);
    opts.extra_search_dirs = vec![bad, good];
    let report = probe_toolchains(&UserToolsConfig::default(), opts, CancelToken::new()).await;
    assert_eq!(
        report.ready_host_tool_path(HostToolKind::PyOcd),
        Some(expected.as_path())
    );
    assert_eq!(
        report
            .ready_device_backend_tool(DeviceBackendToolKind::PyOcd)
            .unwrap()
            .executable,
        expected
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn windows_mingw_make_uses_the_existing_version_validation() {
    let root = test_dir("make-version");
    let exe = shim(&root.join("bin"), "mingw32-make.cmd", "echo GNU Make 4.4.1");
    let mut opts = options(&root);
    opts.extra_search_dirs.push(root.join("bin"));
    let config = UserToolsConfig::default();
    let report = probe_toolchains(&config, opts.clone(), CancelToken::new()).await;
    assert_eq!(
        report.ready_host_tool_path(HostToolKind::GnuMake),
        Some(exe.as_path())
    );
    shim(&root.join("bin"), "mingw32-make.cmd", "echo unrelated tool");
    let report = probe_toolchains(&config, opts, CancelToken::new()).await;
    assert!(report.ready_host_tool_path(HostToolKind::GnuMake).is_none());
    std::fs::remove_dir_all(root).unwrap();
}
