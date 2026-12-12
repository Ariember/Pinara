# M1 / E-03 验证与交付报告：文档元数据、编码处理与另存为

> 任务 ID：E-03（依赖：E-02）  
> 验证日期：2026-12-09  
> 验证平台：Windows 11 专业版 x64（MSVC，`rustc 1.100.1`，`gpui-kit 0.13.0`，150% DPI）

## 1. 目标与用户操作

在 E-02 文件树与多标签编辑器基础上，完善文档元数据模型，实现 BOM 优先检测、显式 GBK / GB18030 / UTF-16 LE / UTF-16 BE 编码打开与无损转换保存、混合换行与外部修改保存冲突恢复、以及保留稳定 `DocumentId` 与撤销栈的原子「另存为」。

支持的用户操作：
- **BOM 优先打开与非 UTF-8 显式解码**：自动识别 UTF-8 BOM、UTF-16 LE BOM、UTF-16 BE BOM；无 BOM 且非 UTF-8（如 Keil 旧工程 GBK 文件）时拒绝猜测编码，弹出解码横幅供用户显式选择 GBK / GB18030 / UTF-16 LE / UTF-16 BE 打开。
- **状态栏编码菜单**：点击状态栏「编码」按钮可选择「按指定编码重新加载（Reopen）」或「转换目标保存编码（Convert）」；对有未保存修改的文档重载前拦截确认；对非 UTF-8 文档明确标注“仅保证编辑兼容，clangd 语言服务以 UTF-8 为主”。
- **状态栏行尾菜单与混合换行保护**：点击状态栏「行尾」按钮选择 `CRLF` / `LF`；保存混合换行文件时阻止静默改写，弹出横幅让用户明确选择规范化为 CRLF 或 LF 并保存。
- **保存前无损编码预检**：保存或转换到 GBK 等窄字符集时，如包含无法无损表示的字符（例如 emoji `🚀`），在写入磁盘前拒绝保存并精确定位字符及行列号，提供「转为 UTF-8 并保存」或「以 UTF-8 另存为…」入口，原磁盘文件保持字节级完整。
- **另存为（`Ctrl+Alt+S` / 工具栏 / 标签右键 / 冲突横幅）**：调用系统原生保存对话框 `prompt_for_new_path`，通过同目录临时文件 + `MoveFileExW` 原子写入；成功后保持稳定 `DocumentId` 与撤销栈、更新标签路径与重名消歧、按新扩展名刷新语法高亮并在处于工作区内时刷新文件树；若目标路径已在另一标签打开则拒绝冲突覆盖。
- **保存失败与外部修改恢复**：保存遇到磁盘外部改动时阻止静默覆盖，弹出恢复横幅提供「重新加载磁盘」「另存为…」「强制覆盖保存」与「取消」；只读文件等 I/O 失败时保留原文件并自动清理临时文件。

## 2. 依赖的工程 / 工具 / 硬件

- 样本工程：`fixtures/projects/stm32_minimal_c/` 及自动化测试生成的真实临时目录（含 UTF-8/BOM/GBK/UTF-16/混合换行/只读文件样本）。
- 依赖变更：在工作区 `Cargo.toml` 与 `crates/pinara-core/Cargo.toml` 显式引入 `encoding_rs = "=0.8.44"`（复用 `Cargo.lock` 中原本已锁定的同版本，零新增外部 crate 或版本漂移），用于 `pinara-core` 纯内存显式编码的严格无损编解码。
- 硬件依赖：无（本任务为文档与编辑器层，**硬件链路未验证**）。

## 3. 修改范围

- `Cargo.toml`、`Cargo.lock`、`crates/pinara-core/Cargo.toml`、`docs/baseline.md`：
  - 将已锁定的 `encoding_rs = "=0.8.44"` 纳入 `pinara-core` 直接依赖并更新基线说明。
- `crates/pinara-core/`（纯领域模型，零 GPUI、零进程、零文件 I/O）：
  - `src/document.rs`：扩展 `TextEncoding`（UTF-8 / UTF-8 BOM / GBK / GB18030 / UTF-16 LE / UTF-16 BE，附 `default_new_file()`、`is_utf8()`、`lsp_compatibility_note()`）；扩展 `DocumentMeta`（新增 `path_key`、`disk_metadata: DiskFileMetadata { read_only, modified_unix_ms }`、`recovery_snapshot_id`、`lsp_binding: DocumentLspBinding`、`new_utf8`、`record_save_completed_with_metadata`、`record_save_as_completed`）；实现 `detect_bom`、`decode_document_auto`、`decode_document_with_encoding`、`check_lossless_encoding` 及严格无损 `encode_document_bytes`（遇不可编码字符返回精确字符与 1-based 行列号）。
  - `src/error.rs`：新增 `DecodeFailed`、`LossyEncoding`、`PathAlreadyOpenInAnotherTab`。
  - `src/workspace.rs`：新增 `TabStripModel::update_path`（保持 `DocumentId` 与标签顺序，更新路径键与重名消歧，并拒绝与其他已打开标签冲突）。
  - `src/lib.rs`：导出全部新增文档与编码类型/函数。
- `crates/pinara-engine/`（异步后台引擎，零 GPUI）：
  - `src/document_io.rs`：新增 `SaveResult`、`load_document`（BOM 优先 / 显式编码读取并采集只读属性与 mtime）、`save_document_atomic`（前置无损校验与混合换行拒绝、失败自动清理 `.pinara-tmp-*` 临时文件并保留原文件）与 `save_document_as_atomic`（同路径另存仍校验外部修改，新路径原子替换）。
- `apps/pinara/`（GPUI 工作台 UI，严格基于 `gpui-kit 0.13.0` 源码 API）：
  - `src/editor/mod.rs`：新增 `EditorAdapter::set_language_from_path`（另存为切换扩展名时更新高亮而不清空文本与撤销栈）。
  - `src/workbench/mod.rs`：新增 `DocumentBanner`（5 类交互恢复横幅）与 `SaveAsOptions`。
  - `src/app.rs`：接入 `SaveAs`（`Ctrl+Alt+S`）、工具栏「另存为」按钮、标签右键「另存为...」、面包屑 `[只读]` / `[非 UTF-8: 仅编辑兼容]` 标识、状态栏「编码」与「行尾」`DropdownMenu` 下拉菜单、5 类 `DocumentBanner` 恢复操作及 `#[inline(never)] -> AnyElement` 栈帧拆分；新增 E-03 端到端 GPUI 集成测试。

## 4. 精确运行命令

```powershell
# 1) 格式与 Clippy 严格检查
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings

# 2) 全工作区自动化测试（core + engine + pinara GPUI 窗口集成测试）
cargo test --workspace --locked

# 3) 构建与依赖边界核查
cargo build --locked -p pinara
cargo tree -p pinara-core --depth 1
cargo tree -p pinara-engine --depth 1

# 4) 启动桌面工作台（打开样本工程或指定文件）
cargo run --locked -p pinara -- fixtures/projects/stm32_minimal_c
```

## 5. 已执行验证与实际结果

### 5.1 静态检查与构建

- `cargo fmt --all -- --check`：**通过**
- `cargo clippy --workspace --all-targets --locked -- -D warnings`：**通过**（零错误零告警）
- `cargo build --locked -p pinara`：**通过**（零告警）
- `git diff Cargo.lock`：仅在 `pinara-core` 依赖列表增加 1 行 `"encoding_rs"`，无任何依赖版本变动。
- 三包依赖边界复核：
  - `pinara-core`：`encoding_rs 0.8.44`、`serde 1.0.228`、`sha2 0.10.9`、`thiserror 2.0.20`
  - `pinara-engine`：`pinara-core`、`tokio 1.53.1`、`tracing 0.1.44`、`windows-sys 0.59.0`

### 5.2 自动化验证（30/30 通过）

- `pinara-core`（14/14 通过，新增 4 项）：
  - `utf16_le_and_be_bom_auto_detected_and_roundtripped`
  - `explicit_gbk_roundtrip_and_lossy_rejection`（含精确字符 `'🚀'` 与 1-based 行列号 `3:9` 校验）
  - `save_as_preserves_document_id_and_handles_concurrent_edits`
  - `tab_strip_update_path_preserves_id_updates_disambiguation_and_rejects_conflict`
  - 以及全部 10 项既有 P0 / E-02 单元测试
- `pinara-engine`（12/12 通过，新增 2 项）：
  - `gbk_open_lossless_save_lossy_rejection_and_save_as_utf8`（验证 GBK 默认不猜编码、显式打开无损回写、含 emoji 拒写且保留原字节与零临时文件、另存为 UTF-8 新路径）
  - `readonly_file_failure_preserves_original_and_cleans_temp_file`（真实 Windows NTFS 只读文件写入失败不破坏原文件且零残留 `.pinara-tmp-*`）
  - 以及全部 10 项既有 P0 / E-02 引擎测试
- `pinara`（4/4 通过，新增 1 项 E-03 端到端 GPUI 窗口测试，含多轮 `window.draw(cx)` 实际布局绘制）：
  - `e03_encoding_gbk_lossless_save_as_mixed_eol_and_conflict_recovery`（覆盖 GBK 默认打开弹 `DecodeFailed` 横幅 -> 显式 GBK 打开 -> 脏文档按编码重载拦截 -> 插入 emoji 保存触发 `LossyEncoding` 且原磁盘零改动 -> 另存为与已打开标签路径冲突拦截 -> 另存为 UTF-8 LF `.cpp` 保持稳定 `DocumentId`/撤销栈/切换 C++ 高亮 -> 混合换行拦截与显式 CRLF 规范化保存 -> 外部磁盘修改触发 `ExternalConflict` 与显式强制覆盖保存）
  - 既有 3 项 P0 / E-02 集成测试全部回归通过

### 5.3 真实 Windows 桌面窗口实测

- `target\debug\pinara.exe fixtures\projects\stm32_minimal_c`：
  - `opened=True`，HWND `7801930`，启动 + 渲染驻留 `1867 ms`，Private Bytes `78.67 MiB`，`WM_CLOSE` 正常退出（`closed_clean=True`，`exit_code=0`）。
- `target\debug\pinara.exe <临时 CP936 GBK .c 文件>`（真实触发 `DocumentBanner::DecodeFailed` 渲染与按钮栏）：
  - `opened=True`，HWND `2165378`，启动 + 渲染驻留 `1901 ms`，Private Bytes `81.20 MiB`，`WM_CLOSE` 正常退出（`closed_clean=True`，`exit_code=0`）。

## 6. 未验证项与已知限制

1. **硬件链路未验证**：本机无 STM32 开发板、探针与串口设备，烧录、串口与真机调试均未执行。
2. **人工桌面交互手测待确认**：系统原生另存为对话框（`prompt_for_new_path`）、状态栏底部弹出下拉菜单（`Anchor::BottomLeft`）在 100%/150%/200% 多屏缩放下的实际鼠标点击与视觉定位需人工桌面手测确认。
3. **范围边界（按计划留给后续任务）**：
   - `notify` 外部文件变动实时监听、自身保存事件去重、崩溃恢复快照落盘与启动恢复、窗口关闭拦截属于 **E-04**。
   - 仅支持打开已有文件或由已有文档「另存为」新路径；未命名纯内存新建标签暂未纳入 E-03。
   - GBK / UTF-16 仅保证编辑器可靠读写与无损转换；未来接入 `clangd`（L-02/L-03）时语言服务仍以 UTF-8 项目为主要保证范围。

## 7. 下一任务的输入

- 可继续进入 **E-04**（基于 `notify` 的外部文件改动监听与自身保存去重、崩溃恢复快照写入应用状态目录与启动选择恢复、窗口关闭未保存保护，直接复用 `DocumentMeta.recovery_snapshot_id`、`disk_fingerprint` 与 `DocumentBanner`）。
