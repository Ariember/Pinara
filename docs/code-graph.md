# Pinara 代码图谱

在 Windows 上打开受信任的本地 C/C++ 工程，点击左侧活动栏中搜索下方的分支图标 **查看工程全局图谱**。弹窗接近工作台大小，首次查询不需要先打开源码。要从某个函数出发，把光标放在函数名上，在右键菜单中选 **查看调用链**。两条命令也可以在 `Ctrl+Shift+P` 中找到。

## 从显示函数追到调用方

1. 在全局图右上角搜索 `Display_Update`。按 Enter 切换同名结果，悬停查看签名、路径和位置。
2. 选中函数后点 **以此为根**。左侧是上游，右侧是下游。初始各查一层，每侧先显示 12 项。点击 **还有 N 项** 继续显示。
3. 选择上游的 `DisplayTask`，展开它的下游，就能检查同一个函数还引用了哪些符号。收起分支后，其他已展开分支仍然可达的节点会保留。递归关系画成回边。
4. 点连线或其数字。只有一处时直接打开调用方的源码。多处时可从位置列表选择，编辑器中已打开的文件优先使用缓冲区的行预览。双击节点或按 Enter 则打开符号自身的位置。若落在声明处，可按 F12 查定义。
5. 从左侧 **返回代码图谱** 回到原来的选择、展开状态和缩放。弹窗内的返回箭头回到上一个根节点，保留最近 12 个视图。切换到 **全局** 可重新查询当前工程。

| 画布操作 | 效果 |
| --- | --- |
| 单击节点、单击空白 | 突出该节点的相邻关系、取消突出 |
| 拖动画布、滚轮 | 平移、以指针为中心缩放 |
| `+`、`-`、底部百分比 | 放大、缩小、适应整个画布 |
| 方向键、Tab、Shift+Tab | 逐项选择，适用于画布、候选函数和位置列表 |
| 空格、底部定位按钮 | 居中选中的函数、语句或交互位置 |
| `D`、暂停栏的定位按钮 | 回到当前调试栈帧 |
| `Ctrl+F` | 定位函数、文件、控制流语句、队列或回调 |
| `F` | 查看选中函数的控制流，或返回先前的图 |
| `Q` | 打开跨任务时序，或返回先前的图 |
| Esc | 取消当前查询、返回上一个视图、收起位置列表或关闭图谱 |

**如何读箭头**　调用图的箭头由调用方指向目标，数字表示去重后的源码位置数。clangd 可能把函数取地址也列入调用层级。函数指针、虚调用、弱符号、HAL 回调和跨任务队列可能缺少关系。要查看队列或回调的线索，可按 `Q` 进入跨任务时序。调用图和时序图都不记录执行次数、实际耗时或运行时路径。

## 两点路径搜索（CG-04）

1. 在全局图或调用链中选中一个函数，例如 `Reset_Handler`，点击 **查找路径**。选中的函数会成为起点。也可以先进入搜索，再选中函数点 **设为起点**。
2. 单击另一个函数，或用 `Ctrl+F` 定位，例如 `delay_200ms`。点 **设为终点** 后立即沿箭头搜索。用 **⇄** 交换起终点。重名函数可悬停核对签名、文件和行列。
3. 候选按步数从少到多排列。画布按顺序标出函数，路径栏右侧的上下箭头切换候选。底部点函数名居中，点相邻函数间的数字检查调用方源码。返回图谱时保留当前候选。
4. **退出路径搜索** 会恢复进入前的选择、缩放和展开状态。要补查未加载的关系，请退出搜索后展开相应分支，或打开全局图。

画布获得焦点时，`P` 进入或退出搜索，`S` 和 `T` 设置起点和终点，`PageUp` 和 `PageDown` 切换候选，左右键沿当前路径移动。输入框内可按 Tab 返回画布。

**搜索范围**　顶部显示当前图已加载的函数和连线总数。全局图使用本次扫描取得的关系。调用链使用当前根节点下已经查过的分支，临时显示已收起及分页隐藏的关系。搜索不会追加 clangd 请求，也不会合并历史视图。每条候选最多经过同一函数一次，同一连线的多个源码位置合并为一步。未找到路径时，仍可能存在未被索引的调用。

**搜索上限**　每次最多显示 20 条候选，每条最多 16 步。检查连线最多 200,000 次，超时为 2 秒。触及限制而停止时，路径栏显示具体原因并保留已经找到的候选。全局扫描的上限和跳过项另见顶部摘要。

## 函数内部控制流（CG-05）

1. 在全局图、调用链或候选路径中选中函数，点底部的 **控制流**，或在画布上按 `F`。选中声明时，会尝试查找唯一的工程内定义。顶部显示函数名、定义文件、节点数和当前目标。
2. 从入口沿箭头读图。点连线、**真**、**假** 或底部带行号的按钮即可选中并居中下一条语句。例如，在 LED 示例的 `main` 里选中 `i < 2`，可分别进入循环体或跳到循环后的赋值。悬停节点可查看语句预览、文件和位置。
3. 按 `Ctrl+F` 查找语句预览中的文字，Enter 切换匹配项，Tab 将焦点交还画布。双击节点或在画布上按 Enter 打开对应源码。从左侧 **返回代码图谱** 可继续查看原来的语句。
4. 点顶部 **返回代码图谱**，或在画布上按 `Esc` 或 `F`，恢复进入前的图、选择、缩放和路径候选。查询中按 `Esc` 可取消。源码有变化时，先刷新图谱再进入控制流。

**读图范围**　按当前编译参数展示语句之间的静态关系。图中区分 `if/else`、`switch` 的 `case/default` 和贯穿、`for`、范围 `for`、`while`、`do/while`、`break`、`continue`、直接 `goto` 和 `return`。没有 `default` 的 `switch` 还有一条 **未匹配** 分支。无条件循环只保留可达的出口，跳转后无法从入口到达的语句会省略。

**边界**　表达式作为整体展示，短路求值和 `?:` 不再拆分。函数调用不展开，不追踪运行时路径、异常传播或编译器优化。宏内语句缺少独立位置时，能确定调用处就标记宏展开并定位到调用处。无法定位的宏、间接 `goto` 等不支持的结构会提示原因，保留原图。

## 跨任务时序（CG-06）

1. 在全局图、调用链或候选路径中点击顶部的 **跨任务时序**，或在画布上按 `Q`。分析范围是当前构建目标，即使两个任务之间没有调用路径，也会查询两端。已选中函数时，优先定位与它有关的交互。
2. 按 `Ctrl+F` 搜索队列名、任务入口、回调、API 或文件名，Enter 切换结果，Tab 回到画布。例如搜索 `displayQueue`，选中 `DisplayTask` 的接收点。底部列出候选发送方和行号。点击候选或虚线上的标签可定位到另一端，双击节点或按 Enter 打开源码。
3. 如果发送发生在 `RxTask` 调用的 `ParseFrame` 内，发送节点打开 `ParseFrame` 中的发送语句。底部另有按钮可回到 `RxTask` 中调用辅助函数的位置。局部别名有可定位的初始赋值时，也能打开该行核对。
4. 选中回调入口，如 `OnRx`，点击指向它的注册关系或底部的来源按钮，再按 Enter 查看 `HAL_UART_RegisterCallback` 的实际参数。任务入口同样可以反查创建处。
5. 从源码点击 **返回代码图谱** 恢复时序。按 `Q` 或 Esc 返回先前的图，保留路径候选、选择、缩放和查找内容。查询中按 Esc 取消。编辑后须刷新图谱再查询。

**如何读时序**　每列以任务入口、回调或所属函数开头。列内按源码位置排列，遇到能解析的直接调用时会列出辅助函数里的交互。同一辅助函数在每个可能的入口下只展开一次。未找到创建或注册依据的函数按所属函数单列。图上不根据函数名猜测任务身份。

| 虚线 | 推断依据 |
| --- | --- |
| 创建任务、注册回调 | API 的入口参数和工程内唯一函数定义指向同一 clangd 符号。注册处可以有多个，不表示回调已执行。 |
| 队列 | 发送与接收引用同一个队列句柄符号。保留不同源码位置，多发多收时分别列为候选。 |
| 候选 | 参数有条件分支或通过局部变量的初始赋值引用该符号。可悬停查看依据。后续赋值、调用实参和运行时对象身份仍需核实。 |

垂直方向帮助阅读可能的交互顺序。两个任务会并发，分支可能互斥，循环可能跨轮次收发，等待也可能超时。图上没有时间刻度。仅能定位单端、指针解引用、数组下标、结构体成员或未解析的形参时，保留可定位的操作。可回源码对参数用 Shift+F12 查找引用。不会用通用调用图的取地址关系补出时序箭头。

**识别范围**　支持 FreeRTOS 的 `xQueueSend`、前后插入、覆盖、`xQueueGenericSend`、`xQueueReceive` 及对应的 `FromISR` 形式，CMSIS-RTOS 的 `osMessagePut/Get` 和 `osMessageQueuePut/Get`。任务入口支持 `xTaskCreate`、静态及 ESP-IDF 绑核变体和 `osThreadNew`。注册入口包括 STM32 HAL 的 `HAL_*_Register*Callback`、`xTimerCreate`、`xTimerCreateStatic`、`osTimerNew`、`esp_event_handler_register` 和 `esp_event_handler_instance_register`。这些规则按直接调用和约定的参数位置识别。自定义封装、隐式弱回调和间接调用可能缺失。

## 调试现场联动（CG-07）

1. 调试暂停后，点调试面板当前栈帧旁的图谱按钮，或从左侧打开全局图。图谱已经打开时，新一次暂停会在当前视图中定位栈帧，焦点留在图谱里。
2. 顶部一行显示暂停线程和调用栈，`#0` 是最内层。点击其他帧会同步切换调试面板的局部变量和监视表达式。查看其他节点后，在画布按 `D` 回到当前帧。
3. 点 **栈帧源码** 打开 GDB 报告的行，再点 **返回代码图谱** 继续查看。普通的 **打开源码**、双击节点和 Enter 仍跳到静态图中的符号或语句位置。

| 标记 | 含义 |
| --- | --- |
| `→ #0`、`#1` | 箭头标出当前帧，其余数字为栈帧编号。函数卡片显示对应帧的源码行。递归帧合并在同一节点上，`+N` 表示另有 N 帧，悬停可看各帧位置。 |
| 加粗的金色连线 | 调用栈中相邻的两帧在图上已有同方向的调用关系。缺帧时不会跨过缺口连线。 |
| 实心、空心红点 | 实心表示有已绑定断点，位置以 GDB 实际绑定的源码行为准。空心表示仅有未绑定、禁用或绑定失败的断点。悬停可查看各断点的请求位置和状态。 |

图谱显示当前暂停线程最多 64 帧。工程外的帧和只有地址的帧仍可在暂停栏查看。缺少源码、同一行有多个候选或节点不在当前视图中时，不猜测位置。控制流和跨任务时序只标出能唯一对应的语句或交互位置。源码或构建目标与调试产物不一致时，先重新构建并启动调试。

继续运行时清除栈帧和连线标记，保留断点。若源码已改动，图谱会隐藏旧固件中的调试位置。会话结束后，仍保留在编辑器中的断点按请求行显示为空心圆。栈帧标记只反映这次暂停，不修改静态调用图、路径搜索结果或跨任务时序。

## 查询范围与刷新

- 图谱复用当前 clangd 会话、构建目标、位置编码和编译数据库。没有工程信任或语言服务时，弹窗给出相应入口。SSH 远程文件不交给本地图谱分析。
- 有 `compile_commands.json` 时按其中的本地翻译单元查询。CMake File API 对应当前构建目录时，进一步按所选可执行目标及其依赖过滤。同一文件存在多条编译命令时采用 clangd 所选参数，摘要提示冲突。没有数据库时按工程文件树规则扫描，并标注目录范围。
- 从工程内的 `.c`、`.cc`、`.cpp`、`.cxx` 文件开始。已同步文档使用当前内容，其余文件临时打开并在查询后释放，无需创建编辑器标签。只读 UTF-8 源码，磁盘文件上限 5 MiB。头文件和外部库的符号可随关系出现。未为所有头文件、库和 SDK 建立独立索引。
- 单次全局扫描上限为 512 个翻译单元、4096 个起始函数和 120 秒。返回的相邻符号可能使最终节点数更多。摘要标出进度、达到上限或跳过的项目，具体失败可查工作台日志。查询失败后可以刷新，单侧临时失败可单独重试。关闭弹窗可取消查询。
- 见到空结果时先检查索引进度、构建目标和语言服务状态。源码编辑、文件重载、重命名、磁盘变化会使图谱待刷新，旧位置不能跳转。重新查询使用当前缓冲区，跨文件索引可能滞后。更换工程、切换目标、重启语言服务或关闭作为起点的编辑器文档会释放对应图谱。

## 实现边界

[工作台](../apps/pinara/src/app/code_graph.rs)负责弹窗、视图历史和源码导航。[语言服务](../crates/pinara-engine/src/lsp/service/code_graph.rs)将全局查询分为收集函数与查询关系两步。通过 [documentSymbol](https://github.com/microsoft/language-server-protocol/blob/gh-pages/_specifications/lsp/3.17/language/documentSymbol.md) 取得候选位置，识别 [clangd 的声明和定义标签](https://github.com/llvm/llvm-project/blob/release/23.x/clang-tools-extra/clangd/Protocol.h#L1031-L1052)。关系使用 [LSP 3.17 Call Hierarchy](https://github.com/microsoft/language-server-protocol/blob/gh-pages/_specifications/lsp/3.17/language/callHierarchy.md) 返回的条目和位置。

全局图优先查下游。若服务器返回方法不存在，在本次会话停用该方向，改查上游。函数视图两个方向独立查询，同向分支排队，收起时取消对应请求。[图模型与布局](../crates/pinara-core/src/code_graph.rs)按规范化路径、选区、符号种类、名称及可用的条目详情区分符号，保留服务器原始 `data`。两种方向的 `fromRanges` 都按调用方文件解释。普通引用搜索不会生成图谱连线。

[路径搜索](../crates/pinara-core/src/code_graph/paths.rs)从终点反向 BFS 计算剩余步数下界，再按长度逐层枚举不重复节点的路径。枚举时只保留当前分支和已找到的候选。[工作台](../apps/pinara/src/app/code_graph/paths.rs)在后台搜索固定图快照，端点变化、退出或源码失效时取消旧任务。

[控制流查询](../crates/pinara-engine/src/lsp/service/code_graph.rs)需要 [clangd 的 `textDocument/ast` 扩展](https://clangd.llvm.org/extensions#ast)。请求使用函数名的选区，并保留同一版本的已同步文本。先看当前选区有没有函数体，再决定是否查询定义。[控制流分析](../crates/pinara-core/src/code_graph/flow.rs)连接各语句、解析跳转目标，最后从入口遍历并移除不可达节点。[布局](../crates/pinara-core/src/code_graph/flow_layout.rs)按前向连线分层，回边沿两侧绕行。[工作台](../apps/pinara/src/app/code_graph/flow.rs)单独保存语句选择、查找和缩放。单次查询上限为 10 秒、5 MiB UTF-8 源码、512 个节点（移除不可达节点前）和 48 层嵌套。语句预览最多保留 240 个字符。

[时序查询](../crates/pinara-engine/src/lsp/service/code_graph/sequence.rs)按需扫描与全局图相同的翻译单元，通过 `documentSymbol` 取得函数位置，逐个请求 AST。用 [clangd 的 `textDocument/symbolInfo`](https://clangd.llvm.org/extensions#symbol-info-request) 核对标识符的 USR。文件内符号同时按翻译单元区分。[时序分析](../crates/pinara-core/src/code_graph/sequence.rs)只从 [AST 调用表达式](../crates/pinara-core/src/code_graph/sequence/ast.rs)提取操作，保留宏调用处及各端位置。[布局](../crates/pinara-core/src/code_graph/sequence_layout.rs)优先保持列内顺序，循环关系允许回边。时序连线不参与调用图的路径搜索。

单次分析最多查看 512 个翻译单元、4096 个函数位置，发出 16,384 次符号查询，超时为 120 秒。按入口展开辅助函数最多 24 层，总共检查 65,536 处调用，画布最多 512 个节点和 1024 条候选关系。达到上限会在摘要注明，跳过项可查看工作台日志。取消、超时或源码失效时不会发布过期结果。

[调试引擎](../crates/pinara-engine/src/debug/inspection.rs)在收到暂停线程 ID 时，用 [GDB/MI 的 `--thread` 选项](https://sourceware.org/gdb/download/onlinedocs/gdb.html/Context-management.html)限定 [`-stack-list-frames`](https://sourceware.org/gdb/current/onlinedocs/gdb.html/GDB_002fMI-Stack-Manipulation.html) 的查询线程。缺少 ID 时沿用 GDB 当前选中的线程，界面只显示“调用栈”。栈尚未返回或展开失败时，可先用 `*stopped` 的源码位置定位第 0 帧。

[图谱标记](../apps/pinara/src/app/code_graph/debug.rs)按规范化文件路径和源码行匹配函数范围，栈帧提供函数名时也会核对名称。若相邻函数的范围只包含标识符，按需向 clangd 查询同版工程内文档的 `documentSymbol`，每批限时 10 秒。只缓存当前图谱版本的源码范围。结果返回时按最新暂停状态重新匹配，关闭图谱或源码失效时取消查询。

## Windows 验证

从仓库根目录启动工作台。将路径换成已有本地工程即可。

```powershell
cargo run --locked -p pinara -- "E:\code\Pinara\fixtures\projects\stm32f103_led"
```

以下为不依赖开发板的定向检查。需要真实服务的测试要求 `PINARA_CLANGD` 指向支持上下游查询的可执行文件。

```powershell
$env:PINARA_CLANGD = 'C:\Program Files\LLVM\bin\clangd.exe'
cargo test --locked -p pinara-core --test code_graph --test display_language
cargo test --locked -p pinara-engine --test lsp_document_sync --test lsp_features -- --test-threads=1
cargo test --locked -p pinara -- code_graph l03_workbench_lsp_lifecycle sidebar_cmake_section_search_view_and_new_file_flow all_pinara_icons_have_valid_embedded_svg_and_load_via_asset_source --include-ignored --test-threads=1 --nocapture --skip code_graph_native
```

[协议测试](../crates/pinara-engine/tests/lsp_features/code_graph.rs)覆盖两组跨位置用例，以下行列从 1 开始。

- `loop` 中的两个 `report()` 分别位于第 2 行第 19、29 列。`bind` 中的 `&report` 在第 3 行第 39 列。查询 `bind` 的下游也会得到取地址处。
- `run` 的下游节点指向 `report.c`，两个引用在 `graph.c` 第 2 行第 18、28 列。从声明处准备的条目仍指向 `graph.c`。

### 真实工程与性能

下列检查需要本机样例。仓库忽略 `fixtures/projects/`。F103 LED 样例需要已配置的 `build/Debug/compile_commands.json`。Keil 用例从 STM32Cube 包读取 GPIO_IOToggle 的 `.uvprojx`，在临时目录生成派生数据库，工作区范围为固件包根目录。ESP-IDF 用例使用已构建工程的 `main` 子目录下包含 `app_main` 及下游调用的文件。

```powershell
$env:PINARA_ARM_GCC = (Get-Command arm-none-eabi-gcc.exe).Source
$env:PINARA_STM32CUBE_F1 = "$env:USERPROFILE\STM32Cube\Repository\STM32Cube_FW_F1_V1.8.7"
$env:PINARA_ESP_SOURCE = "$PWD\target\graph-esp-check\main\main.c"
cargo test --locked --release -p pinara-engine --test lsp_features code_graph -- --include-ignored --test-threads=1 --nocapture
$env:RUST_MIN_STACK = '16777216'
$env:PINARA_GRAPH_CAPTURE_DIR = "$PWD\target\graph-check"
foreach ($sample in 'led', '100', 'display') {
    $env:PINARA_GRAPH_SAMPLE = $sample
    cargo test --locked --release -p pinara code_graph_native_release -- --ignored --test-threads=1 --nocapture 2>&1 | Out-String
}
```

### Windows x64 验收记录

2026-12-13，Pinara Release，clangd 23.1.7。以下数据为本机样例实测。使用现有语言服务进程和临时测试设置，关闭 clangd 后台索引以单独测量文档打开和动态索引。日常使用时，后台索引等待时间随工程变化，本次未测。

[原生窗口测试](../apps/pinara/src/app/code_graph/tests/native.rs)在 1360 × 860 逻辑像素、系统缩放 125% 下使用 Windows 隐藏窗口，检查两种主题和节点命中。每次重新打开都丢弃图谱缓存，保留同一 clangd 会话。打开耗时包括请求、布局、两帧渲染及命中检查。拖动耗时包括鼠标事件分发和 GPUI 帧绘制，未测显示器呈现延时。

| 操作 | 样本 | 结果 |
| --- | --- | --- |
| STM32F103 LED，启动至 clangd 就绪 | 1 次 | 223 ms |
| 就绪后首次点击侧边栏打开全局图 | 1 次 | 579 ms，其中数据和布局就绪 566 ms |
| 再次打开全局图 | 30 次 | P95 73.2 ms，其中两帧绘制和命中检查 P95 14.2 ms |
| 在 `main` 上查看调用链 | 30 次 | P95 31.9 ms |
| 拖动 100 个可见节点、90 条边的图 | 120 帧 | P95 10.25 ms |

100 节点用例在临时目录生成十组 C 函数，再由真实 clangd 返回关系。[工作台测试](../apps/pinara/src/app/code_graph/tests/mod.rs)在 GPUI 中模拟 100%、150%、200% 缩放，验证拖动、滚轮缩放及点击位置，也覆盖键盘、搜索、回退、并行分支收起、12 项分页、未保存编辑和取消。尚未实测跨不同 DPI 的屏幕移动窗口。

同一版本下另测语言服务层。下表的计时从发起全局查询开始，包含文档处理、clangd 请求与布局，不包括界面绘制和服务启动。CMake、Keil 各执行四次，首次单列，其余三次报告范围。三组均未触及扫描上限或跳过文件。

| 工程与目标 | 函数 / 连线 | 首次全图查询 | 后续查询 | 单独重排 |
| --- | --- | --- | --- | --- |
| STM32F103 LED，CMake Debug，`led.elf` | 4 / 2 | 265 ms | 59–94 ms | 6.2 µs |
| STM32Cube F1 1.8.7，GPIO_IOToggle，Keil `STM32F103RB_Nucleo` | 91 / 47 | 2.40 s | 2.34–2.43 s | 83.5 µs |
| ESP-IDF 5.5.3，ESP32-S3，双文件测试工程 | 4 / 3 | 887 ms | 未测 | 未测 |

- LED 工程从 `startup_stm32f103.c` 的 `Reset_Handler` 跨文件到 `main`，再到 `delay_200ms`。后者有两处位置，均在 `main.c`。
- Keil 样例共 83 处位置。`main` 可展开到 `SystemClock_Config`、`HAL_Init`、`HAL_Delay`、`HAL_GPIO_Init` 和 `HAL_GPIO_TogglePin`。HAL 弱符号替换及回调注册的运行时去向无法从这些关系确认。
- ESP-IDF 测试工程已执行 `idf.py -DIDF_TARGET=esp32s3 reconfigure` 和 `idf.py build`。`app_main` 指向 `Display_Update` 的两处位置和 `vTaskDelay` 的一处位置都能区分。

本轮 Debug 定向检查共 53 项通过。Release 单独运行的 6 项图谱协议与工程测试、3 组原生窗口场景均通过。以上计数按运行组分列。其余定向检查与构建命令如下。

```powershell
cargo test --locked -p pinara-core --lib lsp
cargo test --locked -p pinara-engine --lib cmake::file_api
cargo test --locked -p pinara-engine --lib lsp::service::command_queue
cargo test --locked -p pinara -- editor_context_menu_bookmarks command_registry_has_unique_shortcuts editor_shortcuts_follow_input_focus_and_restore_after_palette filter_shortcuts_matches_command --test-threads=1
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked --message-format=short -- -D warnings
git diff --check
cargo build --locked --release -p pinara
```

### CG-04 定向验证

2026-12-13，Windows x64，clangd 23.1.7。Debug 下 7 项图谱核心测试、1 项语言切换测试、4 项工作台测试和 3 组原生窗口场景均通过。格式检查、工作区 Clippy 和 Release 构建通过。

核心测试覆盖方向、同名函数、环、共用后缀、重复位置、刚好 20 条与超出上限、步数上限、检查次数上限和中断。工作台测试覆盖两条候选切换、反向搜索、改选端点、从第二处引用返回、收起分支和源码变更。原生窗口分别核对 F103 LED 的 `Reset_Handler → main → delay_200ms`、显示示例的 3 步路径和 100 个函数中的 9 步路径。

```powershell
$env:PINARA_CLANGD = 'C:\Program Files\LLVM\bin\clangd.exe'
cargo test --locked -p pinara-core --test code_graph --test display_language
cargo test --locked -p pinara code_graph -- --include-ignored --test-threads=1 --nocapture --skip code_graph_native
$env:PINARA_ARM_GCC = (Get-Command arm-none-eabi-gcc.exe).Source
$env:RUST_MIN_STACK = '16777216'
$env:PINARA_GRAPH_CAPTURE_DIR = "$PWD\target\graph-check-cg04"
foreach ($sample in 'display', '100', 'led') {
    $env:PINARA_GRAPH_SAMPLE = $sample
    cargo test --locked -p pinara code_graph_native_release -- --ignored --test-threads=1 --nocapture
}
```

### CG-05 定向验证

2026-12-13，Windows x64，clangd 23.1.7。Debug 下 62 项定向测试通过，其中核心与语言切换 33 项，语言服务及命令队列 24 项，工作台 5 项。另有 3 组原生窗口场景通过。格式检查、工作区 Clippy、`git diff --check` 和 Release 构建通过。

- [核心测试](../crates/pinara-core/tests/code_graph_flow.rs)检查分支方向、不可达语句、循环内 `switch` 的跳转作用域、位置错误、取消和节点上限。
- [语言服务测试](../crates/pinara-engine/tests/lsp_features/code_graph.rs)检查跨文件声明与定义、未保存内容、UTF-8 和 UTF-16 位置、条件编译、宏、C++ 成员函数和范围 `for`。F103 LED 和 Keil GPIO_IOToggle 的 `main` 都有循环回边且无可达的函数出口。ESP-IDF 工程定位到 `app_main`。本机 `stm32f103_minimal_c` 缺少该测试所需的 `main.c` 和 Debug 编译数据库，单独跳过了旧的 `real_clangd_uses_stm32_compile_commands`。
- [工作台测试](../apps/pinara/src/app/code_graph/tests/mod.rs)检查从候选路径进入与返回、分支选择、查找、源码定位、取消、编辑后刷新、宏无法映射时保留原图，以及英文窄窗口中按钮的位置。[原生窗口测试](../apps/pinara/src/app/code_graph/tests/native.rs)检查浅色和深色主题下的 `Display_Update` 分支与 LED 循环，并回归 100 个函数的图谱交互。

```powershell
cargo test --locked -p pinara-core --test code_graph --test code_graph_flow --test display_language
cargo test --locked -p pinara-core --lib lsp
cargo test --locked -p pinara-engine --lib lsp::service::command_queue
$env:PINARA_CLANGD = 'C:\Program Files\LLVM\bin\clangd.exe'
$env:PINARA_ARM_GCC = (Get-Command arm-none-eabi-gcc.exe).Source
$env:PINARA_STM32CUBE_F1 = "$env:USERPROFILE\STM32Cube\Repository\STM32Cube_FW_F1_V1.8.7"
$env:PINARA_ESP_SOURCE = "$PWD\target\graph-esp-check\main\main.c"
cargo test --locked -p pinara-engine --test lsp_document_sync --test lsp_features -- --include-ignored --test-threads=1 --skip real_clangd_uses_stm32_compile_commands
cargo test --locked -p pinara code_graph -- --include-ignored --test-threads=1 --nocapture --skip code_graph_native
$env:RUST_MIN_STACK = '16777216'
$env:PINARA_GRAPH_CAPTURE_DIR = "$PWD\target\graph-check-cg05"
foreach ($sample in 'display', 'led', '100') {
    $env:PINARA_GRAPH_SAMPLE = $sample
    cargo test --locked -p pinara code_graph_native_release -- --ignored --test-threads=1 --nocapture
    if ($LASTEXITCODE -ne 0) { break }
}
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked --message-format=short -- -D warnings
git diff --check
cargo build --locked --release -p pinara
```

### CG-06 定向验证

2026-12-13，Windows x64，clangd 23.1.7。Debug 下 45 项定向测试通过，其中核心及语言切换 16 项，语言服务 22 项，工作台 6 项，原生窗口 1 项。Windows Release 构建通过。

在 ESP-IDF 5.5.3 的 `examples/system/freertos/basic_freertos_smp_usage` 副本中运行 `idf.py -DIDF_TARGET=esp32s3 reconfigure` 和 `idf.py build`，用生成的编译数据库核对以下结果。

- 仅查询 `main/queue_example.c` 得到 7 个节点、3 条关系。沿 `msg_queue` 从 `print_q_msg` 第 23 行的接收点追到 `send_q_msg` 第 39 行的发送点。第 62、63 行的 `xTaskCreatePinnedToCore` 分别指向两个任务入口。
- 查询整个示例得到 34 个节点、16 条关系。`batch_processing_example.c` 的另一个 `static msg_queue` 仅连接 `rcv_data_task` 和 `proc_data_task`，与前一组收发互不关联。没有将互斥量的获取和释放配成消息收发。

#### 回归覆盖

- [核心测试](../crates/pinara-core/tests/code_graph_sequence.rs)检查多发送者、同一函数兼作任务和回调、循环收发、无效位置、取消和图规模上限。
- [真实 clangd 测试](../crates/pinara-engine/tests/lsp_features/code_graph/sequence.rs)检查跨文件队列、同名静态符号、宏、未保存内容、UTF-8 与 UTF-16 位置、C++ 条件分支及局部别名。多个任务共用辅助函数时，形参本身不能证明它们在访问同一对象。
- [工作台测试](../apps/pinara/src/app/code_graph/tests/sequence.rs)检查选择候选、反查注册点、返回原图、取消与编辑失效。[原生窗口测试](../apps/pinara/src/app/code_graph/tests/native.rs)在浅色和深色主题下点击连线标签与来源按钮。

下列命令从仓库根目录运行。沿用 CG-05 的本机工程路径，另将已构建的 ESP-IDF 示例放在 `target\cg06-queue-check`。旧的 `stm32f103_minimal_c` 用例仍缺少 `main.c` 和 Debug 编译数据库，单独跳过。

```powershell
$env:PINARA_CLANGD = 'C:\Program Files\LLVM\bin\clangd.exe'
$env:PINARA_ARM_GCC = (Get-Command arm-none-eabi-gcc.exe).Source
$env:PINARA_STM32CUBE_F1 = "$env:USERPROFILE\STM32Cube\Repository\STM32Cube_FW_F1_V1.8.7"
$env:PINARA_ESP_SOURCE = "$PWD\target\graph-esp-check\main\main.c"
$env:PINARA_ESP_QUEUE_SOURCE = "$PWD\target\cg06-queue-check\main\queue_example.c"
$env:RUST_MIN_STACK = '16777216'
$env:PINARA_GRAPH_CAPTURE_DIR = "$PWD\target\graph-check-cg06"
$env:PINARA_GRAPH_SAMPLE = 'sequence'
cargo test --locked -p pinara-core --test code_graph --test code_graph_flow --test code_graph_sequence --test display_language
cargo test --locked -p pinara-engine --test lsp_document_sync --test lsp_features -- --include-ignored --test-threads=1 --skip real_clangd_uses_stm32_compile_commands
cargo test --locked -p pinara code_graph -- --include-ignored --test-threads=1 --nocapture --skip code_graph_native
cargo test --locked -p pinara code_graph_native_release -- --ignored --test-threads=1 --nocapture
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked --message-format=short -- -D warnings
git diff --check
cargo build --locked --release -p pinara
```

### CG-07 定向验证

2026-12-14，Windows x64，clangd 23.1.7。38 项定向测试通过，含核心 8 项、调试协议 4 项、语言服务 13 项、工作台 12 项和原生窗口 1 项。Windows Release 构建通过。下列命令在仓库根目录运行，STM32 和 ESP-IDF 示例路径沿用 CG-06。

```powershell
$env:PINARA_CLANGD = 'C:\Program Files\LLVM\bin\clangd.exe'
$env:PINARA_ARM_GCC = (Get-Command arm-none-eabi-gcc.exe).Source
$env:PINARA_STM32CUBE_F1 = "$env:USERPROFILE\STM32Cube\Repository\STM32Cube_FW_F1_V1.8.7"
$env:PINARA_ESP_SOURCE = "$PWD\target\graph-esp-check\main\main.c"
$env:PINARA_ESP_QUEUE_SOURCE = "$PWD\target\cg06-queue-check\main\queue_example.c"
$env:RUST_MIN_STACK = '16777216'
$env:PINARA_GRAPH_CAPTURE_DIR = "$PWD\target\graph-check-cg07"
$env:PINARA_GRAPH_SAMPLE = 'debug'
cargo test --locked --target-dir target/cg07 -p pinara-core --test code_graph -p pinara-engine --test debug_inspection_protocol -- --test-threads=1
cargo test --locked --target-dir target/cg07 -p pinara-engine --test lsp_features code_graph -- --include-ignored --test-threads=1
cargo test --locked --target-dir target/cg07 -p pinara --bin pinara --message-format=short -- code_graph d04_discards_late_inspection_replies f9_toggles_source_intent_without_a_session inspection_sidebar_resize_and_collapse --include-ignored --test-threads=1 --skip code_graph_native
cargo test --locked --target-dir target/cg07 -p pinara --bin pinara code_graph_native_release -- --ignored --test-threads=1 --nocapture
```

- [协议测试](../crates/pinara-engine/tests/debug_inspection_protocol.rs)跨两次暂停切换线程，核对栈查询中的线程 ID 和过期请求处理。[定位测试](../apps/pinara/src/app/code_graph/tests/debug_locations.rs)检查同名文件、同一行的多个候选和函数范围的结束位置。
- [工作台测试](../apps/pinara/src/app/code_graph/tests/paused.rs)用测试事件驱动暂停和断点变化，实际启动 clangd，检查先打开图谱和先暂停两种顺序、递归、缺帧、源码跳转、控制流、继续运行和断开连接。[原生窗口测试](../apps/pinara/src/app/code_graph/tests/native.rs)在浅色、深色主题下检查节点和标记的位置，截图保存在 `target\graph-check-cg07`。
- 在 Windows 主机用 MinGW GCC 16.1.0 和 GDB 17.2 独立调试测试程序。两次断点和一次单步分别停在 `Display_Update` 第 5、6、8 行，调用方为 `DisplayTask` 第 11 行和 `main` 第 15 行。在多线程程序中，工作线程 3 命中断点后手动选择主线程 1，`-stack-list-frames --thread 3 0 63` 仍返回工作线程中的 `Display_Update`、`DisplayTask`、`worker`。

单线程主机检查使用工作台测试中的 `SOURCE`。将它保存为 `target\cg07\main.c`，在该目录运行以下命令。

```powershell
gcc.exe -O0 -g -fno-inline main.c -o cg07.exe
@('1-break-insert main.c:5', '2-break-insert main.c:6', '3-exec-run', '4-stack-list-frames --thread 1 0 63',
  '5-exec-continue', '6-stack-list-frames --thread 1 0 63', '7-exec-next', '8-stack-list-frames --thread 1 0 63',
  '9-gdb-exit') | gdb.exe -nx -q --interpreter=mi3 cg07.exe | Select-String 'done,bkpt|\*stopped|done,stack|\^error|\^exit'
```

工作区首次并行运行通过 1077 项，失败 32 项，忽略 62 项。按 [Windows CI](../.github/workflows/windows.yml) 的单线程设置逐项复跑失败项，工作台 24 项和引擎 8 项全部通过。最后补充了切换根节点和运行中源码变更的检查，复跑了上述工作台与原生窗口测试。

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked --target-dir target/cg07 --message-format=short -- -D warnings
cargo test --workspace --locked --target-dir target/cg07 -j 6 --no-fail-fast *> target/cg07/workspace.log
$failed = @(Get-Content target/cg07/workspace.log | ForEach-Object { if ($_ -match '^test (\S+) \.\.\. FAILED$') { $Matches[1] } })
$app = @($failed -match '^(app|panels)::')
$engine = @($failed -match '^(format|git|process|tools)::')
if ($app.Count) { cargo test --locked --target-dir target/cg07 -p pinara --bin pinara -- --exact --test-threads=1 @app }
if ($engine.Count) { cargo test --locked --target-dir target/cg07 -p pinara-engine --lib -- --exact --test-threads=1 @engine }
cargo build --locked --target-dir target/cg07 --release -p pinara -j 8
git diff --check
```

硬件链路未验证。下一步在 F103 上对照 GDB 核对实际断点、切换栈帧、单步与继续运行后的图谱。
