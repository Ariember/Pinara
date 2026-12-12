//! End-to-end real-board GPUI workbench acceptance tests for the v0.2 top-bar single-click
//! workflow pipeline (`Build` / `Flash & Run` / `Debug`) across all five reference firmwares:
//!
//! 1. **CMake + Ninja + Arm GCC** (`fixtures/projects/stm32f103_minimal_c`, preset `Debug`)
//! 2. **CubeMX-style GNU Make + Arm GCC** (`fixtures/projects/stm32f103_makefile_c`, goal `all`)
//! 3. **Keil MDK `UV4.exe -b` AC5** (`fixtures/projects/stm32f103_keil_c`, target `AC5_Debug`)
//! 4. **Keil MDK `UV4.exe -b` AC6** (`fixtures/projects/stm32f103_keil_c`, target `AC6_Debug`)
//! 5. **Keil MDK `UV4.exe -b` AC6 Custom Scatter** (`fixtures/projects/stm32f103_keil_c`,
//!    target `AC6_CustomSCT` with `Linker/stm32f103_custom.sct` dual `PT_LOAD` & 8-byte RW tail)
//!
//! All tests are `#[ignore]`d by default so normal offline CI / `cargo test --workspace --locked`
//! never touches physical hardware. Run the full real-board suite sequentially via:
//!
//! ```powershell
//! $env:CARGO_BUILD_JOBS = '2'
//! cargo test --locked -p pinara v02_board_ -- --ignored --nocapture --test-threads=1
//! ```
//!
//! Design invariants (`AGENTS.md` & `docs/archive/Pinara_Development_Plan_v0.2.md` §5.2, §5.4, §7):
//! - Operates strictly on isolated temporary copies of `fixtures/projects/*` (`unique_test_dir`);
//! - Drives builds, flashing, and debug launches **exclusively** through Pinara's real top-bar UI
//!   buttons (`btn-toolbar-flash-run` / `btn-toolbar-debug-run` / `btn-toolbar-build`), never
//!   substituting raw OpenOCD / GDB manual programming to mask UI or engine bugs;
//! - Uses a strictly read-only, non-halting OpenOCD SWD AHB-AP observer **only after** workbench
//!   operations release `DeviceLockRegistry` to verify every ELF/AXF `PT_LOAD` raw Flash byte range
//!   (including `armlink` scatter RW initializer tail bytes) and live SRAM execution counters;
//! - Preserves exact specification assertions so pre-integration engine gaps fail with forensic
//!   on-chip evidence rather than silent skips, and automatically restores the default
//!   `stm32f103_minimal_c` heartbeat in `v02_board_07_*`.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, MutexGuard};

use gpui_kit::{Entity, TestAppContext, VisualTestContext};
use pinara_core::{
    BuildArtifact, BuildFailureKind, BuildProviderKind, BuildStatus, BuildTargetIdentity,
    ColumnUnit, FilePathKey, FlashStepOutcome, ToolKind, WorkflowAbortReason, WorkflowIntent,
    WorkflowProviderKind, find_device_profile,
};
use pinara_engine::{EngineRuntime, debug::DebugState, persistence::FlashRecordStore};

use crate::app::{
    LocalToolchainField, PinaraWorkbench,
    debug::{Verification, tests::submit_expression},
    flash::tests::click,
    tests::{pump_until, unique_test_dir},
};
use crate::panels::build_output::ResultsTab;
use crate::workbench::WorkbenchConfig;

const STM32F103_FLASH_START: u32 = 0x0800_0000;
const STM32F103_FLASH_END: u32 = 0x0801_0000;
const EXPECTED_BOOT_MAGIC: u32 = 0x5049_4E41;
const EXPECTED_SCT_BANNER_WORD: u32 = 0x5343_5431;

static BOARD_TEST_MUTEX: Mutex<()> = Mutex::new(());

#[gpui_kit::test]
#[ignore = "requires exclusive F103 hardware for 20 consecutive debug launches"]
fn v02_f103_twenty_debug_sessions(cx: &mut TestAppContext) {
    let _guard = lock_physical_board();
    assert_zero_device_processes("before repeated launch", false);
    let (wb, vcx) = super::f103_workbench("v02-repeat", cx);
    super::open_fixture_panel(&wb, vcx, "btn-toolbar-debug");
    for cycle in 1..=20 {
        click(vcx, "debug-launch");
        pump_until(vcx, 1200, |cx| {
            wb.read_with(cx, |w, _| {
                let debug = &w.debug_panel;
                assert!(
                    debug.has_active_session(),
                    "cycle {cycle}: {}",
                    debug.status
                );
                debug.state == Some(DebugState::Halted)
                    && debug.inspection.locals.is_some()
                    && debug.inspection.overview.is_some()
            })
        });
        wb.read_with(vcx, |w, _| {
            let debug = &w.debug_panel;
            assert!(debug.verification == Verification::Passed);
            assert!(debug.inspection.locals.as_ref().unwrap().is_ok());
            assert!(debug.inspection.overview.as_ref().unwrap().frames.is_ok());
        });
        click(vcx, "debug-stop-resume");
        pump_until(vcx, 1200, |cx| {
            wb.read_with(cx, |w, _| !w.debug_panel.has_active_session())
        });
        wb.read_with(vcx, |w, _| {
            let inspection = &w.debug_panel.inspection;
            assert!(inspection.frame.is_none() && inspection.overview.is_none());
            assert!(inspection.locals.is_none() && inspection.value.is_none());
            assert!(w.runtime.device_locks().active_leases().is_empty());
        });
        assert_zero_device_processes("after resume and detach", false);
        eprintln!("F103 launch and detach {cycle}/20");
    }
}

fn lock_physical_board() -> MutexGuard<'static, ()> {
    BOARD_TEST_MUTEX
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn test_f103_profile_id() -> String {
    let profile =
        std::env::var("PINARA_TEST_F103_PROFILE").unwrap_or_else(|_| "stm32f103_md_stlink".into());
    assert!(
        matches!(
            profile.as_str(),
            "stm32f103_md_stlink" | "stm32f103_md_cmsis_dap"
        ),
        "unsupported PINARA_TEST_F103_PROFILE={profile}"
    );
    profile
}

/// Queries Windows processes to ensure zero external/lingering hardware probe processes
/// (`openocd`, `arm-none-eabi-gdb`, `STM32_Programmer_CLI`, `pyocd`) exist globally, and
/// optionally that zero `UV4.exe` processes spawned by THIS test runner remain alive.
fn running_device_or_uv4_processes(include_child_uv4: bool) -> Vec<String> {
    let self_pid = std::process::id();
    let uv4_clause = if include_child_uv4 {
        format!(
            "; Get-CimInstance Win32_Process -Filter \"Name = 'UV4.exe' AND ParentProcessId = {self_pid}\" -ErrorAction SilentlyContinue | ForEach-Object {{ \"UV4:$($_.ProcessId)\" }}"
        )
    } else {
        String::new()
    };
    let script = format!(
        "Get-Process -Name 'openocd','arm-none-eabi-gdb','STM32_Programmer_CLI','pyocd' -ErrorAction SilentlyContinue | ForEach-Object {{ \"$($_.ProcessName):$($_.Id)\" }}{uv4_clause}"
    );
    let out = Command::new("powershell.exe")
        .args(["-NoProfile", "-Command", &script])
        .output()
        .expect("query Windows active device processes");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

fn assert_zero_device_processes(context: &str, include_uv4: bool) {
    // Allow brief Windows handle teardown settle (<300 ms) after child exit if needed.
    for attempt in 0..6 {
        let active = running_device_or_uv4_processes(include_uv4);
        if active.is_empty() {
            return;
        }
        if attempt < 5 {
            std::thread::sleep(std::time::Duration::from_millis(60));
        } else {
            panic!("[{context}] expected 0 active device/Keil processes, found: {active:?}");
        }
    }
}

/// Recursively copies a reference fixture directory into an isolated temp workspace while
/// excluding transient build/IDE outputs (`build`, `RTE`, `DebugConfig`, `.pinara`, `Objects`).
fn copy_fixture_clean(fixture_rel_from_repo: &str, dest_dir: &Path) {
    let src_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(fixture_rel_from_repo);
    assert!(
        src_root.is_dir(),
        "missing reference fixture directory: {}",
        src_root.display()
    );
    copy_dir_filtered(&src_root, dest_dir);
}

fn copy_dir_filtered(src: &Path, dst: &Path) {
    std::fs::create_dir_all(dst).expect("create temp fixture subdir");
    for entry in std::fs::read_dir(src).expect("read fixture dir") {
        let entry = entry.expect("dir entry");
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        let lower = name_str.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "build" | "rte" | "debugconfig" | ".pinara" | "objects" | "listings"
        ) || lower.contains(".uvguix")
            || lower.ends_with(".uvoptx")
        {
            continue;
        }
        let ty = entry.file_type().expect("entry file type");
        let dst_path = dst.join(&name);
        if ty.is_dir() {
            copy_dir_filtered(&entry.path(), &dst_path);
        } else if ty.is_file() {
            std::fs::copy(entry.path(), &dst_path).expect("copy fixture file");
        }
    }
}

/// One `PT_LOAD` Flash segment parsed directly from a 32-bit little-endian ARM ELF/AXF image.
#[derive(Debug, Clone)]
struct ElfFlashLoadSegment {
    phdr_index: usize,
    vaddr: u32,
    paddr: u32,
    filesz: u32,
    memsz: u32,
    expected_bytes: Vec<u8>,
}

fn parse_elf32_flash_pt_load_segments(elf_path: &Path) -> Vec<ElfFlashLoadSegment> {
    let bytes = std::fs::read(elf_path)
        .unwrap_or_else(|e| panic!("read ELF/AXF {}: {e}", elf_path.display()));
    assert!(
        bytes.len() >= 0x34 && &bytes[0..4] == b"\x7fELF" && bytes[4] == 1 && bytes[5] == 1,
        "expected 32-bit little-endian ELF/AXF at {}",
        elf_path.display()
    );
    let rd_u16 = |off: usize| u16::from_le_bytes([bytes[off], bytes[off + 1]]);
    let rd_u32 = |off: usize| {
        u32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]])
    };
    assert_eq!(rd_u16(0x12), 40, "expected EM_ARM (40)");
    let phoff = rd_u32(0x1C) as usize;
    let phentsize = rd_u16(0x2A) as usize;
    let phnum = rd_u16(0x2C) as usize;
    assert!(
        phoff > 0 && phentsize >= 0x20 && phnum > 0,
        "ELF/AXF must have program headers: {}",
        elf_path.display()
    );

    let mut segments = Vec::new();
    for idx in 0..phnum {
        let base = phoff + idx * phentsize;
        let p_type = rd_u32(base);
        if p_type != 1 {
            continue; // PT_LOAD == 1
        }
        let p_offset = rd_u32(base + 0x04) as usize;
        let p_vaddr = rd_u32(base + 0x08);
        let p_paddr = rd_u32(base + 0x0C);
        let p_filesz = rd_u32(base + 0x10);
        let p_memsz = rd_u32(base + 0x14);
        if p_filesz == 0 {
            continue;
        }
        let load_addr = if (STM32F103_FLASH_START..STM32F103_FLASH_END).contains(&p_paddr) {
            p_paddr
        } else if (STM32F103_FLASH_START..STM32F103_FLASH_END).contains(&p_vaddr) {
            p_vaddr
        } else {
            continue;
        };
        let end_off = p_offset
            .checked_add(p_filesz as usize)
            .expect("PT_LOAD file offset overflow");
        let slice = bytes
            .get(p_offset..end_off)
            .unwrap_or_else(|| panic!("truncated PT_LOAD[{idx}] in {}", elf_path.display()));
        segments.push(ElfFlashLoadSegment {
            phdr_index: idx,
            vaddr: p_vaddr,
            paddr: load_addr,
            filesz: p_filesz,
            memsz: p_memsz,
            expected_bytes: slice.to_vec(),
        });
    }
    assert!(
        !segments.is_empty(),
        "no Flash PT_LOAD segments found in {}",
        elf_path.display()
    );
    segments
}

/// Resolves an exact symbol VMA (`st_value`) from a 32-bit little-endian ARM ELF/AXF `.symtab`
/// so SRAM observation never hardcodes linker `.bss` ordering (`GNU ld` vs `armlink` AC5/AC6).
fn resolve_elf32_symbol_addr(elf_path: &Path, symbol_name: &str) -> Option<u32> {
    let bytes = std::fs::read(elf_path).ok()?;
    if bytes.len() < 0x34 || &bytes[0..4] != b"\x7fELF" || bytes[4] != 1 || bytes[5] != 1 {
        return None;
    }
    let rd_u16 = |off: usize| u16::from_le_bytes([bytes[off], bytes[off + 1]]);
    let rd_u32 = |off: usize| {
        u32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]])
    };
    let shoff = rd_u32(0x20) as usize;
    let shentsize = rd_u16(0x2E) as usize;
    let shnum = rd_u16(0x30) as usize;
    if shoff == 0 || shentsize < 0x28 || shnum == 0 {
        return None;
    }
    for idx in 0..shnum {
        let sh = shoff.checked_add(idx.checked_mul(shentsize)?)?;
        if sh.checked_add(0x28)? > bytes.len() {
            return None;
        }
        let sh_type = rd_u32(sh + 0x04);
        if sh_type != 2 {
            continue; // SHT_SYMTAB == 2
        }
        let sym_off = rd_u32(sh + 0x10) as usize;
        let sym_size = rd_u32(sh + 0x14) as usize;
        let str_idx = rd_u32(sh + 0x18) as usize;
        let entsize = (rd_u32(sh + 0x24) as usize).max(16);
        if str_idx >= shnum {
            continue;
        }
        let str_sh = shoff.checked_add(str_idx.checked_mul(shentsize)?)?;
        let str_off = rd_u32(str_sh + 0x10) as usize;
        let str_size = rd_u32(str_sh + 0x14) as usize;
        let strtab = bytes.get(str_off..str_off.checked_add(str_size)?)?;
        let symtab = bytes.get(sym_off..sym_off.checked_add(sym_size)?)?;

        let mut cursor = 0usize;
        while cursor + 16 <= symtab.len() {
            let st_name = u32::from_le_bytes([
                symtab[cursor],
                symtab[cursor + 1],
                symtab[cursor + 2],
                symtab[cursor + 3],
            ]) as usize;
            let st_value = u32::from_le_bytes([
                symtab[cursor + 4],
                symtab[cursor + 5],
                symtab[cursor + 6],
                symtab[cursor + 7],
            ]);
            if let Some(tail) = strtab.get(st_name..)
                && let Some(raw_name) = tail.split(|&b| b == 0).next()
                && raw_name == symbol_name.as_bytes()
            {
                return Some(st_value);
            }
            cursor += entsize;
        }
    }
    None
}

#[derive(Debug, Clone)]
struct SwdSramSample {
    boot_magic: u32,
    tick_count: u32,
    last_sum: u32,
}

#[derive(Debug, Clone)]
struct SwdFastSramSample {
    fast_step_seed: u32,
    fast_loop_hits: u32,
}

#[derive(Debug, Clone)]
struct SwdSegmentDiff {
    phdr_index: usize,
    vaddr: u32,
    paddr: u32,
    filesz: u32,
    memsz: u32,
    expected_bytes: Vec<u8>,
    actual_bytes: Vec<u8>,
    first_mismatch_offset: Option<usize>,
}

impl SwdSegmentDiff {
    fn format_summary(&self) -> String {
        let tail_len = self.expected_bytes.len().min(8);
        let tail_start = self.expected_bytes.len() - tail_len;
        let exp_tail = hex_slice(&self.expected_bytes[tail_start..]);
        let act_tail = if self.actual_bytes.len() >= self.expected_bytes.len() {
            hex_slice(&self.actual_bytes[tail_start..self.expected_bytes.len()])
        } else {
            format!("<short read {} B>", self.actual_bytes.len())
        };
        match self.first_mismatch_offset {
            None => format!(
                "PT_LOAD[{}] (vaddr={:#010x}, paddr={:#010x}..{:#010x}, filesz={} B, memsz={} B) MATCHED (tail {} B @ {:#010x}: [{}])",
                self.phdr_index,
                self.vaddr,
                self.paddr,
                self.paddr + self.filesz,
                self.filesz,
                self.memsz,
                tail_len,
                self.paddr + tail_start as u32,
                act_tail
            ),
            Some(off) => {
                let win_end = (off + 8).min(self.expected_bytes.len());
                let act_end = win_end.min(self.actual_bytes.len());
                format!(
                    "PT_LOAD[{}] (vaddr={:#010x}, paddr={:#010x}..{:#010x}, filesz={} B, memsz={} B) MISMATCH at +{:#x} ({:#010x}): expected=[{}] vs on_chip=[{}] | tail {} B @ {:#010x}: expected=[{}] vs on_chip=[{}]",
                    self.phdr_index,
                    self.vaddr,
                    self.paddr,
                    self.paddr + self.filesz,
                    self.filesz,
                    self.memsz,
                    off,
                    self.paddr + off as u32,
                    hex_slice(&self.expected_bytes[off..win_end]),
                    hex_slice(&self.actual_bytes[off..act_end]),
                    tail_len,
                    self.paddr + tail_start as u32,
                    exp_tail,
                    act_tail
                )
            }
        }
    }
}

#[derive(Debug, Clone)]
struct SwdReadonlyObservation {
    cpu_state: String,
    sram1: SwdSramSample,
    sram2: SwdSramSample,
    fast_sram1: Option<SwdFastSramSample>,
    fast_sram2: Option<SwdFastSramSample>,
    segment_diffs: Vec<SwdSegmentDiff>,
}

fn hex_slice(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join(" ")
}

fn parse_hex_or_dec_u32(token: &str) -> u32 {
    let t = token.trim();
    if let Some(hex) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        u32::from_str_radix(hex, 16).unwrap_or_else(|e| panic!("parse hex u32 '{t}': {e}"))
    } else {
        t.parse::<u32>()
            .unwrap_or_else(|e| panic!("parse dec u32 '{t}': {e}"))
    }
}

/// Strictly read-only, non-halting OpenOCD SWD AHB-AP inspection:
/// - Never flashes, never halts, never resets, never writes any register or memory;
/// - Must only be called when Pinara's `DeviceLockRegistry` has 0 active leases;
/// - Reads `curstate`, two live SRAM snapshots separated by 120 ms, optional `RW_IRAM_FAST`
///   (`0x20004000`), and raw Flash bytes for every `PT_LOAD` segment of `elf_path` (if given).
fn observe_board_via_swd_readonly(
    openocd_exe: &Path,
    profile_id: &str,
    elf_path: &Path,
    read_fast_sram: bool,
) -> SwdReadonlyObservation {
    let profile = find_device_profile(profile_id).expect("valid F103 device profile");
    let segments = parse_elf32_flash_pt_load_segments(elf_path);
    let symbol = |name: &str| {
        let addr = resolve_elf32_symbol_addr(elf_path, name)
            .unwrap_or_else(|| panic!("missing {name} in {}", elf_path.display()));
        assert!((0x2000_0000..0x2000_5000).contains(&addr) && addr.is_multiple_of(4));
        addr
    };
    // Read the running counters in one SWD transfer so USB latency cannot skew the pair.
    let addresses = ["g_boot_magic", "g_tick_count", "g_last_sum"].map(symbol);
    let base = *addresses.iter().min().unwrap();
    let offsets = addresses.map(|addr| ((addr - base) / 4) as usize);
    let words = offsets.iter().max().unwrap() + 1;
    let mut tcl = String::from("init; poll; echo PINARA_STATE:[stm32f1x.cpu curstate]; ");
    for i in 1..=2 {
        if i == 2 {
            tcl.push_str("sleep 120; ");
        }
        tcl.push_str(&format!(
            "echo PINARA_SRAM{i}:[read_memory {base:#010x} 32 {words}]; "
        ));
        if read_fast_sram {
            let seed = symbol("g_fast_step_seed");
            let hits = symbol("g_fast_loop_hits");
            tcl.push_str(&format!(
                "echo \"PINARA_FAST{i}:[read_memory {seed:#010x} 32 1] [read_memory {hits:#010x} 32 1]\"; "
            ));
        }
    }
    for (i, seg) in segments.iter().enumerate() {
        tcl.push_str(&format!(
            "echo PINARA_SEG_{i}:[read_memory {:#010x} 8 {}]; ",
            seg.paddr, seg.filesz
        ));
    }
    tcl.push_str("shutdown");

    let mut cmd = Command::new(openocd_exe);
    cmd.args([
        "-c",
        "gdb port disabled; tcl port disabled; telnet port disabled",
        "-f",
        &profile.interface_script,
        "-c",
        "transport select swd",
        "-f",
        &profile.target_script,
        "-c",
        &tcl,
    ]);
    let out = cmd.output().expect("spawn read-only OpenOCD SWD observer");
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        out.status.success(),
        "read-only OpenOCD SWD observation failed ({:?}):\n{combined}",
        out.status.code()
    );

    let find_tag = |tag: &str| -> String {
        combined
            .lines()
            .find_map(|line| line.trim().strip_prefix(tag))
            .unwrap_or_else(|| panic!("missing '{tag}' in OpenOCD output:\n{combined}"))
            .trim()
            .to_string()
    };

    let parse_words = |raw: &str, expected_len: usize| -> Vec<u32> {
        let vals: Vec<u32> = raw.split_whitespace().map(parse_hex_or_dec_u32).collect();
        assert_eq!(vals.len(), expected_len, "unexpected word count in '{raw}'");
        vals
    };

    let cpu_state = find_tag("PINARA_STATE:");
    let sample = |tag| {
        let values = parse_words(&find_tag(tag), words);
        let [boot_magic, tick_count, last_sum] = offsets.map(|i| values[i]);
        SwdSramSample {
            boot_magic,
            tick_count,
            last_sum,
        }
    };
    let (fast_sram1, fast_sram2) = if read_fast_sram {
        let f1 = parse_words(&find_tag("PINARA_FAST1:"), 2);
        let f2 = parse_words(&find_tag("PINARA_FAST2:"), 2);
        (
            Some(SwdFastSramSample {
                fast_step_seed: f1[0],
                fast_loop_hits: f1[1],
            }),
            Some(SwdFastSramSample {
                fast_step_seed: f2[0],
                fast_loop_hits: f2[1],
            }),
        )
    } else {
        (None, None)
    };

    let mut segment_diffs = Vec::with_capacity(segments.len());
    for (i, seg) in segments.iter().enumerate() {
        let raw_bytes_str = find_tag(&format!("PINARA_SEG_{i}:"));
        let actual_bytes: Vec<u8> = raw_bytes_str
            .split_whitespace()
            .map(|tok| u8::try_from(parse_hex_or_dec_u32(tok)).expect("byte token <= 0xFF"))
            .collect();
        let first_mismatch_offset = if actual_bytes.len() != seg.expected_bytes.len() {
            Some(actual_bytes.len().min(seg.expected_bytes.len()))
        } else {
            seg.expected_bytes
                .iter()
                .zip(actual_bytes.iter())
                .position(|(a, b)| a != b)
        };
        segment_diffs.push(SwdSegmentDiff {
            phdr_index: seg.phdr_index,
            vaddr: seg.vaddr,
            paddr: seg.paddr,
            filesz: seg.filesz,
            memsz: seg.memsz,
            expected_bytes: seg.expected_bytes.clone(),
            actual_bytes,
            first_mismatch_offset,
        });
    }

    SwdReadonlyObservation {
        cpu_state,
        sram1: sample("PINARA_SRAM1:"),
        sram2: sample("PINARA_SRAM2:"),
        fast_sram1,
        fast_sram2,
        segment_diffs,
    }
}

fn assert_all_flash_pt_load_segments_match(label: &str, obs: &SwdReadonlyObservation) {
    assert!(
        !obs.segment_diffs.is_empty(),
        "[{label}] expected at least 1 PT_LOAD segment diff"
    );
    for diff in &obs.segment_diffs {
        eprintln!("[{label}] {}", diff.format_summary());
    }
    let mismatches: Vec<String> = obs
        .segment_diffs
        .iter()
        .filter(|d| d.first_mismatch_offset.is_some())
        .map(SwdSegmentDiff::format_summary)
        .collect();
    assert!(
        mismatches.is_empty(),
        "[{label}] physical STM32F103 Flash PT_LOAD range verification FAILED:\n{}",
        mismatches.join("\n")
    );
}

fn assert_running_heartbeat_with_step(
    label: &str,
    obs: &SwdReadonlyObservation,
    expected_step: u32,
) {
    assert_eq!(
        obs.cpu_state, "running",
        "[{label}] expected MCU curstate == 'running', got '{}'",
        obs.cpu_state
    );
    assert_eq!(
        obs.sram1.boot_magic, EXPECTED_BOOT_MAGIC,
        "[{label}] g_boot_magic sample #1 mismatch: {:#010x}",
        obs.sram1.boot_magic
    );
    assert_eq!(
        obs.sram2.boot_magic, EXPECTED_BOOT_MAGIC,
        "[{label}] g_boot_magic sample #2 mismatch: {:#010x}",
        obs.sram2.boot_magic
    );
    let delta_tick = obs.sram2.tick_count.wrapping_sub(obs.sram1.tick_count);
    let delta_sum = obs.sram2.last_sum.wrapping_sub(obs.sram1.last_sum);
    assert!(
        (20..100_000).contains(&delta_tick),
        "[{label}] expected advancing g_tick_count over 120 ms, got {:#x} -> {:#x} (delta={delta_tick})",
        obs.sram1.tick_count,
        obs.sram2.tick_count
    );
    // Account for the <=1-iteration AHB-AP read window between `g_tick_count += 1` and `g_last_sum = ...`.
    let expected_delta_sum = i64::from(expected_step) * i64::from(delta_tick);
    let drift = (i64::from(delta_sum) - expected_delta_sum).unsigned_abs();
    assert!(
        drift <= u64::from(expected_step),
        "[{label}] g_last_sum delta ({delta_sum}) does not match step={expected_step} * delta_tick ({delta_tick}); drift={drift}"
    );
    eprintln!(
        "[{label}] heartbeat OK: state={} magic={:#010x} tick={:#x}->{:#x} (+{}) sum={:#x}->{:#x} (+{}, step={})",
        obs.cpu_state,
        obs.sram2.boot_magic,
        obs.sram1.tick_count,
        obs.sram2.tick_count,
        delta_tick,
        obs.sram1.last_sum,
        obs.sram2.last_sum,
        delta_sum,
        expected_step
    );
}

fn spawn_isolated_workbench<'a>(
    root: &Path,
    initial_workspace: Option<PathBuf>,
    cx: &'a mut TestAppContext,
) -> (Entity<PinaraWorkbench>, &'a mut VisualTestContext) {
    cx.background_executor.allow_parking();
    let flash_store = FlashRecordStore::new(root.join("flash_records"));
    let config_dir = root.join("config");
    let artifact_dir = root.join("artifacts");
    let (wb, vcx) = cx.add_window_view(|window, cx| {
        gpui_kit::init(cx);
        gpui_kit::base::set_reduce_motion_preference(
            gpui_kit::base::ReduceMotionPreference::Reduce,
            cx,
        );
        let mut wb = PinaraWorkbench::new_with_config(
            EngineRuntime::new().expect("EngineRuntime"),
            initial_workspace,
            None,
            WorkbenchConfig {
                config_dir: Some(config_dir),
                artifact_cache_dir: Some(artifact_dir),
                ..WorkbenchConfig::default()
            },
            window,
            cx,
        );
        wb.flash_store = flash_store;
        wb
    });
    pump_until(vcx, 2000, |cx| {
        wb.read_with(cx, |w, _| {
            !w.is_tools_probing()
                && w.tools_probe_report().is_some()
                && w.ready_tool_path(ToolKind::OpenOcd).is_some()
                && w.ready_tool_path(ToolKind::ArmGdb).is_some()
        })
    });
    (wb, vcx)
}

fn edit_file_in_workbench_tab(
    wb: &Entity<PinaraWorkbench>,
    vcx: &mut VisualTestContext,
    file_path: &Path,
    new_contents: String,
) {
    let target = file_path.to_path_buf();
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.open_path(target.clone(), window, cx);
        });
    });
    pump_until(vcx, 1000, |cx| {
        wb.read_with(cx, |w, _| w.tab_strip.find_by_path(file_path).is_some())
    });
    let doc_id = vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            let doc_id = w.tab_strip.find_by_path(file_path).expect("opened tab");
            w.activate_tab(doc_id, window, cx);
            w.tabs
                .get_mut(&doc_id)
                .expect("tab state")
                .editor
                .apply_formatted_text(new_contents, window, cx);
            doc_id
        })
    });
    pump_until(vcx, 600, |cx| {
        wb.read_with(cx, |w, _| w.tabs[&doc_id].meta.is_dirty())
    });
}

fn toggle_ui_breakpoint_at_line(
    wb: &Entity<PinaraWorkbench>,
    vcx: &mut VisualTestContext,
    file_path: &Path,
    line: u32,
) {
    let target = file_path.to_path_buf();
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.open_path(target.clone(), window, cx);
        });
    });
    pump_until(vcx, 1000, |cx| {
        wb.read_with(cx, |w, _| {
            w.active_tab()
                .is_some_and(|t| t.meta.path_key == FilePathKey::from_path(file_path))
        })
    });
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.active_tab()
                .expect("active source tab")
                .editor
                .jump_to_line_column(line, None, ColumnUnit::Display, window, cx);
            w.open_results_tab(ResultsTab::Debug, cx);
        });
    });
    click(vcx, "debug-toggle-breakpoint");
    wb.read_with(vcx, |w, _| {
        let snap = &w.debug_panel;
        assert!(
            snap.breakpoints.iter().any(|bp| {
                FilePathKey::from_path(&bp.requested.path) == FilePathKey::from_path(file_path)
                    && bp.requested.line == line
                    && bp.enabled
            }),
            "expected enabled breakpoint at {}:{line}, got {:?}",
            file_path.display(),
            snap.breakpoints
        );
    });
}

fn configure_build_tool(
    wb: &Entity<PinaraWorkbench>,
    vcx: &mut VisualTestContext,
    field: LocalToolchainField,
) {
    let paths = wb.read_with(vcx, |w, _| w.resolved_provider_toolchains());
    let (detected, var) = match field {
        LocalToolchainField::Uv4Executable => (paths.uv4_executable, "PINARA_TEST_UV4"),
        LocalToolchainField::GnuMakeExecutable => (paths.gnu_make_executable, "PINARA_TEST_MAKE"),
        _ => unreachable!(),
    };
    if detected.is_some_and(|p| p.is_file()) {
        return;
    }
    let path = PathBuf::from(
        std::env::var_os(var).unwrap_or_else(|| panic!("set {var} to the executable path")),
    );
    assert!(path.is_file(), "missing {}", path.display());
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.set_local_toolchain_path(field, Some(path), true, window, cx);
        });
    });
    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| {
            !w.cmake_project.saving_local_config && !w.cmake_project.generating_derived_db
        })
    });
}

fn ensure_f103_device_profile_selected(
    wb: &Entity<PinaraWorkbench>,
    vcx: &mut VisualTestContext,
    tag: &str,
) -> String {
    let desired = test_f103_profile_id();
    vcx.update(|_, cx| {
        wb.update(cx, |w, cx| {
            if let Err(reason) = w.flash_device_preflight() {
                eprintln!(
                    "[OOB-GAP][{tag}] fresh workspace flash_device_preflight failed ('{reason}') at apps/pinara/src/app/flash.rs:flash_device_preflight -> selecting '{desired}'"
                );
                w.cmake_project
                    .project_config
                    .device
                    .get_or_insert_with(Default::default)
                    .profile = Some(desired.clone());
                w.cmake_project.recompute_dirty();
                cx.notify();
            }
        });
    });
    desired
}

/// Flashes clean `stm32f103_minimal_c` (`Debug`, `step = 3`) through the real top-bar
/// `btn-toolbar-flash-run` button so Flash holds a known baseline firmware before testing
/// cross-firmware switching into Keil `.axf` debug sessions.
fn seed_baseline_cmake_firmware_via_top_bar(
    wb: &Entity<PinaraWorkbench>,
    vcx: &mut VisualTestContext,
    cmake_dir: &Path,
) -> (PathBuf, String, BuildArtifact) {
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.open_folder(cmake_dir.to_path_buf(), window, cx);
        });
    });
    pump_until(vcx, 1500, |cx| {
        wb.read_with(cx, |w, _| {
            !w.cmake_project.inspecting
                && w.cmake_preset_catalog().is_some()
                && w.is_workspace_trust_modal_open()
        })
    });
    click(vcx, "workspace-trust-modal-trust");
    let profile_id = ensure_f103_device_profile_selected(wb, vcx, "seed-cmake");
    click(vcx, "btn-toolbar-flash-run");
    pump_until(vcx, 3500, |cx| {
        wb.read_with(cx, |w, _| {
            !w.is_workflow_running() && !w.is_building() && !w.flash_panel.is_running()
        })
    });
    let (openocd_exe, artifact) = wb.read_with(vcx, |w, _| {
        let outcome = w
            .last_workflow_outcome()
            .expect("seed CMake FlashAndRun outcome");
        assert!(
            outcome.succeeded,
            "seed CMake FlashAndRun must succeed: {outcome:?}"
        );
        let art = w
            .active_artifact_for_current_target()
            .expect("seed CMake BuildArtifact")
            .clone();
        let ocd = w.ready_tool_path(ToolKind::OpenOcd).expect("OpenOCD path");
        assert!(w.runtime.device_locks().active_leases().is_empty());
        (ocd, art)
    });
    assert_zero_device_processes("after-seed-cmake-flash", false);
    (openocd_exe, profile_id, artifact)
}

/// Drives an active debug session that has just halted at `main` through:
/// `main` stop verification -> continue to loop breakpoint -> step into `pinara_accumulate` ->
/// advance to `return next_val;` -> verify stack frames (`#0 pinara_accumulate`, `#1 main`),
/// registers (`pc`, `sp`), locals (`base`, `step`, `next_val`), expression evaluation
/// (`g_boot_magic`), frame switching (`#1` -> `#0`), breakpoint removal, and `"debug-stop-resume"`.
#[allow(clippy::too_many_arguments)]
fn exercise_halted_main_step_locals_frames_and_resume(
    label: &str,
    wb: &Entity<PinaraWorkbench>,
    vcx: &mut VisualTestContext,
    main_c_path: &Path,
    expected_main_entry_lines: &[u32],
    loop_bp_line: u32,
    accum_lines: &[u32],
    accum_return_line: u32,
    expected_step: u32,
    extra_expr_checks: &[(&str, u32)],
) {
    let wait_stopped_at = |vcx: &mut VisualTestContext, allowed_lines: &[u32]| {
        pump_until(vcx, 2000, |cx| {
            wb.read_with(cx, |w, _| {
                let snap = &w.debug_panel;
                assert!(
                    snap.has_active_session() && snap.error.is_empty(),
                    "[{label}] debug session error/inactive while waiting for lines {allowed_lines:?}: status='{}' err='{}'",
                    snap.status,
                    snap.error
                );
                !snap.pending
                    && snap.state == Some(DebugState::Halted)
                    && snap.stopped.as_ref().is_some_and(|loc| {
                        FilePathKey::from_path(&loc.path) == FilePathKey::from_path(main_c_path)
                            && allowed_lines.contains(&loc.line)
                    })
                    && snap.inspection.overview.is_some()
                    && snap.inspection.locals.is_some()
            })
        });
    };

    // 1) Confirm initial entry stop at `main` and image verification passed
    wait_stopped_at(vcx, expected_main_entry_lines);
    wb.read_with(vcx, |w, _| {
        let snap = &w.debug_panel;
        assert!(
            snap.verification == Verification::Passed && snap.snapshot.is_some(),
            "[{label}] DebugMain launch must verify Flash image and bind snapshot artifact"
        );
        assert!(
            snap.breakpoints
                .iter()
                .all(|bp| bp.error.is_none() && bp.bound.is_some()),
            "[{label}] loop breakpoint must bind cleanly: {:?}",
            snap.breakpoints
        );
        eprintln!(
            "[{label}] halted at main entry: {:?} (reason={})",
            snap.stopped, snap.reason
        );
    });

    for &(expr, expected_val) in extra_expr_checks {
        let raw = submit_expression(wb, vcx, expr)
            .unwrap_or_else(|e| panic!("[{label}] evaluate '{expr}' failed: {e}"));
        let parsed = parse_hex_or_dec_u32(raw.split_whitespace().next().unwrap_or(&raw));
        assert_eq!(
            parsed, expected_val,
            "[{label}] expression '{expr}' expected {expected_val} ({expected_val:#x}), got '{raw}'"
        );
    }

    // 2) Continue to loop breakpoint (`pinara_accumulate` call line)
    click(vcx, "debug-continue");
    wait_stopped_at(vcx, &[loop_bp_line]);
    wb.read_with(vcx, |w, _| {
        let snap = &w.debug_panel;
        assert_eq!(snap.reason, "breakpoint-hit");
    });

    // 3) Step into `pinara_accumulate` and advance to `return next_val;` so `next_val` is live
    click(vcx, "debug-step");
    wait_stopped_at(vcx, accum_lines);
    for _ in 0..3 {
        let cur_line = wb.read_with(vcx, |w, _| {
            w.debug_panel
                .stopped
                .as_ref()
                .expect("stopped location")
                .line
        });
        if cur_line == accum_return_line {
            break;
        }
        click(vcx, "debug-next");
        wait_stopped_at(vcx, accum_lines);
    }

    // 4) Inspect call stack frames, CPU registers, and local variables at `return next_val;`
    wb.read_with(vcx, |w, _| {
        let snap = &w.debug_panel;
        assert_eq!(
            snap.stopped.as_ref().map(|s| s.line),
            Some(accum_return_line),
            "[{label}] expected stopped at return line {accum_return_line}"
        );
        let overview = snap.inspection.overview.as_ref().expect("StopOverview");
        let frames = overview.frames.as_ref().expect("call stack frames");
        let regs = overview.registers.as_ref().expect("CPU registers");
        let locals = snap.inspection.locals
            .as_ref()
            .expect("locals reply")
            .as_ref()
            .expect("locals list");

        assert!(
            frames.len() >= 2,
            "[{label}] expected >=2 frames, got {frames:?}"
        );
        assert_eq!(frames[0].level, 0);
        assert_eq!(frames[1].level, 1);
        assert_eq!(frames[0].function.as_deref(), Some("pinara_accumulate"));
        assert_eq!(frames[1].function.as_deref(), Some("main"));
        assert!(frames[0].address.is_some(), "[{label}] frame #0 address");
        assert_eq!(
            frames[1].source.as_ref().map(|s| s.line),
            Some(loop_bp_line)
        );

        let reg_val = |name: &str| -> u32 {
            let raw = &regs
                .iter()
                .find(|(n, _)| n == name)
                .unwrap_or_else(|| panic!("[{label}] missing register '{name}'"))
                .1;
            parse_hex_or_dec_u32(raw)
        };
        let pc = reg_val("pc");
        let sp = reg_val("sp");
        assert!(
            (STM32F103_FLASH_START..STM32F103_FLASH_END).contains(&pc),
            "[{label}] PC {pc:#010x} outside STM32F103 Flash"
        );
        assert!(
            (0x2000_0000..=0x2000_5000).contains(&sp),
            "[{label}] SP {sp:#010x} outside STM32F103 20 KiB SRAM"
        );

        let local_u32 = |name: &str, expect_arg: bool| -> u32 {
            let var = locals
                .iter()
                .find(|v| v.name == name)
                .unwrap_or_else(|| panic!("[{label}] missing local '{name}' in {locals:?}"));
            assert_eq!(
                var.argument, expect_arg,
                "[{label}] unexpected argument flag on '{name}' (type={:?})",
                var.type_name
            );
            let raw = var
                .value
                .as_deref()
                .unwrap_or_else(|| panic!("[{label}] local '{name}' missing simple value"));
            parse_hex_or_dec_u32(raw.split_whitespace().next().unwrap_or(raw))
        };
        let base_val = local_u32("base", true);
        let step_val = local_u32("step", true);
        let next_val = local_u32("next_val", false);
        assert_eq!(step_val, expected_step, "[{label}] local `step` mismatch");
        assert_eq!(
            next_val,
            base_val.wrapping_add(expected_step),
            "[{label}] local `next_val` != `base + step`"
        );
        eprintln!(
            "[{label}] frames/locals OK: #0 {:?} (pc={pc:#010x}, sp={sp:#010x}, base={base_val}, step={step_val}, next_val={next_val}) -> #1 {:?}",
            frames[0].function, frames[1].function
        );
    });

    assert_eq!(
        parse_hex_or_dec_u32(
            &submit_expression(wb, vcx, "g_boot_magic").expect("evaluate g_boot_magic")
        ),
        EXPECTED_BOOT_MAGIC
    );

    // 5) Switch to caller frame `#1` (`main`), verify frame locals update, then switch back to `#0`
    click(vcx, "debug-frame-1");
    pump_until(vcx, 1000, |cx| {
        wb.read_with(cx, |w, _| {
            let snap = &w.debug_panel;
            snap.inspection.frame.map(|f| f.level) == Some(1) && snap.inspection.locals.is_some()
        })
    });
    wb.read_with(vcx, |w, _| {
        let snap = &w.debug_panel;
        let locals = snap.inspection.locals.as_ref().unwrap().as_ref().unwrap();
        assert!(
            locals.iter().any(|v| v.name == "step"),
            "[{label}] frame #1 (`main`) must expose local `step`, got {locals:?}"
        );
    });
    click(vcx, "debug-frame-0");
    pump_until(vcx, 1000, |cx| {
        wb.read_with(cx, |w, _| {
            let snap = &w.debug_panel;
            snap.inspection.frame.map(|f| f.level) == Some(0) && snap.inspection.locals.is_some()
        })
    });

    // 6) Clear breakpoint and disconnect-with-resume (`debug-stop-resume`), verifying lock & process release
    click(vcx, "debug-bp-remove-0");
    pump_until(vcx, 1000, |cx| {
        wb.read_with(cx, |w, _| w.debug_panel.breakpoints.is_empty())
    });
    click(vcx, "debug-stop-resume");
    pump_until(vcx, 2000, |cx| {
        wb.read_with(cx, |w, _| {
            !w.debug_panel.has_active_session()
                && w.runtime.device_locks().active_leases().is_empty()
        })
    });
    assert_zero_device_processes(&format!("{label}-after-debug-stop-resume"), false);
}

/// Test 1: Out-of-the-box entry path diagnosis + CMake/Ninja/Arm-GCC top-bar `Flash & Run`,
/// raw Flash `PT_LOAD` range verification, compile-error anti-stale hardware fuse, and top-bar `Debug`.
#[gpui_kit::test]
#[ignore = "requires exclusive STM32F103 + ST-LINK/V2 hardware; exercises CMake GCC top-bar Flash & Run, error fuse, and Debug"]
fn v02_board_01_out_of_box_entry_audit_and_cmake_gcc_top_bar_e2e(cx: &mut TestAppContext) {
    let _board_guard = lock_physical_board();
    assert_zero_device_processes("cmake-precheck", true);

    let root = unique_test_dir("v02-board-01-cmake");
    let project = root.join("stm32f103_minimal_c");
    copy_fixture_clean("fixtures/projects/stm32f103_minimal_c", &project);

    let (wb, vcx) = spawn_isolated_workbench(&root, Some(project.clone()), cx);
    pump_until(vcx, 1500, |cx| {
        wb.read_with(cx, |w, _| {
            !w.cmake_project.inspecting
                && w.cmake_preset_catalog().is_some()
                && w.is_workspace_trust_modal_open()
                && w.ready_tool_path(ToolKind::Cmake).is_some()
                && w.ready_tool_path(ToolKind::Ninja).is_some()
                && w.ready_tool_path(ToolKind::ArmGcc).is_some()
        })
    });

    // 1) Untrusted workspace gate: top-bar `烧录运行` MUST block without touching disk or hardware
    click(vcx, "btn-toolbar-flash-run");
    wb.read_with(vcx, |w, _| {
        let out = w.last_workflow_outcome().expect("untrusted outcome");
        assert!(!out.succeeded);
        assert_eq!(
            out.abort_reason,
            Some(WorkflowAbortReason::UntrustedWorkspace)
        );
    });
    assert!(!project.join("build").exists());
    assert_zero_device_processes("cmake-untrusted-gate", false);

    // Dismiss queued pending trust intent and transition workspace to Trusted so we can audit
    // the post-trust out-of-the-box click explicitly (`click(vcx, "btn-toolbar-flash-run")` above
    // hit the modal backdrop, closing the initial modal).
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.invalidate_pending_trust_requests();
            w.dismiss_build_trust_gate(cx);
            w.apply_workspace_trust_choice(
                pinara_core::WorkspaceTrustState::Trusted,
                false,
                window,
                cx,
            );
        });
    });

    // 2) Audit out-of-the-box zero-`.pinara/` top-bar `烧录运行` behavior before selecting a board profile
    let oob_preflight_err = wb.read_with(vcx, |w, _| w.flash_device_preflight().err());
    if let Some(err_msg) = oob_preflight_err {
        eprintln!(
            "[OOB-AUDIT][CMake] zero-config flash_device_preflight returned Err('{err_msg}') (apps/pinara/src/app/flash.rs:flash_device_preflight -> apps/pinara/src/app/workflow.rs:continue_workflow_to_device)"
        );
        click(vcx, "btn-toolbar-flash-run");
        pump_until(vcx, 3000, |cx| {
            wb.read_with(cx, |w, _| !w.is_workflow_running() && !w.is_building())
        });
        wb.read_with(vcx, |w, _| {
            let out = w.last_workflow_outcome().expect("OOB preflight outcome");
            assert!(!out.succeeded);
            assert!(
                matches!(
                    out.abort_reason,
                    Some(WorkflowAbortReason::DevicePreflightFailed { .. })
                ),
                "expected DevicePreflightFailed when board profile is unset, got {out:?}"
            );
        });
        assert_zero_device_processes("cmake-oob-profile-unset", false);
    }
    let profile_id = ensure_f103_device_profile_selected(&wb, vcx, "CMake");
    let openocd_exe = wb.read_with(vcx, |w, _| {
        w.ready_tool_path(ToolKind::OpenOcd).expect("OpenOCD")
    });

    // 3) Dirty editor edit (`step = 5U`) -> top-bar `烧录运行` (`btn-toolbar-flash-run`)
    let main_c = project.join("main.c");
    let orig_main = std::fs::read_to_string(&main_c).expect("read main.c");
    let step5_main = orig_main.replace("? 3U : 1U;", "? 5U : 1U;");
    assert_ne!(orig_main, step5_main);
    edit_file_in_workbench_tab(&wb, vcx, &main_c, step5_main);

    click(vcx, "btn-toolbar-flash-run");
    pump_until(vcx, 3500, |cx| {
        wb.read_with(cx, |w, _| {
            !w.is_workflow_running() && !w.is_building() && !w.flash_panel.is_running()
        })
    });

    assert!(
        std::fs::read_to_string(&main_c)
            .expect("saved main.c")
            .contains("? 5U : 1U;"),
        "top-bar Flash & Run must auto-save dirty main.c"
    );

    let (flash_artifact, flash_record) = wb.read_with(vcx, |w, _| {
        let out = w
            .last_workflow_outcome()
            .expect("CMake FlashAndRun outcome");
        assert!(out.succeeded, "CMake top-bar FlashAndRun failed: {out:?}");
        assert_eq!(out.intent, WorkflowIntent::FlashAndRun);
        assert_eq!(out.target_key.provider, WorkflowProviderKind::Cmake);
        let art = w
            .active_artifact_for_current_target()
            .expect("captured CMake BuildArtifact")
            .clone();
        assert_eq!(
            FilePathKey::from_path(&art.original_elf_path),
            FilePathKey::from_path(&project.join("build/Debug/pinara_f103_minimal.elf"))
        );
        assert!(art.snapshot_elf_path.is_file());
        assert!(art.supports_full_source_debug());
        assert!(art.matches_target_identity(&BuildTargetIdentity::for_cmake(
            "Debug",
            Some("pinara_f103_minimal.elf")
        )));
        let rec = w
            .flash_store
            .latest_for_workspace_sync(&project)
            .expect("read flash store")
            .expect("persisted FlashRecord");
        assert!(rec.is_verified_success(), "{rec:?}");
        assert_eq!(rec.reset_outcome, FlashStepOutcome::Succeeded);
        assert_eq!(rec.artifact_id, art.artifact_id);
        assert_eq!(rec.elf_sha256, art.elf_sha256);
        assert!(w.runtime.device_locks().active_leases().is_empty());
        (art, rec)
    });
    eprintln!(
        "[CMake Flash&Run] record={} artifact={} sha256={} duration={}ms voltage={:?}V device_id={:?}",
        flash_record.record_id,
        flash_artifact.artifact_id,
        flash_artifact.elf_sha256,
        flash_record.duration_ms,
        flash_record.observed_voltage_v,
        flash_record.observed_device_id
    );
    assert_zero_device_processes("cmake-after-flash-run", false);

    let obs_flash = observe_board_via_swd_readonly(
        &openocd_exe,
        &profile_id,
        &flash_artifact.snapshot_elf_path,
        false,
    );
    assert_all_flash_pt_load_segments_match("CMake-FlashAndRun", &obs_flash);
    assert_running_heartbeat_with_step("CMake-FlashAndRun", &obs_flash, 5);

    // 4) Anti-stale compile-error fuse with residual `pinara_f103_minimal.elf` on disk:
    //    introduce syntax error in dirty `main.c` tab -> click BOTH `烧录运行` and `调试` ->
    //    0 device processes spawned and running board firmware is NEVER reset or overwritten!
    let pre_error_tick = obs_flash.sram2.tick_count;
    let broken_main = orig_main.replace("? 3U : 1U;", "? 99U : ;");
    edit_file_in_workbench_tab(&wb, vcx, &main_c, broken_main);

    for btn in ["btn-toolbar-flash-run", "btn-toolbar-debug-run"] {
        click(vcx, btn);
        pump_until(vcx, 2500, |cx| {
            wb.read_with(cx, |w, _| !w.is_workflow_running() && !w.is_building())
        });
        assert!(
            flash_artifact.original_elf_path.is_file()
                && flash_artifact.snapshot_elf_path.is_file(),
            "residual ELF & snapshot must still exist on disk to prove anti-stale fuse"
        );
        wb.read_with(vcx, |w, _| {
            let out = w.last_workflow_outcome().expect("compile-fail outcome");
            assert!(!out.succeeded, "{btn} must fuse on compile error: {out:?}");
            assert!(matches!(
                out.abort_reason,
                Some(WorkflowAbortReason::ConfigureOrBuildFailed {
                    failure_kind: Some(BuildFailureKind::CompileFailed),
                    ..
                })
            ));
            assert_eq!(w.results_tab, Some(ResultsTab::Problems));
            assert!(!w.debug_panel.has_active_session());
            let latest_rec = w
                .flash_store
                .latest_for_workspace_sync(&project)
                .unwrap()
                .unwrap();
            assert_eq!(
                latest_rec.record_id, flash_record.record_id,
                "{btn} compile failure must NEVER write a new FlashRecord"
            );
        });
        assert_zero_device_processes(&format!("cmake-error-fuse-{btn}"), false);
    }

    let obs_after_error = observe_board_via_swd_readonly(
        &openocd_exe,
        &profile_id,
        &flash_artifact.snapshot_elf_path,
        false,
    );
    assert!(
        obs_after_error.sram1.tick_count > pre_error_tick,
        "running STM32F103 firmware must NEVER be reset on compile failure (pre={pre_error_tick:#x}, post={:#x})",
        obs_after_error.sram1.tick_count
    );
    assert_all_flash_pt_load_segments_match("CMake-PostCompileError", &obs_after_error);
    assert_running_heartbeat_with_step("CMake-PostCompileError", &obs_after_error, 5);

    // 5) Restore clean `main.c` (`step = 3U`) in dirty tab, toggle breakpoint at line 26,
    //    and launch top-bar `调试` (`btn-toolbar-debug-run`)!
    edit_file_in_workbench_tab(&wb, vcx, &main_c, orig_main);
    toggle_ui_breakpoint_at_line(&wb, vcx, &main_c, 26);

    click(vcx, "btn-toolbar-debug-run");
    pump_until(vcx, 3500, |cx| {
        wb.read_with(cx, |w, _| !w.is_workflow_running() && !w.is_building())
    });

    let debug_artifact = wb.read_with(vcx, |w, _| {
        let out = w.last_workflow_outcome().expect("CMake DebugMain outcome");
        assert!(out.succeeded, "CMake top-bar DebugMain failed: {out:?}");
        assert_eq!(out.intent, WorkflowIntent::DebugMain);
        let art = w
            .active_artifact_for_current_target()
            .expect("fresh DebugMain BuildArtifact")
            .clone();
        assert_ne!(
            art.elf_sha256, flash_artifact.elf_sha256,
            "rebuilt step=3 ELF must differ from step=5 ELF"
        );
        art
    });

    exercise_halted_main_step_locals_frames_and_resume(
        "CMake-DebugMain",
        &wb,
        vcx,
        &main_c,
        &[22, 23],
        26,
        &[17, 18, 19],
        19,
        3,
        &[("g_boot_magic", EXPECTED_BOOT_MAGIC)],
    );

    let obs_debug = observe_board_via_swd_readonly(
        &openocd_exe,
        &profile_id,
        &debug_artifact.snapshot_elf_path,
        false,
    );
    assert_all_flash_pt_load_segments_match("CMake-AfterDebugMain", &obs_debug);
    assert_running_heartbeat_with_step("CMake-AfterDebugMain", &obs_debug, 3);

    let _ = std::fs::remove_dir_all(&root);
}

/// Test 2: CubeMX-style GNU `Makefile` + `.ioc` + Arm GCC top-bar `Flash & Run`, compile-error
/// anti-stale hardware fuse, raw Flash `PT_LOAD` verification, and top-bar `Debug`.
#[gpui_kit::test]
#[ignore = "requires exclusive STM32F103 + ST-LINK/V2 hardware; exercises CubeMX Makefile GCC top-bar Flash & Run, error fuse, and Debug"]
fn v02_board_02_cubemx_makefile_gcc_top_bar_flash_fuse_and_debug(cx: &mut TestAppContext) {
    let _board_guard = lock_physical_board();
    assert_zero_device_processes("makefile-precheck", true);

    let root = unique_test_dir("v02-board-02-makefile");
    let project = root.join("stm32f103_makefile_c");
    copy_fixture_clean("fixtures/projects/stm32f103_makefile_c", &project);

    let (wb, vcx) = spawn_isolated_workbench(&root, Some(project.clone()), cx);
    pump_until(vcx, 1500, |cx| {
        wb.read_with(cx, |w, _| {
            !w.cmake_project.inspecting
                && w.active_build_provider() == Some(BuildProviderKind::Makefile)
                && w.is_workspace_trust_modal_open()
                && w.detected_ioc_files() == [PathBuf::from("pinara_f103_makefile.ioc")]
        })
    });

    click(vcx, "workspace-trust-modal-trust");

    configure_build_tool(&wb, vcx, LocalToolchainField::GnuMakeExecutable);
    let profile_id = ensure_f103_device_profile_selected(&wb, vcx, "Makefile");
    let openocd_exe = wb.read_with(vcx, |w, _| {
        w.ready_tool_path(ToolKind::OpenOcd).expect("OpenOCD")
    });

    // 1) Dirty edit in `Core/Src/main.c` (`PINARA_TRIGGER_WARNING` + `step = 9U`, line count preserved!)
    let main_c = project.join("Core/Src/main.c");
    let orig_main = std::fs::read_to_string(&main_c).expect("read Makefile main.c");
    let first_line = orig_main.lines().next().expect("line 1");
    let warn_step9_main = orig_main
        .replacen(first_line, "#define PINARA_TRIGGER_WARNING 1", 1)
        .replace("? 3U : 1U;", "? 9U : 1U;");
    edit_file_in_workbench_tab(&wb, vcx, &main_c, warn_step9_main);

    click(vcx, "btn-toolbar-flash-run");
    pump_until(vcx, 3500, |cx| {
        wb.read_with(cx, |w, _| {
            !w.is_workflow_running() && !w.is_building() && !w.flash_panel.is_running()
        })
    });

    let (flash_artifact, flash_record) = wb.read_with(vcx, |w, _| {
        let out = w.last_workflow_outcome().expect("Makefile FlashAndRun");
        assert!(
            out.succeeded,
            "Makefile top-bar FlashAndRun failed: {out:?}"
        );
        assert_eq!(out.target_key.provider, WorkflowProviderKind::Makefile);
        let run = w.last_build_run().expect("Makefile build run");
        assert_eq!(run.status, BuildStatus::SucceededWithWarnings);
        let art = w
            .active_artifact_for_current_target()
            .expect("Makefile BuildArtifact")
            .clone();
        assert_eq!(
            FilePathKey::from_path(&art.original_elf_path),
            FilePathKey::from_path(&project.join("build/pinara_f103_makefile.elf"))
        );
        assert!(art.matches_target_identity(&BuildTargetIdentity::for_makefile("Makefile", "all")));
        let rec = w
            .flash_store
            .latest_for_workspace_sync(&project)
            .unwrap()
            .expect("Makefile FlashRecord");
        assert!(rec.is_verified_success(), "{rec:?}");
        assert_eq!(rec.artifact_id, art.artifact_id);
        assert!(w.runtime.device_locks().active_leases().is_empty());
        (art, rec)
    });
    eprintln!(
        "[Makefile Flash&Run] record={} artifact={} sha256={} duration={}ms",
        flash_record.record_id,
        flash_artifact.artifact_id,
        flash_artifact.elf_sha256,
        flash_record.duration_ms
    );
    assert_zero_device_processes("makefile-after-flash-run", false);

    let obs_flash = observe_board_via_swd_readonly(
        &openocd_exe,
        &profile_id,
        &flash_artifact.snapshot_elf_path,
        false,
    );
    assert_all_flash_pt_load_segments_match("Makefile-FlashAndRun", &obs_flash);
    assert_running_heartbeat_with_step("Makefile-FlashAndRun", &obs_flash, 9);

    // 2) Compile-error fuse while `build/pinara_f103_makefile.elf` remains on disk
    let pre_error_tick = obs_flash.sram2.tick_count;
    let err_main = orig_main
        .replacen(first_line, "#define PINARA_TRIGGER_ERROR 1", 1)
        .replace("? 3U : 1U;", "? 77U : 1U;");
    edit_file_in_workbench_tab(&wb, vcx, &main_c, err_main);

    click(vcx, "btn-toolbar-flash-run");
    pump_until(vcx, 2500, |cx| {
        wb.read_with(cx, |w, _| !w.is_workflow_running() && !w.is_building())
    });
    assert!(flash_artifact.original_elf_path.is_file());
    wb.read_with(vcx, |w, _| {
        let out = w.last_workflow_outcome().unwrap();
        assert!(!out.succeeded);
        assert!(matches!(
            out.abort_reason,
            Some(WorkflowAbortReason::ConfigureOrBuildFailed {
                failure_kind: Some(BuildFailureKind::CompileFailed),
                ..
            })
        ));
        assert_eq!(w.results_tab, Some(ResultsTab::Problems));
        let rec = w
            .flash_store
            .latest_for_workspace_sync(&project)
            .unwrap()
            .unwrap();
        assert_eq!(rec.record_id, flash_record.record_id);
    });
    assert_zero_device_processes("makefile-error-fuse", false);

    let obs_after_err = observe_board_via_swd_readonly(
        &openocd_exe,
        &profile_id,
        &flash_artifact.snapshot_elf_path,
        false,
    );
    assert!(obs_after_err.sram1.tick_count > pre_error_tick);
    assert_running_heartbeat_with_step("Makefile-PostCompileError", &obs_after_err, 9);

    // 3) Fix `Core/Src/main.c` (`step = 11U`), set breakpoint at line 32, click top-bar `调试`
    let step11_main = orig_main.replace("? 3U : 1U;", "? 11U : 1U;");
    edit_file_in_workbench_tab(&wb, vcx, &main_c, step11_main);
    toggle_ui_breakpoint_at_line(&wb, vcx, &main_c, 32);

    click(vcx, "btn-toolbar-debug-run");
    pump_until(vcx, 3500, |cx| {
        wb.read_with(cx, |w, _| !w.is_workflow_running() && !w.is_building())
    });

    let debug_artifact = wb.read_with(vcx, |w, _| {
        let out = w.last_workflow_outcome().expect("Makefile DebugMain");
        assert!(out.succeeded, "Makefile top-bar DebugMain failed: {out:?}");
        w.active_artifact_for_current_target()
            .expect("Makefile DebugMain BuildArtifact")
            .clone()
    });

    exercise_halted_main_step_locals_frames_and_resume(
        "Makefile-DebugMain",
        &wb,
        vcx,
        &main_c,
        &[22, 29],
        32,
        &[17, 18, 19],
        19,
        11,
        &[("g_boot_magic", EXPECTED_BOOT_MAGIC)],
    );

    let obs_debug = observe_board_via_swd_readonly(
        &openocd_exe,
        &profile_id,
        &debug_artifact.snapshot_elf_path,
        false,
    );
    assert_all_flash_pt_load_segments_match("Makefile-AfterDebugMain", &obs_debug);
    assert_running_heartbeat_with_step("Makefile-AfterDebugMain", &obs_debug, 11);

    let _ = std::fs::remove_dir_all(&root);
}

/// Test 3: Keil `UV4.exe -b` (`E:\Keil_v5\UV4\UV4.exe`) top-bar `Flash & Run` across ALL THREE
/// `.uvprojx` targets (`AC5_Debug`, `AC6_Debug`, `AC6_CustomSCT`), verifying:
/// - `UV4.exe` exit code `1` (warnings only) continues to flash & run on hardware (`Red Line #2`);
/// - `UV4.exe` exit code `2` (compile error with residual `.axf` on disk) fuses immediately with
///   zero device processes and preserves the running firmware on the board;
/// - All `PT_LOAD` Flash byte ranges — including `AC6_CustomSCT` dual load regions (`0x08000000`
///   & `0x08000400`) and its 8-byte RW initializer tail (`RW_IRAM1` + `RW_IRAM_FAST`) — match on chip.
#[gpui_kit::test]
#[ignore = "requires exclusive STM32F103 + ST-LINK/V2 + local Keil UV4.exe; exercises AC5/AC6/CustomSCT top-bar Flash & Run, exit-1 warning, and error fuse"]
fn v02_board_03_keil_uv4_top_bar_flash_all_targets_warn_exit1_error_fuse_and_raw_flash(
    cx: &mut TestAppContext,
) {
    let _board_guard = lock_physical_board();
    assert_zero_device_processes("keil-flash-precheck", true);

    let root = unique_test_dir("v02-board-03-keil-flash");
    let project = root.join("stm32f103_keil_c");
    copy_fixture_clean("fixtures/projects/stm32f103_keil_c", &project);

    let (wb, vcx) = spawn_isolated_workbench(&root, None, cx);
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.open_project_file(project.join("pinara_f103_keil.uvprojx"), window, cx);
        });
    });
    pump_until(vcx, 1500, |cx| {
        wb.read_with(cx, |w, _| {
            !w.cmake_project.inspecting
                && w.cmake_project.keil_project.is_some()
                && w.active_build_provider() == Some(BuildProviderKind::KeilUvprojx)
                && w.is_workspace_trust_modal_open()
        })
    });

    click(vcx, "workspace-trust-modal-trust");

    configure_build_tool(&wb, vcx, LocalToolchainField::Uv4Executable);
    let profile_id = ensure_f103_device_profile_selected(&wb, vcx, "Keil");
    let openocd_exe = wb.read_with(vcx, |w, _| {
        w.ready_tool_path(ToolKind::OpenOcd).expect("OpenOCD")
    });

    let main_c = project.join("Core/Src/main.c");
    let orig_main = std::fs::read_to_string(&main_c).expect("read Keil main.c");
    let first_line = orig_main.lines().next().expect("line 1");

    // --- 3a) `AC5_Debug` with `PINARA_TRIGGER_WARNING` (`UV4.exe -b` exit code `1`) + `step = 7U` ---
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.select_keil_target("AC5_Debug".into(), window, cx);
        });
    });
    let ac5_warn_src = orig_main
        .replacen(first_line, "#define PINARA_TRIGGER_WARNING 1", 1)
        .replace("? 3U : 1U;", "? 7U : 1U;");
    edit_file_in_workbench_tab(&wb, vcx, &main_c, ac5_warn_src);

    click(vcx, "btn-toolbar-flash-run");
    pump_until(vcx, 4000, |cx| {
        wb.read_with(cx, |w, _| {
            !w.is_workflow_running() && !w.is_building() && !w.flash_panel.is_running()
        })
    });

    let (ac5_artifact, ac5_record) = wb.read_with(vcx, |w, _| {
        let out = w.last_workflow_outcome().expect("AC5_Debug FlashAndRun");
        assert!(
            out.succeeded,
            "Keil AC5_Debug warning exit-1 MUST succeed in top-bar FlashAndRun: {out:?}"
        );
        let run = w.last_build_run().expect("AC5_Debug build summary");
        assert_eq!(
            run.exit_code,
            Some(1),
            "expected UV4 exit code 1 for warning-only AC5 build"
        );
        assert_eq!(run.status, BuildStatus::SucceededWithWarnings);
        let art = w
            .active_artifact_for_current_target()
            .expect("AC5_Debug BuildArtifact")
            .clone();
        assert_eq!(
            FilePathKey::from_path(&art.original_elf_path),
            FilePathKey::from_path(&project.join("build/ac5_debug/pinara_f103_ac5.axf"))
        );
        assert!(art.supports_full_source_debug());
        assert!(art.matches_target_identity(&BuildTargetIdentity::for_keil(
            "pinara_f103_keil.uvprojx",
            "AC5_Debug"
        )));
        let rec = w
            .flash_store
            .latest_for_workspace_sync(&project)
            .unwrap()
            .expect("AC5 FlashRecord");
        assert!(rec.is_verified_success(), "{rec:?}");
        assert_eq!(rec.artifact_id, art.artifact_id);
        (art, rec)
    });
    eprintln!(
        "[Keil AC5_Debug Flash&Run] exit=1 record={} artifact={} sha256={} bytes={} duration={}ms",
        ac5_record.record_id,
        ac5_artifact.artifact_id,
        ac5_artifact.elf_sha256,
        ac5_artifact.elf_byte_len,
        ac5_record.duration_ms
    );
    assert_zero_device_processes("keil-ac5-after-flash", true);

    let obs_ac5 = observe_board_via_swd_readonly(
        &openocd_exe,
        &profile_id,
        &ac5_artifact.snapshot_elf_path,
        false,
    );
    assert_all_flash_pt_load_segments_match("Keil-AC5_Debug-FlashAndRun", &obs_ac5);
    assert_running_heartbeat_with_step("Keil-AC5_Debug-FlashAndRun", &obs_ac5, 7);

    // --- 3b) Keil compile-error fuse (`UV4.exe -b` exit code `2` with residual `.axf` on disk) ---
    let pre_err_tick = obs_ac5.sram2.tick_count;
    let ac5_err_src = orig_main
        .replacen(first_line, "#define PINARA_TRIGGER_ERROR 1", 1)
        .replace("? 3U : 1U;", "? 91U : 1U;");
    edit_file_in_workbench_tab(&wb, vcx, &main_c, ac5_err_src);

    for btn in ["btn-toolbar-flash-run", "btn-toolbar-debug-run"] {
        click(vcx, btn);
        pump_until(vcx, 3500, |cx| {
            wb.read_with(cx, |w, _| !w.is_workflow_running() && !w.is_building())
        });
        // Note: Real `UV4.exe -b` unlinks `build/ac5_debug/pinara_f103_ac5.axf` when emitting
        // `Target not created.` (exit code 2), while Pinara's `ArtifactStore` pinned snapshot
        // (`ac5_artifact.snapshot_elf_path`) and `last_successful_build` remain intact on disk.
        // We also seed a stale `.axf` back at `original_elf_path` before the second click so both
        // residual paths (`ArtifactStore` snapshot + on-disk `.axf` pre-build) are exercised!
        assert!(
            ac5_artifact.snapshot_elf_path.is_file(),
            "prior ArtifactStore .axf snapshot must remain on disk to prove anti-stale fuse"
        );
        let _ = std::fs::copy(
            &ac5_artifact.snapshot_elf_path,
            &ac5_artifact.original_elf_path,
        );
        wb.read_with(vcx, |w, _| {
            let run = w.last_build_run().expect("AC5 failed build summary");
            assert_eq!(run.exit_code, Some(2));
            let out = w.last_workflow_outcome().unwrap();
            assert!(!out.succeeded);
            assert!(matches!(
                out.abort_reason,
                Some(WorkflowAbortReason::ConfigureOrBuildFailed {
                    failure_kind: Some(BuildFailureKind::CompileFailed),
                    ..
                })
            ));
            assert_eq!(w.results_tab, Some(ResultsTab::Problems));
            let rec = w
                .flash_store
                .latest_for_workspace_sync(&project)
                .unwrap()
                .unwrap();
            assert_eq!(rec.record_id, ac5_record.record_id);
        });
        assert_zero_device_processes(&format!("keil-ac5-error-fuse-{btn}"), true);
    }

    let obs_ac5_post_err = observe_board_via_swd_readonly(
        &openocd_exe,
        &profile_id,
        &ac5_artifact.snapshot_elf_path,
        false,
    );
    assert!(obs_ac5_post_err.sram1.tick_count > pre_err_tick);
    assert_running_heartbeat_with_step("Keil-AC5_Debug-PostErrorFuse", &obs_ac5_post_err, 7);

    // --- 3c) `AC6_Debug` with `PINARA_TRIGGER_WARNING` (`UV4.exe -b` exit code `1`) + `step = 13U` ---
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.select_keil_target("AC6_Debug".into(), window, cx);
        });
    });
    let ac6_warn_src = orig_main
        .replacen(first_line, "#define PINARA_TRIGGER_WARNING 1", 1)
        .replace("? 3U : 1U;", "? 13U : 1U;");
    edit_file_in_workbench_tab(&wb, vcx, &main_c, ac6_warn_src);

    click(vcx, "btn-toolbar-flash-run");
    pump_until(vcx, 4000, |cx| {
        wb.read_with(cx, |w, _| {
            !w.is_workflow_running() && !w.is_building() && !w.flash_panel.is_running()
        })
    });

    let (ac6_artifact, ac6_record) = wb.read_with(vcx, |w, _| {
        let out = w.last_workflow_outcome().expect("AC6_Debug FlashAndRun");
        assert!(out.succeeded, "Keil AC6_Debug FlashAndRun failed: {out:?}");
        let run = w.last_build_run().unwrap();
        assert_eq!(run.exit_code, Some(1));
        assert_eq!(run.status, BuildStatus::SucceededWithWarnings);
        let art = w.active_artifact_for_current_target().unwrap().clone();
        assert_eq!(
            FilePathKey::from_path(&art.original_elf_path),
            FilePathKey::from_path(&project.join("build/ac6_debug/pinara_f103_ac6.axf"))
        );
        let rec = w
            .flash_store
            .latest_for_workspace_sync(&project)
            .unwrap()
            .unwrap();
        assert!(rec.is_verified_success());
        assert_eq!(rec.artifact_id, art.artifact_id);
        (art, rec)
    });
    eprintln!(
        "[Keil AC6_Debug Flash&Run] exit=1 record={} artifact={} sha256={} bytes={} duration={}ms",
        ac6_record.record_id,
        ac6_artifact.artifact_id,
        ac6_artifact.elf_sha256,
        ac6_artifact.elf_byte_len,
        ac6_record.duration_ms
    );
    assert_zero_device_processes("keil-ac6-after-flash", true);

    let obs_ac6 = observe_board_via_swd_readonly(
        &openocd_exe,
        &profile_id,
        &ac6_artifact.snapshot_elf_path,
        false,
    );
    assert_all_flash_pt_load_segments_match("Keil-AC6_Debug-FlashAndRun", &obs_ac6);
    assert_running_heartbeat_with_step("Keil-AC6_Debug-FlashAndRun", &obs_ac6, 13);

    // --- 3d) `AC6_CustomSCT` (switching from `AC6_Debug`, `g_fast_step_seed = 19U`, verifying dual `PT_LOAD` & tail 8 bytes) ---
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.select_keil_target("AC6_CustomSCT".into(), window, cx);
        });
    });
    let sct_src = orig_main.replace("g_fast_step_seed = 3U;", "g_fast_step_seed = 19U;");
    assert_ne!(orig_main, sct_src);
    edit_file_in_workbench_tab(&wb, vcx, &main_c, sct_src);

    click(vcx, "btn-toolbar-flash-run");
    pump_until(vcx, 4000, |cx| {
        wb.read_with(cx, |w, _| {
            !w.is_workflow_running() && !w.is_building() && !w.flash_panel.is_running()
        })
    });

    let (sct_artifact, sct_record) = wb.read_with(vcx, |w, _| {
        let out = w
            .last_workflow_outcome()
            .expect("AC6_CustomSCT FlashAndRun");
        assert!(
            out.succeeded,
            "Keil AC6_CustomSCT FlashAndRun failed: {out:?}"
        );
        let run = w.last_build_run().unwrap();
        assert_eq!(run.exit_code, Some(0));
        assert_eq!(run.status, BuildStatus::Succeeded);
        let art = w.active_artifact_for_current_target().unwrap().clone();
        assert_eq!(
            FilePathKey::from_path(&art.original_elf_path),
            FilePathKey::from_path(
                &project.join("build/ac6_custom_sct/pinara_f103_custom_sct.axf")
            )
        );
        let rec = w
            .flash_store
            .latest_for_workspace_sync(&project)
            .unwrap()
            .unwrap();
        assert!(rec.is_verified_success());
        assert_eq!(rec.artifact_id, art.artifact_id);
        (art, rec)
    });
    eprintln!(
        "[Keil AC6_CustomSCT Flash&Run] exit=0 record={} artifact={} sha256={} bytes={} duration={}ms",
        sct_record.record_id,
        sct_artifact.artifact_id,
        sct_artifact.elf_sha256,
        sct_artifact.elf_byte_len,
        sct_record.duration_ms
    );
    assert_zero_device_processes("keil-sct-after-flash", true);

    let obs_sct = observe_board_via_swd_readonly(
        &openocd_exe,
        &profile_id,
        &sct_artifact.snapshot_elf_path,
        true,
    );
    assert_eq!(
        obs_sct.segment_diffs.len(),
        2,
        "AC6_CustomSCT must expose 2 Flash PT_LOAD segments (LR_FLASH_VEC @ 0x08000000 & LR_FLASH_APP @ 0x08000400)"
    );
    // Explicitly check the tail 8 bytes of PT_LOAD[1] (`g_boot_magic = 0x50494E41` + `g_fast_step_seed = 19`)
    let seg1 = &obs_sct.segment_diffs[1];
    assert_eq!(seg1.paddr, 0x0800_0400);
    assert!(seg1.expected_bytes.len() >= 8);
    let expected_tail_8 = [0x41, 0x4E, 0x49, 0x50, 19, 0x00, 0x00, 0x00];
    assert_eq!(
        &seg1.expected_bytes[seg1.expected_bytes.len() - 8..],
        &expected_tail_8,
        "AC6_CustomSCT PT_LOAD[1] tail 8 bytes must encode g_boot_magic + g_fast_step_seed=19"
    );
    assert_all_flash_pt_load_segments_match("Keil-AC6_CustomSCT-FlashAndRun", &obs_sct);
    assert_running_heartbeat_with_step("Keil-AC6_CustomSCT-FlashAndRun", &obs_sct, 19);

    let fast1 = obs_sct.fast_sram1.expect("RW_IRAM_FAST sample 1");
    let fast2 = obs_sct.fast_sram2.expect("RW_IRAM_FAST sample 2");
    assert_eq!(fast1.fast_step_seed, 19);
    assert_eq!(fast2.fast_step_seed, 19);
    assert!(
        fast2.fast_loop_hits > fast1.fast_loop_hits,
        "g_fast_loop_hits @ 0x20004004 must advance while g_sct_banner_word != 0 ({} -> {})",
        fast1.fast_loop_hits,
        fast2.fast_loop_hits
    );

    let _ = std::fs::remove_dir_all(&root);
}

/// Shared driver for Keil `.uvprojx` top-bar `Debug` (`btn-toolbar-debug-run`) acceptance after
/// switching from a different baseline firmware on the physical STM32F103.
///
/// Never uses raw OpenOCD/GDB flashing to paper over `-target-download` / scatter bugs:
/// if top-bar `Debug` fails (or leaves any `PT_LOAD` tail bytes unprogrammed), captures full
/// read-only SWD forensic Flash diff evidence and fails the target assertion explicitly.
fn run_keil_target_top_bar_debug_after_firmware_switch(
    tag: &str,
    target_name: &'static str,
    expected_axf_rel: &str,
    expected_step: u32,
    is_custom_sct: bool,
    cx: &mut TestAppContext,
) {
    let _board_guard = lock_physical_board();
    assert_zero_device_processes(&format!("{tag}-precheck"), true);

    let root = unique_test_dir(tag);
    let cmake_seed_dir = root.join("seed_cmake");
    let keil_dir = root.join("stm32f103_keil_c");
    copy_fixture_clean("fixtures/projects/stm32f103_minimal_c", &cmake_seed_dir);
    copy_fixture_clean("fixtures/projects/stm32f103_keil_c", &keil_dir);

    let (wb, vcx) = spawn_isolated_workbench(&root, None, cx);

    // Step 1: Flash CMake GCC (`step = 3`) via normal top-bar `烧录运行` so STM32F103 Flash holds
    // a genuinely different firmware before switching to this Keil `.axf` target!
    let (openocd_exe, profile_id, _) =
        seed_baseline_cmake_firmware_via_top_bar(&wb, vcx, &cmake_seed_dir);

    // Step 2: Switch workspace in the same workbench to Keil `.uvprojx` via `open_project_file`
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.open_project_file(keil_dir.join("pinara_f103_keil.uvprojx"), window, cx);
        });
    });
    pump_until(vcx, 1500, |cx| {
        wb.read_with(cx, |w, _| {
            !w.cmake_project.inspecting
                && w.cmake_project.keil_project.is_some()
                && w.is_workspace_trust_modal_open()
        })
    });
    click(vcx, "workspace-trust-modal-trust");

    configure_build_tool(&wb, vcx, LocalToolchainField::Uv4Executable);
    vcx.update(|window, cx| {
        wb.update(cx, |w, cx| {
            w.select_keil_target(target_name.to_string(), window, cx);
        });
    });
    pump_until(vcx, 1200, |cx| {
        wb.read_with(cx, |w, _| {
            !w.cmake_project.saving_local_config && !w.cmake_project.generating_derived_db
        })
    });
    let _ = ensure_f103_device_profile_selected(&wb, vcx, target_name);

    // Step 3: Edit dirty `Core/Src/main.c` with target-specific `expected_step`, set breakpoint at
    // line 46 (`g_last_sum = pinara_accumulate(g_last_sum, step);`), and click top-bar `调试`!
    let main_c = keil_dir.join("Core/Src/main.c");
    let orig_main = std::fs::read_to_string(&main_c).expect("read Keil main.c");
    let edited_main = if is_custom_sct {
        orig_main.replace(
            "g_fast_step_seed = 3U;",
            &format!("g_fast_step_seed = {expected_step}U;"),
        )
    } else {
        orig_main.replace("? 3U : 1U;", &format!("? {expected_step}U : 1U;"))
    };
    assert_ne!(orig_main, edited_main);
    edit_file_in_workbench_tab(&wb, vcx, &main_c, edited_main);
    toggle_ui_breakpoint_at_line(&wb, vcx, &main_c, 46);

    click(vcx, "btn-toolbar-debug-run");
    pump_until(vcx, 4500, |cx| {
        wb.read_with(cx, |w, _| !w.is_workflow_running() && !w.is_building())
    });

    let (outcome, artifact, debug_status) = wb.read_with(vcx, |w, _| {
        let out = w
            .last_workflow_outcome()
            .expect("Keil DebugMain outcome")
            .clone();
        let art = w
            .active_artifact_for_current_target()
            .expect("Keil DebugMain captured BuildArtifact")
            .clone();
        assert_eq!(
            FilePathKey::from_path(&art.original_elf_path),
            FilePathKey::from_path(&keil_dir.join(expected_axf_rel))
        );
        assert!(art.supports_full_source_debug());
        (out, art, w.debug_panel.status.clone())
    });

    // If `DebugMain` failed (e.g. `-target-download` + `verify_image` scatter/RW tail mismatch),
    // wait for session cleanup, capture exact on-chip Flash `PT_LOAD` bytes via read-only SWD,
    // and fail with complete forensic evidence!
    if !outcome.succeeded {
        pump_until(vcx, 1500, |cx| {
            wb.read_with(cx, |w, _| {
                !w.debug_panel.has_active_session()
                    && w.runtime.device_locks().active_leases().is_empty()
            })
        });
        assert_zero_device_processes(&format!("{tag}-after-debug-launch-failure"), true);
        let forensic = observe_board_via_swd_readonly(
            &openocd_exe,
            &profile_id,
            &artifact.snapshot_elf_path,
            is_custom_sct,
        );
        let diff_lines: Vec<String> = forensic
            .segment_diffs
            .iter()
            .map(SwdSegmentDiff::format_summary)
            .collect();
        eprintln!(
            "[FORENSIC][{target_name} DebugMain FAILED]\n  outcome={outcome:?}\n  debug_status='{}'\n  artifact={} ({})\n  on-chip PT_LOAD Flash audit:\n    {}",
            debug_status,
            artifact.artifact_id,
            artifact.snapshot_elf_path.display(),
            diff_lines.join("\n    ")
        );
        panic!(
            "Keil `{target_name}` top-bar Debug (`btn-toolbar-debug-run`) failed after firmware switch:\n  abort_reason={:?}\n  debug_status='{}'\n  on-chip PT_LOAD Flash audit:\n    {}",
            outcome.abort_reason,
            debug_status,
            diff_lines.join("\n    ")
        );
    }

    let mut extra_checks = vec![("g_boot_magic", EXPECTED_BOOT_MAGIC)];
    if is_custom_sct {
        extra_checks.push(("g_sct_banner_word", EXPECTED_SCT_BANNER_WORD));
        extra_checks.push(("g_fast_step_seed", expected_step));
    }

    // AC5 assigns the return instruction to the closing brace, AC6 to the return statement.
    let return_line = if target_name == "AC5_Debug" { 29 } else { 28 };
    exercise_halted_main_step_locals_frames_and_resume(
        target_name,
        &wb,
        vcx,
        &main_c,
        &[31, 32, 40, 42],
        46,
        &[26, 27, return_line],
        return_line,
        expected_step,
        &extra_checks,
    );

    let obs_after = observe_board_via_swd_readonly(
        &openocd_exe,
        &profile_id,
        &artifact.snapshot_elf_path,
        is_custom_sct,
    );
    if is_custom_sct {
        let seg1 = &obs_after.segment_diffs[1];
        let expected_tail_8 = [
            0x41,
            0x4E,
            0x49,
            0x50,
            u8::try_from(expected_step).unwrap(),
            0x00,
            0x00,
            0x00,
        ];
        assert_eq!(
            &seg1.expected_bytes[seg1.expected_bytes.len() - 8..],
            &expected_tail_8
        );
    }
    assert_all_flash_pt_load_segments_match(
        &format!("Keil-{target_name}-AfterDebugMain"),
        &obs_after,
    );
    assert_running_heartbeat_with_step(
        &format!("Keil-{target_name}-AfterDebugMain"),
        &obs_after,
        expected_step,
    );
    if is_custom_sct {
        let f1 = obs_after.fast_sram1.expect("RW_IRAM_FAST sample 1");
        let f2 = obs_after.fast_sram2.expect("RW_IRAM_FAST sample 2");
        assert_eq!(f2.fast_step_seed, expected_step);
        assert!(f2.fast_loop_hits > f1.fast_loop_hits);
    }

    let _ = std::fs::remove_dir_all(&root);
}

/// Test 4: Keil `AC5_Debug` (DWARF v3) top-bar `Debug` after switching from CMake GCC firmware.
#[gpui_kit::test]
#[ignore = "requires exclusive STM32F103 + ST-LINK/V2 + local Keil UV4.exe; exercises AC5_Debug top-bar Debug after firmware switch"]
fn v02_board_04_keil_ac5_top_bar_debug_after_firmware_switch(cx: &mut TestAppContext) {
    run_keil_target_top_bar_debug_after_firmware_switch(
        "v02-board-04-keil-ac5-dbg",
        "AC5_Debug",
        "build/ac5_debug/pinara_f103_ac5.axf",
        7,
        false,
        cx,
    );
}

/// Test 5: Keil `AC6_Debug` (DWARF v4) top-bar `Debug` after switching from CMake GCC firmware.
#[gpui_kit::test]
#[ignore = "requires exclusive STM32F103 + ST-LINK/V2 + local Keil UV4.exe; exercises AC6_Debug top-bar Debug after firmware switch"]
fn v02_board_05_keil_ac6_top_bar_debug_after_firmware_switch(cx: &mut TestAppContext) {
    run_keil_target_top_bar_debug_after_firmware_switch(
        "v02-board-05-keil-ac6-dbg",
        "AC6_Debug",
        "build/ac6_debug/pinara_f103_ac6.axf",
        13,
        false,
        cx,
    );
}

/// Test 6: Keil `AC6_CustomSCT` (`Linker/stm32f103_custom.sct` dual load regions + 8-byte RW
/// initializer tail) top-bar `Debug` after switching from CMake GCC firmware.
#[gpui_kit::test]
#[ignore = "requires exclusive STM32F103 + ST-LINK/V2 + local Keil UV4.exe; exercises AC6_CustomSCT scatter top-bar Debug and verifies Flash tail 8 bytes"]
fn v02_board_06_keil_ac6_custom_sct_top_bar_debug_verifies_flash_tail_8_bytes(
    cx: &mut TestAppContext,
) {
    run_keil_target_top_bar_debug_after_firmware_switch(
        "v02-board-06-keil-sct-dbg",
        "AC6_CustomSCT",
        "build/ac6_custom_sct/pinara_f103_custom_sct.axf",
        17,
        true,
        cx,
    );
}

/// Test 7: Final board cleanup & default heartbeat restoration (`stm32f103_minimal_c`, `Debug`,
/// `g_boot_magic = 0x50494E41`, `step = 3`) via top-bar `Flash & Run`, confirming zero active
/// device leases and zero lingering `openocd` / `arm-none-eabi-gdb` / `UV4` processes.
#[gpui_kit::test]
#[ignore = "requires exclusive STM32F103 + ST-LINK/V2 hardware; restores default F103 heartbeat firmware and verifies probe/lock release"]
fn v02_board_07_restore_default_f103_heartbeat_and_release_locks(cx: &mut TestAppContext) {
    let _board_guard = lock_physical_board();
    assert_zero_device_processes("restore-heartbeat-precheck", true);

    let root = unique_test_dir("v02-board-07-restore-heartbeat");
    let cmake_dir = root.join("stm32f103_minimal_c");
    copy_fixture_clean("fixtures/projects/stm32f103_minimal_c", &cmake_dir);

    let (wb, vcx) = spawn_isolated_workbench(&root, None, cx);
    let (openocd_exe, profile_id, artifact) =
        seed_baseline_cmake_firmware_via_top_bar(&wb, vcx, &cmake_dir);

    let obs = observe_board_via_swd_readonly(
        &openocd_exe,
        &profile_id,
        &artifact.snapshot_elf_path,
        false,
    );
    assert_all_flash_pt_load_segments_match("RestoreDefaultHeartbeat", &obs);
    assert_running_heartbeat_with_step("RestoreDefaultHeartbeat", &obs, 3);
    wb.read_with(vcx, |w, _| {
        assert!(w.runtime.device_locks().active_leases().is_empty());
    });
    assert_zero_device_processes("restore-heartbeat-final", true);

    let _ = std::fs::remove_dir_all(&root);
}
