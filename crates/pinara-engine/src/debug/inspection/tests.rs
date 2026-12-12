use super::*;
use crate::debug::gdb_mi::{MiRecord, parse_record};

fn reply(bytes: &[u8]) -> MiResult {
    let MiRecord::Result { result, .. } = parse_record(bytes).unwrap() else {
        panic!("expected result")
    };
    result
}

#[test]
fn d04_preserves_absent_values_and_backend_errors() {
    let vars = locals(reply(br#"^done,variables=[{name="items",type="int [64]"},{name="gone",value="<optimized out>"}]"#)).unwrap();
    assert_eq!(vars[0].value, None);
    assert_eq!(vars[1].value.as_deref(), Some("<optimized out>"));
    assert!(locals(reply(br#"^done,variables=[]"#)).unwrap().is_empty());
    assert_eq!(
        locals(reply(br#"^error,msg="unknown frame""#)).unwrap_err(),
        "unknown frame"
    );
}

#[test]
fn d04_maps_registers_by_number_across_holes_and_missing_values() {
    let names = core_registers(reply(br#"^done,register-names=["r0","","pc","sp","s0"]"#)).unwrap();
    let values = register_values(
        reply(br#"^done,register-values=[{number="2",value="0x8040"},{number="0",value="0x0"}]"#),
        &names,
    )
    .unwrap();
    assert_eq!(
        values,
        [
            ("r0".into(), "0x0".into()),
            ("pc".into(), "0x8040".into()),
            ("sp".into(), "不可用".into())
        ]
    );
}

#[test]
fn readonly_expression_validator_allows_pointers_casts_and_comparisons_but_blocks_mutations() {
    for valid in [
        "g_tick_count",
        "base + step",
        "&rx_buf[0]",
        "ptr->header.flags & 0x0F",
        "*(uint32_t *)0x20000000",
        "a == b",
        "x != 0 && y <= 16 && z >= 1",
        "$sp",
    ] {
        assert!(
            validate_readonly_expression(valid).is_ok(),
            "expected valid expression: {valid}"
        );
    }
    for forbidden in [
        "",
        "g_tick_count++",
        "--step",
        "g_tick_count = 0",
        "flags |= 1",
        "mask <<= 2",
        "call; drop",
    ] {
        assert!(
            validate_readonly_expression(forbidden).is_err(),
            "expected forbidden expression: {forbidden}"
        );
    }
}

#[test]
fn memory_page_preserves_unreadable_gaps_and_formats_hex_word_and_ascii_views() {
    let page = parse_memory_page_reply(
        0x2000_0000,
        0x2000_0000,
        32,
        reply(
            br#"^done,memory=[{begin="0x20000000",offset="0x00000000",end="0x20000008",contents="414e495003000000"},{begin="0x20000010",offset="0x00000010",end="0x20000014",contents="78563412"}]"#,
        ),
    )
    .unwrap();
    assert_eq!(
        page.unreadable_ranges,
        [(0x2000_0008, 0x2000_0010), (0x2000_0014, 0x2000_0020)]
    );
    assert_eq!(page.word32_le_at(0), Some(0x5049_4E41));
    assert_eq!(page.word32_le_at(8), None);
    assert_eq!(page.word32_le_at(16), Some(0x1234_5678));

    let hex_rows = page.format_rows(MemoryViewMode::Hex16);
    assert_eq!(hex_rows.len(), 2);
    assert!(
        hex_rows[0]
            .data_column
            .starts_with("41 4E 49 50 03 00 00 00  ?? ??")
    );
    assert!(hex_rows[0].ascii_column.starts_with("ANIP....????????"));
    assert!(hex_rows[0].has_unreadable);

    let word_rows = page.format_rows(MemoryViewMode::Word32);
    assert_eq!(
        word_rows[0].data_column,
        "50494E41 00000003 ???????? ????????"
    );
    assert_eq!(
        word_rows[1].data_column,
        "12345678 ???????? ???????? ????????"
    );

    let ascii_rows = page.format_rows(MemoryViewMode::Ascii);
    assert_eq!(ascii_rows.len(), 1);
    assert_eq!(ascii_rows[0].ascii_column, "12/32B");
}

#[test]
fn parses_disassemble_mixed_source_and_instruction_for_fault_pc() {
    let loc = parse_disassemble_location(
        0x0800_0184,
        reply(
            br#"^done,asm_insns=[src_and_asm_line={line="42",file="main.c",fullname="E:\\proj\\Core\\Src\\main.c",line_asm_insn=[{address="0x08000184",func-name="trigger_fault",offset="8",inst="udiv\tr0, r1, r2"}]}]"#,
        ),
    )
    .expect("resolve fault PC");
    assert_eq!(loc.address, 0x0800_0184);
    assert_eq!(loc.function.as_deref(), Some("trigger_fault"));
    assert_eq!(loc.instruction.as_deref(), Some("udiv\tr0, r1, r2"));
    let src = loc.source.unwrap();
    assert_eq!(src.line, 42);
    assert!(src.path.ends_with("main.c"));
}

#[test]
fn parses_widened_multiline_disassembly_for_mid_statement_pc_and_32bit_thumb_bl_lr() {
    let raw = br#"^done,asm_insns=[src_and_asm_line={line="208",file="diag.c",fullname="E:\\proj\\diag.c",line_asm_insn=[]},src_and_asm_line={line="209",file="diag.c",fullname="E:\\proj\\diag.c",line_asm_insn=[{address="0x080005a8",func-name="pinara_fault_trigger_div_zero",offset="0",inst="push\t{r7}"}]},src_and_asm_line={line="210",file="diag.c",fullname="E:\\proj\\diag.c",line_asm_insn=[{address="0x080005b2",func-name="pinara_fault_trigger_div_zero",offset="10",inst="ldr\tr2, [r7, #4]"},{address="0x080005b6",func-name="pinara_fault_trigger_div_zero",offset="14",inst="udiv\tr3, r2, r3"}]},src_and_asm_line={line="298",file="diag.c",fullname="E:\\proj\\diag.c",line_asm_insn=[{address="0x080006e2",func-name="pinara_diag_on_tick",offset="110",inst="bl\t0x80005a8 <pinara_fault_trigger_div_zero>"}]},src_and_asm_line={line="305",file="diag.c",fullname="E:\\proj\\diag.c",line_asm_insn=[{address="0x080006e6",func-name="pinara_diag_on_tick",offset="114",inst="nop"}]}]"#;

    let pc_loc = parse_disassemble_location(0x0800_05b6, reply(raw)).expect("mid-line udiv PC");
    assert_eq!(pc_loc.address, 0x0800_05b6);
    assert_eq!(pc_loc.instruction.as_deref(), Some("udiv\tr3, r2, r3"));
    assert_eq!(pc_loc.source.unwrap().line, 210);

    // 32-bit Thumb-2 `bl` at 0x080006e2..0x080006e6 yields LR=0x080006e7 -> lr_call_site_addr()=0x080006e4
    let lr_loc = parse_disassemble_location(0x0800_06e4, reply(raw)).expect("32-bit Thumb-2 BL LR");
    assert_eq!(lr_loc.address, 0x0800_06e2);
    assert!(lr_loc.instruction.unwrap().starts_with("bl\t"));
    assert_eq!(lr_loc.source.unwrap().line, 298);
}

#[test]
fn resolves_cp936_mi_fullname_bytes_that_collide_with_valid_utf8_by_file_existence() {
    use crate::debug::control::resolve_mi_raw_source_pair_sync;
    use std::collections::HashMap;

    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("pinara-mi-cp936-{}-{nanos}", std::process::id()));
    let cn_dir = root.join("目录");
    std::fs::create_dir_all(&cn_dir).unwrap();
    let real_main = cn_dir.join("main.c");
    std::fs::write(&real_main, "int main(void) { return 0; }\n").unwrap();

    // In CP936/GBK, `目录` is `0xC4 0xBF 0xC2 0xBC`, which is ALSO valid 2-byte UTF-8 (`Ŀ¼`)!
    let root_slash = root.to_string_lossy().replace('\\', "/");
    let mut raw_mi_fullname = root_slash.into_bytes();
    raw_mi_fullname.extend_from_slice(b"/\xc4\xbf\xc2\xbc/main.c");
    assert!(
        std::str::from_utf8(&raw_mi_fullname)
            .unwrap()
            .ends_with("/Ŀ¼/main.c"),
        "sanity check: CP936 `目录` bytes collide with valid UTF-8 `Ŀ¼`"
    );

    // Feed through real `parse_record` (octal escapes as emitted by GDB MI) to verify raw byte preservation end-to-end.
    let escaped: String = raw_mi_fullname
        .iter()
        .map(|&b| {
            if b.is_ascii_graphic() && b != b'"' && b != b'\\' {
                (b as char).to_string()
            } else {
                format!("\\{b:03o}")
            }
        })
        .collect();
    let mi_line = format!("^done,bkpt={{number=\"1\",fullname=\"{escaped}\",line=\"23\"}}");
    let parsed = reply(mi_line.as_bytes());
    let bkpt = crate::debug::control::tuple(&parsed.fields, "bkpt").unwrap();
    let (fullname, file, line) = crate::debug::control::extract_raw_mi_source_fields(bkpt).unwrap();
    assert_eq!(fullname.as_deref(), Some(raw_mi_fullname.as_slice()));

    let mut cache = HashMap::new();
    let resolved = resolve_mi_raw_source_pair_sync(
        fullname.as_deref(),
        file.as_deref(),
        line,
        Some(&root),
        None,
        &mut cache,
    )
    .expect("resolve CP936 MI fullname");
    assert_eq!(
        pinara_core::FilePathKey::from_path(&resolved.path),
        pinara_core::FilePathKey::from_path(&real_main)
    );
    assert_eq!(resolved.line, 23);

    let _ = std::fs::remove_dir_all(&root);
}
