# Pinara 技术与环境基线（P0）

> 记录日期：2026-12-09（桌面烧录实测更新于 2026-12-11）
>
> 状态：P0 编辑器、工作区、进程管理和离线交叉编译已实测。STM32F103 + ST-LINK/V2 已验证桌面烧录、启动调试、附加并暂停、停止策略、源码断点与步进。STM32F103 示例已通过本机 clangd 联调，串口硬件收发仍待验证。见 [L-03 语言服务记录](../validation/l03-verification.md)、[F-02 烧录记录](f02-verification.md)、[D-02 调试会话记录](d02-verification.md) 和 [D-03 断点与步进记录](d03-verification.md)。
> 规则：任何外部工具或核心依赖升级均须独立验证并更新本文件与 `Cargo.lock`，不得隐式追随主干分支。

## 1. 主机与操作系统环境

| 项目 | 实测值 |
| --- | --- |
| 操作系统 | Microsoft Windows 11 专业版（Version `10.0.26200`，Build `26200`，64 位） |
| CPU | Intel(R) Core(TM) i9-14900HX（32 逻辑处理器） |
| 物理内存 | 31.62 GiB |
| GPU 与驱动 | NVIDIA GeForce RTX 4080 Laptop GPU（驱动 `32.0.16.2140`） |
| 显示器与缩放 | `\\.\DISPLAY1`，逻辑分辨率 `2048x1152`（工作区 `2048x1104`），`AppliedDPI = 144`（150% 缩放） |
| Visual Studio / MSVC | Visual Studio 2022 Community（`C:\Program Files\Microsoft Visual Studio\2022\Community`） |

## 2. Rust 工具链与锁定依赖

| 项目 | 固定版本 / 详情 |
| --- | --- |
| Rust 工具链文件 | `rust-toolchain.toml` 锁定 `channel = "1.100.1"`，target `x86_64-pc-windows-msvc` |
| `rustc --version` | `rustc 1.100.1 (20ddd0171 2026-11-25)` |
| `cargo --version` | `cargo 1.100.1 (3acc79c0c 2026-11-05)` |
| 重要发现 | `gpui-kit 0.13.0` 依赖的 `gpui-pre-macros 0.3.16` 使用了 `str::trim_prefix`，在 `rustc 1.95.0` 下报 `E0658` 无法编译；切换并固定 `1.100.1-x86_64-pc-windows-msvc` 后编译与测试全部通过 |
| `Cargo.lock` | 已生成并纳入仓库管理（构建/测试统一使用 `--locked`） |

### 关键 Cargo 依赖（来自 `Cargo.lock`）

| Crate | 锁定版本 | 用途与边界 |
| --- | --- | --- |
| `gpui-kit` | `0.13.0`（官方 tag `v0.13.0`，commit `24bbe05a8345e463355792e6d070f2269aec2e7a`） | `apps/pinara` 与 UI 渲染包 `pinara-markdown` 共用；启用 28 套兼容 `tree-sitter-*` 语言高亮（C/C++/CMake/JSON/Rust/TOML/YAML/Markdown/Python/JS/TS/TSX/Go/Bash/Make/Diff/HTML/CSS/Java/C#/Lua/Zig/Ruby/PHP/Swift/Kotlin/Scala/Proto/GraphQL；排除因 `cc ~1.2.1` 冲突的 `tree-sitter-sql`）；`dev-dependencies` 启用 `test-support` |
| `pulldown-cmark` | `0.13.6` | 供随仓迁入的 `pinara-markdown` 解析 Markdown，渲染仍使用 GPUI Kit |
| `lsp-types` | `0.97.0` | 仅 `apps/pinara` 直接依赖（复用 `gpui-kit 0.13.0` 已在 `Cargo.lock` 锁定的版本，零新增外部 crate），用于对接 `gpui-base 0.13.0` 的 `CompletionProvider` / `HoverProvider` / `DefinitionProvider` / `ShowDocumentHandler` |
| `gpui-component` / `gpui-base` | `0.13.0` | 由 `gpui-kit` 统一引入的组件与编辑器底座 |
| `gpui-pre` / `gpui-pre-platform` | `0.3.16` | `gpui-kit 0.13.0` 锁定的 GPUI 引擎快照 |
| `ropey` | `2.0.0-beta.1` | `EditorState` 内部唯一可变文本 Rope 缓冲 |
| `tree-sitter` / `tree-sitter-c` / `tree-sitter-cpp` / `tree-sitter-cmake` | `0.27.2` / `0.24.2` / `0.23.4` / `0.7.6` | C/C++/CMake 语法高亮与折叠 |
| `tokio` | `1.53.1` | 仅 `pinara-engine` 与 `pinara` 后台运行时使用（UI 线程禁止 `block_on`） |
| `windows-sys` | `0.59.0` | `pinara-engine` 封装 Windows Job Object 进程树回收与 `MoveFileExW` 原子文件替换 |
| `serde` | `1.0.228` | `pinara-core` 元数据序列化（`1.0.229` 已在 crates.io 被 yank，故固定 `1.0.228`） |
| `serde_json` | `1.0.157` | `pinara-core` LSP JSON-RPC 2.0 报文编解码与 `pinara-engine` 崩溃恢复快照/LSP 读写（复用原 `Cargo.lock` 锁定版本，零新增外部依赖） |
| `toml` | `0.8.23` | `pinara-engine` 本机用户工具链配置 `tools.toml` 版本化读写（复用原 `Cargo.lock` 锁定版本，零新增外部依赖） |
| `thiserror` | `2.0.20` | `pinara-core` 结构化领域错误 |
| `sha2` | `0.10.9` | `pinara-core` 磁盘指纹、恢复快照 ID 与后续产物完整性校验 |
| `encoding_rs` | `0.8.44` | `pinara-core` 显式 GBK / GB18030 / UTF-16 无损编解码（复用原 `Cargo.lock` 锁定版本，仅在用户显式选择或 BOM 命中时启用，拒绝静默有损保存） |
| `notify` | `9.0.0` | `pinara-engine` 基于 Windows `ReadDirectoryChangesWatcher` 的外部文件与工作区改动监听（复用原 `Cargo.lock` 锁定版本，含防抖与自身写入指纹去重） |
| `dirs` | `6.0.0` | `pinara-engine` 通过平台 API 解析用户应用状态目录（Windows `%LOCALAPPDATA%\Pinara\state\recovery`）与用户配置目录（Windows `%APPDATA%\Pinara\config\tools.toml`，复用原 `Cargo.lock` 锁定版本） |
| `tracing` / `tracing-subscriber` | `0.1.44` / `0.3.23` | 结构化日志 |

### 三包依赖边界实测（`cargo tree --depth 1`）

- `pinara-core`：仅依赖 `encoding_rs`、`serde`、`serde_json`、`sha2`、`thiserror`（零 GPUI、零进程启动、零文件监听、零 USB/串口依赖）。
- `pinara-engine`：依赖 `dirs`、`notify`、`pinara-core`、`serde`、`serde_json`、`tokio`、`toml`、`tracing`、`windows-sys`（零 GPUI 依赖）。
- `pinara`：依赖 `pinara-core`、`pinara-engine`、`pinara-markdown`、`gpui-kit`、`lsp-types`、`tokio`、`tracing`、`tracing-subscriber`。

## 3. 嵌入式外部工具链现状

| 工具 | 状态 | 本机路径 | 实测版本 |
| --- | --- | --- | --- |
| Git | 已安装 | `C:\Program Files\Git\cmd\git.exe` | 已用于仓库初始化与克隆 `gpui-kit v0.13.0` |
| CMake | 已安装 | `C:\Program Files\CMake\bin\cmake.exe` | `cmake version 4.4.2` |
| Ninja | 已安装 | `C:\Users\Administrator\AppData\Local\Microsoft\WinGet\Links\ninja.exe` | `1.13.2` |
| Arm GNU GCC | 已安装 | `E:\Toolchains\Arm GNU Toolchain arm-none-eabi\bin\arm-none-eabi-gcc.exe` | `15.3.1 20260627`（Arm GNU Toolchain `15.3.Rel1`, Build `arm-15.149`） |
| Arm GNU GDB | 已安装 | `E:\Toolchains\Arm GNU Toolchain arm-none-eabi\bin\arm-none-eabi-gdb.exe` | `GNU gdb 16.3.90.20250906-git`（支持 `--interpreter=mi3`） |
| OpenOCD | 已安装 | `C:\Users\Administrator\AppData\Local\Microsoft\WinGet\Packages\xpack-dev-tools.openocd-xpack_Microsoft.Winget.Source_8wekyb3d8bbwe\xpack-openocd-0.12.0-7\bin\openocd.exe` | `xPack Open On-Chip Debugger 0.12.0+dev-02228-ge5888bda3-dirty (2025-10-04-22:44)` |
| OpenOCD 脚本来源 | 已就位 | 上述 xPack 安装目录下 `openocd\scripts\interface\stlink.cfg` 与 `target\stm32f1x.cfg` / `target\stm32f4x.cfg` 等内置脚本 | 随 xPack OpenOCD 0.12.0-7 分发 |
| STM32CubeProgrammer CLI | 已安装 | `C:\STM32Cube\STM32CubeProgrammer\bin\STM32_Programmer_CLI.exe` | `STM32CubeProgrammer v2.21.0`（用于探针枚举、Option Bytes 与 SWD 辅助核验） |
| clangd | 已安装，当前 PATH 未包含 LLVM | `C:\Program Files\LLVM\bin\clangd.exe` | 23.1.7，Windows x64 |

## 4. 基准工程与基准硬件状态

- **离线交叉编译样本（Cortex-M4）**：`fixtures/projects/stm32_minimal_c/`（UTF-8 + CRLF `main.c`、最小 `CMakeLists.txt`、`arm-none-eabi.cmake`、`stm32f4_min.ld`），已通过 `CMake 4.4.2 + Ninja 1.13.2 + arm-none-eabi-gcc 15.3.1` 离线生成 Cortex-M4 `pinara_minimal.elf`（25,960 字节）与 `compile_commands.json`（655 字节），并经 `arm-none-eabi-gdb --nx --quiet --interpreter=mi3` 验证成功加载 `main`（`0x8000024`）与 `g_led_ticks` 符号。
- **真机烧录与调试基准工程（STM32F103 Cortex-M3）**：`fixtures/projects/stm32f103_minimal_c/`（`startup_stm32f103.c`、`main.c`、`stm32f103_64k.ld`、`CMakeLists.txt`、`CMakePresets.json`、`arm-none-eabi.cmake`），通过 `cmake --preset Debug && cmake --build --preset Debug` 生成 `pinara_f103_minimal.elf`（32,084 字节，`text=316 B, data=4 B, bss=8 B`）与 `compile_commands.json`（1,637 字节），已验证真机烧录、复位运行、`.data`/`.bss` 初始化与源码断点调试。
- **真实 STM32 开发板与探针（2026-12-10 实测）**：
  - **探针**：独立 **ST-LINK/V2**（USB `VID_0483&PID_3748`，序列号 `37FF71064E57343680D91143`，固件 `V2J46S7`，SWD 接口）
  - **MCU**：**STM32F101/F102/F103 Medium-density**（`Cortex-M3 r1p1`，SWD DPIDR `0x1ba01477`，Device ID `0x410` / OpenOCD `0x00006410`，`Rev A`，**64 KiB Flash / 20 KiB SRAM**，6 个硬件断点 / 4 个观察点，目标供电 `3.20V–3.24V`）
  - **保护状态**：Option Bytes 实测 `RDP = Disabled`，`WRP0..WRP31` 全未加写保护
  - **OpenOCD 实测命令基线**：`openocd -f interface/stlink.cfg -c "transport select swd" -f target/stm32f1x.cfg`（OpenOCD 0.12.0-7 实际协商时钟 `950 kHz`，无弃用告警）
  - **串口状态**：**未连接**（独立 ST-LINK/V2 不带虚拟串口，`[System.IO.Ports.SerialPort]::GetPortNames()` 为空，设备管理器无缺失驱动的串口设备）
- **用户基准 STM32 CubeMX/CMake 工程**：**尚未提供**。

## 5. 本轮实测检查汇总

| 检查项 | 状态 | 实测结果摘要 |
| --- | --- | --- |
| GPUI Kit `v0.13.0` 官方 `example-editor` Windows 编译与运行 | **通过** | `cargo +1.100.1 build -p example-editor` 成功；实窗打开 HWND `1247646`，Debug 启动 `2138 ms`，Private Bytes `108.59 MiB`，`WM_CLOSE` 正常退出（`exit_code=0`） |
| Pinara 三包工作区构建与 `pinara.exe` 真实窗口启动 | **通过** | `cargo build --locked -p pinara` 零告警；实窗打开 `fixtures/projects/stm32_minimal_c/main.c`，HWND `854968`，Debug 启动 `1519 ms`，Private Bytes `93.25 MiB`，`WM_CLOSE` 正常退出（`exit_code=0`） |
| 工作区自动化测试（`cargo test --workspace --locked`） | **通过** | 16/16 全部通过：`pinara` 2 项（GPUI 编辑器中文 IME/emoji/CRLF/撤销重做/重复保存/关闭重开 + UI 驱动 `ProcessRunner` 运行与取消）、`pinara-core` 6 项、`pinara-engine` 8 项（含 Windows Job Object 孙进程回收与外部修改冲突检测） |
| 代码格式与静态分析（`fmt` / `clippy -D warnings`） | **通过** | `cargo fmt --all -- --check` 通过；`cargo clippy --workspace --all-targets --locked -- -D warnings` 零错误零告警 |
| 离线 Cortex-M4 CMake + Arm GCC + GDB MI3 符号加载 | **通过** | 生成 25,960 字节 ELF 与 `compile_commands.json`；GDB MI3 成功加载符号（同时验证必须转义 Windows 路径反斜杠） |
| Release 构建（`cargo build --release --locked -p pinara`） | **未运行** | 本轮 P0 仅构建并测量了 Debug 原型，尚未测量 Release 性能预算 |
| 人工交互式微软拼音 / 第三方输入法与多显示器/多缩放（100%/200%）手测 | **未完成（需人工操作）** | 已通过 GPUI `EntityInputHandler::replace_and_mark_text_in_range` 自动化验证 IME 预编辑与提交逻辑，但真实桌面中文输入法候选框跟随与 100%/200% 多屏拖拽需人工真机手测 |
| STM32F103 真机 OpenOCD 烧录校验（2026-12-10） | **通过（CLI 链路）** | `openocd -f interface/stlink.cfg -c "transport select swd" -f target/stm32f1x.cfg -c "program .../pinara_f103_minimal.elf verify reset exit"` 耗时 `655 ms`，`Verified OK`，复位后成功启动运行（Pinara 内置 `flash` 模块尚未实现） |
| STM32F103 真机 Arm GDB MI3 源码断点与变量查看（2026-12-10） | **通过（CLI 链路）** | `arm-none-eabi-gdb 16.3.90 --interpreter=mi3` 联机 OpenOCD GDB Server：`monitor reset halt` 复位至 `0x08000048`（MSP `0x20005000`）；硬件断点精准命中 `main`（`main.c:23`）与 `pinara_accumulate`（`main.c:18`）；实测 `.data` 魔数 `g_boot_magic = 0x50494E41`、`.bss` 清零、2 级调用栈、`next` 单步后局部变量 `next_val = 3` 及二次命中 `g_tick_count = 2, g_last_sum = 3`（Pinara 内置 `debug` 模块尚未实现） |
| D-04 工作台停点查看（2026-12-11） | **通过（STM32F103 + ST-LINK/V2）** | 两级栈帧切换、参数与局部变量、表达式作用域、PC 与栈顶地址比对、运行与断开后清除停点数据。见 [D-04 真板记录](d04-verification.md) |
| D-05 源码变化、重建与断线（2026-12-11） | **真板故障注入通过，USB 物理拔插待验** | 编辑与外部修改触发提示。重建后旧会话仍解析原符号，GDB 异常退出后清除停点数据、释放探针，重新附加使用新符号。见 [D-05 验证记录](../validation/d05-verification.md) |
| 串口收发验证 | **硬件链路未验证** | 当前仅接入无 VCP 的独立 ST-LINK/V2，未连接 USB-UART 串口设备 |
| `clangd` 读取 `compile_commands.json` 跳转/诊断 | **通过（STM32F103 最小示例）** | 通过 Pinara 的 `LspService` 确认 Cortex-M3 宏、未保存编辑的诊断与清除，以及跳转到磁盘上的 `stdint.h`。真实 CubeMX/HAL 工程待验。见 [L-03](../validation/l03-verification.md) |

## 6. 已知问题与工程发现

1. **Rust 最低版本约束**：`gpui-pre-macros 0.3.16` 依赖 `str::trim_prefix`，无法在 `rustc 1.95.0` 上编译，必须固定在 `rustc 1.100.1`（或后续经独立验证的更高版本）。
2. **`serde 1.0.229` 已被 yank**：`Cargo.toml` 锁定 `serde = "=1.0.228"`。
3. **`EditorState` 内部统一使用 `\n`**：`gpui-kit 0.13.0` 的 `EditorState::enter` 仅插入 `\n`；Pinara 已在 `pinara-core` / `pinara-engine` 层实现载入归一化与保存还原 CRLF/LF/BOM，并对混合换行文件拒绝静默改写。
4. **GDB MI3 Windows 路径反斜杠转义**：在 `-ex "file ..."` 中未转义的 `\` 会被 GDB 当作转义符吞掉，未来 `pinara-engine::debug::gdb_mi` 必须统一做 MI 字符串转义或正斜杠规范化。
5. **GDB 编码提示**：Windows 环境下 `arm-none-eabi-gdb` 在执行 `-break-insert -h main` 等命令时会通过 `&"..."` 日志流输出 `warning: could not convert 'main' from the host encoding (CP1252) to UTF-32`，随后仍返回 `^done,bkpt={...}`；后续 `pinara-engine::debug::gdb_mi` 客户端必须将 `&"..."` 控制台日志视为非致命信息，以 `^done`/`^error` 判定命令结果。
6. **OpenOCD 0.12.0-7 传输协议显式声明**：使用 `interface/stlink.cfg` 搭配 `target/stm32f1x.cfg` 时，若省略 `-c "transport select swd"` 会输出 `DEPRECATED: auto-selecting transport "swd (dapdirect)"` 告警；显式传入 `-c "transport select swd"` 可消除告警并稳定连接（ST-LINK/V2 下实测 SWD 时钟协商为 `950 kHz`）。
