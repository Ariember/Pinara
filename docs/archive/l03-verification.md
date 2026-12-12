# M2 / L-03 验证与交付报告：补全、诊断、hover、跳转

> 任务 ID：L-03（依赖：L-02、B-01）  
> 验证日期：2026-12-09  
> 验证平台：Windows 11 专业版 x64（MSVC，`rustc 1.100.1`，`gpui-kit 0.13.0`，`lsp-types 0.97.0`，`tokio 1.53.1`，`serde_json 1.0.157`）

## 1. 实现了什么

- **`crates/pinara-core/src/lsp_features.rs`、`lsp.rs`、`diagnostics.rs` & `lib.rs`**（纯领域协议与绑定规划，零 GPUI、零 I/O）：
  - 扩展 `build_initialize_params` 与 `parse_initialize_result`，协商 `completion`（显式声明 `snippetSupport: false`、`insertReplaceSupport: true`、`deprecatedSupport: true`）、`hover`（`markdown`/`plaintext`）、`definition`（`linkSupport: true`）、`publishDiagnostics`（`relatedInformation`/`versionSupport`/`tagSupport`），提取 `LspServerFeatureCapabilities`（含 `completion_trigger_characters`）；
  - 实现 LSP 3.17 类型化请求构造与响应解析：`build_completion_params` / `parse_completion_response`（兼容 `CompletionItem[]` 与 `CompletionList`，并对服务端残留 snippet 占位符提供 `strip_lsp_snippet_placeholders` 清理）、`build_hover_params` / `parse_hover_response`（兼容 `MarkupContent` / `MarkedString` / 数组）、`build_definition_params` / `parse_definition_response`（兼容 `Location` / `Location[]` / `LocationLink[]` 及 `file://` 路径解析）、`parse_publish_diagnostics_params` 与 `parse_work_done_progress`（`$/progress` `begin`/`report`/`end`）；
  - 为 `BuildDiagnostic` 增加向后兼容的精确结束位置字段 `end_line` / `end_column`，实现 `lsp_diagnostics_to_build_diagnostics`，基于 `LineIndex` 与协商后的 `LspPositionEncoding`（UTF-16 / UTF-8 / UTF-32）将 `clangd` 诊断范围精准转换为 1-based Unicode `char` 列号（`ColumnUnit::Char`），统一标记为 `DiagnosticSource::Clangd`；
  - 实现 `plan_clangd_binding` 与 `describe_header_inference`，严格落位开发方案第 6.2 节编译配置一致性：
    - 未信任工作区禁止自动启动 `clangd` 与 `--query-driver`；
    - 校验选定 Preset 与当前 File API 快照一致及 `<build_dir>/compile_commands.json` 有效，防止切换目标/Preset 后在无匹配编译数据库时谎报语义配置已切换；
    - `--query-driver` 仅收集已确认的绝对编译器路径（来自 File API `toolchains` 与已确认的 Arm GCC），禁止磁盘通配符 `*`；
    - 显式暴露 `compile_commands.json` 多命令冲突文件告警，并为打开的 `.h`/`.hpp` 头文件生成编译参数推断来源说明。
- **`crates/pinara-engine/src/lsp/service.rs` & `mod.rs`**（后台异步 `LspService` Actor 编排器，零 GPUI）：
  - 提供可克隆异步句柄 `LspServiceHandle` 与非阻塞只读快照 `LspSessionSnapshot`（UI 回调零 `block_on`），通过单一 FIFO Actor 保证文档同步（`didOpen`/`didChange`/`didSave`/`didClose`/重命名/编码切换）与特征请求（`request_completion`/`request_hover`/`request_definition`）严格保序；
  - 启动握手可取消（避免快速切换 Preset/工作区造成竞态），并自动响应服务端发起的 `window/workDoneProgress/create`，依据 `$/progress` 实时在 `语言服务就绪` 与 `索引中` 之间切换；
  - 对收到的 `textDocument/publishDiagnostics` 校验工作区、会话、目标与版本新鲜度，丢弃过期推送；
  - 后台维护 `tracked_open_docs` 最新内存提交文本镜像，服务端意外崩溃后保留所有未保存打开文档，重启会话时自动重发 `didOpen(version = 1)` 完整重同步。
- **`apps/pinara/src/editor/lsp_bridge.rs` & `editor/mod.rs`**（锁定版 `gpui-kit 0.13.0` 编辑器 Provider 接入）：
  - 实现 `EditorLspBridge`，对接 `gpui-base 0.13.0` 原生 `CompletionProvider`、`HoverProvider`、`DefinitionProvider` 与 `ShowDocumentHandler`；
  - 严格处理坐标语义差异：发出请求前通过 `LineIndex` 将编辑器字节偏移转为协商后的 `LspPositionEncoding`，收到响应后将 `TextEdit`、`Hover::range`、`LocationLink::origin_selection_range` 转为 `gpui-base` 所需的 0-based Unicode `char` 坐标；跨文件与同文件跳转均由 `ShowDocumentHandler` 路由至工作台按目标文档与协商编码精准定位；
  - 升级 `EditorAdapter::set_diagnostics` 优先使用 `end_line`/`end_column` 渲染精确范围波浪下划线。
- **`apps/pinara/src/panels/diagnostics.rs`、`lsp_status.rs`、`build_output.rs`、`workbench/mod.rs` & `app.rs`**：
  - 问题面板与编辑器内联诊断实现**构建来源（CMake/GCC/LD/Ninja）与 `clangd` 来源严格分源存储与过滤**（新增 `全部来源` / `构建` / `clangd` 过滤按钮，修复语法错误时仅清除对应 URI 的 `clangd` 诊断而不误删构建诊断；切换工作区时彻底清空前一工程的 `clangd` 诊断）；
  - 状态栏展示真实生命周期状态（`LSP: 语法高亮可用` / `LSP: 语言服务启动中` / `LSP: 索引中` / `LSP: 语言服务就绪` / `LSP: 语言服务失败`），点击打开底部新增的 **`语言服务`** 面板，展示编译数据库绑定目录、Preset/目标、受限 `--query-driver`、编译命令冲突告警、头文件推断来源、有界 `stderr` 日志与 **启动/重启语言服务** / **停止语言服务** 操作；
  - 为每个打开标签页（含崩溃恢复标签页）接入 `InputEditsEvent` 实时增量编辑同步（跳过 IME 预编辑与程序重载）、保存/另存为/编码切换/关闭同步，并注册避开中文输入法冲突的快捷键：`Alt+/` 与 `Ctrl+Alt+Space`（触发补全）、`Ctrl+Shift+H`（显示悬停）、`F12`（跳转定义，同时支持 `Ctrl+左键`）、`Ctrl+Shift+Y`（打开语言服务面板）。
- **依赖与边界变更**：
  - 仅在 `apps/pinara/Cargo.toml` 直接声明 `lsp-types = "=0.97.0"`（复用 `gpui-kit 0.13.0` 已在 `Cargo.lock` 锁定的版本，**零新增外部 crate 下载**）；`pinara-core` 与 `pinara-engine` 依赖边界保持不变（零 GPUI、零新增依赖），已同步记录至 [baseline.md](../baseline.md)。

## 2. 精确运行命令

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo tree --depth 1 --locked -p pinara-core -p pinara-engine -p pinara
git diff Cargo.lock
cargo test -p pinara-core --locked
cargo test -p pinara-engine --locked --test lsp_features
cargo test -p pinara --locked l03_ -- --test-threads=1
cargo test --workspace --locked -- --test-threads=4
```

## 3. 已执行检查与结果

- `cargo fmt --all -- --check`：通过
- `cargo clippy --workspace --all-targets --locked -- -D warnings`：通过（零错误、零告警）
- `cargo tree --depth 1 --locked -p pinara-core -p pinara-engine -p pinara`：通过，确认三包依赖边界清晰（`pinara-core` 零 GPUI / 进程 / I/O；`pinara-engine` 零 GPUI；`lsp-types 0.97.0` 仅由 `pinara` 复用）
- `git diff Cargo.lock`：仅在 `pinara` 包下新增 1 行对既有锁定版本 `lsp-types 0.97.0` 的边引用，无任何新增外部 crate
- `cargo test --workspace --locked -- --test-threads=4`：**117/117 全部通过**（`pinara` 16、`pinara-core` 54、`pinara-engine --lib` 38、`pinara-engine --test lsp_document_sync` 3、`pinara-engine --test lsp_features` 2、`pinara-engine --test lsp_process_framing` 4）。本轮新增自动化测试（8 项）：
  - `pinara-core::lsp_features::tests`（4 项）：
    - `parses_completion_hover_definition_and_strips_snippets`
    - `converts_utf16_publish_diagnostics_after_cjk_and_emoji_to_exact_char_columns`
    - `parses_work_done_progress_lifecycle`
    - `plan_clangd_binding_enforces_trust_gate_compile_commands_and_restricted_query_driver`
  - `pinara-engine` 真实 Windows 子进程集成测试 `tests/lsp_features.rs`（2 项，测试替身严格隔离在 `tests/`）：
    - `l03_service_progress_diagnostics_completion_hover_definition_and_utf16_unicode`：在真实 Windows stdio 管道 + Job Object 上验证 `window/workDoneProgress/create` 与 `$/progress` 索引状态流转、中文注释 + emoji 后 UTF-16 `publishDiagnostics` 精准转换与修复后清除、补全 snippet 清理、hover 与跨文件 `LocationLink` 定义返回；
    - `l03_service_stale_out_of_order_cancellation_and_crash_restart_preserves_unsaved_edits`：验证同版本并发补全乱序返回时旧请求被判定为 `SupersededRequest`，以及服务端崩溃后未保存编辑完整保留并在重启后自动重同步至新会话。
  - `pinara` 真实 GPUI 窗口端到端集成测试（2 项）：
    - `app::tests::l03_workbench_lsp_lifecycle_dual_source_diagnostics_completion_hover_definition_and_restart`：在真实 `PinaraWorkbench` 窗口中验证状态栏 `语法高亮可用` → `语言服务就绪` → 崩溃 `语言服务失败` → 重启恢复、GCC 与 `clangd` 诊断分源共存/过滤/修复清除、真实 `EditorState` hover 浮层与补全菜单插入、跨文件 `F12` 异步打开 `Inc/board.h` 并精准定位中文 + emoji 后目标列号、崩溃重启保留未保存编辑不覆写磁盘、以及切换工作区彻底清空旧工程诊断；
    - `app::tests::l03_stm32_fixture_cmake_compile_commands_clangd_binding_plan`：在 `fixtures/projects/stm32_minimal_c/` 副本上运行真实 `CMake + Ninja + Arm GCC` 配置生成真实 `compile_commands.json` 与 File API 快照，验证受限 `--query-driver=<arm-none-eabi-gcc>` 规划与头文件推断说明，并确认本机未安装 `clangd` 时工作台诚实保持 `LSP: 语法高亮可用`。

## 4. 待补的工程验收

需要一份真实 STM32 CubeMX/HAL 工程，核对后台索引、芯片宏和 HAL/CMSIS 跨文件跳转。下节保留最小固件的实测条件。

## 5. STM32F103 最小固件与真实 clangd（2026-12-11）

Windows 上使用 clangd 23.1.7、Arm GNU GCC 15.3.1 和 Debug preset 构建基准固件。通过 Pinara 的 `LspService` 打开 `main.c` 后，clangd 按 CMake 的编译数据库定义了 `__ARM_ARCH_7M__`。在未保存缓冲区加入未定义标识符产生了对应诊断，撤销该行后诊断清空。在 include 名称上请求定义，返回磁盘上实际存在的 `stdint.h`。本用例显式传入本机工具路径。

~~~powershell
Push-Location fixtures/projects/stm32f103_minimal_c
cmake --preset Debug
cmake --build --preset Debug
Pop-Location
$env:PINARA_CLANGD = 'C:\Program Files\LLVM\bin\clangd.exe'
$env:PINARA_ARM_GCC = (Get-Command arm-none-eabi-gcc).Source
cargo test --locked -p pinara-engine --test lsp_features real_clangd_uses_stm32_compile_commands -- --ignored --exact
~~~
