# v0.2 D2-03 / D2-04 / D2-05 调试检查器、真实 SVD、HardFault 与 Live Watch / RTT 真板验证记录

> 以下记录对应模块开发时的环境与提交。合并后的工具链、板上结果和未验证项见[联调记录](v02-system.md)。

> - 对应章节：`docs/archive/Pinara_Development_Plan_v0.2.md` §5.3、§6.3（`D2-03` / `D2-04`）、§6.4（`D2-05`）、§7.1（红线 #7、#10）
> - 对照基准：`docs/archive/v02-reference-firmware.md` §6、§7
> - 验证日期：2026-12-12
> - 验证平台：Windows 11 专业版 x64 MSVC（build 26200），独立工作树 `v02/inspect`
> - 硬件组合：**已真板验证** — `STM32F103` 中容量板（64 KiB Flash `0x08000000` / 20 KiB SRAM `0x20000000`，SWD `DPIDR = 0x1ba01477`，实测供电 `3.212 V`）+ `ST-LINK/V2`（`VID:PID 0483:3748`，固件 `V2J46S7`，SWD 协商速率 `950 kHz`）
> - 外部工具与资产：`CMake 4.4.2`、`Ninja 1.13.2`、`arm-none-eabi-gcc 15.3.1`、`arm-none-eabi-gdb 16.3.90.20250906-git (--interpreter=mi3)`、`xPack OpenOCD 0.12.0+dev-02228-ge5888bda3`、本机真实 Keil DFP SVD `E:/Keil_v5/ARM/Packs/Keil/STM32F1xx_DFP/2.4.1/SVD/STM32F103xx.svd`

---

## 1. 生产入口验证范围与真机联调修复项

本轮全部测试均通过 `PinaraWorkbench` 与 `pinara-engine::debug` 正式生产入口（GPUI 工作台预设切换 → CMake 构建与 `ArtifactStore` 快照核验 → `run_interactive_debug_session` 启动 OpenOCD + Arm GDB MI3 及 OpenOCD Tcl RPC → GPUI 调试检查面板交互）在真板上闭环执行，未使用独立手工 GDB 命令冒充工作台能力。

真机联调中定位并修复了四处仅在真实工具链与真实厂商 SVD 下暴露的生产问题：

1. **真实厂商 SVD 缺失 `<readAction>` 时的潜在读副作用保护（`crates/pinara-core/src/svd.rs`）**：
   - 本机 Keil `STM32F1xx_DFP 2.4.1` 的 `STM32F103xx.svd`（24,923 行）全文包含 **`0` 个** `<readAction>` 标签，`USART1->DR`（`0x40013804`）、`SPI1->DR`、`I2C1->DR`/`SR2`、`ADC1->DR` 与 `SDIO->FIFO` 均仅标为 `<access>read-write</access>` 或 `<access>read-only</access>`。
   - 在不伪造 XML `read_action` 字段（保持 `dr.read_action == None`）的前提下，新增 `SvdReadSafety::HeuristicSideEffectGuarded` 与 `infer_potential_read_side_effect()`：对 `RDR` / `RXDR` / `RXDATA` / `POPR` / `FIFO` / `RXFIFO` / `DFIFO`、非纯存储外设（排除 `CRC` / `BKP` / `RTC` / `TAMP`）的精确 `DR` 寄存器，以及 `I2C*` 的 `SR2`（STM32F1/F2/F4 顺序读 `SR1`+`SR2` 会清 `ADDR` 标志）默认禁止展开自动读取，在 UI 展示双语警告标签并仅允许点击「显式读取 / Read Once」单次读取；`RCC` 全部 10 个寄存器与 `GPIO*` 的 `CRL`/`CRH`/`IDR`/`ODR`/`LCKR` 保持展开按需自动读取。
2. **Arm GDB 16.3.90 多指令 C 语句中间故障 `PC` 与 32 位 Thumb-2 `BL` 返回址反汇编定位（`crates/pinara-engine/src/debug/inspection.rs`）**：
   - 实测 `arm-none-eabi-gdb 16.3.90` 执行窄窗口 `-data-disassemble -s 0x080005b6 -e 0x080005ba -- 1` 时，由于 `.debug_line` 行号起点位于 `0x080005b2`（`udiv` 位于语句中间），GDB 返回 `^done,asm_insns=[]`；同时 32 位 Thumb-2 `bl` 指令长 4 字节（`0x080006e2..0x080006e6`），`LR = 0x080006e7` 对应的 `(LR & !1) - 2 = 0x080006e4` 落在 `bl` 第二半字。
   - 修复 `resolve_code_address` 与 `parse_disassemble_location`：窄窗口为空时自动回溯 `addr - 64 .. addr + 8` 扫描完整多行 `asm_insns`（消除首行空 `line_asm_insn=[]` 提前返回缺陷），精确匹配 `insn_addr == target_addr` 或包络该半字的 32 位 Thumb-2 指令（`target_addr - insn_addr <= 2`），并在无行表纯汇编场景兜底 `-- 0`。
3. **xPack OpenOCD 0.12.0 Tcl RPC 帧同步、非中断返回值与运行态离线 DWARF 结构体成员解析（`crates/pinara-engine/src/debug/live.rs`）**：
   - 实测 OpenOCD 0.12.0 中 `[target current] read_memory` 通过 `command_print` 输出日志而返回空串 `""`，顶层 `read_memory <addr> <width> <count>` 直接返回十六进制列表；首次 `rtt stop` 返回 `ERR:rtt: Not configured` 不应关闭健康 TCP 连接；`capture "rtt channels"` 会先输出一帧空 `\x1a` 刷新帧。
   - 切换为顶层 `read_memory`，在 `OpenOcdTclClient` 引入带单调序号的 `PINARA_OK#<seq>:` / `PINARA_ERR#<seq>:` 帧对齐并忽略中间空刷新帧、区分 Tcl 命令错误与底层 Socket 故障。
   - 为 `LiveRttController` 接入受 Windows Job Object 与 4 秒超时托管的离线符号态 GDB DWARF 查询（仅 `-file-exec-and-symbols`，**不执行 `target remote`**，零目标接触），使目标已处于全速 `Running` 态时动态添加 `g_pinara_live_telemetry.sample_seq` / `triangle_wave` / `phase_bucket` 等结构体成员也能在不暂停 CPU 的前提下解析静态 SRAM 地址与类型。
4. **RTT 下行单字节/可选 `+LF`/HEX 发送与有界日志滚动视口（`apps/pinara/src/app/debug/inspection.rs`、`inspection_views.rs`）**：
   - RTT 发送框默认按输入原字节下发（提供 `+LF` 切换按钮与 `HEX` 模式字节解析，以及 `PinaraWorkbench::send_debug_rtt_bytes` 公开入口），确保发送 `'A'` 时精确下发 1 字节 `0x41`；RTT 输出框限制为有界可滚动视口（`max_h = 120px`），防止高频上行流将下方发送栏顶出检查面板。

---

## 2. 真板实测期望与观测值对照

### 2.1 `D2-03` 持久 Watch 与停点 SRAM Memory 查看器（预设 `LiveWatchRtt`）

- 实测构建快照：`art-1797018765011-2`，ELF SHA-256：`aed8517d789a6c1c9c8162eca935e9f173c6cc58d5203e9bb6fac02763fec37a`

| 验证项 | 参考期望（`v02-reference-firmware.md`） | 工作台真板实测结果 |
| --- | --- | --- |
| 入口停点与镜像校验 | 停于 `main.c:23`，`Verification::Passed`，`g_tick_count == 0` | 稳定停于 `main.c:23`，`Verification::Passed`，9 项 Watch 首次批量求值全部成功 |
| 跨停点取值变化高亮 | 连续命中 `main.c:19`，`g_tick_count`、`g_last_sum`、`triangle_wave`、`write_offset` 递增并置 `changed = true` | Stop #1：`g_boot_magic = 1346981441`（`0x50494E41`）、`g_tick_count = 1`、`g_last_sum = 0`、`base = 0`、`step = 3`；Stop #2：`g_tick_count = 2`（`changed = true`）、`g_last_sum = 3`（`changed = true`）、`triangle_wave = 1`（`changed = true`）、`g_pinara_rtt_cb.up[0].write_offset = 40` |
| 切换当前栈帧重求值 | 从 `#0 pinara_accumulate` 切到 `#1 main (main.c:26)` 时按当前帧作用域求值 | 切至 `#1 main` 后 `base` 如实报告不在当前作用域（`Err`），`step = 3` 与全局变量正常求值；切回 `#0` 后恢复 `base = 0` |
| 数组/结构体按页展开 | 单页上限 16 项，翻页拉取后续子项，删除临时 `varobj` | `*(uint8_t (*)[24])&g_pinara_live_telemetry` 展开第 0 页返回 `0..16`（`len = 16, has_more = true`），点击下一页返回 `16..24`（`len = 8, has_more = false`）；展开 `ring_history[8]` 返回 8 项且 `ring_history[0] = 3` |
| Memory 三视图、分页与符号定位 | `0x20000000` 首四字为 `PINA / tick / sum / LIVE`，`0x200000b0` 含首条 RTT 帧，`&g_pinara_rtt_cb` 解析为 `0x200002f0` | `Word32` 首行：`50494E41 00000002 00000003 4C495645`；`Hex16` 首行 ASCII：`ANIP........EVIL`；`Ascii` 视图在 `+0xB0` 读出 `[PINARA-RTT] seq=1 tick=1 sum=3 wave=1`；点击「追加下一页」加载 `0x20000000..0x20000200` 双页；输入 `&g_pinara_rtt_cb` 解析至 `0x200002F0` 且首行 ASCII 为 `SEGGER RTT` |
| `Running` 运行态冻结与本地持久化 | 继续运行后立即置灰冻结，不清空亦不冒充实时值；配置不污染 `.pinara/project.toml` | 点击「继续」进入 `Running` 后 `frame == None` 且 `watch_stale = memory.stale = svd.values_stale = true`；重开工程恢复全部 9 项 Watch 与本地 SVD 选择，`.pinara/project.toml` 字节零改动 |

### 2.2 `D2-04` 真实 Keil `STM32F103xx.svd` 按需展开与 GDB MI 读地址断言

- 加载资产：`E:/Keil_v5/ARM/Packs/Keil/STM32F1xx_DFP/2.4.1/SVD/STM32F103xx.svd`（56 个外设，全文 0 个 `<readAction>` 标签）
- 通过 `Gdb.mi_observer` 直接在真实 `arm-none-eabi-gdb.exe` 标准输入管道捕获每条 `-data-read-memory-bytes <addr> <len>` 指令：

| 操作步骤 | 期望发出 MI 读内存地址 | 真机捕获的精确 MI 读地址与硬件读值 |
| --- | --- | --- |
| 打开 SVD 标签页（未展开外设） | **`0` 条**外设读请求 | `[]`（0 条 MI 读内存指令） |
| 过滤并展开 `RCC`（`0x40021000`） | 仅该外设 10 个安全寄存器 | `[0x40021000, 0x40021004, 0x40021008, 0x4002100c, 0x40021010, 0x40021014, 0x40021018, 0x4002101c, 0x40021020, 0x40021024]`；实测芯片 `RCC.CR = 0x00006F83`（`HSION=1, HSIRDY=1, HSITRIM=0x10, HSICAL=0x6F`）、`RCC.AHBENR = 0x00000014`（`SRAMEN \| FLITFEN`） |
| 过滤并展开 `GPIOA`（`0x40010800`） | 仅 5 个可读寄存器，跳过只写 `BSRR`（`0x40010810`）与 `BRR`（`0x40010814`） | `[0x40010800, 0x40010804, 0x40010808, 0x4001080c, 0x40010818]`（`0x40010810` 与 `0x40010814` 零读取） |
| 过滤并展开 `USART1`（`0x40013800`） | 虽无 `<readAction>`，启发式保护必须跳过 `DR`（`0x40013804`），仅读其余 6 个配置/状态寄存器 | `[0x40013800, 0x40013808, 0x4001380c, 0x40013810, 0x40013814, 0x40013818]`（`DR.read_action == None`、`DR.read_safety() == HeuristicSideEffectGuarded`，**`0x40013804` 零读取**） |
| 单独点击 `USART1->DR`「显式读取」 | 仅单次读取 `0x40013804`（4 B） | `[0x40013804]`（精确 1 次 MI 读取） |

### 2.3 `D2-05` 两类 HardFault 自动解码、运行态零暂停 Live Watch 与双向 RTT

| 场景与构建快照 | 参考期望（`v02-reference-firmware.md`） | 工作台真板实测结果 |
| --- | --- | --- |
| **`HardFaultDivZero`**<br/>`art-1797018658952-2`<br/>SHA-256: `c382a3373145855d46e14440b19334ad943108b2b12fcd9ac78fea287c38a199` | 第 8 拍 `udiv` 除零升级 HardFault：`CFSR=0x02000000 (UFSR.DIVBYZERO)`、`HFSR=0x40000000 (FORCED)`、`EXC_RETURN=0xFFFFFFF9`（`MSP`），`PC=0x080005B6` → `pinara_f103_diag.c:210`，`LR=0x080006E7` → `:298` | 暂停于 `HardFault_Handler` 后自动触发 `InspectFault`：`CFSR=0x02000000`、`HFSR=0x40000000`、`MMFAR`/`BFAR` 均为有效位未置位，`MSP=0x20004F88`，压栈 `R0=0x50494E41`、`R1=0`、`PC=0x080005B6`（反汇编 `udiv\tr3, r2, r3`，与 `g_pinara_fault_snapshot.stacked_pc` 完全一致）、`LR=0x080006E7`（`pinara_diag_on_tick` 第 `298` 行）；点击「跳转触发 PC 源码」编辑器精确定位至 `pinara_f103_diag.c:210` |
| **`HardFaultUdf`**<br/>`art-1797018664187-4`<br/>SHA-256: `8af610d6d06f4b1fdb8f1dadf5f2fd42147bbb164ecbbc53c3c9ac96111c2852` | 第 8 拍 `udf #0` 升级 HardFault：`CFSR=0x00010000 (UFSR.UNDEFINSTR)`、`HFSR=0x40000000 (FORCED)`，`PC=0x080005B6` → `pinara_f103_diag.c:218`，`LR=0x080006C5` → `:302` | 自动解码 `CFSR=0x00010000`、`HFSR=0x40000000`、`MSP=0x20004F90`、压栈 `PC=0x080005B6`（反汇编 `udf\t#0`）→ `pinara_f103_diag.c:218`、压栈 `LR=0x080006C5` → `pinara_f103_diag.c:302`；点击跳转按钮精确定位至 `pinara_f103_diag.c:218` |
| **`LiveWatchRtt` 运行态采样**<br/>`art-1797018669315-6`<br/>SHA-256: `426c84d91fd9303a09bf656d6fe74d3f029333288facf180edf774680c69a03d` | 全速 `Running` 下不暂停 CPU，动态添加全局变量与结构体成员并持续增长 | 先恢复目标至 `Running` 再添加 7 项观察量（含 `g_pinara_live_telemetry.sample_seq` @ `0x20000014`、`triangle_wave` @ `0x20000020`、`phase_bucket` @ `0x20000024`），100 ms 间隔连续采样观测 `g_tick_count: 2088 -> 2272`、`g_last_sum = 6819`、`sample_seq: 2091 -> 2276`，`triangle_wave ∈ 0..=100`，`phase_bucket ∈ 0..=3` |
| **`LiveWatchRtt` 双向 RTT** | 自动定位 `_SEGGER_RTT @ 0x200002F0`，读出首帧与周期帧；下发 `'A'`（`0x41`）收到 `ack rx_total=1 last=0x41` 且不暂停目标 | 自动绑定 `cb = 0x200002F0`（`Channels: up=1, down=1; 0: Terminal 512 0 / 64 0`），连续读出 `[PINARA-RTT] seq=1 tick=1 sum=3 wave=1`、`seq=2 tick=200 sum=600 wave=0`…；从 RTT 输入框发送 `A` 后即时收到 `[PINARA-RTT] ack rx_total=1 last=0x41`，同时 Live Watch 同步观测到 `rtt_rx_bytes = 1`、`rtt_last_rx_byte = 65 (0x00000041)`；**全程 GDB MI 管道指令数为 `0`（零暂停）** |

---

## 3. 默认固件恢复与探针/进程锁释放确认

两条真板测试末尾均通过工作台生产烧录链路切回仓库默认 `Debug` 心跳预设并完成下载与 `Verified OK` 校验：

- `d2_05` 收尾恢复记录：`art-1797018674978-8`（SHA-256 `f54f028868b148f2b70caad321f55b0212f2c053748b5fd6a707726dd042224b`），耗时 `847 ms`，`active_leases = 0`；
- `d2_03_04` 复验恢复记录：`art-1797018772459-4`（SHA-256 `53d73fde7628d7a7897c43df2837a9d2fab58d9a8a5451af3b795951f0c63d6c`），耗时 `959 ms`，`active_leases = 0`；
- 既有 `d04_workbench_inspects_frames` 回归直接附加到恢复后的板上固件一次通过（`pc = 0x080000da`、`sp = 0x20004fc0`、`base = 53400, step = 3, next_val = 53403`）；
- 独立非侵入式 OpenOCD SWD 抽样复核：
  - `stm32f1x.cpu curstate` = **`running`**；
  - `t0`：`0x20000000..0x2000000c` = `0x50494e41 0xad76 0x20862`（`g_tick_count = 44,406`、`g_last_sum = 133,218`）；
  - `t1`（`+150 ms`）：`0x50494e41 0xae8e 0x20baa`（`g_tick_count = 44,686`，150 ms 递增 `+280` 拍，`3 * 44,686 = 134,058`）；
  - 宿主进程检查：`Get-Process` 检索 `openocd|gdb|st-link|STM32_Programmer|pyocd|pinara` 结果为空（**`0` 残留进程，探针与设备锁已完全释放**）。

---

## 4. 精确复现命令

在工作树根目录 PowerShell 执行（使用本工作树独立 `target/` 与 `CARGO_BUILD_JOBS=2`）：

```powershell
$env:CARGO_BUILD_JOBS = "2"
$env:PATH = "E:\Toolchains\Arm GNU Toolchain arm-none-eabi\bin;C:\Users\Administrator\AppData\Local\Microsoft\WinGet\Links;C:\Program Files\CMake\bin;" + $env:PATH

# 1. 离线领域模型、双语文案、MI3 反汇编与 OpenOCD Tcl RPC 协议回归
cargo test --locked -p pinara-core --lib svd
cargo test --locked -p pinara-core --lib fault
cargo test --locked -p pinara-core --test display_language
cargo test --locked -p pinara-engine --lib debug::
cargo test --locked -p pinara-engine --lib debug_inspection_store
cargo test --locked -p pinara-engine --test debug_inspection_protocol
cargo test --locked -p pinara app::debug::tests

# 2. 真板工作台生产链路验收（可重复运行，结束自动刷回默认 Debug 心跳固件并释放探针）
cargo test --locked -p pinara d2_03_04_workbench_f103_watch_memory_and_svd_board -- --ignored --nocapture
cargo test --locked -p pinara d2_05_workbench_f103_hardfault_live_watch_and_rtt_board -- --ignored --nocapture
cargo test --locked -p pinara d04_workbench_inspects_frames -- --ignored --nocapture

# 3. 工程静态检查与格式门禁
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings

# 4. 独立核验板上默认 Debug 心跳固件运行状态与宿主零残留进程
openocd -c "gdb port disabled; tcl port disabled; telnet port disabled" -f interface/stlink.cfg -c "transport select swd" -f target/stm32f1x.cfg -c "init; poll; echo state=[stm32f1x.cpu curstate]; echo sram_t0=[read_memory 0x20000000 32 4]; sleep 150; echo sram_t1=[read_memory 0x20000000 32 4]; shutdown"
```

> 若换用另一路径下的 F103 `.svd` 或 `CMSIS-DAP` 探针，可分别通过 `$env:PINARA_TEST_F103_SVD` 与 `$env:PINARA_TEST_F103_PROFILE = 'stm32f103_md_cmsis_dap'` 覆盖默认值。

---

## 5. 当前验证边界与已知限制

1. **已验证硬件范围**：本报告所有真板数据来自 `STM32F103`（64 KiB Flash / 20 KiB SRAM）+ `ST-LINK/V2` + `Arm GNU GCC 15.3.1` C 工程。`CMSIS-DAP (DAPLink)`、`STM32F4/G4/H7`、Keil `AC5/AC6` `.axf` 产物、`-O2/-Os` 高优化构建下的 `<optimized out>` 真板表现及 C++ 类对象视图仍需在对应硬件/工程任务中专项补测。
2. **物理串口未触碰**：按任务要求，本轮未接外部 USB-UART 物理连线向 `USART1` RX 引脚注入外部电平；`USART1->DR`（`0x40013804`）防误读通过真实 Keil `STM32F103xx.svd` + 真实 `arm-none-eabi-gdb` 标准输入管道逐条 MI 内存读取地址断言完成确定性验证。
3. **SVD 启发式副作用识别边界**：当厂商 `.svd` 未标注 `<readAction>` 时，`HeuristicSideEffectGuarded` 覆盖常见收发数据/FIFO 弹出寄存器（`DR`、`RDR`、`RXDR`、`RXDATA`、`POPR`、`FIFO`、`RXFIFO`、`DFIFO`）与 STM32 `I2C->SR2`；若个别冷门专有外设使用非标准命名的读清零状态寄存器且厂商 SVD 亦未标注 `<readAction>`，展开该外设时仍可能按普通可读寄存器读取。
4. **运行态 Live Watch 表达式范围**：全速 `Running` 状态下无需暂停即可解析全局变量、静态结构体成员与定长数组下标（如 `g_pinara_live_telemetry.triangle_wave`）；含运行时指针解引用（`ptr->field` 或 `*ptr`）的表达式因指针目标地址随运行态内存变化，不支持在 `Running` 态静态绑定。
