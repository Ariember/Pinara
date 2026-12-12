# Pinara v0.2 Windows 集成验收

2026-12-12，Windows x64 MSVC，Rust 1.100.1。开发工作树独立使用各自的 `target`。工作台板卡测试使用临时工程副本。测试板为 STM32F103 中容量型号，64 KiB Flash、20 KiB SRAM，使用独立 ST-LINK/V2 和 SWD。

代码提交 `8a95f6b` 的 Windows 构建、格式、全目标 Clippy 和工作区默认测试通过，493 项通过、0 失败、27 项默认忽略。开发期间另行跑通 16 个不同的真板用例，包括 15 个工作台用例和 1 个设备引擎用例。跨工程组在最终测试程序上复测 7/7 通过。

## 构建与设备

| 入口 | 实测内容 |
| --- | --- |
| CMake + Arm GCC | 拒绝未信任工作区的设备动作，信任并选择芯片后从顶栏构建、烧录和调试。故意引入编译错误后，原 Flash 内容保持不变，心跳继续运行。 |
| CubeMX 风格 Makefile + GNU Make | 从 `.ioc` 识别芯片，构建 ELF、烧录、验证编译失败时不写板，再次构建并停在 `main`。 |
| Keil UV4 | 使用 AC5、AC6 和 AC6 自定义 `.sct` 三个目标。检查警告退出码 1、编译失败拦截、跨固件调试、断点、调用栈和局部变量。 |
| 分散加载 | OpenOCD 按 ELF 的 `PT_LOAD` 段写入并验证，GDB 从同一快照读符号。切换固件后从 Flash 逐段读回比对，覆盖 AC5/AC6 的末尾 4 字节以及双段 `.sct` 的末尾 8 字节。 |

没有芯片配置或可识别 `.ioc` 的工程首次需要选择板卡。CMake 与 Keil 用例在缺少板卡配置时选择 `stm32f103_md_stlink`。探针类型和精确序列号可独立于共享工程配置保存在 `.pinara/local.toml`。多探针确认、取消、序列号大小写和 pyOCD 路由通过测试替身覆盖。

UV4 的增量构建可能漏掉同一秒内的修改。若 AXF 未更新，构建器检查目标中启用的 C、C++、汇编、对象、库文件及分散加载脚本。发现比旧 AXF 更新的输入时拒绝捕获快照，需重新构建。该检查不遍历传递包含的头文件。

## 调试与回读

- 引擎用例在 F103 上烧录三个 `PT_LOAD` 段，在第二个代码段的 `pinara_seg2_accumulate` 停住，并验证了独立 BIN 与 ELF 符号配对。STM32CubeProgrammer CLI 2.21.0 读取到 `0x410` 和 64 KiB，烧录、校验和复位成功。
- 工作台真板用例覆盖启动、附加、源码断点、单步、栈帧、局部变量、异常断开后重新附加。两次停点读到的 `g_tick_count` 从 1 变成 2，`g_last_sum` 从 0 变成 3，与 SRAM 读回一致。
- 本机 Keil STM32F1xx_DFP 2.4.1 的 SVD 用于 RCC、GPIOA 和 USART1 按需读取。USART1 自动读取避开了数据寄存器。
- 除零时 CFSR 为 `0x02000000`，定位到 `udiv` 第 210 行。未定义指令时为 `0x00010000`，定位到 `udf` 第 218 行。运行态 Live Watch 和双向 RTT 均已实测。
- 连续启动和结束调试 20 次，耗时 93.53 秒。每次停住后校验固件、读取栈帧和局部变量，恢复运行后断开，检查过期值、设备锁及残留子进程，20 次均通过。

## 复现命令

从仓库根目录运行。工具路径为验收机路径。Windows 并发启动大量测试进程时，界面交互和工具探测曾超时，复测将 Rust 测试并发数设为 2。

```powershell
$env:CARGO_TARGET_DIR = "$PWD\target"
$env:CARGO_BUILD_JOBS = '7'
$env:RUST_TEST_THREADS = '2'
cargo build --locked -p pinara
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

启动工作台可运行 `cargo run --locked -p pinara`。

以下操作会覆盖测试板固件。先退出 Pinara 和其他调试器，保证只有一块可覆盖的 F103 和一支 ST-LINK。各工作台用例在独立进程中串行运行。最后一项写入仓库默认 Debug 心跳固件，不会恢复板上原有用户程序。

```powershell
$env:PINARA_TEST_UV4 = 'E:/Keil_v5/UV4/UV4.exe'
$env:PINARA_TEST_MAKE = 'E:/Toolchains/mingw64/bin/mingw32-make.exe'
cargo test --locked -p pinara-engine --test v02_devices hw_v02_end_to_end_multiseg_separate_bin_usb_dedup_and_cube_readonly -- --ignored --nocapture --test-threads=1
$failed = $LASTEXITCODE
foreach ($filter in @(
    'v02_board_01', 'v02_board_02', 'v02_board_03',
    'v02_board_04', 'v02_board_05', 'v02_board_06',
    'd2_03_04_workbench_f103_watch_memory_and_svd_board',
    'd2_05_workbench_f103_hardfault_live_watch_and_rtt_board',
    'd03_workbench_source_controls', 'd02_workbench_launch_attach_and_stop',
    'd04_workbench_inspects_frames', 'd05_workbench_rebuild_disconnect_and_reattach',
    'f02_workbench_flash_stm32f103',
    'v02_f103_twenty_debug_sessions', 'v02_board_07'
)) {
    cargo test --locked -p pinara $filter -- --ignored --nocapture --test-threads=1
    if ($LASTEXITCODE) { $failed++ }
    if (Get-Process openocd,arm-none-eabi-gdb -ErrorAction SilentlyContinue) { throw '调试进程未退出' }
}
if ($failed) { throw '有真板用例未通过' }
```

工作台测试也可直接使用 Cargo 刚生成的同一测试程序。本轮最后一组跨工程复测在上面相同的工具环境中串行执行，实际测试路径随 Cargo 构建变化。

```powershell
foreach ($filter in 'v02_board_01','v02_board_02','v02_board_03','v02_board_04','v02_board_05','v02_board_06','v02_board_07') {
    & './target/debug/build/pinara/12b7f2bb62228fe7/out/pinara-12b7f2bb62228fe7.exe' $filter --ignored --nocapture --test-threads=1
}
```

最后独立核对心跳。两次读回的首字均为 `0x50494e41`，计数器从 `0x8076` 增到 `0x8159`，累加值从 `0x18162` 增到 `0x1840b`，与默认步长 3 一致。退出后未发现残留设备进程。

```powershell
openocd -c 'gdb port disabled; tcl port disabled; telnet port disabled' -f interface/stlink.cfg -c 'transport select swd' -f target/stm32f1x.cfg -c 'init; poll; echo "PINARA_SRAM:[read_memory 0x20000000 32 3]"; sleep 120; echo "PINARA_SRAM:[read_memory 0x20000000 32 3]"; shutdown'
Get-Process openocd,arm-none-eabi-gdb,STM32_Programmer_CLI,pyocd -ErrorAction SilentlyContinue
```

## 未覆盖范围

- **硬件链路未验证**的组合包括同板物理换插 CMSIS-DAP、其他 MCU、pyOCD 配合 DFP 下载、外部存储器加载器和 USB-UART 30 分钟收发。本轮未执行整片擦除、解除读保护或修改驱动。
- 仓库示例覆盖真实编译器和调试器。完整 CubeMX HAL 工程的无全局 PATH 验收、在 CubeMX 界面新开 UART/TIM 后生成、真实桌面 F8 跳转和慢速 Keil 工程的派生 Ninja 板上对照仍需单独验收。
- [v0.2 方案第 7 节](../Pinara_Development_Plan_v0.2.md)中的双探针发布条件尚未全部满足。
