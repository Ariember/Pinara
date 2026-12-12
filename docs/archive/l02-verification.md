# M2 / L-02 验证与交付报告：文档同步与位置转换

> 任务 ID：L-02（依赖：E-03、L-01）  
> 验证日期：2026-12-09  
> 验证平台：Windows 11 专业版 x64（MSVC，`rustc 1.100.1`，`gpui-kit 0.13.0`，`tokio 1.53.1`，`serde_json 1.0.157`）

## 1. 实现了什么

- **`crates/pinara-core/src/lsp_position.rs`**（新增，纯领域位置转换算法，零 GPUI、零 I/O）：
  - 定义 `LspPosition`、`LspRange`、`EditorCharPosition`（匹配 `gpui-base 0.13.0` 0-based Unicode `char` 列索引）、`DisplayPosition`（含 tab 步长与东亚/emoji 双宽字符显示列）及 `TextByteEdit`（LF 归一化 UTF-8 字节增量编辑）；
  - 实现基于行起始字节偏移二分查找的 `LineIndex` 及单行无分配辅助函数（`line_byte_offset_to_lsp_col`、`line_lsp_col_to_byte_offset`、`line_char_index_to_lsp_col`、`line_lsp_col_to_char_index`、`line_byte_offset_to_display_col`、`line_display_col_to_byte_offset`）；
  - 完整按协商结果支持 **UTF-16 / UTF-8 / UTF-32** 三种 `LspPositionEncoding`，严格区分 Rust `char` 数、UTF-16 代理对码元数与 UTF-8 字节数；
  - 遵循 LSP 3.17 边界安全语义：越界行号/列号安全钳位、CRLF 行尾剥离不落入 `\r\n` 中间、UTF-16 落在代理对中间或 UTF-8 落在多字节字符中间时自动对齐到合法 UTF-8 字符边界，绝不 panic。
- **`crates/pinara-core/src/lsp.rs`**（扩展）：
  - 新增 `LspTextDocumentSyncKind`（`None` / `Full` / `Incremental`）与 `LspTextDocumentSyncCapabilities`；
  - `parse_initialize_result` 新增解析 LSP 3.17 `capabilities.textDocumentSync`（兼容整型与 `TextDocumentSyncOptions` 对象及 `save.includeText`）。
- **`crates/pinara-core/src/lsp_sync.rs`**（新增，确定性无 I/O 文档同步状态机与过期响应校验）：
  - 实现 `lsp_language_id_for_path`（仅向 clangd 同步 C/C++ 源与头文件）、`LspTextDocumentContentChangeEvent`、`LspSyncNotification`（`didOpen` / `didChange` / `didSave` / `didClose` 标准 LSP 3.17 报文构造）以及用于等价性验证的 `apply_lsp_content_change`；
  - 实现 `LspDocumentSyncTracker`：
    - 按顺序排队并合并多次编辑（`queue_byte_edits` + `flush_pending_edits`），绝不丢弃任何 `didChange`，合并后生成版本严格连续（`1, 2, 3, ...`）且语义等价的顺序增量 `contentChanges`，并在超出 `max_incremental_edits_per_change`、服务端仅支持 `Full` 或字节边界/快照不一致时切换为受控全文同步；
    - 贯彻开发方案第 5.3 节编码范围：非 UTF-8（GBK / GB18030 / UTF-16）文档标记为 `SkippedNonUtf8` 并保留兼容提示，在用户转换为 UTF-8 或另存为 UTF-8 后自动触发 `didOpen`；
    - 支持 `Save As`（`didClose(old_uri)` → `didOpen(new_uri)`）、IME 预编辑期拦截 `didSave`（未提交内容绝不视为已保存）、迟到保存完成不误报更新文本；
    - 支持 `clangd` 崩溃重启重同步（`reset_for_restarted_session`），立即按确定性顺序重发全部已打开文档的 `didOpen(version = 1)`，完整保留内存中未保存编辑；
    - 实现 `LspTargetStamp`、`LspDocumentStamp`、`LspRequestKind`、`LspFreshnessVerdict`：`check_response_freshness` 与 `check_publish_diagnostics_freshness` 统一校验工程（`WorkspaceId` + `WorkspaceEpoch`）、会话（`LspSessionId`）、目标配置（`target_key`）、文档版本、LSP 版本及同类型请求单调序号，拦截乱序与过期响应。
- **`crates/pinara-engine/src/lsp/client.rs` & `sync.rs`**（后台异步编排，零 GPUI）：
  - 在 `LspClient` 中拆分 `start_request`（原子注册 pending 并同步入队 FIFO `stdin` 通道）与 `LspPendingRequest::wait`（含超时、取消与 `Drop` 自动清理），消除并发请求与后续 `didChange` 之间的线序竞态；
  - 新增 `LspDocumentSynchronizer`、`LspInFlightDocumentRequest`、`LspValidatedResponse`，统一编排 `open_document`、`queue_byte_edits`、`flush_pending_edits`、`apply_byte_edits`、`apply_full_text_change`、`save_document`、`close_document`、`update_document_identity`、`reattach_restarted_client`、`dispatch_document_request`、`validate_response` 与 `check_publish_diagnostics_freshness`。
- **`apps/pinara/src/editor/mod.rs` & `apps/pinara/src/app.rs`**（锁定版 `gpui-kit 0.13.0` 桥接与 IME 保存防护，未暴露假 LSP UI 状态）：
  - 基于 `gpui-base 0.13.0` 实测 API（`EditorState::is_composing()`、`InputEditsEvent`、`Position`）在 `EditorAdapter` 上实现 `is_composing`、`cursor_lsp_position`、`editor_position_to_lsp_position`、`lsp_position_to_editor_position`、`lsp_range_to_editor_positions`、`jump_to_lsp_position` 与 `input_edits_event_to_byte_edits`；
  - 在 `save_document_with_options` 与 `save_document_as` 中增加 IME 预编辑防护：存在未提交预编辑时拒绝落盘并提示用户先提交或取消预编辑。
- **依赖变更**：**零新增依赖**，`Cargo.lock` 无任何变更。

## 2. 精确运行命令

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo tree --depth 1 --locked -p pinara-core -p pinara-engine
cargo test -p pinara-engine --locked --test lsp_document_sync
cargo test -p pinara --locked l02_editor_adapter_bridges_unicode_lsp_positions_incremental_edits_and_ime_guard
cargo test --workspace --locked -- --test-threads=4
git diff --stat Cargo.lock
```

## 3. 已执行检查与结果

- `cargo fmt --all -- --check`：通过
- `cargo clippy --workspace --all-targets --locked -- -D warnings`：通过（零错误、零告警）
- `cargo tree --depth 1 --locked -p pinara-core -p pinara-engine`：通过，确认三包依赖边界不变（`pinara-core` 零 GPUI / 进程 / I/O；`pinara-engine` 零 GPUI）
- `git diff --stat Cargo.lock`：无改动（零新增依赖）
- `cargo test --workspace --locked -- --test-threads=4`：**109/109 通过**（`pinara` 14、`pinara-core` 50、`pinara-engine --lib` 38、`pinara-engine --test lsp_document_sync` 3、`pinara-engine --test lsp_process_framing` 4）。本轮新增测试（11 项）：
  - `pinara-core::lsp_position::tests`（2 项）：
    - `unicode_cjk_emoji_and_zwj_convert_accurately_across_utf8_utf16_utf32_and_display`
    - `mid_surrogate_mid_utf8_clamping_and_crlf_boundaries_never_panic`
  - `pinara-core::lsp_sync::tests`（5 项）：
    - `incremental_and_coalesced_unicode_edits_replay_byte_identical_with_consecutive_versions`
    - `coalescing_limit_and_invalid_offsets_fall_back_to_controlled_full_sync`
    - `non_utf8_skips_sync_until_converted_and_ime_composing_blocks_did_save`
    - `stale_and_out_of_order_responses_and_crash_restart_resync_are_enforced`
    - `parses_initialize_text_document_sync_numeric_and_object_forms`
  - `pinara-engine` 真实 Windows 子进程集成测试 `tests/lsp_document_sync.rs`（3 项，测试替身严格隔离在 `tests/`，使用独立 .NET UTF-16/UTF-8 编码实现服务端文档镜像重放）：
    - `l02_unicode_incremental_coalesced_sync_and_position_conversion_utf16_and_utf8`：双编码（`utf-16` 与 `utf-8`）真实管道验证中文、emoji（`😀`/`🚀`/`✅`）、ZWJ 组合 emoji（`👨‍👩‍👧‍👦`）、组合音标（`e\u{0301}`）与 `\t` 场景下的单次增量编辑、3 编辑合并批次、超阈受控全文回退、版本号严格连续（`[1, 2, 3, 4]`）、IME 预编辑期拦截 `didSave`、正常 `didSave` 与 `didClose`；
    - `l02_out_of_order_responses_version_bump_and_publish_diagnostics_staleness`：验证同版本并发补全乱序返回时旧请求被判定为 `SupersededRequest`、在途请求后发生编辑时迟到响应被判定为 `StaleDocumentVersion`，以及 `textDocument/publishDiagnostics` 的旧版本与错误目标配置被准确过滤；
    - `l02_non_utf8_gating_save_as_and_crash_restart_resync_preserves_unsaved_edits`：验证 GBK 文档跳过同步、转 UTF-8 自动 `didOpen`、`Save As` 先 `didClose` 后 `didOpen`，以及服务端中途崩溃后重启并切到新会话与新编码时，内存中未保存编辑完整重同步至新服务端（`version = 1`）且旧会话响应被拒收为 `StaleSession`。
  - `pinara` 真实 GPUI 编辑器测试（1 项）：
    - `app::tests::l02_editor_adapter_bridges_unicode_lsp_positions_incremental_edits_and_ime_guard`：在真实 `EditorState` 上验证中文 + emoji 后的 UTF-16/UTF-8/UTF-32 光标跳转与范围转换、IME 未提交预编辑不触发 `didChange` 且被保存链路拦截、提交与 `Undo` 后通过 `InputEditsEvent` 重放与模拟服务端逐字节一致。

## 4. 未验证项与已知限制

1. **真实 `clangd` 进程联调未验证**：本机尚未安装 `clangd`（`docs/baseline.md` 已记录 `NOT_FOUND`）；本轮已通过独立 .NET UTF-16/UTF-8 服务端镜像在真实 Windows 子进程 stdio 管道上完成协议级与位置编码等价性验证，待安装 `clangd` 后将在 **L-03** 中与真实 `compile_commands.json` 一并联调。
2. **硬件链路未验证**：本任务聚焦 LSP 文档同步与位置转换，不涉及 STM32 开发板烧录与真机 GDB 调试。
3. **补全/悬停/跳转/clangd 诊断 UI 展示尚未接入**：属于下一任务 **L-03**，本轮未在正式工作台 UI 暴露未就绪假状态。

## 5. 下一步

- 继续 M2 语言服务闭环：**L-03 补全、诊断、hover、跳转**（依赖 `L-02`、`B-01`，接入 `clangd` 按工程/目标生命周期管理、状态栏四态展示、`publishDiagnostics` 与 GCC 诊断分源展示、hover/补全/跳转交互，以及真实 STM32 工程与 `compile_commands.json` 联调验证）。
