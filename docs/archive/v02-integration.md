# v0.2 集成与本机验收

- **工程与构建。** CMake、CubeMX Makefile 和 Keil AC5/AC6 共用构建产物快照。多入口工程显式选择目标，工具链路径、探针选择和后端偏好保存在本机。已接入派生 Ninja、clangd 编译数据库、容量分析和 `.ioc` 再生成刷新。[产物与 MI 验证](a2-d202-artifacts-verification.md) · [F103 参考固件](v02-reference-firmware.md)
- **设备与调试。** 顶栏烧录和调试使用当次成功构建的产物。已接入 USB 探针选择、后端路由、多段下载校验、Watch、Memory、按需读取 SVD、HardFault、Live Watch 和 RTT。[设备模块记录](v02-devices.md) · [调试检查器记录](v02-debug-inspection.md)
- **验收。** Windows 命令、板上结果及未覆盖范围见[联调记录](v02-system.md)。发布前仍需在同一块板上物理换插 CMSIS-DAP，并在完整 CubeMX HAL 工程上核对编译器锁定和跨文件跳转。

## 工程切换与本机验收

- 工程入口、预设、目标或 Makefile goal 失效后，保留选择并暂停相关操作。在工程面板重选后再构建。首次打开且没有保存过选择时仍可使用默认项。
- CMake 通过缓存中的 `PINARA_CONFIGURE_PRESET` 校验目录归属。遇到归属冲突，或多个预设共用无标记的旧缓存，请为各预设配置独立的 `binaryDir`，例如 `${sourceDir}/build/${presetName}`。不会自动清理旧目录。
- Make 在构建目录保存输入摘要 `.pinara-make-inputs.sha256`。首次构建、摘要缺失或编译输入改变时要求重新生成对应 ELF。有效摘要未变时保留增量构建。
- 未配置芯片或 profile 时，优先使用所选 `.ioc`，再从工程所在目录逐级向上查找唯一匹配，最后只接受工作区中唯一的候选。若有歧义，请选择 `.ioc` 或明确配置芯片。CubeProgrammer CLI 和 pyOCD 复用工具设置中验证过的路径。本次硬件链路未验证，仍需在多工程、非 PATH 安装环境核对烧录、调试、维护和 SVD。
- 本机安装与性能验收单独执行。第一条命令检查 Keil AC5/AC6、STM32F1xx_DFP 2.4.1、CubeProgrammer CLI、至少 90 个外部加载器与 300 ms 扫描上限。第二条会构建参考固件，另需 Arm GCC、GDB、CMake、Ninja、GNU Make 和 OpenOCD。第三条检查工作台自动发现 Keil 安装。三条命令均无需连接开发板。

```powershell
cargo test --locked --offline -p pinara-engine --lib -- --ignored --test-threads=1 --nocapture real_host_readonly_ecosystem_discovery_completes_under_300ms probes_real_local_machine_toolchains_without_faking_missing_clangd
cargo test --locked --offline -p pinara-engine --test artifact_memory_dwarf -- --ignored --test-threads=1
# 在 E:/Keil_v5 安装 AC5、AC6 和设备包后验证工作台自动发现
cargo test --locked --offline -p pinara t2_auto_discovers_host_keil_v5 -- --ignored --test-threads=1
```
