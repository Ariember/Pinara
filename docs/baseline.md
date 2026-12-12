# Pinara 技术与环境基线

截至 2026-12-12，开发和验收平台为 Windows x64 MSVC。外部工具或核心依赖升级时须独立验证并更新基线，Rust 依赖版本同步更新 `Cargo.lock`。逐项环境路径、驱动版本、早期测试命令与观测值见 [P0 环境记录](archive/baseline-p0.md)。

## 开发与构建环境

| 项目 | 已记录的配置 |
| --- | --- |
| 主机 | Windows 11 专业版 build 26200，Visual Studio 2022 Community，i9-14900HX，31.62 GiB，RTX 4080 Laptop |
| Rust | 1.100.1，`x86_64-pc-windows-msvc`。工具链选择见 [rust-toolchain.toml](../rust-toolchain.toml) |
| 编辑器与界面 | GPUI Kit 0.13.0，gpui-pre 0.3.16，gpui-base 0.13.0。工作区包含 pinara、pinara-core、pinara-engine 和 pinara-markdown。[工作区清单](../Cargo.toml) · [锁定依赖](../Cargo.lock) |
| 固件构建与语言服务 | CMake 4.4.2、Ninja 1.13.2、Arm GNU GCC 15.3.1、clangd 23.1.7。实测时 clangd 路径为 `C:\Program Files\LLVM\bin\clangd.exe` |
| 烧录与调试 | xPack OpenOCD 0.12.0-7、Arm GDB 16.3.90.20250906-git（MI3）。辅助探测使用 STM32CubeProgrammer CLI 2.21.0 |

## 工程与设备支持范围

下表记录已完成的验证。示例工程仅保存在本机，Git 忽略仓库根目录下的 `fixtures/projects/`。需要完整工程的联调和真板测试须先在该目录准备对应工程，再用 `--ignored` 运行指定用例。

| 组合 | 已验证范围 |
| --- | --- |
| Cortex-M4 最小 C 工程 | 离线交叉编译、生成 ELF 与编译数据库、GDB 加载符号 |
| STM32F103 最小 C 工程 | 中容量 MCU，Device ID `0x410`，64 KiB Flash、20 KiB SRAM。ST-LINK/V2 固件 V2J46S7，SWD 实际协商为 950 kHz。已验证 OpenOCD 桌面烧录、校验和复位，以及 GDB 启动、附加、断点、步进、停点查看和两种断开策略。[烧录](archive/f02-verification.md) · [调试会话](archive/d02-verification.md) · [步进](archive/d03-verification.md) · [停点查看](archive/d04-verification.md) |
| F103 混合工具链 | CubeMX 风格 Makefile、Keil UV4 的 AC5、AC6 和自定义分散加载目标。逐项结果和命令见[联调记录](archive/v02-system.md)。 |
| F103 工程与 clangd | 基于真实编译数据库验证 Cortex-M3 宏、未保存编辑的诊断与清除、头文件跳转。[L-03](archive/l03-verification.md) |
| Windows 串口 | 已接入工作台收发、记录与重连。独立 ST-LINK/V2 无虚拟串口，本机记录中未枚举到 COM 口。硬件链路未验证。[S-01](archive/s01-verification.md) · [S-02](archive/s02-serial-log.md) |
| Windows x64 便携包 | 提交 `df0a816f7ce3` 的 Release ZIP 已在开发机校验、解压运行。空工作台 20 次正常启停，启动 P95 为 590.11 ms，1 次空闲采样的主进程 Private Bytes 为 86.08 MiB。[打包记录](archive/v1-01-verification.md) · [采样条件](archive/v2-01-verification.md) |

### STM32 探针选择与调试验收

在受信任的工程中打开「烧录」或「调试」页，Pinara 会枚举探针并监测 ST-LINK 插拔。选中带唯一序列号的 ST-LINK 且本机已检测到 STM32CubeProgrammer CLI 时，自动以 SWD HOTPLUG 读取目标。多个探针无法唯一确定时需先选择。手动「连接并检测目标芯片」也可使用 OpenOCD，后者会暂停并恢复 MCU。保留探针只换目标板时，请点击「刷新探针」重新读取。

板卡列表仅显示当前工作区实测结果。工程未指定目标且无法从 Keil 或关联的 `.ioc` 推断时，烧录和调试按所选探针的读数匹配目标。例如设备 ID `0x410` 和 64 KiB Flash 对应 `target/stm32f1x.cfg`，无法据此确定封装或 RAM 容量。匹配结果只在内存中使用，不修改工程文件。无法匹配时可在「配置…」中手动指定。

「配置…」中的「目标与连接」可以填写型号、选取本机 OpenOCD 的 `target/*.cfg`（包括厂商子目录），也可指定 pyOCD 目标、CMSIS-Pack 或 CubeProgrammer 外部加载器。型号留空时优先使用当前 Keil 目标或关联的 `.ioc`。可用范围取决于后端、探针和目标接口，脚本列表不代表真板验证。「下载选项」可设置镜像、BIN 基地址、超时、校验及复位运行，修改镜像或地址后需重新构建。工程设置保存在 `.pinara/project.toml`，探针绑定和本机后端选择保存在 `.pinara/local.toml`。新增配置与板卡列表的硬件链路未验证。

F103 中容量、F4、G4 和 H7 主核配 ST-LINK 或 CMSIS-DAP 的八组配置已用本机 OpenOCD 加载检查。F103 + ST-LINK/V2 已完成真板启动、附加、继续运行并断开、保持暂停并断开，以及调试期间刷新 USB 列表。其他组合仍为实验支持。

同一块可覆盖的 F103 测试板换用 CMSIS-DAP 后，设置 `$env:PINARA_TEST_F103_PROFILE = 'stm32f103_md_cmsis_dap'`，运行 `cargo test --locked -p pinara d02_workbench_launch_attach_and_stop -- --ignored --nocapture` 可复用工作台真板验收。默认配置使用 ST-LINK。

真实 CubeMX/HAL 工程、USB-UART 和 USB 探针拔插等剩余验收统一见[开发待办](README.md)。历次方案、验收命令和实测数据见[归档索引](archive/README.md)。
