# D-01 GDB/MI3 解析与命令关联

2026-12-11 在 Windows x64 MSVC、Arm GDB 16.3.90.20250906-git、xPack OpenOCD 0.12.0-7、ST-LINK/V2 与 STM32F103 中容量板上验证。

## 协议接口

- `pinara_engine::debug::gdb_mi::MiDecoder` 接收 GDB stdout 字节块。它按行产生结果、异步、流或提示符记录，保留嵌套字段顺序、重复键和 C 字符串解码后的字节。单条记录上限为 1 MiB，值最多嵌套 64 层。格式错误带行内字节偏移。stderr 由进程调用方单独接收。
- 每个 GDB 进程创建一份 `MiCommands`。`issue` 生成带 token 的命令行与等待句柄，`route` 将带匹配 token 的结果交给对应请求。调用方检查结果的 `class` 和字段以处理 `^error`。运行与停止事件、未匹配的结果以及流记录独立交付。[GDB/MI 输出语法](https://sourceware.org/gdb/current/onlinedocs/gdb.html/GDB_002fMI-Output-Syntax.html)
- 会话驱动在定时器到期时调用 `expire`，断线或进程退出时分别调用 `disconnected` 或 `process_exited`。取消和超时后的迟到响应可供诊断。D-02 将负责产品中的会话生命周期与设备状态。

## 真板验证

使用 F-02 实际烧录的 ELF 快照，SHA-256 为 `7c069b3a2a74eae9d284b586b2576430d1d860192df791a606f7864779dc5bbd`。用例启动仅监听 loopback 的 OpenOCD，启用 MI 异步模式，附加并暂停目标，比较 Flash 的 `.text` 与快照，设置硬件断点。

| 检查 | 观测 |
| --- | --- |
| 命令与异步事件 | `7^running` 确认继续命令，随后收到独立的 `*running` 和 `*stopped,reason="breakpoint-hit"` |
| 断点与栈 | `0x080000d2`，`pinara_accumulate`（main.c 第 18 行），调用方为 `main`（第 26 行） |
| 变量与错误 | 记录中的参数为 `base=187191`、`step=3`。读取 `g_boot_magic` 得到 `0x50494e41`。不存在的符号得到 `11^error`，后续命令仍能完成 |
| 分离 | 移除硬件断点后分离，GDB 和 OpenOCD 均正常退出。最终通过 SWD 间隔 120 ms 读取 SRAM，`g_tick_count` 从 `0x9d59d` 增至 `0x9d691` |

**SRAM 工作区。** OpenOCD 的 `stm32f1x.cfg` 默认在 `0x20000000` 使用未备份的工作区。首次执行 `compare-sections .text` 后，原有魔数被覆盖为 `0x20004602`。已复位板卡，基准固件重新初始化 SRAM。用例现会在连接前设置 `stm32f1x.cpu configure -work-area-backup 1`，并断言比较前与断点处的魔数一致。本轮未重新写入 Flash。

离线测试按 7 字节分片回放真实 stdout。仓库副本将临时源码目录统一为 `C:/fixture/project`，规范化了行尾和提示符尾部空格，保留记录顺序、token、转义、地址与变量值。[真机会话记录](../../fixtures/protocol/gdb_mi/stm32f103.mi)

## 命令与结果

在仓库根目录运行。硬件用例默认忽略，显式运行时会短暂暂停板卡。下列路径对应本次 F-02 的临时快照，其他机器需指定实际烧录的 F103 基准 ELF。

```powershell
cargo test --locked -p pinara-engine --test gdb_mi
$env:PINARA_D01_ELF = Join-Path $env:TEMP 'pinara-ui-f02-2200-1796954377048219800/artifacts/elf/7c069b3a2a74eae9d284b586b2576430d1d860192df791a606f7864779dc5bbd.elf'
cargo test --locked -p pinara-engine --test gdb_mi --test gdb_mi_board -- --include-ignored --nocapture
cargo fmt --all -- --check
cargo clippy --locked -p pinara-engine --all-targets -- -D warnings
cargo check --workspace --all-targets --locked
```

离线回归 5/5、真板用例 1/1、格式、Clippy 和工作区编译检查均通过。取消、超时、断线和进程退出清理在协议层回归覆盖。物理拔线与桌面调试会话待 D-02 验证。
