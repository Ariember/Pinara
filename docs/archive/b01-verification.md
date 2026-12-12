# M2 / B-01 验证与交付报告：CMake Preset 与 File API

> 任务 ID：B-01（依赖：R-02）  
> 验证日期：2026-12-09  
> 验证平台：Windows 11 专业版 x64（MSVC，`rustc 1.100.1`，`gpui-kit 0.13.0`，`CMake 4.4.2`，`Ninja 1.13.2`，`arm-none-eabi-gcc 15.3.1`）

## 1. 目标与用户操作

基于 `R-02` 的已校验本机工具链路径与 `R-01` 的 `ProcessRunner` / Windows Job Object 进程树回收能力，实现 CMake Presets 解析、工作区信任门控、`client-pinara` File API 语义模型读取（实际目标、产物、编译器与 `compile_commands.json` 状态）以及 `.pinara/project.toml` 工作流引用持久化，为后续 `B-02`（configure/build/取消与日志）、`B-03`（BuildArtifact 快照与哈希）及 `L-03`（clangd 语义服务）提供权威、可追溯的工程事实底座。

支持的用户操作：
- **严格只读工作区扫描（未信任不执行构建脚本）**：
  - 打开任意目录时，后台异步只读扫描 `.pinara/project.toml`、`CMakePresets.json`、`CMakeUserPresets.json`（及 `include` 链）和对应构建目录中已存在的 `client-pinara` File API 回复；
  - 绝不在未信任工作区时自动启动 `cmake`、执行任意脚本或创建 `build/`、`.pinara/` 目录。
- **CMake Presets 完整解析与可审阅最小预设生成**：
  - 保留 `configurePreset` 精确大小写，支持 `inherits`（单值/数组与 `CMakeUserPresets.json` 继承 `CMakePresets.json`，拦截循环继承与反向非法继承）、`include` 递归加载与循环检测、`hidden` 隐藏基类过滤、`${sourceDir}` / `${presetName}` / `${hostSystemName}` / `$env{}` / `$penv{}` 等宏展开，以及 `condition` 离线求值（`const`、`equals`、`notEquals`、`inList`、`notInList`、`allOf`、`anyOf`、`not`）；
  - 工程缺少 `CMakePresets.json` 或需要补充新 preset 时，点击「预览生成最小 Debug Preset」/「预览新增 Release Preset」生成可审阅 JSON 预览，用户明确点击「确认写入 CMakePresets.json」后才原子落盘；若文件已存在则按结构合并保留全部既有用户 preset，遇同名 preset 拒绝覆盖。
- **工作区信任门控与 File API 语义快照读取 (`client-pinara`)**：
  - 点击工具栏「CMake 工程」或状态栏右侧 `Preset / 目标` 入口（快捷键 `Ctrl+Shift+M`）打开「CMake 工程配置与 File API 模型 (B-01)」面板（与编辑器标签隔离，切换面板不丢失未保存文档）；
  - 点击「信任工程并配置 CMake (File API)」后，先在 preset 确定的 `binaryDir` 写入 `.cmake/api/v1/query/client-pinara/query.json`（请求 `codemodel-v2`、`toolchains-v1`、`cache-v2`、`cmakeFiles-v1`），再通过 `ProcessRunner` 直接以 argv 数组执行 `<R-02 cmake> --preset <exact_name>`（绝不通过临时修改 `PATH` 静默切换编译器），实时流式输出日志并支持「取消配置」立即回收 Windows 进程树；
  - 配置退出码为 0 后，严格按最新 `index-*.json` 中 `reply["client-pinara"]["query.json"]["responses"]` 跟随引用读取 `codemodel-v2`、`target-*.json`、`toolchains-v1`、`cache-v2`、`cmakeFiles-v1`，并校验 `source` 与 `build` 目录与当前工程完全匹配（拒绝读取错目录或非 `client-pinara` 的残留 JSON）；配置失败则立即停止并清空旧目标，绝不伪造可用状态。
- **可解释目标/产物模型、编译器一致性与 `compile_commands.json` 核查**：
  - 区分可执行目标与库/工具目标，展示每个目标的稳定 File API `id`、定义位置（来自 `backtraceGraph` 如 `CMakeLists.txt:6`）、实际产物路径（不凭文件名猜测）、源文件、宏定义（`defines`）、包含目录（`includes`）、编译与链接选项（明确标注只读来源：CMake File API）；
  - 将 `toolchains-v1` 实际解析的 C/C++ 编译器与 `R-02` 选定的 `Arm GNU GCC` 做规范化路径比对，不一致时弹出明确告警展示双方路径；
  - 核查 `<build_dir>/compile_commands.json` 是否存在、条目数及是否存在同一源文件多套冲突编译命令（为 `L-03` clangd 绑定提供前置检查）。
- **`.pinara/project.toml` 工作流引用原子持久化**：
  - 仅保存 `schema_version = 1`、`[build].provider = "cmake"`、`configure_preset`、`target` 等工作流引用，绝不复制宏、头文件路径或源文件清单；
  - 读取损坏 TOML 或未知未来 `schema_version` 时展示红色告警且保留原文件字节不变（绝不静默覆盖）。

## 2. 依赖的工程 / 工具 / 硬件

- 样本工程：`fixtures/projects/stm32_minimal_c/`（新增真实 `CMakePresets.json` 定义 `stm32-base` 隐藏基类与 `Debug` / `Release` 配置）以及自动化测试创建的隔离无 preset / 损坏配置 / 中文空格路径 / 故意失败 CMake 工程。
- 依赖变更：在 `crates/pinara-engine/Cargo.toml` 显式引用工作区既有的 `serde.workspace = true`（复用 `Cargo.lock` 已锁定的 `serde = 1.0.228`，**零新增外部 crate 与零版本漂移**）；`pinara-core` 零新增依赖，继续保持零 GPUI、零进程启动、零文件 I/O、零 USB/串口的纯领域边界。
- 硬件依赖：无（本任务为 CMake 工程配置与 File API 解析，**硬件链路未验证**）。

## 3. 修改范围

- `.gitignore`、`Cargo.lock`、`crates/pinara-engine/Cargo.toml`、`docs/baseline.md`：
  - `.gitignore` 忽略 `fixtures/projects/*/build/` 临时构建目录；`pinara-engine` 复用工作区已锁定 `serde = 1.0.228` 并同步基线依赖边界记录。
- `fixtures/projects/stm32_minimal_c/CMakePresets.json`（新增）：
  - 为最小 Cortex-M4 交叉编译样本提供标准 `version: 6` 的 `stm32-base`、`Debug`、`Release` configure/build presets。
- `crates/pinara-core/`（纯领域模型）：
  - `src/project.rs`（新增）：`PROJECT_CONFIG_SCHEMA_VERSION`、`PINARA_FILE_API_CLIENT`、`WorkspaceTrustState`、`ProjectConfig`（含 `build/device/flash/debug/serial`）、`CmakePresetCatalog`、`CmakeConfigurePreset`、`CmakeBuildPreset`、`CmakePresetOrigin`、`CmakePresetConditionStatus`、`MinimalPresetSpec`、`MinimalPresetPreview`、`CmakeFileApiSnapshot`、`CmakeTargetModel`、`CmakeTargetType`、`CmakeArtifactModel`、`CmakeCompileGroupModel`、`CmakeToolchainEntry`、`ToolchainConsistencyStatus`、`CmakeCompileCommandsStatus` 及 3 项单元测试。
  - `src/error.rs`、`src/lib.rs`：新增 `PinaraError::CmakePreset` / `PinaraError::CmakeFileApi` 并导出全部工程模型类型。
- `crates/pinara-engine/`（后台异步引擎，零 GPUI）：
  - `src/persistence/project_config.rs`（新增）与 `src/persistence/mod.rs`：`ProjectConfigStore` / `LoadedProjectConfig`（缺失不建目录、损坏与未来版本保护、`MoveFileExW` 原子保存），附 2 项异步测试。
  - `src/cmake/presets.rs`（新增）：`CMakePresets.json` / `CMakeUserPresets.json` / `include` 解析、继承链与循环检测、宏展开、条件求值、结构化合并预览与原子写入，附 3 项测试。
  - `src/cmake/file_api.rs`（新增）：`client-pinara/query.json` 原子写入、严格按最新 `index-*.json` 追踪解析 `codemodel-v2`/`target-*`/`toolchains-v1`/`cache-v2`/`cmakeFiles-v1`、源/构建目录一致性校验、`compile_commands.json` 冲突命令检测，附 2 项测试。
  - `src/cmake/mod.rs`（新增）与 `src/lib.rs`：`inspect_cmake_workspace_readonly`、`suggest_minimal_preset_spec`、`configure_preset_and_read_file_api`，附 2 项真实 `CMake 4.4.2 + Ninja + arm-none-eabi-gcc` 异步集成测试（含中文与空格路径、配置失败阻断）。
- `apps/pinara/`（GPUI 工作台 UI，严格基于 `gpui-kit 0.13.0` 源码 API）：
  - `src/panels/cmake_project.rs`（新增）与 `src/panels/mod.rs`：`CmakeProjectState` 与按 `#[inline(never)] -> AnyElement` 拆分的工程配置与 File API 面板（头部与信任门控、告警条、Presets 列表与最小预设审阅预览、File API 语义快照卡、目标列表与详情解释卡）。
  - `src/app.rs`：注册 `OpenCmakeProject` (`Ctrl+Shift+M`) 动作，接入工具栏与状态栏入口、打开目录后的只读扫描、Preset 切换清理过期目标、信任门控下的异步 CMake 配置与取消、`.pinara/project.toml` 原子保存、窗口退出进程回收及供 `B-02`/`L-03` 复用的访问器；新增 2 组 B-01 端到端 GPUI 窗口集成测试。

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

# 4) 启动桌面工作台（默认加载 fixtures/projects/stm32_minimal_c，可按 Ctrl+Shift+M 打开 CMake 工程面板）
cargo run --locked -p pinara -- fixtures/projects/stm32_minimal_c
```

## 5. 已执行验证与实际结果

### 5.1 静态检查、构建与依赖边界

- `cargo fmt --all -- --check`：**通过**
- `cargo clippy --workspace --all-targets --locked -- -D warnings`：**通过**（零错误零告警）
- `cargo build --locked -p pinara`：**通过**（零告警）
- `git diff Cargo.lock`：仅在 `pinara-engine` 依赖列表新增 `"serde"` 1 行（复用 `1.0.228`），无任何新增外部 crate 或版本漂移。
- 三包依赖边界复核：
  - `pinara-core`：`encoding_rs v0.8.44`、`serde v1.0.228`、`sha2 v1.0.9`、`thiserror v2.0.20`
  - `pinara-engine`：`dirs v6.0.0`、`notify v9.0.0`、`pinara-core`、`serde v1.0.228`、`serde_json v1.0.157`、`tokio v1.53.1`、`toml v0.8.23`、`tracing v0.1.44`、`windows-sys v0.59.0`

### 5.2 自动化验证（63/63 通过，新增 14 项）

- `pinara-core`（23/23 通过，新增 3 项）：
  - `project::tests::project_config_validates_schema_version_and_provider`
  - `project::tests::file_api_snapshot_selects_executables_and_never_guesses_missing_target`
  - `project::tests::toolchain_consistency_normalizes_separators_and_flags_mismatches`
  - 以及全部 20 项既有 M1 单元测试
- `pinara-engine`（30/30 通过，新增 9 项）：
  - `persistence::project_config::tests::missing_project_config_returns_defaults_without_creating_pinara_dir`
  - `persistence::project_config::tests::corrupted_and_future_project_configs_are_rejected_without_overwriting`
  - `cmake::presets::tests::resolves_inheritance_macros_user_presets_and_conditions`
  - `cmake::presets::tests::detects_inheritance_cycles_and_forbidden_project_to_user_inheritance`
  - `cmake::presets::tests::minimal_preset_preview_merges_structurally_without_overwriting_existing_presets`
  - `cmake::file_api::tests::rejects_reply_without_client_pinara_or_with_mismatched_source_dir`
  - `cmake::file_api::tests::detects_conflicting_compile_commands_for_same_source_file`
  - `cmake::tests::real_cmake_preset_configure_and_file_api_extracts_target_artifact_and_toolchain`（真实 `CMake 4.4.2 + Ninja 1.13.2 + arm-none-eabi-gcc 15.3.1` 在含中文与空格路径 `实测 工程` 中完成只读扫描 -> 写入 `client-pinara/query.json` -> `cmake --preset Debug` -> 解析 `pinara_minimal.elf` 可执行目标/产物/编译选项/`toolchains-v1` 匹配/`compile_commands.json` 就绪）
  - `cmake::tests::configure_failure_stops_immediately_and_does_not_fabricate_targets`
  - 以及全部 21 项既有 M1 引擎测试
- `pinara`（10/10 通过，新增 2 项端到端 GPUI 窗口集成测试，含多轮 `window.draw(cx)` 实际布局绘制）：
  - `app::tests::b01_cmake_presets_trust_gate_real_file_api_and_project_config_persistence`（验证未信任只读打开不创建 `build/` 与 `.pinara/` -> 打开并绘制 CMake 工程面板 -> 显式信任并执行真实 `cmake --preset Debug` 读取 File API 实际目标与编译器一致性 -> 切换 `Release` 即时清空过期 `Debug` 目标 -> 配置 `Release` 并原子保存 `.pinara/project.toml` 且零复制编译宏/源文件 -> 重开工作区恢复 `Untrusted` 并只读回载已选 preset 与缓存 File API）
  - `app::tests::b01_minimal_preset_preview_merge_and_corrupted_project_config_protection`（验证无 `CMakePresets.json` + 预置损坏 `.pinara/project.toml` 字节零改动 -> 预览最小 `Debug` preset 不落盘 -> 确认原子写入 -> 结构化合并 `Release` preset 保留 `Debug` -> 信任并真实配置获取 `pinara_minimal.elf` 目标）
  - 以及全部 8 项既有 M1 GPUI 窗口集成测试

### 5.3 真实 Windows 桌面窗口实测

- 启动 `target\debug\pinara.exe fixtures\projects\stm32_minimal_c`（隔离 `PINARA_STATE_DIR` 与 `PINARA_CONFIG_DIR`）：
  - `opened=True`，HWND `657180`，窗口打开耗时 `1139 ms`，只读扫描 + 工具链后台探测驻留后 Private Bytes `81.61 MiB`；
  - 核查样本工程目录：`build_created=False`、`pinara_created=False`（证实未信任启动严格只读，零自动执行 CMake 或建目录）；
  - `WM_CLOSE` 正常退出（`closed_clean=True`，`exit_code=0`）。

## 6. 未验证项与已知限制

1. **硬件链路未验证**：本机无 STM32 开发板、探针与串口设备，烧录、串口与真机 GDB 调试链路尚未验证。
2. **人工桌面交互手测待确认**：真实桌面窗口点击工具栏「CMake 工程」/按 `Ctrl+Shift+M` 浏览预设与目标详情、点击「信任工程并配置 CMake (File API)」以及多缩放（100%/200%）滚动体验需人工真机手测确认。
3. **复杂正则表达式 `condition.matches` / `notMatches`**：当前离线条件求值为避免引入新依赖，对 `matches` / `notMatches` 标为 `Indeterminate`（交由实际 CMake configure 判定），常用 `const` / `equals` / `notEquals` / `inList` / `notInList` / `allOf` / `anyOf` / `not` 均已完整离线求值。
4. **多配置生成器（Visual Studio / Ninja Multi-Config）与 CubeMX 真实大型工程**：当前样本以单配置 `Ninja`（STM32 交叉编译推荐生成器）为主，待用户提供真实 CubeMX 工程后补充大工程实测。
5. **Release 构建**：本轮未执行 `cargo build --release --locked -p pinara`，性能基准将在专项性能评估阶段统一测量。

## 7. 下一任务的输入

- `B-01` 已完整交付真实的 CMake Presets 目录、`WorkspaceTrustState` 信任门控、`CmakeFileApiSnapshot`（精确目标 ID、产物路径、编译器一致性与 `compile_commands.json` 状态）以及 `.pinara/project.toml` 工作流引用存储；
- 下一步可进入 **M2 / B-02（configure/build/取消与日志）**：直接复用 `PinaraWorkbench::cmake_file_api_snapshot()`、`selected_cmake_preset()`、`selected_cmake_target()` 与 `ready_tool_path(ToolKind::Cmake)`，实现同构建目录互斥锁、未保存文件保存策略、增量 `cmake --build --preset` / `--target` 构建、流式有界日志面板与取消回收；亦可并行准备 `L-01`（LSP 进程与协议 framing）。
