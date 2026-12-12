# M3 / F-01（含后端 OpenOCD 烧录校验）验证与交付报告

> 任务 ID：F-01（并提前打通 F-02 后端 OpenOCD 烧录校验与记录持久化链路）  
> 验证日期：2026-12-10  
> 验证平台：Windows 11 专业版 x64（MSVC，`rustc 1.100.1`，`CMake 4.4.2`，`Ninja 1.13.2`，`arm-none-eabi-gcc 15.3.1`，`xPack OpenOCD 0.12.0-7`）  
> 真机硬件：ST-LINK/V2（`VID_0483&PID_3748`，SN `37FF71064E57343680D91143`，FW `V2J46S7`）+ STM32F101/F102/F103 Medium-density（Cortex-M3 r1p1，SWD DPIDR `0x1ba01477`，Device ID `0x410` Rev A，64 KiB Flash / 20 KiB SRAM，供电 `~3.20V`）

## 1. 实现了什么

- **`crates/pinara-core/src/flash.rs`（纯领域模型与解析，零 GPUI / 零进程 / 零 USB 依赖）**：
  - 板卡与探针配置模型：`SupportTier`（严格区分 `Verified` 与 `Experimental`）、`ProbeKind`、`DebugTransport`、`DeviceProfile` 与内置目录（`builtin_device_profiles` / `find_device_profile`），仅将真机实测通过的 `stm32f103_md_stlink` 标为 `Verified`；
  - 探针选择与身份：`ProbeSelector`（区分“默认探针”与显式序列号）、`ProbeIdentity`、`DeviceOperationKind`（`ProbeCheck` / `Flash` / `Debug` 共享互斥域）；
  - OpenOCD 命令与 Tcl 安全编码：`normalize_openocd_path`（剥离 Windows `\\?\` 前缀并转正斜杠）、`escape_openocd_tcl_string`（转义 `\` `"` `$` `[` `]` 并拒绝 `NUL/CR/LF` 注入）、`build_openocd_flash_plan`、`build_openocd_probe_plan`（显式禁用 `gdb_port`/`tcl_port`/`telnet_port` 避免端口冲突，显式传入 `transport select swd` 消除 OpenOCD 0.12.0-7 弃用告警）；
  - 真实输出遥测解析与失败分类：`parse_openocd_output` 解析探针固件、VID:PID、目标电压、SWD DPIDR、Device ID、Flash 容量及 `Programming` / `Verify` / `Reset` 里程碑；`classify_flash_failure` 精确覆盖开发方案 §9.3 规定的失败类别（未发现探针、探针被占用、USB/驱动访问失败、SWD 连接失败、目标未供电/配置不匹配、Flash 算法/保护不匹配、写入失败、校验失败、复位失败、产物校验失败、取消、超时、未知错误保留原始日志不做猜测性破坏恢复）；
  - `FlashRecord`（`FLASH_RECORD_SCHEMA_VERSION = 1`）与 `validate_flash_record`、`is_verified_success`。
- **`crates/pinara-core/src/error.rs`**：新增 `PinaraError::DeviceBusy` 与 `PinaraError::FlashFailed`。
- **`crates/pinara-engine/src/flash/device_lock.rs`**：
  - 进程级 `DeviceLockRegistry` 与 RAII `DeviceLease`（已挂载至 `EngineRuntime::device_locks()`），同一物理探针在同一时刻仅允许一个 `ProbeCheck` / `Flash` / `Debug` 会话；
  - 完整处理通配符探针与显式序列号冲突矩阵：通配符与同类型任意序列号互斥，不同序列号或不同探针类型允许并行，离开作用域自动释放。
- **`crates/pinara-engine/src/flash/openocd.rs`**：
  - `run_openocd_flash_pipeline`：严格落实开发方案 §9.1 8 步流程——先通过 `ArtifactStore::pin` 固定快照防清理 → 拒绝 `modified_during_build`（除非显式放行）→ 后台二次校验快照 ELF 大小、SHA-256 与 32 位 ARM ELF 头 → 获取 `DeviceLockRegistry` 探针互斥锁 → 通过 `ProcessRunner`（含 Windows Job Object 进程树回收、取消与超时）执行 OpenOCD → 按行缓冲顺序解析阶段事件（修正了实机验证中发现的单次 OS 管道分片合并多里程碑跳阶段问题）并按 ~20 Hz 批量推送日志 → 强制要求 `exit_code == 0` 且实际观测到 `Programming Finished` / `Verified OK` / `Resetting Target` 才允许标记成功 → 持久化 `FlashRecord` 并自动释放设备锁与快照 pin；
  - `run_openocd_probe_check`：非破坏性只读 SWD 探针连接与 `flash probe 0` 检测。
- **`crates/pinara-engine/src/persistence/flash_store.rs`**：`FlashRecordStore` 原子写入 `<state_dir>/flash_records/<record_id>.json`，支持按工作区查询最新/历史记录与上限裁剪。
- **`fixtures/projects/stm32f103_minimal_c/`**：新增可真实复位运行的 STM32F103（64 KiB Flash / 20 KiB SRAM）最小基准 CMake 工程。

## 2. 精确运行命令

```powershell
cargo fmt --all -- --check
cargo clippy -p pinara-core -p pinara-engine --all-targets --locked -- -D warnings
cargo check --workspace --all-targets --locked
cargo test -p pinara-core -p pinara-engine --locked -- --skip terminal
cargo test -p pinara-engine --test flash_openocd --locked -- --ignored --nocapture
git diff --stat Cargo.lock
```

## 3. 已执行检查与结果

- `cargo fmt --all -- --check`：**通过**
- `cargo clippy -p pinara-core -p pinara-engine --all-targets --locked -- -D warnings`：**通过（零错误、零告警）**
- `cargo check --workspace --all-targets --locked`：**通过（`pinara` / `pinara-core` / `pinara-engine` / `pinara-markdown` 全工作区通过）**
- `cargo test -p pinara-core -p pinara-engine --locked -- --skip terminal`：**164/164 通过**（`pinara-core` 82/82、`pinara-engine` 单元测试 68/68、`flash_openocd` 离线集成测试 4/4、LSP 集成测试 10/10；跳过 8 项 `terminal` 用例避免后台触发 ConPTY）：
  - `pinara-core::flash::tests`（6 项）：内置 Profile 分级、Windows 中文/空格/Tcl 特殊字符转义、控制字符注入拦截、真实 OpenOCD STM32F103 输出解析、10 类失败分类、`FlashRecord` 未来 schema 版本拒绝；
  - `pinara-engine::tests::flash_openocd` 离线集成测试（4 项）：通配符/序列号/跨操作互斥与 RAII 释放、篡改快照 SHA-256 / 构建期间修改 / 调试占用探针拦截、退出码 0 缺少 `Verified OK` 拒绝误报成功及挂起进程取消回收、`FlashRecordStore` 持久化与裁剪。
- **真机端到端测试** `cargo test -p pinara-engine --test flash_openocd --locked -- --ignored --nocapture`：**1/1 通过（耗时 2.66s）**：
  1. `probe_toolchains` 自动发现本机真实 CMake 与 OpenOCD；
  2. `run_cmake_build_pipeline` + `ArtifactStore` 真实交叉编译 `fixtures/projects/stm32f103_minimal_c` 并落盘快照；
  3. `run_openocd_probe_check` 实机只读探测返回 `connected = true`、`device_id = 0x00006410`、`flash_size_kib = 64`、目标电压 `> 2.5V`；
  4. 持有 `DeviceOperationKind::Debug` 锁时发起烧录正确被拒（`FlashFailureKind::ProbeBusy`），释放后恢复可用；
  5. `run_openocd_flash_pipeline` 真实烧录校验复位成功（`is_verified_success() == true`），完整收到 `VerifyingArtifact → AcquiringDevice → ConnectingProbe → Programming → VerifyingFlash → ResettingTarget → RecordingResult → Finished` 全阶段事件与日志分片，`FlashRecordStore` 持久化校验一致且退出后设备锁队列清空；
  6. 使用错误目标 `stm32f4x_stlink` 对 STM32F103 发起烧录被干净拦截为失败，未误报成功。
- `git diff --stat Cargo.lock`：**无改动（零新增外部依赖）**

## 4. 未验证项与已知限制

1. **桌面 UI 尚未接入烧录按钮与面板（F-02 UI 切片）**：本轮聚焦 `pinara-core` 与 `pinara-engine` 后端链路及真机验证，未改动 `apps/pinara` 界面（也未启动桌面窗口或 ConPTY 终端测试）。
2. **串口收发（S-01）未验证**：本机仅连接无 VCP 的独立 ST-LINK/V2。
3. **非 ST-LINK 探针与其他 MCU 型号未实测**：目前仅 `stm32f103_md_stlink` 标为 `SupportTier::Verified`，`stm32f4x_stlink` 保持 `Experimental`。

## 5. 下一步任务

- **F-02（UI 侧接入）**：在 `apps/pinara` 顶部工具栏与底部面板接入板卡 Profile 选择、「一键烧录/校验」按钮、取消按钮、实时烧录阶段与日志流以及最近 `FlashRecord` 展示；或继续推进 **D-01（GDB/MI3 解析与命令关联）**。
