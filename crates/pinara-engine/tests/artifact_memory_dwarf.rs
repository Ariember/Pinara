use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use pinara_core::{
    DebugUnavailableReason, DiagnosticsSummary, ElfSymbolKind, FlashImageFormat, FlashOptions,
    FlashStatus, FlashStepOutcome, HostToolKind, MemoryLayoutSpec, MemoryRegionKind,
    MemoryRegionSpec, ProbeKind, ProbeSelector, SourceStateSummary, TaskId, ToolKind,
    ToolchainProbeReport, UserToolsConfig, VerifiedProfileIds, WorkspaceEpoch, WorkspaceId,
    build_openocd_debug_flash_plan, build_openocd_debug_flash_plan_in_dir, find_device_profile,
    normalize_lexical_path, sha256_hex,
};
use pinara_engine::debug::gdb_mi::{
    MiCommands, MiDecoder, MiField, MiValue, encode_mi_host_path_arg,
};
use pinara_engine::flash::{DeviceLockRegistry, FlashRequest, run_openocd_flash_pipeline};
use pinara_engine::persistence::{
    ArtifactCaptureInput, ArtifactStore, FlashImageCaptureInput, FlashRecordStore,
};
use pinara_engine::process::CancelToken;
use pinara_engine::tools::{ToolDiscoveryOptions, probe_toolchains};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn unique_temp_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "pinara-a2-d202-{tag}-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

async fn host_tools() -> ToolchainProbeReport {
    probe_toolchains(
        &UserToolsConfig::default(),
        ToolDiscoveryOptions::for_working_dir(std::env::temp_dir()),
        CancelToken::new(),
    )
    .await
}

fn arm_compiler(report: &ToolchainProbeReport) -> (PathBuf, PathBuf) {
    let gcc = report.ready_tool_path(ToolKind::ArmGcc).expect("Arm GCC");
    let objcopy = gcc.parent().unwrap().join(if cfg!(windows) {
        "arm-none-eabi-objcopy.exe"
    } else {
        "arm-none-eabi-objcopy"
    });
    assert!(objcopy.is_file(), "missing {}", objcopy.display());
    (gcc.to_owned(), objcopy)
}

fn write_multi_region_project(root: &Path, rx_ring_size: usize) -> (PathBuf, PathBuf, PathBuf) {
    let src_dir = root.join("src");
    std::fs::create_dir_all(&src_dir).unwrap();

    let ld_path = root.join("stm32_multi.ld");
    std::fs::write(
        &ld_path,
        r#"ENTRY(Reset_Handler)
MEMORY
{
  FLASH  (rx)  : ORIGIN = 0x08000000, LENGTH = 64K
  RAM    (rwx) : ORIGIN = 0x20000000, LENGTH = 20K
  CCMRAM (rwx) : ORIGIN = 0x10000000, LENGTH = 8K
}
SECTIONS
{
  .isr_vector : {
    . = ALIGN(4);
    KEEP(*(.isr_vector))
    . = ALIGN(4);
  } > FLASH

  .text : {
    . = ALIGN(4);
    *(.text*)
    *(.rodata*)
    . = ALIGN(4);
  } > FLASH

  .data : {
    . = ALIGN(4);
    *(.data*)
    . = ALIGN(4);
  } > RAM AT > FLASH

  .ccmram : {
    . = ALIGN(4);
    *(.ccmram*)
    . = ALIGN(4);
  } > CCMRAM AT > FLASH

  .bss (NOLOAD) : {
    . = ALIGN(4);
    *(.bss*)
    *(COMMON)
    . = ALIGN(4);
  } > RAM

  ._user_heap_stack (NOLOAD) : {
    . = ALIGN(8);
    . = . + 1024;
    . = ALIGN(8);
  } > RAM
}
"#,
    )
    .unwrap();

    let dsp_c = src_dir.join("dsp.c");
    std::fs::write(
        &dsp_c,
        r#"/* line 1 */
/* line 2 */
const unsigned int g_fir_coeffs[64] = {
    10, 20, 30, 40, 50, 60, 70, 80
};

__attribute__((section(".ccmram")))
unsigned int g_fast_ccm_state[32] = { 1, 2, 3, 4 };

int dsp_filter_step(int sample) {
    g_fast_ccm_state[0] += (unsigned int)sample;
    return (int)(g_fast_ccm_state[0] + g_fir_coeffs[sample & 7]);
}
"#,
    )
    .unwrap();

    let main_c = src_dir.join("main.c");
    std::fs::write(
        &main_c,
        format!(
            r#"extern int dsp_filter_step(int sample);
volatile unsigned char g_calib_data[48] = {{ 1, 2, 3, 4, 5 }};
volatile unsigned char g_rx_ring[{rx_ring_size}];

void Reset_Handler(void);

__attribute__((section(".isr_vector"), used))
void (* const g_pfnVectors[2])(void) = {{
    (void (*)(void))0x20005000,
    Reset_Handler,
}};

int main(void) {{
    g_rx_ring[0] = g_calib_data[0];
    return dsp_filter_step((int)g_rx_ring[0]);
}}

void Reset_Handler(void) {{
    (void)main();
    while (1) {{}}
}}
"#
        ),
    )
    .unwrap();

    (ld_path, main_c, dsp_c)
}

fn compile_arm_elf(
    gcc: &Path,
    cwd: &Path,
    ld_script: &Path,
    sources: &[&Path],
    extra_flags: &[&str],
    out_elf: &Path,
) {
    let mut cmd = Command::new(gcc);
    cmd.current_dir(cwd)
        .args([
            "-mcpu=cortex-m4",
            "-mthumb",
            "-ffreestanding",
            "-nostdlib",
            "-fdata-sections",
            "-ffunction-sections",
            "-Wl,--gc-sections",
        ])
        .args(extra_flags)
        .arg("-T")
        .arg(ld_script);
    for src in sources {
        cmd.arg(src);
    }
    cmd.arg("-o").arg(out_elf);
    let out = cmd.output().expect("spawn arm-none-eabi-gcc");
    assert!(
        out.status.success(),
        "arm-none-eabi-gcc failed ({extra_flags:?}):\n{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn mi_field<'a>(fields: &'a [MiField], key: &str) -> Option<&'a MiValue> {
    fields.iter().find(|f| f.name == key).map(|f| &f.value)
}

/// Drives real `arm-none-eabi-gdb --interpreter=mi3` offline (no hardware / no USB probe) to verify
/// symbol loading, source-line breakpoint resolution, and global symbol evaluation on an ELF snapshot.
async fn verify_offline_gdb_mi_symbols_and_breakpoints(
    gdb_exe: &Path,
    ws_dir: &Path,
    elf_path: &Path,
) {
    let mut child = tokio::process::Command::new(gdb_exe)
        .current_dir(ws_dir)
        .args([
            "--nx",
            "--quiet",
            "--interpreter=mi3",
            "-iex",
            "set auto-load off",
        ])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .expect("spawn arm-none-eabi-gdb");

    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let mut decoder = MiDecoder::default();
    let mut commands = MiCommands::default();

    async fn run_mi(
        stdin: &mut tokio::process::ChildStdin,
        stdout: &mut tokio::process::ChildStdout,
        decoder: &mut MiDecoder,
        commands: &mut MiCommands,
        op: &str,
        args: &[&str],
    ) -> pinara_engine::debug::gdb_mi::MiResult {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let issued = commands.issue(op, args, deadline).expect("issue MI cmd");
        stdin
            .write_all(issued.line.as_bytes())
            .await
            .expect("write MI cmd");
        stdin.flush().await.expect("flush MI cmd");

        let mut delivered = false;
        let mut buf = [0u8; 4096];
        while !delivered {
            let n = stdout.read(&mut buf).await.expect("read MI stdout");
            assert!(n > 0, "GDB closed stream unexpectedly on {op}");
            let mut batch = Vec::new();
            decoder.push(&buf[..n], |rec| batch.push(rec.expect("valid MI record")));
            for rec in batch {
                if commands.route(rec, std::time::Instant::now()).is_none() {
                    delivered = true;
                }
            }
        }
        issued.response().await.expect("MI response")
    }

    async fn run_mi_bytes(
        stdin: &mut tokio::process::ChildStdin,
        stdout: &mut tokio::process::ChildStdout,
        decoder: &mut MiDecoder,
        commands: &mut MiCommands,
        op: &str,
        args: &[&[u8]],
    ) -> pinara_engine::debug::gdb_mi::MiResult {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let issued = commands
            .issue_bytes(op, args, deadline)
            .expect("issue MI byte cmd");
        stdin
            .write_all(&issued.line)
            .await
            .expect("write MI byte cmd");
        stdin.flush().await.expect("flush MI byte cmd");

        let mut delivered = false;
        let mut buf = [0u8; 4096];
        while !delivered {
            let n = stdout.read(&mut buf).await.expect("read MI stdout");
            assert!(n > 0, "GDB closed stream unexpectedly on {op}");
            let mut batch = Vec::new();
            decoder.push(&buf[..n], |rec| batch.push(rec.expect("valid MI record")));
            for rec in batch {
                if commands.route(rec, std::time::Instant::now()).is_none() {
                    delivered = true;
                }
            }
        }
        issued.response().await.expect("MI response")
    }

    let elf_arg = encode_mi_host_path_arg(elf_path, Some(ws_dir));
    let load_res = run_mi_bytes(
        &mut stdin,
        &mut stdout,
        &mut decoder,
        &mut commands,
        "-file-exec-and-symbols",
        &[&elf_arg],
    )
    .await;
    assert_eq!(
        load_res.class,
        "done",
        "GDB failed to load {}: {load_res:?}",
        elf_path.display()
    );

    let full_dsp_src = encode_mi_host_path_arg(&ws_dir.join("src/dsp.c"), None);
    let bp_res = run_mi_bytes(
        &mut stdin,
        &mut stdout,
        &mut decoder,
        &mut commands,
        "-break-insert",
        &[b"-d", b"--source", &full_dsp_src, b"--line", b"11"],
    )
    .await;
    assert_eq!(
        bp_res.class, "done",
        "GDB failed to bind dsp.c:11 breakpoint: {bp_res:?}"
    );
    let Some(MiValue::Tuple(bkpt)) = mi_field(&bp_res.fields, "bkpt") else {
        panic!("missing bkpt tuple in {bp_res:?}");
    };
    assert_eq!(
        mi_field(bkpt, "func"),
        Some(&MiValue::Const(b"dsp_filter_step".to_vec()))
    );

    let eval_res = run_mi(
        &mut stdin,
        &mut stdout,
        &mut decoder,
        &mut commands,
        "-data-evaluate-expression",
        &["sizeof(g_fir_coeffs)"],
    )
    .await;
    assert_eq!(eval_res.class, "done");
    assert_eq!(
        mi_field(&eval_res.fields, "value"),
        Some(&MiValue::Const(b"256".to_vec()))
    );

    let exit_res = run_mi(
        &mut stdin,
        &mut stdout,
        &mut decoder,
        &mut commands,
        "-gdb-exit",
        &[],
    )
    .await;
    assert_eq!(exit_res.class, "exit");
    let _ = child.wait().await;
}

#[tokio::test]
#[ignore = "requires Arm GCC, objcopy and GDB"]
async fn a201_d202_real_gcc_dwarf_matrix_compressed_debug_top_symbols_and_same_target_delta() {
    let report = host_tools().await;
    let (gcc, objcopy) = arm_compiler(&report);
    let gdb = report.ready_tool_path(ToolKind::ArmGdb).expect("Arm GDB");

    let root = unique_temp_dir("matrix");
    let ws_dir = root.join("工程 空间矩阵");
    let build_dir = ws_dir.join("build");
    std::fs::create_dir_all(&build_dir).unwrap();
    let store = ArtifactStore::new(root.join("用户 张三/缓存 快照"));

    let (ld_path, main_c, dsp_c) = write_multi_region_project(&ws_dir, 256);

    // 1. Verify DWARF-3, DWARF-4, DWARF-5, and zlib-compressed DWARF-4 (`-gz=zlib`) on real Arm GCC output + real Arm GDB MI3.
    for (idx, (tag, flags, expected_ver, expected_compressed)) in [
        ("dwarf3", &["-gdwarf-3"][..], 3u8, false),
        ("dwarf4", &["-gdwarf-4"][..], 4u8, false),
        ("dwarf5", &["-gdwarf-5"][..], 5u8, false),
        ("dwarf4_zlib", &["-gdwarf-4", "-gz=zlib"][..], 4u8, true),
    ]
    .into_iter()
    .enumerate()
    {
        let elf_path = build_dir.join(format!("fw_{tag}.elf"));
        compile_arm_elf(
            &gcc,
            &build_dir,
            &ld_path,
            &[&main_c, &dsp_c],
            flags,
            &elf_path,
        );

        let art = store
            .capture_sync(ArtifactCaptureInput {
                target_identity: None,
                artifact_id: format!("art-{tag}"),
                workspace_root: ws_dir.clone(),
                target_id: Some(format!("target-{tag}")),
                target_name: Some(format!("fw_{tag}.elf")),
                configure_preset: "Debug".into(),
                build_configuration: Some("Debug".into()),
                toolchain_fingerprint: "arm-none-eabi-gcc".into(),
                configuration_digest: "cfg".into(),
                build_directory: build_dir.clone(),
                original_elf_path: elf_path,
                build_started_at_ms: (idx as u64 + 1) * 100,
                build_finished_at_ms: (idx as u64 + 1) * 100 + 50,
                source_state: SourceStateSummary::default(),
                diagnostics: DiagnosticsSummary::default(),
                memory_layout: MemoryLayoutSpec {
                    regions: vec![
                        MemoryRegionSpec {
                            name: "FLASH".into(),
                            kind: MemoryRegionKind::Flash,
                            origin: 0x0800_0000,
                            capacity_bytes: Some(64 * 1024),
                        },
                        MemoryRegionSpec {
                            name: "RAM".into(),
                            kind: MemoryRegionKind::Ram,
                            origin: 0x2000_0000,
                            capacity_bytes: Some(20 * 1024),
                        },
                        MemoryRegionSpec {
                            name: "CCMRAM".into(),
                            kind: MemoryRegionKind::Ram,
                            origin: 0x1000_0000,
                            capacity_bytes: Some(8 * 1024),
                        },
                    ],
                },
                raw_build_output: None,
                flash_image: None,
            })
            .expect("capture DWARF variant");

        assert!(
            art.supports_full_source_debug(),
            "failed on {tag}: {:?}",
            art.debug_info
        );
        assert_eq!(
            art.debug_info.dwarf_versions,
            vec![expected_ver],
            "mismatch on {tag}"
        );
        assert_eq!(
            art.debug_info.has_compressed_debug, expected_compressed,
            "compression flag on {tag}"
        );
        assert!(!art.debug_info.unsupported_compression);

        let mem = art.memory_usage.as_ref().expect("memory usage");
        // Multi-load-region (`FLASH` + `.data` LMA + `.ccmram` LMA):
        // `.data` (48 B) and `.ccmram` (128 B) are dual-counted in Flash LMA AND discrete RAM/CCMRAM VMA!
        assert!(mem.load_segment_count >= 2);
        assert!(mem.has_discrete_ram_regions);
        assert_eq!(
            mem.ram_capacity_bytes, None,
            "discrete RAM must not fabricate single denominator"
        );
        assert_eq!(mem.static_stack_heap_bytes, 1024);
        assert!(mem.flash_used_bytes >= 256 + 48 + 128);
        assert!(mem.ram_used_bytes >= 256 + 48 + 128 + 1024);

        // Verify Top symbols include both `STT_OBJECT` and `STT_FUNC` with exact DWARF source files & lines!
        let fir = mem
            .top_symbols
            .iter()
            .find(|s| s.name == "g_fir_coeffs")
            .expect("g_fir_coeffs in top symbols");
        assert_eq!(fir.kind, ElfSymbolKind::Object);
        assert_eq!(fir.flash_bytes, 256);
        assert_eq!(fir.ram_bytes, 0);
        let fir_src = fir.source.as_ref().expect("g_fir_coeffs DWARF source");
        assert!(
            fir_src.path_exists,
            "path must exist for {tag}: {:?}",
            fir_src
        );
        assert_eq!(fir_src.line, Some(3), "g_fir_coeffs decl line for {tag}");

        let fn_sym = mem
            .top_symbols
            .iter()
            .find(|s| s.name == "dsp_filter_step")
            .expect("dsp_filter_step in top symbols");
        assert_eq!(fn_sym.kind, ElfSymbolKind::Function);
        let fn_src = fn_sym
            .source
            .as_ref()
            .expect("dsp_filter_step DWARF source");
        assert!(fn_src.path_exists);
        assert_eq!(fn_src.line, Some(10), "dsp_filter_step line for {tag}");

        // Exercise real `arm-none-eabi-gdb` MI3 offline against the snapshot ELF!
        verify_offline_gdb_mi_symbols_and_breakpoints(gdb, &ws_dir, &art.snapshot_elf_path).await;
    }

    // 2. Symbol-only ELF without `.debug_line` (simulating pure-symbol Release ELF/AXF):
    // allowed for Flash, explicitly blocked for source-level debugging with `MissingDebugLine`.
    let line_stripped_elf = build_dir.join("fw_no_line.elf");
    let status = Command::new(&objcopy)
        .arg("--remove-section=.debug_line")
        .arg(build_dir.join("fw_dwarf4.elf"))
        .arg(&line_stripped_elf)
        .status()
        .expect("run objcopy --remove-section=.debug_line");
    assert!(status.success());

    let no_line_art = store
        .capture_sync(ArtifactCaptureInput {
            target_identity: None,
            artifact_id: "art-no-line".into(),
            workspace_root: ws_dir.clone(),
            target_id: Some("fw_no_line".into()),
            target_name: Some("fw_no_line.elf".into()),
            configure_preset: "Release".into(),
            build_configuration: Some("Release".into()),
            toolchain_fingerprint: "arm-none-eabi-gcc".into(),
            configuration_digest: "rel".into(),
            build_directory: build_dir.clone(),
            original_elf_path: line_stripped_elf,
            build_started_at_ms: 900,
            build_finished_at_ms: 950,
            source_state: SourceStateSummary::default(),
            diagnostics: DiagnosticsSummary::default(),
            memory_layout: MemoryLayoutSpec::unknown(),
            raw_build_output: None,
            flash_image: None,
        })
        .unwrap();
    assert!(no_line_art.debug_info.has_debug_info);
    assert!(!no_line_art.debug_info.has_debug_line);
    assert!(!no_line_art.supports_full_source_debug());
    assert_eq!(
        no_line_art.debug_unavailable_reason(),
        Some(DebugUnavailableReason::MissingDebugLine)
    );

    // 3a. Same preset & target name, but effective configuration (`Debug` -> `Release` / `-Os`) or
    //     toolchain changes MUST NOT cross-compare against the old `Debug` baseline (`Item 7`).
    let elf_rel_same_name = build_dir.join("fw_dwarf4_rel_cfg.elf");
    compile_arm_elf(
        &gcc,
        &build_dir,
        &ld_path,
        &[&main_c, &dsp_c],
        &["-Os", "-gdwarf-4"],
        &elf_rel_same_name,
    );
    let art_diff_cfg = store
        .capture_sync(ArtifactCaptureInput {
            target_identity: None,
            artifact_id: "art-dwarf4-diff-cfg".into(),
            workspace_root: ws_dir.clone(),
            target_id: Some("target-dwarf4".into()),
            target_name: Some("fw_dwarf4.elf".into()),
            configure_preset: "Debug".into(),
            build_configuration: Some("Release".into()),
            toolchain_fingerprint: "arm-none-eabi-gcc".into(),
            configuration_digest: "cfg-release-Os".into(),
            build_directory: build_dir.clone(),
            original_elf_path: elf_rel_same_name.clone(),
            build_started_at_ms: 1000,
            build_finished_at_ms: 1020,
            source_state: SourceStateSummary::default(),
            diagnostics: DiagnosticsSummary::default(),
            memory_layout: MemoryLayoutSpec::stm32_known(64 * 1024, 20 * 1024),
            raw_build_output: None,
            flash_image: None,
        })
        .unwrap();
    assert!(
        art_diff_cfg.memory_usage.as_ref().unwrap().delta.is_none(),
        "same preset/target with changed effective configuration must not compare"
    );

    let art_diff_tc = store
        .capture_sync(ArtifactCaptureInput {
            target_identity: None,
            artifact_id: "art-dwarf4-diff-tc".into(),
            workspace_root: ws_dir.clone(),
            target_id: Some("target-dwarf4".into()),
            target_name: Some("fw_dwarf4.elf".into()),
            configure_preset: "Debug".into(),
            build_configuration: Some("Debug".into()),
            toolchain_fingerprint: "arm-none-eabi-gcc-switched".into(),
            configuration_digest: "cfg".into(),
            build_directory: build_dir.clone(),
            original_elf_path: elf_rel_same_name,
            build_started_at_ms: 1030,
            build_finished_at_ms: 1050,
            source_state: SourceStateSummary::default(),
            diagnostics: DiagnosticsSummary::default(),
            memory_layout: MemoryLayoutSpec::stm32_known(64 * 1024, 20 * 1024),
            raw_build_output: None,
            flash_image: None,
        })
        .unwrap();
    assert!(
        art_diff_tc.memory_usage.as_ref().unwrap().delta.is_none(),
        "same preset/target with changed toolchain must not compare"
    );

    // 3b. Same-target + same effective configuration + same toolchain rebuild:
    //     rebuild `fw_dwarf4.elf` with `g_rx_ring` grown from 256 -> 512 (+256 B RAM).
    let (_, main_c2, dsp_c2) = write_multi_region_project(&ws_dir, 512);
    let elf_v2 = build_dir.join("fw_dwarf4.elf");
    compile_arm_elf(
        &gcc,
        &build_dir,
        &ld_path,
        &[&main_c2, &dsp_c2],
        &["-gdwarf-4"],
        &elf_v2,
    );
    let art_v2 = store
        .capture_sync(ArtifactCaptureInput {
            target_identity: None,
            artifact_id: "art-dwarf4-v2".into(),
            workspace_root: ws_dir.clone(),
            target_id: Some("target-dwarf4".into()),
            target_name: Some("fw_dwarf4.elf".into()),
            configure_preset: "Debug".into(),
            build_configuration: Some("Debug".into()),
            toolchain_fingerprint: "arm-none-eabi-gcc".into(),
            configuration_digest: "cfg".into(),
            build_directory: build_dir.clone(),
            original_elf_path: elf_v2,
            build_started_at_ms: 1100,
            build_finished_at_ms: 1150,
            source_state: SourceStateSummary::default(),
            diagnostics: DiagnosticsSummary::default(),
            memory_layout: MemoryLayoutSpec::stm32_known(64 * 1024, 20 * 1024),
            raw_build_output: None,
            flash_image: None,
        })
        .unwrap();
    let delta = art_v2
        .memory_usage
        .as_ref()
        .and_then(|m| m.delta.as_ref())
        .expect("same-target delta");
    assert_eq!(delta.baseline_artifact_id, "art-dwarf4");
    assert_eq!(delta.ram_delta_bytes, 256);

    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
#[ignore = "requires Arm GCC, objcopy, CMake, Ninja and OpenOCD (offline Tcl only)"]
async fn d202_bound_bin_and_hex_flash_images_preserve_dual_pins_and_pair_with_gdb_symbols() {
    let report = host_tools().await;
    let (gcc, objcopy) = arm_compiler(&report);
    let cmake_exe = report
        .ready_tool_path(ToolKind::Cmake)
        .expect("CMake")
        .to_owned();
    report.ready_tool_path(ToolKind::Ninja).expect("Ninja");
    let openocd_exe = report.ready_tool_path(ToolKind::OpenOcd).expect("OpenOCD");

    let root = unique_temp_dir("绑定镜像");
    let ws_dir = root.join("ws");
    let build_dir = ws_dir.join("build");
    std::fs::create_dir_all(&build_dir).unwrap();
    let store = ArtifactStore::new(root.join("中文 缓存/产物库")).with_max_records(1);
    let flash_records = FlashRecordStore::new(root.join("flash_records"));
    let locks = DeviceLockRegistry::new();

    let (ld_path, main_c, dsp_c) = write_multi_region_project(&ws_dir, 128);
    let elf_path = build_dir.join("app.elf");
    compile_arm_elf(
        &gcc,
        &build_dir,
        &ld_path,
        &[&main_c, &dsp_c],
        &["-gdwarf-4"],
        &elf_path,
    );

    let bin_path = build_dir.join("app_signed.bin");
    let hex_path = build_dir.join("app_signed.hex");
    assert!(
        Command::new(&objcopy)
            .args(["-O", "binary"])
            .arg(&elf_path)
            .arg(&bin_path)
            .status()
            .unwrap()
            .success()
    );
    assert!(
        Command::new(&objcopy)
            .args(["-O", "ihex"])
            .arg(&elf_path)
            .arg(&hex_path)
            .status()
            .unwrap()
            .success()
    );

    // Prepend legal leading blank lines to `.hex` to prove explicit `0 ihex` prevents OpenOCD auto-probe
    // from mis-detecting leading whitespace as raw binary (`Item 3`).
    let raw_hex = std::fs::read(&hex_path).unwrap();
    let mut blank_prefixed_hex = b"\r\n   \r\n\n".to_vec();
    blank_prefixed_hex.extend_from_slice(&raw_hex);
    std::fs::write(&hex_path, &blank_prefixed_hex).unwrap();

    let bin_art = store
        .capture_sync(ArtifactCaptureInput {
            target_identity: None,
            artifact_id: "art-bin".into(),
            workspace_root: ws_dir.clone(),
            target_id: Some("app.elf".into()),
            target_name: Some("app.elf".into()),
            configure_preset: "Debug".into(),
            build_configuration: Some("Debug".into()),
            toolchain_fingerprint: "gcc".into(),
            configuration_digest: "cfg".into(),
            build_directory: build_dir.clone(),
            original_elf_path: elf_path.clone(),
            build_started_at_ms: 100,
            build_finished_at_ms: 200,
            source_state: SourceStateSummary::default(),
            diagnostics: DiagnosticsSummary::default(),
            memory_layout: MemoryLayoutSpec::stm32_known(64 * 1024, 20 * 1024),
            raw_build_output: None,
            flash_image: Some(FlashImageCaptureInput {
                original_image_path: bin_path.clone(),
                format: FlashImageFormat::RawBin,
                base_address: Some(0x0800_0000),
                updated_this_run: true,
            }),
        })
        .expect("capture ELF + RawBin");

    let dual_pin = store.pin_artifact(&bin_art);
    assert_eq!(dual_pin.pinned_hashes().len(), 2);

    // Capturing a newer HEX-bound record with `max_records = 1` must NOT prune `bin_art`'s `.bin` or `.elf` while `dual_pin` lives!
    let hex_art = store
        .capture_sync(ArtifactCaptureInput {
            target_identity: None,
            artifact_id: "art-hex".into(),
            workspace_root: ws_dir.clone(),
            target_id: Some("app.elf".into()),
            target_name: Some("app.elf".into()),
            configure_preset: "Debug".into(),
            build_configuration: Some("Debug".into()),
            toolchain_fingerprint: "gcc".into(),
            configuration_digest: "cfg".into(),
            build_directory: build_dir.clone(),
            original_elf_path: elf_path.clone(),
            build_started_at_ms: 300,
            build_finished_at_ms: 400,
            source_state: SourceStateSummary::default(),
            diagnostics: DiagnosticsSummary::default(),
            memory_layout: MemoryLayoutSpec::stm32_known(64 * 1024, 20 * 1024),
            raw_build_output: None,
            flash_image: Some(FlashImageCaptureInput {
                original_image_path: hex_path.clone(),
                format: FlashImageFormat::IntelHex,
                base_address: None,
                updated_this_run: true,
            }),
        })
        .expect("capture ELF + IntelHex");

    assert!(bin_art.symbol_elf_path().is_file());
    assert!(bin_art.write_image_path().is_file());
    assert_ne!(bin_art.symbol_elf_path(), bin_art.write_image_path());
    store.verify_snapshot_sync(&bin_art).unwrap();
    store.verify_snapshot_sync(&hex_art).unwrap();

    // Verify paired GDB symbol ELF + OpenOCD write/verify plan for both RawBin and IntelHex.
    let bin_dbg_plan = build_openocd_debug_flash_plan(&bin_art).unwrap();
    assert!(bin_dbg_plan.symbol_elf_path.ends_with(".elf"));
    assert!(bin_dbg_plan.write_image_path.ends_with(".bin"));
    assert!(
        bin_dbg_plan
            .monitor_write_command
            .as_deref()
            .unwrap()
            .contains("0x08000000 bin")
    );
    assert!(
        bin_dbg_plan
            .monitor_verify_command
            .contains("0x08000000 bin")
    );

    let hex_dbg_plan = build_openocd_debug_flash_plan(&hex_art).unwrap();
    assert!(hex_dbg_plan.symbol_elf_path.ends_with(".elf"));
    assert!(hex_dbg_plan.write_image_path.ends_with(".hex"));
    assert!(
        hex_dbg_plan
            .monitor_write_command
            .as_deref()
            .unwrap()
            .contains("0 ihex")
    );
    assert!(hex_dbg_plan.monitor_verify_command.contains("0 ihex"));

    let profile_for_plan = find_device_profile(VerifiedProfileIds::STM32F103_MD_STLINK).unwrap();
    let hex_flash_plan = pinara_core::build_openocd_flash_plan_for_artifact(
        &profile_for_plan,
        &ProbeSelector::any(ProbeKind::StLink),
        &hex_art,
        &FlashOptions::default(),
        &[],
    )
    .unwrap();
    assert!(
        hex_flash_plan
            .args
            .last()
            .unwrap()
            .ends_with("\"0 ihex\" verify reset exit"),
        "standalone flash must pass explicit `0 ihex`: {:?}",
        hex_flash_plan.args
    );

    // Zero-data EOF-only HEX must be rejected by capture before OpenOCD can ever run (`Item 3`).
    let eof_only_hex = build_dir.join("empty_eof.hex");
    std::fs::write(&eof_only_hex, b":00000001FF\r\n").unwrap();
    let eof_res = store.capture_sync(ArtifactCaptureInput {
        target_identity: None,
        artifact_id: "art-eof-hex".into(),
        workspace_root: ws_dir.clone(),
        target_id: Some("app.elf".into()),
        target_name: Some("app.elf".into()),
        configure_preset: "Debug".into(),
        build_configuration: Some("Debug".into()),
        toolchain_fingerprint: "gcc".into(),
        configuration_digest: "cfg".into(),
        build_directory: build_dir.clone(),
        original_elf_path: elf_path.clone(),
        build_started_at_ms: 410,
        build_finished_at_ms: 420,
        source_state: SourceStateSummary::default(),
        diagnostics: DiagnosticsSummary::default(),
        memory_layout: MemoryLayoutSpec::default(),
        raw_build_output: None,
        flash_image: Some(FlashImageCaptureInput {
            original_image_path: eof_only_hex,
            format: FlashImageFormat::IntelHex,
            base_address: None,
            updated_this_run: true,
        }),
    });
    assert!(eof_res.is_err(), "EOF-only HEX must fail preflight");

    // Mock OpenOCD process (test double strictly in `tests/`) confirms `run_openocd_flash_pipeline`
    // passes `<snapshot>.bin 0x08000000 verify reset exit` and records both symbol ELF & flashed BIN hashes!
    let scripts = root.join("scripts");
    std::fs::create_dir_all(scripts.join("target")).unwrap();
    std::fs::create_dir_all(scripts.join("interface")).unwrap();
    let mock_openocd = root.join("mock_openocd.cmd");
    let args_dump = root.join("openocd_args.txt");
    std::fs::write(
        &mock_openocd,
        format!(
            "@echo off\r\necho %* > \"{}\"\r\necho Info : STLINK V2J46S7 (API v2) VID:PID 0483:3748 1>&2\r\necho ** Programming Started ** 1>&2\r\necho ** Programming Finished ** 1>&2\r\necho ** Verify Started ** 1>&2\r\necho ** Verified OK ** 1>&2\r\necho ** Resetting Target ** 1>&2\r\nexit /b 0\r\n",
            args_dump.display()
        ),
    )
    .unwrap();

    let profile = find_device_profile(VerifiedProfileIds::STM32F103_MD_STLINK).unwrap();
    let outcome = run_openocd_flash_pipeline(
        FlashRequest {
            task_id: TaskId(77),
            workspace_id: WorkspaceId(1),
            workspace_epoch: WorkspaceEpoch(1),
            workspace_root: ws_dir.clone(),
            artifact: bin_art.clone(),
            openocd_executable: mock_openocd.clone(),
            extra_search_dirs: vec![scripts.clone()],
            profile: profile.clone(),
            probe_selector: ProbeSelector::any(ProbeKind::StLink),
            options: FlashOptions::default(),
        },
        &locks,
        Some(&store),
        Some(&flash_records),
        CancelToken::new(),
        None,
        None,
    )
    .await;

    assert_eq!(outcome.record.status, FlashStatus::Succeeded);
    assert_eq!(outcome.record.verify_outcome, FlashStepOutcome::Succeeded);
    assert_eq!(outcome.record.elf_sha256, bin_art.elf_sha256);
    assert_eq!(
        outcome.record.program_image_sha256.as_deref(),
        Some(sha256_hex(&std::fs::read(&bin_path).unwrap()).as_str())
    );
    assert_eq!(
        outcome.record.program_image_format,
        Some(FlashImageFormat::RawBin)
    );
    assert!(
        outcome
            .record
            .openocd_args
            .last()
            .unwrap()
            .contains("\"0x08000000 bin\" verify reset exit")
    );

    // Tampering with the bound `.bin` snapshot must immediately fail pre-flash integrity verification!
    std::fs::write(bin_art.write_image_path(), b"corrupted").unwrap();
    let bad_outcome = run_openocd_flash_pipeline(
        FlashRequest {
            task_id: TaskId(78),
            workspace_id: WorkspaceId(1),
            workspace_epoch: WorkspaceEpoch(1),
            workspace_root: ws_dir.clone(),
            artifact: bin_art.clone(),
            openocd_executable: mock_openocd,
            extra_search_dirs: vec![scripts],
            profile,
            probe_selector: ProbeSelector::any(ProbeKind::StLink),
            options: FlashOptions::default(),
        },
        &locks,
        Some(&store),
        None,
        CancelToken::new(),
        None,
        None,
    )
    .await;
    assert_eq!(bad_outcome.record.status, FlashStatus::Failed);

    drop(dual_pin);
    store.prune_sync().unwrap();
    assert!(!bin_art.write_image_path().exists());

    // 3-step CMake pipeline regression (`Item 2` & `Item 5`):
    //   Step 1: Build A links ELF_A and generates signed.bin -> Succeeded.
    //   Step 2: Build B links new ELF_B while signed.bin is NOT regenerated -> Failed (stale image).
    //   Step 3: No-change incremental retry (neither ELF_B nor signed.bin modified) -> MUST STILL FAIL!
    {
        use pinara_core::{BuildActionKind, BuildFailureKind, BuildStatus, ProjectFlashConfig};
        use pinara_engine::cmake::{
            BuildDirLockRegistry, CmakeBuildRequest, load_cmake_presets, run_cmake_build_pipeline,
        };
        use tokio::sync::mpsc;

        let cm_ws = root.join("cmake_3step");
        std::fs::create_dir_all(&cm_ws).unwrap();
        let fixture_src = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/projects/stm32f103_minimal_c");
        for entry in std::fs::read_dir(&fixture_src).unwrap().flatten() {
            if entry.file_type().unwrap().is_file() {
                std::fs::copy(entry.path(), cm_ws.join(entry.file_name())).unwrap();
            }
        }
        let base_cmakelists = std::fs::read_to_string(cm_ws.join("CMakeLists.txt")).unwrap();
        let objcopy_slash = objcopy.to_string_lossy().replace('\\', "/");
        let with_post_build = format!(
            "{base_cmakelists}\nadd_custom_command(TARGET pinara_f103_minimal.elf POST_BUILD COMMAND \"{objcopy_slash}\" -O binary pinara_f103_minimal.elf signed.bin WORKING_DIRECTORY \"${{CMAKE_CURRENT_BINARY_DIR}}\" VERBATIM)\n"
        );
        std::fs::write(cm_ws.join("CMakeLists.txt"), &with_post_build).unwrap();

        let catalog = load_cmake_presets(&cm_ws).await.unwrap();
        let preset = catalog
            .configure_presets
            .into_iter()
            .find(|p| p.name == "Debug")
            .unwrap();
        let cm_store = ArtifactStore::new(root.join("cmake_3step_store"));
        let cm_locks = BuildDirLockRegistry::new();
        let flash_cfg = Some(ProjectFlashConfig {
            image_path: Some("signed.bin".into()),
            image_format: Some(FlashImageFormat::RawBin),
            image_base_address: Some(0x0800_0000),
            ..ProjectFlashConfig::default()
        });

        let run_step = |task_no: u64, cancel_tok: CancelToken| {
            let mut req = CmakeBuildRequest::new(
                TaskId(task_no),
                WorkspaceId(9),
                WorkspaceEpoch(1),
                BuildActionKind::Build,
                cmake_exe.clone(),
                cm_ws.clone(),
                preset.clone(),
            );
            req.artifact_store = Some(cm_store.clone());
            req.flash_config = flash_cfg.clone();
            let locks_c = cm_locks.clone();
            async move {
                let (ev_tx, _ev_rx) = mpsc::unbounded_channel();
                let (log_tx, _log_rx) = mpsc::channel(32);
                run_cmake_build_pipeline(req, locks_c, cancel_tok, ev_tx, log_tx).await
            }
        };

        // Step 1: Build A succeeds and pairs (ELF_A, BIN_A).
        let step1 = run_step(1, CancelToken::new()).await;
        assert_eq!(
            step1.summary.status,
            BuildStatus::Succeeded,
            "{:?}",
            step1.summary
        );
        let art_step1 = step1.summary.artifact.expect("Step 1 paired artifact");
        assert_eq!(cm_store.list_records_sync().len(), 1);

        // Step 2: Remove POST_BUILD signing step and change `main.c` so ELF_B relinks while `signed.bin` stays BIN_A!
        std::fs::write(cm_ws.join("CMakeLists.txt"), &base_cmakelists).unwrap();
        let orig_main = std::fs::read_to_string(cm_ws.join("main.c")).unwrap();
        std::fs::write(
            cm_ws.join("main.c"),
            format!("{orig_main}\nvolatile unsigned int g_step2_marker = 0x12345678u;\n"),
        )
        .unwrap();
        let step2 = run_step(2, CancelToken::new()).await;
        assert!(
            matches!(
                step2.summary.status,
                BuildStatus::Failed {
                    kind: BuildFailureKind::ArtifactVerificationFailed,
                    ..
                }
            ),
            "Step 2 must fail because signed.bin was not updated: {:?}",
            step2.summary.status
        );
        assert_eq!(cm_store.list_records_sync().len(), 1);

        // Step 3: No-change incremental retry (neither ELF_B nor BIN_A updated on disk): MUST STILL FAIL!
        let step3 = run_step(3, CancelToken::new()).await;
        assert!(
            matches!(
                step3.summary.status,
                BuildStatus::Failed {
                    kind: BuildFailureKind::ArtifactSnapshotFailed
                        | BuildFailureKind::ArtifactVerificationFailed,
                    ..
                }
            ),
            "Step 3 no-change retry must refuse pairing ELF_B with stale BIN_A: {:?}",
            step3.summary.status
        );
        assert_eq!(
            cm_store.list_records_sync().len(),
            1,
            "Step 3 must not commit any record pairing ELF_B with BIN_A"
        );
        assert_eq!(
            cm_store.list_records_sync()[0].artifact_id,
            art_step1.artifact_id
        );
    }

    // Real offline `openocd.exe` Tcl `proc program` verification (`Item 3`, zero USB/board access):
    // proves `program "<snapshot>.hex" "0 ihex" verify reset exit` forwards `off=0` and `type=ihex`
    // to both `flash write_image erase` and `verify_image`!
    {
        let program_cmd = hex_flash_plan.args.last().unwrap();
        let out = Command::new(openocd_exe)
            .args([
                "-c",
                "proc init {} {}; proc reset {args} {}; proc poll {args} {}; proc flash {sub erase file off type} { echo \"PINARA_FLASH_CALL=<$sub|$erase|$off|$type>\" }; proc verify_image {file off type} { echo \"PINARA_VERIFY_CALL=<$off|$type>\" }",
                "-c",
                program_cmd,
            ])
            .output()
            .expect("invoke real openocd offline Tcl check");
        let combined = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            out.status.success(),
            "OpenOCD Tcl check failed:\n{combined}"
        );
        assert!(
            combined.contains("PINARA_FLASH_CALL=<write_image|erase|0|ihex>"),
            "missing explicit ihex write call:\n{combined}"
        );
        assert!(
            combined.contains("PINARA_VERIFY_CALL=<0|ihex>"),
            "missing explicit ihex verify call:\n{combined}"
        );
    }

    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
#[ignore = "requires CMake, Ninja, Arm GCC/GDB, GNU Make and Keil UV4 with AC5/AC6"]
async fn a2_d202_five_real_reference_firmwares_and_chinese_cache_gdb_mi3() {
    let report = host_tools().await;
    let cmake = report.ready_tool_path(ToolKind::Cmake).expect("CMake");
    let ninja = report.ready_tool_path(ToolKind::Ninja).expect("Ninja");
    let gcc = report.ready_tool_path(ToolKind::ArmGcc).expect("Arm GCC");
    let gdb = report.ready_tool_path(ToolKind::ArmGdb).expect("Arm GDB");
    let make_exe = report
        .ready_host_tool_path(HostToolKind::GnuMake)
        .expect("GNU Make");
    let uv4_exe = report
        .ready_host_tool_path(HostToolKind::KeilUv4)
        .expect("Keil UV4");

    let repo_root = normalize_lexical_path(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."));
    let gcc_bin = gcc.parent().unwrap();
    let mut path_dirs = vec![
        gcc_bin.to_path_buf(),
        ninja.parent().unwrap().to_path_buf(),
        cmake.parent().unwrap().to_path_buf(),
    ];
    if let Some(cur_path) = std::env::var_os("PATH") {
        path_dirs.extend(std::env::split_paths(&cur_path));
    }
    let joined_path = std::env::join_paths(path_dirs).unwrap();

    // 1a. Rebuild CMake + Arm GCC fixture (`stm32f103_minimal_c`, Debug)
    let cmake_proj = repo_root.join("fixtures/projects/stm32f103_minimal_c");
    assert!(
        Command::new(cmake)
            .current_dir(&cmake_proj)
            .env("PATH", &joined_path)
            .args(["--preset", "Debug"])
            .status()
            .unwrap()
            .success()
    );
    assert!(
        Command::new(cmake)
            .current_dir(&cmake_proj)
            .env("PATH", &joined_path)
            .args(["--build", "--preset", "Debug", "--clean-first"])
            .status()
            .unwrap()
            .success()
    );

    // 1b. Rebuild CubeMX-style Make + Arm GCC fixture (`stm32f103_makefile_c`)
    let make_proj = repo_root.join("fixtures/projects/stm32f103_makefile_c");
    let gcc_bin_slash = gcc_bin.to_string_lossy().replace('\\', "/");
    assert!(
        Command::new(make_exe)
            .current_dir(&make_proj)
            .arg("clean")
            .status()
            .unwrap()
            .success()
    );
    assert!(
        Command::new(make_exe)
            .current_dir(&make_proj)
            .args(["-j2", &format!("GCC_PATH={gcc_bin_slash}")])
            .status()
            .unwrap()
            .success()
    );

    // 2/3/4. Rebuild Keil UV4 AC5_Debug, AC6_Debug, AC6_CustomSCT (`stm32f103_keil_c`)
    let keil_proj = repo_root.join("fixtures/projects/stm32f103_keil_c");
    let uvprojx = keil_proj.join("pinara_f103_keil.uvprojx");
    for (target, sub) in [
        ("AC5_Debug", "ac5_debug"),
        ("AC6_Debug", "ac6_debug"),
        ("AC6_CustomSCT", "ac6_custom_sct"),
    ] {
        let out_dir = keil_proj.join("build").join(sub);
        let _ = std::fs::remove_dir_all(&out_dir);
        std::fs::create_dir_all(&out_dir).unwrap();
        let log_path = out_dir.join("uv4_build.log");
        let _ = std::fs::remove_file(&log_path);
        let status = Command::new(uv4_exe)
            .current_dir(&keil_proj)
            .args(["-b", uvprojx.to_str().unwrap(), "-t", target, "-j0", "-o"])
            .arg(&log_path)
            .status()
            .expect("invoke UV4.exe -b");
        assert!(
            matches!(status.code(), Some(0 | 1)),
            "UV4 -b {target} failed with {status}"
        );
    }

    let read_program_size_lines = |log_path: &Path| -> String {
        let bytes = std::fs::read(log_path).expect("read uv4_build.log");
        String::from_utf8_lossy(&bytes)
            .lines()
            .filter(|l| l.contains("Program Size:") || l.contains("Error(s),"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let read_keil_compiler_fingerprint = |log_path: &Path| -> String {
        let bytes = std::fs::read(log_path).expect("read uv4_build.log");
        let banner = String::from_utf8_lossy(&bytes)
            .lines()
            .find(|l| l.contains("Toolchain:") || l.contains("C Compiler:"))
            .unwrap_or("keil-mdk")
            .trim()
            .to_owned();
        sha256_hex(banner.as_bytes())
    };
    let gcc_ver_out = Command::new(gcc).arg("--version").output().unwrap();
    let gcc_tc_fp = sha256_hex(&gcc_ver_out.stdout);
    let cmake_cfg_digest =
        sha256_hex(&std::fs::read(cmake_proj.join("build/Debug/CMakeCache.txt")).unwrap());
    let make_cfg_digest = sha256_hex(&std::fs::read(make_proj.join("Makefile")).unwrap());
    let uvprojx_bytes = std::fs::read(&uvprojx).unwrap();
    let custom_sct_bytes = std::fs::read(keil_proj.join("Linker/stm32f103_custom.sct")).unwrap();

    // Place ArtifactStore under a realistic Chinese + space Windows user cache path!
    let temp_root = unique_temp_dir("five-fixtures");
    let store = ArtifactStore::new(temp_root.join("中文 用户名 缓存/Pinara 状态库"));
    let f103_layout = MemoryLayoutSpec::stm32_known(64 * 1024, 20 * 1024);

    #[allow(clippy::too_many_arguments)]
    let capture = |id: &str,
                   ws: &Path,
                   build_dir: &Path,
                   elf: &Path,
                   preset: &str,
                   build_cfg: &str,
                   target_name: &str,
                   tc_fp: &str,
                   cfg_digest: &str,
                   ts: u64,
                   raw_log: Option<String>,
                   flash_img: Option<FlashImageCaptureInput>| {
        store
            .capture_sync(ArtifactCaptureInput {
                target_identity: None,
                artifact_id: id.into(),
                workspace_root: ws.to_path_buf(),
                target_id: Some(target_name.into()),
                target_name: Some(target_name.into()),
                configure_preset: preset.into(),
                build_configuration: Some(build_cfg.into()),
                toolchain_fingerprint: tc_fp.into(),
                configuration_digest: cfg_digest.into(),
                build_directory: build_dir.to_path_buf(),
                original_elf_path: elf.to_path_buf(),
                build_started_at_ms: ts,
                build_finished_at_ms: ts + 10,
                source_state: SourceStateSummary::default(),
                diagnostics: DiagnosticsSummary::default(),
                memory_layout: f103_layout.clone(),
                raw_build_output: raw_log,
                flash_image: flash_img,
            })
            .unwrap_or_else(|e| panic!("capture {id} failed: {e}"))
    };

    let art_cmake = capture(
        "art-1a-cmake-gcc",
        &cmake_proj,
        &cmake_proj.join("build/Debug"),
        &cmake_proj.join("build/Debug/pinara_f103_minimal.elf"),
        "Debug",
        "Debug",
        "pinara_f103_minimal.elf",
        &gcc_tc_fp,
        &cmake_cfg_digest,
        100,
        None,
        None,
    );
    let art_make = capture(
        "art-1b-make-gcc",
        &make_proj,
        &make_proj.join("build"),
        &make_proj.join("build/pinara_f103_makefile.elf"),
        "Makefile",
        "all",
        "pinara_f103_makefile.elf",
        &gcc_tc_fp,
        &make_cfg_digest,
        200,
        None,
        Some(FlashImageCaptureInput {
            original_image_path: make_proj.join("build/pinara_f103_makefile.hex"),
            format: FlashImageFormat::IntelHex,
            base_address: None,
            updated_this_run: true,
        }),
    );
    let ac5_fp = read_keil_compiler_fingerprint(&keil_proj.join("build/ac5_debug/uv4_build.log"));
    let ac6_fp = read_keil_compiler_fingerprint(&keil_proj.join("build/ac6_debug/uv4_build.log"));
    let ac5_cfg_digest = sha256_hex(&[&uvprojx_bytes[..], b"::AC5_Debug"].concat());
    let ac6_cfg_digest = sha256_hex(&[&uvprojx_bytes[..], b"::AC6_Debug"].concat());
    let sct_cfg_digest = sha256_hex(
        &[
            &uvprojx_bytes[..],
            b"::AC6_CustomSCT::",
            &custom_sct_bytes[..],
        ]
        .concat(),
    );

    let art_ac5 = capture(
        "art-2-keil-ac5",
        &keil_proj,
        &keil_proj.join("build/ac5_debug"),
        &keil_proj.join("build/ac5_debug/pinara_f103_ac5.axf"),
        "Keil_UV4",
        "AC5_Debug",
        "AC5_Debug",
        &ac5_fp,
        &ac5_cfg_digest,
        300,
        Some(read_program_size_lines(
            &keil_proj.join("build/ac5_debug/uv4_build.log"),
        )),
        None,
    );
    // Capture `AC6_Debug` and `AC6_CustomSCT` with their TRUE distinct Keil Target & scatter configuration identities!
    let art_ac6 = capture(
        "art-3-keil-ac6",
        &keil_proj,
        &keil_proj.join("build/ac6_debug"),
        &keil_proj.join("build/ac6_debug/pinara_f103_ac6.axf"),
        "Keil_UV4",
        "AC6_Debug",
        "AC6_Debug",
        &ac6_fp,
        &ac6_cfg_digest,
        400,
        Some(read_program_size_lines(
            &keil_proj.join("build/ac6_debug/uv4_build.log"),
        )),
        None,
    );
    let art_sct = capture(
        "art-4-keil-sct",
        &keil_proj,
        &keil_proj.join("build/ac6_custom_sct"),
        &keil_proj.join("build/ac6_custom_sct/pinara_f103_custom_sct.axf"),
        "Keil_UV4",
        "AC6_CustomSCT",
        "AC6_CustomSCT",
        &ac6_fp,
        &sct_cfg_digest,
        500,
        Some(read_program_size_lines(
            &keil_proj.join("build/ac6_custom_sct/uv4_build.log"),
        )),
        None,
    );

    let assert_sym_line =
        |art: &pinara_core::BuildArtifact, sym_name: &str, expected_suffix: &str, line: u32| {
            let mem = art.memory_usage.as_ref().unwrap();
            let sym = mem
                .top_symbols
                .iter()
                .find(|s| s.name == sym_name)
                .unwrap_or_else(|| {
                    panic!(
                        "missing symbol {sym_name} in {}: {:?}",
                        art.artifact_id, mem.top_symbols
                    )
                });
            let src = sym.source.as_ref().unwrap_or_else(|| {
                panic!(
                    "missing source location on {sym_name} in {}",
                    art.artifact_id
                )
            });
            assert!(
                src.path_exists,
                "expected existing file for {sym_name} in {}: {src:?}",
                art.artifact_id
            );
            let norm = src.file.to_string_lossy().replace('\\', "/");
            assert!(
                norm.ends_with(expected_suffix),
                "expected {sym_name} path {norm} to end with {expected_suffix}"
            );
            assert_eq!(
                src.line,
                Some(line),
                "unexpected line for {sym_name} in {}",
                art.artifact_id
            );
        };

    // Reconcile all 5 real artifacts' PT_LOAD, Flash/RAM, armlink Program Size, DWARF version, Top symbols & delta!
    for (art, segs, flash, ram, dwarf_ver, armlink_expected) in [
        (&art_cmake, 2u32, 320u64, 12u64, 5u8, None),
        (&art_make, 2, 320, 12, 5, None),
        (&art_ac5, 1, 260, 12, 3, Some((192u64, 64u64, 4u64, 8u64))),
        (&art_ac6, 1, 368, 12, 4, Some((300, 64, 4, 8))),
        (&art_sct, 2, 460, 20, 4, Some((384, 68, 8, 12))),
    ] {
        assert!(art.supports_full_source_debug(), "{}", art.artifact_id);
        assert_eq!(art.debug_info.dwarf_versions, vec![dwarf_ver]);
        let mem = art.memory_usage.as_ref().unwrap();
        assert_eq!(mem.load_segment_count, segs, "{}", art.artifact_id);
        assert_eq!(mem.flash_used_bytes, flash, "{}", art.artifact_id);
        assert_eq!(mem.ram_used_bytes, ram, "{}", art.artifact_id);
        assert_eq!(mem.flash_capacity_bytes, Some(64 * 1024));
        assert_eq!(mem.ram_capacity_bytes, Some(20 * 1024));
        if let Some((c, ro, rw, zi)) = armlink_expected {
            let ps = mem.armlink_program_size.expect("armlink Program Size");
            assert_eq!(
                (ps.code, ps.ro_data, ps.rw_data, ps.zi_data),
                (c, ro, rw, zi)
            );
            assert_eq!(ps.approx_flash_bytes(), flash);
            assert_eq!(ps.ram_bytes(), ram);
        }
    }

    assert!(art_make.has_separate_flash_image());
    assert_sym_line(&art_cmake, "main", "stm32f103_minimal_c/main.c", 22);
    assert_sym_line(
        &art_cmake,
        "pinara_accumulate",
        "stm32f103_minimal_c/main.c",
        17,
    );
    assert_sym_line(&art_cmake, "g_boot_magic", "stm32f103_minimal_c/main.c", 5);
    assert_sym_line(&art_make, "main", "Core/Src/main.c", 22);
    assert_sym_line(&art_make, "g_boot_magic", "Core/Src/main.c", 5);

    // Keil AC5 (`armcc 5.06` DWARF v3) functions AND CU-scoped global objects
    assert_sym_line(
        &art_ac5,
        "g_isr_vector",
        "Core/Src/startup_stm32f103_keil.c",
        83,
    );
    assert_sym_line(&art_ac5, "main", "Core/Src/main.c", 31);
    assert_sym_line(&art_ac5, "pinara_accumulate", "Core/Src/main.c", 26);
    assert_sym_line(&art_ac5, "g_boot_magic", "Core/Src/main.c", 4);
    assert_sym_line(&art_ac5, "g_tick_count", "Core/Src/main.c", 5);
    assert_sym_line(&art_ac5, "g_last_sum", "Core/Src/main.c", 6);

    // Keil AC6 (`armclang 6.24` DWARF v4) & multi-load-region custom `.sct` + same-target delta
    assert_sym_line(
        &art_ac6,
        "g_isr_vector",
        "Core/Src/startup_stm32f103_keil.c",
        83,
    );
    assert_sym_line(&art_ac6, "main", "Core/Src/main.c", 31);
    assert_sym_line(&art_ac6, "g_boot_magic", "Core/Src/main.c", 4);
    assert_sym_line(&art_sct, "g_sct_banner_word", "Core/Src/main.c", 10);
    assert_sym_line(&art_sct, "g_fast_step_seed", "Core/Src/main.c", 13);
    assert_sym_line(&art_sct, "g_fast_loop_hits", "Core/Src/main.c", 16);
    // Distinct Keil targets `AC6_Debug` and `AC6_CustomSCT` must NOT cross-compare (`Item 7`).
    assert!(
        art_sct.memory_usage.as_ref().unwrap().delta.is_none(),
        "distinct Keil targets AC6_Debug and AC6_CustomSCT must not cross-compare"
    );

    // Same-configuration real Keil `UV4 -b -t AC6_CustomSCT` rebuild in an isolated temp copy (`Item 7`):
    // growing `g_fast_loop_hits` from `uint32_t` (4 B) to `uint32_t[9]` (36 B) in `.bss.pinara_fast`
    // under the exact same target/configuration/toolchain MUST compare (`+32 B` RAM, `0 B` Flash)!
    {
        fn copy_dir_recursive(src: &Path, dst: &Path) {
            std::fs::create_dir_all(dst).unwrap();
            for entry in std::fs::read_dir(src).unwrap().flatten() {
                let ft = entry.file_type().unwrap();
                let name = entry.file_name();
                if name == "build" || name == "Objects" || name == "Listings" {
                    continue;
                }
                let to = dst.join(&name);
                if ft.is_dir() {
                    copy_dir_recursive(&entry.path(), &to);
                } else if ft.is_file() {
                    std::fs::copy(entry.path(), &to).unwrap();
                }
            }
        }
        let keil_copy = temp_root.join("keil_sct_rebuild");
        copy_dir_recursive(&keil_proj, &keil_copy);
        let copy_uvprojx = keil_copy.join("pinara_f103_keil.uvprojx");
        let copy_out = keil_copy.join("build/ac6_custom_sct");
        std::fs::create_dir_all(&copy_out).unwrap();
        let copy_log1 = copy_out.join("uv4_1.log");
        let st1 = Command::new(uv4_exe)
            .current_dir(&keil_copy)
            .args([
                "-b",
                copy_uvprojx.to_str().unwrap(),
                "-t",
                "AC6_CustomSCT",
                "-j0",
                "-o",
            ])
            .arg(&copy_log1)
            .status()
            .unwrap();
        assert!(matches!(st1.code(), Some(0 | 1)));
        let sct_base = capture(
            "art-5a-keil-sct-base",
            &keil_copy,
            &copy_out,
            &copy_out.join("pinara_f103_custom_sct.axf"),
            "Keil_UV4",
            "AC6_CustomSCT",
            "AC6_CustomSCT",
            &ac6_fp,
            &sct_cfg_digest,
            600,
            Some(read_program_size_lines(&copy_log1)),
            None,
        );
        assert!(sct_base.memory_usage.as_ref().unwrap().delta.is_none());

        let copy_main_path = keil_copy.join("Core/Src/main.c");
        let orig_keil_main = std::fs::read_to_string(&copy_main_path).unwrap();
        let edited_keil_main = orig_keil_main
            .replace(
                "volatile uint32_t g_fast_loop_hits;",
                "volatile uint32_t g_fast_loop_hits[9];",
            )
            .replace("g_fast_loop_hits +=", "g_fast_loop_hits[0] +=");
        std::fs::write(&copy_main_path, edited_keil_main).unwrap();

        let copy_log2 = copy_out.join("uv4_2.log");
        // UV4 can miss a same-second source edit in an incremental build.
        let st2 = Command::new(uv4_exe)
            .current_dir(&keil_copy)
            .args([
                "-r",
                copy_uvprojx.to_str().unwrap(),
                "-t",
                "AC6_CustomSCT",
                "-j0",
                "-o",
            ])
            .arg(&copy_log2)
            .status()
            .unwrap();
        assert!(matches!(st2.code(), Some(0 | 1)));
        let sct_rebuilt = capture(
            "art-5b-keil-sct-rebuilt",
            &keil_copy,
            &copy_out,
            &copy_out.join("pinara_f103_custom_sct.axf"),
            "Keil_UV4",
            "AC6_CustomSCT",
            "AC6_CustomSCT",
            &ac6_fp,
            &sct_cfg_digest,
            700,
            Some(read_program_size_lines(&copy_log2)),
            None,
        );
        let keil_delta = sct_rebuilt
            .memory_usage
            .as_ref()
            .and_then(|m| m.delta.as_ref())
            .expect("same-target same-config Keil CustomSCT delta");
        assert_eq!(keil_delta.baseline_artifact_id, "art-5a-keil-sct-base");
        assert_eq!(keil_delta.ram_delta_bytes, 32);
    }

    // Lock down `AC6_CustomSCT` (`Item 1`):
    // - Two ELF32 `PT_LOAD` load regions in Flash: `0x0800_0000..0x0800_0044` and `0x0800_0400..0x0800_0588`
    //   (where the 8 B RW initializers for `RW_IRAM1` at VMA `0x2000_0000` and `RW_IRAM_FAST` at VMA `0x2000_4000`
    //   reside in Flash at `0x0800_0580..0x0800_0588`, NOT in SRAM!).
    // - Both standalone Flash (`program ... "0 elf"`) and Debug Launch (`monitor flash write_image erase ... 0 elf`
    //   + `monitor verify_image ... 0 elf`) route unbound `.axf` through OpenOCD `PT_LOAD` while GDB loads symbols.
    {
        let sct_bytes = std::fs::read(&art_sct.snapshot_elf_path).unwrap();
        let e_phoff = u32::from_le_bytes(sct_bytes[0x1C..0x20].try_into().unwrap()) as usize;
        let e_phentsize = u16::from_le_bytes(sct_bytes[0x2A..0x2C].try_into().unwrap()) as usize;
        let e_phnum = u16::from_le_bytes(sct_bytes[0x2C..0x2E].try_into().unwrap()) as usize;
        let mut pt_loads = Vec::new();
        for i in 0..e_phnum {
            let off = e_phoff + i * e_phentsize;
            let p_type = u32::from_le_bytes(sct_bytes[off..off + 4].try_into().unwrap());
            if p_type == 1 {
                let p_offset = u32::from_le_bytes(sct_bytes[off + 4..off + 8].try_into().unwrap());
                let p_paddr = u32::from_le_bytes(sct_bytes[off + 12..off + 16].try_into().unwrap());
                let p_filesz =
                    u32::from_le_bytes(sct_bytes[off + 16..off + 20].try_into().unwrap());
                pt_loads.push((p_offset, p_paddr, p_filesz));
            }
        }
        assert_eq!(pt_loads.len(), 2);
        assert_eq!(pt_loads[0].1, 0x0800_0000);
        assert_eq!(pt_loads[0].2, 0x0000_0044);
        assert_eq!(pt_loads[1].1, 0x0800_0400);
        assert_eq!(pt_loads[1].2, 0x0000_0188);

        let sct_sec = &art_sct.memory_usage.as_ref().unwrap().sections;
        let rw1 = sct_sec
            .iter()
            .find(|s| s.name == "RW_IRAM1" && s.flash_bytes > 0)
            .expect("RW_IRAM1 initializer section");
        let rw_fast = sct_sec
            .iter()
            .find(|s| s.name == "RW_IRAM_FAST" && s.flash_bytes > 0)
            .expect("RW_IRAM_FAST initializer section");
        assert_eq!(
            (rw1.vma, rw1.lma, rw1.flash_bytes),
            (0x2000_0000, Some(0x0800_0580), 4)
        );
        assert_eq!(
            (rw_fast.vma, rw_fast.lma, rw_fast.flash_bytes),
            (0x2000_4000, Some(0x0800_0584), 4)
        );

        let sct_cwd = art_sct.snapshot_elf_path.parent().unwrap();
        let dbg_plan = build_openocd_debug_flash_plan_in_dir(&art_sct, Some(sct_cwd)).unwrap();
        assert_eq!(
            dbg_plan.monitor_write_command.as_deref(),
            Some(
                format!(
                    "flash write_image erase \"{}\" 0 elf",
                    dbg_plan.symbol_elf_path
                )
                .as_str()
            ),
            "unbound Keil AXF debug launch must write via OpenOCD `0 elf`, never GDB `-target-download`"
        );
        assert_eq!(
            dbg_plan.monitor_verify_command,
            format!("verify_image \"{}\" 0 elf", dbg_plan.symbol_elf_path)
        );
        let profile = find_device_profile(VerifiedProfileIds::STM32F103_MD_STLINK).unwrap();
        let flash_plan = pinara_core::build_openocd_flash_plan_for_artifact(
            &profile,
            &ProbeSelector::any(ProbeKind::StLink),
            &art_sct,
            &FlashOptions::default(),
            &[],
        )
        .unwrap();
        assert!(
            flash_plan
                .args
                .last()
                .unwrap()
                .ends_with("\"0 elf\" verify reset exit")
        );
    }

    // Verify real `arm-none-eabi-gdb --interpreter=mi3` loads all 5 snapshots from the Chinese+space ArtifactStore
    // via `DebugSession`'s normal `cwd`-relative plan (`build_openocd_debug_flash_plan_in_dir`) AND resolves `main`!
    for (art, expected_bp_line) in [
        (&art_cmake, b"23".as_slice()),
        (&art_make, b"29".as_slice()),
        (&art_ac5, b"42".as_slice()),
        (&art_ac6, b"42".as_slice()),
        (&art_sct, b"40".as_slice()),
    ] {
        let gdb_cwd = art.snapshot_elf_path.parent().unwrap();
        assert!(
            !gdb_cwd.to_string_lossy().is_ascii(),
            "cache path must be non-ASCII"
        );
        let plan = build_openocd_debug_flash_plan_in_dir(art, Some(gdb_cwd)).unwrap();
        assert!(
            plan.symbol_elf_path.is_ascii() && !plan.symbol_elf_path.contains('/'),
            "expected cwd-relative ASCII snapshot filename, got {}",
            plan.symbol_elf_path
        );

        let mut child = tokio::process::Command::new(gdb)
            .current_dir(gdb_cwd)
            .args([
                "--nx",
                "--quiet",
                "--interpreter=mi3",
                "-iex",
                "set auto-load off",
            ])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .expect("spawn arm-none-eabi-gdb");
        let mut stdin = child.stdin.take().unwrap();
        let mut stdout = child.stdout.take().unwrap();
        let mut decoder = MiDecoder::default();
        let mut commands = MiCommands::default();

        let sym_arg = encode_mi_host_path_arg(Path::new(&plan.symbol_elf_path), None);
        for (op, args, expected_class, check_line) in [
            (
                "-file-exec-and-symbols",
                vec![sym_arg.as_slice()],
                "done",
                None,
            ),
            (
                "-break-insert",
                vec![b"-d".as_slice(), b"main".as_slice()],
                "done",
                Some(expected_bp_line),
            ),
            ("-gdb-exit", vec![], "exit", None),
        ] {
            let issued = commands
                .issue_bytes(
                    op,
                    &args,
                    std::time::Instant::now() + std::time::Duration::from_secs(10),
                )
                .unwrap();
            stdin.write_all(&issued.line).await.unwrap();
            stdin.flush().await.unwrap();
            let mut delivered = false;
            let mut buf = [0u8; 4096];
            while !delivered {
                let n = stdout.read(&mut buf).await.unwrap();
                assert!(n > 0);
                let mut batch = Vec::new();
                decoder.push(&buf[..n], |rec| batch.push(rec.unwrap()));
                for rec in batch {
                    if commands.route(rec, std::time::Instant::now()).is_none() {
                        delivered = true;
                    }
                }
            }
            let res = issued.response().await.unwrap();
            assert_eq!(res.class, expected_class, "{}: {res:?}", art.artifact_id);
            if let Some(exp_line) = check_line {
                let Some(MiValue::Tuple(bkpt)) = mi_field(&res.fields, "bkpt") else {
                    panic!("missing bkpt on {}", art.artifact_id);
                };
                assert_eq!(
                    mi_field(bkpt, "line"),
                    Some(&MiValue::Const(exp_line.to_vec())),
                    "unexpected main breakpoint line for {}",
                    art.artifact_id
                );
            }
        }
        let _ = child.wait().await;
    }

    let _ = std::fs::remove_dir_all(&temp_root);
}
