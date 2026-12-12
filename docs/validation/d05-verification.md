# D-05 调试断线、重建与源码变化

2026-12-11，Windows x64 MSVC。沿用 D-04 的 STM32F103 中容量板、ST-LINK/V2 V2J46S7、950 kHz SWD 和 Arm 工具链。板上运行 `stm32f103_minimal_c` 基准固件。

## 工作台行为

调试页显示会话所用的 ELF 快照 ID、SHA-256 和校验状态。工作区内的 C/C++ 源码与头文件、汇编、链接脚本和常用 CMake 输入有改动时，提示文件名和源码行映射风险。提示依据编辑器和文件监听的观测，范围包括未打开文件的变更，排除当前构建目录。它不能证明所有构建输入的内容一致。

会话中重建成功后，构建结果提示当前会话继续使用原快照，调试页同时显示新快照 ID。要使用新符号，结束会话后重新启动或附加。单独重建只更新本机产物，板上固件仍需通过下载并校验更新。

遇到异常断线，工作台显示目标状态未知和后端原因，清除源码停点、栈帧、局部变量、寄存器、表达式结果及断点绑定。源码断点意图保留，重新连接时交给新会话绑定。

## 真板观测

| 操作 | 结果 |
| --- | --- |
| 构建后从外部修改未打开的 `startup_stm32f103.c` | 调试页所用的源码提示指向该文件，允许用已有快照附加 |
| 暂停时在编辑器中将 `g_boot_magic` 改名为 `g_d05_magic`，触发构建 | 未保存编辑被识别。构建保存源码并生成新快照，新快照的源码提示清除，旧快照的提示保留 |
| 在原会话读取两次表达式 | 原符号仍为 `1346981441`（`0x50494e41`），新符号求值失败 |
| 终止测试进程拥有的 GDB | 工作台报告「GDB 协议流已关闭」并保持断开状态，清空停点数据，释放探针锁 |
| 重新附加 | 会话使用新快照，读取新符号得到同一魔数，旧符号求值失败。附加保留固件匹配情况未知的提示 |
| 继续运行并断开，独立使用 OpenOCD 观察 | 目标为 `running`，在 150 ms 内，心跳从 `0x5808cc` 增至 `0x5809e5` |

| 会话符号 | 快照 ID | ELF SHA-256 |
| --- | --- | --- |
| 首次附加 | `art-1796963928515-1` | `629a64e383677e80642dcf86d4affde1df6ff1d0a017ee16dae662650305d841` |
| 重建后重新附加 | `art-1796963930310-3` | `8b5e391b0ff6f240c146ac4f2101470ba45db3b2a2bacaf0c4de06cb3127efb2` |

## 复现

Windows 工作区串行测试通过 284 项，失败 0 项，默认忽略 10 项。D-05 真板用例另行显式运行通过。离线回归覆盖 OpenOCD 输出 USB 设备丢失后进程仍在运行，以及 MI 命令等待期间目标退出但协议流仍开放。全目标 Clippy、格式检查与桌面构建通过。独立构建打开基准源码的原生窗口（HWND `2623872`），收到 `WM_CLOSE` 后退出码为 0。

在仓库根目录用 PowerShell 执行。真板用例使用临时工程副本、暂停已运行基准固件的板卡，结束时恢复运行。整个用例使用附加模式。

~~~powershell
cargo test --locked -p pinara d05_workbench_rebuild_disconnect_and_reattach -- --ignored --nocapture
cargo test --workspace --locked -- --test-threads=1
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo fmt --all -- --check
cargo build --locked -p pinara --target-dir target/d05 --config 'build.build-dir="target"'
~~~

独立读取基准固件的运行状态与心跳使用以下命令。

~~~powershell
openocd -c 'gdb port disabled; tcl port disabled; telnet port disabled' -f interface/stlink.cfg -c 'transport select swd' -f target/stm32f1x.cfg -c 'init; poll; echo [stm32f1x.cpu curstate]; echo [read_memory 0x20000004 32 1]; sleep 150; echo [read_memory 0x20000004 32 1]; shutdown'
~~~

本轮 USB 探针保持连接。物理拔插时实际驱动产生的日志、断线检测耗时和重新枚举后的附加仍待实测。调试路线的下一项为 V2-01 稳定性与性能报告。
