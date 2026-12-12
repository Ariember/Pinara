# D-02 调试会话验收

2026-12-11，Windows x64 MSVC，STM32F103 中容量板（64 KiB Flash / 20 KiB SRAM），ST-LINK/V2 V2J46S7，SWD。使用 Arm GDB 16.3.90.20250906-git 和 xPack OpenOCD 0.12.0-7。

## 工作台操作

信任工程，选择板卡配置 `stm32f103_md_stlink`，构建当前 Preset 和目标。打开工具栏的「源码调试」或底部「调试」页。面板显示目标与 ELF 快照。快照需要内嵌 DWARF，运行期间固定引用该快照，并与烧录共用探针锁。

- **下载并启动调试**会复位暂停、下载、独立校验并再次复位暂停。默认在 `main` 停下，入口由工程的 `[debug].stop_at` 决定。设置了入口但找不到符号时，面板会说明目标仍在复位后暂停位置。
- **附加并暂停**加载选定快照的符号并暂停目标，保留现有 Flash 和运行上下文。面板明确提示符号与当前固件的匹配情况未知。
- **停止**可选择「继续运行并断开」或「保持暂停并断开」。工作台关闭时默认请求恢复运行，等待后端清理。异常退出时显示目标状态未知。

## STM32F103 会话记录

引擎用例采用 F-02 的 `art-1796954379313-1`，ELF SHA-256 为 `7c069b3a2a74eae9d284b586b2576430d1d860192df791a606f7864779dc5bbd`。每个正常会话均观察到 `Stopping → Idle`，会话中尝试取得烧录锁被拒绝，结束后无活动租约。

| 操作 | 引擎观测 | 独立 SWD 观测 |
| --- | --- | --- |
| 附加，保持暂停并断开 | `Preparing → Connecting → Halted` | `halted`，间隔 150 ms 的心跳为 189020 → 189020 |
| 下载，停在入口，继续运行并断开 | `Programming → Verifying → Verified → Running → Halted` | `running`，391 → 661 |
| 下载并运行，保持暂停并断开 | `Programming → Verifying → Verified → Running` | `halted`，2 → 2 |
| 使用缺失入口 `pinara_absent_entry` | `Verified → EntryUnavailable`，随后正常恢复运行并断开 | 后续 16 次附加与分离均成功 |
| 终止当前测试进程拥有的 OpenOCD | `Halted → Disconnected → Stopping → Idle`，返回「OpenOCD 已退出」 | 随后重新附加并恢复运行，15149 → 15420 |

故障注入前连续完成 20 次正常会话。SWD 观测使用另一个禁用服务端口的 OpenOCD，在 `init; poll` 后读取 MCU 状态、`g_boot_magic`（`0x20000000`）与 `g_tick_count`（`0x20000004`）。四组观测都读到 `0x50494e41`。调试服务在初始化前启用 SRAM 工作区备份。

另用相同 GDB/OpenOCD 的 `monitor verify_image` 对同一 ELF 加 4 字节偏移进行只读反查，GDB 返回 `^error,msg="Protocol error with Rcmd: 01."`。去掉偏移后返回 `^done`。引擎分别检查 `-target-download` 与 `verify_image` 的 MI 结果，使用后者确认 Flash 内容校验。下载中实测收到 `5+download,{section=".isr_vector",section-size="64",total-size="22397"}`，这条状态记录已纳入离线解析回归。

## 桌面入口与检查结果

GPUI 窗口测试从工具栏打开调试页，点击「下载并启动调试」，验证面板保留校验通过标记并停在入口。随后依次点击保持暂停并断开、附加并暂停、继续运行并断开。再次附加后触发窗口关闭，窗口等待分离完成，探针锁释放。

桌面测试构建的快照为 `art-1796959106043-1`（SHA-256 `2b9edadb9416bb85d5d5f66bd21f0c791392202b071da03ab0a837ff8a44f056`）。关窗后独立 SWD 连接读到 `running`。使用上面的 F-02 原始快照执行 `verify_image` 返回 0。恢复运行后心跳从 `0x7958` 增至 `0x7a6b`。

引擎与桌面真板用例各通过 1 项。格式与工作区 Clippy 通过。工作区默认并行运行时，R-02 工具设置用例一次等待异步 UI 超时。串行重跑全部完成，278 项通过，6 项默认忽略。

## 复现

在仓库根目录运行。硬件测试默认忽略，显式运行会暂停目标或写入 F103 基准固件。环境变量指向基准工程的 `BuildArtifact` JSON 记录，这里给出本机实际路径。

~~~powershell
$env:PINARA_D02_ARTIFACT = Join-Path $env:TEMP 'pinara-ui-f02-2200-1796954377048219800/artifacts/records/art-1796954379313-1.json'
cargo test --locked -p pinara-engine --test debug_session -- --ignored --nocapture
cargo test --locked -p pinara d02_workbench_launch_attach_and_stop -- --ignored --nocapture
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked -- --test-threads=1
~~~

探针在验证期间保持物理连接。USB 拔线与其他板卡组合仍待实测。下一项 D-03 为用户断点、继续、暂停与步进。
