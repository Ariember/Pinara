use super::detect;

#[test]
fn identifies_embedded_project_sources_with_canonical_language_ids() {
    let cases = [
        ("#include <stdint.h>\nint main(void) { return 0; }", "c"),
        ("#include \"board.h\"\nstatic uint32_t ticks;", "c"),
        (
            "#include <vector>\nint main() { std::vector<int> pins; }",
            "cpp",
        ),
        ("class Board {\npublic:\n    void start();\n};", "cpp"),
        (
            ".syntax unified\n.thumb\n.global Reset_Handler\nReset_Handler:\n movs r0, #0\n bx lr",
            "asm",
        ),
        (
            " AREA RESET, DATA, READONLY\n EXPORT __Vectors\n__Vectors DCD Reset_Handler",
            "asm",
        ),
        (
            "cmake_minimum_required(VERSION 3.24)\nproject(sensor C)",
            "cmake",
        ),
        ("project(sensor)\nadd_executable(sensor main.c)", "cmake"),
        (
            ".PHONY: all\nall: sensor.elf\n\t$(CC) $(CFLAGS) main.c -o sensor.elf",
            "make",
        ),
        ("all:\n\tgcc main.c -o main", "make"),
        (
            "MEMORY { FLASH (rx) : ORIGIN = 0x08000000, LENGTH = 64K }",
            "ld",
        ),
        ("SECTIONS { .text : { *(.text*) } > FLASH }", "ld"),
        ("fn main() {\n    println!(\"中文😀\");\n}", "rust"),
        (
            "pub async fn sample() -> Result<(), Error> {\n    Ok(())\n}",
            "rust",
        ),
        ("def sample(pin: int) -> int:\n    return pin + 1", "python"),
        ("import os\nprint(os.getcwd())", "python"),
        ("#!/bin/sh\necho ready", "bash"),
        ("if [ -f main.c ]; then\n  echo ready\nfi", "bash"),
        ("for file in *.c; do\n echo \"$file\"\ndone", "bash"),
        (r#"{"board":"中文😀","pin":1,"pin":2}"#, "json"),
        (r#"[{"pin":1}, null]"#, "json"),
    ];
    for (source, expected) in cases {
        assert_eq!(detect(source), Some(expected), "{source}");
        assert_eq!(
            detect(&format!("\u{feff} {}\r\n", source.replace('\n', "\r\n"))),
            Some(expected)
        );
        assert!(
            crate::editor::ALL_LANGUAGES
                .iter()
                .any(|language| language.id == expected)
        );
    }
}

#[test]
fn ambiguous_invalid_and_comment_only_pastes_are_not_guessed() {
    for source in [
        "",
        "   \r\n",
        "中文说明😀",
        "42",
        "true",
        "{}",
        "[]",
        "[1, 2]",
        r#"{"missing":}"#,
        r#"{"x":1} trailing"#,
        "{\"n\":1e400}",
        "echo hello",
        "print(\"hello\")",
        "class Board:",
        "int value;",
        "#include <stdint.h>",
        "project(todo)",
        "def broken(:\n pass",
        "# note: fn main() {}",
        "// fn main() {}",
        "/*\nint main(void) { return 0; }\n*/",
        "/* unfinished comment\nfn main() {}",
        "\"fn main() {}\"",
        "```rust\nfn main() {}\n```",
        "'''\nfn main() {}\n'''",
        "fn main() {}\0",
        "pub fn main() void {}",
        "definitely a normal sentence",
        "function sample() { return 0; }",
    ] {
        assert_eq!(detect(source), None, "{source:?}");
    }
}

#[test]
fn shebangs_match_interpreters_without_matching_arbitrary_program_names() {
    for source in [
        "#!/usr/bin/python3",
        "#!/usr/bin/python3.12 -u",
        "#!/usr/bin/env python3",
        "#!/usr/bin/env -S python3 -u",
    ] {
        assert_eq!(detect(source), Some("python"));
    }
    for source in [
        "#!/bin/bash",
        "#!/usr/bin/env bash",
        "#!/usr/bin/env -S zsh -f",
    ] {
        assert_eq!(detect(source), Some("bash"));
    }
    for source in [
        "#!/usr/bin/notpython",
        "#!/usr/bin/python3evil",
        "#!/usr/bin/python3.",
        "#!/usr/bin/env",
        "#!/usr/bin/env -S",
        "#!/usr/bin/env unknown\nfn main() {}",
    ] {
        assert_eq!(detect(source), None, "{source}");
    }
}

#[test]
fn mixed_language_evidence_is_rejected_and_cpp_overrides_shared_c_syntax() {
    assert_eq!(detect("fn sample() {}\nint main(void) { return 0; }"), None);
    assert_eq!(
        detect("#include <vector>\nint main(void) { return 0; }"),
        Some("cpp")
    );
    assert_eq!(
        detect("/* license */\n#include <stdint.h>\nint main(void) { return 0; }"),
        Some("c")
    );
    assert_eq!(
        detect(r##"{"code":"fn main() {}","more":"#include <vector>"}"##),
        Some("json")
    );
}
