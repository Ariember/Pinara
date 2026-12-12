# M1 / R-02 验证与交付报告：工具检测与设置界面

> 任务 ID：R-02（依赖：R-01）  
> 验证日期：2026-12-09  
> 验证平台：Windows 11 专业版 x64（MSVC，`rustc 1.100.1`，`gpui-kit 0.13.0`，150% DPI）

## 1. 目标与用户操作

基于 `R-01` 的 `ProcessRunner` 与 Windows Job Object 进程树回收能力，实现本机嵌入式开发工具链（CMake、Ninja、Arm GNU GCC、Arm GNU GDB、clangd、OpenOCD）的异步发现、多版本切换、缺失与错误路径识别、版本漂移检测、用户级配置持久化及原生 GPUI 设置界面，为 M2 的 `B-01`（CMake preset 与 File API）提供确定、可追溯的工具路径来源。

支持的用户操作：
- **启动后台自动检测与一键进入设置**：
  - 工作台启动时在后台 `tokio` 运行时异步读取用户级 `tools.toml` 并探测本机 6 类工具，不阻塞 UI 线程，也不在启动阶段静默创建或覆盖配置文件；
  - 工具栏提供「工具链 (N/6)」实时状态按钮，状态栏右侧提供实时摘要入口，支持快捷键 `Ctrl+,`（避开中文输入法组合）随时打开/关闭「工具链检测与本机设置 (R-02)」视图，切换设置面板期间所有已打开编辑器标签与未保存缓冲保持原样。
- **多版本发现与切换**：
  - 按优先级扫描手动配置路径、`PATH` 中全部目录、用户附加搜索目录以及常见 Windows 安装目录（`Program Files`、Visual Studio LLVM、`WinGet Links/Packages`、`C:\ST\STM32CubeCLT*`、`C:\Toolchains`、`E:\Toolchains`），通过规范化 `FilePathKey` 去重；
  - 同一工具发现多个版本时，工具卡片显示「切换版本（已发现 N 个可用 / 共 M 个）」下拉菜单，支持一键切换并立即校验生效。
- **缺失与错误路径精确诊断（绝不伪造可用状态）**：
  - 缺失工具如实标注「未找到」（如本机未安装的 `clangd`）；
  - 手动路径存在错误时绝不静默回退到其他可执行文件，按具体原因精确展示：
    - `NotFound`（路径不存在）
    - `NotAFile`（误选目录而非可执行文件）
    - `WrongTool`（进程虽退出码为 0，但版本输出不匹配目标工具身份，如将 `ninja.exe` 填给 `CMake` 或将宿主 `gcc` / `gdb` 填给 `arm-none-eabi-gcc`）
    - `ExecutionFailed`（启动失败或非零退出码，保留原始错误输出）
    - `TimedOut`（超过可配置单工具超时后由 `ProcessRunner` + Windows Job Object 立即终止进程树）
  - 检测到 `OpenOCD` 可用时，自动检查同级内置 `scripts` 目录并展示路径提示。
- **单工具手动定位、校验、附加目录与超时策略**：
  - 每个工具卡片提供单行路径输入框（回车即校验）、原生文件浏览（「浏览...」）、单项异步「校验」与「恢复自动」；
  - 支持通过原生目录选择添加/移除附加工具链搜索目录，以及配置单工具 `--version` 超时（`3s / 5s / 10s / 20s`）；
  - 探测进行中随时可点击「取消检测」立即回收后台子进程树，并通过递增 `probe_epoch` 防止过期结果回写新状态。
- **本机用户配置原子持久化与版本漂移提示**：
  - 配置以版本化 TOML（`schema_version = 1`）通过临时文件 + `MoveFileExW` 原子写入用户应用配置目录（Windows `%APPDATA%\Pinara\config\tools.toml`，支持 `PINARA_CONFIG_DIR` 隔离覆盖），永不写入共享 `.pinara/project.toml` 或项目 Git；
  - 读取损坏 TOML 或未来不支持的 `schema_version` 时弹出明确红色告警横幅并保留原文件字节不变（绝不静默覆盖），提供「重新加载配置」入口；
  - 保存时记录已校验工具的版本快照，后续重启或重新探测发现工具版本变化时显示版本漂移告警（对应开发方案 2.3 节）。

## 2. 依赖的工程 / 工具 / 硬件

- 样本工程：`fixtures/projects/stm32_minimal_c/` 及自动化测试创建的隔离多版本/错误路径/挂起进程测试样本与隔离配置目录。
- 依赖变更：在 `Cargo.toml` 与 `crates/pinara-engine/Cargo.toml` 显式引入 `toml = "=0.8.23"`（直接复用原 `Cargo.lock` 既有锁定版本，零新增外部 crate 或版本漂移）；`pinara-core` 零新增依赖，继续保持零 GPUI、零进程启动、零文件 I/O、零 USB/串口的纯领域边界。
- 硬件依赖：无（本任务为本机工具链探测与设置底座，**硬件链路未验证**）。

## 3. 修改范围

- `Cargo.toml`、`Cargo.lock`、`crates/pinara-engine/Cargo.toml`、`docs/baseline.md`：
  - 将 `Cargo.lock` 既有的 `toml = "=0.8.23"` 纳入 `pinara-engine` 直接依赖并更新基线依赖记录。
- `crates/pinara-core/`（纯领域模型）：
  - `src/tools.rs`（新增）：`USER_TOOLS_SCHEMA_VERSION`、`ToolKind`、`ToolPathSource`、`ToolProbeStatus`、`ToolCandidate`、`ToolVersionDrift`、`ToolDetectionEntry`、`ToolSummaryCounts`、`ToolchainProbeReport`、`UserToolOverride`、`UserToolsConfig`、`parse_tool_version`、`compute_version_drift` 及 3 项单元测试。
  - `src/error.rs`：新增 `PinaraError::ConfigCorrupted`。
  - `src/lib.rs`：导出全部工具链领域类型与纯解析函数。
- `crates/pinara-engine/`（后台异步引擎，零 GPUI）：
  - `src/persistence/tools_config.rs`（新增）：`ToolsConfigStore` 与 `LoadedToolsConfig`（平台配置目录解析、无文件不落盘、损坏与未知版本保护不覆盖、`MoveFileExW` 原子保存），附 2 项异步测试。
  - `src/persistence/mod.rs`：导出 `ToolsConfigStore` / `LoadedToolsConfig`。
  - `src/tools.rs`（重写升级）：`ToolDiscoveryOptions`、`probe_toolchains`、`probe_single_tool`（并发探测、Windows 多目录发现、多版本去重、OpenOCD 脚本目录识别、`ProcessRunner` 超时与取消），附 3 项异步测试（多版本切换与漂移、5 类错误路径与超时、本机真实工具探测）。
- `apps/pinara/`（GPUI 工作台 UI，严格基于 `gpui-kit 0.13.0` 源码 API）：
  - `src/panels/mod.rs`、`src/panels/tools_settings.rs`（新增）：`ToolsSettingsState` 与按 `#[inline(never)] -> AnyElement` 拆分的设置面板渲染模块（头部汇总与操作、告警横幅、附加目录与超时条、6 工具状态与多版本卡片、底部边界说明）。
  - `src/workbench/mod.rs`：`WorkbenchConfig` 新增 `config_dir`、`tool_discovery_override`、`auto_probe_tools_on_startup`。
  - `src/main.rs`、`src/app.rs`：注册 `panels` 模块与 `OpenToolSettings` (`Ctrl+,`) 动作，接入启动加载与探测、单项/全量校验与取消、原生文件/目录选择、原子保存、工具栏与状态栏实时入口、退出进程回收以及 `ready_tool_path(ToolKind)` 接口；新增 2 组 R-02 端到端 GPUI 窗口集成测试。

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

# 4) 启动桌面工作台（可通过 PINARA_CONFIG_DIR / PINARA_STATE_DIR 隔离本机目录）
cargo run --locked -p pinara -- fixtures/projects/stm32_minimal_c
```

## 5. 已执行验证与实际结果

### 5.1 静态检查、构建与依赖边界

- `cargo fmt --all -- --check`：**通过**
- `cargo clippy --workspace --all-targets --locked -- -D warnings`：**通过**（零错误零告警）
- `cargo build --locked -p pinara`：**通过**（零告警）
- `git diff Cargo.lock`：仅在 `pinara-engine` 依赖列表新增 `"toml 0.8.23"` 1 行，无任何外部依赖版本漂移。
- 三包依赖边界复核：
  - `pinara-core`：`encoding_rs v0.8.44`、`serde v1.0.228`、`sha2 v1.0.9`、`thiserror v2.0.20`
  - `pinara-engine`：`dirs v6.0.0`、`notify v9.0.0`、`pinara-core`、`serde_json v1.0.157`、`tokio v1.53.1`、`toml v0.8.23`、`tracing v0.1.44`、`windows-sys v0.59.0`

### 5.2 自动化验证（49/49 通过）

- `pinara-core`（20/20 通过，新增 3 项）：
  - `tools::tests::parses_real_baseline_version_outputs_for_all_six_tools`
  - `tools::tests::rejects_wrong_tool_outputs_even_when_exit_zero`
  - `tools::tests::config_rejects_unknown_schema_version_and_tracks_version_drift`
  - 以及全部 17 项既有 P0 / E-02 / E-03 / E-04 单元测试
- `pinara-engine`（21/21 通过，新增 5 项）：
  - `persistence::tools_config::tests::missing_config_returns_defaults_without_creating_file_and_round_trips_atomically`
  - `persistence::tools_config::tests::corrupted_and_future_schema_configs_return_errors_without_overwriting`
  - `tools::tests::discovers_multiple_versions_detects_missing_and_honors_manual_selection`
  - `tools::tests::detects_not_found_directory_wrong_tool_nonzero_exit_and_timeout_errors`
  - `tools::tests::probes_real_local_machine_toolchains_without_faking_missing_clangd`
  - 以及全部 16 项既有 P0 / E-02 / E-03 / E-04 引擎测试
- `pinara`（8/8 通过，新增 2 项端到端 GPUI 窗口集成测试，含多轮 `window.draw(cx)` 实际布局绘制）：
  - `app::tests::r02_tool_settings_multi_version_switch_error_paths_persist_and_reload`（覆盖启动探测 2 个 CMake 版本 + 缺失工具不造假 -> 打开设置并绘制整帧 -> 切换 CMake 版本 -> `NotFound` / `NotAFile` / `WrongTool` 错误路径校验与恢复自动 -> 添加附加目录发现 OpenOCD 及内置脚本 -> 原子保存 `tools.toml` -> 模拟重启与工具升级触发版本漂移告警并绘制横幅）
  - `app::tests::r02_corrupted_config_never_overwritten_and_hanging_probe_cancellable`（覆盖损坏 `tools.toml` 启动告警且原文件零改动 -> 渲染告警横幅 -> 启动 30 秒挂起探测并在 UI 侧即时取消回收）
  - 以及全部 6 项既有 P0 / E-02 / E-03 / E-04 GPUI 集成测试

### 5.3 真实 Windows 桌面窗口实测

- 干净启动（`target\debug\pinara.exe fixtures\projects\stm32_minimal_c`，隔离 `PINARA_STATE_DIR` 与 `PINARA_CONFIG_DIR`）：
  - `opened=True`，HWND `3409138`，窗口打开耗时 `543 ms`，后台探测驻留后 Private Bytes `80.70 MiB`，`WM_CLOSE` 正常退出（`closed_clean=True`，`exit_code=0`）。
- 预置损坏 `tools.toml` 启动（同上隔离目录）：
  - `opened=True`，HWND `130419726`，窗口打开耗时 `569 ms`，Private Bytes `84.28 MiB`，`WM_CLOSE` 正常退出（`closed_clean=True`，`exit_code=0`），原损坏 `tools.toml` 字节级校验 `untouched=True`。

## 6. 未验证项与已知限制

1. **硬件链路未验证**：本机无 STM32 开发板、探针与串口设备，烧录、串口与真机 GDB 调试链路尚未验证。
2. **本机缺失 `clangd`**：当前开发机未安装 `clangd`，真实 `clangd.exe` 二进制运行输出待本机安装 LLVM / clangd 后在 `L-01` 前补充实测（纯解析逻辑与测试样本已覆盖 `clangd version ...`）。
3. **人工桌面交互手测待确认**：真实桌面窗口点击工具栏「工具链」/按 `Ctrl+,` 切换设置界面、点击「浏览...」弹出 Windows 原生文件/目录对话框以及多缩放（100%/200%）滚动浏览体验需人工真机手测确认。
4. **Release 构建**：本轮未执行 `cargo build --release --locked -p pinara`，性能基准将在专项性能评估阶段统一测量。

## 7. 下一任务的输入

- M1 全部底座任务（`E-01` ~ `E-04`、`R-01`、`R-02`）已完整闭环，下一步可进入 **M2 / B-01（CMake preset 与 File API）**：可直接复用 `PinaraWorkbench::ready_tool_path(ToolKind)` / `ToolchainProbeReport::ready_tool_path` 获取经验证的 CMake、Ninja、Arm GCC 本机路径，并通过 `ProcessRunner` 读取项目 `CMakePresets.json` / `CMakeUserPresets.json` 与 File API 响应建立真实目标与产物模型。
