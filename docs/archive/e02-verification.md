# M1 / E-02 验证与交付报告：文件树与多标签编辑器

> 任务 ID：E-02（依赖：E-01）  
> 验证日期：2026-12-09  
> 验证平台：Windows 11 专业版 x64（MSVC，`rustc 1.100.1`，`gpui-kit 0.13.0`，150% DPI）

## 1. 目标与用户操作

在 P0 最小三包工作区基础上，完成左侧可调宽度的按需加载文件树与中央区单编辑组多标签代码编辑器，支持真实目录浏览、多文件并发打开/去重/切换/保存、未保存关闭保护与只读工程标识识别（不自动执行任何 CMake 或脚本）。

## 2. 依赖的工程 / 工具 / 硬件

- 依赖样本工程：`fixtures/projects/stm32_minimal_c/`（含 `CMakeLists.txt`、`main.c`、`arm-none-eabi.cmake`、`stm32f4_min.ld`）与自动化测试创建的真实临时多级目录（含中文与空格路径）。
- 依赖 crate：**零新增外部依赖**，`Cargo.lock` 保持与 P0 冻结基线完全一致。
- 硬件依赖：无（本任务为编辑器与工作区层，**硬件链路未验证**）。

## 3. 修改范围

- `crates/pinara-core/`（纯领域模型，零 GPUI、零进程、零文件 I/O）：
  - `src/workspace.rs`：`FilePathKey`（Windows 大小写/分隔符/`\\?\` 规范化路径键）、`DirectoryFilter`（默认忽略 `.git` / `target` / `node_modules` 等但保留 `.pinara`）、`WorkspaceMarkers`（只读工程标识）、`WorkspaceTree`（懒加载目录树与刷新时展开态保留）、`TabStripModel`（多标签顺序、路径去重、关闭回退策略与重名文件父目录消歧）。
  - `src/error.rs`：新增 `PinaraError::Cancelled`。
  - `src/lib.rs`：导出 `workspace` 领域类型。
- `crates/pinara-engine/`（异步后台引擎，零 GPUI）：
  - `src/workspace/mod.rs`：`scan_directory_shallow`（基于 `tokio::fs` 的可取消、有条目上限的单层按需目录扫描，识别 Windows 隐藏属性）、`inspect_workspace_root`（只读工程标识探测，绝不触发构建脚本）、`normalize_existing_path`。
  - `src/document_io.rs`：在 `load_utf8_document` 中统一规范化已有文件路径，保证相对路径与文件树绝对路径准确去重。
  - `src/lib.rs`：导出 `workspace` 模块。
- `apps/pinara/`（GPUI 工作台 UI，严格基于 `gpui-kit 0.13.0` 源码 API）：
  - `src/workbench/mod.rs`：`OpenTab`（每标签独立持有 `EditorAdapter` 与 `InputEvent::Change` 订阅）、`PendingCloseConfirm`、`build_tree_items`（适配 `gpui-kit 0.13.0` `TreeItem::is_folder()` 语义，以禁用状态占位子项驱动按需展开与空目录显示）。
  - `src/editor/mod.rs`：支持 `EditorAdapter::new_with_text`（构建后订阅，避免加载误标脏）及 C / C++ / CMake / Assembly / Linker Script 显示标签。
  - `src/app.rs`：`PinaraWorkbench` 接入 `h_resizable` 可调宽度左侧文件树 + `TabBar` 多标签栏（含重名消歧、脏状态 `*` 与圆点标识、逐标签关闭按钮、右键菜单：保存/重载/关闭/关闭其他/关闭右侧/关闭全部）、未保存关闭确认横幅（保存并关闭 / 放弃更改关闭 / 取消）、`WorkspaceEpoch` 过期扫描结果防护与并发 `io_tasks` 管理；同时将各子面板拆分为 `#[inline(never)] -> AnyElement` 以控制 Windows Debug 栈帧。
  - `src/main.rs`：命令行支持传入目录或文件（默认加载 `fixtures/projects/stm32_minimal_c` 目录与 `main.c`），窗口标题使用项目名称。

## 4. 精确运行命令

```powershell
# 1) 格式与 Clippy 严格检查
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings

# 2) 全工作区自动化测试（core + engine + pinara GPUI 窗口集成测试）
cargo test --workspace --locked

# 3) 构建并启动桌面工作台（打开样本目录或指定文件）
cargo build --locked -p pinara
cargo run --locked -p pinara -- fixtures/projects/stm32_minimal_c
cargo run --locked -p pinara -- fixtures/projects/stm32_minimal_c/main.c

# 4) 核查三包依赖边界
cargo tree -p pinara-core --depth 1
cargo tree -p pinara-engine --depth 1
```

## 5. 已执行验证与实际结果

### 5.1 静态检查与构建

- `cargo fmt --all -- --check`：**通过**
- `cargo clippy --workspace --all-targets --locked -- -D warnings`：**通过**（零错误零告警）
- `cargo build --locked -p pinara`：**通过**（零告警）
- 依赖边界复核：
  - `pinara-core`：仅 `serde 1.0.228`、`sha2 0.10.9`、`thiserror 2.0.20`
  - `pinara-engine`：仅 `pinara-core`、`tokio 1.53.1`、`tracing 0.1.44`、`windows-sys 0.59.0`

### 5.2 自动化验证（23/23 通过）

- `pinara-core`（10/10 通过，新增 4 项）：
  - `path_key_deduplicates_separators_verbatim_and_case_on_windows`
  - `directory_filter_skips_git_and_target_but_keeps_pinara_dir`
  - `workspace_tree_sorts_dirs_first_and_preserves_expanded_subtrees_on_refresh`
  - `tab_strip_deduplicates_switches_closes_and_disambiguates_duplicate_names`
  - 以及全部 6 项 P0 文档编码/行尾/版本与进程状态测试
- `pinara-engine`（10/10 通过，新增 2 项）：
  - `shallow_scan_handles_chinese_space_paths_filters_ignored_and_detects_markers`
  - `shallow_scan_enforces_entry_cap_and_cancellation`
  - 以及全部 8 项 P0 原子保存、外部修改冲突检测与 Windows Job Object 进程树回收测试
- `pinara`（3/3 通过，新增 1 项 E-02 端到端 GPUI 集成测试并包含真实 `window.draw(cx)` 布局绘制）：
  - `workspace_file_tree_lazy_load_multi_tab_isolation_dedup_and_dirty_close_guard`（覆盖中文与空格目录、根层异步扫描与 `.git` 过滤、子目录懒加载展开、3 文件多标签打开与 `main.c` 重名消歧、斜杠差异路径去重、跨标签独立文本缓冲与独立 Undo/Redo、切走标签期间后台原子保存、未保存关闭拦截/取消/保存并关闭、切换第二工作区目录）
  - `open_chinese_ime_crlf_undo_repeated_save_and_reopen`（P0 回归通过）
  - `workbench_runs_and_cancels_process_without_blocking_ui`（P0 回归通过）

### 5.3 真实 Windows 桌面窗口实测

- 首次实测捕获 Windows MSVC Debug 主线程 1 MiB 栈溢出（`exit_code=-1073741571` / `0xC00000FD`），根因为单函数内嵌全部组件临时值；将各面板拆分为 `#[inline(never)] -> AnyElement` 后彻底解决。
- 修复后实测最终二进制 `target\debug\pinara.exe`：
  - 目录参数 `fixtures\projects\stm32_minimal_c`：`opened=True`，HWND `13896008`，Debug 启动 `1607 ms`，Private Bytes `78.2 MiB`，`WM_CLOSE` 正常退出（`closed_clean=True`，`exit_code=0`）。
  - 文件参数 `fixtures\projects\stm32_minimal_c\main.c`：`opened=True`，HWND `1903520`，Debug 启动 `1496 ms`，Private Bytes `81.62 MiB`，`WM_CLOSE` 正常退出（`closed_clean=True`，`exit_code=0`）。

## 6. 未验证项与已知限制

1. **硬件链路未验证**：本机无 STM32 开发板、探针与串口设备，烧录与真机调试均未执行。
2. **人工桌面交互手测待确认**：系统原生文件/文件夹选择框（`prompt_for_paths`）、鼠标拖拽分隔条调宽、右键菜单视觉定位、真实微软拼音输入法跨标签切换及 100%/200% 多屏缩放需人工在真实桌面交互确认。
3. **范围边界（按计划留给后续任务）**：
   - 窗口关闭时的未保存脏标签拦截与崩溃恢复快照、外部文件变更自动监听（`notify`）属于 **E-04**。
   - 非 UTF-8（如显式 GBK）编码打开/无损转换与另存为属于 **E-03**。
   - 最近工程列表持久化与应用布局恢复属于 **E-04 / 持久化阶段**。

## 7. 下一任务的输入

- 可继续进入 **E-03**（文档元数据增强、另存为、显式 GBK 等编码选择与无损保存校验）或 **E-04**（`notify` 外部文件变动监听、自身保存去重过滤、崩溃恢复快照与窗口退出保护）。
