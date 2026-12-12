# F-02 桌面烧录与真板校验

2026-12-11，Windows x64 MSVC。工作台通过现有构建管线生成 ELF 快照，使用 F-01 的设备锁、OpenOCD 烧录管线和记录存储。

## 使用

1. 打开 `fixtures/projects/stm32f103_minimal_c`，信任工程，选择 Debug 预设并按 Ctrl+Shift+B 构建。
2. 点击顶部「烧录与校验」，在底部「烧录」面板选择 STM32F103 中容量 + ST-LINK/V2。选择更新当前项目配置，可从 CMake 面板保存到 `.pinara/project.toml`。
3. 核对目标、预设和产物 ID，点击「烧录并校验」。面板显示当前阶段、OpenOCD 输出，并可取消。默认执行写入、校验和复位；项目的 `flash.verify` 和 `flash.run_after_flash` 可改变这些选项。
4. 再次打开工程，面板显示该工程最近一次操作的结果、产物 ID、SHA-256 与日志。重新烧录前需在当前会话构建匹配的目标。

## 实机结果

- GPUI 测试点击了实际工具栏和烧录按钮。ST-LINK/V2 通过 SWD 连到芯片 `0x00006410`，探测到 64 KiB Flash 和 3.212 V。烧录管线耗时 841 ms，日志依次包含 `Programming Finished`、`Verified OK` 和 `Resetting Target`。
- 记录 `flash-1796954379517-2-1` 关联构建产物 `art-1796954379313-1`。ELF SHA-256 为 `7c069b3a2a74eae9d284b586b2576430d1d860192df791a606f7864779dc5bbd`。写入、校验和复位三项均成功，重开工程后读回了同一记录。
- 根据本次 ELF 的符号地址，通过 SWD 两次读取 SRAM。间隔 120 ms，`g_boot_magic` 均为 `0x50494e41`，`g_tick_count` 从 `0x16ec1` 增至 `0x16f9b`，`g_last_sum` 从 `0x44c43` 增至 `0x44ed1`。
- Windows 原生 Debug 程序创建了工作台窗口，并响应关闭消息。烧录按钮的交互验证在 GPUI 测试窗口完成。
- 格式检查、桌面端构建和 Clippy 均通过。工作区默认并行运行时，两项工具设置与快速安装 UI 测试等待超时；全工作区串行复验为 272 项通过、0 项失败、3 项默认忽略。上述 F-02 真板用例另行显式运行，1/1 通过。

## 复现命令

在仓库根目录执行。带 `--ignored` 的 F-02 用例会将基准固件写入连接的 STM32F103 并复位；常规回归默认跳过它。

```powershell
cargo test --locked -p pinara f02_workbench_flash_stm32f103 -- --ignored --nocapture
cargo build --locked -p pinara
cargo clippy --locked -p pinara --all-targets -- -D warnings
cargo fmt --all -- --check
cargo test --workspace --locked -- --test-threads=1
```

本次 ELF 的三个变量相邻，从 `0x20000000` 起按上述顺序排列。可按每次构建的实际符号地址复核。

```powershell
openocd -f interface/stlink.cfg -c 'transport select swd' -f target/stm32f1x.cfg -c 'gdb port disabled' -c 'tcl port disabled' -c 'telnet port disabled' -c init -c 'mdw 0x20000000 3' -c 'sleep 120' -c 'mdw 0x20000000 3' -c shutdown
```

## 范围

本轮实机覆盖单个 ST-LINK/V2、STM32F103 中容量板和默认校验/复位选项。写入期间手动取消及实验板型未实机测试。Micro-USB 线接上后，Windows 串口 API 和 PnP Ports 类均未枚举出 COM 口，S-01 收发待验证。下一项可在当前 SWD 连接上推进 D-01 的 GDB/MI3 解析与命令关联。
