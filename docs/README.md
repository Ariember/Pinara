# Pinara 开发待办

截至 2026-12-12，STM32F103 中容量板（64 KiB）配 ST-LINK/V2 已跑通编辑、构建、烧录校验和源码调试；面向**替代 Keil MDK 日常主力开发、零体积收编本机混合工具链（CubeMX CMake/Makefile + Arm GCC 与 Keil `.uvprojx` + AC5/AC6 并存）及 ST-LINK / CMSIS-DAP 双探针随插随用**的完整架构与模块任务拆解见 **[开发方案 v0.2](Pinara_Development_Plan_v0.2.md)**。

距离 v0.1 硬件内测闭环，最先需要一份能输出 UART 的固件和一个 USB-UART 适配器。仓库的 F103 示例目前通过 SRAM 计数器观察心跳。[基准固件](../fixtures/projects/stm32f103_minimal_c/main.c) · [真板烧录记录](archive/f02-verification.md)

日常操作与二次开发可查阅[编辑器与基础设置](editor-and-settings.md)，包含常用快捷键、外观、字体、文档保护和模块入口。

## v0.2 混合工具链与替代 Keil 路线总览

完整架构设计、数据结构、避坑红线与 22 项原子任务（含 Codex / Antigravity 并行分工及验收判据）见 **[Pinara 开发方案 v0.2](Pinara_Development_Plan_v0.2.md)**：

| 模块编号 | 模块方向 | 核心任务与目标 |
| --- | --- | --- |
| **`T2-01..04`** | 本机工具链与 DFP 原地收编 | 升级多编译器套件模型（`gnu-arm` / `keil-ac6` / `keil-ac5`）；只读扫描本机 Keil `TOOLS.INI`、ST `CubeMX`/`CubeProgrammer` 与 `CMSIS-Pack`（`.pdsc` / `.svd` / `.FLM`）；打通 CMake 的 GCC/Ninja 环境确定性注入与双工具链隔离。 |
| **`B2-01..06`** | 多构建提供者与统一产物契约 | 解除烧录、调试与索引对 CMake Preset 的独占假设；接入 **Keil `.uvprojx`（P0 `UV4.exe -b` 保真构建 + AC5/AC6 报错跳转，P1 派生 Ninja 加速）** 与 **CubeMX `Makefile` 薄封装**；实现 `.ioc` 一键打开与再生成自动刷新。 |
| **`L2-01` / `A2-01..02`** | 跨工具链语言服务与空间分析 | 为 Keil `.uvprojx` / `Makefile` 生成 `.pinara/derived/` 清洗版 `compile_commands.json` 接入 `clangd`；每次构建自动解析 ELF/AXF（LMA/VMA）与 `armlink` 摘要，在构建栏常驻展示 **Flash / RAM 占用进度条、增量变化与 Top 符号明细**。 |
| **`F2-01..03` / `D2-01..05` / `W2-01`** | 双探针随插随用与调试增强 | 拆分“芯片规格 × 纯 USB 探针枚举（保留 DAPLink 原始序列号大小写）× 设备后端路由”；解除 F103 调试硬编码，用 OpenOCD 统一服务 `ST-LINK` 与 `CMSIS-DAP` 并加固 AC5/AC6 `.axf` 调试；落地顶栏一键构建烧录/调试、**持久 Watch、停点 Memory 与按需安全只读 SVD 外设视图**。 |

## v0.2 集成进度

- **工程与构建。** CMake、CubeMX Makefile 和 Keil AC5/AC6 共用构建产物快照。多入口工程显式选择目标，工具链路径、探针选择和后端偏好保存在本机。已接入派生 Ninja、clangd 编译数据库、容量分析和 `.ioc` 再生成刷新。[产物与 MI 验证](validation/a2-d202-artifacts-verification.md) · [F103 参考固件](validation/v02-reference-firmware.md)
- **设备与调试。** 顶栏烧录和调试使用当次成功构建的产物。已接入 USB 探针选择、后端路由、多段下载校验、Watch、Memory、按需读取 SVD、HardFault、Live Watch 和 RTT。[设备模块记录](validation/v02-devices.md) · [调试检查器记录](validation/v02-debug-inspection.md)
- **验收。** Windows 命令、板上结果及未覆盖范围见[联调记录](validation/v02-system.md)。发布前仍需在同一块板上物理换插 CMSIS-DAP，并在完整 CubeMX HAL 工程上核对编译器锁定和跨文件跳转。

### 工程切换与本机验收

- 工程入口、预设、目标或 Makefile goal 失效后，保留选择并暂停相关操作。在工程面板重选后再构建。首次打开且没有保存过选择时仍可使用默认项。
- CMake 通过缓存中的 `PINARA_CONFIGURE_PRESET` 校验目录归属。遇到归属冲突，或多个预设共用无标记的旧缓存，请为各预设配置独立的 `binaryDir`，例如 `${sourceDir}/build/${presetName}`。不会自动清理旧目录。
- Make 在构建目录保存输入摘要 `.pinara-make-inputs.sha256`。首次构建、摘要缺失或编译输入改变时要求重新生成对应 ELF。有效摘要未变时保留增量构建。
- 未配置芯片或 profile 时，优先使用所选 `.ioc`，再从工程所在目录逐级向上查找唯一匹配，最后只接受工作区中唯一的候选。若有歧义，请选择 `.ioc` 或明确配置芯片。CubeProgrammer CLI 和 pyOCD 复用工具设置中验证过的路径。本次硬件链路未验证，仍需在多工程、非 PATH 安装环境核对烧录、调试、维护和 SVD。
- 本机安装与性能验收单独执行。第一条命令检查 Keil AC5/AC6、STM32F1xx_DFP 2.4.1、CubeProgrammer CLI、至少 90 个外部加载器与 300 ms 扫描上限。第二条会构建参考固件，另需 Arm GCC、GDB、CMake、Ninja、GNU Make 和 OpenOCD。两条命令均无需连接开发板。

```powershell
cargo test --locked --offline -p pinara-engine --lib -- --ignored --test-threads=1 --nocapture real_host_readonly_ecosystem_discovery_completes_under_300ms probes_real_local_machine_toolchains_without_faking_missing_clangd
cargo test --locked --offline -p pinara-engine --test artifact_memory_dwarf -- --ignored --test-threads=1
# 在 E:/Keil_v5 安装 AC5、AC6 和设备包后验证工作台自动发现
cargo test --locked --offline -p pinara t2_auto_discovers_host_keil_v5 -- --ignored --test-threads=1
```

## v0.1 还差什么

| 事项 | 剩余工作与验收条件 |
| --- | --- |
| 串口真机收发（S-01 / S-02） | 接上 USB-UART，在工作台以 115200 波特率核对文本和 HEX 双向字节，验证端口占用提示、拔插后按原设备重连。连续接收 30 分钟，核对界面响应、文件轮转与缺口计数。已有日志压力数据来自合成输入。[串口会话](validation/s01-verification.md) · [日志记录](validation/s02-serial-log.md) |
| CubeMX 工程（L-03、原方案 §9.4） | 工作台已接入 `.ioc` 打开、再生成后工程刷新和 clangd 重载。待实测一份真实 CubeMX/HAL 工程的芯片宏、HAL/CMSIS 跨文件跳转和诊断。真实 clangd 已在 F103 最小 C 工程验证。[语言服务记录](validation/l03-verification.md) |
| Windows 编辑器手测（P0-02） | 在真实桌面用微软拼音和一种第三方输入法检查候选框、取消输入与切换标签。在 100% / 150% / 200% 缩放间跨屏移动，检查折行、折叠后的点击和断点定位，并补测 1 MiB、5 MiB 和超长行文件。[P0 记录](archive/p0-verification.md) |

## v0.2 调试与发布验收

| 事项 | 剩余工作与验收条件 |
| --- | --- |
| 探针断线与调试稳定性（D-05 / V2-01） | F103 + ST-LINK/V2 已连续启停调试 20 次，逐次确认探针释放、旧变量清除和子进程退出。待物理拔插 ST-LINK，核对重新枚举和附加。[断线记录](validation/d05-verification.md) |
| Release 性能（V2-01） | 已测空工作台启停 20 次、空闲资源 1 次。补测受控冷启动、固定 HAL/CMSIS 参考工程打开 10 个标签时的编辑反馈 P95、索引至调试各阶段的进程树内存峰值，以及 30 分钟构建日志压力。[测量条件与原始数据](validation/v2-01-verification.md) |
| 真板支持范围 | 补测写入期间取消、优化构建下不可见变量的展示。扩展 C++ 调试声明前，用 C++ 固件核对符号、类或结构体和数组。已有断点、步进和栈帧观测来自 F103 的 C Debug 固件。[烧录范围](archive/f02-verification.md) · [停点查看](archive/d04-verification.md) |

## 原方案中尚未落地的工作

- **产物历史。** 工作台当前使用本次构建的 ELF。历史产物选择与烧录、构建时的 Git 状态、按字节清理缓存仍待实现。快照引用保护目前仅在单个进程内生效。[B-03 已知限制](archive/b03-verification.md)
- **v0.2 增强与工程检查。** clangd 符号重命名、代码操作和串口会话关联目标及最近烧录记录仍待接入。原方案列出的 Windows CI（fmt、Clippy、测试、Release 构建）尚无仓库内流水线配置。[原始开发方案 §1.3、§6.1、§11.3、§16.4](archive/Pinara_Development_Plan_v0.1.md)
- **v0.3 候选。** 工程解释面板和 map 文件占用分析留待选题。第二块板和其他探针也需要各自的实测记录。[原始开发方案 §17](archive/Pinara_Development_Plan_v0.1.md)

工具版本和已测硬件见[技术基线](baseline.md)。已交付阶段的命令、实测数据与当时的限制见[归档索引](archive/README.md)。引入第三方内容和发布构建前，请查阅[代码来源与发布许可规范](licensing.md)。
