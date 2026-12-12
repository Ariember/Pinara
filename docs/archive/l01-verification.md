# M2 / L-01 验证与交付报告：LSP 进程与协议 framing

> 任务 ID：L-01（依赖：R-01）  
> 验证日期：2026-12-09  
> 验证平台：Windows 11 专业版 x64（MSVC，`rustc 1.100.1`，`tokio 1.53.1`，`serde_json 1.0.157`，`windows-sys 0.59.0`）

## 1. 实现了什么

- `crates/pinara-core/src/lsp.rs`（新增，纯领域与协议逻辑，零 GPUI、零进程启动、零 I/O）：
  - **字节级 LSP Base Protocol framing**：
    - `encode_lsp_frame` 与增量状态机 `LspFrameDecoder`，严格按 **UTF-8 字节长度**（绝非字符数）编解码 `Content-Length: <n>\r\n\r\n<body>`；
    - 支持任意分片输入（含 1 字节逐字节喂入、头部与 `\r\n\r\n` 边界拆片、多字节中文/emoji 载荷中间拆片）与单次读取多条粘包报文；
    - ASCII 大小写不敏感匹配 `Content-Length`，允许 `Content-Type` 等扩展头，拒绝缺失/重复/非法 `Content-Length`、无冒号垃圾行、超限头部（默认 8 KiB）、超限单报文（默认 16 MiB）以及头/体未结束时的截断 EOF（`LspFramingError`）。
  - **JSON-RPC 2.0 报文模型与编解码**：
    - `JsonRpcId`（整型/字符串）、`JsonRpcError`（含标准 JSON-RPC 与 LSP 取消/失效错误码）、`JsonRpcRequest`、`JsonRpcResponse`（以 `Result<Value, JsonRpcError>` 精确区分 `"result": null` 与错误/缺失字段，完整支持 `shutdown` 响应）、`JsonRpcNotification`、`JsonRpcMessage`；
    - 完整区分客户端请求、服务端主动请求（如 `window/workDoneProgress/create`）、响应与单向通知。
  - **握手、URI、状态与安全 `clangd` 启动配置**：
    - `LspSessionId`、`LspPositionEncoding`（`Utf16` / `Utf8` / `Utf32`）、`LspLifecycleStatus`（覆盖状态栏所需的“语法高亮可用”“语言服务启动中”“索引中”“语言服务就绪”“语言服务失败”等状态）；
    - `build_initialize_params` / `parse_initialize_result`（优先解析 LSP 3.17 `capabilities.positionEncoding`，回退兼容 clangd `offsetEncoding`，缺省按协议回落 `utf-16`）；
    - `path_to_file_uri` / `file_uri_to_path`（剥离 Windows `\\?\` 前缀，规范盘符与中文/空格百分号编码）；
    - `ClangdLaunchConfig` / `validate_query_driver_path`：按开发方案第 6.2 节强制绑定单一 `--compile-commands-dir`，拒绝通配符（`*` / `?`）、相对路径与经 `extra_args` 绕过的 `--query-driver`，且不默认注入外部编译器 builtin headers 选项；
    - `LspStderrLogBuffer` / `LspStderrLine`：面向 LSP `stderr` 的独立有界环形日志缓冲（按行/字节上限淘汰并记录丢弃缺口）。
- `crates/pinara-engine/src/lsp/`（新增，后台异步传输与进程生命周期，零 GPUI）：
  - `transport.rs`：`LspFrameReader<R>` / `LspFrameWriter<W>`，将 `LspFrameDecoder` / `encode_lsp_frame` 包装到 Tokio `AsyncRead` / `AsyncWrite`，区分帧边界干净 EOF 与半帧截断错误。
  - `process.rs`：`spawn_lsp_process` / `LspProcessHandle` / `LspProcessPipes`，直接通过 `argv` 数组启动子进程（绝不经 shell），在 Windows 下以 `CREATE_SUSPENDED | CREATE_NO_WINDOW` 启动并挂入 `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` 的 `WindowsJobGroup` 后恢复主线程，确保 `clangd` 及其 `--query-driver` 派生的孙进程均受进程树回收约束。
  - `client.rs`：`LspClient` 与事件流 `LspServerEvent`：
    - 独立后台任务分工：有序 FIFO `stdin` 写入任务、`stdout` 协议帧读取任务、并发非阻塞有界 `stderr` 日志读取任务（复用 Windows 混合编码解码 `decode_process_output_mixed`）与进程退出监控任务；
    - 原子化 pending 请求注册（无快响应/崩溃竞态），支持按 `JsonRpcId` 乱序关联响应、单请求超时与 `CancelToken` 协作取消（自动发送 `$/cancelRequest`）、忽略超时/取消后迟到的过期响应、以及服务端异常退出或协议帧损坏时立即失败全部在途请求（不挂死）；
    - 优雅关闭序列 `shutdown()`（`shutdown` 请求 → `exit` 通知 → 关闭 `stdin` → 宽限等待 → 超时升级 Windows Job Object 进程树强杀），且最后一个 `LspClient` 句柄被 `Drop` 时由 `LspSessionGuard` 同步终止 Job Object 进程树，避免退出残留子进程/孙进程。
- 依赖变更：
  - `crates/pinara-core/Cargo.toml` 显式复用工作区既有锁定依赖 `serde_json = "=1.0.157"`（`Cargo.lock` 仅在 `pinara-core` 包记录新增一行 `"serde_json"` 引用，**零新增外部 crate，零版本漂移**），已同步更新 [baseline.md](../baseline.md)。

## 2. 精确运行命令

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo tree --depth 1 --locked -p pinara-core -p pinara-engine
cargo test --workspace --locked -- --test-threads=4
cargo test -p pinara-engine --locked --test lsp_process_framing
git diff Cargo.lock
```

## 3. 已执行检查与结果

- `cargo fmt --all -- --check`：通过
- `cargo clippy --workspace --all-targets --locked -- -D warnings`：通过（零错误、零告警）
- `cargo tree --depth 1 --locked -p pinara-core -p pinara-engine`：通过，确认 `pinara-core` 仅依赖 `encoding_rs`、`serde`、`serde_json`、`sha2`、`thiserror`（零 GPUI、零进程启动、零文件/串口 I/O）；`pinara-engine` 零 GPUI 依赖
- `cargo test --workspace --locked -- --test-threads=4`：**98/98 通过**（`pinara` 13、`pinara-core` 43、`pinara-engine --lib` 38、`pinara-engine --test lsp_process_framing` 4）。新增测试：
  - `pinara-core::lsp::tests`（7 项）：
    - `framing_uses_utf8_byte_length_not_char_count`
    - `decoder_reassembles_one_byte_chunks_and_multiple_coalesced_frames`
    - `decoder_rejects_malformed_headers_limits_and_truncated_eof`
    - `json_rpc_codec_handles_shutdown_null_result_and_rejects_invalid_envelopes`
    - `clangd_launch_config_enforces_restricted_query_driver_and_no_builtin_header_override`
    - `initialize_result_negotiates_position_encoding_and_file_uri_roundtrips_chinese_spaces`
    - `stderr_log_buffer_enforces_limits_reassembles_chunks_and_tracks_gaps`
  - `pinara-engine::lsp::transport::tests`（2 项）：
    - `async_transport_handles_fragmented_reads_and_coalesced_multi_messages`
    - `async_reader_reports_truncated_eof_as_framing_error`
  - `pinara-engine` 真实 Windows 子进程集成测试 `tests/lsp_process_framing.rs`（4 项，测试替身严格隔离在 `tests/`）：
    - `l01_real_process_fragmented_coalesced_out_of_order_cancel_timeout_stderr_and_shutdown`：真实子进程管道下验证 3 报文单次粘包（通知 + 服务端主动请求 + `initialize` 响应）、客户端回复服务端请求、5 字节分片传输中文与 emoji 载荷、乱序响应按 `id` 精确关联、`$/cancelRequest` 取消通知送达、超时后丢弃迟到过期响应且后续请求不串线、并发 `stderr` 有界淘汰与缺口标记，以及 `shutdown` → `exit` 优雅退出（退出码 0）；
    - `l01_server_crash_mid_request_fails_pending_immediately_without_hanging`：服务端在途崩溃（退出码 42）时立即返回 `LspError::ServerExited` 并切换至 `Failed` 状态；
    - `l01_malformed_stdout_garbage_surfaces_protocol_framing_error`：服务端往 `stdout` 写入非协议垃圾数据时立即上报 `LspServerEvent::ProtocolError(LspError::Framing(_))` 并切入 `Failed`；
    - `l01_hanging_shutdown_and_drop_reap_grandchild_processes_via_windows_job_object`：验证无响应服务端派生睡眠孙进程后，无论是 `shutdown()` 超时升级还是直接 `drop(client)`，Windows Job Object 均立即回收父进程与孙进程。
- 注：此前无 `--test-threads` 限制全并发运行 `cargo test --workspace --locked` 时，既有 R-02 时序敏感测试 `tools::tests::detects_not_found_directory_wrong_tool_nonzero_exit_and_timeout_errors` 在并行执行多组真实 CMake 构建时复现 `<6s` 耗时断言失败（与 B-03 报告记录一致）；限定 `--test-threads=4` 后全工作区 98/98 全部通过，且独立运行 `cargo test -p pinara-engine --locked --test lsp_process_framing` 4/4 通过。
- `git diff Cargo.lock`：仅在 `pinara-core` 依赖列表增加 `"serde_json"`（指向原已锁定的 `1.0.157`），无任何新增外部 crate。

## 4. 未验证项与已知限制

1. **真实 `clangd` 进程未验证**：本机未安装 `clangd`（`docs/baseline.md` 已记录 `NOT_FOUND`），当前进程与 framing 链路已通过 `tests/lsp_process_framing.rs` 的真实 Windows 子进程 stdio 管道与 Job Object 测试验证，待本机安装 `clangd` 后需结合 `L-02` / `L-03` 完成真实 `clangd` + `compile_commands.json` 联调。
2. **硬件链路未验证**：本任务属于 LSP 进程与协议 framing 底座，不涉及 STM32 开发板烧录与调试。
3. **文档增量同步与位置换算尚未接入**：`didOpen` / `didChange` / `didSave` / `didClose` 与 UTF-8/UTF-16 位置映射属于下一任务 **L-02**；编辑器补全、诊断、hover、跳转与状态栏展示属于 **L-03**（本轮未在正式 UI 暴露未就绪假状态）。

## 5. 下一步

- 继续 M2 语言服务链路：**L-02 文档同步与位置转换**（依赖 `E-03`、`L-01`，实现 `didOpen` / `didChange` / `didSave` / `didClose` 版本连续同步、UTF-8/UTF-16/UTF-32 位置与 Rope 字节/字符互转，以及 Unicode 与乱序响应防护测试）。
