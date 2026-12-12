# M2 / B-04 验证与交付报告：编译诊断导航

> 任务 ID：B-04（依赖：B-02）  
> 验证日期：2026-12-09  
> 验证平台：Windows 11 专业版 x64（MSVC，`rustc 1.100.1`，`gpui-kit 0.13.0`，`CMake 4.4.2`，`Ninja 1.13.2`，`arm-none-eabi-gcc 15.3.1`）

## 1. 实现了什么

- `crates/pinara-core/src/diagnostics.rs`（新增，纯函数，零 I/O、零 GPUI 依赖）：
  - 结构化诊断模型：`DiagnosticSource`（区分 `CMake` / `GCC` / `LD` / `Ninja` 与预留给 L-03 的 `clangd`）、`DiagnosticPhase`（区分 `配置` / `编译` / `链接`）、`DiagnosticSeverity`、`ColumnUnit`（`Display` / `Byte` / `Char`）、`MemoryOverflowDetail`、`RelatedDiagnosticLocation`、`BuildDiagnostic`、`DiagnosticCollection`。
  - 有限、可测试的诊断解析器 `parse_build_diagnostics`：
    - CMake 配置错误/警告多行解析与 `Call Stack (most recent call first):` 调用栈提取；
    - GCC/G++/Clang 编译诊断解析，正确识别 Windows 盘符路径（不按 `:` 误切）、中文与空格路径、相对路径、warning/error flag（`[-W...]`）、`In file included from` 包含栈、`In function` 上下文、`note:` 关联位置以及 `12 | ...` / `^~~~` 源码片段行；
    - GNU `ld` / `collect2` 链接器诊断解析：未定义符号（含 `(.text.main+0x6):` 节偏移格式）、重复定义（含 `first defined here` 关联位置）、链接脚本语法错误、缺库错误，以及 **RAM/Flash 溢出合并解析**（保留原始段名、区域名、溢出字节数与原样链接器输出，不编造具体原因）；
    - 构建失败但无结构化错误匹配（或仅出现泛化的 `ld returned 1 exit status`）时置位 `has_unrecognized_failure_output`，避免隐藏未知错误。
  - 纯路径解析与词法规范化 `resolve_diagnostic_path` / `normalize_lexical_path`（编译/链接相对路径优先基于 `build_dir`，配置相对路径优先基于 `source_dir`，再做跨目录回退并剥离 Windows `\\?\` 前缀）。
  - 列号换算 `diagnostic_column_to_char_index`：经 `arm-none-eabi-gcc 15.3.1` 实测确认 GCC 默认输出 1-based 显示列宽（中文/emoji 占 2 列、Tab 按 8 列对齐），准确换算为 `gpui-base 0.13.0` `Position.character` 使用的 0-based Unicode `char` 索引。
- `crates/pinara-engine`（后台解析与 Windows 混合编码修复）：
  - `platform/windows/mod.rs` + `platform/mod.rs`：新增 `decode_ansi_acp`（使用既有锁定 `windows-sys = "=0.59.0"` 新增 `Win32_Globalization` feature，**零新增外部依赖，`Cargo.lock` 无变更**）、`decode_process_output_mixed` 与 `decode_process_output_ansi_lines`。解决了实测发现的 Windows 关键问题——MinGW 版 `arm-none-eabi-gcc`/`ld` 在中文 Windows 上用 ANSI（CP936/GBK）输出文件路径，同时在同一 stderr 流中以 UTF-8 回显源码行。
  - `process/mod.rs`：流式输出 `text_lossy` 改用 `decode_process_output_mixed`，消除中文路径乱码。
  - `cmake/build.rs` 与 `cmake/mod.rs`：`extract_and_resolve_diagnostics` 在 `tokio::task::spawn_blocking` 中解析诊断并执行 `Path::is_file` 校验（含对偶发“GBK 字节恰好合法 UTF-8”如 `目录` 的 ANSI 二次存在性回退），零 UI 线程阻塞 I/O；覆盖全部构建退出路径及独立 CMake 配置路径。
- `apps/pinara`（编辑器定位、波浪线标注与底部「诊断」面板）：
  - `editor/mod.rs`：基于锁定版 `gpui-base 0.13.0` 的 `EditorState::set_cursor_position` 与 `diagnostics_mut()` 实现 `jump_to_line_column` 与 `set_diagnostics`（按来源打标 `CMake`/`GCC`/`LD`/`Ninja`）。
  - `panels/diagnostics.rs`（新增）+ `panels/build_output.rs`：底部面板新增「诊断」标签页（与「构建输出」「后台进程」并列），支持按阶段（全部/配置/编译/链接）和级别筛选、点击跳转主位置与关联 `note:`/调用栈/包含栈位置、RAM/Flash 原始溢出信息卡片、未识别失败输出直达完整日志横幅，所有渲染子函数均采用 `#[inline(never)] -> AnyElement` 拆分以规避 Windows Debug 1 MiB 栈上限。
  - `app.rs`：接入状态栏诊断计数入口、构建失败横幅直达按钮、快捷键 `F8`（下一条诊断）/ `Shift+F8`（上一条诊断）/ `Ctrl+Shift+D`（打开诊断面板）；支持点击未打开文件的诊断后异步后台加载并自动定位到目标行列；切换工程（`open_folder`）时彻底清空旧工程诊断与编辑器波浪线，不残留过期状态。

## 2. 精确运行命令

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
git diff --stat Cargo.lock
```

## 3. 已执行检查与结果

- `cargo fmt --all -- --check`：通过
- `cargo clippy --workspace --all-targets --locked -- -D warnings`：通过（零错误、零告警）
- `cargo test --workspace --locked`：**85/85 通过**（`pinara` 13、`pinara-core` 36、`pinara-engine` 36）。新增测试：
  - `pinara-core::diagnostics::tests`（6 项）：
    - `parses_gcc_windows_drive_chinese_space_multiline_and_include_stack`
    - `parses_cmake_configure_multiline_error_and_call_stack`
    - `parses_linker_undefined_ref_multiple_def_and_ram_flash_overflow`
    - `flags_unrecognized_failure_output_instead_of_hiding_errors`
    - `converts_gcc_display_columns_across_cjk_emoji_and_tabs`
    - `parses_linker_script_syntax_error_and_matches_windows_paths_case_insensitively`
  - `pinara-engine::cmake::build::tests::b04_real_toolchain_extracts_configure_compile_undefined_ref_and_ram_overflow_diagnostics`：
    - 在真实 Windows 盘符 + 中文 + 空格路径（`B04 诊断 导航`）下运行真实 `CMake 4.4.2 + Ninja 1.13.2 + arm-none-eabi-gcc 15.3.1 + arm-none-eabi-ld`：
      1. 制造真实 `CMakeLists.txt` 配置错误，验证解析到 `Configure` 阶段并定位 `CMakeLists.txt`；
      2. 在子目录 `sub dir/sensor.h` 含中文与 emoji 注释行制造编译错误与 `-Wunused-variable` 警告，验证路径存在且显示列号准确落到 `b04_undeclared` 首字符；
      3. 制造真实未定义符号链接错误，验证解析到 `Link` 阶段并定位 `main.c` 第 3 行；
      4. 制造超过 96 KiB RAM 限制的真实链接器溢出，验证保留原始段名、区域名 `RAM`、溢出字节数与原始链接器行。
  - `pinara::app::tests::b04_real_compile_diagnostic_navigation_chinese_space_path_and_workspace_switch`：
    - GPUI 窗口端到端测试：在 `b04 诊断 空格\sub dir\helper.h` 制造中文 + emoji 注释后的编译错误，仅打开 `main.c` 时触发真实构建，绘制「诊断」面板（验证渲染无栈溢出），执行 `navigate_next_diagnostic`（`F8`）异步打开未打开的 `helper.h`、验证编辑器获得内联诊断波浪线且光标精准落到 `b04_undef_symbol` 首字符；随后切换工程，验证旧诊断与内联波浪线全部清空。
- `cargo build --locked -p pinara`：**因目标文件占用未完成覆盖**（本机已有运行中的 `target\debug\pinara.exe` 返回 `os error 5`，未强杀用户进程；`pinara` 二进制目标的编译与 GUI 渲染已由 `cargo clippy --all-targets` 与 `cargo test -p pinara` 的 `window.draw` 完整覆盖）
- `git diff --stat Cargo.lock`：无改动

## 4. 未验证项与已知限制

1. **硬件链路未验证**：本任务属于离线构建诊断导航，不涉及真实 STM32 探针烧录与真机调试。
2. **clangd 来源诊断（L-03）尚未接入**：已预留 `DiagnosticSource::Clangd` 标识以区分编译器/链接器来源，但本机未安装 `clangd`，LSP 实时诊断留待 L-01 ~ L-03 实现。
3. **MinGW GCC `#include` 非 ASCII 相对路径限制**：实测确认 Windows 上 MinGW 版 `arm-none-eabi-gcc` 的 `#include "..."` 直接把源码 UTF-8 字节交给 ANSI `open()`，当头文件相对路径本身含中文时会报 `No such file or directory`（此为 MinGW GCC 自身行为，Pinara 仍会如实解析并定位到 `#include` 所在行）；而工程根目录含盘符、中文与空格（配合正常头文件相对路径）可完整编译并精确定位。
4. **未在真实桌面窗口人工交互手测**：本轮 `target\debug\pinara.exe` 被正在运行的 Pinara 实例占用未能覆盖启动，已通过 GPUI 集成测试的 `window.draw` 与真实状态流转完成验证，尚未在物理桌面窗口中手工逐项点击验证视觉细节。

## 5. 下一步

- 继续 M2 语言服务链路：**L-01 LSP 进程与协议 framing**（或如进入烧录链路，可并行推进 **F-01 板卡 profile 与设备互斥**）。
