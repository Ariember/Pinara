# M2 / B-03 验证与交付报告：BuildArtifact 快照和哈希

> 任务 ID：B-03（依赖：B-02）  
> 验证日期：2026-12-09  
> 验证平台：Windows 11 专业版 x64（MSVC，`gpui-kit 0.13.0`，`CMake 4.4.2`，`Ninja 1.13.2`，`arm-none-eabi-gcc 15.3.1`）

## 1. 实现了什么

- `pinara-core/src/artifact.rs`（新增，纯函数，无 I/O）：
  - `BuildArtifact` 记录（对应开发方案 8.2：artifact_id、target_id、configure_preset、toolchain_fingerprint、build_directory、original/snapshot ELF 路径、elf_sha256、起止时间、source_state、configuration_digest、debug_info、diagnostics）。`workspace_id` 以 `workspace_root` 持久化，因为运行时 `WorkspaceId` 只在本次会话内有效。
  - `inspect_elf_debug_sections`：解析 ELF32/64 LE/BE 节头，识别 `.debug_info`/`.debug_line`，并检测 `.gnu_debuglink`、`*.dwo` 节或 DWARF 字符串中的 `.dwo` 引用（分离调试信息）。输入畸形或被截断时报告 `sections_parsed=false`，不会 panic。
  - `BuildArtifact::supports_full_source_debug()`：仅当 ELF 内嵌 DWARF 且无分离调试引用时为真。
  - `DiagnosticsSummary::from_output`：统计 `warning:`/`error:` 行。
  - `BuildFailureKind::ArtifactSnapshotFailed`、`BuildRunSummary.artifact`。
- `pinara-engine/src/persistence/artifact_store.rs`（新增）`ArtifactStore`：
  - 布局：`<cache>/elf/<sha256>.elf`（按内容哈希命名）与 `<cache>/records/<artifact_id>.json`。默认目录为 `%LOCALAPPDATA%\Pinara\cache\artifacts`，可用 `PINARA_CACHE_DIR` 覆盖。
  - `capture_sync`：读取 ELF 一次，同时完成哈希、节解析与快照，原子写入（临时文件 + `MoveFileExW` 替换）。内容相同则复用已有快照，不重写（快照可能正被调试会话占用）；已有快照哈希不符时会重写修复。
  - `pin()` → RAII `ArtifactPin`；`prune_sync` 保留最新 32 条记录及所有被 pin 的记录，再删除无记录、无 pin 引用的快照。记录与快照文件分别删除。
  - `verify_snapshot_sync`：使用前重新计算哈希（供 F-02“再次确认哈希”使用）；`list_records_sync` 跳过损坏文件，不删除。
- `pinara-engine/src/cmake/build.rs`：ELF 校验通过后（流程第 9 步）在 `spawn_blocking` 中执行快照，toolchain/configuration 指纹取自 `CMakeCache.txt`。快照失败判定为构建失败（`ArtifactSnapshotFailed`），因此不会替换“最近成功构建”。日志中写明 SHA-256、快照路径，以及缺少调试信息或引用分离调试信息的警告。
- `apps/pinara`：工作台持有 `ArtifactStore`（`WorkbenchConfig.artifact_cache_dir` 可覆盖），并对最近成功产物持有 pin（切换工作区时释放）。若构建期间源码有变动，在后台线程重写记录中的 `modified_during_build`。构建输出面板显示快照 SHA-256 与调试信息警告；构建失败时显示所保留快照的哈希与路径。
- 依赖：零新增，`Cargo.toml`/`Cargo.lock` 无变更（使用既有 `sha2`、`serde_json`、`dirs`）。

## 2. 精确运行命令

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
git diff Cargo.lock
```

## 3. 已执行检查与结果

- `cargo fmt --all -- --check`：通过
- `cargo clippy --workspace --all-targets --locked -- -D warnings`：通过
- `cargo test --workspace --locked`：**77/77 通过**（core 30、engine 35、pinara 12）。新增或扩展的测试：
  - `artifact::tests::detects_embedded_dwarf_split_debug_and_rejects_garbage`：合成 ELF32，覆盖内嵌 DWARF、已剥离、`.dwo`、debuglink 与截断等情况。
  - `artifact::tests::counts_warning_and_error_lines`
  - `persistence::artifact_store::tests::snapshot_is_content_addressed_immutable_pinned_and_pruned`：中文路径；同内容共享快照；原 ELF 被覆盖后快照不变；上限为 2 时被 pin 的记录不被清理，解除 pin 后清理；篡改快照被检测并在下次捕获时修复；损坏记录被跳过且不删除。
  - `cmake::build::tests::real_cmake_build_incremental_compile_and_link_failures`（扩展）：真实 Arm-GCC Debug 构建。两次成功构建共享同一快照，SHA-256 与磁盘 ELF 一致，target_id 来自 File API，且 `supports_full_source_debug()` 为真；编译失败后旧快照仍通过哈希校验。
  - `app::tests::b02_real_build_trust_gate_...`（扩展）：GUI 端到端测试。编译失败后 `last_successful_build.artifact` 被保留，pin 指向其哈希，快照通过校验。
- 首次全量运行时，既有 R-02 测试 `tools::tests::detects_not_found_directory_wrong_tool_nonzero_exit_and_timeout_errors` 失败一次：它断言耗时 < 6 s，而当时真实 CMake 构建在并行运行。单独运行 3/3 通过（约 1.15 s），全量重跑通过。判定为既有的时序脆弱测试，与本次改动无关。

## 4. 未验证项与已知限制

1. **硬件链路未验证**：快照尚未被烧录或调试实际使用（F-02、D-xx）。
2. **未在真实桌面窗口手测**：本轮执行时 `target\debug\pinara.exe` 被一个正在运行的 Pinara 进程占用，`cargo build -p pinara` 无法覆盖该文件，因此未启动窗口实测面板显示，仅由 GPUI 窗口集成测试的 `window.draw` 覆盖。
3. pin 只在本进程内有效；多个 Pinara 实例共享缓存时可能清理对方使用中的快照（代码中已有 `shortcut:` 注释）。
4. 分离 DWARF 检测基于 `.dwo` 字符串启发式，未解析 DW_AT_dwo_name，也不收集 `.dwo` 文件。
5. `source_state` 只记录 configure 情况与构建期间是否有改动，**未采集 Git 状态**；构建历史的 UI 浏览与“显式选择历史产物烧录”留给 F-02。
6. 保留策略只限制记录条数（32 条），没有按字节容量上限清理。

## 5. 下一步

- B-04 编译诊断导航；F-02 烧录前通过 `verify_snapshot_sync` 再次确认哈希，并对快照 ELF 持有 `ArtifactPin`。
