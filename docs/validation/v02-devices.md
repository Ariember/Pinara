# v0.2 设备矩阵、探针路由与设备端多段校验验证报告（F2-01..03 / D2-01 / D2-02）

> 以下记录对应模块开发时的环境与提交。合并后的工具链、板上结果和未验证项见[联调记录](v02-system.md)。

验证环境：Windows x64 MSVC（独立工作树 `.worktrees/v02-devices`，分支 `v02/devices`，`CARGO_BUILD_JOBS=2`，独立 `CARGO_TARGET_DIR`）。

本机连接硬件与已安装工具（均通过 `probe_toolchains` 与纯 USB 枚举实测识别，未安装任何外部 SDK）：

- 目标开发板：STM32F103 中容量板（64 KiB Flash / 20 KiB SRAM，Device ID `0x410` / `0x00006410`，实测目标电压 `3.21 V`）
- 物理调试探针：ST-LINK/V2（`USB 0483:3748`，固件 `V2J46S7`，USB 描述符序列号 `37FF71064E57343680D91143`）
- OpenOCD：xPack OpenOCD `0.12.0-7`（自动绑定相邻脚本目录 `-s .../xpack-openocd-0.12.0-7/openocd/scripts`）
- Arm GNU 工具链：`arm-none-eabi-gcc` / `arm-none-eabi-objcopy` / `arm-none-eabi-gdb`、CMake、Ninja
- 官方 ST 工具：`C:\STM32Cube\STM32CubeProgrammer\bin\STM32_Programmer_CLI.exe`（`v2.21.0`，含相邻 `ExternalLoader` 目录探测）
- 本机未安装工具：`pyocd`、Keil MDK（Arm Compiler 5 / Arm Compiler 6）

---

## 1. 实现与架构核对

1. **三层解耦与诚实支持层级（F2-01 / D2-01）**
   - `TargetChipSpec`（芯片家族、Flash/RAM 区域、参数化 `cpu_tap_name`、可选 `.pack` / `.stldr` / SVD 引用）存入工程配置 `[device].chip`，支持从旧 `[device].profile` 平滑兼容与 STM32CubeMX `.ioc` 只读推断 MCU 型号。
   - `ProbeSelector` 严格区分原样传递给 OpenOCD / `pyOCD` / `STM32_Programmer_CLI` 的 `raw_serial`（保留大小写混合 DAPLink 序列号）与用于 `DeviceLockRegistry` / `.pinara/local.toml` 匹配的 `match_key()`（大小写无关）。
   - `DeviceBackendRouter` 按 `(TargetChipSpec, ProbeSelector, DeviceOperationKind, DeviceBackendPreference)` 路由至 `OpenOcd`、`CubeProgrammerCli` 或 `PyOcdPack`；写入或校验失败立即如实报错，**禁止跨后端静默回退重试**。
   - `evaluate_support_tier` 严格按 `(芯片, 探针, 后端)` 三元组计算：仅 `stm32f103_md + ST-LINK + OpenOCD` 为 `Verified`，切换为 `CMSIS-DAP`、`CubeProgrammerCli`、`PyOcdPack` 或 F4/G4/H7 等其余芯片时均降级为 `Experimental` 并在烧录/调试界面显式提示。

2. **非侵入纯 USB 探针枚举、复合接口去重与多探针本机记忆（F2-02）**
   - `enumerate_probes` 仅读取只读 Windows SetupDi PnP 属性（`SPDRP_BASE_CONTAINERID`、关联 `COMx` 虚拟串口）与标准 USB 描述符（`rusb`），**刷新探针列表绝不启动 OpenOCD，也不发送任何 SWD/JTAG 命令干扰运行态目标板**。
   - `deduplicate_usb_probe_candidates` 将同一物理复合探针的 HID (`v1`)、WinUSB Bulk (`v2`)、CDC 串口、MSC U 盘接口合并为单一 `ConnectedProbe`，优先采用 USB 字符串描述符中的精确大小写 `raw_serial`，并消除 ST-LINK/V2 在 PnP 无序列号实例 ID 下的重复项。
   - 活动调试/烧录会话占用 Windows WinUSB 句柄期间，工作台结合 `DeviceLockRegistry` 自持租约消解自占用 `Access denied` 告警，避免切换面板时误报探针丢失。
   - 单探针自动选中；连接 `>= 2` 个可用探针且未命中 `<workspace>/.pinara/local.toml` 时弹出多探针选择模态框，确认后原子写入 `.pinara/local.toml`，不污染共享 `.pinara/project.toml`。

3. **OpenOCD 脚本绑定、多后端协同与 ST-LINK 隔离维护（F2-03）**
   - `OpenOcdInstallation` 自动解析并绑定 `-s <scripts_dir>`，贯穿烧录、显式目标连接检测（`start_probe_check`）与 GDB 调试服务。
   - `STM32_Programmer_CLI` 支持标准 SWD 烧录校验复位（`-w ... -v -rst`）、外部 Flash 算法（`-el <loader.stldr>`）及独立 ST-LINK 维护对话框：
     - 只读读取设备与选项字节（`mode=HOTPLUG -ob displ`）；
     - 整片擦除（`-e all`）与读保护回退至 Level 0（`-rdu`）强制要求两步确认勾选框 + `StLinkMaintenanceConfirmation` 校验；
     - 构造层面严禁生成不可逆锁死（如 RDP Level 2 `0xCC`）或读取/导出受保护 Flash 内容（`-r` / `-u`）的参数。
   - `pyOCD` 支持 `--pack <pack>` / `.FLM` 烧录（`pyocd flash`）与 GDB Server（`pyocd gdbserver`）路由。

4. **双路径载荷（写入镜像 vs 符号文件）、DWARF 检查与设备端多段校验（D2-02）**
   - `BuildArtifact` 与 `ArtifactStore` 支持同时快照固定符号 ELF/AXF（`symbol_elf_path()`）与独立烧录镜像（`ProgramImageSnapshot` / `program_image_ref()`：Raw `.bin` + 基地址、Intel `.hex` 或后处理 `.elf`），并分别校验两者 SHA-256。
   - 解析 ELF32/ELF64 `PT_LOAD` 段表（区分 VMA / LMA、`file_size > 0` 可加载段与 `file_size == 0` 的纯 ZI/`.bss` 段）、DWARF v2–v5 编译单元版本及压缩调试节（`SHF_COMPRESSED` / `.zdebug_*`），在启动烧录或调试前校验内部 Flash 越界与外部存储器段映射。
   - `verify_multi_segment_openocd_report` 在 GDB 调试下载后校验全部可加载 `PT_LOAD` 段的总校验字节数与差异地址，将任意第二段/尾段校验不匹配精确定位到对应段序号、物理地址与字节长度。

---

## 2. STM32F103 + ST-LINK/V2 真板实测记录

所有真板测试均在连接单块 STM32F103（64 KiB）+ ST-LINK/V2（`SN: 37FF71064E57343680D91143`）条件下串行执行，**全程未修改芯片读保护（RDP）级别，未烧写任何不可逆选项字节**。

| 验证项 | 测试入口 | 实测观测结果 |
| --- | --- | --- |
| 多 `PT_LOAD` 不连续 Flash 段烧录 + GDB 多段校验与第二段源码断点（D2-01 / D2-02） | `v02_devices::hw_v02_end_to_end_multiseg_separate_bin_usb_dedup_and_cube_readonly` | `arm-none-eabi-gcc -O0 -g3` 结合自定义 `PHDRS` 链接生成 3 个可加载 `PT_LOAD` 段（段 0 `@ 0x08000000`、段 1 `@ 0x08004000`、`.data` 段，共 `340 B`，DWARF v5）；OpenOCD 绑定 `-s` 烧录校验耗时 `1134 ms`（`device_id = 0x00006410`，电压 `3.21 V`，`Verified`）；GDB Launch 完成多段 `verify_image` 后精确停在第二段 `pinara_seg2_accumulate`（`PC = 0x0800400e`，`multi_seg_main.c:12`），恢复运行正常 |
| 运行态纯 USB 探针枚举非侵入性（F2-02） | 同上 | 独立观察确认目标处于 `running`、`g_boot_magic = 0x50494E41` 且 150 ms 内 `g_tick_count` 递增后，连续执行 3 轮 `enumerate_probes()`：均稳定去重识别为唯一 `ST-LINK (SN: 37FF71064E57343680D91143)`；枚举后再次观察目标仍连续处于 `running` 且心跳持续递增，无任何复位或暂停 |
| 独立 `.bin` 烧录镜像 + `.elf` 符号加载双路径验证（D2-02） | 同上 | `arm-none-eabi-objcopy -O binary` 提取裸 `.bin` 并以 `0x08000000` 基地址与 `.elf` 符号一同快照捕获；路由烧录与 GDB Launch 均向设备写入并校验 `.bin` 快照，同时 GDB 从 `.elf` 快照加载符号并成功命中 `main` 断点 |
| 官方 `STM32_Programmer_CLI` 只读设备信息与路由烧录（F2-03） | 同上 | `ReadDeviceInfo`（`mode=HOTPLUG -ob displ`）耗时 `330 ms`，解析 `Device ID = 0x410`、`Flash size = 64 KiB`、`RDP: Disabled (Flash memory is not read-protected.)`；显式切换 `CubeProgrammerCli`（`Experimental`）烧录校验复位耗时 `810 ms`，烧录后独立观察确认固件正常 `running` |
| OpenOCD 多家族脚本 CPU TAP 配置实测（D2-01） | `probe_selection::openocd_configures_the_debug_cpu_for_each_profile` | 调用本机真实 xPack OpenOCD 0.12.0-7 加载全部内置配置脚本，实测确认 `stm32f1x.cpu`、`stm32f4x.cpu`、`stm32g4x.cpu`、`stm32h7x.cpu0` 的 `-gdb-port` 与 `-work-area-backup 1` 钩子全部生效 |
| 引擎层构建捕获、探针检测、烧录校验与错误目标拦截 | `flash_openocd::f01_real_stm32f103_build_capture_probe_flash_verify_and_wrong_target_guard` | 真板耗时 `5.11 s` 全部通过 |
| GPUI 工作台真板烧录、启动/附加、源码单步、栈帧变量检查、会话中重建断线重连（F2 / D2 全链路） | `pinara`：`f02`、`d02`、`d03`、`d04`、`d05`（共 5 项） | 5 项 GPUI 真机测试串行耗时 `47.37 s` 全部通过（含 `f02` 工作台烧录 `1007 ms` / `3.212 V`，`d03` 源码断点/单步，`d04` 栈帧与局部变量检查，`d05` 附加会话中切换面板刷新自持 WinUSB 探针、重建快照、GDB 异常断开清理与新快照重连） |

---

## 3. 精确复现命令与全量检查结果

在独立工作树 `E:\code\Pinara\.worktrees\v02-devices` 下使用 PowerShell 执行：

```powershell
$env:CARGO_BUILD_JOBS = '2'
$env:CARGO_TARGET_DIR = 'E:\code\Pinara\.worktrees\v02-devices\target'

# 1. 格式与全目标 Clippy 静态检查（零警告）
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings

# 2. 全工作区离线单元、协议 shim 与 GPUI 界面回归测试（17 个测试二进制共 387 项通过，0 失败）
cargo test --workspace --locked -- --test-threads=2

# 3. STM32F103 + ST-LINK/V2 真板验证（串行执行，避免单块真板探针争用）
cargo test --locked -p pinara-engine --test v02_devices -- --ignored --nocapture --test-threads=1
cargo test --locked -p pinara-engine --test probe_selection -- --ignored --nocapture --test-threads=1
cargo test --locked -p pinara-engine --test flash_openocd -- --ignored --nocapture --test-threads=1
cargo test --locked -p pinara -- --ignored --nocapture --test-threads=1
```

已实际执行结果汇总：

- `cargo fmt --all -- --check`：**通过**
- `cargo clippy --workspace --all-targets --locked -- -D warnings`：**通过（0 警告，0 错误）**
- `cargo test --workspace --locked -- --test-threads=2`：**通过（387 passed, 0 failed）**
  - `pinara-core`：120 passed（含 ELF/AXF DWARF v2–v5、`.zdebug_*`、`PT_LOAD` 多段校验、三层路由、OpenOCD/CubeProgrammer/pyOCD 命令规划与日志分类）
  - `pinara-engine`：127 passed（含 `v02_devices` 复合 USB 去重、`.pinara/local.toml`、`.cmd` shim 路由无静默回退、ST-LINK 维护确认门禁、D2-02 四类基准样本与独立 `.bin`/`.hex` 篡改拦截）
  - `pinara-markdown`：50 passed
  - `pinara`（GPUI 工作台）：90 passed（含多探针模态选择写入 `.pinara/local.toml` 且不弄脏 `.pinara/project.toml`、ST-LINK 维护两步勾选门禁）
- 真板 `--ignored` 测试：**9 passed, 0 failed**（`v02_devices` 1 项、`probe_selection` 2 项、`flash_openocd` 1 项、`pinara` GPUI 工作台 5 项）

---

## 4. 硬件链路未验证项与安全边界说明

以下能力已完成生产代码与离线/协议替身（`tests/` 内二进制 ELF/AXF 样本与 `.cmd` shim）验证，但因本机无对应物理外设、未安装商业/外部 SDK 或受真板安全红线约束，明确标注为**硬件链路未验证**：

1. **物理 CMSIS-DAP（v1 HID / v2 WinUSB Bulk）/ DAPLink 探针与双物理探针同机并插**：**硬件链路未验证**。本机仅连接 1 个物理 ST-LINK/V2；复合 USB 接口去重、大小写敏感 `raw_serial` 透传及多探针模态选择流已通过单元与 GPUI 回归测试验证，待接入物理 DAPLink 与第二探针后做真机拔插复测。
2. **STM32F0 / F3 / F4 / F7 / G0 / G4 / L0 / L4 / H7 真机芯片及外部 QSPI/OSPI `.stldr` 存储器硬件**：**硬件链路未验证**。xPack OpenOCD 脚本与各家族 CPU TAP 钩子已用真实 OpenOCD 进程校核，`-el <loader.stldr>` 路由已通过 shim 校核，在产品 UI 中统一诚实标注为 `Experimental`。
3. **`pyOCD` + CMSIS-Pack（`.pack` / `.FLM`）真机烧录与 GDB Server 调试**：**硬件链路未验证**。本机未安装 `pyocd`，命令生成、输出解析、错误分类与无静默回退已通过引擎集成测试验证。
4. **Keil MDK（Arm Compiler 5 / Arm Compiler 6）真实编译器产物的硬件连调**：**硬件链路未验证**。本机未安装 Keil MDK，AC5（DWARF v3 + `.zdebug_*` / `SHF_COMPRESSED`）、AC6（DWARF v4 `.axf`）与 `.sct` 分散加载多段结构已通过二进制 ELF32 样本测试，多段设备端写入与第二段断点已在 STM32F103 真板上用 GCC 多 `PHDRS` 固件实测验证。
5. **ST-LINK 破坏性整片擦除（`-e all`）与读保护回退（`-rdu`）的真板触发**：**按任务安全红线未在当前 STM32F103 真板上更改读保护级别或触发破坏性维护**。已在真板上实测官方 `STM32_Programmer_CLI` v2.21.0 的只读热插拔信息读取（`-ob displ`）与常规烧录校验（`-w -v -rst`），两步确认拦截门禁、设备锁互斥与禁止危险参数已通过自动化回归测试保护。
