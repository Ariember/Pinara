# D-04 调用栈、变量与 CPU 寄存器

2026-12-11，Windows x64 MSVC。STM32F103 中容量板（64 KiB Flash、20 KiB SRAM），ST-LINK/V2 V2J46S7，SWD 950 kHz。沿用 D-03 的 xPack OpenOCD 0.12.0-7 和 Arm GDB 16.3.90.20250906-git。

## 工作台操作

打开「调试」页，启动调试或附加并暂停。右侧列出当前停点最多 64 个栈帧。点击一帧，编辑器定位到该帧的工作区源码，右侧更新参数与局部变量。编辑器的停点标记和 CPU 寄存器始终对应实际停机帧 #0。

在「表达式」中输入变量、成员、下标或简单四则运算后按回车，例如 `base + step`。切帧或再次暂停时按新上下文求值。数组和结构体先显示类型，点击「查看值」读取预览，或输入具体成员与下标。GDB 的数组输出上限为 16 项，对象输出深度为 2。继续运行或断开时清除停点数据。

## 真板观测

工作台自动化用例构建 `fixtures/projects/stm32f103_minimal_c` 的 Debug 符号快照，并附加到板上已运行的同一基准固件。本次快照为 `art-1796962611955-1`，ELF SHA-256 为 `584d745f58b50fbf418493a4e02fc0a22b0de7cb7bd5b4dd22fad52ec8c4b921`。断开后独立通过 SWD 读回 Flash，起始地址 `0x08000000` 的全部 320 字节与从该 ELF 导出的固件镜像逐字节相同。

| 操作 | 观测 |
| --- | --- |
| 命中 `main.c:19` | #0 为 `pinara_accumulate`，#1 为 `main` 第 26 行。PC 为 `0x080000da`，与 #0 地址一致，SP 为 `0x20004fc0` |
| 在 #0 查看变量和表达式 | `base = 10109448`，`step = 3`，`next_val = 10109451`。`base + step` 与局部变量一致，`g_boot_magic = 1346981441`（`0x50494e41`）。自增表达式收到错误 |
| 切到 #1，再切回 #0 | 编辑器定位第 26 行，停点标记仍在第 19 行。变量列表显示 `main` 的局部变量 `step = 3`，原表达式报告 `base` 不在当前作用域。切回后恢复正确值 |
| 选中 #1 后步出 | 收到 `function-finished`，新停点自动选择 #0 并读取该帧的局部变量 |
| 移除断点、继续、断开 | 运行时清除栈、局部变量、表达式结果和寄存器。断开后探针锁释放，独立 SWD 读取的心跳在 150 ms 内从 `0x3401f3` 增至 `0x340302` |

## 复现

在仓库根目录用 PowerShell 执行。真板用例要求板上已运行该 STM32F103 C 基准固件，运行期间会短暂暂停目标，结束时恢复运行。

~~~powershell
cargo run --locked -p pinara
cargo test --locked -p pinara d04_workbench_inspects_frames -- --ignored --nocapture
cargo test --workspace --locked -- --test-threads=1
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo fmt --all -- --check
~~~

本轮 Windows 全工作区串行测试 282 项通过，0 项失败，9 项默认忽略。上述 D-04 真板用例另行显式运行通过。全目标 Clippy 与格式检查通过。默认 Debug 可执行文件已由其他 Pinara 实例占用，本轮使用以下命令输出独立构建。该构建打开基准源码的原生窗口（HWND `8784900`），收到 `WM_CLOSE` 后正常退出（退出码 0）。

~~~powershell
cargo build --locked -p pinara --target-dir target/d04 --config 'build.build-dir="target"'
~~~

离线回归覆盖其他会话、停点和栈帧的过期结果，以及不连续的寄存器编号、部分缺值和 GDB 错误。实板范围为上述 C 工程的 Debug 构建。优化构建、C++ 和其他板卡尚待硬件验证。变量可用性取决于 GDB 和 DWARF。若后端只给出数值，工作台无法判定其是否在 C 源码中已初始化。

下一项 D-05 为断线、重建与源码变化提示。
