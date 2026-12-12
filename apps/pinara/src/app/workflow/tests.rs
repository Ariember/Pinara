use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

use gpui_kit::TestAppContext;
use pinara_core::{
    BUILD_ARTIFACT_SCHEMA_VERSION, BuildActionKind, BuildArtifact, BuildFailureKind,
    BuildProviderKind, BuildRunSummary, BuildStatus, BuildTargetIdentity, DiagnosticCollection,
    DiagnosticsSummary, DiscoveredProjectEntry, ElfDebugInfo, ProbeKind, ProbeSelector,
    ProjectConfig, SerialDeviceConflictTarget, SourceStateSummary, TaskId, ToolKind,
    UserToolsConfig, WorkflowAbortReason, WorkflowIntent, WorkflowProviderKind, WorkflowTargetKey,
    WorkspaceEpoch, WorkspaceId, WorkspaceTrustState,
    serial::SerialPortInfo,
    serial_log::{SerialDirection, SerialFormat, SerialTimestamp},
};
use pinara_engine::{
    EngineRuntime,
    cmake::BuildRunOutcome,
    debug::DebugMode,
    flash::ProbeInventory,
    persistence::{ArtifactStore, FlashRecordStore, ToolsConfigStore},
    process::CancelToken,
    tools::{ToolDiscoveryOptions, probe_toolchains},
    watcher::WatchConfig,
};

use super::{PinaraWorkbench, WorkflowBuildProviderDriver};
use crate::app::LocalToolchainField;
use crate::app::flash::tests::click;
use crate::app::serial::SerialState;
use crate::app::tests::{pump_until, unique_test_dir};
use crate::panels::build_output::ResultsTab;
use crate::panels::settings::SettingsPage;
use crate::workbench::{DocumentBanner, WorkbenchConfig};

fn write_stm32f103_fixture(dest_project: &Path) {
    std::fs::create_dir_all(dest_project.join(".pinara")).unwrap();
    crate::app::arm_build::write_cmake(dest_project, "pinara_f103_minimal.elf", "cortex-m3", true);
    std::fs::write(
        dest_project.join(".pinara/project.toml"),
        "[device]\nprofile = \"stm32f103_md_stlink\"\n",
    )
    .unwrap();
}

/// Compiles a tiny native `.exe` test spy for `openocd.exe` and `arm-none-eabi-gdb.exe`
/// (avoiding Windows `.cmd` batch quoting traps on `-c "program \"...\""`) that passes
/// `--version` identity checks and appends every real device invocation to `invocations_log`.
fn write_device_spy_shims(shim_dir: &Path, invocations_log: &Path) -> (PathBuf, PathBuf) {
    std::fs::create_dir_all(shim_dir.join("scripts/target")).unwrap();
    std::fs::write(shim_dir.join("scripts/target/stm32f1x.cfg"), "").unwrap();
    let spy_src = shim_dir.join("device_spy.rs");
    let log_escaped = invocations_log.to_string_lossy().replace('\\', "\\\\");
    std::fs::write(
        &spy_src,
        format!(
            r#"use std::io::Write as _;
fn main() {{
    let args: Vec<String> = std::env::args().collect();
    let exe = std::path::Path::new(&args[0])
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if args.get(1).map(String::as_str) == Some("--version") {{
        if exe.contains("openocd") {{
            println!("Open On-Chip Debugger 0.12.0");
        }} else {{
            println!("GNU gdb (Arm GNU Toolchain 15.3) 16.3.90");
        }}
        return;
    }}
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open("{log_escaped}")
        .expect("open spy log");
    writeln!(f, "{{exe}}: {{}}", args[1..].join(" | ")).unwrap();
    if exe.contains("openocd") {{
        println!("** Programming Started **");
        println!("** Programming Finished **");
        println!("** Verify Started **");
        println!("** Verified OK **");
        println!("** Resetting Target **");
        println!("shutdown command invoked");
    }} else {{
        std::process::exit(1);
    }}
}}
"#
        ),
    )
    .unwrap();

    let openocd_exe = shim_dir.join("openocd.exe");
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let status = std::process::Command::new(rustc)
        .arg(&spy_src)
        .arg("-O")
        .arg("-o")
        .arg(&openocd_exe)
        .status()
        .expect("compile native test spy exe");
    assert!(status.success(), "rustc spy compilation must succeed");

    let gdb_exe = shim_dir.join("arm-none-eabi-gdb.exe");
    std::fs::copy(&openocd_exe, &gdb_exe).unwrap();

    (openocd_exe, gdb_exe)
}

fn read_invocations(log_path: &Path) -> Vec<String> {
    std::fs::read_to_string(log_path)
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

/// Offline workbench primary-entrypoint regression test (`W2-01` §5.4 & §7.2 #4):
///
/// Arms the workbench with real local `cmake` + `ninja` + `arm-none-eabi-gcc`, a valid ST-LINK
/// `ProbeInventory`, and live spy shims for `openocd` & `arm-none-eabi-gdb` so that **any**
/// fallback to `last_successful_build`, a residual `last_run`, or an on-disk `.elf` left over
/// from a prior build WILL execute `openocd`/`gdb` and fail the test immediately.
#[gpui_kit::test]
fn w201_top_bar_intents_flash_fresh_snapshot_and_never_flash_stale_firmware_on_compile_or_save_failure(
    cx: &mut TestAppContext,
) {
    cx.background_executor.allow_parking();
    let root = unique_test_dir("w201-anti-stale");
    let project = root.join("project");
    write_stm32f103_fixture(&project);

    let shim_dir = root.join("shims");
    let invocations_log = root.join("device_invocations.log");
    let (openocd_shim, gdb_shim) = write_device_spy_shims(&shim_dir, &invocations_log);

    // Discover real local build tools (CMake, Ninja, Arm GCC) and bind spy OpenOCD/GDB in isolated config_dir
    let runtime = EngineRuntime::new().unwrap();
    let host_report = runtime.handle().block_on(probe_toolchains(
        &UserToolsConfig::default(),
        ToolDiscoveryOptions {
            search_path_env: std::env::var_os("PATH"),
            ..ToolDiscoveryOptions::for_working_dir(project.clone())
        },
        CancelToken::new(),
    ));
    let cmake_exe = host_report
        .ready_tool_path(ToolKind::Cmake)
        .expect("local CMake required by baseline")
        .to_path_buf();
    let ninja_exe = host_report
        .ready_tool_path(ToolKind::Ninja)
        .expect("local Ninja required by baseline")
        .to_path_buf();
    let gcc_exe = host_report
        .ready_tool_path(ToolKind::ArmGcc)
        .expect("local Arm GCC required by baseline")
        .to_path_buf();

    let config_dir = root.join("config");
    let mut tools_cfg = UserToolsConfig::default();
    tools_cfg.set_tool_path(ToolKind::Cmake, Some(cmake_exe.clone()));
    tools_cfg.set_tool_path(ToolKind::Ninja, Some(ninja_exe.clone()));
    tools_cfg.set_tool_path(ToolKind::ArmGcc, Some(gcc_exe.clone()));
    tools_cfg.set_tool_path(ToolKind::OpenOcd, Some(openocd_shim));
    tools_cfg.set_tool_path(ToolKind::ArmGdb, Some(gdb_shim));
    runtime
        .handle()
        .block_on(ToolsConfigStore::new(config_dir.clone()).save(&tools_cfg))
        .unwrap();

    // Ensure ninja & arm-none-eabi-gcc parent dirs are on search_path_env so CMake finds them deterministically
    let mut path_dirs = vec![shim_dir.clone()];
    for exe in [&cmake_exe, &ninja_exe, &gcc_exe] {
        if let Some(p) = exe.parent() {
            path_dirs.push(p.to_path_buf());
        }
    }
    if let Some(existing_path) = std::env::var_os("PATH") {
        path_dirs.extend(std::env::split_paths(&existing_path));
    }
    let joined_path = std::env::join_paths(path_dirs).unwrap();

    let flash_records = FlashRecordStore::new(root.join("flash_records"));
    let (wb, vcx) = cx.add_window_view(|window, cx| {
        gpui_kit::init(cx);
        gpui_kit::base::set_reduce_motion_preference(
            gpui_kit::base::ReduceMotionPreference::Reduce,
            cx,
        );
        let mut wb = PinaraWorkbench::new_with_config(
            runtime.clone(),
            Some(project.clone()),
            None,
            WorkbenchConfig {
                config_dir: Some(config_dir),
                artifact_cache_dir: Some(root.join("artifacts")),
                tool_discovery_override: Some(ToolDiscoveryOptions {
                    working_dir: project.clone(),
                    search_path_env: Some(joined_path),
                    extra_search_dirs: vec![shim_dir],
                    include_system_common_dirs: false,
                    include_cmd_shims: true,
                    timeout: Duration::from_secs(5),
                    probe_epoch: 1,
                }),
                ..WorkbenchConfig::default()
            },
            window,
            cx,
        );
        wb.flash_store = flash_records;
        wb
    });

    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| {
            w.cmake_preset_catalog().is_some()
                && !w.is_tools_probing()
                && w.ready_tool_path(ToolKind::OpenOcd).is_some()
                && w.ready_tool_path(ToolKind::ArmGdb).is_some()
        })
    });

    // Seed a single valid ST-LINK probe in the test probe inventory so the device path is 100% armed
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.set_test_probe_inventory(ProbeInventory {
                connected: Vec::new(),
                probes: vec![ProbeSelector {
                    probe_kind: ProbeKind::StLink,
                    raw_serial: Some("066EFF5550558786".into()),
                }],
                warnings: Vec::new(),
            });
            w.apply_workspace_trust_choice(WorkspaceTrustState::Untrusted, false, window, cx);
        });
    });

    // 1) Clicking top-bar "烧录运行" while untrusted MUST block and never touch build or OpenOCD
    click(vcx, "btn-toolbar-flash-run");
    assert_eq!(
        wb.read_with(vcx, |w, _| w.workflow_pending_trust_intent()),
        Some(WorkflowIntent::FlashAndRun)
    );
    assert!(read_invocations(&invocations_log).is_empty());
    assert!(!project.join("build").exists());

    // Trust workspace and dismiss pending intent so we can click top-bar buttons explicitly
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.dismiss_build_trust_gate(cx);
            w.apply_workspace_trust_choice(WorkspaceTrustState::Trusted, false, window, cx);
        });
    });

    // 2) Positive control: click top-bar "烧录运行" (`btn-toolbar-flash-run`) on valid C firmware!
    // Must configure -> build -> verify fresh snapshot -> invoke OpenOCD spy with snapshot ELF!
    click(vcx, "btn-toolbar-flash-run");
    pump_until(vcx, 2000, |cx| {
        wb.read_with(cx, |w, _| {
            !w.is_workflow_running() && !w.is_building() && !w.flash_panel.is_running()
        })
    });

    let first_outcome = wb.read_with(vcx, |w, _| w.last_workflow_outcome().cloned().unwrap());
    assert!(
        first_outcome.succeeded,
        "positive control Flash & Run must succeed: {first_outcome:?}"
    );
    let first_artifact = wb.read_with(vcx, |w, _| {
        w.build_panel
            .last_successful_build
            .as_ref()
            .and_then(|s| s.artifact.clone())
            .expect("captured BuildArtifact #1")
    });
    assert!(first_artifact.original_elf_path.is_file());
    assert!(first_artifact.snapshot_elf_path.is_file());

    let positive_invocations = read_invocations(&invocations_log);
    assert_eq!(
        positive_invocations.len(),
        1,
        "positive control must invoke OpenOCD spy once: {positive_invocations:?}"
    );
    let expected_norm_snap =
        pinara_core::normalize_openocd_path(&first_artifact.snapshot_elf_path).unwrap();
    assert!(
        positive_invocations[0].contains(&expected_norm_snap),
        "OpenOCD must receive snapshot_elf_path ({expected_norm_snap}), got: {}",
        positive_invocations[0]
    );

    // Clear spy log while keeping BOTH the on-disk `.elf` AND `last_successful_build` / `ArtifactStore` intact!
    std::fs::remove_file(&invocations_log).unwrap();

    // 3) Introduce an unsaved C syntax error in `main.c` inside the workbench editor tab,
    //    then click top-bar `btn-toolbar-flash-run` AND `btn-toolbar-debug-run`!
    let main_c = project.join("main.c");
    let valid_main_source = std::fs::read_to_string(&main_c).unwrap();
    vcx.update(|window, cx| wb.update(cx, |w, cx| w.open_path(main_c.clone(), window, cx)));
    pump_until(vcx, 600, |cx| {
        wb.read_with(cx, |w, _| w.tab_strip.find_by_path(&main_c).is_some())
    });

    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            let doc_id = w.tab_strip.find_by_path(&main_c).unwrap();
            let broken = format!("{valid_main_source}\nint broken_compile_error = ;\n");
            w.tabs
                .get_mut(&doc_id)
                .unwrap()
                .editor
                .apply_formatted_text(broken, window, cx);
        });
    });

    // Click top-bar "烧录运行" -> must auto-save dirty tab, fail compile, focus Problems, and NEVER run OpenOCD!
    click(vcx, "btn-toolbar-flash-run");
    pump_until(vcx, 1500, |cx| {
        wb.read_with(cx, |w, _| !w.is_workflow_running() && !w.is_building())
    });

    // Verify residual ELF & Artifact #1 still exist (proving the stale-firmware trap was genuinely present!)
    assert!(first_artifact.original_elf_path.is_file());
    assert!(first_artifact.snapshot_elf_path.is_file());
    assert!(
        read_invocations(&invocations_log).is_empty(),
        "MUST NEVER flash stale firmware after compile error! Invocations: {:?}",
        read_invocations(&invocations_log)
    );
    let flash_fail_outcome = wb.read_with(vcx, |w, _| w.last_workflow_outcome().cloned().unwrap());
    assert!(!flash_fail_outcome.succeeded);
    assert!(matches!(
        flash_fail_outcome.abort_reason,
        Some(WorkflowAbortReason::ConfigureOrBuildFailed {
            failure_kind: Some(BuildFailureKind::CompileFailed),
            ..
        })
    ));
    assert_eq!(
        wb.read_with(vcx, |w, _| w.results_tab),
        Some(ResultsTab::Problems)
    );

    // Click top-bar "调试" (`btn-toolbar-debug-run`) -> must ALSO fuse on compile failure and NEVER spawn OpenOCD or GDB!
    click(vcx, "btn-toolbar-debug-run");
    pump_until(vcx, 1500, |cx| {
        wb.read_with(cx, |w, _| !w.is_workflow_running() && !w.is_building())
    });
    assert!(
        read_invocations(&invocations_log).is_empty(),
        "MUST NEVER debug stale firmware after compile error! Invocations: {:?}",
        read_invocations(&invocations_log)
    );
    let debug_fail_outcome = wb.read_with(vcx, |w, _| w.last_workflow_outcome().cloned().unwrap());
    assert!(!debug_fail_outcome.succeeded);
    assert!(matches!(
        debug_fail_outcome.abort_reason,
        Some(WorkflowAbortReason::ConfigureOrBuildFailed {
            failure_kind: Some(BuildFailureKind::CompileFailed),
            ..
        })
    ));

    // 4) Restore valid `main.c` and run top-bar "构建" (`btn-toolbar-build`) so `last_run` itself is `Succeeded`!
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            let doc_id = w.tab_strip.find_by_path(&main_c).unwrap();
            w.tabs
                .get_mut(&doc_id)
                .unwrap()
                .editor
                .apply_formatted_text(valid_main_source.clone(), window, cx);
        });
    });
    click(vcx, "btn-toolbar-build");
    pump_until(vcx, 1500, |cx| {
        wb.read_with(cx, |w, _| !w.is_workflow_running() && !w.is_building())
    });
    assert!(wb.read_with(vcx, |w, _| {
        w.last_workflow_outcome().unwrap().succeeded
            && w.build_panel
                .last_run
                .as_ref()
                .is_some_and(|r| r.status.is_success())
    }));
    assert!(read_invocations(&invocations_log).is_empty());

    // 5) Save-conflict fuse test: while `last_run` is `Succeeded`, make `main.c` dirty in the editor
    //    AND modify `main.c` externally on disk so atomic pre-build save hits `ExternalConflict`!
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            let doc_id = w.tab_strip.find_by_path(&main_c).unwrap();
            w.tabs
                .get_mut(&doc_id)
                .unwrap()
                .editor
                .apply_formatted_text(
                    format!("{valid_main_source}\n/* local unsaved edit */\n"),
                    window,
                    cx,
                );
        });
    });
    std::fs::write(
        &main_c,
        format!("{valid_main_source}\n/* disk external edit */\n"),
    )
    .unwrap();

    click(vcx, "btn-toolbar-flash-run");
    pump_until(vcx, 800, |cx| {
        wb.read_with(cx, |w, _| !w.is_workflow_running())
    });

    assert!(
        read_invocations(&invocations_log).is_empty(),
        "MUST NEVER flash prior last_run artifact when pre-build save hits conflict!"
    );
    let save_abort = wb.read_with(vcx, |w, _| w.last_workflow_outcome().cloned().unwrap());
    assert!(!save_abort.succeeded);
    assert!(matches!(
        save_abort.abort_reason,
        Some(WorkflowAbortReason::SaveBlockedOrFailed { .. })
    ));
    assert!(wb.read_with(vcx, |w, _| {
        matches!(
            w.document_banner,
            Some(DocumentBanner::ExternalConflict { .. })
        )
    }));

    let _ = std::fs::remove_dir_all(&root);
}

/// Offline workbench regression test for `B2-05` (§3.3.2):
/// - Detects `.ioc` in workspace and renders top-bar `btn-toolbar-cubemx`;
/// - Clicking `btn-toolbar-cubemx` when `STM32CubeMX.exe` is missing opens Toolchain Settings directly;
/// - Clicking `btn-toolbar-cubemx` once configured launches CubeMX detached with the exact `.ioc` path;
/// - Debounced CubeMX code-regeneration burst smoothly reloads clean open tabs, raises a non-destructive
///   conflict banner on dirty open tabs (without clean-tab reload wiping the dirty banner!), and
///   automatically reconfigures CMake + reloads `compile_commands.json` (plus tests non-CMake provider refresh).
#[gpui_kit::test]
fn b205_cubemx_ioc_open_settings_fallback_and_regeneration_syncs_clean_dirty_and_providers(
    cx: &mut TestAppContext,
) {
    cx.background_executor.allow_parking();
    let root = unique_test_dir("b205-cubemx");
    let project = root.join("cubemx_f103");
    write_stm32f103_fixture(&project);

    // Augment fixture with CubeMX layout: Demo.ioc + Core/Src/{gpio.c, usart_user.c} + cmake/stm32cubemx/CMakeLists.txt
    let core_src = project.join("Core").join("Src");
    let cmake_mx = project.join("cmake").join("stm32cubemx");
    std::fs::create_dir_all(&core_src).unwrap();
    std::fs::create_dir_all(&cmake_mx).unwrap();

    let ioc_path = project.join("Demo.ioc");
    let clean_tab_file = core_src.join("gpio.c");
    let dirty_tab_file = core_src.join("usart_user.c");
    let mx_cmake_file = cmake_mx.join("CMakeLists.txt");

    std::fs::write(
        &ioc_path,
        "Mcu.Family=STM32F1\nMcu.UserName=STM32F103C8Tx\n",
    )
    .unwrap();
    std::fs::write(&clean_tab_file, "void MX_GPIO_Init(void) { /* v1 */ }\n").unwrap();
    std::fs::write(
        &dirty_tab_file,
        "void User_UART_Hook(void) { /* disk v1 */ }\n",
    )
    .unwrap();
    std::fs::write(
        &mx_cmake_file,
        "target_sources(pinara_f103_minimal.elf PRIVATE\n    ${CMAKE_SOURCE_DIR}/Core/Src/gpio.c\n    ${CMAKE_SOURCE_DIR}/Core/Src/usart_user.c\n)\n",
    )
    .unwrap();

    let orig_root_cmake = std::fs::read_to_string(project.join("CMakeLists.txt")).unwrap();
    std::fs::write(
        project.join("CMakeLists.txt"),
        format!("{orig_root_cmake}\ninclude(cmake/stm32cubemx/CMakeLists.txt)\n"),
    )
    .unwrap();

    let runtime = EngineRuntime::new().unwrap();
    let host_report = runtime.handle().block_on(probe_toolchains(
        &UserToolsConfig::default(),
        ToolDiscoveryOptions {
            search_path_env: std::env::var_os("PATH"),
            ..ToolDiscoveryOptions::for_working_dir(project.clone())
        },
        CancelToken::new(),
    ));
    let cmake_exe = host_report
        .ready_tool_path(ToolKind::Cmake)
        .expect("local CMake")
        .to_path_buf();
    let ninja_exe = host_report
        .ready_tool_path(ToolKind::Ninja)
        .expect("local Ninja")
        .to_path_buf();
    let gcc_exe = host_report
        .ready_tool_path(ToolKind::ArmGcc)
        .expect("local Arm GCC")
        .to_path_buf();

    let config_dir = root.join("config");
    let mut tools_cfg = UserToolsConfig::default();
    tools_cfg.set_tool_path(ToolKind::Cmake, Some(cmake_exe.clone()));
    tools_cfg.set_tool_path(ToolKind::Ninja, Some(ninja_exe.clone()));
    tools_cfg.set_tool_path(ToolKind::ArmGcc, Some(gcc_exe.clone()));
    runtime
        .handle()
        .block_on(ToolsConfigStore::new(config_dir.clone()).save(&tools_cfg))
        .unwrap();

    let mut path_dirs = Vec::new();
    for exe in [&cmake_exe, &ninja_exe, &gcc_exe] {
        if let Some(p) = exe.parent() {
            path_dirs.push(p.to_path_buf());
        }
    }
    let joined_path = std::env::join_paths(path_dirs).unwrap();

    let (wb, vcx) = cx.add_window_view(|window, cx| {
        gpui_kit::init(cx);
        gpui_kit::base::set_reduce_motion_preference(
            gpui_kit::base::ReduceMotionPreference::Reduce,
            cx,
        );
        PinaraWorkbench::new_with_config(
            runtime.clone(),
            Some(project.clone()),
            None,
            WorkbenchConfig {
                config_dir: Some(config_dir),
                artifact_cache_dir: Some(root.join("artifacts")),
                watch_config: WatchConfig {
                    debounce: Duration::from_millis(50),
                    cubemx_debounce: Duration::from_millis(150),
                    self_write_ttl: Duration::from_millis(800),
                    event_channel_capacity: 64,
                    max_affected_dirs_per_batch: 16,
                },
                tool_discovery_override: Some(ToolDiscoveryOptions {
                    working_dir: project.clone(),
                    search_path_env: Some(joined_path),
                    extra_search_dirs: Vec::new(),
                    include_system_common_dirs: false,
                    include_cmd_shims: true,
                    timeout: Duration::from_secs(5),
                    probe_epoch: 1,
                }),
                ..WorkbenchConfig::default()
            },
            window,
            cx,
        )
    });

    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| {
            w.cmake_preset_catalog().is_some()
                && !w.is_tools_probing()
                && w.detected_ioc_files() == [PathBuf::from("Demo.ioc")]
        })
    });

    // 1) Missing STM32CubeMX.exe: clicking `btn-toolbar-cubemx` opens Settings -> Toolchain directly!
    assert!(wb.read_with(vcx, |w, _| !w.cubemx_probe_result().is_ready()));
    click(vcx, "btn-toolbar-cubemx");
    assert!(wb.read_with(vcx, |w, _| {
        w.settings_ui.open && w.settings_ui.active_page == SettingsPage::Toolchain
    }));

    // 2) Configure a test STM32CubeMX.cmd shim and click `btn-toolbar-cubemx` -> launches with exact Demo.ioc
    let launched_record = root.join("cubemx_opened_ioc.txt");
    let cubemx_shim = root.join("STM32CubeMX.cmd");
    std::fs::write(
        &cubemx_shim,
        format!(
            "@echo off\r\necho %~1> \"{}\"\r\n",
            launched_record.display()
        ),
    )
    .unwrap();

    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.close_settings_modal(window, cx);
            w.set_cubemx_configured_path(Some(cubemx_shim.clone()), window, cx);
        });
    });
    pump_until(vcx, 600, |cx| {
        wb.read_with(cx, |w, _| w.cubemx_probe_result().is_ready())
    });

    click(vcx, "btn-toolbar-cubemx");
    pump_until(vcx, 600, |_| {
        std::fs::read_to_string(&launched_record)
            .ok()
            .is_some_and(|s| !s.trim().is_empty())
    });
    assert_eq!(
        std::fs::read_to_string(&launched_record).unwrap().trim(),
        ioc_path.to_string_lossy()
    );

    // 3) Trust & configure initial CMake workspace, open 1 clean tab (`gpio.c`) and 1 dirty tab (`usart_user.c`)
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| w.trust_and_configure_cmake(window, cx));
    });
    pump_until(vcx, 1500, |cx| {
        wb.read_with(cx, |w, _| {
            !w.cmake_project.configuring && w.cmake_project.file_api.is_some()
        })
    });

    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.open_path(clean_tab_file.clone(), window, cx);
            w.open_path(dirty_tab_file.clone(), window, cx);
        });
    });
    pump_until(vcx, 800, |cx| {
        wb.read_with(cx, |w, _| {
            w.tab_strip.find_by_path(&clean_tab_file).is_some()
                && w.tab_strip.find_by_path(&dirty_tab_file).is_some()
        })
    });

    // Make `dirty_tab_file` dirty with unsaved user edits and keep it active
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            let dirty_id = w.tab_strip.find_by_path(&dirty_tab_file).unwrap();
            w.activate_tab(dirty_id, window, cx);
            w.tabs
                .get_mut(&dirty_id)
                .unwrap()
                .editor
                .apply_formatted_text(
                    "void User_UART_Hook(void) { /* UNSAVED USER EDIT */ }\n".into(),
                    window,
                    cx,
                );
        });
    });

    // Simulate STM32CubeMX code regeneration burst: updates .ioc, overwrites BOTH gpio.c & usart_user.c,
    // adds new `Core/Src/tim.c`, and adds `-DHAL_TIM_MODULE_ENABLED` to `cmake/stm32cubemx/CMakeLists.txt`!
    let new_tim_c = core_src.join("tim.c");
    std::fs::write(
        &ioc_path,
        "Mcu.Family=STM32F1\nMcu.UserName=STM32F103C8Tx\nTIM2.Period=999\n",
    )
    .unwrap();
    std::fs::write(
        &clean_tab_file,
        "void MX_GPIO_Init(void) { /* REGENERATED BY CUBEMX V2 */ }\n",
    )
    .unwrap();
    std::fs::write(
        &dirty_tab_file,
        "void User_UART_Hook(void) { /* CUBEMX OVERWROTE DISK */ }\n",
    )
    .unwrap();
    std::fs::write(&new_tim_c, "void MX_TIM2_Init(void) {}\n").unwrap();
    std::fs::write(
        &mx_cmake_file,
        "target_compile_definitions(pinara_f103_minimal.elf PRIVATE HAL_TIM_MODULE_ENABLED)\n\
         target_sources(pinara_f103_minimal.elf PRIVATE\n\
             ${CMAKE_SOURCE_DIR}/Core/Src/gpio.c\n\
             ${CMAKE_SOURCE_DIR}/Core/Src/usart_user.c\n\
             ${CMAKE_SOURCE_DIR}/Core/Src/tim.c\n\
         )\n",
    )
    .unwrap();

    pump_until(vcx, 1800, |cx| {
        wb.read_with(cx, |w, app| {
            let clean_reloaded = w
                .tab_strip
                .find_by_path(&clean_tab_file)
                .and_then(|id| w.tabs.get(&id))
                .is_some_and(|t| {
                    !t.meta.is_dirty()
                        && t.editor
                            .snapshot_text(app)
                            .contains("REGENERATED BY CUBEMX V2")
                });
            clean_reloaded
                && w.cubemx_regeneration_sync_count() >= 1
                && !w.cubemx_state.sync_in_flight
        })
    });

    // Verify dirty tab kept user's unsaved edits AND its ExternalModified banner survived clean-tab reload!
    wb.read_with(vcx, |w, app| {
        let dirty_id = w.tab_strip.find_by_path(&dirty_tab_file).unwrap();
        let dirty_tab = w.tabs.get(&dirty_id).unwrap();
        assert!(dirty_tab.meta.is_dirty());
        assert!(
            dirty_tab
                .editor
                .snapshot_text(app)
                .contains("UNSAVED USER EDIT")
        );
        assert!(
            matches!(
                &w.document_banner,
                Some(DocumentBanner::ExternalModified { doc_id, .. }) if *doc_id == dirty_id
            ),
            "dirty tab ExternalModified conflict banner must remain visible, got: {:?}",
            w.document_banner
        );
    });

    // Verify regenerated `compile_commands.json` now contains both `tim.c` and `HAL_TIM_MODULE_ENABLED`!
    let compile_db_path = project.join("build/Debug/compile_commands.json");
    let compile_db =
        std::fs::read_to_string(&compile_db_path).expect("regenerated compile_commands.json");
    assert!(
        compile_db.contains("tim.c") && compile_db.contains("HAL_TIM_MODULE_ENABLED"),
        "compile_commands.json must automatically reflect new CubeMX peripheral source & macro: {compile_db}"
    );

    // 4) Non-CMake provider refresh hook (`KeilUvprojx`): verify derived compile DB generator runs on CubeMX burst
    let derived_calls = Arc::new(AtomicUsize::new(0));
    let calls_for_hook = derived_calls.clone();
    vcx.update(|_, cx| {
        wb.update(cx, |w, _| {
            w.cmake_project.project_config.build.provider = "keil-uvprojx".into();
            w.cmake_project.project_config.build.configure_preset =
                Some("MDK-ARM/Demo.uvprojx".into());
            w.cmake_project.project_config.build.target = Some("Demo_Target".into());
            w.set_derived_compile_db_generator(Arc::new(move |ws_root, target_key, _cancel| {
                let counter = calls_for_hook.clone();
                Box::pin(async move {
                    assert_eq!(target_key.provider, WorkflowProviderKind::KeilUvprojx);
                    assert_eq!(target_key.target_name.as_deref(), Some("Demo_Target"));
                    counter.fetch_add(1, Ordering::SeqCst);
                    Ok(Some(ws_root.join(".pinara/derived/Demo_Target")))
                })
            }));
        });
    });

    std::fs::write(
        &ioc_path,
        "Mcu.Family=STM32F1\nMcu.UserName=STM32F103C8Tx\nSPI1.Mode=Full_Duplex_Master\n",
    )
    .unwrap();
    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| w.cubemx_derived_provider_refresh_count() == 1)
    });
    assert_eq!(derived_calls.load(Ordering::SeqCst), 1);

    let _ = std::fs::remove_dir_all(&root);
}

/// Offline workbench regression test for `W2-01` §5.4.2 + pluggable provider driver integration:
/// - Active serial monitor on an unrelated USB-UART device is NEVER disconnected during flash;
/// - Active serial monitor on a matching device identity is suspended before flash, seals partial
///   lines, inserts `--- 烧录会话暂挂 (...) ---`, and reconnects by PnP `device_id` (even across COM
///   port reassignment) inserting `--- 烧录会话已重连 (...) ---`;
/// - Registered non-CMake `WorkflowBuildProviderDriver` (`KeilUvprojx`) integrates into the top-bar
///   pipeline and fuses immediately on build failure without flashing older snapshots.
#[gpui_kit::test]
fn w201_serial_identity_suspend_resume_markers_and_pluggable_provider_driver_fuse(
    cx: &mut TestAppContext,
) {
    struct MockKeilDriver {
        should_fail: Arc<std::sync::atomic::AtomicBool>,
        pinned_elf: PathBuf,
    }

    impl WorkflowBuildProviderDriver for MockKeilDriver {
        fn provider_kind(&self) -> WorkflowProviderKind {
            WorkflowProviderKind::KeilUvprojx
        }

        fn resolve_target_key(
            &self,
            _workspace_root: &Path,
            project_config: &ProjectConfig,
        ) -> WorkflowTargetKey {
            WorkflowTargetKey::keil_uvprojx(
                "MDK-ARM/App.uvprojx",
                project_config
                    .build
                    .target
                    .clone()
                    .unwrap_or_else(|| "App".into()),
            )
        }

        fn preflight(
            &self,
            _workspace_root: &Path,
            _project_config: &ProjectConfig,
            _target_key: &WorkflowTargetKey,
        ) -> Result<(), String> {
            Ok(())
        }

        fn run_build(
            &self,
            task_id: TaskId,
            workspace_id: WorkspaceId,
            workspace_epoch: WorkspaceEpoch,
            workspace_root: PathBuf,
            target_key: WorkflowTargetKey,
            parallel_jobs: usize,
            _artifact_store: ArtifactStore,
            _cancel: CancelToken,
        ) -> Pin<Box<dyn Future<Output = BuildRunOutcome> + Send>> {
            let fail = self.should_fail.load(Ordering::SeqCst);
            let elf_path = self.pinned_elf.clone();
            Box::pin(async move {
                let target_name = target_key.target_name.unwrap_or_else(|| "App".into());
                let status = if fail {
                    BuildStatus::Failed {
                        kind: BuildFailureKind::CompileFailed,
                        headline: "\"App/main.c\", line 14: Error: #20: identifier undefined"
                            .into(),
                    }
                } else {
                    BuildStatus::Succeeded
                };
                let target_identity =
                    BuildTargetIdentity::for_keil("MDK-ARM/App.uvprojx", &target_name);
                let artifact = (!fail).then(|| BuildArtifact {
                    schema_version: BUILD_ARTIFACT_SCHEMA_VERSION,
                    artifact_id: format!("keil-art-{}", task_id.0),
                    workspace_root: workspace_root.clone(),
                    target_identity: Some(target_identity.clone()),
                    target_id: Some(target_name.clone()),
                    target_name: Some(target_name.clone()),
                    configure_preset: target_name.clone(),
                    toolchain_fingerprint: "ArmClang 6.22".into(),
                    build_directory: workspace_root.join("MDK-ARM/Objects"),
                    original_elf_path: elf_path.clone(),
                    snapshot_elf_path: elf_path,
                    elf_sha256: "0011223344556677".into(),
                    elf_byte_len: 128,
                    build_started_at_ms: 10,
                    build_finished_at_ms: 20,
                    source_state: SourceStateSummary::default(),
                    configuration_digest: "keil".into(),
                    debug_info: ElfDebugInfo {
                        sections_parsed: true,
                        has_debug_info: true,
                        has_debug_line: true,
                        split_debug_reference: false,
                        ..Default::default()
                    },
                    diagnostics: DiagnosticsSummary::default(),
                    build_configuration: None,
                    memory_usage: None,
                    program_image: None,
                    load_segments: Vec::new(),
                });
                BuildRunOutcome {
                    summary: BuildRunSummary {
                        task_id,
                        workspace_id,
                        workspace_epoch,
                        action: BuildActionKind::Build,
                        target_identity: Some(target_identity),
                        preset_name: target_name.clone(),
                        target_name: Some(target_name),
                        build_dir: workspace_root.join("MDK-ARM/Objects"),
                        parallel_jobs,
                        configured_this_run: false,
                        status,
                        started_at_ms: 10,
                        finished_at_ms: 20,
                        duration_ms: 10,
                        command_line_display: "UV4.exe -b MDK-ARM/App.uvprojx".into(),
                        exit_code: Some(if fail { 2 } else { 0 }),
                        verified_elf: None,
                        artifact,
                        source_modified_during_build: false,
                        stdout_truncated: false,
                        stderr_truncated: false,
                        job_cleanup_error: None,
                    },
                    file_api: None,
                    toolchain_verification: None,
                    configure_result: None,
                    build_result: None,
                    diagnostics: DiagnosticCollection::default(),
                    linker_overflows: Vec::new(),
                    dropped_log_chunks: 0,
                }
            })
        }
    }

    cx.background_executor.allow_parking();
    let root = unique_test_dir("w201-serial-provider");
    let ws = root.join("keil_ws");
    std::fs::create_dir_all(&ws).unwrap();
    let dummy_axf = root.join("dummy.axf");
    std::fs::write(&dummy_axf, b"\x7fELF").unwrap();

    let (wb, vcx) = cx.add_window_view(|window, cx| {
        gpui_kit::init(cx);
        PinaraWorkbench::new_with_config(
            EngineRuntime::new().unwrap(),
            Some(ws.clone()),
            None,
            WorkbenchConfig {
                config_dir: Some(root.join("config")),
                artifact_cache_dir: Some(root.join("artifacts")),
                auto_probe_tools_on_startup: false,
                ..WorkbenchConfig::default()
            },
            window,
            cx,
        )
    });

    pump_until(vcx, 600, |cx| {
        wb.read_with(cx, |w, _| w.workspace_root_ready_epoch.is_some())
    });

    // 1) Serial identity suspension & resumption with timeline markers
    let dap_port_com7 = SerialPortInfo {
        port_name: "COM7".into(),
        device_id: r"USB\VID_0D28&PID_0204&MI_01\07000001066EFF55".into(),
        friendly_name: Some("CMSIS-DAP CDC Serial Port (COM7)".into()),
    };
    let unrelated_uart = SerialPortInfo {
        port_name: "COM3".into(),
        device_id: r"USB\VID_10C4&PID_EA60\OTHER_BOARD".into(),
        friendly_name: Some("CP2102 USB to UART (COM3)".into()),
    };

    vcx.update(|_, cx| {
        wb.update(cx, |w, cx| {
            let (session_cancel, done_tx) = w.test_seed_connected_serial(dap_port_com7.clone());
            w.serial_panel
                .log
                .push(SerialDirection::Rx, SerialTimestamp::now(), b"boot partial");

            // Unrelated device target MUST NOT suspend COM7
            let unrelated_target = SerialDeviceConflictTarget::DirectPort(unrelated_uart);
            assert!(
                w.suspend_serial_if_conflicting(&unrelated_target, TaskId(50), cx)
                    .is_none()
            );
            assert_eq!(w.serial_panel.state, SerialState::Connected);
            assert!(!session_cancel.is_cancelled());

            // Matching DAPLink composite probe MUST suspend COM7 and insert suspended marker
            let matching_probe = SerialDeviceConflictTarget::CompositeProbe {
                probe: ProbeSelector {
                    probe_kind: ProbeKind::CmsisDap,
                    raw_serial: Some("07000001066EFF55".into()),
                },
                single_probe_of_kind: false,
            };
            let (lease, waiting) = w
                .suspend_serial_if_conflicting(&matching_probe, TaskId(51), cx)
                .expect("must suspend matching DAPLink VCP");
            assert!(session_cancel.is_cancelled());
            assert_eq!(waiting.len(), 1);
            assert_eq!(w.serial_panel.state, SerialState::Disconnected);
            done_tx.send_replace(true);

            // Resume by device_id across COM port reassignment (COM7 -> COM12)
            w.resume_suspended_serial(&lease, cx);
            assert_eq!(w.serial_panel.state, SerialState::Reconnecting);

            let reassigned_com12 = SerialPortInfo {
                port_name: "COM12".into(),
                device_id: r"usb\vid_0d28&pid_0204&mi_01\07000001066eff55".into(),
                friendly_name: Some("CMSIS-DAP CDC Serial Port (COM12)".into()),
            };
            w.test_complete_resumed_open(reassigned_com12);
            assert_eq!(w.serial_panel.state, SerialState::Connected);

            let rendered_lines: Vec<(SerialDirection, String)> = w
                .serial_panel
                .log
                .lines()
                .iter()
                .map(|l| (l.direction, l.display(SerialFormat::Text).into_owned()))
                .collect();
            assert_eq!(rendered_lines.len(), 3, "{rendered_lines:?}");
            assert_eq!(rendered_lines[0].0, SerialDirection::Rx);
            assert_eq!(rendered_lines[0].1, "boot partial");
            assert_eq!(rendered_lines[1].0, SerialDirection::Marker);
            assert!(rendered_lines[1].1.contains("COM7"));
            assert_eq!(rendered_lines[2].0, SerialDirection::Marker);
            assert!(rendered_lines[2].1.contains("COM12"));
        });
    });

    // 2) Pluggable external build provider (`KeilUvprojx`) succeeds on Build, then fuses on FlashAndRun failure!
    let should_fail = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let fail_flag = should_fail.clone();
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.apply_workspace_trust_choice(WorkspaceTrustState::Trusted, false, window, cx);
            w.cmake_project.project_config.build.provider = "keil-uvprojx".into();
            w.cmake_project.project_config.build.target = Some("F407_Flash".into());
            w.register_workflow_build_driver(Arc::new(MockKeilDriver {
                should_fail: fail_flag,
                pinned_elf: dummy_axf.clone(),
            }));
        });
    });

    click(vcx, "btn-toolbar-build");
    pump_until(vcx, 600, |cx| {
        wb.read_with(cx, |w, _| !w.is_workflow_running() && !w.is_building())
    });
    let keil_build_ok = wb.read_with(vcx, |w, _| w.last_workflow_outcome().cloned().unwrap());
    assert!(keil_build_ok.succeeded);
    assert_eq!(
        keil_build_ok.verified_artifact_id.as_deref(),
        Some("keil-art-1")
    );

    // Flip `should_fail = true` while `keil-art-1` remains in `last_successful_build`, then click `btn-toolbar-flash-run`
    should_fail.store(true, Ordering::SeqCst);
    click(vcx, "btn-toolbar-flash-run");
    pump_until(vcx, 600, |cx| {
        wb.read_with(cx, |w, _| !w.is_workflow_running() && !w.is_building())
    });
    let keil_flash_fused = wb.read_with(vcx, |w, _| w.last_workflow_outcome().cloned().unwrap());
    assert!(!keil_flash_fused.succeeded);
    assert!(matches!(
        keil_flash_fused.abort_reason,
        Some(WorkflowAbortReason::ConfigureOrBuildFailed {
            failure_kind: Some(BuildFailureKind::CompileFailed),
            ..
        })
    ));

    let _ = std::fs::remove_dir_all(&root);
}

fn synth_arm32_dwarf_elf() -> Vec<u8> {
    let sections: &[(&str, &[u8])] = &[
        (".text", &[0x00, 0xBF, 0x70, 0x47]),
        // DWARF v4 compile unit with DW_AT_stmt_list and one main.c line at 0x08000000.
        (".debug_abbrev", &[1, 0x11, 0, 0x10, 0x17, 0, 0, 0]),
        (
            ".debug_info",
            &[12, 0, 0, 0, 4, 0, 0, 0, 0, 0, 4, 1, 0, 0, 0, 0],
        ),
        (
            ".debug_line",
            &[
                49, 0, 0, 0, 4, 0, 30, 0, 0, 0, 1, 1, 1, 0xfb, 14, 13, 0, 1, 1, 1, 1, 0, 0, 0, 1,
                0, 0, 1, 0, b'm', b'a', b'i', b'n', b'.', b'c', 0, 0, 0, 0, 0, 0, 5, 2, 0, 0, 0, 8,
                1, 2, 4, 0, 1, 1,
            ],
        ),
    ];
    let mut shstr = vec![0u8];
    let mut name_offs = Vec::new();
    for (name, _) in sections {
        name_offs.push(shstr.len() as u32);
        shstr.extend_from_slice(name.as_bytes());
        shstr.push(0);
    }
    let shstr_name = shstr.len() as u32;
    shstr.extend_from_slice(b".shstrtab\0");

    let mut body = vec![0u8; 0x34];
    let mut placed = Vec::new();
    for (_, data) in sections {
        placed.push((body.len() as u32, data.len() as u32));
        body.extend_from_slice(data);
    }
    let shstr_off = body.len() as u32;
    body.extend_from_slice(&shstr);
    let shoff = body.len() as u32;
    let shnum = sections.len() as u16 + 2;

    let mut push_sh = |name: u32, ty: u32, off: u32, size: u32| {
        let mut e = [0u8; 0x28];
        e[0..4].copy_from_slice(&name.to_le_bytes());
        e[4..8].copy_from_slice(&ty.to_le_bytes());
        e[0x10..0x14].copy_from_slice(&off.to_le_bytes());
        e[0x14..0x18].copy_from_slice(&size.to_le_bytes());
        body.extend_from_slice(&e);
    };
    push_sh(0, 0, 0, 0);
    for (i, (off, size)) in placed.iter().enumerate() {
        push_sh(name_offs[i], 1, *off, *size);
    }
    push_sh(shstr_name, 3, shstr_off, shstr.len() as u32);

    body[0..4].copy_from_slice(b"\x7fELF");
    body[4] = 1; // ELFCLASS32
    body[5] = 1; // ELFDATA2LSB
    body[6] = 1; // EV_CURRENT
    body[16..18].copy_from_slice(&2u16.to_le_bytes()); // ET_EXEC
    body[18..20].copy_from_slice(&40u16.to_le_bytes()); // EM_ARM
    body[20..24].copy_from_slice(&1u32.to_le_bytes()); // EV_CURRENT
    body[32..36].copy_from_slice(&shoff.to_le_bytes());
    body[40..42].copy_from_slice(&52u16.to_le_bytes()); // e_ehsize
    body[46..48].copy_from_slice(&40u16.to_le_bytes()); // e_shentsize
    body[48..50].copy_from_slice(&shnum.to_le_bytes());
    body[50..52].copy_from_slice(&(shnum - 1).to_le_bytes());
    body
}

fn write_coexisting_keil_and_makefile_workspace(project: &Path) {
    std::fs::create_dir_all(project.join("MDK-ARM/Objects")).unwrap();
    std::fs::create_dir_all(project.join("Core/Src")).unwrap();
    std::fs::create_dir_all(project.join("Core/Inc")).unwrap();
    std::fs::write(
        project.join("Demo.ioc"),
        "Mcu.Family=STM32F1\nMcu.UserName=STM32F103C8Tx\n",
    )
    .unwrap();
    std::fs::write(
        project.join("Core/Src/main.c"),
        "int main(void) { return 0; }\n",
    )
    .unwrap();
    std::fs::write(
        project.join("Makefile"),
        "TARGET = make_demo\nBUILD_DIR = build_make\nC_SOURCES = Core/Src/main.c\nC_INCLUDES = -ICore/Inc\nC_DEFS = -DUSE_HAL_DRIVER -DSTM32F103xB\nall: $(BUILD_DIR)/$(TARGET).elf\n$(BUILD_DIR)/$(TARGET).elf:\n\t@echo make ok\nclean:\n\t@echo clean\n",
    )
    .unwrap();
    std::fs::write(
        project.join("MDK-ARM/Demo.uvprojx"),
        r#"<?xml version="1.0" encoding="UTF-8" standalone="no" ?>
<Project>
  <SchemaVersion>2.1</SchemaVersion>
  <Targets>
    <Target>
      <TargetName>App_AC5</TargetName>
      <ToolsetName>ARM-ADS</ToolsetName>
      <uAC6>0</uAC6>
      <TargetOption>
        <TargetCommonOption>
          <Device>STM32F103C8</Device>
          <Cpu>IRAM(0x20000000,0x5000) IROM(0x08000000,0x10000) CPUTYPE("Cortex-M3") ELITTLE</Cpu>
          <OutputDirectory>.\Objects\</OutputDirectory>
          <OutputName>DemoApp</OutputName>
          <CreateExecutable>1</CreateExecutable>
          <CreateLib>0</CreateLib>
        </TargetCommonOption>
        <TargetArmAds>
          <Cads>
            <VariousControls>
              <Define>USE_HAL_DRIVER,STM32F103xB</Define>
              <IncludePath>..\Core\Inc</IncludePath>
            </VariousControls>
          </Cads>
        </TargetArmAds>
      </TargetOption>
      <Groups>
        <Group>
          <GroupName>Application</GroupName>
          <Files>
            <File>
              <FileName>main.c</FileName>
              <FileType>1</FileType>
              <FilePath>..\Core\Src\main.c</FilePath>
            </File>
          </Files>
        </Group>
      </Groups>
    </Target>
    <Target>
      <TargetName>App2_AC6</TargetName>
      <ToolsetName>ARM-ADS</ToolsetName>
      <uAC6>1</uAC6>
      <TargetOption>
        <TargetCommonOption>
          <Device>STM32F103C8</Device>
          <Cpu>IRAM(0x20000000,0x5000) IROM(0x08000000,0x10000) CPUTYPE("Cortex-M3") ELITTLE</Cpu>
          <OutputDirectory>.\Objects\</OutputDirectory>
          <OutputName>DemoApp2</OutputName>
          <CreateExecutable>1</CreateExecutable>
          <CreateLib>0</CreateLib>
        </TargetCommonOption>
      </TargetOption>
      <Groups>
        <Group>
          <GroupName>Application</GroupName>
          <Files>
            <File>
              <FileName>main.c</FileName>
              <FileType>1</FileType>
              <FilePath>..\Core\Src\main.c</FilePath>
            </File>
          </Files>
        </Group>
      </Groups>
    </Target>
    <Target>
      <TargetName>CoreLib_AC6</TargetName>
      <ToolsetName>ARM-ADS</ToolsetName>
      <uAC6>1</uAC6>
      <TargetOption>
        <TargetCommonOption>
          <Device>STM32F103C8</Device>
          <Cpu>IRAM(0x20000000,0x5000) IROM(0x08000000,0x10000) CPUTYPE("Cortex-M3") ELITTLE</Cpu>
          <OutputDirectory>.\Objects\</OutputDirectory>
          <OutputName>CoreLib</OutputName>
          <CreateExecutable>0</CreateExecutable>
          <CreateLib>1</CreateLib>
        </TargetCommonOption>
      </TargetOption>
      <Groups>
        <Group>
          <GroupName>Library</GroupName>
          <Files>
            <File>
              <FileName>main.c</FileName>
              <FileType>1</FileType>
              <FilePath>..\Core\Src\main.c</FilePath>
            </File>
          </Files>
        </Group>
      </Groups>
    </Target>
  </Targets>
</Project>"#,
    )
    .unwrap();
}

/// Cross-module integration & counterexample verification (`W2-01` × `B2-01..04`):
/// - Coexisting `Makefile` + `MDK-ARM/Demo.uvprojx` requires explicit entry selection before top-bar workflow;
/// - Real `KeilUvprojx` (`UV4 -b` exit `1` warning-only) and real `Makefile` (`GNU Make`) top-bar `FlashAndRun`
///   save dirty tabs, build fresh artifacts, verify snapshot identity by unique `WorkflowRunId` + `TaskId` +
///   `BuildTargetIdentity`, and invoke OpenOCD with the pinned snapshot path;
/// - Compile failure counterexample (UV4 exit `>= 2` and Make exit `2` with residual `.axf`/`.elf` on disk)
///   NEVER invokes OpenOCD or GDB;
/// - Target switch counterexamples (mid-run `select_keil_target` and post-build target switch) fuse with
///   `TargetChangedMidRun` and invalidate manual flash/debug admission without touching hardware;
/// - Static library counterexample (`CoreLib_AC6`, `<CreateLib>1`): allows `Build`, but fuses both top-bar
///   `DebugMain` & `FlashAndRun` AND blocks secondary manual `debug_request` / `flash_inputs` with 0 hardware calls.
#[cfg(windows)]
#[gpui_kit::test]
fn w201_b2_keil_and_makefile_top_bar_pipeline_fuses_on_compile_error_target_switch_and_static_library_debug(
    cx: &mut TestAppContext,
) {
    cx.background_executor.allow_parking();
    let root = unique_test_dir("w201-b2-cross-providers");
    let project = root.join("project");
    write_coexisting_keil_and_makefile_workspace(&project);

    let shim_dir = root.join("shims");
    let invocations_log = root.join("device_invocations.log");
    let (openocd_shim, gdb_shim) = write_device_spy_shims(&shim_dir, &invocations_log);

    // Compile controllable native test shims for `UV4.exe` and `make.exe`
    let elf_template = root.join("arm32_dwarf.elf");
    std::fs::write(&elf_template, synth_arm32_dwarf_elf()).unwrap();
    let mode_file = root.join("build_mode.txt");
    std::fs::write(&mode_file, "ok").unwrap();

    let builder_src = shim_dir.join("builder_shim.rs");
    let elf_escaped = elf_template.to_string_lossy().replace('\\', "\\\\");
    let mode_escaped = mode_file.to_string_lossy().replace('\\', "\\\\");
    std::fs::write(
        &builder_src,
        format!(
            r#"use std::path::PathBuf;
fn main() {{
    let args: Vec<String> = std::env::args().collect();
    let exe = std::path::Path::new(&args[0])
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let mode = std::fs::read_to_string("{mode_escaped}").unwrap_or_default();
    let mode = mode.trim();
    if mode == "slow" {{
        std::thread::sleep(std::time::Duration::from_millis(450));
    }}
    if exe.contains("uv4") {{
        let mut log_path: Option<PathBuf> = None;
        let mut target_name = String::from("App_AC5");
        let mut i = 1;
        while i < args.len() {{
            if args[i].eq_ignore_ascii_case("-o") && i + 1 < args.len() {{
                log_path = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            }} else if args[i].eq_ignore_ascii_case("-t") && i + 1 < args.len() {{
                target_name = args[i + 1].clone();
                i += 2;
            }} else {{
                i += 1;
            }}
        }}
        if mode == "fail" {{
            if let Some(lp) = log_path {{
                let _ = std::fs::write(
                    lp,
                    "\"..\\Core\\Src\\main.c\", line 1: Error:  #20: identifier \"bad_sym\" is undefined\r\nTarget not created.\r\n",
                );
            }}
            std::process::exit(2);
        }}
        if let Some(lp) = log_path {{
            let _ = std::fs::write(
                lp,
                format!("Build target '{{target_name}}'\r\n\"..\\Core\\Src\\main.c\", line 1: Warning:  #177-D: variable unused\r\n"),
            );
        }}
        let _ = std::fs::create_dir_all("Objects");
        if target_name == "CoreLib_AC6" {{
            let _ = std::fs::write("Objects\\CoreLib.lib", b"!<arch>\n");
            std::process::exit(0);
        }}
        let out_name = if target_name == "App2_AC6" {{
            "Objects\\DemoApp2.axf"
        }} else {{
            "Objects\\DemoApp.axf"
        }};
        std::fs::copy("{elf_escaped}", out_name).unwrap();
        std::process::exit(1);
    }} else {{
        if args.iter().any(|a| a == "--version") {{
            println!("GNU Make 4.4.1");
            return;
        }}
        if mode == "fail" {{
            eprintln!("Core/Src/main.c:1:12: error: expected ';' before 'return'");
            std::process::exit(2);
        }}
        let _ = std::fs::create_dir_all("build_make");
        std::fs::copy("{elf_escaped}", "build_make/make_demo.elf").unwrap();
        println!("linked build_make/make_demo.elf");
    }}
}}
"#
        ),
    )
    .unwrap();
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let uv4_exe = shim_dir.join("UV4.exe");
    assert!(
        std::process::Command::new(&rustc)
            .arg(&builder_src)
            .arg("-O")
            .arg("-o")
            .arg(&uv4_exe)
            .status()
            .unwrap()
            .success()
    );
    let make_exe = shim_dir.join("make.exe");
    std::fs::copy(&uv4_exe, &make_exe).unwrap();

    let runtime = EngineRuntime::new().unwrap();
    let config_dir = root.join("config");
    let mut tools_cfg = UserToolsConfig::default();
    tools_cfg.set_tool_path(ToolKind::OpenOcd, Some(openocd_shim));
    tools_cfg.set_tool_path(ToolKind::ArmGdb, Some(gdb_shim));
    runtime
        .handle()
        .block_on(ToolsConfigStore::new(config_dir.clone()).save(&tools_cfg))
        .unwrap();

    let flash_records = FlashRecordStore::new(root.join("flash_records"));
    let (wb, vcx) = cx.add_window_view(|window, cx| {
        gpui_kit::init(cx);
        gpui_kit::base::set_reduce_motion_preference(
            gpui_kit::base::ReduceMotionPreference::Reduce,
            cx,
        );
        let mut wb = PinaraWorkbench::new_with_config(
            runtime.clone(),
            Some(project.clone()),
            None,
            WorkbenchConfig {
                config_dir: Some(config_dir),
                artifact_cache_dir: Some(root.join("artifacts")),
                tool_discovery_override: Some(ToolDiscoveryOptions {
                    working_dir: project.clone(),
                    search_path_env: Some(shim_dir.as_os_str().to_os_string()),
                    extra_search_dirs: vec![shim_dir.clone()],
                    include_system_common_dirs: false,
                    include_cmd_shims: true,
                    timeout: Duration::from_secs(5),
                    probe_epoch: 1,
                }),
                ..WorkbenchConfig::default()
            },
            window,
            cx,
        );
        wb.flash_store = flash_records;
        wb
    });

    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| {
            !w.cmake_project.inspecting
                && w.cmake_project.discovered_entries.len() == 2
                && !w.is_tools_probing()
                && w.ready_tool_path(ToolKind::OpenOcd).is_some()
                && w.ready_tool_path(ToolKind::ArmGdb).is_some()
        })
    });

    // Arm ST-LINK probe + device profile + trust workspace while entries are STILL ambiguous!
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.set_test_probe_inventory(ProbeInventory {
                connected: Vec::new(),
                probes: vec![ProbeSelector {
                    probe_kind: ProbeKind::StLink,
                    raw_serial: Some("066EFF5550558786".into()),
                }],
                warnings: Vec::new(),
            });
            w.apply_workspace_trust_choice(WorkspaceTrustState::Trusted, false, window, cx);
            w.cmake_project
                .project_config
                .device
                .get_or_insert_with(Default::default)
                .profile = Some("stm32f103_md_stlink".into());
        });
    });

    // 1) Ambiguous coexistence (`Makefile` + `MDK-ARM/Demo.uvprojx`): top-bar FlashAndRun must block!
    assert!(wb.read_with(vcx, |w, _| w.cmake_project.ambiguous_entries));
    click(vcx, "btn-toolbar-flash-run");
    let ambig_outcome = wb.read_with(vcx, |w, _| w.last_workflow_outcome().cloned().unwrap());
    assert!(!ambig_outcome.succeeded);
    assert!(read_invocations(&invocations_log).is_empty());

    // 2) Select Keil `.uvprojx` entry (`App_AC5`), configure `UV4.exe` & `make.exe` in `.pinara/local.toml`,
    //    edit `Core/Src/main.c` dirty in tab, and run top-bar `btn-toolbar-flash-run`!
    let main_c = project.join("Core/Src/main.c");
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.select_project_entry(
                DiscoveredProjectEntry::new(BuildProviderKind::KeilUvprojx, "MDK-ARM/Demo.uvprojx"),
                false,
                window,
                cx,
            );
            w.set_local_toolchain_path(
                LocalToolchainField::Uv4Executable,
                Some(uv4_exe.clone()),
                false,
                window,
                cx,
            );
            w.set_local_toolchain_path(
                LocalToolchainField::GnuMakeExecutable,
                Some(make_exe.clone()),
                false,
                window,
                cx,
            );
            w.cmake_project
                .project_config
                .device
                .get_or_insert_with(Default::default)
                .profile = Some("stm32f103_md_stlink".into());
            w.open_path(main_c.clone(), window, cx);
        });
    });
    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| {
            !w.cmake_project.inspecting
                && w.cmake_project.keil_project.is_some()
                && w.tab_strip.find_by_path(&main_c).is_some()
        })
    });

    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.cmake_project
                .project_config
                .device
                .get_or_insert_with(Default::default)
                .profile = Some("stm32f103_md_stlink".into());
            let doc_id = w.tab_strip.find_by_path(&main_c).unwrap();
            w.tabs
                .get_mut(&doc_id)
                .unwrap()
                .editor
                .apply_formatted_text(
                    "int main(void) { /* saved by keil workflow */ return 0; }\n".into(),
                    window,
                    cx,
                );
        });
    });

    click(vcx, "btn-toolbar-flash-run");
    pump_until(vcx, 1800, |cx| {
        wb.read_with(cx, |w, _| {
            !w.is_workflow_running() && !w.is_building() && !w.flash_panel.is_running()
        })
    });

    assert!(
        std::fs::read_to_string(&main_c)
            .unwrap()
            .contains("saved by keil workflow"),
        "top-bar Keil workflow must auto-save dirty source before UV4 build"
    );
    let keil_ok = wb.read_with(vcx, |w, _| w.last_workflow_outcome().cloned().unwrap());
    assert!(
        keil_ok.succeeded,
        "Keil UV4 exit-1 warning build must succeed in FlashAndRun: {keil_ok:?}"
    );
    assert_eq!(
        keil_ok.target_key.provider,
        WorkflowProviderKind::KeilUvprojx
    );
    assert_eq!(keil_ok.target_key.target_name.as_deref(), Some("App_AC5"));
    assert_eq!(read_invocations(&invocations_log).len(), 1);
    std::fs::remove_file(&invocations_log).unwrap();

    // 3) Keil compile failure counterexample (UV4 exit 2 while `Objects/DemoApp.axf` still exists on disk):
    //    MUST fuse immediately on `Problems` and NEVER invoke OpenOCD!
    assert!(project.join("MDK-ARM/Objects/DemoApp.axf").is_file());
    std::fs::write(&mode_file, "fail").unwrap();
    click(vcx, "btn-toolbar-flash-run");
    pump_until(vcx, 1500, |cx| {
        wb.read_with(cx, |w, _| !w.is_workflow_running() && !w.is_building())
    });
    assert!(
        read_invocations(&invocations_log).is_empty(),
        "Keil compile failure MUST NEVER flash residual .axf!"
    );
    let keil_fail = wb.read_with(vcx, |w, _| w.last_workflow_outcome().cloned().unwrap());
    assert!(!keil_fail.succeeded);
    assert!(matches!(
        keil_fail.abort_reason,
        Some(WorkflowAbortReason::ConfigureOrBuildFailed { .. })
    ));
    assert_eq!(
        wb.read_with(vcx, |w, _| w.results_tab),
        Some(ResultsTab::Problems)
    );

    // 4) Mid-run target switch counterexample: start slow Keil `FlashAndRun` on `App_AC5`,
    //    then switch target to `App2_AC6` mid-build -> MUST fuse with `TargetChangedMidRun` and 0 OpenOCD calls!
    std::fs::write(&mode_file, "slow").unwrap();
    click(vcx, "btn-toolbar-flash-run");
    pump_until(vcx, 400, |cx| {
        wb.read_with(cx, |w, _| w.is_workflow_running() && w.is_building())
    });
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.select_keil_target("App2_AC6".into(), window, cx);
        });
    });
    pump_until(vcx, 1000, |cx| {
        wb.read_with(cx, |w, _| !w.is_workflow_running() && !w.is_building())
    });
    assert!(
        read_invocations(&invocations_log).is_empty(),
        "Mid-run target switch MUST NEVER invoke OpenOCD!"
    );
    let switch_abort = wb.read_with(vcx, |w, _| w.last_workflow_outcome().cloned().unwrap());
    assert!(!switch_abort.succeeded);
    assert_eq!(
        switch_abort.abort_reason,
        Some(WorkflowAbortReason::TargetChangedMidRun)
    );
    // Secondary manual flash & debug admission must ALSO reject `App_AC5`'s earlier artifact on `App2_AC6`!
    wb.read_with(vcx, |w, _| {
        assert!(w.flash_inputs().is_err());
        assert!(w.debug_request(DebugMode::AttachAndHalt).is_err());
    });

    // 5) Static library counterexample (`CoreLib_AC6`, `<CreateLib>1`):
    //    `Build` succeeds, while top-bar `DebugMain` & `FlashAndRun` AND manual `debug_request` / `flash_inputs`
    //    are strictly blocked with 0 OpenOCD / GDB calls!
    std::fs::write(&mode_file, "ok").unwrap();
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.select_keil_target("CoreLib_AC6".into(), window, cx);
        });
    });
    click(vcx, "btn-toolbar-build");
    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| !w.is_workflow_running() && !w.is_building())
    });
    assert!(wb.read_with(vcx, |w, _| w.last_workflow_outcome().unwrap().succeeded));

    click(vcx, "btn-toolbar-debug-run");
    let lib_debug_abort = wb.read_with(vcx, |w, _| w.last_workflow_outcome().cloned().unwrap());
    assert!(!lib_debug_abort.succeeded);
    assert!(matches!(
        lib_debug_abort.abort_reason,
        Some(WorkflowAbortReason::DevicePreflightFailed { .. })
    ));
    assert_eq!(
        wb.read_with(vcx, |w, _| w.results_tab),
        Some(ResultsTab::Debug)
    );

    click(vcx, "btn-toolbar-flash-run");
    let lib_flash_abort = wb.read_with(vcx, |w, _| w.last_workflow_outcome().cloned().unwrap());
    assert!(!lib_flash_abort.succeeded);
    assert!(matches!(
        lib_flash_abort.abort_reason,
        Some(WorkflowAbortReason::DevicePreflightFailed { .. })
    ));
    assert_eq!(
        wb.read_with(vcx, |w, _| w.results_tab),
        Some(ResultsTab::Flash)
    );
    wb.read_with(vcx, |w, _| {
        assert!(!w.active_target_is_executable());
        assert!(w.flash_inputs().is_err());
        assert!(
            w.debug_request(DebugMode::Launch {
                stop_at: Some("main".into()),
            })
            .is_err()
        );
        assert!(w.debug_request(DebugMode::AttachAndHalt).is_err());
    });
    assert!(
        read_invocations(&invocations_log).is_empty(),
        "Static library target MUST NEVER invoke OpenOCD or GDB!"
    );

    // 6) Switch active entry to `Makefile` -> top-bar `FlashAndRun` builds via GNU Make and flashes fresh snapshot,
    //    then fuses on Makefile compile error without re-flashing!
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.select_project_entry(
                DiscoveredProjectEntry::new(BuildProviderKind::Makefile, "Makefile"),
                false,
                window,
                cx,
            );
        });
    });
    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| {
            !w.cmake_project.inspecting && w.cmake_project.makefile_project.is_some()
        })
    });
    vcx.update(|_, cx| {
        wb.update(cx, |w, _| {
            w.cmake_project
                .project_config
                .device
                .get_or_insert_with(Default::default)
                .profile = Some("stm32f103_md_stlink".into());
        });
    });

    click(vcx, "btn-toolbar-flash-run");
    pump_until(vcx, 1800, |cx| {
        wb.read_with(cx, |w, _| {
            !w.is_workflow_running() && !w.is_building() && !w.flash_panel.is_running()
        })
    });
    let make_ok = wb.read_with(vcx, |w, _| w.last_workflow_outcome().cloned().unwrap());
    assert!(
        make_ok.succeeded,
        "Makefile top-bar FlashAndRun must succeed: {make_ok:?}"
    );
    assert_eq!(make_ok.target_key.provider, WorkflowProviderKind::Makefile);
    assert_eq!(read_invocations(&invocations_log).len(), 1);
    std::fs::remove_file(&invocations_log).unwrap();

    std::fs::write(&mode_file, "fail").unwrap();
    click(vcx, "btn-toolbar-flash-run");
    pump_until(vcx, 1500, |cx| {
        wb.read_with(cx, |w, _| !w.is_workflow_running() && !w.is_building())
    });
    assert!(
        read_invocations(&invocations_log).is_empty(),
        "Makefile compile failure MUST NEVER flash residual .elf!"
    );
    let make_fail = wb.read_with(vcx, |w, _| w.last_workflow_outcome().cloned().unwrap());
    assert!(!make_fail.succeeded);
    assert!(matches!(
        make_fail.abort_reason,
        Some(WorkflowAbortReason::ConfigureOrBuildFailed { .. })
    ));

    let _ = std::fs::remove_dir_all(&root);
}

/// Cross-module verification for `B2-05` × `L2-01` (CubeMX regeneration on real Keil `.uvprojx` & `Makefile`):
/// Proves CubeMX regeneration does NOT merely bump a counter — it re-parses the updated `.uvprojx` / `Makefile`
/// from disk, regenerates `.pinara/derived/<slug>/compile_commands.json` with newly added CubeMX peripheral
/// sources & macros, and restarts/reloads `clangd`.
#[cfg(windows)]
#[gpui_kit::test]
fn b205_l201_cubemx_regeneration_recomputes_real_keil_and_makefile_derived_compile_db_and_reloads_clangd(
    cx: &mut TestAppContext,
) {
    cx.background_executor.allow_parking();
    let root = unique_test_dir("b205-l201-real-derived-regen");
    let project = root.join("project");
    write_coexisting_keil_and_makefile_workspace(&project);

    // Compile a lightweight `clangd.exe` spy that passes `--version` and logs every LSP launch
    let shim_dir = root.join("shims");
    std::fs::create_dir_all(&shim_dir).unwrap();
    let clangd_log = root.join("clangd_launches.log");
    let clangd_src = shim_dir.join("clangd_spy.rs");
    let log_escaped = clangd_log.to_string_lossy().replace('\\', "\\\\");
    std::fs::write(
        &clangd_src,
        format!(
            r#"use std::io::{{Read as _, Write as _}};
fn main() {{
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("--version") {{
        println!("clangd version 23.1.7");
        return;
    }}
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open("{log_escaped}")
        .unwrap();
    writeln!(f, "{{}}", args[1..].join(" | ")).unwrap();
    let mut buf = [0u8; 256];
    while let Ok(n) = std::io::stdin().read(&mut buf) {{
        if n == 0 {{
            break;
        }}
    }}
}}
"#
        ),
    )
    .unwrap();
    let clangd_exe = shim_dir.join("clangd.exe");
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    assert!(
        std::process::Command::new(rustc)
            .arg(&clangd_src)
            .arg("-O")
            .arg("-o")
            .arg(&clangd_exe)
            .status()
            .unwrap()
            .success()
    );

    let runtime = EngineRuntime::new().unwrap();
    let config_dir = root.join("config");
    let mut tools_cfg = UserToolsConfig::default();
    tools_cfg.set_tool_path(ToolKind::Clangd, Some(clangd_exe));
    runtime
        .handle()
        .block_on(ToolsConfigStore::new(config_dir.clone()).save(&tools_cfg))
        .unwrap();

    let (wb, vcx) = cx.add_window_view(|window, cx| {
        gpui_kit::init(cx);
        gpui_kit::base::set_reduce_motion_preference(
            gpui_kit::base::ReduceMotionPreference::Reduce,
            cx,
        );
        PinaraWorkbench::new_with_config(
            runtime.clone(),
            Some(project.clone()),
            None,
            WorkbenchConfig {
                config_dir: Some(config_dir),
                watch_config: WatchConfig {
                    debounce: Duration::from_millis(40),
                    cubemx_debounce: Duration::from_millis(120),
                    self_write_ttl: Duration::from_millis(500),
                    event_channel_capacity: 64,
                    max_affected_dirs_per_batch: 16,
                },
                tool_discovery_override: Some(ToolDiscoveryOptions {
                    working_dir: project.clone(),
                    search_path_env: Some(shim_dir.as_os_str().to_os_string()),
                    extra_search_dirs: vec![shim_dir],
                    include_system_common_dirs: false,
                    include_cmd_shims: true,
                    timeout: Duration::from_secs(5),
                    probe_epoch: 1,
                }),
                ..WorkbenchConfig::default()
            },
            window,
            cx,
        )
    });

    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| {
            !w.cmake_project.inspecting
                && !w.is_tools_probing()
                && w.ready_tool_path(ToolKind::Clangd).is_some()
        })
    });

    // 1) Select Keil `.uvprojx` entry and trust workspace -> initial derived DB has 1 file (`main.c`)
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.select_project_entry(
                DiscoveredProjectEntry::new(BuildProviderKind::KeilUvprojx, "MDK-ARM/Demo.uvprojx"),
                true,
                window,
                cx,
            );
            w.apply_workspace_trust_choice(WorkspaceTrustState::Trusted, false, window, cx);
        });
    });
    pump_until(vcx, 1500, |cx| {
        wb.read_with(cx, |w, _| {
            !w.cmake_project.inspecting
                && !w.cmake_project.generating_derived_db
                && w.cmake_project.derived_compile_db.is_some()
                && w.lsp_state.active_session_id.is_some()
        }) && !read_invocations(&clangd_log).is_empty()
    });

    let (initial_keil_db_path, initial_keil_session) = wb.read_with(vcx, |w, _| {
        let snap = w.cmake_project.derived_compile_db.as_ref().unwrap();
        assert_eq!(snap.compile_commands.entry_count, 1);
        (
            snap.compile_commands.path.clone(),
            w.lsp_state.active_session_id.unwrap(),
        )
    });
    let initial_keil_launches = read_invocations(&clangd_log).len();
    assert!(initial_keil_launches >= 1);

    // 2) Simulate CubeMX regenerating `.ioc`, adding `Core/Src/tim.c`, and updating `MDK-ARM/Demo.uvprojx`
    //    with `tim.c` + `HAL_TIM_MODULE_ENABLED`!
    std::fs::write(
        project.join("Core/Src/tim.c"),
        "void MX_TIM2_Init(void) {}\n",
    )
    .unwrap();
    let updated_uvprojx = std::fs::read_to_string(project.join("MDK-ARM/Demo.uvprojx"))
        .unwrap()
        .replace(
            "<Define>USE_HAL_DRIVER,STM32F103xB</Define>",
            "<Define>USE_HAL_DRIVER,STM32F103xB,HAL_TIM_MODULE_ENABLED</Define>",
        )
        .replace(
            "<FilePath>..\\Core\\Src\\main.c</FilePath>\n            </File>",
            "<FilePath>..\\Core\\Src\\main.c</FilePath>\n            </File>\n            <File>\n              <FileName>tim.c</FileName>\n              <FileType>1</FileType>\n              <FilePath>..\\Core\\Src\\tim.c</FilePath>\n            </File>",
        );
    std::fs::write(project.join("MDK-ARM/Demo.uvprojx"), updated_uvprojx).unwrap();
    std::fs::write(
        project.join("Demo.ioc"),
        "Mcu.Family=STM32F1\nMcu.UserName=STM32F103C8Tx\nTIM2.Period=999\n",
    )
    .unwrap();

    pump_until(vcx, 1800, |cx| {
        wb.read_with(cx, |w, _| {
            w.cubemx_derived_provider_refresh_count() >= 1 && !w.cubemx_state.sync_in_flight
        }) && read_invocations(&clangd_log).len() > initial_keil_launches
    });

    let keil_db_json = std::fs::read_to_string(&initial_keil_db_path).unwrap();
    assert!(
        keil_db_json.contains("tim.c") && keil_db_json.contains("HAL_TIM_MODULE_ENABLED"),
        "Keil derived compile_commands.json must be recomputed on CubeMX regeneration, got: {keil_db_json}"
    );
    wb.read_with(vcx, |w, _| {
        let snap = w.cmake_project.derived_compile_db.as_ref().unwrap();
        assert_eq!(snap.compile_commands.entry_count, 2);
        assert!(
            w.lsp_state.active_session_id.unwrap().0 > initial_keil_session.0,
            "clangd LSP session must reload after Keil CubeMX regeneration"
        );
    });
    assert!(read_invocations(&clangd_log).len() > initial_keil_launches);

    // 3) Switch active entry to `Makefile`, then simulate CubeMX adding `Core/Src/spi.c` + `-DHAL_SPI_MODULE_ENABLED`
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.select_project_entry(
                DiscoveredProjectEntry::new(BuildProviderKind::Makefile, "Makefile"),
                true,
                window,
                cx,
            );
        });
    });
    pump_until(vcx, 1500, |cx| {
        wb.read_with(cx, |w, _| {
            !w.cmake_project.inspecting
                && !w.cmake_project.generating_derived_db
                && w.cmake_project
                    .derived_compile_db
                    .as_ref()
                    .is_some_and(|d| d.target_identity.provider == BuildProviderKind::Makefile)
        })
    });

    let (make_db_path, initial_make_session) = wb.read_with(vcx, |w, _| {
        let snap = w.cmake_project.derived_compile_db.as_ref().unwrap();
        assert_eq!(snap.compile_commands.entry_count, 1);
        (
            snap.compile_commands.path.clone(),
            w.lsp_state.active_session_id.unwrap(),
        )
    });
    let prev_refresh_count = wb.read_with(vcx, |w, _| w.cubemx_derived_provider_refresh_count());

    std::fs::write(
        project.join("Core/Src/spi.c"),
        "void MX_SPI1_Init(void) {}\n",
    )
    .unwrap();
    std::fs::write(
        project.join("Makefile"),
        "TARGET = make_demo\nBUILD_DIR = build_make\nC_SOURCES = Core/Src/main.c Core/Src/spi.c\nC_INCLUDES = -ICore/Inc\nC_DEFS = -DUSE_HAL_DRIVER -DSTM32F103xB -DHAL_SPI_MODULE_ENABLED\nall: $(BUILD_DIR)/$(TARGET).elf\n$(BUILD_DIR)/$(TARGET).elf:\n\t@echo make ok\nclean:\n\t@echo clean\n",
    )
    .unwrap();
    std::fs::write(
        project.join("Demo.ioc"),
        "Mcu.Family=STM32F1\nMcu.UserName=STM32F103C8Tx\nSPI1.Mode=Master\n",
    )
    .unwrap();

    pump_until(vcx, 1800, |cx| {
        wb.read_with(cx, |w, _| {
            w.cubemx_derived_provider_refresh_count() > prev_refresh_count
                && !w.cubemx_state.sync_in_flight
        })
    });

    let make_db_json = std::fs::read_to_string(&make_db_path).unwrap();
    assert!(
        make_db_json.contains("spi.c") && make_db_json.contains("HAL_SPI_MODULE_ENABLED"),
        "Makefile derived compile_commands.json must be recomputed on CubeMX regeneration, got: {make_db_json}"
    );
    wb.read_with(vcx, |w, _| {
        let snap = w.cmake_project.derived_compile_db.as_ref().unwrap();
        assert_eq!(snap.compile_commands.entry_count, 2);
        assert!(
            w.lsp_state.active_session_id.unwrap().0 > initial_make_session.0,
            "clangd LSP session must reload after Makefile CubeMX regeneration"
        );
        assert_eq!(w.cmake_project.active_makefile_goal(), Some("all"));
    });

    // Regeneration removed the selected goal. Do not index or build a replacement.
    let makefile = project.join("Makefile");
    let old = std::fs::read_to_string(&makefile).unwrap();
    std::fs::write(&makefile, old.replace("all:", "replacement:")).unwrap();
    std::fs::write(project.join("Demo.ioc"), "Mcu.UserName=STM32F103C8Tx\n").unwrap();
    pump_until(vcx, 1800, |cx| {
        wb.read_with(cx, |w, _| {
            !w.cubemx_state.sync_in_flight
                && w.cmake_project
                    .makefile_project
                    .as_ref()
                    .is_some_and(|proj| proj.goals.iter().any(|goal| goal == "replacement"))
        })
    });
    wb.read_with(vcx, |w, _| {
        assert_eq!(
            w.cmake_project.selected_makefile_goal.as_deref(),
            Some("all")
        );
        assert!(w.cmake_project.active_makefile_goal().is_none());
        assert!(w.cmake_project.derived_compile_db.is_none());
        assert!(w.active_build_target_identity().is_none());
    });

    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(windows)]
fn compile_rust_test_shim(shim_dir: &Path, name: &str, source: &str) -> PathBuf {
    std::fs::create_dir_all(shim_dir).unwrap();
    let src_path = shim_dir.join(format!("{name}.rs"));
    let exe_path = shim_dir.join(format!("{name}.exe"));
    std::fs::write(&src_path, source).unwrap();
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let status = std::process::Command::new(rustc)
        .arg(&src_path)
        .arg("-O")
        .arg("-o")
        .arg(&exe_path)
        .status()
        .expect("invoke rustc for test shim");
    assert!(
        status.success(),
        "rustc test shim compilation failed for {name}"
    );
    exe_path
}

#[cfg(windows)]
fn write_fast_keil_builder_shim(shim_dir: &Path, elf_template: &Path, build_log: &Path) -> PathBuf {
    let elf_escaped = elf_template.to_string_lossy().replace('\\', "\\\\");
    let log_escaped = build_log.to_string_lossy().replace('\\', "\\\\");
    compile_rust_test_shim(
        shim_dir,
        "UV4",
        &format!(
            r#"use std::io::Write as _;
use std::path::PathBuf;
fn main() {{
    let args: Vec<String> = std::env::args().collect();
    let mut out_log: Option<PathBuf> = None;
    let mut target_name = String::from("App_AC5");
    let mut i = 1;
    while i < args.len() {{
        if args[i].eq_ignore_ascii_case("-o") && i + 1 < args.len() {{
            out_log = Some(PathBuf::from(&args[i + 1]));
            i += 2;
        }} else if args[i].eq_ignore_ascii_case("-t") && i + 1 < args.len() {{
            target_name = args[i + 1].clone();
            i += 2;
        }} else {{
            i += 1;
        }}
    }}
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open("{log_escaped}")
        .unwrap();
    writeln!(f, "uv4: {{target_name}}").unwrap();
    if let Some(lp) = out_log {{
        let _ = std::fs::write(lp, format!("Build target '{{target_name}}'\r\n0 Error(s), 0 Warning(s).\r\n"));
    }}
    let _ = std::fs::create_dir_all("Objects");
    let out_name = if target_name == "App2_AC6" {{
        "Objects\\DemoApp2.axf"
    }} else {{
        "Objects\\DemoApp.axf"
    }};
    std::fs::copy("{elf_escaped}", out_name).unwrap();
}}
"#
        ),
    )
}

/// Audit Items 1 & 7 (`W2-01`):
/// - Blocked serial release + top-bar Stop (`btn-toolbar-workflow-cancel`) cancels dispatched `FlashAndRun`
///   and `DebugMain` workers before spawning OpenOCD/GDB (0 device process calls);
/// - Blocked serial release + mid-run target switch (`select_keil_target`) cancels dispatched `FlashAndRun`
///   and `DebugMain` workers with `TargetChangedMidRun` and 0 device process calls;
/// - `await_serial_release` timeout aborts `FlashAndRun` and `DebugMain` with 0 device process calls;
/// - Single composite probe in inventory with a verifiable USB serial mismatch does NOT suspend another
///   board's same-family VCP;
/// - Reassigned COM port (`COM7 -> COM12`) inserts the resumed timeline marker ONLY after reopen succeeds
///   (never while reconnecting or when reopen fails).
#[cfg(windows)]
#[gpui_kit::test]
fn w201_audit_items_1_and_7_serial_release_stop_target_switch_timeout_and_identity(
    cx: &mut TestAppContext,
) {
    cx.background_executor.allow_parking();
    let root = unique_test_dir("w201-audit-1-7");
    let project = root.join("project");
    write_coexisting_keil_and_makefile_workspace(&project);
    std::fs::remove_file(project.join("Makefile")).unwrap();

    let shim_dir = root.join("shims");
    let device_log = root.join("device_invocations.log");
    let build_log = root.join("build_invocations.log");
    let (openocd_shim, gdb_shim) = write_device_spy_shims(&shim_dir, &device_log);
    let elf_template = root.join("arm32_dwarf.elf");
    std::fs::write(&elf_template, synth_arm32_dwarf_elf()).unwrap();
    let uv4_exe = write_fast_keil_builder_shim(&shim_dir, &elf_template, &build_log);

    let runtime = EngineRuntime::new().unwrap();
    let config_dir = root.join("config");
    let mut tools_cfg = UserToolsConfig::default();
    tools_cfg.set_tool_path(ToolKind::OpenOcd, Some(openocd_shim));
    tools_cfg.set_tool_path(ToolKind::ArmGdb, Some(gdb_shim));
    runtime
        .handle()
        .block_on(ToolsConfigStore::new(config_dir.clone()).save(&tools_cfg))
        .unwrap();

    let (wb, vcx) = cx.add_window_view(|window, cx| {
        gpui_kit::init(cx);
        gpui_kit::base::set_reduce_motion_preference(
            gpui_kit::base::ReduceMotionPreference::Reduce,
            cx,
        );
        let mut wb = PinaraWorkbench::new_with_config(
            runtime.clone(),
            Some(project.clone()),
            None,
            WorkbenchConfig {
                config_dir: Some(config_dir),
                artifact_cache_dir: Some(root.join("artifacts")),
                serial_release_timeout: Duration::from_secs(5),
                tool_discovery_override: Some(ToolDiscoveryOptions {
                    working_dir: project.clone(),
                    search_path_env: Some(shim_dir.as_os_str().to_os_string()),
                    extra_search_dirs: vec![shim_dir.clone()],
                    include_system_common_dirs: false,
                    include_cmd_shims: true,
                    timeout: Duration::from_secs(5),
                    probe_epoch: 1,
                }),
                ..WorkbenchConfig::default()
            },
            window,
            cx,
        );
        wb.flash_store = FlashRecordStore::new(root.join("flash_records"));
        wb
    });

    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| {
            !w.cmake_project.inspecting
                && w.cmake_project.keil_project.is_some()
                && !w.is_tools_probing()
                && w.ready_tool_path(ToolKind::OpenOcd).is_some()
                && w.ready_tool_path(ToolKind::ArmGdb).is_some()
        })
    });

    let stlink_serial = "066EFF5550558786";
    let matching_vcp = SerialPortInfo {
        port_name: "COM7".into(),
        device_id: format!(r"USB\VID_0483&PID_374B&MI_02\{stlink_serial}"),
        friendly_name: Some("STMicroelectronics STLink Virtual COM Port (COM7)".into()),
    };

    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.apply_workspace_trust_choice(WorkspaceTrustState::Trusted, false, window, cx);
            w.set_local_toolchain_path(
                LocalToolchainField::Uv4Executable,
                Some(uv4_exe.clone()),
                false,
                window,
                cx,
            );
            w.cmake_project
                .project_config
                .device
                .get_or_insert_with(Default::default)
                .profile = Some("stm32f103_md_stlink".into());
            w.set_test_probe_inventory(ProbeInventory {
                connected: Vec::new(),
                probes: vec![ProbeSelector {
                    probe_kind: ProbeKind::StLink,
                    raw_serial: Some(stlink_serial.into()),
                }],
                warnings: Vec::new(),
            });
        });
    });

    // 1a) FlashAndRun blocked on serial release -> top-bar Stop -> release serial -> 0 OpenOCD calls
    let done_tx_1 = vcx.update(|_, cx| {
        wb.update(cx, |w, _| {
            let (_cancel, done_tx) = w.test_seed_connected_serial(matching_vcp.clone());
            done_tx
        })
    });
    click(vcx, "btn-toolbar-flash-run");
    pump_until(vcx, 1000, |cx| {
        wb.read_with(cx, |w, _| {
            w.is_workflow_running() && w.flash_panel.is_running()
        })
    });
    click(vcx, "btn-toolbar-workflow-cancel");
    done_tx_1.send_replace(true);
    pump_until(vcx, 600, |cx| {
        wb.read_with(cx, |w, _| {
            !w.is_workflow_running() && !w.flash_panel.is_running()
        })
    });
    assert!(
        read_invocations(&device_log).is_empty(),
        "FlashAndRun cancelled during serial release must spawn 0 device processes"
    );
    assert_eq!(
        wb.read_with(vcx, |w, _| w
            .last_workflow_outcome()
            .unwrap()
            .abort_reason
            .clone()),
        Some(WorkflowAbortReason::CancelledByUser)
    );

    // 1b) DebugMain blocked on serial release -> top-bar Stop -> release serial -> 0 OpenOCD/GDB calls
    let done_tx_2 = vcx.update(|_, cx| {
        wb.update(cx, |w, cx| {
            w.serial_close(cx);
            let (_cancel, done_tx) = w.test_seed_connected_serial(matching_vcp.clone());
            done_tx
        })
    });
    click(vcx, "btn-toolbar-debug-run");
    pump_until(vcx, 1000, |cx| {
        wb.read_with(cx, |w, _| {
            w.is_workflow_running() && w.debug_panel.has_active_session()
        })
    });
    click(vcx, "btn-toolbar-workflow-cancel");
    done_tx_2.send_replace(true);
    pump_until(vcx, 600, |cx| {
        wb.read_with(cx, |w, _| {
            !w.is_workflow_running() && !w.debug_panel.has_active_session()
        })
    });
    assert!(
        read_invocations(&device_log).is_empty(),
        "DebugMain cancelled during serial release must spawn 0 device processes"
    );

    // 1c) FlashAndRun & DebugMain blocked on serial release -> switch target to App2_AC6 -> 0 device calls
    for btn in ["btn-toolbar-flash-run", "btn-toolbar-debug-run"] {
        vcx.update(|window, cx| {
            wb.update(cx, |w, cx| {
                w.select_keil_target("App_AC5".into(), window, cx);
            });
        });
        let done_tx = vcx.update(|_, cx| {
            wb.update(cx, |w, cx| {
                w.serial_close(cx);
                let (_cancel, done_tx) = w.test_seed_connected_serial(matching_vcp.clone());
                done_tx
            })
        });
        click(vcx, btn);
        pump_until(vcx, 1000, |cx| {
            wb.read_with(cx, |w, _| {
                w.is_workflow_running()
                    && (w.flash_panel.is_running() || w.debug_panel.has_active_session())
            })
        });
        vcx.update(|window, cx| {
            wb.update(cx, |w, cx| {
                w.select_keil_target("App2_AC6".into(), window, cx);
            });
        });
        done_tx.send_replace(true);
        pump_until(vcx, 600, |cx| {
            wb.read_with(cx, |w, _| {
                !w.is_workflow_running()
                    && !w.flash_panel.is_running()
                    && !w.debug_panel.has_active_session()
            })
        });
        assert!(
            read_invocations(&device_log).is_empty(),
            "Target switch during serial wait ({btn}) must spawn 0 device processes"
        );
        assert_eq!(
            wb.read_with(vcx, |w, _| w
                .last_workflow_outcome()
                .unwrap()
                .abort_reason
                .clone()),
            Some(WorkflowAbortReason::TargetChangedMidRun)
        );
    }

    // 7a) Unconfirmed serial close timeout -> aborts FlashAndRun and DebugMain with 0 device calls
    vcx.update(|_, cx| {
        wb.update(cx, |w, _| {
            w.serial_release_timeout = Duration::from_millis(90);
        });
    });
    for btn in ["btn-toolbar-flash-run", "btn-toolbar-debug-run"] {
        let _held_done_tx = vcx.update(|_, cx| {
            wb.update(cx, |w, cx| {
                w.serial_close(cx);
                let (_cancel, done_tx) = w.test_seed_connected_serial(matching_vcp.clone());
                done_tx
            })
        });
        click(vcx, btn);
        pump_until(vcx, 1200, |cx| {
            wb.read_with(cx, |w, _| {
                !w.is_workflow_running()
                    && !w.flash_panel.is_running()
                    && !w.debug_panel.has_active_session()
            })
        });
        assert!(
            read_invocations(&device_log).is_empty(),
            "Serial release timeout ({btn}) must abort before spawning any device process"
        );
        let outcome = wb.read_with(vcx, |w, _| w.last_workflow_outcome().cloned().unwrap());
        assert!(
            !outcome.succeeded,
            "timeout must fail workflow: {outcome:?}"
        );
    }

    // 7b) Single probe of kind + same-family VCP with DIFFERENT verifiable USB serial -> stays Connected!
    let other_board_stlink_vcp = SerialPortInfo {
        port_name: "COM18".into(),
        device_id: r"USB\VID_0483&PID_374B&MI_02\0671FF1122334455".into(),
        friendly_name: Some("STMicroelectronics STLink Virtual COM Port (COM18)".into()),
    };
    let (_other_cancel, _other_held_done_tx) = vcx.update(|_, cx| {
        wb.update(cx, |w, cx| {
            w.serial_close(cx);
            w.test_seed_connected_serial(other_board_stlink_vcp)
        })
    });
    click(vcx, "btn-toolbar-flash-run");
    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| {
            !w.is_workflow_running() && !w.flash_panel.is_running()
        })
    });
    assert_eq!(
        wb.read_with(vcx, |w, _| w.serial_panel.state),
        SerialState::Connected,
        "different-serial VCP of the same probe family must NEVER be suspended"
    );
    assert!(wb.read_with(vcx, |w, _| w.last_workflow_outcome().unwrap().succeeded));
    assert_eq!(read_invocations(&device_log).len(), 1);
    std::fs::remove_file(&device_log).unwrap();

    // 7c) Reassigned COM7 -> COM12 inserts resumed marker ONLY when reopen succeeds (not on Reconnecting or failure)
    vcx.update(|_, cx| {
        wb.update(cx, |w, cx| {
            w.serial_close(cx);
            w.serial_panel.log = Default::default();
            let (_cancel, done_tx) = w.test_seed_connected_serial(matching_vcp.clone());
            let target = SerialDeviceConflictTarget::CompositeProbe {
                probe: ProbeSelector {
                    probe_kind: ProbeKind::StLink,
                    raw_serial: Some(stlink_serial.into()),
                },
                single_probe_of_kind: true,
            };
            let (lease, _) = w
                .suspend_serial_if_conflicting(&target, TaskId(901), cx)
                .expect("suspend matching COM7");
            done_tx.send_replace(true);
            w.resume_suspended_serial(&lease, cx);
            assert_eq!(w.serial_panel.state, SerialState::Reconnecting);
            assert_eq!(
                w.serial_panel.log.lines().len(),
                1,
                "must NOT insert resumed marker while still Reconnecting"
            );

            w.test_fail_resumed_open("port busy");
            assert_eq!(w.serial_panel.state, SerialState::Disconnected);
            assert_eq!(
                w.serial_panel.log.lines().len(),
                1,
                "must NOT insert resumed marker when reopen fails"
            );

            let (_cancel2, done_tx2) = w.test_seed_connected_serial(matching_vcp.clone());
            let (lease2, _) = w
                .suspend_serial_if_conflicting(&target, TaskId(902), cx)
                .expect("suspend matching COM7 again");
            done_tx2.send_replace(true);
            w.resume_suspended_serial(&lease2, cx);
            w.test_complete_resumed_open(SerialPortInfo {
                port_name: "COM12".into(),
                device_id: format!(
                    r"usb\vid_0483&pid_374b&mi_02\{}",
                    stlink_serial.to_ascii_lowercase()
                ),
                friendly_name: Some("STLink Virtual COM Port (COM12)".into()),
            });
            let markers: Vec<String> = w
                .serial_panel
                .log
                .lines()
                .iter()
                .map(|l| l.display(SerialFormat::Text).into_owned())
                .collect();
            assert_eq!(markers.len(), 3, "{markers:?}");
            assert!(markers[2].contains("COM12"));
        });
    });

    let _ = std::fs::remove_dir_all(&root);
}

/// Audit Items 2 & 4 (`W2-01`):
/// - Item 2a: CubeMX/external overwrite of an unopened `Core/Src/extra.c` file AFTER the compiler reads it
///   and BEFORE the compiler exits advances `workspace_input_version` immediately (independent of deferred
///   CubeMX debounce) and fuses the workflow before spawning OpenOCD;
/// - Item 2b: Editing source while probe enumeration is suspended (`WorkflowStage::RefreshingProbes`)
///   invalidates the verified snapshot and fuses with 0 OpenOCD calls;
/// - Item 4: Top-bar device dispatch never reuses a cached or empty `ProbeInventory`: first run with empty
///   USB inventory fails, plugging in ST-LINK succeeds on next top-bar click, swapping ST-LINK -> DAPLink
///   uses fresh DAPLink on next top-bar click, and concurrent Flash-panel + workflow refresh shares 1 USB scan.
#[cfg(windows)]
#[gpui_kit::test]
fn w201_audit_items_2_and_4_input_version_fuses_mid_build_overwrite_and_fresh_shared_probe_enumeration(
    cx: &mut TestAppContext,
) {
    cx.background_executor.allow_parking();
    let root = unique_test_dir("w201-audit-2-4");
    let project = root.join("project");
    std::fs::create_dir_all(project.join("Core/Src")).unwrap();
    std::fs::create_dir_all(project.join("Core/Inc")).unwrap();
    std::fs::write(project.join("Demo.ioc"), "Mcu.Family=STM32F1\n").unwrap();
    let main_c = project.join("Core/Src/main.c");
    let unopened_extra_c = project.join("Core/Src/extra.c");
    std::fs::write(
        &main_c,
        "int extra(void);\nint main(void) { return extra(); }\n",
    )
    .unwrap();
    std::fs::write(&unopened_extra_c, "int extra(void) { return 1; }\n").unwrap();
    std::fs::write(
        project.join("Makefile"),
        "TARGET = make_demo\nBUILD_DIR = build_make\nC_SOURCES = Core/Src/main.c Core/Src/extra.c\nC_INCLUDES = -ICore/Inc\nall: $(BUILD_DIR)/$(TARGET).elf\n$(BUILD_DIR)/$(TARGET).elf:\n\t@echo ok\n",
    )
    .unwrap();

    let shim_dir = root.join("shims");
    let device_log = root.join("device_invocations.log");
    let (openocd_shim, gdb_shim) = write_device_spy_shims(&shim_dir, &device_log);
    let elf_template = root.join("arm32_dwarf.elf");
    std::fs::write(&elf_template, synth_arm32_dwarf_elf()).unwrap();
    let mode_file = root.join("make_mode.txt");
    std::fs::write(&mode_file, "overwrite_unopened_after_read").unwrap();

    let elf_escaped = elf_template.to_string_lossy().replace('\\', "\\\\");
    let mode_escaped = mode_file.to_string_lossy().replace('\\', "\\\\");
    let extra_escaped = unopened_extra_c.to_string_lossy().replace('\\', "\\\\");
    let make_exe = compile_rust_test_shim(
        &shim_dir,
        "make",
        &format!(
            r#"fn main() {{
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--version") {{
        println!("GNU Make 4.4.1");
        return;
    }}
    let _compiler_read = std::fs::read_to_string("{extra_escaped}").unwrap();
    let mode = std::fs::read_to_string("{mode_escaped}").unwrap_or_default();
    if mode.trim() == "overwrite_unopened_after_read" {{
        std::fs::write("{extra_escaped}", "int extra(void) {{ return 99; /* cubemx overwrite */ }}\n").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(160));
    }}
    let _ = std::fs::create_dir_all("build_make");
    std::fs::copy("{elf_escaped}", "build_make/make_demo.elf").unwrap();
}}
"#
        ),
    );

    let runtime = EngineRuntime::new().unwrap();
    let config_dir = root.join("config");
    let mut tools_cfg = UserToolsConfig::default();
    tools_cfg.set_tool_path(ToolKind::OpenOcd, Some(openocd_shim));
    tools_cfg.set_tool_path(ToolKind::ArmGdb, Some(gdb_shim));
    runtime
        .handle()
        .block_on(ToolsConfigStore::new(config_dir.clone()).save(&tools_cfg))
        .unwrap();

    let (wb, vcx) = cx.add_window_view(|window, cx| {
        gpui_kit::init(cx);
        gpui_kit::base::set_reduce_motion_preference(
            gpui_kit::base::ReduceMotionPreference::Reduce,
            cx,
        );
        let mut wb = PinaraWorkbench::new_with_config(
            runtime.clone(),
            Some(project.clone()),
            None,
            WorkbenchConfig {
                config_dir: Some(config_dir),
                artifact_cache_dir: Some(root.join("artifacts")),
                watch_config: WatchConfig {
                    debounce: Duration::from_millis(500),
                    cubemx_debounce: Duration::from_millis(600),
                    self_write_ttl: Duration::from_millis(500),
                    event_channel_capacity: 64,
                    max_affected_dirs_per_batch: 16,
                },
                tool_discovery_override: Some(ToolDiscoveryOptions {
                    working_dir: project.clone(),
                    search_path_env: Some(shim_dir.as_os_str().to_os_string()),
                    extra_search_dirs: vec![shim_dir.clone()],
                    include_system_common_dirs: false,
                    include_cmd_shims: true,
                    timeout: Duration::from_secs(5),
                    probe_epoch: 1,
                }),
                ..WorkbenchConfig::default()
            },
            window,
            cx,
        );
        wb.flash_store = FlashRecordStore::new(root.join("flash_records"));
        wb
    });

    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| {
            !w.cmake_project.inspecting
                && w.cmake_project.makefile_project.is_some()
                && !w.is_tools_probing()
                && w.ready_tool_path(ToolKind::OpenOcd).is_some()
        })
    });

    let live_probes = Arc::new(std::sync::Mutex::new(ProbeInventory {
        connected: Vec::new(),
        probes: vec![ProbeSelector {
            probe_kind: ProbeKind::StLink,
            raw_serial: Some("066EFF5550558786".into()),
        }],
        warnings: Vec::new(),
    }));
    let probe_gate: Arc<std::sync::Mutex<Option<Arc<tokio::sync::Notify>>>> =
        Arc::new(std::sync::Mutex::new(None));
    let enum_calls = Arc::new(AtomicUsize::new(0));

    {
        let live_probes = live_probes.clone();
        let probe_gate = probe_gate.clone();
        let enum_calls = enum_calls.clone();
        vcx.update(|window, cx| {
            wb.update(cx, |w, cx| {
                w.apply_workspace_trust_choice(WorkspaceTrustState::Trusted, false, window, cx);
                w.set_local_toolchain_path(
                    LocalToolchainField::GnuMakeExecutable,
                    Some(make_exe.clone()),
                    false,
                    window,
                    cx,
                );
                w.cmake_project
                    .project_config
                    .device
                    .get_or_insert_with(Default::default)
                    .profile = Some("stm32f103_md_stlink".into());
                w.set_test_probe_enumerator(Arc::new(move || {
                    enum_calls.fetch_add(1, Ordering::SeqCst);
                    let gate = probe_gate.lock().unwrap().clone();
                    let inv = live_probes.lock().unwrap().clone();
                    Box::pin(async move {
                        if let Some(notify) = gate {
                            notify.notified().await;
                        }
                        Ok(inv)
                    })
                }));
                w.open_path(main_c.clone(), window, cx);
            });
        });
    }
    pump_until(vcx, 800, |cx| {
        wb.read_with(cx, |w, _| w.tab_strip.find_by_path(&main_c).is_some())
    });

    // 2a) Compiler reads unopened Core/Src/extra.c, then CubeMX overwrites it before compiler exits -> MUST fuse!
    click(vcx, "btn-toolbar-flash-run");
    pump_until(vcx, 1500, |cx| {
        wb.read_with(cx, |w, _| !w.is_workflow_running() && !w.is_building())
    });
    assert!(
        read_invocations(&device_log).is_empty(),
        "mid-build overwrite of unopened Core/Src file must NEVER flash stale binary!"
    );
    let mid_build_abort = wb.read_with(vcx, |w, _| w.last_workflow_outcome().cloned().unwrap());
    assert!(!mid_build_abort.succeeded);
    assert_eq!(
        mid_build_abort.abort_reason,
        Some(WorkflowAbortReason::SourceModifiedDuringBuild)
    );
    assert!(wb.read_with(vcx, |w, _| {
        w.last_build_run().unwrap().source_modified_during_build
    }));

    // 2b) Clean build succeeds, then while suspended in RefreshingProbes, user edits main.c -> MUST fuse!
    std::fs::write(&mode_file, "clean").unwrap();
    let gate_notify = Arc::new(tokio::sync::Notify::new());
    *probe_gate.lock().unwrap() = Some(gate_notify.clone());

    click(vcx, "btn-toolbar-flash-run");
    // Deliver the previous build's debounced change during this clean build.
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            assert!(w.is_building());
            w.handle_watch_event(
                pinara_engine::watcher::WatchEvent::WorkspaceChanged {
                    epoch: w.workspace_epoch,
                    affected_dirs: vec![],
                    source_changes: [(unopened_extra_c.clone(), w.build_panel.started_at_ms - 1)]
                        .into(),
                },
                window,
                cx,
            );
        });
    });
    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| {
            w.active_workflow_stage().map(|(_, stage)| stage)
                == Some(pinara_core::WorkflowStage::RefreshingProbes)
        })
    });
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            let doc_id = w.tab_strip.find_by_path(&main_c).unwrap();
            w.tabs.get_mut(&doc_id).unwrap().editor.apply_formatted_text(
                "int extra(void);\nint main(void) { /* edited during probe refresh */ return extra(); }\n"
                    .into(),
                window,
                cx,
            );
        });
    });
    *probe_gate.lock().unwrap() = None;
    gate_notify.notify_waiters();
    pump_until(vcx, 1000, |cx| {
        wb.read_with(cx, |w, _| {
            !w.is_workflow_running() && !w.flash_panel.is_running()
        })
    });
    assert!(
        read_invocations(&device_log).is_empty(),
        "editing source while waiting on probe enumeration must NEVER invoke OpenOCD!"
    );
    assert_eq!(
        wb.read_with(vcx, |w, _| w
            .last_workflow_outcome()
            .unwrap()
            .abort_reason
            .clone()),
        Some(WorkflowAbortReason::SourceModifiedDuringBuild)
    );

    // 4a) First top-bar run with NO probes connected fails; inserting ST-LINK succeeds on next top-bar run!
    *live_probes.lock().unwrap() = ProbeInventory::default();
    click(vcx, "btn-toolbar-flash-run");
    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| !w.is_workflow_running() && !w.is_building())
    });
    let outcome = wb.read_with(vcx, |w, _| w.last_workflow_outcome().cloned().unwrap());
    assert!(
        matches!(
            outcome.abort_reason,
            Some(WorkflowAbortReason::DevicePreflightFailed { .. })
        ),
        "{outcome:?}"
    );
    assert!(read_invocations(&device_log).is_empty());

    // No project profile and no prior board read. The toolbar must wait for
    // HOTPLUG and pass the matched script to the OpenOCD spy.
    let cube = compile_rust_test_shim(
        &root,
        "cube",
        r#"fn main() {
        assert_eq!(std::env::args().skip(1).collect::<Vec<_>>(),
            ["-c", "port=SWD", "sn=066EFF5550558786", "mode=HOTPLUG"]);
        println!("ST-LINK SN  : 066EFF5550558786\nDevice ID   : 0x410\nFlash size  : 64 KBytes");
    }"#,
    );
    vcx.update(|_, cx| {
        wb.update(cx, |w, _| {
            use pinara_core::{DeviceBackendToolCandidate, DeviceBackendToolKind, ToolPathSource};
            w.cmake_project.project_config.device = None;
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
            assert!(w.active_target_chip().is_none());
        })
    });
    *live_probes.lock().unwrap() = ProbeInventory {
        connected: Vec::new(),
        probes: vec![ProbeSelector {
            probe_kind: ProbeKind::StLink,
            raw_serial: Some("066EFF5550558786".into()),
        }],
        warnings: Vec::new(),
    };
    click(vcx, "btn-toolbar-flash-run");
    pump_until(vcx, 1500, |cx| {
        wb.read_with(cx, |w, _| {
            !w.is_workflow_running() && !w.flash_panel.is_running()
        })
    });
    let outcome = wb.read_with(vcx, |w, _| w.last_workflow_outcome().cloned().unwrap());
    assert!(outcome.succeeded, "{outcome:?}");
    let stlink_calls = read_invocations(&device_log);
    assert_eq!(stlink_calls.len(), 1);
    assert!(stlink_calls[0].contains("target/stm32f1x.cfg"));
    assert!(
        stlink_calls[0].contains("066EFF5550558786"),
        "{stlink_calls:?}"
    );
    std::fs::remove_file(&device_log).unwrap();

    // 4b) Unplug ST-LINK, swap to DAPLink (`AbCd1234Ef56`), and verify shared panel + workflow enumeration!
    *live_probes.lock().unwrap() = ProbeInventory {
        connected: Vec::new(),
        probes: vec![ProbeSelector {
            probe_kind: ProbeKind::CmsisDap,
            raw_serial: Some("AbCd1234Ef56".into()),
        }],
        warnings: Vec::new(),
    };
    let shared_gate = Arc::new(tokio::sync::Notify::new());
    *probe_gate.lock().unwrap() = Some(shared_gate.clone());
    vcx.update(|_, cx| {
        wb.update(cx, |w, _| {
            w.cmake_project
                .project_config
                .device
                .get_or_insert_with(Default::default)
                .profile = Some("stm32f103_md_cmsis_dap".into());
        });
    });

    click(vcx, "btn-toolbar-flash-run");
    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| {
            w.active_workflow_stage().map(|(_, stage)| stage)
                == Some(pinara_core::WorkflowStage::RefreshingProbes)
        })
    });
    let calls_while_in_flight = enum_calls.load(Ordering::SeqCst);
    vcx.update(|_, cx| {
        wb.update(cx, |w, cx| w.refresh_probes(cx));
    });
    assert_eq!(
        enum_calls.load(Ordering::SeqCst),
        calls_while_in_flight,
        "concurrent Flash panel + workflow refresh must coalesce into a single USB enumeration"
    );
    *probe_gate.lock().unwrap() = None;
    shared_gate.notify_waiters();

    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| {
            !w.is_workflow_running() && !w.flash_panel.is_running()
        })
    });
    let outcome = wb.read_with(vcx, |w, _| w.last_workflow_outcome().cloned().unwrap());
    assert!(outcome.succeeded, "{outcome:?}");
    let dap_calls = read_invocations(&device_log);
    assert_eq!(dap_calls.len(), 1);
    assert!(
        dap_calls[0].contains("AbCd1234Ef56"),
        "swapped DAPLink serial must be discovered fresh without reusing cached ST-LINK: {dap_calls:?}"
    );

    // A pending top-bar dispatch must wait for a choice and die with its own modal.
    std::fs::remove_file(&device_log).unwrap();
    live_probes
        .lock()
        .unwrap()
        .probes
        .push(ProbeSelector::with_serial(
            ProbeKind::CmsisDap,
            "DaP-Second",
        ));
    for cancel in [true, false] {
        click(vcx, "btn-toolbar-flash-run");
        pump_until(vcx, 1200, |cx| {
            wb.read_with(cx, |w, _| w.is_probe_picker_modal_open())
        });
        assert!(read_invocations(&device_log).is_empty());
        if cancel {
            click(vcx, "probe-modal-cancel");
        } else {
            click(vcx, "probe-modal-option-1");
            click(vcx, "probe-modal-confirm");
        }
        pump_until(vcx, 1200, |cx| {
            wb.read_with(cx, |w, _| {
                !w.is_workflow_running() && !w.flash_panel.is_running()
            })
        });
        let outcome = wb.read_with(vcx, |w, _| w.last_workflow_outcome().cloned().unwrap());
        if cancel {
            assert_eq!(
                outcome.abort_reason,
                Some(WorkflowAbortReason::CancelledByUser)
            );
            assert!(read_invocations(&device_log).is_empty());
        } else {
            assert!(outcome.succeeded, "{outcome:?}");
            let calls = read_invocations(&device_log);
            assert_eq!(calls.len(), 1);
            assert!(calls[0].contains("DaP-Second"), "{calls:?}");
        }
    }

    let _ = std::fs::remove_dir_all(&root);
}

/// Audit Items 3 & 8 (`W2-01`):
/// - Item 3: Requesting top-bar `FlashAndRun` on Target A in an untrusted workspace, switching to Target B
///   in the sidebar, and then granting workspace trust via real trust entrypoints NEVER builds or flashes B;
/// - Item 8: Hanging save/format during `SavingDocuments` expires on `workflow_save_timeout`, focuses
///   `ResultsTab::Output`, settles `SaveBlockedOrFailed`, and when the late save completes afterward,
///   0 builds or device actions are triggered.
#[cfg(windows)]
#[gpui_kit::test]
fn w201_audit_items_3_and_8_trust_target_binding_and_bounded_save_timeout(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let root = unique_test_dir("w201-audit-3-8");
    let project = root.join("project");
    write_coexisting_keil_and_makefile_workspace(&project);
    std::fs::remove_file(project.join("Makefile")).unwrap();

    let shim_dir = root.join("shims");
    let device_log = root.join("device_invocations.log");
    let build_log = root.join("build_invocations.log");
    let (openocd_shim, gdb_shim) = write_device_spy_shims(&shim_dir, &device_log);
    let elf_template = root.join("arm32_dwarf.elf");
    std::fs::write(&elf_template, synth_arm32_dwarf_elf()).unwrap();
    let uv4_exe = write_fast_keil_builder_shim(&shim_dir, &elf_template, &build_log);

    let slow_fmt = compile_rust_test_shim(
        &shim_dir,
        "slow_fmt",
        r#"use std::io::{Read as _, Write as _};
fn main() {
    let mut input = String::new();
    let _ = std::io::stdin().read_to_string(&mut input);
    std::thread::sleep(std::time::Duration::from_millis(380));
    let _ = std::io::stdout().write_all(input.as_bytes());
}
"#,
    );

    let runtime = EngineRuntime::new().unwrap();
    let config_dir = root.join("config");
    let mut tools_cfg = UserToolsConfig::default();
    tools_cfg.set_tool_path(ToolKind::OpenOcd, Some(openocd_shim));
    tools_cfg.set_tool_path(ToolKind::ArmGdb, Some(gdb_shim));
    runtime
        .handle()
        .block_on(ToolsConfigStore::new(config_dir.clone()).save(&tools_cfg))
        .unwrap();

    let (wb, vcx) = cx.add_window_view(|window, cx| {
        gpui_kit::init(cx);
        gpui_kit::base::set_reduce_motion_preference(
            gpui_kit::base::ReduceMotionPreference::Reduce,
            cx,
        );
        let mut wb = PinaraWorkbench::new_with_config(
            runtime.clone(),
            Some(project.clone()),
            None,
            WorkbenchConfig {
                config_dir: Some(config_dir),
                artifact_cache_dir: Some(root.join("artifacts")),
                workflow_save_timeout: Duration::from_millis(120),
                tool_discovery_override: Some(ToolDiscoveryOptions {
                    working_dir: project.clone(),
                    search_path_env: Some(shim_dir.as_os_str().to_os_string()),
                    extra_search_dirs: vec![shim_dir.clone()],
                    include_system_common_dirs: false,
                    include_cmd_shims: true,
                    timeout: Duration::from_secs(5),
                    probe_epoch: 1,
                }),
                ..WorkbenchConfig::default()
            },
            window,
            cx,
        );
        wb.flash_store = FlashRecordStore::new(root.join("flash_records"));
        wb
    });

    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| {
            !w.cmake_project.inspecting
                && w.cmake_project.keil_project.is_some()
                && !w.is_tools_probing()
        })
    });

    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.apply_workspace_trust_choice(WorkspaceTrustState::Untrusted, false, window, cx);
            w.set_local_toolchain_path(
                LocalToolchainField::Uv4Executable,
                Some(uv4_exe.clone()),
                false,
                window,
                cx,
            );
            w.cmake_project
                .project_config
                .device
                .get_or_insert_with(Default::default)
                .profile = Some("stm32f103_md_stlink".into());
            w.set_test_probe_inventory(ProbeInventory {
                connected: Vec::new(),
                probes: vec![ProbeSelector {
                    probe_kind: ProbeKind::StLink,
                    raw_serial: Some("066EFF5550558786".into()),
                }],
                warnings: Vec::new(),
            });
        });
    });

    assert_eq!(
        wb.read_with(vcx, |w, _| w.cmake_project.selected_keil_target.clone()),
        Some("App_AC5".into())
    );
    click(vcx, "btn-toolbar-flash-run");
    assert_eq!(
        wb.read_with(vcx, |w, _| {
            w.workflow_pending_trust_request()
                .and_then(|r| r.target_key.target_name.clone())
        }),
        Some("App_AC5".into())
    );
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.select_keil_target("App2_AC6".into(), window, cx);
        });
    });
    assert!(
        wb.read_with(vcx, |w, _| {
            w.workflow_pending_trust_request().is_none() && w.build_trust_gate_pending().is_none()
        }),
        "switching target must invalidate pending trust workflow request"
    );

    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.apply_workspace_trust_choice(WorkspaceTrustState::Trusted, false, window, cx);
        });
    });
    pump_until(vcx, 400, |cx| {
        wb.read_with(cx, |w, _| !w.cmake_project.generating_derived_db)
    });
    assert!(
        read_invocations(&build_log).is_empty() && read_invocations(&device_log).is_empty(),
        "granting trust after switching A -> B must NEVER build or flash B!"
    );

    let main_c = project.join("Core/Src/main.c");
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.settings_ui
                .config
                .format_commands
                .insert("c".into(), format!("\"{}\"", slow_fmt.display()));
            w.open_path(main_c.clone(), window, cx);
        });
    });
    pump_until(vcx, 800, |cx| {
        wb.read_with(cx, |w, _| w.tab_strip.find_by_path(&main_c).is_some())
    });

    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            let doc_id = w.tab_strip.find_by_path(&main_c).unwrap();
            w.activate_tab(doc_id, window, cx);
            w.tabs
                .get_mut(&doc_id)
                .unwrap()
                .editor
                .apply_formatted_text(
                    "int main(void) { /* pending slow save */ return 0; }\n".into(),
                    window,
                    cx,
                );
            w.results_tab = Some(ResultsTab::Flash);
            w.format_active_document(true, window, cx);
        });
    });

    click(vcx, "btn-toolbar-flash-run");
    vcx.run_until_parked();
    vcx.executor().advance_clock(Duration::from_millis(121));
    pump_until(vcx, 600, |cx| {
        wb.read_with(cx, |w, _| !w.is_workflow_running())
    });

    let timeout_outcome = wb.read_with(vcx, |w, _| w.last_workflow_outcome().cloned().unwrap());
    assert!(!timeout_outcome.succeeded);
    assert!(
        matches!(
            timeout_outcome.abort_reason,
            Some(WorkflowAbortReason::SaveBlockedOrFailed { .. })
        ),
        "expected SaveBlockedOrFailed on save timeout, got: {timeout_outcome:?}"
    );
    assert_eq!(
        wb.read_with(vcx, |w, _| w.results_tab),
        Some(ResultsTab::Output),
        "save timeout must focus Output panel"
    );

    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| {
            let doc_id = w.tab_strip.find_by_path(&main_c).unwrap();
            let tab = w.tabs.get(&doc_id).unwrap();
            !tab.is_saving && !tab.meta.is_dirty() && w.format_tasks.is_empty()
        })
    });
    assert!(
        !wb.read_with(vcx, |w, _| w.is_building() || w.is_workflow_running()),
        "late save completion after timeout must NEVER start a build"
    );
    assert!(
        read_invocations(&build_log).is_empty() && read_invocations(&device_log).is_empty(),
        "late save completion must invoke 0 builds and 0 device processes"
    );

    let _ = std::fs::remove_dir_all(&root);
}
