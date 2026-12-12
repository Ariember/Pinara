use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use pinara_core::{
    ConnectedProbe, DeviceBackendKind, DeviceBackendPreference, DeviceBackendRouter,
    DeviceBackendToolKind, DeviceOperationKind, DiagnosticsSummary, FlashFailureKind, FlashOptions,
    FlashStatus, FlashStepOutcome, LocalProjectConfig, ObservedStLinkTarget, ProbeKind,
    ProbeSelector, ProbeUsbInterfaceKind, ProgramImageFormat, SourceStateSummary,
    StLinkMaintenanceAction, StLinkMaintenanceConfirmation, Stm32FamilyKind, SupportTier,
    TargetChipSpec, TaskId, ToolCandidate, ToolDetectionEntry, ToolKind, ToolPathSource,
    ToolProbeStatus, ToolchainProbeReport, UserToolsConfig, WorkspaceEpoch, WorkspaceId,
    find_target_chip, infer_chip_name_from_cube_ioc, resolve_target_chip_with_assets,
    validate_load_segments_for_chip,
};
use pinara_engine::debug::{
    DebugCommand, DebugControls, DebugEvent, DebugMode, DebugState, RoutedDebugRequest, StopPolicy,
    run_routed_interactive_debug_session, verify_multi_segment_openocd_report,
};
use pinara_engine::flash::{
    DeviceLockRegistry, ProbeCheckRequest, ProbeInventory, ProbeResolution, RawUsbProbeCandidate,
    RoutedFlashRequest, StLinkMaintenanceInspectRequest, StLinkMaintenanceRequest,
    StLinkMaintenanceSession, deduplicate_usb_probe_candidates, enumerate_probes,
    run_openocd_probe_check_with_scripts, run_routed_flash_pipeline, run_stlink_maintenance,
};
use pinara_engine::persistence::{
    ArtifactCaptureInput, ArtifactStore, FlashRecordStore, LocalProjectConfigStore,
    ProgramImageInput,
};
use pinara_engine::process::CancelToken;
use pinara_engine::tools::{ToolDiscoveryOptions, probe_toolchains};
use tokio::sync::{mpsc, oneshot};

fn unique_temp_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "pinara-v02-dev-{tag}-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

/// Builds a synthetic 32-bit little-endian ARM `ET_EXEC` ELF/AXF with custom `PT_LOAD` segments
/// and custom named sections (e.g. `.debug_info`, `.debug_line`, `.zdebug_line`, `.symtab`).
struct SyntheticArmElfBuilder {
    entry: u32,
    phdrs: Vec<(u32, u32, Vec<u8>, u32, u32)>, // (vaddr, paddr, file_bytes, memsz, flags)
    sections: Vec<(String, u32, u32, Vec<u8>)>, // (name, sh_type, sh_flags, bytes)
}

impl SyntheticArmElfBuilder {
    fn new(entry: u32) -> Self {
        Self {
            entry,
            phdrs: Vec::new(),
            sections: Vec::new(),
        }
    }

    fn add_pt_load(
        mut self,
        vaddr: u32,
        paddr: u32,
        file_bytes: Vec<u8>,
        memsz: u32,
        flags: u32,
    ) -> Self {
        self.phdrs.push((vaddr, paddr, file_bytes, memsz, flags));
        self
    }

    fn add_section(mut self, name: &str, sh_type: u32, sh_flags: u32, bytes: Vec<u8>) -> Self {
        self.sections
            .push((name.to_string(), sh_type, sh_flags, bytes));
        self
    }

    fn build(self) -> Vec<u8> {
        const EHDR_SIZE: usize = 52;
        const PHDR_SIZE: usize = 32;
        const SHDR_SIZE: usize = 40;
        const PT_LOAD: u32 = 1;
        const SHT_STRTAB: u32 = 3;

        let phoff = EHDR_SIZE;
        let mut cursor = phoff + self.phdrs.len() * PHDR_SIZE;

        let mut ph_offsets = Vec::with_capacity(self.phdrs.len());
        for (_, _, data, _, _) in &self.phdrs {
            while !cursor.is_multiple_of(4) {
                cursor += 1;
            }
            ph_offsets.push(cursor as u32);
            cursor += data.len();
        }

        let mut shstrtab = vec![0u8];
        let mut sec_meta = Vec::with_capacity(self.sections.len());
        for (name, sh_type, sh_flags, data) in &self.sections {
            while !cursor.is_multiple_of(4) {
                cursor += 1;
            }
            let name_off = shstrtab.len() as u32;
            shstrtab.extend_from_slice(name.as_bytes());
            shstrtab.push(0);
            let data_off = cursor as u32;
            cursor += data.len();
            sec_meta.push((name_off, *sh_type, *sh_flags, data_off, data.len() as u32));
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
        // Section 0 = NULL, 1..=N = custom sections, N+1 = .shstrtab
        let shnum = (self.sections.len() + 2) as u16;
        let shstrndx = (self.sections.len() + 1) as u16;
        let total_len = cursor + (shnum as usize) * SHDR_SIZE;

        let mut buf = vec![0u8; total_len];
        // ELF32 header
        buf[0..4].copy_from_slice(b"\x7fELF");
        buf[4] = 1; // ELFCLASS32
        buf[5] = 1; // ELFDATA2LSB
        buf[6] = 1; // EV_CURRENT
        buf[16..18].copy_from_slice(&2u16.to_le_bytes()); // ET_EXEC
        buf[18..20].copy_from_slice(&40u16.to_le_bytes()); // EM_ARM
        buf[20..24].copy_from_slice(&1u32.to_le_bytes());
        buf[24..28].copy_from_slice(&self.entry.to_le_bytes());
        buf[28..32].copy_from_slice(&(phoff as u32).to_le_bytes());
        buf[32..36].copy_from_slice(&shoff.to_le_bytes());
        buf[36..40].copy_from_slice(&0x0500_0200u32.to_le_bytes()); // EF_ARM_EABI_VER5
        buf[40..42].copy_from_slice(&(EHDR_SIZE as u16).to_le_bytes());
        buf[42..44].copy_from_slice(&(PHDR_SIZE as u16).to_le_bytes());
        buf[44..46].copy_from_slice(&(self.phdrs.len() as u16).to_le_bytes());
        buf[46..48].copy_from_slice(&(SHDR_SIZE as u16).to_le_bytes());
        buf[48..50].copy_from_slice(&shnum.to_le_bytes());
        buf[50..52].copy_from_slice(&shstrndx.to_le_bytes());

        // Program headers + payload
        for (i, (vaddr, paddr, data, memsz, flags)) in self.phdrs.iter().enumerate() {
            let p = phoff + i * PHDR_SIZE;
            let off = ph_offsets[i];
            let filesz = data.len() as u32;
            buf[p..p + 4].copy_from_slice(&PT_LOAD.to_le_bytes());
            buf[p + 4..p + 8].copy_from_slice(&off.to_le_bytes());
            buf[p + 8..p + 12].copy_from_slice(&vaddr.to_le_bytes());
            buf[p + 12..p + 16].copy_from_slice(&paddr.to_le_bytes());
            buf[p + 16..p + 20].copy_from_slice(&filesz.to_le_bytes());
            buf[p + 20..p + 24].copy_from_slice(&(*memsz).max(filesz).to_le_bytes());
            buf[p + 24..p + 28].copy_from_slice(&flags.to_le_bytes());
            buf[p + 28..p + 32].copy_from_slice(&4u32.to_le_bytes());
            if !data.is_empty() {
                let start = off as usize;
                buf[start..start + data.len()].copy_from_slice(data);
            }
        }

        // Section payloads
        for ((_, _, _, data), (_, _, _, off, _)) in self.sections.iter().zip(sec_meta.iter()) {
            let start = *off as usize;
            buf[start..start + data.len()].copy_from_slice(data);
        }
        buf[shstr_off as usize..shstr_off as usize + shstrtab.len()].copy_from_slice(&shstrtab);

        let write_shdr =
            |buf: &mut [u8], idx: usize, name: u32, ty: u32, flags: u32, off: u32, size: u32| {
                let s = (shoff as usize) + idx * SHDR_SIZE;
                buf[s..s + 4].copy_from_slice(&name.to_le_bytes());
                buf[s + 4..s + 8].copy_from_slice(&ty.to_le_bytes());
                buf[s + 8..s + 12].copy_from_slice(&flags.to_le_bytes());
                buf[s + 16..s + 20].copy_from_slice(&off.to_le_bytes());
                buf[s + 20..s + 24].copy_from_slice(&size.to_le_bytes());
                buf[s + 32..s + 36].copy_from_slice(&4u32.to_le_bytes());
            };
        for (i, &(name_off, ty, flags, off, size)) in sec_meta.iter().enumerate() {
            write_shdr(&mut buf, i + 1, name_off, ty, flags, off, size);
        }
        write_shdr(
            &mut buf,
            self.sections.len() + 1,
            shstr_name_off,
            SHT_STRTAB,
            0,
            shstr_off,
            shstrtab.len() as u32,
        );
        buf
    }
}

/// Minimal valid 32-bit DWARF compilation-unit + root `DW_TAG_compile_unit` DIE for version 2..=5.
fn dwarf_cu_bytes(version: u16) -> Vec<u8> {
    let mut cu_body = Vec::new();
    cu_body.extend_from_slice(&version.to_le_bytes());
    if version >= 5 {
        cu_body.push(0x01); // DW_UT_compile
        cu_body.push(4); // address_size
        cu_body.extend_from_slice(&0u32.to_le_bytes()); // debug_abbrev_offset
    } else {
        cu_body.extend_from_slice(&0u32.to_le_bytes()); // debug_abbrev_offset
        cu_body.push(4); // address_size
    }
    cu_body.push(1); // root DIE abbrev #1
    let mut cu = Vec::with_capacity(4 + cu_body.len());
    cu.extend_from_slice(&(cu_body.len() as u32).to_le_bytes());
    cu.extend_from_slice(&cu_body);
    cu
}

/// Minimal `.debug_abbrev` table defining abbrev #1 (`DW_TAG_compile_unit`, no children).
fn dwarf_abbrev_bytes() -> Vec<u8> {
    vec![1, 0x11, 0x00, 0, 0, 0]
}

/// Minimal 32-bit DWARF line program with a source row for version 2..=5.
fn dwarf_line_bytes(version: u16) -> Vec<u8> {
    let mut hdr = Vec::new();
    hdr.push(2); // min_inst_len
    if version >= 4 {
        hdr.push(1); // max_ops_per_inst
    }
    hdr.push(1); // default_is_stmt
    hdr.push((-5i8) as u8); // line_base
    hdr.push(14); // line_range
    hdr.push(5);
    hdr.extend_from_slice(&[0, 1, 1, 1]);
    if version >= 5 {
        hdr.extend_from_slice(b"\x01\x01\x08\x01src\0\x01\x01\x08\x01main.c\0");
    } else {
        hdr.push(0);
        hdr.extend_from_slice(b"main.c\0\x00\x00\x00");
        hdr.push(0);
    }
    let mut unit = Vec::new();
    unit.extend_from_slice(&version.to_le_bytes());
    if version >= 5 {
        unit.extend_from_slice(&[4, 0]);
    }
    unit.extend_from_slice(&(hdr.len() as u32).to_le_bytes());
    unit.extend_from_slice(&hdr);
    if version >= 5 {
        unit.extend_from_slice(&[4, 0]); // DW_LNS_set_file(0)
    }
    // Set address, emit a row, advance PC and end the sequence.
    unit.extend_from_slice(&[0, 5, 2, 0x40, 0, 0, 8, 1, 2, 2, 0, 1, 1]);
    let mut out = Vec::with_capacity(4 + unit.len());
    out.extend_from_slice(&(unit.len() as u32).to_le_bytes());
    out.extend_from_slice(&unit);
    out
}

/// Wraps raw uncompressed bytes in an `Elf32_Chdr` (`ELFCOMPRESS_ZLIB`) + stored RFC1950 zlib stream.
fn elf32_shf_compressed_zlib(raw: &[u8]) -> Vec<u8> {
    let len = raw.len() as u16;
    let nlen = !len;
    let mut out = Vec::with_capacity(12 + raw.len() + 11);
    out.extend_from_slice(&1u32.to_le_bytes()); // ELFCOMPRESS_ZLIB
    out.extend_from_slice(&(raw.len() as u32).to_le_bytes());
    out.extend_from_slice(&1u32.to_le_bytes()); // ch_addralign
    out.extend_from_slice(&[0x78, 0x01, 0x01]);
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&nlen.to_le_bytes());
    out.extend_from_slice(raw);
    let mut s1 = 1u32;
    let mut s2 = 0u32;
    for &b in raw {
        s1 = (s1 + u32::from(b)) % 65_521;
        s2 = (s2 + s1) % 65_521;
    }
    out.extend_from_slice(&((s2 << 16) | s1).to_be_bytes());
    out
}

#[test]
fn v02_three_layer_routing_support_tier_and_ioc_chip_inference() {
    // 1. CubeMX .ioc MCU inference -> decoupled TargetChipSpec
    let ioc = "Mcu.Family=STM32F1\nMcu.Name=STM32F103C(8-B)Tx\nMcu.UserName=STM32F103C8Tx\n";
    let inferred = infer_chip_name_from_cube_ioc(ioc).expect("infer chip from .ioc");
    let f103 = find_target_chip(&inferred).expect("find f103 target chip");
    assert_eq!(f103.chip_id, "stm32f103_md");
    assert_eq!(f103.family, Stm32FamilyKind::Stm32F1);
    assert_eq!(f103.cpu_tap_name, "stm32f1x.cpu");

    let stlink = ProbeSelector::with_serial(ProbeKind::StLink, "37FF71064E57343680D91143");
    let daplink = ProbeSelector::with_serial(ProbeKind::CmsisDap, "Dap-aB");

    // 2. Honest (chip, probe, backend) triple SupportTier:
    // ONLY stm32f103_md + ST-LINK + OpenOCD is Verified; swapping probe or backend becomes Experimental.
    let r_verified = DeviceBackendRouter::route(
        &f103,
        &stlink,
        DeviceOperationKind::Flash,
        DeviceBackendPreference::Auto,
    )
    .unwrap();
    assert_eq!(r_verified.backend, DeviceBackendKind::OpenOcd);
    assert_eq!(r_verified.support_tier, SupportTier::Verified);

    let r_dap = DeviceBackendRouter::route(
        &f103,
        &daplink,
        DeviceOperationKind::Debug,
        DeviceBackendPreference::Auto,
    )
    .unwrap();
    assert_eq!(r_dap.backend, DeviceBackendKind::OpenOcd);
    assert_eq!(r_dap.support_tier, SupportTier::Experimental);

    let r_cube = DeviceBackendRouter::route(
        &f103,
        &stlink,
        DeviceOperationKind::Flash,
        DeviceBackendPreference::CubeProgrammerCli,
    )
    .unwrap();
    assert_eq!(r_cube.backend, DeviceBackendKind::CubeProgrammerCli);
    assert_eq!(r_cube.support_tier, SupportTier::Experimental);

    // CubeProgrammerCli must reject CMSIS-DAP probes cleanly.
    assert!(
        DeviceBackendRouter::route(
            &f103,
            &daplink,
            DeviceOperationKind::Flash,
            DeviceBackendPreference::CubeProgrammerCli,
        )
        .is_err()
    );

    // 3. Family parameterized TAP name for H7 (`stm32h7x.cpu0`) + external loader `.stldr` routing
    let mut h7 = find_target_chip("stm32h7x").expect("find stm32h7x");
    assert_eq!(h7.cpu_tap_name, "stm32h7x.cpu0");
    h7.external_loader = Some(PathBuf::from("MT25TL01G_STM32H747I-DISCO.stldr"));
    let r_h7_ext = DeviceBackendRouter::route(
        &h7,
        &stlink,
        DeviceOperationKind::Flash,
        DeviceBackendPreference::Auto,
    )
    .unwrap();
    assert_eq!(r_h7_ext.backend, DeviceBackendKind::CubeProgrammerCli);

    // 4. Pack/FLM chip without native OpenOCD Flash algorithm routes Auto -> PyOcdPack
    let mut custom_pack_chip: TargetChipSpec = f103.clone();
    custom_pack_chip.chip_id = "stm32u5_custom_pack".into();
    custom_pack_chip.openocd_native_flash_supported = false;
    custom_pack_chip.pack_path = Some(PathBuf::from("Keil.STM32U5xx_DFP.pack"));
    custom_pack_chip.pyocd_target = Some("stm32u575zi".into());
    let r_pyocd = DeviceBackendRouter::route(
        &custom_pack_chip,
        &daplink,
        DeviceOperationKind::Debug,
        DeviceBackendPreference::Auto,
    )
    .unwrap();
    assert_eq!(r_pyocd.backend, DeviceBackendKind::PyOcdPack);
    assert_eq!(r_pyocd.support_tier, SupportTier::Experimental);
}

#[tokio::test]
async fn v02_composite_usb_probe_deduplication_and_local_toml_multi_probe_resolution() {
    // Composite DAPLink exposing HID (v1), WinUSB (v2), CDC (COM9), and MSC drag-drop drive,
    // plus an ST-LINK/V2 where Windows PnP omits the serial (port-generated ID) while rusb reads it.
    let candidates = vec![
        // Windows PnP HID interface (uppercased serial)
        RawUsbProbeCandidate {
            probe_kind: ProbeKind::CmsisDap,
            vendor_id: 0x0D28,
            product_id: 0x0204,
            serial: Some("DAP-7F3A9B".into()),
            serial_from_usb_descriptor: false,
            usb_confirmed_no_serial: false,
            product_name: Some("DAPLink CMSIS-DAP".into()),
            container_id: Some("{11111111-2222-3333-4444-555555555555}".into()),
            usb_topology_key: None,
            interfaces: vec![ProbeUsbInterfaceKind::HidV1],
            associated_com_ports: vec![],
        },
        // rusb USB descriptor read (authoritative mixed-case raw_serial!)
        RawUsbProbeCandidate {
            probe_kind: ProbeKind::CmsisDap,
            vendor_id: 0x0D28,
            product_id: 0x0204,
            serial: Some("DaP-7f3a9B".into()),
            serial_from_usb_descriptor: true,
            usb_confirmed_no_serial: false,
            product_name: Some("DAPLink CMSIS-DAP".into()),
            container_id: None,
            usb_topology_key: Some("bus1-port2.4".into()),
            interfaces: vec![ProbeUsbInterfaceKind::WinUsbBulkV2],
            associated_com_ports: vec![],
        },
        // Composite CDC virtual COM port & MSC interface under the same ContainerID
        RawUsbProbeCandidate {
            probe_kind: ProbeKind::CmsisDap,
            vendor_id: 0x0D28,
            product_id: 0x0204,
            serial: None,
            serial_from_usb_descriptor: false,
            usb_confirmed_no_serial: false,
            product_name: None,
            container_id: Some("{11111111-2222-3333-4444-555555555555}".into()),
            usb_topology_key: None,
            interfaces: vec![
                ProbeUsbInterfaceKind::CdcSerial,
                ProbeUsbInterfaceKind::MassStorage,
            ],
            associated_com_ports: vec!["COM9".into()],
        },
        // ST-LINK/V2: PnP reports no serial (`6&18E6232A&3&1`), rusb decodes binary descriptor
        RawUsbProbeCandidate {
            probe_kind: ProbeKind::StLink,
            vendor_id: 0x0483,
            product_id: 0x3748,
            serial: None,
            serial_from_usb_descriptor: false,
            usb_confirmed_no_serial: false,
            product_name: Some("STM32 STLink".into()),
            container_id: Some("{aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee}".into()),
            usb_topology_key: None,
            interfaces: vec![ProbeUsbInterfaceKind::VendorStLink],
            associated_com_ports: vec![],
        },
        RawUsbProbeCandidate {
            probe_kind: ProbeKind::StLink,
            vendor_id: 0x0483,
            product_id: 0x3748,
            serial: Some("37FF71064E57343680D91143".into()),
            serial_from_usb_descriptor: true,
            usb_confirmed_no_serial: false,
            product_name: Some("STM32 STLink".into()),
            container_id: None,
            usb_topology_key: Some("bus1-port3".into()),
            interfaces: vec![ProbeUsbInterfaceKind::VendorStLink],
            associated_com_ports: vec![],
        },
    ];

    let deduped = deduplicate_usb_probe_candidates(candidates);
    assert_eq!(
        deduped.len(),
        2,
        "composite interfaces must collapse into 2 physical probes: {deduped:?}"
    );

    let dap = deduped
        .iter()
        .find(|p| p.selector.probe_kind == ProbeKind::CmsisDap)
        .expect("deduped CMSIS-DAP");
    // Exact mixed-case raw_serial from USB descriptor must win over uppercased PnP InstanceId!
    assert_eq!(dap.selector.raw_serial_str(), Some("DaP-7f3a9B"));
    assert_eq!(dap.associated_com_ports, vec!["COM9".to_string()]);
    assert!(dap.interfaces.contains(&ProbeUsbInterfaceKind::HidV1));
    assert!(
        dap.interfaces
            .contains(&ProbeUsbInterfaceKind::WinUsbBulkV2)
    );
    assert!(dap.interfaces.contains(&ProbeUsbInterfaceKind::CdcSerial));
    assert!(dap.interfaces.contains(&ProbeUsbInterfaceKind::MassStorage));

    let stlink = deduped
        .iter()
        .find(|p| p.selector.probe_kind == ProbeKind::StLink)
        .expect("deduped ST-LINK");
    assert_eq!(
        stlink.selector.raw_serial_str(),
        Some("37FF71064E57343680D91143")
    );

    // Multi-probe resolution + .pinara/local.toml persistence
    let ws = unique_temp_dir("local-toml");
    let store = LocalProjectConfigStore::for_workspace(&ws);
    let loaded_empty = store.load().await.unwrap();
    assert!(!loaded_empty.existed_on_disk);

    let inv_two = ProbeInventory::from_connected(deduped.clone(), vec![]);
    let empty_global = BTreeMap::new();
    match inv_two.resolve_workspace_probe(None, None, &empty_global) {
        ProbeResolution::NeedsUserChoice(list) => assert_eq!(list.len(), 2),
        other => panic!("expected NeedsUserChoice for 2 probes without local.toml, got {other:?}"),
    }

    // Persist uppercased PnP serial into local.toml -> must match via match_key() and return true raw_serial!
    let mut local_cfg = LocalProjectConfig::default();
    local_cfg.set_probe(&ProbeSelector::with_serial(
        ProbeKind::CmsisDap,
        "DAP-7F3A9B",
    ));
    store.save(&local_cfg).await.unwrap();

    let reloaded = store.load().await.unwrap();
    assert!(reloaded.existed_on_disk);
    let remembered = reloaded.config.remembered_selector();
    match inv_two.resolve_workspace_probe(None, remembered.as_ref(), &empty_global) {
        ProbeResolution::Selected(chosen) => {
            assert_eq!(chosen.selector.probe_kind, ProbeKind::CmsisDap);
            assert_eq!(chosen.selector.raw_serial_str(), Some("DaP-7f3a9B"));
        }
        other => panic!("expected Selected(DaP-7f3a9B), got {other:?}"),
    }

    // If remembered probe is unplugged and 2 other probes remain, must NOT blind-flash; must re-prompt!
    let other_stlink_a = ConnectedProbe {
        selector: ProbeSelector::with_serial(ProbeKind::StLink, "AAAA1111"),
        vendor_id: 0x0483,
        product_id: 0x374B,
        product_name: None,
        container_id: None,
        usb_topology_key: None,
        interfaces: vec![],
        associated_com_ports: vec![],
    };
    let other_stlink_b = ConnectedProbe {
        selector: ProbeSelector::with_serial(ProbeKind::StLink, "BBBB2222"),
        ..other_stlink_a.clone()
    };
    let inv_unplugged =
        ProbeInventory::from_connected(vec![other_stlink_a, other_stlink_b], vec![]);
    assert!(matches!(
        inv_unplugged.resolve_workspace_probe(None, remembered.as_ref(), &empty_global),
        ProbeResolution::NeedsUserChoice(list) if list.len() == 2
    ));
}

#[cfg(windows)]
fn write_cmd_shim(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, format!("@echo off\r\nsetlocal\r\n{body}\r\n")).expect("write cmd shim");
    path
}

#[cfg(windows)]
fn write_python_shim(dir: &Path, stem: &str, py_code: &str) -> PathBuf {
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

#[cfg(windows)]
#[tokio::test]
async fn v02_routed_flash_backends_bind_scripts_separate_images_and_never_fallback() {
    let root = unique_temp_dir("routed-backends");
    let shims = root.join("shims");
    let scripts_dir = root.join("openocd-scripts");
    std::fs::create_dir_all(&shims).unwrap();
    std::fs::create_dir_all(scripts_dir.join("target")).unwrap();
    std::fs::create_dir_all(scripts_dir.join("interface")).unwrap();

    let invocations_log = root.join("invocations.log");

    // 1. OpenOCD shim that logs invocation and FAILS verification (simulating mid-verify error).
    let openocd_fail = write_cmd_shim(
        &shims,
        "openocd_fail.cmd",
        &format!(
            "echo OPENOCD:%*>> \"{}\"\r\necho ** Programming Started **\r\necho ** Verify Started **\r\necho Error: checksum mismatch - attempting binary compare\r\nexit /b 1",
            invocations_log.display()
        ),
    );
    // 2. STM32_Programmer_CLI shim that logs invocation and emits download + verify + reset confirmations.
    let cube_ok = write_cmd_shim(
        &shims,
        "STM32_Programmer_CLI.cmd",
        &format!(
            "echo CUBE:%*>> \"{}\"\r\necho ST-LINK SN  : 37FF71064E57343680D91143\r\necho Device ID   : 0x410\r\necho Memory Programming ...\r\necho File download complete\r\necho Download verified successfully\r\necho Software reset is performed\r\nexit /b 0",
            invocations_log.display()
        ),
    );
    // 3. pyOCD shim that logs invocations and implements `json --probes`, `flash --no-reset`,
    //    `cmd ... savemem`, and `reset`.
    let pyocd_mem_file = root.join("pyocd_sim_flash.bin");
    let pyocd_ok = write_python_shim(
        &shims,
        "pyocd",
        &format!(
            r#"import sys, json, re, shutil
log_path = r"{log}"
mem_path = r"{mem}"
with open(log_path, "a", encoding="utf-8") as lf:
    lf.write("PYOCD:" + " ".join(sys.argv[1:]) + "\n")
sub = sys.argv[1] if len(sys.argv) > 1 else ""
if sub == "json":
    print(json.dumps({{"pyocd_version": "0.36.0", "status": 0, "boards": [{{"unique_id": "DaP-7f3a9B"}}]}}))
    sys.exit(0)
elif sub == "flash":
    img = sys.argv[-1]
    shutil.copyfile(img, mem_path)
    print("0000500 I Loading binary into target [flash_builder]")
    print("0000900 I Erased 4096 bytes (1 sector), programmed 256 bytes (1 page), skipped 0 bytes at 4.10 kB/s [loader]")
    sys.exit(0)
elif sub == "cmd":
    with open(mem_path, "rb") as mf:
        data = mf.read()
    for i, a in enumerate(sys.argv):
        if a == "-c" and i + 1 < len(sys.argv):
            m = re.match(r'^savemem\s+0x([0-9A-Fa-f]+)\s+(\d+)\s+"([^"]+)"$', sys.argv[i + 1])
            if m:
                ln = int(m.group(2))
                out_p = m.group(3)
                with open(out_p, "wb") as out_f:
                    out_f.write(data[:ln])
                print(f"Saved {{ln}} bytes to {{out_p}}")
    sys.exit(0)
elif sub == "reset":
    print("Resetting target")
    sys.exit(0)
sys.exit(1)
"#,
            log = invocations_log.display(),
            mem = pyocd_mem_file.display()
        ),
    );

    let artifact_store = ArtifactStore::new(root.join("artifacts"));
    let record_store = FlashRecordStore::new(root.join("records"));
    let locks = DeviceLockRegistry::new();

    // Build an ELF symbol file + a separate RawBin firmware image!
    let elf_bytes = SyntheticArmElfBuilder::new(0x0800_0049)
        .add_pt_load(0x0800_0000, 0x0800_0000, vec![0x11; 256], 256, 5)
        .add_section(".debug_info", 1, 0, dwarf_cu_bytes(4))
        .add_section(".debug_abbrev", 1, 0, dwarf_abbrev_bytes())
        .add_section(".debug_line", 1, 0, dwarf_line_bytes(4))
        .build();
    let elf_path = root.join("firmware_symbols.axf");
    let bin_path = root.join("firmware_payload.bin");
    std::fs::write(&elf_path, &elf_bytes).unwrap();
    std::fs::write(&bin_path, vec![0xAA; 256]).unwrap();

    let artifact = artifact_store
        .capture_with_program_image_sync(
            ArtifactCaptureInput {
                target_identity: None,
                artifact_id: "art-v02-sep".into(),
                workspace_root: root.clone(),
                target_id: Some("firmware".into()),
                target_name: Some("firmware".into()),
                build_configuration: None,
                configure_preset: "Debug".into(),
                toolchain_fingerprint: "armclang-test".into(),
                configuration_digest: "cfg".into(),
                build_directory: root.join("build"),
                original_elf_path: elf_path,
                build_started_at_ms: 100,
                build_finished_at_ms: 200,
                source_state: SourceStateSummary::default(),
                diagnostics: DiagnosticsSummary::default(),
                memory_layout: pinara_core::MemoryLayoutSpec::default(),
                raw_build_output: None,
                flash_image: None,
            },
            Some(ProgramImageInput {
                updated_this_run: true,
                format: ProgramImageFormat::RawBin,
                original_image_path: bin_path,
                base_address: Some(0x0800_0000),
            }),
        )
        .expect("capture dual symbol+bin artifact");

    assert!(artifact.program_image_ref().is_separate_from_symbols);
    assert_ne!(
        artifact.program_image_ref().path,
        artifact.symbol_elf_path()
    );

    // Case A: OpenOCD fails mid-verify -> MUST NOT silently fall back to CubeProgrammer or pyOCD!
    let f103 = find_target_chip("stm32f103_md").unwrap();
    let stlink = ProbeSelector::with_serial(ProbeKind::StLink, "37FF71064E57343680D91143");
    let out_openocd = run_routed_flash_pipeline(
        RoutedFlashRequest {
            task_id: TaskId(1),
            workspace_id: WorkspaceId(1),
            workspace_epoch: WorkspaceEpoch(1),
            workspace_root: root.clone(),
            artifact: artifact.clone(),
            chip: f103.clone(),
            probe_selector: stlink.clone(),
            backend_preference: DeviceBackendPreference::Auto,
            openocd_executable: Some(openocd_fail.clone()),
            openocd_scripts_dir: Some(scripts_dir.clone()),
            cube_programmer_executable: Some(cube_ok.clone()),
            pyocd_executable: Some(pyocd_ok.clone()),
            extra_search_dirs: vec![],
            options: FlashOptions::default(),
        },
        &locks,
        Some(&artifact_store),
        Some(&record_store),
        CancelToken::new(),
        None,
        None,
    )
    .await;

    assert_eq!(out_openocd.record.status, FlashStatus::Failed);
    assert_eq!(out_openocd.record.backend_kind, DeviceBackendKind::OpenOcd);
    assert_eq!(
        out_openocd.record.failure_kind,
        Some(FlashFailureKind::VerifyFailed)
    );
    let log_after_a = std::fs::read_to_string(&invocations_log).unwrap();
    assert_eq!(
        log_after_a.lines().count(),
        1,
        "must invoke ONLY OpenOCD without silent fallback: {log_after_a}"
    );
    assert!(log_after_a.contains("-s"));
    let expected_scripts_tcl = pinara_core::normalize_openocd_path(&scripts_dir).unwrap();
    assert!(
        log_after_a.contains(&expected_scripts_tcl),
        "expected normalized -s {expected_scripts_tcl} in {log_after_a}"
    );
    assert!(log_after_a.contains("0x08000000"));
    assert!(
        log_after_a.contains(
            &artifact
                .program_image
                .as_ref()
                .unwrap()
                .snapshot_image_path
                .file_name()
                .unwrap()
                .to_string_lossy()
                .to_string()
        ),
        "OpenOCD must flash the separate .bin snapshot, not the symbol .elf: {log_after_a}"
    );

    // Case B: Chip with external_loader routes Auto -> CubeProgrammerCli with `-el` and `.bin 0x08000000`
    let mut f103_ext = f103.clone();
    let loader_file = root.join("W25Q64_F1.stldr");
    std::fs::write(&loader_file, b"dummy").unwrap();
    f103_ext.external_loader = Some(loader_file.clone());
    let cube_request = RoutedFlashRequest {
        task_id: TaskId(2),
        workspace_id: WorkspaceId(1),
        workspace_epoch: WorkspaceEpoch(1),
        workspace_root: root.clone(),
        artifact: artifact.clone(),
        chip: f103_ext,
        probe_selector: stlink,
        backend_preference: DeviceBackendPreference::Auto,
        openocd_executable: Some(openocd_fail),
        openocd_scripts_dir: Some(scripts_dir),
        cube_programmer_executable: Some(cube_ok),
        pyocd_executable: Some(pyocd_ok.clone()),
        extra_search_dirs: vec![],
        options: FlashOptions::default(),
    };
    let run_cube = |cancel| {
        run_routed_flash_pipeline(
            cube_request.clone(),
            &locks,
            Some(&artifact_store),
            Some(&record_store),
            cancel,
            None,
            None,
        )
    };

    let lease = locks
        .try_acquire(
            &cube_request.probe_selector,
            TaskId(42),
            WorkspaceId(1),
            DeviceOperationKind::Flash,
            "busy probe",
        )
        .unwrap();
    let cancelled = CancelToken::new();
    cancelled.cancel();
    let out = run_cube(cancelled).await;
    assert_eq!(out.record.status, FlashStatus::Cancelled);
    assert!(out.process_result.is_none());

    let busy = run_cube(CancelToken::new()).await;
    assert_eq!(busy.record.failure_kind, Some(FlashFailureKind::ProbeBusy));
    assert!(busy.process_result.is_none());
    drop(lease);

    let out_cube = run_cube(CancelToken::new()).await;
    assert!(
        out_cube.record.is_verified_success(),
        "{:?}",
        out_cube.record
    );
    assert_eq!(
        out_cube.record.backend_kind,
        DeviceBackendKind::CubeProgrammerCli
    );
    assert_eq!(out_cube.record.support_tier, SupportTier::Experimental);

    // Case C: pyOCD with CMSIS-Pack (`.pack`) + mixed-case DAPLink `raw_serial` + separate `.bin`
    let mut g4_pack = find_target_chip("stm32g4x").unwrap();
    let pack_file = root.join("Keil.STM32G4xx_DFP.1.5.0.pack");
    std::fs::write(&pack_file, b"dummy-pack").unwrap();
    g4_pack.pack_path = Some(pack_file.clone());
    let dap = ProbeSelector::with_serial(ProbeKind::CmsisDap, "DaP-7f3a9B");
    let out_pyocd = run_routed_flash_pipeline(
        RoutedFlashRequest {
            task_id: TaskId(3),
            workspace_id: WorkspaceId(1),
            workspace_epoch: WorkspaceEpoch(1),
            workspace_root: root.clone(),
            artifact: artifact.clone(),
            chip: g4_pack,
            probe_selector: dap,
            backend_preference: DeviceBackendPreference::PyOcdPack,
            openocd_executable: None,
            openocd_scripts_dir: None,
            cube_programmer_executable: None,
            pyocd_executable: Some(pyocd_ok),
            extra_search_dirs: vec![],
            options: FlashOptions::default(),
        },
        &locks,
        Some(&artifact_store),
        Some(&record_store),
        CancelToken::new(),
        None,
        None,
    )
    .await;
    assert!(
        out_pyocd.record.is_verified_success(),
        "{:?}",
        out_pyocd.record
    );
    assert_eq!(out_pyocd.record.backend_kind, DeviceBackendKind::PyOcdPack);

    let full_log = std::fs::read_to_string(&invocations_log).unwrap();
    let lines: Vec<&str> = full_log.lines().collect();
    assert_eq!(lines.len(), 6, "{full_log}");
    assert!(
        lines[1].starts_with("CUBE:")
            && lines[1].contains("-el")
            && lines[1].contains("-v")
            && lines[1].contains("-rst"),
        "{}",
        lines[1]
    );
    assert!(lines[2].starts_with("PYOCD:json --probes"), "{}", lines[2]);
    assert!(
        lines[3].starts_with("PYOCD:flash")
            && lines[3].contains("DaP-7f3a9B")
            && lines[3].contains("--pack")
            && lines[3].contains("--base-address 0x08000000")
            && lines[3].contains("--no-reset"),
        "{}",
        lines[3]
    );
    assert!(
        lines[4].starts_with("PYOCD:cmd") && lines[4].contains("savemem 0x08000000 256"),
        "{}",
        lines[4]
    );
    assert!(
        lines[5].starts_with("PYOCD:reset") && lines[5].contains("DaP-7f3a9B"),
        "{}",
        lines[5]
    );
}

#[cfg(windows)]
#[tokio::test]
async fn v02_stlink_maintenance_enforces_confirmation_device_lock_and_forbids_unsafe_flags() {
    let root = unique_temp_dir("stlink-maint");
    let log_path = root.join("maint.log");
    let cube_shim = write_cmd_shim(
        &root,
        "STM32_Programmer_CLI.cmd",
        &format!(
            "echo MAINT:%*>> \"{}\"\r\necho ST-LINK SN : 37FF71064E57343680D91143\r\necho Device ID : 0x410\r\necho RDP : 0xAA (Level 0)\r\necho Mass erase successfully achieved\r\necho Read out protection deactivated\r\necho Option Bytes successfully programmed\r\nexit /b 0",
            log_path.display()
        ),
    );
    let f103 = find_target_chip("stm32f103_md").unwrap();
    let stlink = ProbeSelector::with_serial(ProbeKind::StLink, "37FF71064E57343680D91143");
    let dap = ProbeSelector::with_serial(ProbeKind::CmsisDap, "DaP-1");
    let locks = DeviceLockRegistry::new();

    // 1. Destructive actions WITHOUT confirmation MUST fail before spawning STM32_Programmer_CLI!
    for action in [
        StLinkMaintenanceAction::MassErase,
        StLinkMaintenanceAction::UnlockReadProtectionLevel0,
    ] {
        let res_none = run_stlink_maintenance(
            StLinkMaintenanceRequest {
                task_id: TaskId(10),
                workspace_id: WorkspaceId(1),
                workspace_epoch: WorkspaceEpoch(1),
                working_dir: root.clone(),
                cube_programmer_executable: cube_shim.clone(),
                chip: f103.clone(),
                probe_selector: stlink.clone(),
                action,
                confirmation: None,
                timeout_secs: 15,
            },
            &locks,
            CancelToken::new(),
        )
        .await;
        assert!(!res_none.succeeded);
    }
    assert!(
        !log_path.exists(),
        "unconfirmed destructive actions must never spawn STM32_Programmer_CLI"
    );

    // 2. Non-ST-LINK probe MUST be rejected before spawning.
    let res_dap = run_stlink_maintenance(
        StLinkMaintenanceRequest {
            task_id: TaskId(11),
            workspace_id: WorkspaceId(1),
            workspace_epoch: WorkspaceEpoch(1),
            working_dir: root.clone(),
            cube_programmer_executable: cube_shim.clone(),
            chip: f103.clone(),
            probe_selector: dap,
            action: StLinkMaintenanceAction::ReadDeviceInfo,
            confirmation: None,
            timeout_secs: 15,
        },
        &locks,
        CancelToken::new(),
    )
    .await;
    assert!(!res_dap.succeeded);
    assert!(!log_path.exists());

    // 3. DeviceLockRegistry blocks maintenance when a Debug session holds the ST-LINK.
    let debug_lease = locks
        .try_acquire(
            &stlink,
            TaskId(99),
            WorkspaceId(1),
            DeviceOperationKind::Debug,
            "active debug",
        )
        .unwrap();
    let res_busy = run_stlink_maintenance(
        StLinkMaintenanceRequest {
            task_id: TaskId(12),
            workspace_id: WorkspaceId(1),
            workspace_epoch: WorkspaceEpoch(1),
            working_dir: root.clone(),
            cube_programmer_executable: cube_shim.clone(),
            chip: f103.clone(),
            probe_selector: stlink.clone(),
            action: StLinkMaintenanceAction::ReadDeviceInfo,
            confirmation: None,
            timeout_secs: 15,
        },
        &locks,
        CancelToken::new(),
    )
    .await;
    assert!(!res_busy.succeeded);
    assert!(!log_path.exists());
    drop(debug_lease);

    // 4. Confirmed MassErase & UnlockReadProtectionLevel0 pass exact official flags (including
    //    pre-execution ReadDeviceInfo re-verification and `sn=`) and never pass irreversible
    //    RDP Level 2 (`0xCC`) or Flash read/dump (`-r` / `-u`) flags.
    let observed_f103 = ObservedStLinkTarget {
        probe_serial: "37FF71064E57343680D91143".into(),
        device_id: "0x410".into(),
        device_name: Some("STM32F101/F102/F103 Medium-density".into()),
        flash_size_kib: Some(64),
        rdp_level: Some("RDP : 0xAA (Level 0)".into()),
    };
    for action in [
        StLinkMaintenanceAction::ReadDeviceInfo,
        StLinkMaintenanceAction::MassErase,
        StLinkMaintenanceAction::UnlockReadProtectionLevel0,
    ] {
        let confirmation = action.is_destructive().then(|| {
            StLinkMaintenanceConfirmation::from_observed(action, &f103, &observed_f103).unwrap()
        });
        let res = run_stlink_maintenance(
            StLinkMaintenanceRequest {
                task_id: TaskId(20),
                workspace_id: WorkspaceId(1),
                workspace_epoch: WorkspaceEpoch(1),
                working_dir: root.clone(),
                cube_programmer_executable: cube_shim.clone(),
                chip: f103.clone(),
                probe_selector: stlink.clone(),
                action,
                confirmation,
                timeout_secs: 15,
            },
            &locks,
            CancelToken::new(),
        )
        .await;
        assert!(res.succeeded, "{res:?}");
    }

    let log = std::fs::read_to_string(&log_path).unwrap();
    let lines: Vec<&str> = log.lines().collect();
    // 1 standalone ReadDeviceInfo + (1 precheck + 1 MassErase) + (1 precheck + 1 UnlockRdp0) = 5 calls
    assert_eq!(lines.len(), 5, "{log}");
    assert!(lines[0].contains("mode=HOTPLUG") && lines[0].contains("-ob displ"));
    assert!(lines[1].contains("mode=HOTPLUG") && lines[1].contains("-ob displ"));
    assert!(lines[2].contains("-e all") && lines[2].contains("sn=37FF71064E57343680D91143"));
    assert!(lines[3].contains("mode=HOTPLUG") && lines[3].contains("-ob displ"));
    assert!(lines[4].contains("-rdu") && lines[4].contains("sn=37FF71064E57343680D91143"));
    for line in &lines {
        assert!(
            !line.contains("0xCC")
                && !line.contains("0xcc")
                && !line.contains(" -r ")
                && !line.contains(" -u "),
            "must never emit irreversible lock or flash dump flags: {line}"
        );
    }
}

#[test]
fn v02_d2_02_four_benchmark_elf_axf_samples_multi_segment_and_corruption_guards() {
    const SHT_PROGBITS: u32 = 1;
    const SHT_SYMTAB: u32 = 2;
    const SHF_COMPRESSED: u32 = 0x800;

    let root = unique_temp_dir("d2-02-samples");
    let store = ArtifactStore::new(root.join("artifacts"));

    // Sample 1: GCC Debug ELF (DWARF v4 + v5 CUs)
    let mut gcc_debug_info = dwarf_cu_bytes(4);
    gcc_debug_info.extend_from_slice(&dwarf_cu_bytes(5));
    let mut gcc_debug_line = dwarf_line_bytes(4);
    gcc_debug_line.extend_from_slice(&dwarf_line_bytes(5));
    let gcc_elf = SyntheticArmElfBuilder::new(0x0800_0041)
        .add_pt_load(0x0800_0000, 0x0800_0000, vec![0x01; 512], 512, 5)
        .add_pt_load(0x2000_0000, 0x0800_0200, vec![0x02; 32], 32, 6)
        .add_section(".debug_info", SHT_PROGBITS, 0, gcc_debug_info)
        .add_section(".debug_abbrev", SHT_PROGBITS, 0, dwarf_abbrev_bytes())
        .add_section(".debug_line", SHT_PROGBITS, 0, gcc_debug_line)
        .add_section(".symtab", SHT_SYMTAB, 0, vec![0; 16])
        .build();

    // Sample 2: Arm Compiler 6 (AC6 / armclang) Debug .axf (DWARF v4)
    let ac6_axf = SyntheticArmElfBuilder::new(0x0800_0101)
        .add_pt_load(0x0800_0000, 0x0800_0000, vec![0x11; 384], 384, 5)
        .add_section(".debug_info", SHT_PROGBITS, 0, dwarf_cu_bytes(4))
        .add_section(".debug_abbrev", SHT_PROGBITS, 0, dwarf_abbrev_bytes())
        .add_section(".debug_line", SHT_PROGBITS, 0, dwarf_line_bytes(4))
        .add_section(".symtab", SHT_SYMTAB, 0, vec![0; 16])
        .build();

    // Sample 3: Arm Compiler 5 (AC5 / armcc) Debug .axf (DWARF v3 + compressed debug section)
    let ac5_axf = SyntheticArmElfBuilder::new(0x0800_0101)
        .add_pt_load(0x0800_0000, 0x0800_0000, vec![0x22; 320], 320, 5)
        .add_section(".debug_info", SHT_PROGBITS, 0, dwarf_cu_bytes(3))
        .add_section(".debug_abbrev", SHT_PROGBITS, 0, dwarf_abbrev_bytes())
        .add_section(
            ".debug_line",
            SHT_PROGBITS,
            SHF_COMPRESSED,
            elf32_shf_compressed_zlib(&dwarf_line_bytes(3)),
        )
        .add_section(".symtab", SHT_SYMTAB, 0, vec![0; 16])
        .build();

    // Sample 4: Multi-region `.sct` scatter `.axf`:
    //   Seg 0 (`ER_IROM1`): 0x0800_0000, 1024 B
    //   Seg 1 (`ER_IROM2`): 0x0800_4000, 640 B (discontiguous Flash load region!)
    //   Seg 2 (`RW_IRAM1`): LMA 0x0800_4280 -> VMA 0x2000_0000, 64 B
    //   Seg 3 (`ZI`):       LMA 0x0800_42C0 -> VMA 0x2000_0040, filesz = 0, memsz = 256 B
    let sct_axf = SyntheticArmElfBuilder::new(0x0800_0081)
        .add_pt_load(0x0800_0000, 0x0800_0000, vec![0xA1; 1024], 1024, 5)
        .add_pt_load(0x0800_4000, 0x0800_4000, vec![0xB2; 640], 640, 5)
        .add_pt_load(0x2000_0000, 0x0800_4280, vec![0xC3; 64], 64, 6)
        .add_pt_load(0x2000_0040, 0x0800_42C0, vec![], 256, 6)
        .add_section(".debug_info", SHT_PROGBITS, 0, dwarf_cu_bytes(4))
        .add_section(".debug_abbrev", SHT_PROGBITS, 0, dwarf_abbrev_bytes())
        .add_section(".debug_line", SHT_PROGBITS, 0, dwarf_line_bytes(4))
        .add_section(".symtab", SHT_SYMTAB, 0, vec![0; 16])
        .build();

    let capture = |id: &str, filename: &str, bytes: &[u8]| {
        let p = root.join(filename);
        std::fs::write(&p, bytes).unwrap();
        store
            .capture_sync(ArtifactCaptureInput {
                target_identity: None,
                artifact_id: id.into(),
                workspace_root: root.clone(),
                target_id: Some(filename.into()),
                target_name: Some(filename.into()),
                build_configuration: None,
                configure_preset: "Debug".into(),
                toolchain_fingerprint: "test".into(),
                configuration_digest: "cfg".into(),
                build_directory: root.join("build"),
                original_elf_path: p,
                build_started_at_ms: 1,
                build_finished_at_ms: 2,
                source_state: SourceStateSummary::default(),
                diagnostics: DiagnosticsSummary::default(),
                memory_layout: pinara_core::MemoryLayoutSpec::default(),
                raw_build_output: None,
                flash_image: None,
            })
            .unwrap()
    };

    let a_gcc = capture("s1-gcc", "sample1_gcc.elf", &gcc_elf);
    assert_eq!(a_gcc.debug_info.dwarf_versions, vec![4, 5]);
    assert!(!a_gcc.debug_info.has_compressed_debug);
    assert!(a_gcc.source_debug_unavailable_reason().is_none());

    let a_ac6 = capture("s2-ac6", "sample2_ac6.axf", &ac6_axf);
    assert_eq!(a_ac6.debug_info.dwarf_versions, vec![4]);
    assert!(a_ac6.supports_full_source_debug());
    assert!(a_ac6.source_debug_unavailable_reason().is_none());

    let a_ac5 = capture("s3-ac5", "sample3_ac5.axf", &ac5_axf);
    assert_eq!(a_ac5.debug_info.dwarf_versions, vec![3]);
    assert!(a_ac5.debug_info.has_compressed_debug);
    assert!(a_ac5.supports_full_source_debug());

    let a_sct = capture("s4-sct", "sample4_scatter.axf", &sct_axf);
    for artifact in [&a_gcc, &a_ac5, &a_ac6, &a_sct] {
        let cwd = artifact.snapshot_elf_path.parent();
        let plan = pinara_core::build_openocd_debug_flash_plan_in_dir(artifact, cwd).unwrap();
        let file = artifact
            .snapshot_elf_path
            .file_name()
            .unwrap()
            .to_str()
            .unwrap();
        assert_eq!(
            plan.monitor_write_command,
            Some(format!("flash write_image erase \"{file}\" 0 elf"))
        );
        assert_eq!(
            plan.monitor_verify_command,
            format!("verify_image \"{file}\" 0 elf")
        );
    }
    assert_eq!(a_sct.load_segments.len(), 4);
    assert_eq!(a_sct.loadable_segments().len(), 3);
    assert_eq!(a_sct.total_loadable_bytes(), 1024 + 640 + 64);

    let f103 = find_target_chip("stm32f103_md").unwrap();
    let v_ok = validate_load_segments_for_chip(&f103, &a_sct.load_segments);
    assert!(v_ok.is_ok(), "{v_ok:?}");
    assert_eq!(v_ok.internal_flash_segments, 3);
    assert_eq!(v_ok.total_load_bytes, 1728);

    // Multi-segment OpenOCD verification report checks:
    assert!(
        verify_multi_segment_openocd_report(
            true,
            None,
            "verified 1728 bytes in 0.041234s (40.923 KiB/s)\n",
            &a_sct.load_segments,
        )
        .is_ok()
    );
    // Mismatch inside ER_IROM2 (`0x0800_4000..0x0800_4280`) must pinpoint Segment #1!
    let err_seg1 = verify_multi_segment_openocd_report(
        false,
        Some("Command failed"),
        "Error: checksum mismatch - attempting binary compare\ndiff 0 address 0x08004024. Was 0xff instead of 0xb2\n",
        &a_sct.load_segments,
    )
    .unwrap_err();
    assert!(
        err_seg1.contains("#1") && err_seg1.to_ascii_lowercase().contains("08004000"),
        "expected segment #1 (0x08004000) diagnostic, got: {err_seg1}"
    );
    // Partial byte verification (e.g. only 1st segment verified) must fail!
    let err_partial = verify_multi_segment_openocd_report(
        true,
        None,
        "verified 1024 bytes in 0.020000s\n",
        &a_sct.load_segments,
    )
    .unwrap_err();
    assert!(err_partial.contains("1024") && err_partial.contains("1728"));

    // Out-of-range 2nd scatter segment (`0x0801_2000` > 64 KiB F103 Flash end `0x0801_0000`) must be rejected before flash/debug!
    let overflow_axf = SyntheticArmElfBuilder::new(0x0800_0041)
        .add_pt_load(0x0800_0000, 0x0800_0000, vec![0xAA; 256], 256, 5)
        .add_pt_load(0x0801_2000, 0x0801_2000, vec![0xBB; 256], 256, 5)
        .build();
    let a_overflow = capture("s4-overflow", "overflow.axf", &overflow_axf);
    assert!(!validate_load_segments_for_chip(&f103, &a_overflow.load_segments).is_ok());

    // Independent snapshot tampering check on separate Intel HEX image
    let hex_path = root.join("separate.hex");
    std::fs::write(
        &hex_path,
        ":020000040800F2\r\n:040000001122334452\r\n:00000001FF\r\n",
    )
    .unwrap();
    let elf_p = root.join("sym.elf");
    std::fs::write(&elf_p, &ac6_axf).unwrap();
    let dual = store
        .capture_with_program_image_sync(
            ArtifactCaptureInput {
                target_identity: None,
                artifact_id: "dual-hex".into(),
                workspace_root: root.clone(),
                target_id: None,
                target_name: None,
                build_configuration: None,
                configure_preset: "Debug".into(),
                toolchain_fingerprint: "ac6".into(),
                configuration_digest: "cfg".into(),
                build_directory: root.join("build"),
                original_elf_path: elf_p,
                build_started_at_ms: 1,
                build_finished_at_ms: 2,
                source_state: SourceStateSummary::default(),
                diagnostics: DiagnosticsSummary::default(),
                memory_layout: pinara_core::MemoryLayoutSpec::default(),
                raw_build_output: None,
                flash_image: None,
            },
            Some(ProgramImageInput {
                updated_this_run: true,
                format: ProgramImageFormat::IntelHex,
                original_image_path: hex_path,
                base_address: None,
            }),
        )
        .unwrap();
    assert!(store.verify_snapshot_sync(&dual).is_ok());
    // Corrupting ONLY the separate .hex snapshot must fail `verify_snapshot_sync`!
    std::fs::write(
        &dual.program_image.as_ref().unwrap().snapshot_image_path,
        ":00000001FF\r\n",
    )
    .unwrap();
    assert!(store.verify_snapshot_sync(&dual).is_err());
}

// =============================================================================
// Real Hardware Verification Tests (STM32F103 64 KiB + ST-LINK/V2)
// =============================================================================

async fn discover_live_f103_env() -> (
    pinara_core::ToolchainProbeReport,
    TargetChipSpec,
    ProbeSelector,
) {
    let report = probe_toolchains(
        &UserToolsConfig::default(),
        ToolDiscoveryOptions::for_working_dir(std::env::temp_dir()),
        CancelToken::new(),
    )
    .await;
    let chip = find_target_chip("stm32f103_md").expect("stm32f103_md chip spec");
    let inv = enumerate_probes().await.expect("enumerate USB probes");
    let stlink = inv
        .select(ProbeKind::StLink, None)
        .expect("connected ST-LINK probe")
        .clone();
    (report, chip, stlink)
}

fn compile_two_segment_f103_firmware(work_dir: &Path, gcc_exe: &Path) -> (PathBuf, PathBuf) {
    let fixture_dir =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/projects/stm32f103_minimal_c");
    let startup_c = fixture_dir.join("startup_stm32f103.c");

    // Multi-segment C firmware:
    // - Segment 0 (`0x0800_0000`): `.isr_vector` + startup + `main`
    // - Segment 1 (`0x0800_4000`): `.pinara_seg2` (`pinara_seg2_accumulate` + `g_seg2_magic`)
    // - Segment 2 (LMA `0x0800_4200` -> VMA `0x2000_0000`): `.data` (`g_boot_magic = 0x50494E41`)
    let main_c = work_dir.join("multi_seg_main.c");
    std::fs::write(
        &main_c,
        r#"#include <stdint.h>

volatile uint32_t g_boot_magic = 0x50494E41U;
volatile uint32_t g_tick_count = 0U;
volatile uint32_t g_last_sum = 0U;

__attribute__((section(".pinara_seg2_rodata"), used))
const uint32_t g_seg2_magic = 0x53454732U; /* "SEG2" at >= 0x08004000 */

__attribute__((section(".pinara_seg2"), noinline, used))
uint32_t pinara_seg2_accumulate(uint32_t base, uint32_t step) {
    uint32_t next_val = base + step + (g_seg2_magic == 0x53454732U ? 1U : 0U);
    return next_val;
}

static void pinara_delay_cycles(uint32_t cycles) {
    while (cycles > 0U) {
        __asm__ volatile("nop");
        cycles--;
    }
}

int main(void) {
    uint32_t step = (g_boot_magic == 0x50494E41U) ? 3U : 1U;
    while (1) {
        g_tick_count += 1U;
        g_last_sum = pinara_seg2_accumulate(g_last_sum, step);
        pinara_delay_cycles(400U);
    }
}
"#,
    )
    .unwrap();

    let ld_script = work_dir.join("stm32f103_multiseg.ld");
    std::fs::write(
        &ld_script,
        r#"ENTRY(Reset_Handler)

MEMORY
{
  FLASH_SEG0 (rx)  : ORIGIN = 0x08000000, LENGTH = 16K
  FLASH_SEG1 (rx)  : ORIGIN = 0x08004000, LENGTH = 16K
  RAM        (rwx) : ORIGIN = 0x20000000, LENGTH = 20K
}

PHDRS
{
  seg0 PT_LOAD FLAGS(5);
  seg1 PT_LOAD FLAGS(5);
  data PT_LOAD FLAGS(6);
}

_estack = ORIGIN(RAM) + LENGTH(RAM);

SECTIONS
{
  .isr_vector :
  {
    . = ALIGN(4);
    KEEP(*(.isr_vector))
    . = ALIGN(4);
  } > FLASH_SEG0 :seg0

  .text :
  {
    . = ALIGN(4);
    *(.text*)
    *(.rodata*)
    . = ALIGN(4);
  } > FLASH_SEG0 :seg0

  .pinara_seg2 ORIGIN(FLASH_SEG1) :
  {
    . = ALIGN(4);
    KEEP(*(.pinara_seg2_rodata*))
    KEEP(*(.pinara_seg2*))
    . = ALIGN(4);
  } > FLASH_SEG1 :seg1

  _sidata = LOADADDR(.data);

  .data :
  {
    . = ALIGN(4);
    _sdata = .;
    *(.data*)
    . = ALIGN(4);
    _edata = .;
  } > RAM AT > FLASH_SEG1 :data

  .bss (NOLOAD) :
  {
    . = ALIGN(4);
    _sbss = .;
    *(.bss*)
    *(COMMON)
    . = ALIGN(4);
    _ebss = .;
  } > RAM
}
"#,
    )
    .unwrap();

    let elf_path = work_dir.join("pinara_f103_multiseg.elf");
    let out = Command::new(gcc_exe)
        .args([
            "-mcpu=cortex-m3",
            "-mthumb",
            "-O0",
            "-g3",
            "-ffreestanding",
            "-fno-builtin",
            "-nostdlib",
            "-Wl,--no-warn-rwx-segments",
        ])
        .arg(format!("-T{}", ld_script.display()))
        .arg(&startup_c)
        .arg(&main_c)
        .arg("-o")
        .arg(&elf_path)
        .output()
        .expect("invoke arm-none-eabi-gcc");
    assert!(
        out.status.success(),
        "gcc failed: {}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    // Also extract a flat binary via arm-none-eabi-objcopy for separate-image tests
    let objcopy_exe = gcc_exe.with_file_name(if cfg!(windows) {
        "arm-none-eabi-objcopy.exe"
    } else {
        "arm-none-eabi-objcopy"
    });
    let bin_path = work_dir.join("pinara_f103_flat.bin");
    // Build a contiguous single-region ELF specifically for flat RawBin test so .bin is compact (< 2 KiB)
    let single_ld = fixture_dir.join("stm32f103_64k.ld");
    let single_main = fixture_dir.join("main.c");
    let single_elf = work_dir.join("pinara_f103_single.elf");
    let out_single = Command::new(gcc_exe)
        .args([
            "-mcpu=cortex-m3",
            "-mthumb",
            "-O0",
            "-g3",
            "-ffreestanding",
            "-fno-builtin",
            "-nostdlib",
        ])
        .arg(format!("-T{}", single_ld.display()))
        .arg(&startup_c)
        .arg(&single_main)
        .arg("-o")
        .arg(&single_elf)
        .output()
        .expect("invoke arm-none-eabi-gcc single");
    assert!(out_single.status.success());

    let out_bin = Command::new(&objcopy_exe)
        .args(["-O", "binary"])
        .arg(&single_elf)
        .arg(&bin_path)
        .output()
        .expect("invoke arm-none-eabi-objcopy");
    assert!(out_bin.status.success());

    (elf_path, single_elf)
}

fn observe_live_f103_running(
    openocd_exe: &Path,
    scripts_dir: Option<&Path>,
    chip: &TargetChipSpec,
    selector: &ProbeSelector,
) {
    let profile = chip.to_device_profile(selector.probe_kind, DeviceBackendKind::OpenOcd);
    let extra: Vec<PathBuf> = scripts_dir.into_iter().map(Path::to_path_buf).collect();
    let args =
        pinara_core::flash::build_common_openocd_prefix_args(&profile, selector, &extra).unwrap();
    let output = Command::new(openocd_exe)
        .args(args)
        .args([
            "-c",
            r#"init; poll; echo [stm32f1x.cpu curstate]; echo "MAGIC=[read_memory 0x20000000 32 1]"; echo "TICK=[read_memory 0x20000004 32 1]"; sleep 150; echo "TICK=[read_memory 0x20000004 32 1]"; shutdown"#,
        ])
        .output()
        .expect("run openocd non-intrusive observer");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.status.success(), "{log}");
    let values = |prefix: &str| {
        log.lines()
            .filter_map(|line| line.trim().strip_prefix(prefix))
            .map(|s| u32::from_str_radix(s.trim(), 16).unwrap())
            .collect::<Vec<_>>()
    };
    let ticks = values("TICK=0x");
    assert_eq!(values("MAGIC=0x"), [0x5049_4E41], "{log}");
    assert_eq!(ticks.len(), 2, "{log}");
    assert_ne!(
        ticks[0], ticks[1],
        "expected g_tick_count to advance while running: {ticks:?}\n{log}"
    );
    assert!(log.lines().any(|l| l.trim() == "running"), "{log}");
}

#[tokio::test]
#[ignore = "requires attached STM32F103 (64 KiB) + ST-LINK/V2 hardware"]
async fn hw_v02_end_to_end_multiseg_separate_bin_usb_dedup_and_cube_readonly() {
    let root = unique_temp_dir("hw-f103");
    let (report, chip, stlink) = discover_live_f103_env().await;

    let openocd = report.ready_openocd().expect("ready OpenOCD installation");
    assert!(
        openocd.scripts_dir.is_some(),
        "OpenOCD scripts_dir must be bound: {openocd:?}"
    );
    let gcc = report
        .ready_tool_path(ToolKind::ArmGcc)
        .expect("arm-none-eabi-gcc")
        .to_path_buf();
    let gdb = report
        .ready_tool_path(ToolKind::ArmGdb)
        .expect("arm-none-eabi-gdb")
        .to_path_buf();

    println!(
        "[HW] Probe: {:?}, OpenOCD: {} (scripts: {:?})",
        stlink,
        openocd.executable.display(),
        openocd.scripts_dir
    );

    let (multiseg_elf, single_elf) = compile_two_segment_f103_firmware(&root, &gcc);
    let flat_bin = root.join("pinara_f103_flat.bin");

    let artifact_store = ArtifactStore::new(root.join("artifacts"));
    let record_store = FlashRecordStore::new(root.join("records"));
    let locks = DeviceLockRegistry::new();

    // -------------------------------------------------------------------------
    // 1. Multi-PT_LOAD-segment firmware (`0x0800_0000` + `0x0800_4000` + `.data`)
    //    Flash + GDB Launch + Multi-segment verify + Breakpoint in 2nd segment!
    // -------------------------------------------------------------------------
    let multi_art = artifact_store
        .capture_sync(ArtifactCaptureInput {
            target_identity: None,
            artifact_id: "hw-multiseg".into(),
            workspace_root: root.clone(),
            target_id: Some("pinara_f103_multiseg.elf".into()),
            target_name: Some("pinara_f103_multiseg.elf".into()),
            build_configuration: None,
            configure_preset: "Debug".into(),
            toolchain_fingerprint: "arm-none-eabi-gcc".into(),
            configuration_digest: "hw-multi".into(),
            build_directory: root.clone(),
            original_elf_path: multiseg_elf,
            build_started_at_ms: 100,
            build_finished_at_ms: 200,
            source_state: SourceStateSummary::default(),
            diagnostics: DiagnosticsSummary::default(),
            memory_layout: pinara_core::MemoryLayoutSpec::default(),
            raw_build_output: None,
            flash_image: None,
        })
        .expect("capture multiseg ELF");

    let loadable = multi_art.loadable_segments();
    println!(
        "[HW] Multi-segment PT_LOAD count={}, total_bytes={}, dwarf={:?}",
        loadable.len(),
        multi_art.total_loadable_bytes(),
        multi_art.debug_info.dwarf_versions
    );
    assert!(
        loadable.len() >= 3,
        "expected >=3 loadable PT_LOAD segments (seg0, seg1@0x08004000, data), got: {loadable:?}"
    );
    assert!(
        loadable.iter().any(|s| s.paddr == 0x0800_4000),
        "expected discontiguous 2nd Flash segment at 0x08004000: {loadable:?}"
    );

    let multi_flash = run_routed_flash_pipeline(
        RoutedFlashRequest {
            task_id: TaskId(101),
            workspace_id: WorkspaceId(1),
            workspace_epoch: WorkspaceEpoch(1),
            workspace_root: root.clone(),
            artifact: multi_art.clone(),
            chip: chip.clone(),
            probe_selector: stlink.clone(),
            backend_preference: DeviceBackendPreference::Auto,
            openocd_executable: Some(openocd.executable.clone()),
            openocd_scripts_dir: openocd.scripts_dir.clone(),
            cube_programmer_executable: None,
            pyocd_executable: None,
            extra_search_dirs: vec![],
            options: FlashOptions::default(),
        },
        &locks,
        Some(&artifact_store),
        Some(&record_store),
        CancelToken::new(),
        None,
        None,
    )
    .await;
    assert!(
        multi_flash.record.is_verified_success(),
        "multiseg flash failed: {:?}",
        multi_flash.record
    );
    assert_eq!(multi_flash.record.support_tier, SupportTier::Verified);
    println!(
        "[HW] Multi-segment OpenOCD flash OK in {} ms (device_id={:?}, voltage={:?} V)",
        multi_flash.record.duration_ms,
        multi_flash.record.observed_device_id,
        multi_flash.record.observed_voltage_v
    );

    // Launch GDB stopping at `pinara_seg2_accumulate` in the 2nd Flash segment (`>= 0x0800_4000`)!
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let (stop_tx, stop_rx) = oneshot::channel();
    let locks_dbg = locks.clone();
    let store_dbg = artifact_store.clone();
    let dbg_req = RoutedDebugRequest {
        task_id: TaskId(102),
        workspace_id: WorkspaceId(1),
        chip: chip.clone(),
        probe_selector: stlink.clone(),
        backend_preference: DeviceBackendPreference::Auto,
        artifact: multi_art.clone(),
        openocd: Some(openocd.executable.clone()),
        openocd_scripts_dir: openocd.scripts_dir.clone(),
        pyocd: None,
        gdb: gdb.clone(),
        mode: DebugMode::Launch {
            stop_at: Some("pinara_seg2_accumulate".into()),
        },
    };
    let dbg_job = tokio::spawn(async move {
        run_routed_interactive_debug_session(
            dbg_req,
            &locks_dbg,
            &store_dbg,
            stop_rx,
            DebugControls {
                initial: vec![],
                commands: cmd_rx,
                events: ev_tx,
            },
        )
        .await
    });

    let mut saw_verified = false;
    let mut halted_pc = None;
    let mut stop_tx_opt = Some(stop_tx);
    while let Some(ev) = tokio::time::timeout(Duration::from_secs(40), ev_rx.recv())
        .await
        .expect("debug event timeout")
    {
        match ev {
            DebugEvent::State(DebugState::Verified) => saw_verified = true,
            DebugEvent::Stopped { stop, .. } => {
                let _ = cmd_tx.send(DebugCommand::InspectStop(stop));
            }
            DebugEvent::Overview(_, overview) => {
                if let Some(top) = overview.frames.expect("stack frames").first() {
                    println!(
                        "[HW] GDB stopped at fn={:?}, addr={:?}, file={:?}:{}",
                        top.function,
                        top.address,
                        top.source.as_ref().map(|s| &s.path),
                        top.source.as_ref().map(|s| s.line).unwrap_or(0)
                    );
                    halted_pc = Some((top.function.clone(), top.address.clone()));
                }
                if let Some(tx) = stop_tx_opt.take() {
                    let _ = tx.send(StopPolicy::Resume);
                }
            }
            _ => {}
        }
    }
    let policy = dbg_job.await.unwrap().expect("multiseg debug session");
    assert_eq!(policy, StopPolicy::Resume);
    assert!(saw_verified, "must pass multi-segment verify_image stage");
    let (fn_name, pc_hex) = halted_pc.expect("stopped frame at pinara_seg2_accumulate");
    assert_eq!(fn_name.as_deref(), Some("pinara_seg2_accumulate"));
    let pc_str = pc_hex.expect("stopped frame PC address");
    let pc_val =
        u64::from_str_radix(pc_str.trim_start_matches("0x"), 16).expect("parse PC hex address");
    assert!(
        (0x0800_4000..0x0800_8000).contains(&pc_val),
        "expected breakpoint PC in 2nd Flash segment 0x08004000..0x08008000, got 0x{pc_val:08X}"
    );

    // -------------------------------------------------------------------------
    // 2. Non-intrusive USB probe enumeration while F103 is running!
    // -------------------------------------------------------------------------
    observe_live_f103_running(
        &openocd.executable,
        openocd.scripts_dir.as_deref(),
        &chip,
        &stlink,
    );
    for round in 0..3 {
        let inv = enumerate_probes().await.expect("pure USB enumerate_probes");
        let stlinks: Vec<_> = inv
            .connected
            .iter()
            .filter(|p| p.selector.probe_kind == ProbeKind::StLink)
            .collect();
        assert_eq!(
            stlinks.len(),
            1,
            "round {round}: composite/PnP+rusb must deduplicate to 1 ST-LINK: {:?}",
            inv.connected
        );
        assert_eq!(stlinks[0].selector.raw_serial, stlink.raw_serial);
    }
    // MCU must STILL be running without reset or halt after 3 USB probe refreshes!
    observe_live_f103_running(
        &openocd.executable,
        openocd.scripts_dir.as_deref(),
        &chip,
        &stlink,
    );

    // -------------------------------------------------------------------------
    // 3. Separate RawBin program image (`0x08000000`) + ELF symbol snapshot
    //    verified in BOTH routed Flash and GDB Launch!
    // -------------------------------------------------------------------------
    let sep_art = artifact_store
        .capture_with_program_image_sync(
            ArtifactCaptureInput {
                target_identity: None,
                artifact_id: "hw-sep-bin".into(),
                workspace_root: root.clone(),
                target_id: Some("pinara_f103_single.elf".into()),
                target_name: Some("pinara_f103_single.elf".into()),
                build_configuration: None,
                configure_preset: "Debug".into(),
                toolchain_fingerprint: "arm-none-eabi-gcc".into(),
                configuration_digest: "hw-sep".into(),
                build_directory: root.clone(),
                original_elf_path: single_elf,
                build_started_at_ms: 300,
                build_finished_at_ms: 400,
                source_state: SourceStateSummary::default(),
                diagnostics: DiagnosticsSummary::default(),
                memory_layout: pinara_core::MemoryLayoutSpec::default(),
                raw_build_output: None,
                flash_image: None,
            },
            Some(ProgramImageInput {
                updated_this_run: true,
                format: ProgramImageFormat::RawBin,
                original_image_path: flat_bin,
                base_address: Some(0x0800_0000),
            }),
        )
        .expect("capture separate RawBin + ELF artifact");

    let sep_flash = run_routed_flash_pipeline(
        RoutedFlashRequest {
            task_id: TaskId(103),
            workspace_id: WorkspaceId(1),
            workspace_epoch: WorkspaceEpoch(1),
            workspace_root: root.clone(),
            artifact: sep_art.clone(),
            chip: chip.clone(),
            probe_selector: stlink.clone(),
            backend_preference: DeviceBackendPreference::Auto,
            openocd_executable: Some(openocd.executable.clone()),
            openocd_scripts_dir: openocd.scripts_dir.clone(),
            cube_programmer_executable: None,
            pyocd_executable: None,
            extra_search_dirs: vec![],
            options: FlashOptions::default(),
        },
        &locks,
        Some(&artifact_store),
        Some(&record_store),
        CancelToken::new(),
        None,
        None,
    )
    .await;
    assert!(
        sep_flash.record.is_verified_success(),
        "separate .bin flash failed: {:?}",
        sep_flash.record
    );
    assert!(sep_flash.record.program_image_sha256.is_some());

    let (cmd_tx2, cmd_rx2) = mpsc::unbounded_channel();
    let (ev_tx2, mut ev_rx2) = mpsc::unbounded_channel();
    let (stop_tx2, stop_rx2) = oneshot::channel();
    let locks_dbg2 = locks.clone();
    let store_dbg2 = artifact_store.clone();
    let sep_dbg_req = RoutedDebugRequest {
        task_id: TaskId(104),
        workspace_id: WorkspaceId(1),
        chip: chip.clone(),
        probe_selector: stlink.clone(),
        backend_preference: DeviceBackendPreference::Auto,
        artifact: sep_art,
        openocd: Some(openocd.executable.clone()),
        openocd_scripts_dir: openocd.scripts_dir.clone(),
        pyocd: None,
        gdb,
        mode: DebugMode::Launch {
            stop_at: Some("main".into()),
        },
    };
    let sep_dbg_job = tokio::spawn(async move {
        run_routed_interactive_debug_session(
            sep_dbg_req,
            &locks_dbg2,
            &store_dbg2,
            stop_rx2,
            DebugControls {
                initial: vec![],
                commands: cmd_rx2,
                events: ev_tx2,
            },
        )
        .await
    });
    let mut stop_tx2_opt = Some(stop_tx2);
    let mut hit_main = false;
    while let Some(ev) = tokio::time::timeout(Duration::from_secs(40), ev_rx2.recv())
        .await
        .expect("separate bin debug timeout")
    {
        match ev {
            DebugEvent::Stopped { stop, .. } => {
                let _ = cmd_tx2.send(DebugCommand::InspectStop(stop));
            }
            DebugEvent::Overview(_, overview) => {
                hit_main = overview
                    .frames
                    .expect("stack frames")
                    .first()
                    .and_then(|f| f.function.as_deref())
                    == Some("main");
                if let Some(tx) = stop_tx2_opt.take() {
                    let _ = tx.send(StopPolicy::Resume);
                }
            }
            _ => {}
        }
    }
    assert_eq!(sep_dbg_job.await.unwrap().unwrap(), StopPolicy::Resume);
    assert!(
        hit_main,
        "GDB must resolve `main` from symbol_elf_path after flashing RawBin"
    );

    // -------------------------------------------------------------------------
    // 4. Official STM32_Programmer_CLI Read-Only Device Info + Flash (if installed)
    //    NEVER alters RDP level or burns irreversible Option Bytes!
    // -------------------------------------------------------------------------
    if let Some(cube_tool) =
        report.ready_device_backend_tool(DeviceBackendToolKind::Stm32CubeProgrammerCli)
    {
        println!(
            "[HW] Testing STM32_Programmer_CLI ({:?}): {}",
            cube_tool.version,
            cube_tool.executable.display()
        );
        let maint_info = run_stlink_maintenance(
            StLinkMaintenanceRequest {
                task_id: TaskId(105),
                workspace_id: WorkspaceId(1),
                workspace_epoch: WorkspaceEpoch(1),
                working_dir: root.clone(),
                cube_programmer_executable: cube_tool.executable.clone(),
                chip: chip.clone(),
                probe_selector: stlink.clone(),
                action: StLinkMaintenanceAction::ReadDeviceInfo,
                confirmation: None,
                timeout_secs: 30,
            },
            &locks,
            CancelToken::new(),
        )
        .await;
        assert!(
            maint_info.succeeded,
            "STM32_Programmer_CLI ReadDeviceInfo failed: {maint_info:?}"
        );
        println!(
            "[HW] CubeProgrammer ReadDeviceInfo OK in {} ms: device_id={:?}, flash_kib={:?}, rdp={:?}",
            maint_info.duration_ms,
            maint_info.parsed_output.device_id,
            maint_info.parsed_output.flash_size_kib,
            maint_info.parsed_output.rdp_level
        );
        assert_eq!(maint_info.parsed_output.device_id.as_deref(), Some("0x410"));

        // Also verify routed CubeProgrammerCli flash + verify + reset on real F103!
        let cube_flash = run_routed_flash_pipeline(
            RoutedFlashRequest {
                task_id: TaskId(106),
                workspace_id: WorkspaceId(1),
                workspace_epoch: WorkspaceEpoch(1),
                workspace_root: root.clone(),
                artifact: multi_art,
                chip: chip.clone(),
                probe_selector: stlink.clone(),
                backend_preference: DeviceBackendPreference::CubeProgrammerCli,
                openocd_executable: None,
                openocd_scripts_dir: None,
                cube_programmer_executable: Some(cube_tool.executable.clone()),
                pyocd_executable: None,
                extra_search_dirs: vec![],
                options: FlashOptions::default(),
            },
            &locks,
            Some(&artifact_store),
            Some(&record_store),
            CancelToken::new(),
            None,
            None,
        )
        .await;
        assert!(
            cube_flash.record.is_verified_success(),
            "CubeProgrammerCli real F103 flash failed: {:?}",
            cube_flash.record
        );
        assert_eq!(
            cube_flash.record.backend_kind,
            DeviceBackendKind::CubeProgrammerCli
        );
        assert_eq!(cube_flash.record.support_tier, SupportTier::Experimental);
        println!(
            "[HW] CubeProgrammerCli flash+verify+reset OK in {} ms",
            cube_flash.record.duration_ms
        );

        observe_live_f103_running(
            &openocd.executable,
            openocd.scripts_dir.as_deref(),
            &chip,
            &stlink,
        );
    }
}

// =============================================================================
// Codex Audit Regression Suite (P1-2..4, P2-1..2, P2-5..7)
// =============================================================================

#[cfg(windows)]
#[tokio::test]
async fn p1_3_stlink_maintenance_session_blocks_device_id_mismatch_probe_swap_and_cancel() {
    let root = unique_temp_dir("p1-3-maint-guards");
    let log_path = root.join("cube_calls.log");
    let state_path = root.join("cube_state.json");

    let cube_shim = write_python_shim(
        &root,
        "STM32_Programmer_CLI",
        &format!(
            r#"import sys, json, time
with open(r"{log}", "a", encoding="utf-8") as lf:
    lf.write(" ".join(sys.argv[1:]) + "\n")
with open(r"{state}", "r", encoding="utf-8") as sf:
    st = json.load(sf)
if st.get("sleep_sec", 0) > 0:
    time.sleep(st["sleep_sec"])
print(f"ST-LINK SN  : {{st['sn']}}")
if st.get("dev_id"):
    print(f"Device ID   : {{st['dev_id']}}")
if st.get("dev_name"):
    print(f"Device name : {{st['dev_name']}}")
if st.get("flash_kib"):
    print(f"Flash size  : {{st['flash_kib']}} KiB")
print("RDP         : 0xAA (Level 0)")
if "-e" in sys.argv:
    print("Mass erase successfully achieved")
if "-rdu" in sys.argv:
    print("Read out protection deactivated")
    print("Option Bytes successfully programmed")
sys.exit(0)
"#,
            log = log_path.display(),
            state = state_path.display()
        ),
    );

    let f103 = find_target_chip("stm32f103_md").unwrap(); // expects 0x410
    let stlink_1 = ProbeSelector::with_serial(ProbeKind::StLink, "37FF0001");
    let locks = DeviceLockRegistry::new();

    // 1. Device ID mismatch (`0x414` connected while project expects `0x410` F103 MD):
    //    `open_and_inspect` must fail, release lease, and forbid destructive commands!
    std::fs::write(
        &state_path,
        r#"{"sn": "37FF0001", "dev_id": "0x414", "dev_name": "STM32F103 High-density", "flash_kib": 256}"#,
    )
    .unwrap();
    let mismatch_res = StLinkMaintenanceSession::open_and_inspect(
        StLinkMaintenanceInspectRequest {
            task_id: TaskId(1),
            workspace_id: WorkspaceId(1),
            workspace_epoch: WorkspaceEpoch(1),
            working_dir: root.clone(),
            cube_programmer_executable: cube_shim.clone(),
            chip: f103.clone(),
            probe_selector: stlink_1.clone(),
            timeout_secs: 15,
        },
        &locks,
        CancelToken::new(),
    )
    .await;
    assert!(mismatch_res.is_err());
    assert!(locks.active_leases().is_empty());

    // 2. Probe swapped AFTER confirmation (or target MCU swapped between inspect and execute):
    std::fs::write(
        &state_path,
        r#"{"sn": "37FF0001", "dev_id": "0x410", "dev_name": "STM32F103 Medium-density", "flash_kib": 64}"#,
    )
    .unwrap();
    let session = StLinkMaintenanceSession::open_and_inspect(
        StLinkMaintenanceInspectRequest {
            task_id: TaskId(2),
            workspace_id: WorkspaceId(1),
            workspace_epoch: WorkspaceEpoch(1),
            working_dir: root.clone(),
            cube_programmer_executable: cube_shim.clone(),
            chip: f103.clone(),
            probe_selector: stlink_1.clone(),
            timeout_secs: 15,
        },
        &locks,
        CancelToken::new(),
    )
    .await
    .unwrap_or_else(|e| panic!("expected open_and_inspect ok, got {e:?}"));
    // Lease MUST remain held while session is open awaiting user confirmation!
    assert_eq!(locks.active_leases().len(), 1);
    let confirmation = session
        .build_confirmation(StLinkMaintenanceAction::MassErase)
        .unwrap();

    // Simulate probe swap right before user clicks Confirm & Execute:
    std::fs::write(
        &state_path,
        r#"{"sn": "37FF9999_OTHER", "dev_id": "0x410", "dev_name": "STM32F103 Medium-density", "flash_kib": 64}"#,
    )
    .unwrap();
    let swapped_out = session
        .execute_confirmed(
            TaskId(3),
            StLinkMaintenanceAction::MassErase,
            confirmation,
            CancelToken::new(),
        )
        .await;
    assert!(!swapped_out.succeeded, "{swapped_out:?}");
    assert!(locks.active_leases().is_empty());

    // 3. Cancel before / during pre-execution check -> lease released, zero destructive calls!
    std::fs::write(
        &state_path,
        r#"{"sn": "37FF0001", "dev_id": "0x410", "dev_name": "STM32F103 Medium-density", "flash_kib": 64}"#,
    )
    .unwrap();
    let session_cancel = StLinkMaintenanceSession::open_and_inspect(
        StLinkMaintenanceInspectRequest {
            task_id: TaskId(4),
            workspace_id: WorkspaceId(1),
            workspace_epoch: WorkspaceEpoch(1),
            working_dir: root.clone(),
            cube_programmer_executable: cube_shim.clone(),
            chip: f103.clone(),
            probe_selector: stlink_1,
            timeout_secs: 15,
        },
        &locks,
        CancelToken::new(),
    )
    .await
    .unwrap_or_else(|e| panic!("expected open_and_inspect ok, got {e:?}"));
    let conf_rdp = session_cancel
        .build_confirmation(StLinkMaintenanceAction::UnlockReadProtectionLevel0)
        .unwrap();
    let pre_cancelled = CancelToken::new();
    pre_cancelled.cancel();
    let cancelled_out = session_cancel
        .execute_confirmed(
            TaskId(5),
            StLinkMaintenanceAction::UnlockReadProtectionLevel0,
            conf_rdp,
            pre_cancelled,
        )
        .await;
    assert!(!cancelled_out.succeeded);
    assert!(locks.active_leases().is_empty());

    // Assert ZERO destructive flags (`-e all` or `-rdu`) were EVER dispatched across all 3 negative scenarios!
    let calls = std::fs::read_to_string(&log_path).unwrap();
    assert!(
        !calls.contains("-e all") && !calls.contains("-rdu"),
        "destructive commands must NEVER be dispatched on mismatch, probe swap, or cancel:\n{calls}"
    );
}

#[cfg(windows)]
#[tokio::test]
async fn p1_4_and_p2_1_pyocd_flash_exact_uid_readback_mismatch_and_disable_reset() {
    let root = unique_temp_dir("p1-4-pyocd-flash");
    let log_path = root.join("pyocd_flash.log");
    let mode_path = root.join("pyocd_mode.json");
    let mem_path = root.join("sim_flash.bin");

    let pyocd_shim = write_python_shim(
        &root,
        "pyocd",
        &format!(
            r#"import sys, json, re, shutil
with open(r"{log}", "a", encoding="utf-8") as lf:
    lf.write(" ".join(sys.argv[1:]) + "\n")
with open(r"{mode}", "r", encoding="utf-8") as mf:
    cfg = json.load(mf)
sub = sys.argv[1] if len(sys.argv) > 1 else ""
if sub == "json":
    boards = [{{"unique_id": u}} for u in cfg["uids"]]
    print(json.dumps({{"pyocd_version": "0.36.0", "status": 0, "boards": boards}}))
    sys.exit(0)
elif sub == "flash":
    img = sys.argv[-1]
    shutil.copyfile(img, r"{mem}")
    print("0000900 I Erased 4096 bytes (1 sector), programmed 128 bytes (1 page), skipped 0 bytes [loader]")
    sys.exit(0)
elif sub == "cmd":
    if cfg.get("omit_savemem", False):
        sys.exit(0)
    with open(r"{mem}", "rb") as f:
        data = bytearray(f.read())
    if cfg.get("corrupt_byte", False) and len(data) > 5:
        data[5] ^= 0xFF
    for i, a in enumerate(sys.argv):
        if a == "-c" and i + 1 < len(sys.argv):
            m = re.match(r'^savemem\s+0x([0-9A-Fa-f]+)\s+(\d+)\s+"([^"]+)"$', sys.argv[i + 1])
            if m:
                ln = int(m.group(2))
                with open(m.group(3), "wb") as out_f:
                    out_f.write(bytes(data[:ln]))
    sys.exit(0)
elif sub == "reset":
    if cfg.get("fail_reset", False):
        print("0001000 C SWD reset fault [__main__]")
        sys.exit(1)
    print("Resetting target")
    sys.exit(0)
sys.exit(1)
"#,
            log = log_path.display(),
            mode = mode_path.display(),
            mem = mem_path.display()
        ),
    );

    let artifact_store = ArtifactStore::new(root.join("artifacts"));
    let locks = DeviceLockRegistry::new();
    let elf_bytes = SyntheticArmElfBuilder::new(0x0800_0041)
        .add_pt_load(0x0800_0000, 0x0800_0000, vec![0x5A; 128], 128, 5)
        .add_section(".debug_info", 1, 0, dwarf_cu_bytes(4))
        .add_section(".debug_abbrev", 1, 0, dwarf_abbrev_bytes())
        .add_section(".debug_line", 1, 0, dwarf_line_bytes(4))
        .build();
    let elf_p = root.join("app.elf");
    let bin_p = root.join("app.bin");
    std::fs::write(&elf_p, &elf_bytes).unwrap();
    std::fs::write(&bin_p, vec![0xA5; 128]).unwrap();

    let artifact = artifact_store
        .capture_with_program_image_sync(
            ArtifactCaptureInput {
                target_identity: None,
                artifact_id: "art-u5".into(),
                workspace_root: root.clone(),
                target_id: Some("app".into()),
                target_name: Some("app".into()),
                build_configuration: None,
                configure_preset: "Debug".into(),
                toolchain_fingerprint: "gcc".into(),
                configuration_digest: "cfg".into(),
                build_directory: root.join("build"),
                original_elf_path: elf_p,
                build_started_at_ms: 1,
                build_finished_at_ms: 2,
                source_state: SourceStateSummary::default(),
                diagnostics: DiagnosticsSummary::default(),
                memory_layout: pinara_core::MemoryLayoutSpec::default(),
                raw_build_output: None,
                flash_image: None,
            },
            Some(ProgramImageInput {
                updated_this_run: true,
                format: ProgramImageFormat::RawBin,
                original_image_path: bin_p,
                base_address: Some(0x0800_0000),
            }),
        )
        .unwrap();

    // Pack-only chip `STM32U575ZITx` must keep exact target `stm32u575zitx` (never truncated to 11 chars!)
    let pack_p = root.join("Keil.STM32U5xx_DFP.pack");
    std::fs::write(&pack_p, b"pack").unwrap();
    let u5_chip =
        resolve_target_chip_with_assets("STM32U575ZITx", Some(pack_p), None).expect("resolve U5");
    assert_eq!(u5_chip.pyocd_target.as_deref(), Some("stm32u575zitx"));
    assert!(!u5_chip.openocd_native_flash_supported);

    let dap_sel = ProbeSelector::with_serial(ProbeKind::CmsisDap, "DAP-123");

    // 1. Selected UID `DAP-123` unplugged, leaving only substring superstring `0700-DAP-123-XYZ`:
    //    MUST reject before calling `pyocd flash`!
    std::fs::write(&mode_path, r#"{"uids": ["0700-DAP-123-XYZ"]}"#).unwrap();
    let sub_out = run_routed_flash_pipeline(
        RoutedFlashRequest {
            task_id: TaskId(1),
            workspace_id: WorkspaceId(1),
            workspace_epoch: WorkspaceEpoch(1),
            workspace_root: root.clone(),
            artifact: artifact.clone(),
            chip: u5_chip.clone(),
            probe_selector: dap_sel.clone(),
            backend_preference: DeviceBackendPreference::Auto,
            openocd_executable: None,
            openocd_scripts_dir: None,
            cube_programmer_executable: None,
            pyocd_executable: Some(pyocd_shim.clone()),
            extra_search_dirs: vec![],
            options: FlashOptions::default(),
        },
        &locks,
        Some(&artifact_store),
        None,
        CancelToken::new(),
        None,
        None,
    )
    .await;
    assert_eq!(sub_out.record.status, FlashStatus::Failed);
    assert_eq!(
        sub_out.record.failure_kind,
        Some(FlashFailureKind::ProbeNotFound)
    );
    let log1 = std::fs::read_to_string(&log_path).unwrap();
    assert!(
        !log1.contains("flash "),
        "must never run pyocd flash on substring UID: {log1}"
    );

    // 2. Write succeeds, but readback bytes mismatch -> MUST fail verification and NOT reset!
    std::fs::write(&log_path, "").unwrap();
    std::fs::write(&mode_path, r#"{"uids": ["DAP-123"], "corrupt_byte": true}"#).unwrap();
    let bad_rb = run_routed_flash_pipeline(
        RoutedFlashRequest {
            task_id: TaskId(2),
            workspace_id: WorkspaceId(1),
            workspace_epoch: WorkspaceEpoch(1),
            workspace_root: root.clone(),
            artifact: artifact.clone(),
            chip: u5_chip.clone(),
            probe_selector: dap_sel.clone(),
            backend_preference: DeviceBackendPreference::Auto,
            openocd_executable: None,
            openocd_scripts_dir: None,
            cube_programmer_executable: None,
            pyocd_executable: Some(pyocd_shim.clone()),
            extra_search_dirs: vec![],
            options: FlashOptions::default(),
        },
        &locks,
        Some(&artifact_store),
        None,
        CancelToken::new(),
        None,
        None,
    )
    .await;
    assert_eq!(bad_rb.record.status, FlashStatus::Failed);
    assert_eq!(
        bad_rb.record.failure_kind,
        Some(FlashFailureKind::VerifyFailed)
    );
    assert_eq!(bad_rb.record.program_outcome, FlashStepOutcome::Succeeded);
    assert_eq!(bad_rb.record.verify_outcome, FlashStepOutcome::Failed);
    assert!(!bad_rb.record.is_verified_success());
    let log2 = std::fs::read_to_string(&log_path).unwrap();
    assert!(log2.contains("-t stm32u575zitx"));
    assert!(
        !log2.lines().any(|l| l.starts_with("reset ")),
        "must not reset target after verify mismatch: {log2}"
    );

    // 3. Disable reset (`reset_and_run: false`) -> passes `--no-reset`, verifies readback, skips `pyocd reset`!
    std::fs::write(&log_path, "").unwrap();
    std::fs::write(
        &mode_path,
        r#"{"uids": ["DAP-123"], "corrupt_byte": false}"#,
    )
    .unwrap();
    let no_rst = run_routed_flash_pipeline(
        RoutedFlashRequest {
            task_id: TaskId(3),
            workspace_id: WorkspaceId(1),
            workspace_epoch: WorkspaceEpoch(1),
            workspace_root: root.clone(),
            artifact: artifact.clone(),
            chip: u5_chip.clone(),
            probe_selector: dap_sel.clone(),
            backend_preference: DeviceBackendPreference::Auto,
            openocd_executable: None,
            openocd_scripts_dir: None,
            cube_programmer_executable: None,
            pyocd_executable: Some(pyocd_shim.clone()),
            extra_search_dirs: vec![],
            options: FlashOptions {
                verify: true,
                reset_and_run: false,
                ..Default::default()
            },
        },
        &locks,
        Some(&artifact_store),
        None,
        CancelToken::new(),
        None,
        None,
    )
    .await;
    assert!(no_rst.record.is_verified_success(), "{:?}", no_rst.record);
    assert_eq!(no_rst.record.reset_outcome, FlashStepOutcome::Skipped);
    let log3 = std::fs::read_to_string(&log_path).unwrap();
    assert!(log3.contains("--no-reset"), "{log3}");
    assert!(
        !log3.lines().any(|l| l.starts_with("reset ")),
        "must not invoke pyocd reset when reset_and_run=false: {log3}"
    );

    // 4. Reset failure (`reset_and_run: true`, `pyocd reset` exits 1) -> propagates `ResetFailed`!
    std::fs::write(&log_path, "").unwrap();
    std::fs::write(
        &mode_path,
        r#"{"uids": ["DAP-123"], "corrupt_byte": false, "fail_reset": true}"#,
    )
    .unwrap();
    let fail_rst = run_routed_flash_pipeline(
        RoutedFlashRequest {
            task_id: TaskId(4),
            workspace_id: WorkspaceId(1),
            workspace_epoch: WorkspaceEpoch(1),
            workspace_root: root.clone(),
            artifact,
            chip: u5_chip,
            probe_selector: dap_sel,
            backend_preference: DeviceBackendPreference::Auto,
            openocd_executable: None,
            openocd_scripts_dir: None,
            cube_programmer_executable: None,
            pyocd_executable: Some(pyocd_shim),
            extra_search_dirs: vec![],
            options: FlashOptions::default(),
        },
        &locks,
        Some(&artifact_store),
        None,
        CancelToken::new(),
        None,
        None,
    )
    .await;
    assert_eq!(fail_rst.record.status, FlashStatus::Failed);
    assert_eq!(
        fail_rst.record.failure_kind,
        Some(FlashFailureKind::ResetFailed)
    );
    assert_eq!(fail_rst.record.program_outcome, FlashStepOutcome::Succeeded);
    assert_eq!(fail_rst.record.verify_outcome, FlashStepOutcome::Succeeded);
    assert_eq!(fail_rst.record.reset_outcome, FlashStepOutcome::Failed);
}

#[cfg(windows)]
#[tokio::test]
async fn p1_4_and_p2_2_pyocd_debug_preflash_cancel_readback_reset_halt_and_disconnect_policies() {
    let root = unique_temp_dir("p2-2-pyocd-debug");
    let pyocd_log = root.join("pyocd_dbg.log");
    let gdb_log = root.join("gdb_mi.log");
    let cfg_path = root.join("dbg_cfg.json");
    let preflash_flag = root.join("preflash_started.flag");

    let pyocd_shim = write_python_shim(
        &root,
        "pyocd",
        &format!(
            r#"import sys, json, time, socket
with open(r"{log}", "a", encoding="utf-8") as lf:
    lf.write(" ".join(sys.argv[1:]) + "\n")
with open(r"{cfg}", "r", encoding="utf-8") as cf:
    cfg = json.load(cf)
sub = sys.argv[1] if len(sys.argv) > 1 else ""
if sub == "json":
    print(json.dumps({{"pyocd_version": "0.36.0", "status": 0, "boards": [{{"unique_id": u}} for u in cfg["uids"]]}}))
    sys.exit(0)
elif sub == "flash":
    with open(r"{flag}", "w", encoding="utf-8") as ff:
        ff.write("started")
    if cfg.get("hang_preflash", False):
        time.sleep(60)
    print("0000800 I Erased 4096 bytes (1 sector), programmed 64 bytes (1 page) [loader]")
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
        while True:
            chunk = conn.recv(1024)
            if not chunk:
                break
    finally:
        conn.close()
        srv.close()
    sys.exit(cfg.get("server_exit_code", 0))
sys.exit(1)
"#,
            log = pyocd_log.display(),
            cfg = cfg_path.display(),
            flag = preflash_flag.display()
        ),
    );

    let gdb_shim = write_python_shim(
        &root,
        "fake_gdb",
        &format!(
            r#"import sys, json, re, socket
with open(r"{cfg}", "r", encoding="utf-8") as cf:
    cfg = json.load(cf)
sock = None
print("(gdb)", flush=True)
for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    with open(r"{log}", "a", encoding="utf-8") as lf:
        lf.write(line + "\n")
    m = re.match(r"^(\d+)(.*)$", line)
    tok = m.group(1) if m else ""
    cmd = m.group(2).strip() if m else line
    if cmd.startswith("-target-select"):
        pm = re.search(r"127\.0\.0\.1:(\d+)", cmd)
        if pm:
            sock = socket.create_connection(("127.0.0.1", int(pm.group(1))), timeout=5)
        print(f"{{tok}}^connected", flush=True)
        print('*stopped,reason="signal-received",frame={{addr="0x08000000",func="Reset_Handler",args=[]}},thread-id="1",stopped-threads="all"', flush=True)
    elif cmd.startswith("-data-read-memory-bytes"):
        parts = cmd.split()
        ln = int(parts[-1])
        byte_hex = cfg.get("readback_hex", "ab" * ln)
        print(tok + '^done,memory=[{{begin="' + parts[-2] + '",offset="0x00000000",end="0x08000100",contents="' + byte_hex + '"}}]', flush=True)
    elif "monitor reset halt" in cmd:
        if cfg.get("fail_reset_halt", False):
            print(f'{{tok}}^error,msg="SWD reset halt failed"', flush=True)
        else:
            print(f"{{tok}}^done", flush=True)
    elif cmd.startswith("-break-insert"):
        print(tok + '^done,bkpt={{number="1",type="hw breakpoint",disp="del",enabled="n",addr="0x08000040",func="main",file="main.c",fullname="E:/main.c",line="5"}}', flush=True)
    elif cmd.startswith("-exec-continue"):
        print(f"{{tok}}^running", flush=True)
        print('*running,thread-id="all"', flush=True)
        print('*stopped,reason="breakpoint-hit",disp="del",bkptno="1",frame={{addr="0x08000040",func="main",args=[],file="main.c",fullname="E:/main.c",line="5"}},thread-id="1",stopped-threads="all"', flush=True)
    elif cmd.startswith("-target-disconnect") or cmd.startswith("-target-detach"):
        if sock is not None:
            sock.close()
            sock = None
        print(f"{{tok}}^done", flush=True)
    elif cmd.startswith("-gdb-exit"):
        if sock is not None:
            sock.close()
            sock = None
        print(f"{{tok}}^exit", flush=True)
        sys.exit(0)
    else:
        print(f"{{tok}}^done", flush=True)
"#,
            cfg = cfg_path.display(),
            log = gdb_log.display()
        ),
    );

    let store = ArtifactStore::new(root.join("artifacts"));
    let locks = DeviceLockRegistry::new();
    let elf_bytes = SyntheticArmElfBuilder::new(0x0800_0041)
        .add_pt_load(0x0800_0000, 0x0800_0000, vec![0xAB; 64], 64, 5)
        .add_section(".debug_info", 1, 0, dwarf_cu_bytes(4))
        .add_section(".debug_abbrev", 1, 0, dwarf_abbrev_bytes())
        .add_section(".debug_line", 1, 0, dwarf_line_bytes(4))
        .build();
    let elf_p = root.join("sym.elf");
    let bin_p = root.join("img.bin");
    std::fs::write(&elf_p, &elf_bytes).unwrap();
    std::fs::write(&bin_p, vec![0xAB; 64]).unwrap();
    let sep_art = store
        .capture_with_program_image_sync(
            ArtifactCaptureInput {
                target_identity: None,
                artifact_id: "dbg-sep".into(),
                workspace_root: root.clone(),
                target_id: Some("app".into()),
                target_name: Some("app".into()),
                build_configuration: None,
                configure_preset: "Debug".into(),
                toolchain_fingerprint: "gcc".into(),
                configuration_digest: "cfg".into(),
                build_directory: root.join("build"),
                original_elf_path: elf_p,
                build_started_at_ms: 1,
                build_finished_at_ms: 2,
                source_state: SourceStateSummary::default(),
                diagnostics: DiagnosticsSummary::default(),
                memory_layout: pinara_core::MemoryLayoutSpec::default(),
                raw_build_output: None,
                flash_image: None,
            },
            Some(ProgramImageInput {
                updated_this_run: true,
                format: ProgramImageFormat::RawBin,
                original_image_path: bin_p,
                base_address: Some(0x0800_0000),
            }),
        )
        .unwrap();

    let pack_p = root.join("Keil.STM32U5xx_DFP.pack");
    std::fs::write(&pack_p, b"pack").unwrap();
    let u5 = resolve_target_chip_with_assets("STM32U575ZITx", Some(pack_p), None).unwrap();
    let dap = ProbeSelector::with_serial(ProbeKind::CmsisDap, "DaP-Dbg-01");

    // 1. Cancel during blocking separate-image pre-flash -> kills pre-flash immediately,
    //    NEVER starts `pyocd gdbserver`, and releases `DeviceLease`!
    std::fs::write(
        &cfg_path,
        r#"{"uids": ["DaP-Dbg-01"], "hang_preflash": true}"#,
    )
    .unwrap();
    let (stop_tx, stop_rx) = oneshot::channel();
    let (_cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let (ev_tx, _ev_rx) = mpsc::unbounded_channel();
    let locks_c = locks.clone();
    let store_c = store.clone();
    let req_cancel = RoutedDebugRequest {
        task_id: TaskId(10),
        workspace_id: WorkspaceId(1),
        chip: u5.clone(),
        probe_selector: dap.clone(),
        backend_preference: DeviceBackendPreference::Auto,
        artifact: sep_art.clone(),
        openocd: None,
        openocd_scripts_dir: None,
        pyocd: Some(pyocd_shim.clone()),
        gdb: gdb_shim.clone(),
        mode: DebugMode::Launch {
            stop_at: Some("main".into()),
        },
    };
    let cancel_started = std::time::Instant::now();
    let job = tokio::spawn(async move {
        run_routed_interactive_debug_session(
            req_cancel,
            &locks_c,
            &store_c,
            stop_rx,
            DebugControls {
                initial: vec![],
                commands: cmd_rx,
                events: ev_tx,
            },
        )
        .await
    });
    while !preflash_flag.exists() {
        if job.is_finished() {
            panic!("debug ended before preflash: {:?}", job.await);
        }
        assert!(
            cancel_started.elapsed() < Duration::from_secs(6),
            "preflash did not start"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(locks.active_leases().len(), 1);
    let _ = stop_tx.send(StopPolicy::Resume);
    let cancel_res = tokio::time::timeout(Duration::from_secs(6), job)
        .await
        .expect("pre-flash cancel must terminate promptly without waiting 90s")
        .unwrap();
    assert!(cancel_res.is_err());
    assert!(cancel_started.elapsed() < Duration::from_secs(6));
    assert!(
        locks.active_leases().is_empty(),
        "device lease must be released"
    );
    let log_cancel = std::fs::read_to_string(&pyocd_log).unwrap();
    assert!(
        !log_cancel.contains("gdbserver"),
        "gdbserver must NEVER start after pre-flash cancellation:\n{log_cancel}"
    );

    // 2. Separate `.bin` launch where GDB readback mismatches -> fails before emitting `Verified`!
    std::fs::write(&pyocd_log, "").unwrap();
    std::fs::write(&gdb_log, "").unwrap();
    std::fs::write(
        &cfg_path,
        format!(
            r#"{{"uids": ["DaP-Dbg-01"], "hang_preflash": false, "readback_hex": "{}"}}"#,
            "ff".repeat(64)
        ),
    )
    .unwrap();
    let (_stop_tx2, stop_rx2) = oneshot::channel();
    let (_cmd_tx2, cmd_rx2) = mpsc::unbounded_channel();
    let (ev_tx2, mut ev_rx2) = mpsc::unbounded_channel();
    let mismatch_res = run_routed_interactive_debug_session(
        RoutedDebugRequest {
            task_id: TaskId(11),
            workspace_id: WorkspaceId(1),
            chip: u5.clone(),
            probe_selector: dap.clone(),
            backend_preference: DeviceBackendPreference::Auto,
            artifact: sep_art.clone(),
            openocd: None,
            openocd_scripts_dir: None,
            pyocd: Some(pyocd_shim.clone()),
            gdb: gdb_shim.clone(),
            mode: DebugMode::Launch {
                stop_at: Some("main".into()),
            },
        },
        &locks,
        &store,
        stop_rx2,
        DebugControls {
            initial: vec![],
            commands: cmd_rx2,
            events: ev_tx2,
        },
    )
    .await;
    assert!(mismatch_res.is_err());
    while let Ok(ev) = ev_rx2.try_recv() {
        assert!(
            !matches!(ev, DebugEvent::State(DebugState::Verified)),
            "must never emit Verified when readback bytes mismatch"
        );
    }

    // 3. `monitor reset halt` failure -> MUST fail debug launch instead of being swallowed!
    std::fs::write(
        &cfg_path,
        format!(
            r#"{{"uids": ["DaP-Dbg-01"], "hang_preflash": false, "readback_hex": "{}", "fail_reset_halt": true}}"#,
            "ab".repeat(64)
        ),
    )
    .unwrap();
    let (_stop_tx3, stop_rx3) = oneshot::channel();
    let (_cmd_tx3, cmd_rx3) = mpsc::unbounded_channel();
    let (ev_tx3, _ev_rx3) = mpsc::unbounded_channel();
    let rst_halt_err = run_routed_interactive_debug_session(
        RoutedDebugRequest {
            task_id: TaskId(12),
            workspace_id: WorkspaceId(1),
            chip: u5.clone(),
            probe_selector: dap.clone(),
            backend_preference: DeviceBackendPreference::Auto,
            artifact: sep_art.clone(),
            openocd: None,
            openocd_scripts_dir: None,
            pyocd: Some(pyocd_shim.clone()),
            gdb: gdb_shim.clone(),
            mode: DebugMode::Launch {
                stop_at: Some("main".into()),
            },
        },
        &locks,
        &store,
        stop_rx3,
        DebugControls {
            initial: vec![],
            commands: cmd_rx3,
            events: ev_tx3,
        },
    )
    .await;
    assert!(
        rst_halt_err.is_err(),
        "reset halt failure must not be swallowed"
    );

    // 4. Disconnect policies (`KeepHalted` vs `Resume`) and non-zero server exit code check:
    for (policy, expected_monitor, server_code, expect_ok) in [
        (StopPolicy::KeepHalted, "monitor halt", 0, true),
        (StopPolicy::Resume, "monitor go", 0, true),
        (StopPolicy::Resume, "monitor go", 2, false),
    ] {
        std::fs::write(&pyocd_log, "").unwrap();
        std::fs::write(&gdb_log, "").unwrap();
        std::fs::write(
            &cfg_path,
            format!(
                r#"{{"uids": ["DaP-Dbg-01"], "hang_preflash": false, "readback_hex": "{}", "server_exit_code": {server_code}}}"#,
                "ab".repeat(64)
            ),
        )
        .unwrap();
        let (stop_p, stop_rx_p) = oneshot::channel();
        let (_cmd_p, cmd_rx_p) = mpsc::unbounded_channel();
        let (ev_p, mut ev_rx_p) = mpsc::unbounded_channel();
        let locks_p = locks.clone();
        let store_p = store.clone();
        let req_p = RoutedDebugRequest {
            task_id: TaskId(20),
            workspace_id: WorkspaceId(1),
            chip: u5.clone(),
            probe_selector: dap.clone(),
            backend_preference: DeviceBackendPreference::Auto,
            artifact: sep_art.clone(),
            openocd: None,
            openocd_scripts_dir: None,
            pyocd: Some(pyocd_shim.clone()),
            gdb: gdb_shim.clone(),
            mode: DebugMode::Launch {
                stop_at: Some("main".into()),
            },
        };
        let sess_fut = tokio::spawn(async move {
            run_routed_interactive_debug_session(
                req_p,
                &locks_p,
                &store_p,
                stop_rx_p,
                DebugControls {
                    initial: vec![],
                    commands: cmd_rx_p,
                    events: ev_p,
                },
            )
            .await
        });
        let mut stop_opt = Some(stop_p);
        while let Some(ev) = tokio::time::timeout(Duration::from_secs(10), ev_rx_p.recv())
            .await
            .expect("debug stop event")
        {
            if matches!(ev, DebugEvent::Stopped { .. })
                && let Some(tx) = stop_opt.take()
            {
                let _ = tx.send(policy);
            }
        }
        let res = sess_fut.await.unwrap();
        assert_eq!(
            res.is_ok(),
            expect_ok,
            "policy={policy:?} code={server_code} -> {res:?}"
        );
        let py_inv = std::fs::read_to_string(&pyocd_log).unwrap();
        assert!(
            py_inv.contains("-O resume_on_disconnect=false") && py_inv.contains("-t stm32u575zitx"),
            "{py_inv}"
        );
        let mi_inv = std::fs::read_to_string(&gdb_log).unwrap();
        assert!(
            mi_inv.contains(expected_monitor),
            "expected `{expected_monitor}` in:\n{mi_inv}"
        );
        assert!(mi_inv.contains("-target-disconnect"), "{mi_inv}");
    }
}

#[tokio::test]
async fn p2_5_c8_cb_rc_capacity_boundaries_tiers_and_flash_debug_admission_parity() {
    let root = unique_temp_dir("p2-5-f103-densities");
    let store = ArtifactStore::new(root.join("artifacts"));
    let locks = DeviceLockRegistry::new();
    let stlink = ProbeSelector::with_serial(ProbeKind::StLink, "37FF0001");

    let c8 = find_target_chip("STM32F103C8Tx").unwrap();
    assert_eq!(c8.flash_size_kib(), Some(64));
    assert_eq!(c8.ram_size_kib(), Some(20));
    assert_eq!(
        c8.support_tier_for(ProbeKind::StLink, DeviceBackendKind::OpenOcd),
        SupportTier::Verified
    );

    let cb = find_target_chip("STM32F103CBTx").unwrap();
    assert_eq!(cb.flash_size_kib(), Some(128));
    assert_eq!(cb.ram_size_kib(), Some(20));
    assert_eq!(
        cb.support_tier_for(ProbeKind::StLink, DeviceBackendKind::OpenOcd),
        SupportTier::Experimental,
        "128 KiB F103CB must not inherit C8's Verified tier"
    );

    let rc = find_target_chip("STM32F103RCTx").unwrap();
    assert_eq!(rc.flash_size_kib(), Some(256));
    assert_eq!(rc.ram_size_kib(), Some(48));
    assert_eq!(
        rc.support_tier_for(ProbeKind::StLink, DeviceBackendKind::OpenOcd),
        SupportTier::Experimental
    );

    let build_sized_artifact = |id: &str, flash_bytes: usize| {
        let bytes = SyntheticArmElfBuilder::new(0x0800_0041)
            .add_pt_load(
                0x0800_0000,
                0x0800_0000,
                vec![0x33; flash_bytes],
                flash_bytes as u32,
                5,
            )
            .add_section(".debug_info", 1, 0, dwarf_cu_bytes(4))
            .add_section(".debug_abbrev", 1, 0, dwarf_abbrev_bytes())
            .add_section(".debug_line", 1, 0, dwarf_line_bytes(4))
            .build();
        let p = root.join(format!("{id}.elf"));
        std::fs::write(&p, bytes).unwrap();
        store
            .capture_sync(ArtifactCaptureInput {
                target_identity: None,
                artifact_id: id.into(),
                workspace_root: root.clone(),
                target_id: Some(id.into()),
                target_name: Some(id.into()),
                build_configuration: None,
                configure_preset: "Debug".into(),
                toolchain_fingerprint: "gcc".into(),
                configuration_digest: "cfg".into(),
                build_directory: root.join("build"),
                original_elf_path: p,
                build_started_at_ms: 1,
                build_finished_at_ms: 2,
                source_state: SourceStateSummary::default(),
                diagnostics: DiagnosticsSummary::default(),
                memory_layout: pinara_core::MemoryLayoutSpec::default(),
                raw_build_output: None,
                flash_image: None,
            })
            .unwrap()
    };

    let art_80k = build_sized_artifact("elf-80k", 80 * 1024);
    let art_160k = build_sized_artifact("elf-160k", 160 * 1024);
    let art_300k = build_sized_artifact("elf-300k", 300 * 1024);

    #[cfg(windows)]
    {
        let scripts = root.join("scripts");
        std::fs::create_dir_all(scripts.join("target")).unwrap();
        let ok_openocd = write_cmd_shim(
            &root,
            "openocd_ok.cmd",
            "echo ** Programming Started **\r\necho ** Programming Finished **\r\necho ** Verify Started **\r\necho ** Verified OK **\r\necho ** Resetting Target **\r\nexit /b 0",
        );

        // Compare standalone OpenOCD flash vs Debug Launch admission on identical ELFs:
        for (chip, art, expect_admitted) in [
            (&c8, &art_80k, false),
            (&cb, &art_80k, true), // 80 KiB must pass BOTH Flash and Debug on 128 KiB F103CB!
            (&cb, &art_160k, false),
            (&rc, &art_160k, true),
            (&rc, &art_300k, false), // 300 KiB exceeds 256 KiB F103RC!
        ] {
            let flash_out = run_routed_flash_pipeline(
                RoutedFlashRequest {
                    task_id: TaskId(50),
                    workspace_id: WorkspaceId(1),
                    workspace_epoch: WorkspaceEpoch(1),
                    workspace_root: root.clone(),
                    artifact: art.clone(),
                    chip: chip.clone(),
                    probe_selector: stlink.clone(),
                    backend_preference: DeviceBackendPreference::OpenOcd,
                    openocd_executable: Some(ok_openocd.clone()),
                    openocd_scripts_dir: Some(scripts.clone()),
                    cube_programmer_executable: None,
                    pyocd_executable: None,
                    extra_search_dirs: vec![],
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
            assert_eq!(
                flash_out.record.is_verified_success(),
                expect_admitted,
                "chip={} bytes={} flash outcome={:?}",
                chip.chip_name,
                art.total_loadable_bytes(),
                flash_out.record
            );

            // Check debug pre-connect admission with pre-cancelled stop token so if admitted it stops
            // cleanly right after capacity validation (`cancelled_before_connect`), whereas overflow
            // fails earlier with segment overflow error!
            let (stop_tx, stop_rx) = oneshot::channel();
            drop(stop_tx);
            let (_cmd_tx, cmd_rx) = mpsc::unbounded_channel();
            let (ev_tx, _ev_rx) = mpsc::unbounded_channel();
            let dbg_err = run_routed_interactive_debug_session(
                RoutedDebugRequest {
                    task_id: TaskId(51),
                    workspace_id: WorkspaceId(1),
                    chip: chip.clone(),
                    probe_selector: stlink.clone(),
                    backend_preference: DeviceBackendPreference::OpenOcd,
                    artifact: art.clone(),
                    openocd: Some(ok_openocd.clone()),
                    openocd_scripts_dir: Some(scripts.clone()),
                    pyocd: None,
                    gdb: PathBuf::from("nonexistent_gdb.exe"),
                    mode: DebugMode::Launch {
                        stop_at: Some("main".into()),
                    },
                },
                &locks,
                &store,
                stop_rx,
                DebugControls {
                    initial: vec![],
                    commands: cmd_rx,
                    events: ev_tx,
                },
            )
            .await
            .unwrap_err();
            let hit_overflow = dbg_err.contains("0x08000000");
            assert_eq!(
                !hit_overflow,
                expect_admitted,
                "chip={} bytes={} debug err={dbg_err}",
                chip.chip_name,
                art.total_loadable_bytes()
            );
        }
    }
}

#[cfg(windows)]
#[tokio::test]
async fn p2_6_openocd_scripts_binding_required_and_consistent_with_spaces_across_three_entrypoints()
{
    let root = unique_temp_dir("p2-6-openocd-scripts");
    let log_path = root.join("openocd_args.log");

    // 1. `ToolchainProbeReport::ready_openocd()` MUST return `None` when `scripts_dir` is `None`.
    let mut report = ToolchainProbeReport::new(1, 1);
    let cand_no_scripts = ToolCandidate {
        kind: ToolKind::OpenOcd,
        path: root.join("isolated/openocd.exe"),
        source: ToolPathSource::ConfiguredManual,
        status: ToolProbeStatus::Available,
        version: Some("0.12.0".into()),
        version_line: Some("Open On-Chip Debugger 0.12.0".into()),
        raw_output_preview: String::new(),
        duration_ms: 10,
        extra_note: None,
        scripts_dir: None,
    };
    report.entries.insert(
        ToolKind::OpenOcd,
        ToolDetectionEntry {
            kind: ToolKind::OpenOcd,
            configured_path: None,
            active: Some(cand_no_scripts),
            candidates: vec![],
            version_drift: None,
        },
    );
    assert!(report.ready_openocd().is_none());
    assert!(report.has_openocd_without_scripts());

    // 2. Setup two distinct scripts roots:
    //    - `install_a/openocd/scripts` sits adjacent to `install_a/bin/openocd.cmd`
    //    - `bound with spaces/openocd/scripts` is explicitly bound on the request!
    let install_a_bin = root.join("install_a/bin");
    let install_a_scripts = root.join("install_a/openocd/scripts");
    let bound_space_scripts = root.join("OpenOCD Bound With Spaces/openocd/scripts");
    let isolated_bin = root.join("isolated_no_scripts/bin");
    std::fs::create_dir_all(&install_a_bin).unwrap();
    std::fs::create_dir_all(install_a_scripts.join("target")).unwrap();
    std::fs::create_dir_all(bound_space_scripts.join("target")).unwrap();
    std::fs::create_dir_all(&isolated_bin).unwrap();

    let py_openocd_body = format!(
        r#"import sys
with open(r"{log}", "a", encoding="utf-8") as lf:
    lf.write("ARGS:" + "|".join(sys.argv[1:]) + "\n")
joined = " ".join(sys.argv[1:])
if "gdb-port" in joined:
    import re
    m = re.search(r"-gdb-port\s+(\d+)", joined)
    p = m.group(1) if m else "3333"
    sys.stderr.write(f"Info : Listening on port {{p}} for gdb connections\n")
    sys.stderr.flush()
    sys.exit(1)
print("Info : SWD DPIDR 0x1ba01477")
print("Info : device id = 0x00006410")
print("** Programming Started **")
print("** Programming Finished **")
print("** Verify Started **")
print("** Verified OK **")
print("** Resetting Target **")
sys.exit(0)
"#,
        log = log_path.display()
    );
    let openocd_a = write_python_shim(&install_a_bin, "openocd", &py_openocd_body);
    let openocd_isolated = write_python_shim(&isolated_bin, "openocd", &py_openocd_body);

    let store = ArtifactStore::new(root.join("artifacts"));
    let locks = DeviceLockRegistry::new();
    let f103 = find_target_chip("stm32f103_md").unwrap();
    let stlink = ProbeSelector::with_serial(ProbeKind::StLink, "37FF0001");
    let elf_bytes = SyntheticArmElfBuilder::new(0x0800_0041)
        .add_pt_load(0x0800_0000, 0x0800_0000, vec![0x11; 64], 64, 5)
        .add_section(".debug_info", 1, 0, dwarf_cu_bytes(4))
        .add_section(".debug_abbrev", 1, 0, dwarf_abbrev_bytes())
        .add_section(".debug_line", 1, 0, dwarf_line_bytes(4))
        .build();
    let elf_p = root.join("app.elf");
    std::fs::write(&elf_p, elf_bytes).unwrap();
    let art = store
        .capture_sync(ArtifactCaptureInput {
            target_identity: None,
            artifact_id: "p2-6-art".into(),
            workspace_root: root.clone(),
            target_id: Some("app".into()),
            target_name: Some("app".into()),
            build_configuration: None,
            configure_preset: "Debug".into(),
            toolchain_fingerprint: "gcc".into(),
            configuration_digest: "cfg".into(),
            build_directory: root.join("build"),
            original_elf_path: elf_p,
            build_started_at_ms: 1,
            build_finished_at_ms: 2,
            source_state: SourceStateSummary::default(),
            diagnostics: DiagnosticsSummary::default(),
            memory_layout: pinara_core::MemoryLayoutSpec::default(),
            raw_build_output: None,
            flash_image: None,
        })
        .unwrap();

    // 3. Missing scripts dir on isolated OpenOCD MUST fail before spawning across all 3 entrypoints!
    let flash_missing = run_routed_flash_pipeline(
        RoutedFlashRequest {
            task_id: TaskId(60),
            workspace_id: WorkspaceId(1),
            workspace_epoch: WorkspaceEpoch(1),
            workspace_root: root.clone(),
            artifact: art.clone(),
            chip: f103.clone(),
            probe_selector: stlink.clone(),
            backend_preference: DeviceBackendPreference::OpenOcd,
            openocd_executable: Some(openocd_isolated.clone()),
            openocd_scripts_dir: None,
            cube_programmer_executable: None,
            pyocd_executable: None,
            extra_search_dirs: vec![],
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
    assert_eq!(flash_missing.record.status, FlashStatus::Failed);
    let check_missing = run_openocd_probe_check_with_scripts(
        ProbeCheckRequest {
            task_id: TaskId(61),
            workspace_id: WorkspaceId(1),
            workspace_epoch: WorkspaceEpoch(1),
            working_dir: root.clone(),
            openocd_executable: openocd_isolated.clone(),
            extra_search_dirs: vec![],
            profile: f103.to_device_profile(ProbeKind::StLink, DeviceBackendKind::OpenOcd),
            probe_selector: stlink.clone(),
            timeout_secs: 10,
        },
        None,
        &locks,
        CancelToken::new(),
    )
    .await;
    assert!(!check_missing.connected);
    let (_st, sr) = oneshot::channel();
    let (_ct, cr) = mpsc::unbounded_channel();
    let (et, _er) = mpsc::unbounded_channel();
    let dbg_missing = run_routed_interactive_debug_session(
        RoutedDebugRequest {
            task_id: TaskId(62),
            workspace_id: WorkspaceId(1),
            chip: f103.clone(),
            probe_selector: stlink.clone(),
            backend_preference: DeviceBackendPreference::OpenOcd,
            artifact: art.clone(),
            openocd: Some(openocd_isolated),
            openocd_scripts_dir: None,
            pyocd: None,
            gdb: PathBuf::from("nonexistent_gdb.exe"),
            mode: DebugMode::AttachAndHalt,
        },
        &locks,
        &store,
        sr,
        DebugControls {
            initial: vec![],
            commands: cr,
            events: et,
        },
    )
    .await;
    assert!(dbg_missing.is_err());
    assert!(
        !log_path.exists(),
        "OpenOCD without scripts_dir must never be spawned on any entrypoint"
    );

    // 4. Two distinct scripts roots (`openocd_a` has adjacent `install_a_scripts`, while request binds
    //    `bound_space_scripts` containing spaces): Flash, ProbeCheck, and Debug MUST all pass
    //    `-s <bound_space_scripts>` first and never prepend `install_a_scripts`!
    let flash_bound = run_routed_flash_pipeline(
        RoutedFlashRequest {
            task_id: TaskId(63),
            workspace_id: WorkspaceId(1),
            workspace_epoch: WorkspaceEpoch(1),
            workspace_root: root.clone(),
            artifact: art.clone(),
            chip: f103.clone(),
            probe_selector: stlink.clone(),
            backend_preference: DeviceBackendPreference::OpenOcd,
            openocd_executable: Some(openocd_a.clone()),
            openocd_scripts_dir: Some(bound_space_scripts.clone()),
            cube_programmer_executable: None,
            pyocd_executable: None,
            extra_search_dirs: vec![],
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
    assert!(flash_bound.record.is_verified_success());

    let check_bound = run_openocd_probe_check_with_scripts(
        ProbeCheckRequest {
            task_id: TaskId(64),
            workspace_id: WorkspaceId(1),
            workspace_epoch: WorkspaceEpoch(1),
            working_dir: root.clone(),
            openocd_executable: openocd_a.clone(),
            extra_search_dirs: vec![],
            profile: f103.to_device_profile(ProbeKind::StLink, DeviceBackendKind::OpenOcd),
            probe_selector: stlink.clone(),
            timeout_secs: 10,
        },
        Some(bound_space_scripts.clone()),
        &locks,
        CancelToken::new(),
    )
    .await;
    assert!(check_bound.connected);

    let (_st2, sr2) = oneshot::channel();
    let (_ct2, cr2) = mpsc::unbounded_channel();
    let (et2, _er2) = mpsc::unbounded_channel();
    let _ = run_routed_interactive_debug_session(
        RoutedDebugRequest {
            task_id: TaskId(65),
            workspace_id: WorkspaceId(1),
            chip: f103,
            probe_selector: stlink,
            backend_preference: DeviceBackendPreference::OpenOcd,
            artifact: art,
            openocd: Some(openocd_a),
            openocd_scripts_dir: Some(bound_space_scripts.clone()),
            pyocd: None,
            gdb: PathBuf::from("nonexistent_gdb.exe"),
            mode: DebugMode::AttachAndHalt,
        },
        &locks,
        &store,
        sr2,
        DebugControls {
            initial: vec![],
            commands: cr2,
            events: et2,
        },
    )
    .await;

    let expected_s = format!(
        "ARGS:-s|{}|",
        pinara_core::normalize_openocd_path(&bound_space_scripts).unwrap()
    );
    let unexpected_a = pinara_core::normalize_openocd_path(&install_a_scripts).unwrap();
    let arg_lines: Vec<String> = std::fs::read_to_string(&log_path)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(arg_lines.len(), 3, "{arg_lines:?}");
    for (idx, line) in arg_lines.iter().enumerate() {
        assert!(
            line.starts_with(&expected_s),
            "entrypoint #{idx} did not put bound scripts_dir with spaces first:\n{line}\nexpected prefix:\n{expected_s}"
        );
        assert!(
            !line.contains(&unexpected_a),
            "entrypoint #{idx} leaked adjacent install_a scripts root:\n{line}"
        );
    }
}

#[cfg(windows)]
#[tokio::test]
async fn p2_7_device_exit_zero_false_success_guards() {
    let root = unique_temp_dir("p2-7-exit-zero");
    let store = ArtifactStore::new(root.join("artifacts"));
    let locks = DeviceLockRegistry::new();
    let f103 = find_target_chip("stm32f103_md").unwrap();
    let stlink = ProbeSelector::with_serial(ProbeKind::StLink, "37FF71064E57343680D91143");

    let elf_bytes = SyntheticArmElfBuilder::new(0x0800_0041)
        .add_pt_load(0x0800_0000, 0x0800_0000, vec![0x77; 128], 128, 5)
        .add_section(".debug_info", 1, 0, dwarf_cu_bytes(4))
        .add_section(".debug_abbrev", 1, 0, dwarf_abbrev_bytes())
        .add_section(".debug_line", 1, 0, dwarf_line_bytes(4))
        .build();
    let elf_p = root.join("app.elf");
    std::fs::write(&elf_p, elf_bytes).unwrap();
    let art = store
        .capture_sync(ArtifactCaptureInput {
            target_identity: None,
            artifact_id: "p2-7-art".into(),
            workspace_root: root.clone(),
            target_id: Some("app".into()),
            target_name: Some("app".into()),
            build_configuration: None,
            configure_preset: "Debug".into(),
            toolchain_fingerprint: "gcc".into(),
            configuration_digest: "cfg".into(),
            build_directory: root.join("build"),
            original_elf_path: elf_p,
            build_started_at_ms: 1,
            build_finished_at_ms: 2,
            source_state: SourceStateSummary::default(),
            diagnostics: DiagnosticsSummary::default(),
            memory_layout: pinara_core::MemoryLayoutSpec::default(),
            raw_build_output: None,
            flash_image: None,
        })
        .unwrap();

    // 1. OpenOCD Debug `verify_image` returning `^done` with empty MI output MUST fail!
    assert!(
        verify_multi_segment_openocd_report(true, None, "", &art.load_segments).is_err(),
        "empty MI verify_image output without verified byte count must fail"
    );
    assert!(
        verify_multi_segment_openocd_report(true, None, "   \n  ", &[]).is_err(),
        "empty MI verify_image output on separate image must also fail"
    );

    // 2. CubeProgrammer `ReadDeviceInfo` printing ONLY `ST-LINK SN` without target `Device ID` MUST fail!
    let cube_sn_only = write_cmd_shim(
        &root,
        "cube_sn_only.cmd",
        "echo ST-LINK SN  : 37FF71064E57343680D91143\r\necho ST-LINK FW  : V2J46S7\r\nexit /b 0",
    );
    let maint_sn_only = run_stlink_maintenance(
        StLinkMaintenanceRequest {
            task_id: TaskId(70),
            workspace_id: WorkspaceId(1),
            workspace_epoch: WorkspaceEpoch(1),
            working_dir: root.clone(),
            cube_programmer_executable: cube_sn_only,
            chip: f103.clone(),
            probe_selector: stlink.clone(),
            action: StLinkMaintenanceAction::ReadDeviceInfo,
            confirmation: None,
            timeout_secs: 10,
        },
        &locks,
        CancelToken::new(),
    )
    .await;
    assert!(
        !maint_sn_only.succeeded,
        "ReadDeviceInfo with only ST-LINK serial and no target Device ID must fail: {maint_sn_only:?}"
    );

    // 3. CubeProgrammer Flash (`reset_and_run: true`) printing download + verify complete WITHOUT
    //    any reset confirmation MUST fail at the reset step!
    let cube_no_reset_evidence = write_cmd_shim(
        &root,
        "cube_no_rst.cmd",
        "echo ST-LINK SN  : 37FF71064E57343680D91143\r\necho Device ID   : 0x410\r\necho File download complete\r\necho Download verified successfully\r\nexit /b 0",
    );
    let cube_flash = run_routed_flash_pipeline(
        RoutedFlashRequest {
            task_id: TaskId(71),
            workspace_id: WorkspaceId(1),
            workspace_epoch: WorkspaceEpoch(1),
            workspace_root: root.clone(),
            artifact: art,
            chip: f103,
            probe_selector: stlink,
            backend_preference: DeviceBackendPreference::CubeProgrammerCli,
            openocd_executable: None,
            openocd_scripts_dir: None,
            cube_programmer_executable: Some(cube_no_reset_evidence),
            pyocd_executable: None,
            extra_search_dirs: vec![],
            options: FlashOptions::default(), // verify=true, reset_and_run=true
        },
        &locks,
        Some(&store),
        None,
        CancelToken::new(),
        None,
        None,
    )
    .await;
    assert_eq!(cube_flash.record.status, FlashStatus::Failed);
    assert_eq!(
        cube_flash.record.failure_kind,
        Some(FlashFailureKind::ResetFailed)
    );
    assert_eq!(
        cube_flash.record.program_outcome,
        FlashStepOutcome::Succeeded
    );
    assert_eq!(
        cube_flash.record.verify_outcome,
        FlashStepOutcome::Succeeded
    );
    assert_eq!(cube_flash.record.reset_outcome, FlashStepOutcome::Failed);
}
