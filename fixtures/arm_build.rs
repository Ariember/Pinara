//! Minimal build inputs for offline tests. Never used for board programming.
use std::{fs, path::Path};

pub fn write_cmake(dir: &Path, target: &str, cpu: &str, presets: bool) {
    fs::write(
        dir.join("main.c"),
        "volatile unsigned g_led_ticks;\nint main(void) {\n    return ++g_led_ticks;\n}\n",
    )
    .unwrap();
    fs::write(
        dir.join("arm-none-eabi.cmake"),
        "set(CMAKE_SYSTEM_NAME Generic)\nset(CMAKE_SYSTEM_PROCESSOR arm)\n\
         set(CMAKE_TRY_COMPILE_TARGET_TYPE STATIC_LIBRARY)\nset(CMAKE_C_COMPILER arm-none-eabi-gcc)\n",
    )
    .unwrap();
    fs::write(
        dir.join("stm32f4_min.ld"),
        "MEMORY {\n FLASH (rx) : ORIGIN = 0x08000000, LENGTH = 512K\n RAM (rwx) : ORIGIN = 0x20000000, LENGTH = 96K\n}\n\
         SECTIONS {\n .text : { *(.text*) *(.rodata*) } > FLASH\n .data : { *(.data*) } > RAM AT > FLASH\n .bss : { *(.bss*) *(COMMON) } > RAM\n}\n",
    )
    .unwrap();
    fs::write(
        dir.join("CMakeLists.txt"),
        format!(
            r#"cmake_minimum_required(VERSION 3.22)
project(build_test C)

set(CMAKE_EXPORT_COMPILE_COMMANDS ON)

add_executable({target} main.c)
target_compile_options({target} PRIVATE -mcpu={cpu} -mthumb -O0 -g3 -Wall -Wextra)
file(RELATIVE_PATH linker_script "${{CMAKE_CURRENT_BINARY_DIR}}" "${{CMAKE_CURRENT_SOURCE_DIR}}/stm32f4_min.ld")
target_link_options({target} PRIVATE -mcpu={cpu} -mthumb -nostdlib -Wl,--entry=main -T${{linker_script}})
"#
        ),
    )
    .unwrap();
    if presets {
        fs::write(
            dir.join("CMakePresets.json"),
            r#"{
  "version": 6,
  "configurePresets": [
    {"name":"base","hidden":true,"generator":"Ninja","toolchainFile":"${sourceDir}/arm-none-eabi.cmake","cacheVariables":{"CMAKE_EXPORT_COMPILE_COMMANDS":"ON"}},
    {"name":"Debug","inherits":"base","binaryDir":"${sourceDir}/build/${presetName}","cacheVariables":{"CMAKE_BUILD_TYPE":"Debug"}},
    {"name":"Release","inherits":"base","binaryDir":"${sourceDir}/build/${presetName}","cacheVariables":{"CMAKE_BUILD_TYPE":"Release"}}
  ],
  "buildPresets": [
    {"name":"Debug","configurePreset":"Debug"},
    {"name":"Release","configurePreset":"Release"}
  ]
}"#,
        )
        .unwrap();
    }
}
