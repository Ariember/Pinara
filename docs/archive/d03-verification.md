# D-03 源码断点与运行控制

2026-12-11，Windows x64 MSVC，STM32F103 中容量板（64 KiB Flash、20 KiB SRAM），ST-LINK/V2 V2J46S7，SWD。沿用 D-02 的 xPack OpenOCD 0.12.0-7 和 Arm GDB 16.3.90.20250906-git。固件为 `fixtures/projects/stm32f103_minimal_c` 的 Debug 构建（C，`-O0 -g3`）。

## 工作台操作

在工作区源码中点击行号旁的断点图标栏，或将光标放到目标行按 F9。编辑器右键菜单和底部「调试」页也提供「切换当前行断点」。会话开始前可设置断点，启动或附加后按本次 ELF 重新绑定。会话中先暂停，再添加、移除、启用或禁用断点。

调试页显示请求的文件和行、GDB 绑定的实际文件和行，以及失败时的后端原因。运行期间清除当前停点标记。暂停后按 GDB 的停止记录显示位置，在工作区内打开对应源码并定位。断点保存在当前工作区的内存中，结束会话后保留，切换工作区或退出应用后清除。

## 实板观测

GPUI 工作台用例编译基准工程，从调试页启动下载，在每个停点比对 GDB 文件、行号和编辑器光标。本轮快照为 `art-1796960583909-1`，ELF SHA-256 为 `30dbd3de4c5ff52092f7191de6858e1364e7c822bc532bdd455ec456bd93e68f`。

| 操作 | 真板与工作台观测 |
| --- | --- |
| 启动前在 `main.c:26` 添加断点 | 下载并校验成功，入口停在第 23 行，用户断点绑定第 26 行 |
| 继续 | 在第 26 行调用 `pinara_accumulate` 处收到 `breakpoint-hit` |
| 步入、步过、步出 | 依次停在第 18、19、26 行，步出原因为 `function-finished` |
| 禁用并继续，再暂停 | 观察到目标运行，停止原因为 `signal-received`，本轮编辑器光标对应 `main.c:12` |
| 重新启用并继续 | 再次命中第 26 行 |
| 移除并继续，随后断开 | 工作台显示目标恢复运行，探针锁释放 |

引擎用例使用 F-02 的 `art-1796954379313-1`，在 D-02 下载校验该固件后附加。GDB 将 `main.c:22` 绑定到实际可执行的第 23 行。空白的第 21 行返回 `No compiled code for line 21`，`CMakeLists.txt:1` 返回缺少源文件。6 个不同地址的硬件断点成功绑定，第 7 个收到 `Remote failure reply: 0E`。GDB 直接插入硬件断点失败时可能留下仍启用的逻辑断点。引擎先创建禁用断点取得编号，再启用，失败时按编号删除。回归用例移除前 6 个后让主循环运行 150 ms，再主动暂停，确认期间没有命中残留断点。重试第 7 个请求后成功绑定，保持该断点启用并执行「继续运行并断开」。独立 SWD 读到 `running`、启动魔数 `0x50494E41`，150 ms 内心跳从 182396 增至 182678。

## 检查结果

D-02 和 D-03 的引擎与工作台真板用例共 4 项通过。离线窗口用例验证 F9、点击第二行断点栏，以及切换工作区后清除断点。Windows 全工作区串行测试 279 项通过、0 项失败、8 项默认忽略。格式与全目标 Clippy 检查通过。

## 复现

在仓库根目录用 PowerShell 执行。硬件用例显式运行时会暂停目标或下载基准固件，需串行占用同一支探针。`PINARA_D02_ARTIFACT` 使用本机 F-02 基准工程的构建记录。

~~~powershell
$env:PINARA_D02_ARTIFACT = Join-Path $env:TEMP 'pinara-ui-f02-2200-1796954377048219800/artifacts/records/art-1796954379313-1.json'
cargo test --locked -p pinara f9_toggles_source_intent_without_a_session
cargo test --locked -p pinara d03_workbench_source_controls -- --ignored --nocapture
cargo test --locked -p pinara d02_workbench_launch_attach_and_stop -- --ignored --nocapture
cargo test --locked -p pinara-engine --test debug_session -- --ignored --nocapture --test-threads=1
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked -- --test-threads=1
~~~

实测范围为上述 STM32F103、ST-LINK/V2 和 C 基准工程。其他板卡、优化构建和 C++ 源码尚待硬件验证。下一项 D-04 为调用栈、变量和寄存器。
