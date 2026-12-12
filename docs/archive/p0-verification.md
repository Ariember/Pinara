# P0 技术验证与最小工作区交付报告

> 任务 ID：P0-01 ~ P0-05 + E-01 / R-01（最小原型底座）  
> 验证日期：2026-12-09  
> 验证平台：Windows 11 专业版 x64（Build 26200，MSVC，`rustc 1.100.1`，150% DPI）

## 1. 目标与实现范围

本轮完成了 Pinara仓库初始化、开发方案入库、锁定版本 `gpui-kit 0.13.0` 官方编辑器示例实测、三包工作区搭建、真实窗口 C 文件编辑器原型以及基于 Windows Job Object 的可取消 `ProcessRunner`。

### 修改与新增范围

- 开发文档与规范：
  - `docs/Pinara_Development_Plan_v0.1.md`（从下载目录迁入项目）
  - `docs/baseline.md`（冻结环境、工具链、依赖与验证状态）
  - `docs/validation/p0-verification.md`（本验证报告）
  - `AGENTS.md`、`README.md`、`.gitignore`、`rust-toolchain.toml`、`Cargo.toml`、`Cargo.lock`
- 三包工作区：
  - `crates/pinara-core`：`document.rs`（UTF-8/BOM/CRLF/LF/Mixed 编解码、防乱序保存版本与脏状态）、`task.rs`（`ProcessRequest`、`ProcessResult`、`OutputLimits`、`TimeoutPolicy`）、`error.rs`（`PinaraError`）
  - `crates/pinara-engine`：`document_io.rs`（非阻塞异步读写、`MoveFileExW` 同目录临时文件原子替换、外部修改冲突检测）、`platform/windows/mod.rs`（`WindowsJobGroup` + `CREATE_SUSPENDED` 防孙进程逃逸 + `ResumeThread`）、`process/mod.rs`（直连 argv、并发消费 stdout/stderr、容量上限截断、超时与进程树取消）、`tools.rs`（本机工具探测）
  - `apps/pinara`：`editor/mod.rs`（`EditorAdapter` 隔离 `gpui-kit 0.13.0` 的 `EditorState` API 与行装饰槽钩子）、`app.rs`（`PinaraWorkbench` 主窗口、打开/保存/关闭重开、行尾切换、后台进程流式输出与取消）、`main.rs`（异步 `gpui_kit::open_window` 入口）
- 测试样本：
  - `fixtures/projects/stm32_minimal_c/`（真实 CRLF UTF-8 中文注释 `main.c` 及最小 Cortex-M4 CMake 交叉编译工程）

## 2. 精确运行命令

```powershell
# 1) 全量自动化测试（pinara-core + pinara-engine + pinara GPUI 集成测试）
cargo test --workspace --locked

# 2) 格式与 Clippy 严格检查
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings

# 3) 构建并运行 Pinara 原生桌面窗口（默认打开 UTF-8 CRLF C 样本）
cargo build --locked -p pinara
cargo run --locked -p pinara -- fixtures/projects/stm32_minimal_c/main.c

# 4) 核查三包依赖边界
cargo tree -p pinara-core --depth 1
cargo tree -p pinara-engine --depth 1
```

## 3. 已执行验证与实际结果

### 3.1 官方 GPUI Kit 0.13.0 编辑器示例（P0-01）

- 克隆 `https://github.com/longbridge/gpui-kit` 标签 `v0.13.0`（commit `24bbe05a`）至临时 scratch 目录。
- 在默认 `rustc 1.95.0` 下发现 `gpui-pre-macros 0.3.16` 使用 `str::trim_prefix` 触发 `E0658`；切换本机 `rustc 1.100.1` 后编译 `example-editor` 成功（耗时 5m 17s）。
- 实际启动 `example-editor.exe`：窗口句柄 `1247646`，Debug 启动 `2138 ms`，Private Bytes `108.59 MiB`，`WM_CLOSE` 正常退出（`exit_code=0`）。

### 3.2 自动化验证（16/16 通过）

- `pinara-core`（6/6 通过）：
  - `crlf_utf8_chinese_roundtrip_is_lossless`
  - `utf8_bom_and_lf_preserved`
  - `mixed_line_endings_refuse_silent_rewrite`
  - `invalid_utf8_rejected`
  - `late_save_completion_never_clears_newer_edits`
  - `exit_code_nonzero_is_never_success_even_if_stdout_says_success`
- `pinara-engine`（8/8 通过）：
  - `crlf_chinese_repeated_save_and_reopen_preserves_exact_bytes`（含中文与空格目录）
  - `external_modification_blocks_silent_overwrite`
  - `collects_stdout_and_stderr_from_real_windows_process`
  - `nonzero_exit_is_failure_and_preserves_output`
  - `handles_chinese_and_space_working_directory`
  - `enforces_output_limits_without_deadlocking_pipe`
  - `timeout_kills_long_running_process`
  - `cancel_terminates_parent_and_grandchild_via_job_object`（实测拉起父 PowerShell 与睡眠孙 PowerShell，取消后验证父进程与孙进程均在 3 秒内彻底终止）
- `pinara`（2/2 通过，真实 GPUI `#[gpui_kit::test]` 窗口测试）：
  - `open_chinese_ime_crlf_undo_repeated_save_and_reopen`（覆盖打开 UTF-8 CRLF C 文件、IME 预编辑标记与中文/emoji 提交、Enter 换行、行装饰槽挂载、Undo/Redo、连续两次原子保存、验证磁盘纯 CRLF 字节、关闭文档与从磁盘重新打开）
  - `workbench_runs_and_cancels_process_without_blocking_ui`（覆盖 UI 驱动 `ProcessRunner` 收集 stdout/stderr 以及运行中取消）

### 3.3 真实桌面窗口验证

- 启动 `E:\code\Pinara\target\debug\pinara.exe fixtures\projects\stm32_minimal_c\main.c`：
  - 实测 `opened=True`，HWND `854968`
  - Debug 启动耗时 `1519 ms`，Private Bytes `93.25 MiB`
  - `WM_CLOSE` 正常退出（`closed_clean=True`，`exit_code=0`）

### 3.4 嵌入式工具链离线验证

- 使用本机 `CMake 4.4.2`、`Ninja 1.13.2`、`arm-none-eabi-gcc 15.3.1` 交叉编译 `fixtures/projects/stm32_minimal_c`，成功生成 Cortex-M4 `pinara_minimal.elf`（25,960 字节）与 `compile_commands.json`（655 字节）。
- 使用 `arm-none-eabi-gdb 16.3.90 --nx --quiet --interpreter=mi3` 成功加载 ELF 并解析 `main`（`0x8000024`）及 `g_led_ticks` 符号。

## 4. 未验证项与已知限制（如实标注）

1. **硬件链路未验证**：本机当前未连接任何 STM32 开发板、ST-LINK / J-Link / CMSIS-DAP 探针或测试串口，因此 **OpenOCD 烧录、Flash 校验、真机复位、真机 GDB 断点暂停/单步** 均未执行。
2. **`clangd` 语言服务未验证**：本机未检测到 `clangd`，P0-04 尚未执行。
3. **人工桌面输入法与多屏缩放手测待补**：已做 GPUI `EntityInputHandler` IME API 自动化验证，但真实微软拼音 / 第三方输入法候选框定位、取消输入、100%/200% 缩放切换及 1 MiB / 5 MiB 大文件性能手测需开发者在真实桌面操作确认。
4. **Release 构建与性能基准待测**：本轮未运行 `cargo build --release --locked -p pinara` 及冷启动/内存 P95 多次采样。

## 5. 下一阶段推荐任务

1. **补齐 P0 外部条件（如需闭环）**：
   - 安装 `clangd`（如 LLVM 官方发行版），基于 `fixtures/projects/stm32_minimal_c` 或真实 STM32 工程完成 **P0-04** 验证。
   - 接入一块真实 STM32 开发板与探针并提供基准 CMake 工程，补填开发方案第 20 节六项硬件信息，完成 **P0-03**（命令行构建、OpenOCD 烧录+`verify_image`、GDB MI3 真机断点）并更新 `docs/baseline.md`。
   - 在真实桌面窗口中手测微软拼音/第三方输入法、100%/150%/200% 缩放与大文件（完成 **P0-02** 人工确认）。
2. **进入 M1（编辑与运行底座）**：
   - **E-02**：左侧文件树（按需加载）与多标签编辑管理。
   - **E-04**：外部文件变更监听（`notify` 去重与自身保存过滤）与崩溃恢复快照。
   - **R-02**：本机工具链检测与配置界面（已具备 `pinara_engine::tools::probe_local_toolchains` 后端入口）。
