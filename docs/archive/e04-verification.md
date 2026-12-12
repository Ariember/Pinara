# M1 / E-04 验证与交付报告：外部改动监听与崩溃恢复快照

> 任务 ID：E-04（依赖：E-03）  
> 验证日期：2026-12-09  
> 验证平台：Windows 11 专业版 x64（MSVC，`rustc 1.100.1`，`gpui-kit 0.13.0`，150% DPI）

## 1. 目标与用户操作

在 E-03 文档元数据、无损编解码与原子保存基础上，补齐实时外部文件改动监听（带自身保存去重防循环）、差异对比、崩溃恢复快照持久化与启动选择恢复、以及窗口关闭未保存保护。

支持的用户操作：
- **实时外部改动监听与自身保存防循环**：后台 `notify` 监听器监视工作区与所有已打开文档父目录（覆盖工作区外文件及 Windows 原子重命名替换）；本应用执行保存或另存为时通过 `begin_self_write` / `finish_self_write` 与 SHA-256 磁盘指纹双重去重，彻底避免“保存—监听—重复重载”循环，并过滤 `.pinara-tmp-*` 与 `.git` / `target` 等忽略目录。
- **干净文档外部改动同步 & 脏文档防覆盖保护**：
  - 无未保存修改的文档在磁盘被外部程序（如 CubeMX / Git）改写后，自动安全重载并保持稳定 `DocumentId`（不抢占其他活跃标签焦点）；
  - 有未保存修改的文档遇到外部改动时绝不覆盖本地编辑，在标签栏显示 `!`、面包屑显示 `[外部已修改]` 并弹出 `DocumentBanner::ExternalModified`，提供「对比差异」「重新加载磁盘」「另存为...」「强制覆盖保存」「忽略」入口；
  - 已打开文档被外部删除或移走时保留内存缓冲、标为脏状态并立即触发恢复快照，弹出 `DocumentBanner::ExternalDeleted` 提供「重新保存到原路径」「另存为...」「关闭标签」「忽略」。
- **有界文本差异对比**：外部冲突横幅、面包屑「对比磁盘差异」与恢复快照横幅均支持后台计算当前缓冲/快照与当前磁盘文件的行级差异摘要并输出到底部输出面板。
- **崩溃恢复快照与启动显式选择恢复**：
  - 文档变脏后按防抖间隔在后台异步原子写入版本化 JSON 快照（`schema_version = 1`）至平台应用状态目录（Windows `%LOCALAPPDATA%\Pinara\state\recovery`，支持 `PINARA_STATE_DIR` 覆盖），永不写入用户工程目录，永不自动修改原源文件；
  - 正常保存清理脏状态或用户显式放弃关闭时自动删除对应恢复快照；启动扫描执行过期（14 天）与上限（64 份）保留策略、清理残留 `.pinara-tmp-*` 临时文件，并对损坏 JSON 或未知 schema 版本给出明确日志告警而非崩溃；
  - 启动发现异常退出遗留快照时显示顶部崩溃恢复横幅，明确标注原文件关系（磁盘未变动 / 原磁盘文件已被外部修改 / 原磁盘文件已删除或移动），提供「恢复到编辑器」「对比差异」「丢弃快照」「稍后处理」；恢复载入后仍标记为未保存脏状态并保留崩溃前基线指纹，若重启前磁盘曾被外部改写，用户后续保存仍触发 `ExternalConflict` 二次保护。
- **窗口关闭未保存拦截（`on_window_should_close`）**：点击窗口关闭或收到 `WM_CLOSE` 时，若无未保存标签则清理后台服务并立即退出；若有未保存标签则立即刷新恢复快照并拦截关闭，弹出确认横幅供用户选择「保存并退出」「放弃更改并退出」或「取消」，任一文件保存失败（如只读/有损编码/外部冲突）则自动取消退出并保留窗口处理错误。

## 2. 依赖的工程 / 工具 / 硬件

- 样本工程：`fixtures/projects/stm32_minimal_c/` 及自动化测试创建的真实临时工程目录与隔离状态目录。
- 依赖变更：在 `Cargo.toml` 与 `crates/pinara-engine/Cargo.toml` 显式引入 `notify = "=9.0.0"`、`serde_json = "=1.0.157"`、`dirs = "=6.0.0"`（三者均直接复用原 `Cargo.lock` 既有锁定版本，零新增外部 crate 或版本漂移）；`pinara-core` 零新增依赖，继续保持零 GPUI、零文件 I/O、零进程与零监听的纯领域边界。
- 硬件依赖：无（本任务属于编辑器与后台持久化/监听底座，**硬件链路未验证**）。

## 3. 修改范围

- `Cargo.toml`、`Cargo.lock`、`crates/pinara-engine/Cargo.toml`、`docs/baseline.md`：
  - 将已锁定的 `notify`、`serde_json`、`dirs` 纳入 `pinara-engine` 直接依赖并更新基线说明。
- `crates/pinara-core/`（纯领域模型）：
  - `src/recovery.rs`（新增）：`RECOVERY_SCHEMA_VERSION`、`ExternalChangeKind`、`RecoverySnapshot`、`RecoveryDiskRelation`、`PendingRecoveryItem`、`recovery_snapshot_id_for_path`、`validate_recovery_snapshot`、`TextDiffSummary`、`summarize_text_diff` 及 3 项单元测试。
  - `src/document.rs`：`DocumentMeta` 新增 `external_change_kind` 及 `mark_external_change` / `clear_external_change` 方法。
  - `src/error.rs`：新增 `UnsupportedSchemaVersion`、`RecoverySnapshotCorrupted`、`FileWatch`。
  - `src/lib.rs`：导出全部新增类型与纯函数。
- `crates/pinara-engine/`（后台异步引擎，零 GPUI）：
  - `src/persistence/mod.rs`（新增）：`RecoveryStore`（平台状态目录解析、原子写盘、删除、启动扫描与过期/超限/临时文件保留策略、损坏与未知版本容错、磁盘指纹关系检测）与 `diff_buffer_against_disk`，附 2 项异步测试。
  - `src/watcher.rs`（新增）：`FileWatchService`（锁定版 `notify 9.0.0` `ReadDirectoryChangesWatcher`、防抖合并、父目录引用计数监听、`SelfWriteRecord` + SHA-256 双重自身写入抑制、`.pinara-tmp-` 与忽略目录过滤、工作区 epoch 关联、干净取消与退出释放句柄），附 2 项真实 Windows 监听异步测试。
  - `src/document_io.rs`、`src/lib.rs`：向同包暴露 `read_disk_metadata` 与 `replace_file` 原子替换原语并导出 `persistence` / `watcher` 模块。
- `apps/pinara/`（GPUI 工作台 UI，严格基于 `gpui-kit 0.13.0` 源码 API）：
  - `src/workbench/mod.rs`：新增 `WorkbenchConfig`、扩展 `PendingCloseConfirm.close_window_after`、`DocumentBanner::ExternalModified` 与 `DocumentBanner::ExternalDeleted`。
  - `src/app.rs`：接入 `PinaraWorkbench::new_with_config`、`FileWatchService` 事件消费、`RecoveryStore` 防抖落盘与启动扫描恢复、`compare_tab_with_disk` / `compare_pending_recovery_with_disk`、`on_window_should_close` 脏窗口关闭保护、`Drop` 后台服务回收、所有新增横幅与操作区按 `#[inline(never)] -> AnyElement` 拆分以规避 Windows Debug 1 MiB 栈溢出；新增 2 组 E-04 端到端 GPUI 窗口集成测试。

## 4. 精确运行命令

```powershell
# 1) 格式与 Clippy 严格检查
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings

# 2) 全工作区自动化测试（core + engine + pinara GPUI 窗口集成测试）
cargo test --workspace --locked

# 3) 构建与三包依赖边界核查
cargo build --locked -p pinara
cargo tree -p pinara-core --depth 1
cargo tree -p pinara-engine --depth 1

# 4) 启动桌面工作台（可通过 PINARA_STATE_DIR 指定隔离状态目录）
cargo run --locked -p pinara -- fixtures/projects/stm32_minimal_c
```

## 5. 已执行验证与实际结果

### 5.1 静态检查、构建与依赖边界

- `cargo fmt --all -- --check`：**通过**
- `cargo clippy --workspace --all-targets --locked -- -D warnings`：**通过**（零错误零告警）
- `cargo build --locked -p pinara`：**通过**（零告警）
- `git diff Cargo.lock`：仅在 `pinara-engine` 依赖列表新增 `"dirs 6.0.0"`、`"notify"`、`"serde_json"` 3 行，无任何外部依赖版本漂移。
- 三包依赖边界复核：
  - `pinara-core`：`encoding_rs 0.8.44`、`serde 1.0.228`、`sha2 0.10.9`、`thiserror 2.0.20`
  - `pinara-engine`：`dirs 6.0.0`、`notify 9.0.0`、`pinara-core`、`serde_json 1.0.157`、`tokio 1.53.1`、`tracing 0.1.44`、`windows-sys 0.59.0`

### 5.2 自动化验证（39/39 通过）

- `pinara-core`（17/17 通过，新增 3 项）：
  - `snapshot_id_is_deterministic_across_windows_path_variants`
  - `recovery_snapshot_rejects_unknown_schema_version`
  - `text_diff_summary_reports_first_line_and_respects_preview_cap`
  - 以及全部 14 项既有 P0 / E-02 / E-03 单元测试
- `pinara-engine`（16/16 通过，新增 4 项）：
  - `persistence::tests::snapshot_write_scan_detects_unchanged_changed_and_missing_disk_files`
  - `persistence::tests::retention_policy_prunes_expired_excess_temps_and_tolerates_corrupt_or_future_schema`
  - `watcher::tests::self_atomic_save_is_suppressed_while_external_modify_and_delete_are_detected`（真实 Windows `ReadDirectoryChangesWatcher` 实测自身原子保存零误报、外部修改/删除实时上报）
  - `watcher::tests::workspace_watch_reports_external_file_creation_and_ignores_git_dir`
  - 以及全部 12 项既有 P0 / E-02 / E-03 引擎测试
- `pinara`（6/6 通过，新增 2 项端到端 GPUI 窗口集成测试，含多轮 `window.draw(cx)` 实际布局渲染）：
  - `e04_live_watch_suppresses_self_save_handles_external_modify_delete_and_diff`（覆盖自身编辑原子保存零循环重载 -> 干净文档外部改写安全自动重载且保持 `DocumentId` -> 脏文档外部改写保留本地缓冲并弹 `ExternalModified` 与行级差异输出 -> 外部删除文件保留缓冲弹 `ExternalDeleted` 并重新写回原路径）
  - `e04_crash_recovery_snapshot_across_restart_and_window_close_guard`（覆盖脏编辑防抖落盘快照且原文件零改动 -> `simulate_close()` 拦截脏窗口关闭并渲染确认横幅 -> 模拟异常退出且关闭期间外部 CubeMX 改写磁盘 -> 重启扫描发现快照并标注 `DiskChanged` 且绝不自动覆盖原文件 -> 对比快照与磁盘差异 -> 显式恢复到编辑器后保存触发 `ExternalConflict` 二次保护 -> 强制覆盖保存并自动清理快照 -> 干净窗口 `simulate_close()` 立即放行）
  - 以及全部 4 项既有 P0 / E-02 / E-03 GPUI 集成测试

### 5.3 真实 Windows 桌面窗口实测

- `target\debug\pinara.exe fixtures\projects\stm32_minimal_c`（隔离干净 `PINARA_STATE_DIR`）：
  - `opened=True`，HWND `395240`，启动 + 渲染驻留 `1955 ms`，Private Bytes `78.86 MiB`，`WM_CLOSE` 经 `on_window_should_close` 正常退出（`closed_clean=True`，`exit_code=0`）。
- `target\debug\pinara.exe fixtures\projects\stm32_minimal_c`（预置真实 v1 崩溃恢复快照以验证 `render_recovery_banner` 实窗绘制）：
  - `opened=True`，HWND `591594`，启动 + 渲染驻留 `1784 ms`，Private Bytes `78.87 MiB`，`WM_CLOSE` 正常退出（`closed_clean=True`，`exit_code=0`），原 `fixtures/projects/stm32_minimal_c/main.c` SHA-256 校验零变动，且 `%LOCALAPPDATA%\Pinara\state\recovery` 零测试污染。

## 6. 未验证项与已知限制

1. **硬件链路未验证**：本机无 STM32 开发板、探针与串口设备，烧录、串口与真机调试均未执行。
2. **人工桌面交互手测待确认**：真实桌面点击右上角 `×` 触发脏窗口关闭横幅后点击「保存并退出 / 放弃更改并退出」，以及外部编辑器并发保存大文件或网络盘（UNC）路径的交互表现，需人工桌面实测确认（UNC/网络盘监听按方案列入已知限制）。
3. **差异展示形态**：当前差异对比以有界行级摘要输出至底部输出面板，尚未构建独立并排 Diff 编辑器视图（首版 v0.1 以可靠定位与防覆盖为核心，后续按需增强）。
4. **Release 构建**：本轮未执行 `cargo build --release --locked -p pinara`，性能基准将在 M1 结束或专项性能测量时统一评估。

## 7. 下一任务的输入

- M1 编辑器文件可靠性链路（E-01 ~ E-04）已完整闭环，下一步可进入 **M1 / R-02（工具检测与设置界面）**（基于已实现的 `R-01` `ProcessRunner` 与 Windows Job Object，检测本机 CMake / Ninja / Arm GCC / Arm GDB / OpenOCD / clangd 多版本、缺失与错误路径，并持久化用户工具配置，为 M2 的 `B-01` CMake preset 与 File API 提供确定输入）。
