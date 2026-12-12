# v0.2 真工具参考固件与四类产物基线验证记录

> 对应章节：`docs/archive/Pinara_Development_Plan_v0.2.md` §3.2、§3.3、§4.2、§5.2、§5.3、§6.4（`D2-03` / `D2-05`）、§7<br>
> 验证日期：2026-12-12  
> 验证平台：Windows 11 x64 MSVC（工作树 `v02/fixtures`）  
> 硬件验证状态：**硬件链路未验证**（本任务按规范仅执行本机离线编译、ELF/AXF 段结构、DWARF 与 Arm GDB/MI3 符号核验，不抢占开发板与探针）。

## 1. 交付的参考工程与文件边界

所有源码与工程描述均基于仓库自有 `fixtures/projects/stm32f103_minimal_c`（STM32F103C8，64 KiB Flash `0x08000000` / 20 KiB SRAM `0x20000000`）独立编写，**零生产 Rust 文件修改，未复制任何专有 SDK、CMSIS-Pack 启动汇编或第三方工程文件，未读取或记录任何许可证/密钥串**：

| 基准类别 | 工程目录与描述文件 | 构建入口 / Target | 产物相对路径（位于 `.gitignore` 忽略的 `build/` 下） |
| --- | --- | --- | --- |
| **1a. GCC CMake ELF**（既有基线） | `fixtures/projects/stm32f103_minimal_c/CMakeLists.txt` | Preset `Debug` | `fixtures/projects/stm32f103_minimal_c/build/Debug/pinara_f103_minimal.elf` |
| **1b. GCC CubeMX 风格 Make ELF**（新增） | `fixtures/projects/stm32f103_makefile_c/Makefile` + `pinara_f103_makefile.ioc` | Goal `all` | `fixtures/projects/stm32f103_makefile_c/build/pinara_f103_makefile.elf`（含 `.hex`/`.bin`/`.map`） |
| **2. Keil AC5 Debug AXF**（新增） | `fixtures/projects/stm32f103_keil_c/pinara_f103_keil.uvprojx` | Target `AC5_Debug`（`<uAC6>0</uAC6>`） | `fixtures/projects/stm32f103_keil_c/build/ac5_debug/pinara_f103_ac5.axf` |
| **3. Keil AC6 Debug AXF**（新增） | `fixtures/projects/stm32f103_keil_c/pinara_f103_keil.uvprojx` | Target `AC6_Debug`（`<uAC6>1</uAC6>`） | `fixtures/projects/stm32f103_keil_c/build/ac6_debug/pinara_f103_ac6.axf` |
| **4. Keil AC6 自定义 `.sct` AXF**（新增） | `fixtures/projects/stm32f103_keil_c/pinara_f103_keil.uvprojx` + `Linker/stm32f103_custom.sct` | Target `AC6_CustomSCT`（`<umfTarg>0</umfTarg>`） | `fixtures/projects/stm32f103_keil_c/build/ac6_custom_sct/pinara_f103_custom_sct.axf` |

> `.gitignore` 补充了 `fixtures/projects/*/DebugConfig/` 与 `fixtures/projects/*/RTE/`，防止其他工作树调用 `UV4.exe -b` 时因 DFP 自动解包 `.dbgconf` 污染 Git 工作区。

## 2. 本机实测工具路径与版本

- `E:\Keil_v5\UV4\UV4.exe`：FileVersion `5.43.1.0`（本机已存在 `E:\Keil_v5\ARM\Packs\Keil\STM32F1xx_DFP\2.4.1`）
- `E:\Keil_v5\ARM\ARM_Compiler_5.06u7\Bin\armcc.exe`：ARM Compiler `V5.06 update 7 (build 960)`（`armlink.exe 5.06.0.97`）
- `E:\Keil_v5\ARM\ARMCLANG\bin\armclang.exe`：Arm Compiler for Embedded `V6.24`（`armlink.exe 6.24.0.21`）
- `E:\Toolchains\mingw64\bin\mingw32-make.exe`：`GNU Make 4.4.1 (x86_64-w64-mingw32)`
- `E:\Toolchains\Arm GNU Toolchain arm-none-eabi\bin\arm-none-eabi-gcc.exe`：`15.3.1 20260627 (15.3.Rel1)`
- `E:\Toolchains\Arm GNU Toolchain arm-none-eabi\bin\arm-none-eabi-gdb.exe`：`16.3.90.20250906-git`（支持 `--interpreter=mi3`）

## 3. 精确复现构建命令

在仓库根目录 PowerShell 执行：

```powershell
# 1a. 既有 CMake + Ninja + Arm GCC 基准
Push-Location fixtures/projects/stm32f103_minimal_c
$env:PATH = "E:\Toolchains\Arm GNU Toolchain arm-none-eabi\bin;C:\Users\Administrator\AppData\Local\Microsoft\WinGet\Links;C:\Program Files\CMake\bin;" + $env:PATH
cmake --preset Debug
cmake --build --preset Debug
Pop-Location

# 1b. CubeMX 风格 GNU Make 基准（同时支持 PATH 注入或带空格 GCC_PATH 显式传参）
Push-Location fixtures/projects/stm32f103_makefile_c
& 'E:\Toolchains\mingw64\bin\mingw32-make.exe' clean
& 'E:\Toolchains\mingw64\bin\mingw32-make.exe' -j2 "GCC_PATH=E:/Toolchains/Arm GNU Toolchain arm-none-eabi/bin"
Pop-Location

# 2 / 3 / 4. Keil UV4 -b 多 Target 构建（AC5 / AC6 / 自定义多加载区 .sct）
$uv4  = 'E:\Keil_v5\UV4\UV4.exe'
$proj = (Resolve-Path 'fixtures/projects/stm32f103_keil_c/pinara_f103_keil.uvprojx').Path
foreach ($item in @(
    @{ Target = 'AC5_Debug';     Sub = 'ac5_debug' },
    @{ Target = 'AC6_Debug';     Sub = 'ac6_debug' },
    @{ Target = 'AC6_CustomSCT'; Sub = 'ac6_custom_sct' }
)) {
    $outDir = Join-Path (Split-Path $proj) "build\$($item.Sub)"
    New-Item -ItemType Directory -Force -Path $outDir | Out-Null
    $log = Join-Path $outDir 'uv4_build.log'
    $p = Start-Process -FilePath $uv4 -ArgumentList @('-b', $proj, '-t', $item.Target, '-j0', '-o', $log) -Wait -PassThru -NoNewWindow
    Write-Host "$($item.Target) exit=$($p.ExitCode)"
}
```

## 4. 四类基准产物对比（`PT_LOAD`、段占用、DWARF 与 GDB 符号）

| 产物 | 文件大小 | DWARF 版本 / 压缩调试段 | `PT_LOAD` 加载段（`VirtAddr` / `PhysAddr` / `FileSiz` / `MemSiz`） | 静态占用对账（Flash LMA / RAM VMA） | `armlink` / `size` 摘要 |
| --- | --- | --- | --- | --- | --- |
| `pinara_f103_minimal.elf`（CMake GCC） | 32,004 B | **DWARF v5**，无压缩段 | `[0]` `0x08000000` / `0x08000000` / `0x13c` / `0x13c` (`R E`)<br/>`[1]` `0x20000000` / `0x0800013c` / `0x004` / `0x00c` (`RW`) | Flash `320 B`（`316 + 4`）<br/>RAM `12 B`（`4 + 8`） | `text=316, data=4, bss=8` |
| `pinara_f103_makefile.elf`（Make GCC） | 31,856 B | **DWARF v5**，无压缩段 | `[0]` `0x08000000` / `0x08000000` / `0x13c` / `0x13c` (`R E`)<br/>`[1]` `0x20000000` / `0x0800013c` / `0x004` / `0x00c` (`RW`) | Flash `320 B`（`316 + 4`）<br/>RAM `12 B`（`4 + 8`） | `text=316, data=4, bss=8` |
| `pinara_f103_ac5.axf`（Keil AC5） | 13,672 B | **DWARF v3**（13 CU），无压缩段 | `[0]` `0x08000000` / `0x08000000` / `0x104` / `0x10c` (`RWE`) | Flash `260 B`（`192 + 64 + 4`）<br/>RAM `12 B`（`4 + 8`） | `Code=192 RO-data=64 RW-data=4 ZI-data=8` |
| `pinara_f103_ac6.axf`（Keil AC6） | 5,112 B | **DWARF v4**（2 CU），无压缩段 | `[0]` `0x08000000` / `0x08000000` / `0x170` / `0x178` (`RWE`) | Flash `368 B`（`300 + 64 + 4`）<br/>RAM `12 B`（`4 + 8`） | `Code=300 RO-data=64 RW-data=4 ZI-data=8` |
| `pinara_f103_custom_sct.axf`（Keil AC6 + 自定义 `.sct`） | 5,980 B | **DWARF v4**（2 CU），无压缩段 | `[0]` `0x08000000` / `0x08000000` / `0x044` / `0x044` (`R`, `ER_FLASH_VEC`)<br/>`[1]` `0x08000400` / `0x08000400` / `0x188` / `0x194` (`RWE`, `ER_FLASH_APP` + 两处 RW 初值) | Flash `460 B`（`68 + 392` = `384 + 68 + 8`）<br/>RAM `20 B`（`RW_IRAM1` `4+8` + `RW_IRAM_FAST` `4+4`） | `Code=384 RO-data=68 RW-data=8 ZI-data=12` |

### 供 `A2-01` / `D2-02` 消费的关键实测发现

1. **`armlink` `.axf` 的 `PT_LOAD` 与 GNU `ld` 结构不同**：
   - GNU `ld` 为 `.data/.bss` 单独生成 `VirtAddr=0x20000000, PhysAddr=0x0800013c` 的第二个 `PT_LOAD`；
   - `armlink` 按 `.sct` 中的 **Load Region (`LR_*`)** 生成 `PT_LOAD`（单加载区 1 个、双加载区 2 个），其 `VirtAddr` 与 `PhysAddr` 均为 Flash 基址（如 `0x08000000`、`0x08000400`），并将 `RW_IRAM*` 的 ROM 初始化镜像直接打包在该 `PT_LOAD` 的 `FileSiz` 尾部；SRAM 运行态地址仅体现在 `SHF_ALLOC` Section Headers（`RW_IRAM1 PROGBITS/NOBITS` @ `0x20000000`、`RW_IRAM_FAST PROGBITS/NOBITS` @ `0x20004000`）。
   - 因此 **`A2-01` 计算 Flash 占用应累加 `PhysAddr` 落在 Flash 区间的 `PT_LOAD.p_filesz`，计算 RAM 占用必须累加 `sh_addr`（VMA）落在 SRAM 区间的 `SHF_ALLOC` Section `sh_size`**（不可仅查 `PT_LOAD.p_vaddr`）。
2. **Arm GDB / MI3 加载 `.axf` 时的非致命告警（`D2-02` 必测边界）**：
   - 执行 `arm-none-eabi-gdb --nx --quiet --interpreter=mi3` 发送 `-file-exec-and-symbols "<path>.axf"` 与 `-break-insert main` 时，五份产物均返回 `1^done`、`2^done,bkpt={...}` 并准确解析向量表首字 `0x20005000`、Thumb 复位入口 `Reset_Handler | 1`、`main`、`pinara_accumulate`、`g_boot_magic`、`g_tick_count`、`g_last_sum`（以及 `AC6_CustomSCT` 中的 `g_sct_banner_word @ 0x08000040`、`g_fast_step_seed @ 0x20004000`、`g_fast_loop_hits @ 0x20004004`）。
   - 加载全部三份 Keil `.axf` 时，GDB 会在 `&"..."` 控制台日志流输出：
     `warning: Loadable section "RW_IRAM1" outside of ELF segments`（自定义 `.sct` 还会额外输出 `"RW_IRAM_FAST"` 同类告警）。MI3 客户端必须将其视为 `&"..."` 非致命提示，以 `^done` 为准。
3. **AC6 默认 DWARF 版本与 AC5 小数据段阈值**：
   - 本机 `UV4 5.43.1.0 + ARMCLANG V6.24` 在开启 `<DebugInformation>1</DebugInformation>` 时（无论是否显式加 `-gdwarf-4`）均产出 **DWARF v4**；
   - AC5 (`armcc`) 默认 `--bss_threshold=8` 会把 `<=8 B` 的零初值全局变量放入 `RW-data` 而非 `ZI-data`，`AC5_Debug` 已显式配置 `--bss_threshold=0` 使 `RW-data=4, ZI-data=8` 与 GCC/AC6 对齐。

## 5. 告警与错误返回码及诊断原文基线（供 `B2-03` / `B2-04` 验收）

两套新工程的 `main.c` 均内置可选编译开关 `PINARA_TRIGGER_WARNING` 与 `PINARA_TRIGGER_ERROR`（仓库默认均不定义，保持干净构建返回码 `0`；其他工作树测试可在临时副本或通过 Make `EXTRA_CFLAGS` 触发）：

| 工具与场景 | 触发方式 | 实测退出码 | 产物行为 | 实测诊断格式原文 |
| --- | --- | --- | --- | --- |
| `UV4.exe -b` 正常构建（AC5 / AC6 / CustomSCT） | 默认工程直接构建 | **`0`** | 生成 `.axf` 与 `.hex` | `".\build\...\*.axf" - 0 Error(s), 0 Warning(s).` |
| `UV4.exe -b` 仅含 Warning（AC5） | 临时副本 `<Define>` 追加 `PINARA_TRIGGER_WARNING` | **`1`** | **正常生成 `.axf`** | `Core\Src\main.c(34): warning:  #177-D: variable "unused_warning_probe"  was declared but never referenced` |
| `UV4.exe -b` 仅含 Warning（AC6） | 临时副本 `<Define>` 追加 `PINARA_TRIGGER_WARNING` | **`1`** | **正常生成 `.axf`** | `Core/Src/main.c(34): warning: unused variable 'unused_warning_probe' [-Wunused-variable]` |
| `UV4.exe -b` 编译报错（AC5） | 临时副本 `<Define>` 追加 `PINARA_TRIGGER_ERROR` | **`2`** | `Target not created.`（不生成 `.axf`） | `Core\Src\main.c(37): error:  #20: identifier "pinara_missing_symbol_for_error_test" is undefined` |
| `UV4.exe -b` 编译报错（AC6） | 临时副本 `<Define>` 追加 `PINARA_TRIGGER_ERROR` | **`2`** | `Target not created.`（不生成 `.axf`） | `Core/Src/main.c(37): error: use of undeclared identifier 'pinara_missing_symbol_for_error_test'` |
| `UV4.exe -b` 链接空间溢出（`armlink`） | 临时副本缩小 `.sct` 执行区至 `0x20` | **`2`** | `Target not created.` | `Error: L6406E: No space in execution regions with .ANY selector matching ...` + `Error: L6407E: Sections of aggregate size 0x184 bytes could not fit into .ANY selector(s).` |
| `UV4.exe -b` 指定不存在的 `-t` Target | `-t NO_SUCH_TARGET` | **`3`** | 不执行编译 | 返回致命错误码 `3` |
| `mingw32-make` 正常 / 仅含 Warning | 默认 / `EXTRA_CFLAGS=-DPINARA_TRIGGER_WARNING` | **`0`** | 生成 `.elf`/`.hex`/`.bin` | `Core/Src/main.c:24:14: warning: unused variable 'unused_warning_probe' [-Wunused-variable]` |
| `mingw32-make` 编译报错 | `EXTRA_CFLAGS=-DPINARA_TRIGGER_ERROR` | **`2`** | 不生成 `.elf` | `Core/Src/main.c:27:5: error: 'pinara_missing_symbol_for_error_test' undeclared (first use in this function)` |

> **`B2-03` 诊断解析注意**：`UV4.exe` 调用 `armclang`（AC6）时默认输出圆括号行号格式 `Core/Src/main.c(34): warning/error: ...`（无列号），而非独立 Clang CLI 的 `path:line:col:` 格式；AC6 诊断解析器须同时兼容 `<path>(<line>):` 与 `<path>:<line>:<col>:`，且空间溢出字节总数位于 `L6407E` 行。

---

## 6. `D2-05` Cortex-M3 HardFault、Live Watch 与自有最小 RTT 验收固件（离线实测）

> **硬件验证状态**：**硬件链路未验证**（当前 STM32F103 开发板与探针由 `devices` 工作树占用；本节全部数据均为本机 `arm-none-eabi-gcc 15.3.1`、`arm-none-eabi-readelf`、`arm-none-eabi-objdump` 与 `arm-none-eabi-gdb 16.3.90 --interpreter=mi3` 离线编译及符号/反汇编实测结果，未执行真板烧录与在板采样）。

### 6.1 工程复用与向后兼容设计

在 `fixtures/projects/stm32f103_minimal_c` 内新增可选诊断模块 `pinara_f103_diag.h` 与 `pinara_f103_diag.c`（全部自有实现，未复制任何外部 RTT 源码，不访问随机非法地址或 Option Bytes / Flash 控制等不可逆寄存器），通过 CMake 缓存变量 `PINARA_F103_DIAG_MODE` 与独立 Preset 启用：

| CMake Preset | `PINARA_F103_DIAG_MODE` | ELF 总大小 | `size` (`text` / `data` / `bss`) | 静态占用（Flash LMA / RAM VMA） | 行为与兼容性说明 |
| --- | --- | --- | --- | --- | --- |
| **`Debug`**（默认首项） | `0`（默认关闭） | 32,344 B | `316` / `4` / `8` | Flash `320 B` / RAM `12 B` | **零行为变更**：不编译 `pinara_f103_diag.c`，向量表槽位 `[3]` 仍为 `Default_Handler`；`main.c` 第 `10..=27` 行行号、第 `21` 行空行、断点地址（`main.c:18 -> 0x080000d2`、`:19 -> 0x080000da`、`:22 -> :23 @ 0x080000ee`、`:26 -> 0x0800010c`）与原基线逐字节一致。 |
| **`Release`** | `0`（默认关闭） | 32,364 B | `316` / `4` / `8` | Flash `320 B` / RAM `12 B` | 既有发布配置保持不变。 |
| **`LiveWatchRtt`** | `1` | 40,144 B | `2104` / `4` / `824` | Flash `2,108 B` / RAM `828 B` | 连续运行不触发异常：每拍更新 `g_pinara_live_telemetry`（含 `0..100` 三角波、8 元环形历史数组与 RTT 计数），第 `1` 拍及每 `200` 拍向自有最小 RTT 上行通道写入 ASCII 遥测帧，并轮询回显下行通道字节。 |
| **`HardFaultDivZero`** | `2` | 40,072 B | `2044` / `4` / `832` | Flash `2,048 B` / RAM `836 B` | 第 `1` 拍置位 `SCB->CCR.DIV_0_TRP`（`0xE000ED14 |= 1<<4`，保持 `USGFAULTENA=0`）并写入预故障 RTT 帧；运行至第 `8` 拍调用 `pinara_fault_trigger_div_zero(0x50494E41U, g_pinara_zero_divisor)` 执行硬件 `udiv` 除零陷阱，确定性升级为 HardFault。 |
| **`HardFaultUdf`** | `3` | 40,004 B | `2004` / `4` / `828` | Flash `2,008 B` / RAM `832 B` | 保持 `USGFAULTENA=0`；运行至第 `8` 拍调用 `pinara_fault_trigger_udf(0x50494E41U)` 执行 ARMv7-M 架构永久未定义指令 `udf #0`（`0xDE00`），确定性升级为 HardFault。 |

### 6.2 离线编译与符号/反汇编复现命令

```powershell
Push-Location fixtures/projects/stm32f103_minimal_c
$env:PATH = "E:\Toolchains\Arm GNU Toolchain arm-none-eabi\bin;C:\Users\Administrator\AppData\Local\Microsoft\WinGet\Links;C:\Program Files\CMake\bin;" + $env:PATH

foreach ($p in @('Debug', 'Release', 'LiveWatchRtt', 'HardFaultDivZero', 'HardFaultUdf')) {
    cmake --preset $p
    cmake --build --preset $p
    arm-none-eabi-size "build\$p\pinara_f103_minimal.elf"
}

# 对照符号表、反汇编行表与 GDB MI3 断点解析
arm-none-eabi-readelf -W -s build\HardFaultDivZero\pinara_f103_minimal.elf
arm-none-eabi-objdump -d -S build\HardFaultDivZero\pinara_f103_minimal.elf
arm-none-eabi-objdump -d -S build\HardFaultUdf\pinara_f103_minimal.elf
Pop-Location
```

### 6.3 关键 SRAM 符号布局与 Fault 指令/行表对照（离线实测值）

三组诊断配置（`LiveWatchRtt` / `HardFaultDivZero` / `HardFaultUdf`）的所有新增全局变量均置于 `.bss`，确保前三个核心 SRAM 地址与默认 `Debug` 完全一致：

| 符号名 | SRAM 地址 | 字节大小 | 用途与离线核验事实 |
| --- | --- | --- | --- |
| `g_boot_magic` | `0x20000000` | `4 B` (`.data`) | 固定初值 `0x50494E41`（`"PINA"`），兼容既有 SWD 存活观测脚本。 |
| `g_tick_count` | `0x20000004` | `4 B` (`.bss`) | 主循环单调递增计数；Fault 配置下在第 `8` 拍触发异常。 |
| `g_last_sum` | `0x20000008` | `4 B` (`.bss`) | `pinara_accumulate` 累加结果（正常启动步进为 `3 * g_tick_count`）。 |
| `g_pinara_live_telemetry` | `0x2000000c` | `84 B` (`.bss`) | `magic=0x4C495645`（`"LIVE"`）、`mode`、`sample_seq`、`last_tick`、`last_sum`、`triangle_wave`（`0..100`）、`phase_bucket`（`0..3`）、`ring_history[8]` 及 RTT 收发/丢弃计数。 |
| `g_pinara_fault_snapshot` | `0x20000060` | `80 B` (`.bss`) | 裸 `HardFault_Handler` 在**不改动 `MSP`/`PSP`/`LR`** 的前提下抓取的完整快照（`magic=0x464C5431`、`hit_count`、`exc_return`、`stacked_sp`、`stacked_r0..xpsr`、`cfsr`、`hfsr`、`dfsr`、`mmfar`、`bfar`、`shcsr`、`icsr`、`ccr`）。 |
| `g_pinara_rtt_up0_buf` | `0x200000b0` | `512 B` (`.bss`) | 自有最小 RTT 上行通道 `0`（`"Terminal"`）环形缓冲区。 |
| `g_pinara_rtt_down0_buf` | `0x200002b0` | `64 B` (`.bss`) | 自有最小 RTT 下行通道 `0`（`"Terminal"`）环形缓冲区。 |
| `g_pinara_rtt_cb` / `_SEGGER_RTT` | `0x200002f0` | `72 B` (`.bss`) | 自有最小 RTT 控制块（导出同址符号别名 `_SEGGER_RTT`）；`tag[16]` 在运行期逐字节原地组装并由 `DMB` 屏障保护首字节写入，`arm-none-eabi-strings -a` 实测 ELF 内静态 `"SEGGER RTT"` 字面量出现次数为 **`0`**，不会干扰 OpenOCD 内存扫描。 |

两套 HardFault 预设在 `arm-none-eabi-objdump -d -S` 与 `arm-none-eabi-gdb --interpreter=mi3` 下的精确地址与行表映射：

| 核对项 | `HardFaultDivZero`（除零陷阱） | `HardFaultUdf`（架构未定义指令） |
| --- | --- | --- |
| 向量表槽位 `[3]`（`*(uint32_t *)0x0800000c`） | `0x08000701`（`HardFault_Handler @ 0x08000700 \| 1`） | `0x080006d9`（`HardFault_Handler @ 0x080006d8 \| 1`） |
| 触发函数入口与断点行 | `pinara_fault_trigger_div_zero` @ `0x080005a8`（断点落于 `:210 @ 0x080005b2`） | `pinara_fault_trigger_udf` @ `0x080005a8`（断点落于 `:217 @ 0x080005b0`） |
| 精确触发指令（**期望压栈 `PC` `sp[6]`**） | **`0x080005b6`**：`udiv r3, r2, r3`（`fbb2 f3f3`）<br/>GDB `info line *0x080005b6` → **`pinara_f103_diag.c:210`** | **`0x080005b6`**：`udf #0`（`de00`）<br/>GDB `info line *0x080005b6` → **`pinara_f103_diag.c:218`** |
| 调用点 `bl` 与**期望压栈 `LR` `sp[5]`** | `bl` @ `0x080006e2` → **`0x080006e7`**（`pinara_f103_diag.c:298`） | `bl` @ `0x080006c0` → **`0x080006c5`**（`pinara_f103_diag.c:302`） |
| `HardFault_Handler` 自旋点（`nop; b.n`） | **`0x08000766..0x08000768`** → **`pinara_f103_diag.c:313`**（不使用 `bkpt`，无调试器连接时不触发 Cortex-M3 Lockup） | **`0x0800073e..0x08000740`** → **`pinara_f103_diag.c:313`** |
| 期望在板 `SCB` 故障状态寄存器 | `CFSR (0xE000ED28) = 0x02000000`（`UFSR.DIVBYZERO`）<br/>`HFSR (0xE000ED2C) = 0x40000000`（`HFSR.FORCED`）<br/>`MMARVALID = 0`、`BFARVALID = 0`、`EXC_RETURN = 0xFFFFFFF9` | `CFSR (0xE000ED28) = 0x00010000`（`UFSR.UNDEFINSTR`）<br/>`HFSR (0xE000ED2C) = 0x40000000`（`HFSR.FORCED`）<br/>`MMARVALID = 0`、`BFARVALID = 0`、`EXC_RETURN = 0xFFFFFFF9` |

---

## 7. 后续从 Pinara 工作台执行在板验收的步骤与期望（待硬件释放后执行）

当 `devices` 工作树释放 STM32F103 开发板与探针（`ST-LINK/V2` 或 `CMSIS-DAP`）后，在 Pinara 工作台打开 `fixtures/projects/stm32f103_minimal_c` 并信任工程，依次按下列步骤完成真板签收：

1. **`D2-05` HardFault 自动解码验收（预设 `HardFaultDivZero` 与 `HardFaultUdf`）**：
   - 在工作台 CMake 预设下拉框切换至 `HardFaultDivZero`，点击「调试」（下载校验并停在 `main`）：
     - **期望 1（故障前停点）**：稳定停在 `main.c:23`，此时 `g_tick_count == 0`，尚未进入异常；
     - **期望 2（运行触发与异常回溯）**：点击「继续」后约 4 ms（8 个主循环拍）即进入 `HardFault_Handler`，点击「暂停」（或预先在 `HardFault_Handler` 设断点；亦可先点「烧录运行」再点「附加并暂停」验证无调试器启动后的事后挂载）：
       - 停点落于 `HardFault_Handler`（`pinara_f103_diag.c:313`），`$lr == 0xFFFFFFF9`，`$sp == $msp` 直接指向 32 字节硬件异常压栈帧；
       - Fault 解码面板显示 **`HFSR = 0x40000000 (FORCED)`**、**`CFSR = 0x02000000 (UFSR.DIVBYZERO)`**，`MMFAR`/`BFAR` 标注为未锁存有效地址，压栈 `PC = 0x080005b6`、压栈 `LR = 0x080006e7`，点击触发位置直接跳转至 `pinara_f103_diag.c:210`（`uint32_t quotient = dividend / divisor;`）；
       - 调用栈完整回溯：`#0 HardFault_Handler` → `#1 <signal handler called>` → `#2 pinara_fault_trigger_div_zero (dividend=1346981441, divisor=0)` → `#3 pinara_diag_on_tick (tick=8, sum=24)` → `#4 main () at main.c:28`；
       - 对照 `g_pinara_fault_snapshot`：`magic == 0x464C5431`、`hit_count == 1`、`stacked_pc == 0x080005b6`、`cfsr == 0x02000000`、`hfsr == 0x40000000`。
   - 切换预设至 `HardFaultUdf` 重复上述步骤：期望 Fault 解码为 **`CFSR = 0x00010000 (UFSR.UNDEFINSTR)`**、**`HFSR = 0x40000000 (FORCED)`**，压栈 `PC = 0x080005b6` 跳转至 `pinara_f103_diag.c:218`（`__asm__ volatile("udf #0");`），压栈 `LR = 0x080006c5`。

2. **`D2-03` 持久 Watch 观察窗验收（预设 `LiveWatchRtt`）**：
   - 切换预设至 `LiveWatchRtt` 并启动调试停在 `main`，在 Watch 面板添加：`g_boot_magic`、`g_tick_count`、`g_last_sum`、`g_pinara_live_telemetry.triangle_wave`、`g_pinara_live_telemetry.ring_history`、`g_pinara_rtt_cb.up[0].write_offset`。
   - 在 `main.c:28` 设断点并多次点击「继续」：
     - **期望**：每次停点 `g_tick_count` 递增 `1`、`g_last_sum` 递增 `3` 并触发变化高亮；展开 `ring_history` 可见最近 8 次累加值；第 1 拍后 `g_pinara_rtt_cb.up[0].write_offset` 变为非零（首帧已写入）；点击「继续」进入 `Running` 或断开会话后，旧数值立即置灰/冻结，重启工作台后 Watch 表达式列表保持不丢失。

3. **`D2-03` 停点 Memory 十六进制查看器验收（预设 `LiveWatchRtt` 或 `HardFaultDivZero`）**：
   - 在停点状态下分别定位以下地址/表达式：
     - `0x20000000`（或 `&g_boot_magic`）：32-bit Word 视图首字为 `0x50494E41`（ASCII 预览 `"ANIP"`），`0x20000004` 为 `g_tick_count`，`0x20000008` 为 `g_last_sum`，`0x2000000c` 为 `0x4C495645`（`g_pinara_live_telemetry.magic`）；
     - `&g_pinara_rtt_cb`（`0x200002f0`）：ASCII 预览前 10 字节为 `"SEGGER RTT"` 及尾部 `0x00` 填充，偏移 `+0x10`/`+0x14` 分别为 `1`（1 上行 / 1 下行通道）；
     - `0x200000b0`（`g_pinara_rtt_cb.up[0].buffer`）：ASCII 预览可直接看到 `"[PINARA-RTT] seq=1 tick=1 sum=3 wave=1\r\n..."`（或 Fault 预设下的 `"[PINARA-RTT] mode=hardfault_div0 trigger_tick=8\r\n"`）；
     - `0x08000000`：首字为初始栈顶 `0x20005000`，偏移 `+0x0c` 为 `HardFault_Handler | 1`。

4. **`D2-05` 运行态全局变量采样（Live Watch）验收（预设 `LiveWatchRtt`）**：
   - 保持目标处于全速 `Running` 状态（不设断点），将 `g_tick_count`、`g_last_sum`、`g_pinara_live_telemetry.sample_seq`、`g_pinara_live_telemetry.triangle_wave`、`g_pinara_live_telemetry.phase_bucket` 加入 Live Watch：
     - **期望**：MCU 不暂停（无伪造 `*stopped` 事件），`g_tick_count` 与 `sample_seq` 以约 2 kHz（8 MHz HSI 下）持续增长，`g_last_sum` 始终等于 `3 * g_tick_count`，`triangle_wave` 在 `0..=100` 区间平滑往复，`phase_bucket` 按 `0 -> 1 -> 2 -> 3` 周期轮转。

5. **`D2-05` RTT 双向通道验收（预设 `LiveWatchRtt`）**：
   - 在 `LiveWatchRtt` 全速运行态开启工作台 RTT 面板（按符号 `g_pinara_rtt_cb` / `_SEGGER_RTT` 直连 `0x200002f0`，或配置 SRAM 扫描区间 `0x20000000` 长度 `0x5000`）：
     - **期望 1（上行连续流）**：立即读出缓存的首帧 `[PINARA-RTT] seq=1 tick=1 sum=3 wave=1`，随后以约 10 Hz（每 `200` 拍一帧）持续打印 `[PINARA-RTT] seq=<N> tick=<200*k> sum=<600*k> wave=<W>`，宿主持续排空期间 `g_pinara_live_telemetry.rtt_bytes_dropped` 不再增长；
     - **期望 2（下行发送与目标回显）**：从 RTT 输入框发送测试字符（如 `A` / `0x41`），目标消费 `down[0]` 后 `g_pinara_live_telemetry.rtt_rx_bytes` 递增、`rtt_last_rx_byte == 0x41`，并在上行流即时输出 `[PINARA-RTT] ack rx_total=1 last=0x41`。
