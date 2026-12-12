# M2 / B-02 验证与交付报告：configure/build/取消与日志

> 任务 ID：B-02（依赖：B-01）  
> 验证日期：2026-12-09  
> 验证平台：Windows 11 专业版 x64（MSVC，`rustc 1.100.1`，`gpui-kit 0.13.0`，`CMake 4.4.2`，`Ninja 1.13.2`，`arm-none-eabi-gcc 15.3.1`）

## 1. 目标与用户操作

基于 `B-01` 的 CMake Presets、工作区信任门控与 `client-pinara` File API 目标模型，实现受控的 CMake `configure/build` 后台编排管线、同构建目录互斥保护、构建前工程内未保存文件自动保存策略、不兼容构建目录保护、~20 Hz 批量流式有界日志缓冲与可取消 Windows 进程树回收，为后续 `B-03`（BuildArtifact 快照与哈希）及 `B-04`（编译诊断导航）提供真实构建与结构化日志底座。

支持的用户操作：
- **信任门控与多种构建动作**：
  - 顶部工具栏提供「构建 (`Ctrl+Shift+B`)」与运行中即显的「停止构建」按钮；CMake 面板与底部「构建输出」面板同步提供「构建 / 信任并构建」「清理重建 (`--clean-first`)」与「停止构建」入口；状态栏右侧新增构建状态徽标（点击展开/切换到底部「构建输出」，快捷键 `Ctrl+Shift+L`）。
  - 未信任工作区触发构建时严格拦截，在底部「构建输出」面板展示安全门控横幅，用户显式点击「信任工程并构建」后才执行 CMake 脚本，绝不因打开目录静默执行外部脚本。
- **构建前未保存文档策略**：
  - 默认启用「构建前自动保存工程内已修改文件」（`UnsavedFilesPolicy::SaveWorkspaceModified`，可在底部栏一键切换为不自动保存）；
  - 构建触发时仅对当前工作区范围内的脏标签执行后台原子保存，全部保存成功后再进入 configure/build 管线；若任意文件因无损编码阻止、混合换行未选择或磁盘外部冲突而保存失败，本次构建立即中止并保留编辑器恢复横幅，绝不静默覆盖或编译过期内容。
- **增量 Configure 判定、不兼容目录保护与同构建目录互斥**：
  - `assess_configure_necessity_sync` 读取 `CMakeCache.txt` 校验 `CMAKE_HOME_DIRECTORY`、`CMAKE_GENERATOR`、`CMAKE_TOOLCHAIN_FILE`：检测到不兼容配置时立即停止并报告原因（`BuildFailureKind::BuildDirIncompatible`），**绝不自动删除旧构建目录**；
  - 已配置且 `CMakeLists.txt` / Presets / 工具链文件未更新时直接跳过重复 configure 执行增量 `cmake --build`，且允许无重新链接（ELF 时间戳未变）的增量构建正常判定成功；
  - `BuildDirLockRegistry` 对规范化构建目录路径加进程级互斥锁（RAII 守卫自动释放），`configure` 与 `build` 共享同一把锁，同一构建目录同时仅允许一个任务执行。
- **关键事件与 ~20 Hz 有界批量日志分离**：
  - 关键状态事件（阶段切换 `PhaseChanged`、File API 刷新 `FileApiUpdated`、构建结束 `Finished`）走独立可靠通道，绝不因高频编译日志背压而丢失；
  - stdout/stderr 经 50 ms（~20 Hz）/ 32 块批处理推送至 `BoundedLogBuffer`（默认上限 20,000 行 / 4 MiB，单行超 2,048 字符按 UTF-8 字符边界安全切分），记录滚动淘汰行数/字节数与背压丢弃块数并在 UI 顶部明示，绝不把截断日志伪装为完整输出；
  - 支持 `-j N` 并行度切换（默认 `min(逻辑 CPU, 4)`）、暂停/跟随滚动、「仅看错误」过滤与清空日志，并在「构建输出」与「后台进程」双标签间无损切换。
- **失败分类、上次成功产物保留与即时取消**：
  - 区分配置失败、编译失败、链接失败（含 RAM/Flash 区域溢出原始行保留）、构建目录忙、目录不兼容、产物校验失败、保存失败、取消与超时；非零退出码一律判失败；
  - 构建失败时明示一句话失败摘要并保留「最近成功构建」记录（`last_successful_build`），绝不被后续失败覆盖；
  - 取消构建、切换 Preset/Target 或关闭窗口时，UI 立即响应并回收 Windows Job Object 完整进程树（含孙进程）及构建目录锁；构建期间若工程源文件被编辑或外部修改，会在结果中标记「构建期间源码有变动，建议重新构建」。

## 2. 依赖的工程 / 工具 / 硬件

- 样本工程：`fixtures/projects/stm32_minimal_c/`（真实 `CMakePresets.json` + Cortex-M4 交叉编译）及测试隔离复制的空格路径、中文空格路径、编译错误、链接错误、不兼容 `CMakeCache.txt` 与慢速自定义目标样本。
- 依赖变更：**零新增外部 crate，`Cargo.lock` 零变更**（ELF 头部解析直接使用纯 Rust 20 字节魔数/架构头校验，不提前引入额外依赖）。
- 硬件依赖：无（本任务为离线 CMake configure/build 编排、取消与日志验证，**硬件链路未验证**）。

## 3. 修改范围

- `crates/pinara-core/`（纯领域模型，零 GPUI/I/O/进程）：
  - `src/build.rs`（新增）：`BuildActionKind`、`UnsavedFilesPolicy`、`BuildStage`、`BuildFailureKind`、`BuildStatus`、`ConfigureDecision`、`ElfHeaderInfo`、`ElfFormatSummary`、`parse_elf_header_bytes`、`classify_build_failure`、`BuildRunSummary`、`BuildLogStream`、`BuildLogEntry`、`LogBufferLimits`、`BoundedLogBuffer`、`default_parallel_jobs`，附 5 项单元测试。
  - `src/error.rs`、`src/lib.rs`：新增 `BuildDirBusy`、`BuildDirIncompatible`、`BuildFailed` 错误变体并导出全部构建模型。
- `crates/pinara-engine/`（后台异步引擎，零 GPUI）：
  - `src/cmake/build.rs`（新增）：`BuildDirLockRegistry`、`BuildDirGuard`、`BuildEvent`、`BuildLogBatch`、`BuildLogChunk`、`BuildRunOutcome`、`CmakeBuildRequest`、`assess_configure_necessity_sync`、`build_cmake_build_args`、`run_cmake_build_pipeline`、20 Hz 批处理与 ELF 产物存在性/头部校验，附 4 项真实 CMake/Ninja/Arm-GCC 异步集成测试。
  - `src/cmake/mod.rs`、`src/lib.rs`：在 `EngineRuntime` 持有共享 `BuildDirLockRegistry`，提供 `configure_preset_and_read_file_api_locked` 与构建模块导出。
- `apps/pinara/`（GPUI 工作台 UI，严格基于锁定 `gpui-kit 0.13.0` / `gpui-pre 0.3.16` API）：
  - `src/panels/build_output.rs`（新增）与 `src/panels/mod.rs`：`BottomPanelTab`、`BuildPanelState` 与按 `#[inline(never)] -> AnyElement` 拆分的底部双标签构建输出面板（头部控制条、安全门控/结果/日志缺口横幅、带 `vertical_scrollbar` + `ScrollHandle::scroll_to_bottom` 的有界日志视图与后台进程视图）。
  - `src/panels/cmake_project.rs`：在 CMake 面板头部增加「构建当前目标 (`Ctrl+Shift+B`) / 信任并构建」与「停止构建」按钮。
  - `src/app.rs`：注册 `BuildProject` (`Ctrl+Shift+B`)、`ConfigureAndBuildProject`、`RebuildProject`、`CancelBuild` 与 `ToggleBottomPanel` (`Ctrl+Shift+L`)，接入顶部工具栏构建/停止按钮、状态栏构建徽标、构建前自动保存工程脏文件与失败中止门控、构建期间源码变动检测、切换 Preset/Target 取消进行中构建、窗口关闭与 `Drop` 回收、以及 2 项端到端 GPUI 窗口集成测试。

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
git diff Cargo.lock

# 4) 启动桌面工作台（打开样本工程后可按 Ctrl+Shift+B 构建，Ctrl+Shift+L 展开底部构建输出）
cargo run --locked -p pinara -- fixtures/projects/stm32_minimal_c
```

## 5. 已执行验证与实际结果

### 5.1 静态检查、构建与依赖边界

- `cargo fmt --all -- --check`：**通过**
- `cargo clippy --workspace --all-targets --locked -- -D warnings`：**通过**（零错误零告警）
- `cargo build --locked -p pinara`：**通过**（零告警）
- `git diff Cargo.lock`：无任何变更（零新增外部 crate 与零版本漂移）。
- 三包依赖边界复核：
  - `pinara-core`：`encoding_rs v0.8.44`、`serde v1.0.228`、`sha2 v1.0.9`、`thiserror v2.0.20`
  - `pinara-engine`：`dirs v6.0.0`、`notify v9.0.0`、`pinara-core`、`serde v1.0.228`、`serde_json v1.0.157`、`tokio v1.53.1`、`toml v0.8.23`、`tracing v0.1.44`、`windows-sys v0.59.0`

### 5.2 自动化验证（74/74 通过，新增 11 项）

- `pinara-core`（28/28 通过，新增 5 项）：
  - `build::tests::bounded_log_buffer_enforces_line_and_byte_limits_with_gap_tracking`
  - `build::tests::bounded_log_buffer_reassembles_partial_chunks_and_segments_long_utf8_lines`
  - `build::tests::parses_arm_elf_header_and_rejects_non_elf`
  - `build::tests::classifies_configure_compile_link_and_overflow_failures_distinctly`
  - `build::tests::default_parallel_jobs_clamps_between_one_and_four`
  - 以及全部 23 项既有单元测试
- `pinara-engine`（34/34 通过，新增 4 项）：
  - `cmake::build::tests::real_cmake_build_incremental_compile_and_link_failures`（真实 `CMake 4.4.2 + Ninja 1.13.2 + arm-none-eabi-gcc 15.3.1`：空格路径首次配置并构建 ARM 32-bit LE ELF -> 二次增量跳过 configure 且 ELF 时间戳不变仍判成功 -> 真实 C 语法错误判 `CompileFailed` -> 真实未定义符号判 `LinkFailed` -> 中文空格路径 `实测 构建` 成功生成有效 ARM ELF）
  - `cmake::build::tests::incompatible_build_dir_stops_without_deleting_old_directory`（`CMakeCache.txt` 生成器不兼容时停止并保留旧目录及用户哨兵文件）
  - `cmake::build::tests::same_build_dir_mutex_blocks_concurrent_build_and_releases_on_drop`（同构建目录互斥拦截并发任务并在 guard 释放后恢复）
  - `cmake::build::tests::cancelling_real_cmake_build_terminates_grandchild_process_tree`（真实 CMake/Ninja 构建中触发自定义目标派生孙进程后取消，3 秒内经 Windows Job Object 清理孙进程并释放目录锁）
  - 以及全部 30 项既有引擎测试
- `pinara`（12/12 通过，新增 2 项端到端 GPUI 窗口集成测试，含多轮 `window.draw(cx)` 实际绘制）：
  - `app::tests::b02_real_build_trust_gate_unsaved_autosave_incremental_and_failure_preserves_last_success`（未信任触发构建被门控拦截且零建 `build/` -> 编辑器修改 `main.c` 产生脏缓冲 -> 信任并构建自动原子保存后编译出有效 ARM ELF -> 二次增量构建跳过 configure 且时间戳不变仍成功 -> 编辑器引入真实 C 语法错误再次构建：自动保存、判 `CompileFailed`、日志含真实 `error:`、同时 `last_successful_build` 仍完好保留前一次成功 ELF 记录 -> 切换「仅看错误」并完成 GPUI 绘制）
  - `app::tests::b02_build_cancel_and_preset_switch_cancels_active_build`（真实慢速构建中途调用 `cancel_build` 立即更新 UI 并在 Windows Job Object 下回收孙进程 -> 启动第二次构建后切换 Preset 为 `Release` 自动取消进行中构建并回收孙进程）
  - 以及全部 10 项既有 GPUI 窗口集成测试

### 5.3 真实 Windows 桌面窗口实测

- 启动 `target\debug\pinara.exe fixtures\projects\stm32_minimal_c`（隔离 `PINARA_STATE_DIR` 与 `PINARA_CONFIG_DIR`）：
  - `opened=True`，HWND `1050648`，窗口打开耗时 `1102 ms`，驻留后 Private Bytes `81.91 MiB`；
  - 核查样本工程目录：`build_created=False`、`pinara_created=False`（未信任启动严格只读）；
  - `WM_CLOSE` 正常退出（`closed_clean=True`，`exit_code=0`）。

## 6. 未验证项与已知限制

1. **硬件链路未验证**：本机无 STM32 开发板、探针与串口设备，烧录、校验与真机 GDB 调试尚未验证。
2. **人工桌面交互手测待确认**：真实桌面窗口下点击「构建 (`Ctrl+Shift+B`)」、切换「仅看错误 / 暂停滚动 / `-j N`」以及大日志流滚动流畅度需人工真机手测确认。
3. **Windows 中文路径下 Arm GCC 依赖文件增量现象（实测发现）**：实测 `arm-none-eabi-gcc 15.3.1` 在含中文字符的路径下生成 `.d` 依赖文件时，Ninja 可能因依赖路径编码差异触发重新编译 `main.c`（仍能正确产出有效 ARM ELF）；纯 ASCII 及含空格路径可触发标准 `ninja: no work to do.` 无重新链接增量构建。
4. **Release 构建与 30 分钟连续日志压力**：本轮未执行 `cargo build --release --locked -p pinara` 与 30 分钟长压测量，将在后续专项性能验证阶段统一测量。

## 7. 下一任务的输入

- `B-02` 已完整交付 `BuildRunSummary`、`ElfFormatSummary`、`BoundedLogBuffer`、`BuildDirLockRegistry` 与 `PinaraWorkbench::last_successful_build()` / `last_build_run()` / `build_log_buffer()` 访问器；
- 下一步可直接推进 **M2 / B-03（BuildArtifact 快照和哈希）**：在 `B-02` 构建成功校验 ELF 后计算 SHA-256、复制内容寻址快照至应用缓存目录、建立引用计数保护与容量清理策略，并持久化构建记录；随后推进 **M2 / B-04（编译诊断导航）** 解析 `BoundedLogBuffer` 中的 GCC/链接器诊断实现 Windows 盘符/中文/空格路径点击跳转。
