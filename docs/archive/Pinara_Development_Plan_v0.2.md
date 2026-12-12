# Pinara 开发方案 v0.2：STM32 全场景开发环境与混合工具链融合设计

> 文档日期：2026-12-12  
> 项目名称：Pinara  
> 面向对象：项目负责人、Rust 开发者、AI 编程代理（Codex / Antigravity）  
> 前置基线：[开发待办](../README.md) · [技术基线](../baseline.md) · [原始开发方案 v0.1](Pinara_Development_Plan_v0.1.md)<br>
> 平台与范围：Windows x64 MSVC 优先；面向 STM32 Cortex-M 日常主力开发（兼顾已接入的 ESP-IDF），覆盖 `CubeMX (CMake / Makefile + Arm GCC)` 与 `传统 Keil (.uvprojx + AC5 / AC6)` 双工程形态，以及 `ST-LINK` 与 `CMSIS-DAP (DAPLink)` 双探针随插随用。

---

## 0. 执行摘要

Pinara 已在 v0.1 阶段跑通原生 GPUI 编辑器、文档编码无损原子保存、受控进程树（Windows Job Object）、CMake Presets + File API、ESP-IDF 构建、`clangd` 语言服务、OpenOCD 烧录（`STM32F103 + ST-LINK/V2` 真板验证）、Arm GDB MI3 源码调试与有界轮转串口监视器。

然而，距离**“简化操作、在真实项目中替代 Keil MDK 日常主力使用”**仍有三道决定用户体验的鸿沟：

1. **工具链配置与构建执行未闭环**：`tools.toml` 仅管理 6 个全局独立二进制，选定的 `Ninja` 与 `Arm GCC` 未注入普通 CMake 构建环境，`.pinara/project.toml` 中的 `toolchain_profile` 尚无生产消费者，也无法管理本机已安装的 Keil `AC5 / AC6` 与 `CMSIS-Pack` 资产。
2. **工程模型强绑定 CMake**：配置校验、烧录产物准入与 `clangd` 绑定三处均假设固件一定来自 CMake Preset，导致开发者手头大量存量 **Keil `.uvprojx`（AC5/AC6）** 与 **CubeMX `Makefile`** 工程无法直接打开工作。
3. **芯片目录与调试后端硬编码锁死**：内置设备配置仅硬编码两项，源码调试在 UI 与引擎两处仅放行 `stm32f103_md_stlink` 且写死 `stm32f1x.cpu` OpenOCD 命令；同时缺少 Keil 用户高频依赖的 **Flash / RAM 占用进度条**、**CubeMX `.ioc` 一键联动**、**SVD 外设寄存器视图**、**持久 Watch** 与 **停点 Memory 查看器**。

### 0.1 v0.2 核心架构四大决策

| 决策维度 | v0.2 冻结方案 | 设计理由 |
| --- | --- | --- |
| **工具链交付方式** | **零体积“本机生态原地收编” + 按项目/Target 锁定实际版本**（不默认捆绑数百 MB 便携工具链包） | 用户桌面已安装 `Keil MDK`、`STM32CubeMX`、`STM32CubeProgrammer` 与 `Arm GNU Toolchain`。只读收编本机编译器、编程器及 Keil `CMSIS-Pack`（`.pdsc` / `.svd` / `.FLM`），既保持 Pinara 十余 MB 的原生轻量体积，又免费获得全系 STM32 芯片库与外设定义。 |
| **双轨工程接入** | **解除 CMake 产物独占假设**；`CMake`（原生主线）、`Makefile`（薄封装）、`Keil .uvprojx`（**P0 先接 `UV4.exe -b` 保真构建，P1 按需开放派生 Ninja 直调 `armclang/armcc` 提速**）统一交付 `BuildArtifact` 快照 | 强行将 `.uvprojx (AC5/AC6)` 转换为 `CMake + GCC` 会破坏 Arm 汇编启动文件、`.sct` 分散加载与编译器方言。先以 `UV4 -b` 100% 保真产生产物，再生成清洗版派生 `compile_commands.json` 喂给 `clangd`，即可零侵入同时获得原生编译可靠性与现代代码补全。 |
| **双探针随插随用** | **“项目记芯片，本机记探针，后端自动路由”**：常规 STM32 内置 Flash 烧录与 `GDB/MI3` 调试由锁定 `scripts` 的 **OpenOCD** 同时服务 `ST-LINK` 与 `CMSIS-DAP`；`ST-LINK` 高级维护调 `STM32_Programmer_CLI`；`CMSIS-DAP` 缺驱动新器件在 P2 接 `pyOCD + 本机 DFP .FLM` | `STM32CubeProgrammer` 不支持通用 `CMSIS-DAP` SWD。保持上层已验证的 `GDB/MI3` 客户端不变、按“芯片定义 × 探针选择 × 设备后端”拆分，即可让开发者在 `ST-LINK` 与 `DAPLink` 之间换插时无需改工程、无需手写 `.cfg`。 |
| **操作极简化** | 顶栏提供**单次意图组合动作**（保存 → 按需配置 → 构建 → 快照校验 → 下载运行 / 停在 `main`），构建结果直出 **Flash / RAM 占用进度条** | 对齐并超越 Keil“点一下编译看大小、再点一下下载进调试”的低心智负担，把快照哈希核验、设备锁和过期防护全部封装在后台。 |

### 0.2 严守的仓库架构边界

所有新增能力继续严格遵守 [AGENTS.md](../../AGENTS.md) 规范：

- **包边界不变**：`apps/pinara`（GPUI 视图与交互，零阻塞 I/O、不直接起进程）→ `crates/pinara-engine`（异步 I/O、`ProcessRunner` 进程组、工具收编、构建适配、LSP、USB 探针枚举、烧录与 GDB/MI3 引擎）→ `crates/pinara-core`（纯领域模型、协议与文件格式解析、双语 `locales/`，不依赖 GPUI、进程或 USB/串口库）；`crates/pinara-markdown` 保持独立渲染职责。
- **编译事实唯一来源**：`CMakeLists.txt`、`Makefile`、`.uvprojx` 各自保有其源文件、宏、包含目录与链接脚本的权威所有权；`.pinara/project.toml` 只存工作流引用与目标绑定，绝不复制第二份编译清单。
- **安全与真实性红线**：工程未获信任前只允许只读扫描（禁止自动执行 `cmake`、`make`、`UV4.exe` 或 `--query-driver`）；未实测的芯片/探针/编译器组合一律标为 `Experimental` 或明确标注“硬件链路未验证”；整片擦除与解除读保护（RDP）严禁混入普通烧录自动恢复。

---

## 1. 现状诊断与总体演进架构

### 1.1 当前源码关键断层与隐患清单

| 编号 | 所在模块与代码位置 | 当前实现行为 | 导致的实际阻塞或隐患 |
| --- | --- | --- | --- |
| **G-01** | `crates/pinara-core/src/project.rs`（`ProjectBuildConfig::toolchain_profile`）<br/>`crates/pinara-engine/src/cmake/mod.rs`（`BuildFrontend::apply_environment`） | `toolchain_profile` 仅参与 TOML 序列化；`apply_environment` 仅在 `EspIdf` 分支生效，`Cmake` 分支未注入选定 `ArmGcc` 路径与 `Ninja`（`CMAKE_MAKE_PROGRAM`）。 | 未配置 Windows 全局 `PATH` 或装有两套冲突 GCC 时，设置页即使六项全绿，CMake 仍会找不到编译器或绑错其他版本。 |
| **G-02** | `crates/pinara-engine/src/cmake/presets.rs`（`load_cmake_presets_sync`）<br/>`crates/pinara-engine/src/cmake/file_api.rs`（`INTERESTING_CACHE_KEYS`） | Preset `$env{...}` 展开直接读宿主 `std::env::vars()`；File API 缓存摘要未采集 `CMAKE_MAKE_PROGRAM`。 | 若子进程注入套件环境而解析器仍读宿主环境，含 `$env{...}` 的 `binaryDir` 会解析不一致；Ninja 路径漂移无法被事后核验捕获。 |
| **G-03** | `crates/pinara-core/src/project.rs`（`ProjectConfig::validate`）<br/>`apps/pinara/src/app/flash.rs`（`flash_inputs`）<br/>`crates/pinara-core/src/lsp_features.rs`（`plan_clangd_binding`） | `provider` 仅放行 `cmake` 与 `esp-idf`；烧录准入强校验 `artifact.configure_preset == selected_preset`；`clangd` 绑定强依赖 `CmakeFileApiSnapshot`。 | 非 CMake 工程（Keil `.uvprojx`、CubeMX `Makefile`）即使构建出 `.axf` / `.elf`，也无法接入烧录、调试与 `clangd` 补全。 |
| **G-04** | `crates/pinara-core/src/flash.rs`（`builtin_device_profiles`）<br/>`apps/pinara/src/app/debug.rs`（`debug_request`）<br/>`crates/pinara-engine/src/debug/session.rs`（`session`） | 设备表仅硬编码 2 个条目；源码调试在 UI 与引擎双重拦截 `profile_id != "stm32f103_md_stlink"`，且硬编码 `stm32f1x.cpu configure -work-area-backup 1`。 | 除 F103 + ST-LINK 外，F4/G4/H7 等板卡及 `CMSIS-DAP` 探针均无法启动源码调试。 |
| **G-05** | `crates/pinara-core/src/flash.rs`（`build_openocd_probe_plan`、`ProbeSelector::normalized_serial`） | OpenOCD 探测命令执行 `init; halt; flash probe 0; resume; shutdown`；序列号归一化强转 ASCII 大写；工作台传 `ProbeSelector::any`。 | 若用该命令刷新探针列表会暂停正在运行的目标板；部分 DAPLink 序列号含小写字母，强转大写后 `adapter serial` 匹配失败。 |
| **G-06** | `crates/pinara-core/src/artifact.rs`（`BuildArtifact`、`inspect_elf_debug_sections`） | 仅保存 `elf_byte_len` 文件总长及 `.debug_info`/`.debug_line` 存在性，未解析加载段/运行段占用，未区分 DWARF 版本与压缩调试段。 | 用户编译后看不到 Flash/RAM 实际用量；接入 AC5（DWARF 2/3）与 AC6（DWARF 4/5）`.axf` 时缺少精确调试能力预判。 |

### 1.2 v0.2 总体数据流与分层架构

```mermaid
flowchart TD
    subgraph HostAssets["本机已安装工具生态 (只读发现与版本锁定)"]
        MDK["Keil MDK: TOOLS.INI / UV4 / AC5 / AC6"]
        PACK["本机 CMSIS-Pack: .pdsc / .svd / .FLM"]
        GNU["GNU 构建链: CMake / Ninja / Make / Arm GCC"]
        SHARED["共享底座: clangd / Arm GDB / OpenOCD / CubeMX / CubeProgrammer"]
    end

    subgraph Providers["多构建提供者 (pinara-engine::build)"]
        P_CMAKE["CMake Provider (注入套件环境)"]
        P_MAKE["Makefile Provider (薄封装)"]
        P_KEIL["Keil Provider (P0: UV4 -b / P1: 派生 Ninja)"]
    end

    subgraph UnifiedContract["统一工程与产物契约 (pinara-core)"]
        DB["CompileCommandsBinding (原生或 .pinara/derived 清洗视图)"]
        ART["BuildArtifact 快照 (ELF/AXF + SHA-256 + Flash/RAM 段占用 + DWARF 等级)"]
    end

    subgraph DeviceLayer["三层设备与调试引擎 (pinara-engine::flash & debug)"]
        CHIP["TargetChipSpec (料号 / 内存区间 / SVD / 家族 Hook)"]
        USB["纯 USB 探针枚举 (ST-LINK / CMSIS-DAP + 原始序列号)"]
        ROUTER["后端路由: OpenOCD 主力 | CubeProgrammer (ST-LINK 维护) | pyOCD (P2 .FLM)"]
        GDB["Arm GDB MI3 会话 (源码断点 / 栈帧 / Watch / Memory / 只读 SVD)"]
    end

    MDK --> P_KEIL
    GNU --> P_CMAKE
    GNU --> P_MAKE
    PACK --> CHIP
    PACK --> DB
    SHARED --> Providers
    SHARED --> DeviceLayer

    P_CMAKE --> DB
    P_CMAKE --> ART
    P_MAKE --> DB
    P_MAKE --> ART
    P_KEIL --> DB
    P_KEIL --> ART

    DB --> CLANGD["clangd 语言服务"]
    ART --> ROUTER
    CHIP --> ROUTER
    USB --> ROUTER
    ROUTER --> GDB
```

---

## 2. 模块一：零体积本机工具链收编与版本锁定（`T2`）

### 2.1 三层数据模型设计

在不破坏现有 `%APPDATA%\Pinara\config\tools.toml`（`USER_TOOLS_SCHEMA_VERSION` 平滑升级至 `2`，保留 v1 自动迁移）的前提下，将“单一全局二进制路径”拆分为**编译器套件 Profile**、**共享宿主工具**与**本机 CMSIS-Pack 索引**：

1. **`pinara-core::toolchain`（纯领域模型）**
   - `CompilerFamily`：`ArmGnu` | `KeilAc6` | `KeilAc5` | `EspIdfManaged`。
   - `CompilerProfileSpec`：
     - `profile_id: String`（例如 `"arm-gnu-15.3"`、`"keil-ac6-6.22"`、`"keil-ac5-5.06u7"`）；
     - `family: CompilerFamily`；
     - `root_dir: PathBuf`；
     - `compiler_c: PathBuf`、`compiler_cxx: Option<PathBuf>`、`assembler: PathBuf`、`linker: PathBuf`、`objcopy_or_fromelf: Option<PathBuf>`；
     - `detected_version: String`、`raw_version_line: String`；
     - `system_include_dirs: Vec<PathBuf>`（供 Keil 派生 `clangd` 数据库使用）。
   - `HostToolKind`（扩展原有 `ToolKind`）：
     - 构建编排：`Cmake`、`Ninja`、`GnuMake`、`KeilUv4`；
     - 语言与调试：`Clangd`、`ArmGdb`、`OpenOcd`（附带结构化 `scripts_dir: Option<PathBuf>`）；
     - ST 外部协同：`Stm32CubeMx`、`Stm32CubeProgrammerCli`（附带 `external_loaders_dir: Option<PathBuf>`）；
     - 可选扩展后端：`PyOcd`、`StLinkGdbServer`。
   - `ProjectToolchainBinding`（存于 `.pinara/project.toml`，按默认构建或按 Target 覆盖）：
     - 仅存可移植语义：`family`、`preferred_version_prefix: Option<String>`、`required_packs: Vec<PackRequirement>`；
     - 本机具体 Profile ID 映射或路径覆盖存于 `.pinara/local.toml` 与用户级 `tools.toml`。

2. **`pinara-engine::tools::keil_st_discovery`（本机生态只读扫描器）**
   - **Keil MDK 发现**：
     - 探测顺序：用户显式配置的 MDK 根目录 → Windows 注册表 `HKLM\SOFTWARE\WOW6432Node\Keil\Products\MDK`（只读查询安装路径）→ 常见目录（`C:\Keil_v5`、`D:\Keil_v5`、`E:\Keil_v5`）。
     - 解析 `<MDK_ROOT>\TOOLS.INI`：只读提取 `[UV2]` / `[ARM]` / `[ARMADS]` 下的 `PATH`、`RTEPATH` 及已注册的 `ARM\ARMCC*`、`ARM\ARMCLANG*` 子目录；定位 `UV4\UV4.exe`。
     - **隐私与安全约束**：严禁读取、记录或向日志输出 `TOOLS.INI` 中的 `LIC0` 等许可证串；对 MDK 5.37+ 未安装独立 AC5 的常见情形，明确标识“已检测到 Keil MDK（AC6 就绪，AC5 未安装）”。
   - **ST 官方工具发现**：
     - 扫描 `C:\Program Files\STMicroelectronics\STM32Cube\STM32CubeMX`、`STM32CubeProgrammer\bin\STM32_Programmer_CLI.exe`、`C:\ST\STM32CubeCLT_*` 及 WinGet/常见盘符目录；分别独立标记 `CubeMX`、`CubeProgrammer CLI`、`ExternalLoader`、`ST-LINK_gdbserver` 与自带 `SVD` 目录状态，不以单一目录存在推断其余组件可用。
   - **OpenOCD 资源绑定**：
     - 将现有 `inspect_tool_extra_note` 升级为结构化字段 `OpenOcdInstallation { executable, scripts_dir, version }`，确保后续烧录与调试始终传入与该二进制匹配的 `-s <scripts_dir>`。

3. **`pinara-engine::packs`（本机 CMSIS-Pack 按需只读索引）**
   - 搜索根目录优先级：用户指定目录 → 环境变量 `CMSIS_PACK_ROOT` → `TOOLS.INI` 的 `RTEPATH` → `%LOCALAPPDATA%\Arm\Packs` → `<MDK_ROOT>\ARM\PACK`。
   - **两级按需加载（防止启动扫盘卡顿）**：
     - 一级轻量目录索引：仅枚举 `<Vendor>/<PackName>/<Version>/*.pdsc` 文件路径与版本号（毫秒级完成，缓存于应用缓存目录）；
     - 二级按需解析：仅当工作区打开指定芯片（来自 `.uvprojx` `<Device>`、`.ioc` `Mcu.UserName` 或用户选择）时，后台解析对应 `.pdsc` 的 `family -> subFamily -> device -> variant` 继承树，提取：
       - 内核与 FPU（如 `Cortex-M3`、`Cortex-M4` + `SP_FPU`）；
       - `<memory>` 地址段（`IROM1` / `IRAM1` / `CCMRAM` 起始地址与字节容量）；
       - `<debug svd="..."/>` 对应的本机 `.svd` 绝对路径（校验相对路径不越界且文件存在）；
       - `<algorithm name=".../*.FLM" start="..." size="..." default="1"/>` Flash 算法引用。
   - 界面与领域模型严格区分三种独立状态：**`有芯片参数/SVD`** ≠ **`有烧录后端支持`** ≠ **`已通过真板验证`**。

### 2.2 CMake 构建环境确定性注入

针对 `CubeMX CMake + Arm GCC` 工程，补齐 `T2-03` 闭环：

1. `ResolvedGnuToolchain` 生成确定性环境变量覆盖表：将所选 `ArmGnu` Profile 的 `bin` 目录、`Ninja` 所在目录置于子进程 `PATH` 首位。
2. `crates/pinara-engine/src/cmake/presets.rs` 解析 `CMakePresets.json` / `CMakeUserPresets.json` 中的 `$env{...}` 时，接收同一份覆盖环境字典，保证 Pinara 预判的 `binaryDir`、文件锁路径、File API 查询写入路径与 CMake 实际执行环境 100% 一致。
3. 当使用 Pinara 托管生成的桥接配置（写入 `CMakeUserPresets.json`，绝不污染版本库中的 `CMakePresets.json`）或首次配置新构建目录时，显式固定 `CMAKE_MAKE_PROGRAM` 为选定 `ninja.exe` 绝对路径。
4. `file_api.rs` 将 `CMAKE_MAKE_PROGRAM` 纳入 `INTERESTING_CACHE_KEYS`，Configure 完成后同时比对 `toolchains-v1` 的 C/C++/ASM 编译器路径与 `CMAKE_MAKE_PROGRAM`；切换不同编译器 Profile 时自动使用隔离构建目录（如 `build/<preset>-<profile_id>`），防止 CMake Cache 编译器冲突报错。

---

## 3. 模块二：多构建提供者与统一固件产物契约（`B2`）

### 3.1 统一构建与产物契约（解除 CMake 独占假设）

在 `pinara-core::build` 与 `pinara-core::artifact` 中建立跨构建器公共契约：

```rust
/// 工程构建提供者类型
pub enum BuildProviderKind {
    Cmake,
    EspIdf,
    KeilUvprojx,
    Makefile,
}

/// 跨构建系统唯一标识一个可构建固件目标
pub struct BuildTargetIdentity {
    pub provider: BuildProviderKind,
    /// 相对于工作区根目录的工程描述文件（如 "CMakeLists.txt"、"MDK-ARM/Demo.uvprojx"、"Makefile"）
    pub project_file: PathBuf,
    /// 目标或构建配置名（CMake 为 "<preset>::<target>"，Keil 为 "<TargetName>"，Make 为 "<goal>"）
    pub target_key: String,
}
```

- **同目录多工程共存**：典型 STM32 仓库常在根目录含 `.ioc` 与 `CMakeLists.txt`/`Makefile`，同时在 `MDK-ARM/` 子目录含 `.uvprojx`。工作区只读扫描识别全部候选入口，顶栏或工程面板允许用户显式选择活跃入口并持久化至 `.pinara/project.toml`，不静默猜选。
- **统一烧录/调试准入**：`flash_inputs()` 与 `debug_request()` 改为核对 `artifact.target_identity == active_target_identity`，同时保留 `modified_during_build == false` 与 `ArtifactStore` SHA-256 快照钉住（Pin）机制。

### 3.2 Keil `.uvprojx` 原生接入（P0 `UV4 -b` 保真构建 + P1 派生 Ninja）

#### 阶段 1（P0 必做）：`.uvprojx` 只读解析与 `UV4.exe` 后台构建
1. **只读解析器（`pinara-core::keil::uvprojx`）**：
   - 支持 UTF-8（含或不含 BOM）及旧版 GBK/ANSI XML 头声明的 `.uvprojx` 只读解析，绝不回写修改用户的 `.uvprojx` 或 `.uvoptx`。
   - 提取每个 `<Target>` 的：
     - `<TargetName>`、芯片 `<Device>`、`<Vendor>`、`<PackID>`、`<Cpu>` 摘要；
     - 编译器版本选择（`<uAC6>`：`0` 为 AC5，`1` 为 AC6，结合 `<pCCUsed>` 校验本机匹配 Profile）；
     - 产物类型（区分可执行固件与静态库 `<CreateExecutable>` / `<CreateLib>`，静态库 Target 禁用烧录与调试按钮）；
     - 精确产物路径：基于 `.uvprojx` 所在目录拼接 `<OutputDirectory>` 与 `<NameOfExecutable>`（默认扩展名 `.axf`）；
     - C/C++/ASM 宏定义（`<VariousControls><Define>`）、包含路径（`<IncludePath>`，统一规范化 `\` 与相对路径）、语言标准、优化等级、MicroLIB 开关、`.sct` 分散加载文件路径；
     - `<Groups>` 源文件树及分组级/单文件级“排除构建（`<IncludeInBuild>0</IncludeInBuild>`）”与独立编译参数覆盖。
2. **`UV4.exe` 受控构建执行器（`pinara-engine::keil::uv4_runner`）**：
   - 仅在工作区已信任（`WorkspaceTrustState::Trusted`）后允许启动。
   - 通过 `ProcessRunner`（参数数组直传、Windows Job Object 进程树托管、支持取消与超时）调用：
     `UV4.exe -b <uvprojx_abs_path> -t <TargetName> -j0 -o <pinara_temp_log_path>`
   - **构建日志流式追踪与退出码精确判定**：
     - 后台异步跟随 `<pinara_temp_log_path>` 新增行，按 20 Hz 批次推送到构建输出面板；
     - **退出码映射表（严禁套用“非 0 即失败”）**：
       - `0` → `BuildStatus::Succeeded`（无错误无警告）；
       - `1` → `BuildStatus::SucceededWithWarnings`（**仅有警告，构建成功，允许继续捕获 `.axf` 并进入烧录/调试**）；
       - `2` → `BuildStatus::Failed`（编译或链接错误）；
       - `3` → `BuildStatus::Failed`（致命错误）；
       - `11 / 12 / 13 / 15 / 20` → 细分映射为工程文件无法打开、设备未安装（提示缺失 DFP）、工具链/License 错误等可定位状态。
   - **版本锁定事后核验**：从构建日志首部或编译器输出核对本次实际调用的 `ArmCC` / `ArmClang` 版本号是否与所选 Profile 一致；若漂移则明确告警。
   - **确定性 `.axf` 快照捕获**：仅当本次构建状态为成功（退出码 `0` 或 `1`）时，读取该 Target 声明的 `<OutputDirectory>/<NameOfExecutable>.axf`，校验 ELF32 `EM_ARM` 魔数与文件可读性（若本次构建前已记录旧文件指纹且构建耗时内无重链，亦允许无变化增量成功沿用；**若退出码 `>= 2` 或用户取消，即使磁盘残留上一次的 `.axf` 也绝对禁止捕获或烧录**）。
3. **Keil 编译器诊断解析（`pinara-core::diagnostics`）**：
   - 新增三类诊断解析器并统一支持 Windows 盘符、相对路径、中文目录及 CP936/UTF-8 混合解码：
     - **AC5 (`armcc` / `armasm`)**：`"<path>", line <line>: Error/Warning:  #<code_id>: <message>` 及 `<path>(<line>): error/warning: #<code_id>: <message>`；
     - **AC6 (`armclang`)**：标准 Clang `<path>:<line>:<col>: error/warning: <message> [-Wflag]`；
     - **链接器 (`armlink`)**：`Error: L6xxxE: <message>`、`Warning: L6xxxW: <message>`（针对 Flash/RAM 空间溢出如 `L6406E: No space in execution regions` 提取溢出段大小与区域名）。
   - 问题面板诊断来源徽标按实际工具显示 `AC5`、`AC6`、`armlink`、`GCC`、`ld` 或 `clangd`，移除固定写死 `GCC` 的旧展示。

#### 阶段 2（P1 按需加速）：派生 Ninja 直调 `armclang` / `armcc`
- 针对实测 `UV4 -b` 增量构建耗时明显偏慢的 Target，在 `.pinara/derived/<target>/build.ninja` 生成独立构建图（输出目录与 `UV4` 原生 `Objects/` 彻底隔离）。
- **严格准入与不静默双跑原则**：生成前静态检查 `.uvprojx` 是否包含未覆盖特性（如自定义前后置脚本 `<BeforeMake>`/`<AfterMake>`、未映射的复杂 RTE 生成器或特殊链接选项）；若存在未覆盖项，在**启动前**直接路由至 `UV4 -b` 并提示原因；一旦 Ninja 已开始执行并报错，绝不静默重跑 `UV4`。
- 以 µVision 导出的 `.bat`、`*.__i`、`*.lnp` 作为离线测试对标基准，验收可加载段地址/内容、中断向量表及真板运行行为一致性。

### 3.3 CubeMX `Makefile` 薄封装与 `.ioc` 一键联动

1. **`Makefile` Provider（`B2-04`）**：
   - 自动识别含 `Makefile` + 同目录 `.ioc`（或标准 CubeMX Makefile 头部特征 `BUILD_DIR` / `TARGET`）的工程；
   - 执行时将锁定的 `ArmGnu` Profile `bin` 与 `GnuMake` 注入子进程 `PATH`，支持并行参数 `-j<N>` 与取消清理；
   - 从解析到的 `$(BUILD_DIR)/$(TARGET).elf`（或 `.pinara/project.toml` 确认路径）捕获 `BuildArtifact` 快照。
2. **CubeMX `.ioc` 协同闭环（`B2-05`）**：
   - 当工作区检测到 `*.ioc` 文件时，顶栏与侧栏工程面板提供**「用 CubeMX 打开 `.ioc`」**按钮（若未探测到本机 `STM32CubeMX.exe`，点击直达工具设置页定位）。
   - `watcher.rs` 对 `.ioc`、CubeMX 生成目录（`Core/`、`Drivers/`、`cmake/stm32cubemx/`、`CMakeLists.txt`、`Makefile`）的批量写入事件做防抖合并（例如静默窗口 800 ms，且在构建进行中延后触发）：
     - 若当前活跃为 `CMake` Provider：自动在后台排队执行一次 Reconfigure + File API 刷新 + `clangd` 编译数据库重载；
     - 若当前活跃为 `Keil` 或 `Makefile` Provider：自动重扫工程描述文件、重新生成 `.pinara/derived/` 清洗版 `compile_commands.json` 并通知 `clangd` 刷新；
     - 若工作台内已打开被 CubeMX 重新生成覆盖的干净标签页，自动平滑重载；若该标签页有用户未保存修改，弹出冲突提示条供对比或保留，绝不静默丢弃用户编辑。

---

## 4. 模块三：跨工具链语言服务与固件空间分析（`L2` / `A2`）

### 4.1 Keil AC5 / AC6 与 Makefile 的 `clangd` 派生数据库（`L2-01`）

为了让传统 Keil `.uvprojx` 工程拥有与现代 CMake 工程同级的秒级跳转、补全与条件宏高亮，在 `pinara-core::keil::clangd_db` 中生成**只供 `clangd` 消费的派生编译数据库**（写入 `.pinara/derived/<target>/compile_commands.json`）：

1. **驱动与架构参数转换规则**：
   - **禁止**将 `armcc.exe` 加入 `clangd --query-driver`（`armcc` 不兼容 GCC/Clang 驱动查询参数）。
   - 根据 Target 内核与 FPU 自动映射标准 Clang Target Triple：
     - Cortex-M0 / M0+ → `--target=thumbv6m-none-eabi -mcpu=cortex-m0`（或 `cortex-m0plus`）；
     - Cortex-M3 → `--target=thumbv7m-none-eabi -mcpu=cortex-m3`；
     - Cortex-M4（无 FPU / 软浮点）→ `--target=thumbv7em-none-eabi -mcpu=cortex-m4 -mfloat-abi=soft`；
     - Cortex-M4F（单精度硬浮点）→ `--target=thumbv7em-none-eabi -mcpu=cortex-m4 -mfpu=fpv4-sp-d16 -mfloat-abi=hard`；
     - Cortex-M7（单/双精度硬浮点）→ `--target=thumbv7em-none-eabi -mcpu=cortex-m7 -mfpu=fpv5-d16 -mfloat-abi=hard`（按 `<Cpu>` FPU 字段精确匹配）；
     - Cortex-M33 → `--target=thumbv8m.main-none-eabi -mcpu=cortex-m33`。
2. **方言宏、系统头与参数清洗**：
   - **剥离不兼容开关**：移除 `--cpu=*`、`--apcs=*`、`--strict`、`-Otime`、`-Ospace`、`--split_sections`、`--diag_suppress=*`、`--diag_error=*`、`--feedback=*`、`--xref`、`--omf_browse=*`、`--depend=*`。
   - **注入编译器身份宏与标准头**：
     - **AC5 Target**：显式添加 `-D__CC_ARM`、`-D__ARMCC_VERSION=5060960`（按实际探测版本生成）、`-D__arm__`，并注入 `<AC5_ROOT>/include` 及 Target 引用的本机 CMSIS-Pack 头文件目录；针对常见 AC5 关键字（如 `__weak`、`__packed`、`__irq`）可通过可选的派生预包含垫片头 `.pinara/derived/pinara_ac5_clangd_shim.h`（`-include ...`）消除语法假红线，**完全不修改用户任何源码文件**。
     - **AC6 Target**：保留其原生 Clang 兼容的 `-std=*`、`-D*`、`-I*` 顺序，注入 `-D__ARMCC_VERSION=6xxxxxx` 与 `<AC6_ROOT>/include`；可将本机受信任的 `armclang.exe` 按需验证或直接使用头文件显式注入。
3. **诚实的诊断边界展示**：
   - 状态栏 `clangd` 面板对派生数据库明确标记「派生索引视图（AC5/AC6 兼容映射）」，提示构建通过与否始终以编译器构建输出为准。

### 4.2 编译完成自动 Flash / RAM 占用分析（`A2-01` / `A2-02`）

每次构建成功捕获 `BuildArtifact` 快照时，在后台纯 Rust 解析器（`pinara-core::elf_size`）中同步产出 `FirmwareMemoryUsage`：

1. **精确 LMA / VMA 静态占用算法（拒绝把 `text/data/bss` 粗暴错标）**：
   - 解析 ELF32 Section Headers（`SHF_ALLOC`）与 `PT_LOAD` Program Headers：
     - 彻底排除非驻留段（`.debug_*`、`.zdebug_*`、`.comment`、`.symtab`、`.strtab`、`.ARM.attributes`）；
     - **Flash 占用字节** = 所有加载地址（LMA）落在 Flash 地址区间且占文件镜像的段字节总和（包含 `.isr_vector`/`RESET`、`.text`、`.rodata`、`.ARM.exidx` 以及 `.data` / `RW` 段的 ROM 初始化镜像）；
     - **RAM 占用字节** = 所有运行地址（VMA）落在 SRAM / CCMRAM 地址区间的 `SHF_ALLOC` 段字节总和（包含 `.data` / `RW` 运行态大小 + `.bss` / `ZI` `SHT_NOBITS` 大小，若链接脚本定义了固定保留的 `.heap` / `.stack` 段则单独标注“含静态栈/堆保留区”，明确说明静态保留值不等于运行时峰值）。
   - 对于 **Keil `UV4` 构建**，同时解析 `armlink` 输出的 `Program Size: Code=<c> RO-data=<ro> RW-data=<rw> ZI-data=<zi>` 原始摘要并同屏展示（公式对照：`Flash ≈ Code + RO-data + RW-data`，`RAM = RW-data + ZI-data`），满足老 Keil 用户的阅读直觉。
2. **容量对比与增量趋势反馈**：
   - 若当前工程已关联合法芯片容量（来自 DFP `.pdsc`、`.ioc` 或芯片配置，且未检测到外部 Flash / 未知自定义分散区域）：在构建结果栏直接绘制双色紧凑进度条：
     `Flash: 38.4 KiB / 64.0 KiB (60.0%) [Δ +128 B]` · `RAM: 6.2 KiB / 20.0 KiB (31.0%) [Δ 0 B]`（当超过 85% 标琥珀色预警，溢出时结合链接器错误高亮溢出字节数）。
   - 若芯片总容量未知或使用多块离散 RAM（如 `SRAM1 + CCMRAM`）：按各内存区或绝对字节数 + `Δ` 差值展示，绝不编造分母百分比。
   - `A2-02`（P1 进阶）：增加可展开的「固件空间明细面板」，按 Section 和 ELF Symbol Table（`STT_OBJECT` / `STT_FUNC`）列出占用 Flash / RAM 最大的 Top 30 函数与全局数组，点击符号直接跳转到源码定义。

---

## 5. 模块四：双探针（ST-LINK & CMSIS-DAP）随插随用与调试增强（`F2` / `D2` / `W2`）

### 5.1 三层设备模型拆分（解耦 `DeviceProfile`）

将当前耦合了“芯片 + 探针 + OpenOCD 脚本”的 `DeviceProfile` 拆分为三个正交层，实现**“换探针不改工程，换编译器不改调试路由”**：

1. **目标芯片规格（`TargetChipSpec`，归属 `.pinara/project.toml` 或从 `.ioc` / `.uvprojx` 自动推导）**：
   - `chip_name: String`（如 `"STM32F103C8Tx"`、`"STM32F407VETx"`、`"STM32G431CBTx"`）；
   - `family_id: Stm32FamilyKind`（映射 OpenOCD target 脚本如 `target/stm32f1x.cfg`、`target/stm32f4x.cfg`、`target/stm32g4x.cfg`、`target/stm32h7x.cfg`）；
   - `cpu_tap_name: String`（如 `"stm32f1x.cpu"`、`"stm32f4x.cpu"`，将原硬编码的 `-work-area-backup 1` 与 `gdb-detach` 事件钩子转为按芯片家族参数化生成）；
   - `memory_regions: Vec<MemoryRegionSpec>`（Flash / SRAM / CCMRAM 起始地址与字节长度，优先取自本机匹配 DFP `.pdsc` 或内置已验证表）；
   - `svd_source: Option<SvdAssetRef>`（指向本机 Keil DFP 或 CubeProgrammer/CubeCLT 中的 `.svd` 文件）；
   - `support_tier: SupportTier`（仅真板实测通过的“芯片家族 + 探针类型 + 后端”三元组标记为 `Verified`，其余诚实显示 `Experimental`）。

2. **纯 USB 探针非侵入式枚举与选择（`ConnectedProbe` / `ProbeSelector`，归属 `.pinara/local.toml`）**：
   - **修复隐患 1（禁止刷新列表接触目标 MCU）**：新增 `pinara-engine::flash::usb_probes` 模块，仅通过 Windows 原生设备信息/USB 描述符只读枚举当前已连接的 `ST-LINK`（VID `0x0483`：V2 / V2-1 / V3）与 `CMSIS-DAP / DAPLink`（接口字符串或产品名含 `CMSIS-DAP`，自动对同一物理复合设备的 HID v1、WinUSB bulk v2、CDC 虚拟串口、MSC U 盘接口按容器 ID/序列号去重）。原 `build_openocd_probe_plan()` 仅保留在用户显式点击「连接并检测目标芯片」按钮时触发，彻底移出设备刷新路径。
   - **修复隐患 2（保留原始序列号大小写）**：将 `ProbeSelector` 拆为 `raw_serial: Option<String>`（**原样传给 OpenOCD `adapter serial` 或后端命令行，绝不强转大写**）与 `match_key()`（大小写不敏感比较键，用于设备互斥锁 `DeviceLockRegistry` 与本机记忆匹配）。
   - **零打扰选择策略**：
     - 本机只插了 1 支可用探针时：自动选中并在顶栏/状态栏显示 `ST-LINK/V2` 或 `CMSIS-DAP (SN: ...)`；
     - 本机同时插了 `>= 2` 支探针时：优先匹配 `.pinara/local.toml` 上次为该工作区记忆的探针序列号；若未记忆或原探针已拔出，在执行烧录/调试前弹出一次轻量探针选择器并记住选择，绝不盲烧到错误板卡。

3. **设备后端路由器（`DeviceBackendRouter`）**：

| 探针与操作场景 | 路由的后端实现 | 关键行为与约束 |
| --- | --- | --- |
| **已支持 STM32 内置 Flash 烧录 / `GDB/MI3` 源码调试（插 `ST-LINK` 或 `CMSIS-DAP`）** | `OpenOcdBackend`（强制传入探测绑定的 `-s <scripts_dir>`） | 按当前探针自动拼装 `interface/stlink.cfg` 或 `interface/cmsis-dap.cfg` + 芯片家族 `target/stm32*.cfg`；复用现有快照哈希复核、`DeviceLockRegistry` 与 `GDB/MI3` 状态机。任何阶段失败立即报告，**严禁在写入或校验中途静默切换另一后端重试**。 |
| **插 `ST-LINK` 执行高级芯片维护或外部存储编程** | `CubeProgrammerCliBackend`（调用本机 `STM32_Programmer_CLI.exe`） | 仅在探针为 `ST-LINK` 时开放；承载独立二级弹窗中的**读取设备信息、Option Bytes / 读保护（RDP）解除、整片擦除（Mass Erase）**及外部 QSPI/OSPI `.stldr` Loader 烧录。 |
| **插 `CMSIS-DAP` 调试 OpenOCD 暂缺 Flash 驱动的新器件（P2 扩展）** | `PyOcdPackBackend`（调用 `pyocd` + 指定本机 DFP `.pack`/目录） | 直接消费本机 Keil CMSIS-Pack 中的 `.FLM` 算法启动 GDB Server，上层 `arm-none-eabi-gdb`（MI3）断点、栈帧与变量面板 100% 复用。 |

### 5.2 Keil `.axf` 烧录与 GDB/MI3 源码调试兼容加固（`D2-02`）

1. **DWARF 版本与压缩段预检升级**：
   - 升级 `pinara-core::artifact::inspect_elf_debug_sections`：解析 `.debug_info` 编译单元头部的 DWARF 版本号（区分 DWARF-2 / 3 / 4 / 5），并识别 `SHF_COMPRESSED` 标志与 `.zdebug_*` 压缩调试段，在 `ElfDebugInfo` 中记录 `dwarf_versions: Vec<u8>` 与 `has_compressed_debug: bool`。
   - 没有源码行表（如纯符号 Release `.axf`）仍允许烧录校验，但禁用源码单步调试并给出清晰提示。
2. **分散加载（`.sct`）下载与校验一致性**：
   - 针对 `armlink` `.sct` 生成的多加载区 `.axf`，统一核对“独立烧录（OpenOCD `program ... verify`）”与“调试启动（下载 + `verify_image` + `symbol-file`）”两条路径：
     - 离线与真板建立 4 份长期回归样本：**GCC Debug ELF**、**Keil AC6 Debug AXF（DWARF-4）**、**Keil AC5 Debug AXF（DWARF-3）**、**含自定义 `.sct` 的 AXF**；
     - 若检测到外部 Flash 分区或签名后 `.bin/.hex` 派生镜像，支持将“用于 GDB 符号表的 `.axf`”与“实际写入芯片的镜像”绑定在同一构建记录中。

### 5.3 嵌入式主力调试三件套（`D2-03` / `D2-04`）

全部严格绑定现有 `StopId`（停点代次），目标一旦恢复运行（`Running`）或断线（`Disconnected`），立即冻结/置灰旧数值，绝不拿上一停点缓存冒充实时值：

1. **持久 Watch 观察面板（`D2-03`）**：
   - 表达式列表持久化至工作区本地会话状态（不污染 Git）；
   - 每次停点在当前选中栈帧上下文批量求值，数值相对上一停点发生变化时高亮提示；对被编译器优化掉的变量如实显示 `<optimized out>`，数组/结构体按需分页展开（单次上限可控，防止大缓冲拖垮 MI 通道）。
2. **停点 Memory 十六进制查看器（`D2-03`）**：
   - 支持输入十六进制地址（如 `0x20000000`、`0x08000000`）或全局变量/指针表达式定位起始地址；
   - 通过 GDB MI `-data-read-memory-bytes` 按可视窗口分页拉取（默认单页 256 ~ 1024 字节，滚动按需加载），并排显示地址、16 字节 HEX/32-bit Word 视图与 ASCII 预览，越界或未映射地址如实展示读取失败范围。
3. **只读 SVD 外设寄存器视图（`D2-04`，直接复用本机 Keil DFP / ST SVD）**：
   - `pinara-core::svd` 实现轻量流式/按需 CMSIS-SVD XML 解析器：完整处理外设 `derivedFrom` 继承、寄存器簇/数组 `dim` 展开、位域 `[msb:lsb]` 掩码提取与枚举值语义说明，支持按外设名/寄存器名即时搜索过滤。
   - **安全红线（防止读坏硬件状态位）**：
     - 严格解析 `<access>` 与 `<readAction>`（如 `clear`、`set`、`modify`、`modifyExternal`）；
     - **严禁在停点自动遍历读取整棵 SVD 树**！仅当用户展开具体外设组时，读取该组内**无 `readAction` 副作用且可读**的寄存器；
     - 对带有 `readAction` 副作用（典型如串口数据寄存器 `DR`/`RDR`、部分状态清除寄存器）或只写（`write-only`）的寄存器，默认显示「含读取副作用 / 只写」安全角标，只有用户单独点击该行右侧「显式读取」按钮时才发起单次读取。

### 5.4 顶栏一键工作流与串口避让协同（`W2-01`）

1. **单次意图组合流水线**：
   - 顶栏核心动作收敛为三个直觉按钮：**「构建」**、**「烧录运行」**（一键构建并下载复位）、**「调试」**（一键构建、下载校验并停在 `main`）。
   - 点击「烧录运行」或「调试」时，工作台自动串行执行：
     `保存工程内脏文档 → 按需 Configure（仅 CMake 未配置或失效时）→ 构建当前活跃 Target → 校验本次构建成功且快照未脏 → 获取探针锁并执行烧录 / 进入 GDB 调试`。
   - **安全熔断**：前面任何一步出现错误、超时或用户取消，流水线立即停止并聚焦对应错误面板，**绝对不会降级去烧录上一版残留的成功固件**。
2. **串口占用协同**：
   - 当烧录操作需使用同一 COM 端口（如 ESP-IDF 串口烧录、未来 UART ISP 烧录）或复合调试探针在复位枚举期间触发虚拟串口瞬断时，自动暂挂工作台内同设备串口监视器并在烧录结束后按原设备身份自动重连，在串口时间轴插入清晰的 `--- 烧录会话暂挂 / 已重连 ---` 分隔标记。

---

## 6. 细化模块任务总表与分工拓扑

> **并行开发分工约定**：遵循仓库协作规范，`crates/pinara-core` 与 `crates/pinara-engine` 的领域建模、文件解析、子进程、协议与硬件后端任务优先交由 **Codex** 实现并补齐单元/集成测试；`apps/pinara` 的 GPUI 面板交互（拆分为 `#[inline(never)] -> AnyElement` 辅助函数防止 Windows MSVC Debug 栈溢出，悬停显隐统一使用 `.invisible()/.visible()` 避开 `Display::None` 陷阱）与 `crates/pinara-core/locales/` 中英双语文案交由 **Antigravity** 实现；多工作树并发验证时使用独立 `--target-dir`。

### 6.1 任务依赖拓扑图

```mermaid
flowchart LR
    T201["T2-01 多编译器与宿主工具模型"] --> T202["T2-02 Keil MDK / ST / Pack 只读发现"]
    T201 --> T203["T2-03 CMake 套件环境注入与核验"]
    T202 --> T204["T2-04 工具链与套件设置 UI"]

    T201 --> B201["B2-01 统一构建契约与产物解耦"]
    B201 --> B202["B2-02 .uvprojx 只读解析器"]
    T202 --> B203["B2-03 UV4 -b 执行器与 Keil 诊断"]
    B202 --> B203
    B201 --> B204["B2-04 CubeMX Makefile 薄封装"]
    T202 --> B205["B2-05 CubeMX .ioc 打开与重生成刷新"]
    T203 --> B205
    B203 --> B206["B2-06 (P1) Keil 派生 Ninja 加速"]

    B202 --> L201["L2-01 Keil/Make 派生 clangd 数据库"]
    B201 --> A201["A2-01 ELF/AXF Flash & RAM 占用计算"]
    A201 --> A202["A2-02 构建占用进度条与符号明细 UI"]

    T202 --> F201["F2-01 三层设备模型与纯 USB 探针枚举"]
    B201 --> F202["F2-02 ST-LINK & DAPLink 双探针路由"]
    F201 --> F202
    F202 --> D201["D2-01 解除 F103 调试锁死与家族策略"]
    B203 --> D202["D2-02 AC5/AC6 AXF 烧录与 GDB 调试加固"]
    D201 --> D202
    D201 --> D203["D2-03 持久 Watch 与停点 Memory 面板"]
    T202 --> D204["D2-04 只读 SVD 解析与外设寄存器面板"]
    D201 --> D204
    F202 --> W201["W2-01 顶栏一键构建烧录/调试与串口协同"]
    D201 --> W201
    F202 --> F203["F2-03 (P2) CubeProgrammer 维护与 pyOCD .FLM"]
```

### 6.2 P0 阶段任务细化表（核心目标：新老两类工程 + 两支探针全部开箱日用）

| 任务 ID | 任务名称 | 建议分工 | 主要修改范围 | 前置依赖 | 核心交付内容与验收标准 |
| --- | --- | --- | --- | --- | --- |
| **T2-01** | 多编译器套件与宿主工具领域模型升级 | Codex | `crates/pinara-core/src/tools.rs`<br/>`crates/pinara-core/src/project.rs`<br/>`crates/pinara-engine/src/persistence/tools_config.rs` | 无 | 定义 `CompilerFamily`、`CompilerProfileSpec`、`OpenOcdInstallation`（含结构化 `scripts_dir`）、扩展宿主工具枚举（`KeilUv4`、`GnuMake`、`Stm32CubeMx`、`Stm32CubeProgrammerCli`）；支持 `tools.toml` v1 → v2 无损读取迁移与 Target 级 `toolchain_profile` 绑定模型。**验收**：新旧 schema 反序列化与迁移单测全绿。 |
| **T2-02** | 本机 Keil MDK、ST 工具与 CMSIS-Pack 按需只读发现 | Codex | `crates/pinara-engine/src/tools/`<br/>`crates/pinara-core/src/packs.rs`<br/>`crates/pinara-engine/src/packs/` | T2-01 | 只读扫描 Keil `TOOLS.INI`（提取 `UV4`、`ARMCC`、`ARMCLANG`、`RTEPATH`，过滤全部许可证字段）、ST `CubeMX`/`CubeProgrammer` 目录；实现 `.pdsc` 两级按需索引（解析芯片 Flash/RAM 区间、`.svd` 与 `.FLM` 路径，防路径穿越）。**验收**：合成 `TOOLS.INI`（含 MDK 5.37+ 无 AC5 场景）与 `.pdsc` 继承链单元测试 + 本机实测发现耗时 < 300 ms。 |
| **T2-03** | CMake 套件环境确定性注入与双工具链隔离 | Codex | `crates/pinara-engine/src/cmake/mod.rs`<br/>`crates/pinara-engine/src/cmake/build.rs`<br/>`crates/pinara-engine/src/cmake/presets.rs`<br/>`crates/pinara-engine/src/cmake/file_api.rs` | T2-01 | `BuildFrontend::Cmake` 注入锁定 `ArmGnu` `bin` 与 `Ninja` 环境；`presets.rs` `$env{...}` 共享同一环境字典；首次配置固定 `CMAKE_MAKE_PROGRAM` 并将其纳入 File API 缓存核验；套件切换隔离 `build/` 子目录。**验收**：自动化测试构造两套假/真 GCC 且系统 `PATH` 故意指向另一套，验证 CMake 100% 选用指定套件（含中文与空格路径）。 |
| **T2-04** | 工具链套件、本机生态与 DFP 状态设置界面 | Antigravity | `apps/pinara/src/panels/tools_settings.rs`<br/>`crates/pinara-core/locales/settings/tools.toml` | T2-02<br/>T2-03 | 设置页升级为「已发现编译器套件（GNU / AC6 / AC5）」「共享工具与 ST 套件」「本机 CMSIS-Pack 芯片库摘要」分组视图；清晰展示“项目要求 vs 本机解析 vs 实际采用”，支持一键重扫与手动定位目录。**验收**：中英双语切换完整，无阻塞 I/O，GPUI 离线渲染测试通过。 |
| **B2-01** | 统一构建提供者契约与非 CMake 产物解耦 | Codex | `crates/pinara-core/src/build.rs`<br/>`crates/pinara-core/src/artifact.rs`<br/>`crates/pinara-core/src/project.rs`<br/>`apps/pinara/src/app/flash.rs` | T2-01 | 引入 `BuildProviderKind` 与 `BuildTargetIdentity`；解除 `ProjectConfig::validate`、`flash_inputs`、`debug_request` 与 `plan_clangd_binding` 对 CMake Preset 的硬假设；支持同工作区并存 `.ioc` / `CMakeLists.txt` / `Makefile` / `.uvprojx` 时的显式入口切换。**验收**：旧 CMake 产物记录兼容读取，非 CMake 产物可合法通过烧录准入校验。 |
| **B2-02** | Keil `.uvprojx` 只读解析器 | Codex | `crates/pinara-core/src/keil/uvprojx.rs` | B2-01 | 只读解析 UTF-8 / GBK `.uvprojx` XML：提取多 Target、器件型号、DFP 依赖、AC5/AC6 选择、可执行/静态库类型、精确 `.axf` 输出路径、宏、Include、`.sct` 路径、分组及单文件排除/参数覆盖。**验收**：覆盖多 Target、文件级排除、GBK 中文路径分组与静态库 Target 的 fixture 单测全过，零原文件写入。 |
| **B2-03** | `UV4.exe -b` 受控构建执行器与 Keil 诊断导航 | Codex | `crates/pinara-engine/src/keil/uv4_runner.rs`<br/>`crates/pinara-core/src/diagnostics.rs` | T2-02<br/>B2-02 | 通过 `ProcessRunner` 执行 `UV4 -b -t -j0 -o`，实时流式跟踪构建日志；精确映射退出码（`0` 成功、`1` 仅警告成功、`>=2` 失败）；新增 `armcc` / `armclang` / `armlink` 诊断解析与编译器真实徽标；仅在本次成功时捕获该 Target 精确 `.axf` 至 `ArtifactStore`。**验收**：本机真实 `.uvprojx` 构建、故意引入错误时 <kbd>F8</kbd> 跳转准确且绝不捕获磁盘残留旧 `.axf`。 |
| **B2-04** | CubeMX `Makefile` 薄封装构建提供者 | Codex | `crates/pinara-engine/src/makefile/` | T2-03<br/>B2-01 | 识别标准 CubeMX/嵌入式 `Makefile`，注入锁定 `ArmGnu` 与 `GnuMake` 环境，支持并行构建、Job Object 取消与确定性 `.elf` 快照捕获。**验收**：CubeMX 生成的 Makefile 示例工程可一键构建、取消并产出合法 `BuildArtifact`。 |
| **F2-01** | 三层设备模型拆分与纯 USB 探针枚举 | Codex | `crates/pinara-core/src/flash.rs`<br/>`crates/pinara-engine/src/flash/usb_probes.rs` | T2-02 | 拆分 `TargetChipSpec` 与 `ProbeSelector`；保留 `raw_serial` 原始大小写（修 DAPLink 序列号大写 Bug）；实现纯 Windows USB VID/PID/接口只读枚举与复合设备去重，将侵入式 `build_openocd_probe_plan` 彻底移出列表刷新。**验收**：单测覆盖大小写混合序列号与复合 USB 去重；刷新探针时不触碰运行中的开发板。 |
| **F2-02** | `ST-LINK` 与 `CMSIS-DAP` 双探针自动路由与工程 UI | Codex + Antigravity | `crates/pinara-engine/src/flash/openocd.rs`<br/>`apps/pinara/src/app/flash.rs`<br/>`apps/pinara/src/panels/cmake_project.rs` | B2-01<br/>F2-01 | OpenOCD 自动携带绑定的 `-s <scripts_dir>`，按当前选中探针动态拼装 `stlink.cfg` / `cmsis-dap.cfg` + 芯片家族 `stm32*.cfg`；单探针自动使用、多探针按序列号记忆/弹窗选择；侧栏升级为通用「嵌入式工程与目标」面板（兼容 CMake / Makefile / Keil Target 选择）。**验收**：同一块 STM32 板先后插 ST-LINK 与 DAPLink，无需改工程配置即可完成烧录与校验。 |
| **D2-01** | 解除 F103 源码调试锁死与家族参数化策略 | Codex | `crates/pinara-engine/src/debug/session.rs`<br/>`apps/pinara/src/app/debug.rs` | F2-02 | 移除 UI 与引擎两处 `profile_id == STM32F103_MD_STLINK` 硬编码拦截；将 `work-area-backup` 与 `gdb-detach` 钩子改为按 `TargetChipSpec` 家族参数化注入；对 `Experimental` 组合在 UI 明示验证等级。**验收**：原有 F103 + ST-LINK 回归全过，同时真板跑通 DAPLink（及开发者手头主力 F1/F4 板）的启动、断点、单步、附加与断开。 |
| **D2-02** | Keil AC5 / AC6 `.axf` 烧录与 GDB/MI3 调试适配 | Codex | `crates/pinara-core/src/artifact.rs`<br/>`crates/pinara-engine/src/debug/` | B2-03<br/>D2-01 | `inspect_elf_debug_sections` 增加 DWARF 版本（2/3/4/5）与压缩调试段检测；实测并打通 AC6（DWARF-4）与 AC5（DWARF-3）真实 `.axf` 的烧录校验与 `arm-none-eabi-gdb` 符号加载、源码断点、栈帧与局部变量查看（处理 `.sct` 多段告警边界）。**验收**：四份基准样本（GCC / AC6 / AC5 / 自定义 `.sct`）离线与真板验证报告归档至 `docs/archive/`。 |

### 6.3 P1 阶段任务细化表（核心目标：追平并超越 Keil 日常编码、空间分析与外设调试体验）

| 任务 ID | 任务名称 | 建议分工 | 主要修改范围 | 前置依赖 | 核心交付内容与验收标准 |
| --- | --- | --- | --- | --- | --- |
| **L2-01** | Keil AC5/AC6 与 Makefile 的派生 `clangd` 数据库 | Codex | `crates/pinara-core/src/keil/clangd_db.rs`<br/>`crates/pinara-engine/src/lsp/` | B2-02 | 在 `.pinara/derived/<target>/compile_commands.json` 生成清洗版数据库（内核映射 Clang Triple、剥离 `armcc` 专有参数、注入 `__CC_ARM`/`__ARMCC_VERSION`、Keil 系统头与本机 DFP 头路径、可选 AC5 关键字预包含垫片头），绑定至 `clangd`。**验收**：打开真实 Keil HAL/标准库工程，跨文件 F12 跳转、宏条件灰显与补全正常，不产生编辑器满屏假红线。 |
| **B2-05** | CubeMX `.ioc` 一键打开与重生成自动同步 | Codex + Antigravity | `crates/pinara-engine/src/watcher.rs`<br/>`apps/pinara/src/app.rs` | T2-02<br/>T2-03 | 提供「用 CubeMX 打开 `.ioc`」入口；`watcher` 对 CubeMX 批量生成文件防抖合并，自动排队触发 CMake Reconfigure（或派生数据库重算）与 `clangd` 刷新，干净标签平滑重载、脏标签冲突保护。**验收**：在 CubeMX 新开一个 UART/TIM 外设并生成后，Pinara 自动识别新增源文件与宏，无需重启工程。 |
| **A2-01** | ELF / AXF 静态 Flash & RAM 占用计算与符号排行引擎 | Codex | `crates/pinara-core/src/elf_size.rs`<br/>`crates/pinara-core/src/artifact.rs` | B2-01 | 解析 ELF32 `SHF_ALLOC` / `PT_LOAD`（严格区分 LMA Flash 与 VMA RAM，排除调试段），联动解析 Keil `armlink` `Program Size` 输出，计算与上一次同 Target 成功构建的 `Δ` 字节变化及 Top 符号占用。**验收**：单测覆盖 `.data` 双计入（Flash LMA + RAM VMA）、`.bss` 仅计 RAM、多 RAM 区及溢出样本。 |
| **A2-02** | 构建结果 Flash / RAM 进度条与空间明细面板 UI | Antigravity | `apps/pinara/src/panels/build_output.rs`<br/>`crates/pinara-core/locales/panels/build_output.toml` | A2-01 | 在构建输出栏头部常驻展示紧凑 Flash / RAM 占用进度条、百分比与 `Δ` 涨跌标签（85% 预警、溢出高亮；未知容量时只报精确字节）；支持展开 Top 符号表格并点击跳源码。**验收**：双语文案完整，视觉遵循原生简洁卡片风格。 |
| **W2-01** | 顶栏一键「烧录运行 / 调试」流水线与串口自动避让 | Codex + Antigravity | `apps/pinara/src/app.rs`<br/>`apps/pinara/src/app/serial.rs`<br/>`apps/pinara/src/workbench/mod.rs` | F2-02<br/>D2-01 | 串联「自动保存 → 按需配置 → 构建 → 快照核验 → 下载运行 / 调试停在 `main`」单按钮闭环（任一步失败立即熔断）；烧录占用同设备串口或复合探针重枚举时自动暂挂并重连串口监视器；补齐 `docs/README.md` 中的 USB-UART 30 分钟真机收发验收。**验收**：真机验证一键修改代码直达 `main` 断点，故意制造编译错误绝不烧录旧固件。 |
| **D2-03** | 持久 Watch 观察窗与停点 Memory 十六进制查看器 | Codex + Antigravity | `crates/pinara-engine/src/debug/inspection.rs`<br/>`apps/pinara/src/app/debug/inspection.rs` | D2-01 | Watch 列表本地持久化、停点求值与变化高亮；Memory 面板基于 `-data-read-memory-bytes` 按页拉取，支持地址/符号定位与 HEX/Word/ASCII 切换；严格受 `StopId` 保护。**验收**：单步执行时 Watch 与 SRAM 缓冲区数值同步刷新，继续运行后旧值立即置灰。 |
| **D2-04** | 本机 SVD 按需解析与安全只读外设寄存器面板 | Codex + Antigravity | `crates/pinara-core/src/svd.rs`<br/>`crates/pinara-engine/src/debug/inspection.rs`<br/>`apps/pinara/src/app/debug/` | T2-02<br/>D2-01 | 解析本机 DFP / ST `.svd`（支持 `derivedFrom`、`dim`、位域与枚举说明）；停点仅按需读取用户当前展开且无 `readAction` 副作用的外设寄存器，含读副作用/只写寄存器加安全角标并需显式点击才读。**验收**：真板展开 `GPIO`/`RCC`/`USART` 核对位域值正确，且展开 `USART` 不会误读 `DR`/`RDR` 吞掉接收字节。 |
| **B2-06** | Keil `.uvprojx` 派生 Ninja 并发构建加速（试点） | Codex | `crates/pinara-engine/src/keil/ninja_gen.rs` | B2-03 | 对准入检查通过的纯 AC6/AC5 Target 生成隔离 `.pinara/derived/<target>/build.ninja` 并发直调编译器与 `armlink`；含未知前后置脚本或复杂 RTE 时在启动前自动回退 `UV4 -b`。**验收**：拿真实慢速 Keil 工程对比 `UV4 -b` 与派生 Ninja 的全量/增量耗时、可加载段字节与板上行为一致。 |

### 6.4 P2 阶段任务细化表（按真实硬件缺口与高阶诉求演进）

| 任务 ID | 任务名称 | 建议分工 | 主要修改范围 | 前置依赖 | 核心交付内容与验收标准 |
| --- | --- | --- | --- | --- | --- |
| **F2-03** | ST-LINK `CubeProgrammer` 维护工具箱与 `pyOCD` (`.FLM`) 扩展后端 | Codex + Antigravity | `crates/pinara-engine/src/flash/`<br/>`apps/pinara/src/app/flash.rs` | F2-02 | 面向 ST-LINK 提供独立确认弹窗的整片擦除、RDP 读保护解除与外部 `.stldr` 烧录；面向 DAPLink + OpenOCD 缺驱动的新器件接入 `pyOCD` 消费本机 DFP `.FLM` 算法。**验收**：真板验证擦除/解锁流程安全隔离，新器件通过 `.FLM` 下载与 GDB 调试。 |
| **D2-05** | Cortex-M HardFault 自动解码与 RTT / Live Watch 专项 | Codex + Antigravity | `crates/pinara-core/src/fault.rs`<br/>`crates/pinara-engine/src/debug/` | D2-03<br/>D2-04 | 停在 Fault 异常时自动读取 `CFSR`/`HFSR`/`BFAR`/`MMFAR` 与异常压栈帧 `PC`/`LR` 定位源码；评估并接入低侵入运行态全局变量采样（Live Watch）与 RTT 通道。**验收**：故意触发除零/非法地址访问 HardFault，面板准确列出异常原因与触发指令位置。 |

---

## 7. 风险控制、避坑红线与首个里程碑验收矩阵

### 7.1 十大工程避坑红线

1. **禁止默认捆绑数百 MB 工具链或强制篡改系统全局驱动**：原地只读复用本机工具；USB 探针枚举不自动调用 Zadig 或后台替换系统驱动。
2. **禁止把 `UV4.exe` 退出码 `1`（仅含 Warning）当作构建失败**，也**禁止在退出码 `>= 2` 时拾取输出目录里上一次残留的 `.axf` 拿去烧录**。
3. **禁止回写或静默污染用户的 `.uvprojx`、`.uvoptx`、`CMakePresets.json` 与 CubeMX 生成代码**：所有派生 `compile_commands.json`、垫片头文件与派生 Ninja 图一律收纳在 `.pinara/derived/` 或用户级缓存目录，本机桥接 Preset 只写 `CMakeUserPresets.json`。
4. **禁止把 `armcc.exe` 放进 `clangd --query-driver` 白名单**，也禁止用静默屏蔽全部 `clangd` 诊断的方式掩盖方言差异。
5. **禁止在刷新探针列表时执行 `halt` / `flash probe` / `resume` 接触目标芯片**。
6. **禁止将 CMSIS-DAP / DAPLink 的 USB 序列号强转大写后传给后端**（仅内部匹配键可大小写归一化）。
7. **禁止在 SVD 面板展开时无差别读取带有 `readAction` 读清零副作用的硬件寄存器**。
8. **禁止在派生 Ninja 构建失败后静默自动重跑 `UV4 -b`**（避免前置/后置脚本执行两次造成不可预期副作用；必须在执行前完成静态准入路由）。
9. **禁止把国产 MCU（如 GD32 / AT32 / CH32）直接映射为 STM32 隐藏别名**：其 Flash 扇区时序、专用 Pack/OpenOCD 分支乃至 RISC-V 内核均须按真实料号独立声明。
10. **禁止跳过 Windows 实机验证**：所有构建、路径编码（中文目录 + 空格 + CP936/UTF-8 混出）、进程组取消与真板 SWD 会话均以 Windows x64 实测证据为准。

### 7.2 v0.2 首个端到端发布验收矩阵（Exit Criteria）

首个完整里程碑（P0 收官）不以“列表里塞了多少芯片名字”衡量，而以**开发者日常真实三工程 + 双探针闭环**逐项实测签收：

| 验收维度 | 验收操作与场景 | 通过判据 |
| --- | --- | --- |
| **1. 无全局 PATH / 双工具链抗干扰** | 在未将 Arm GCC / Ninja 写入系统 `PATH`（或 `PATH` 故意优先另一套旧版本）的环境下，打开真实 CubeMX CMake HAL 工程并点击构建。 | Configure 与 Build 一次成功；File API 回报的实际编译器与 Ninja 路径 100% 等于 Pinara 锁定套件路径；`clangd` 跨 HAL 头文件跳转准确。 |
| **2. Keil AC5 / AC6 原工程零改造日用** | 直接打开一个现有 `.uvprojx`（分别测试 AC5 Target 与 AC6 Target），不修改原工程任何文件，执行构建、引入语法错误再修复。 | 仅有 Warning 时（UV4 退出码 `1`）判定构建成功并捕获 `.axf` 快照；报错时问题面板显示 `AC5`/`AC6`/`armlink` 徽标且 <kbd>F8</kbd> 精确跳到报错行。 |
| **3. ST-LINK 与 DAPLink 随插随用** | 同一块 STM32 开发板，先插 `ST-LINK` 完成一键下载与停在 `main` 单步调试；拔下后换插 `CMSIS-DAP (DAPLink)`，不改 `.pinara/project.toml` 再次点击调试。 | 纯 USB 枚举正确识别新探针；烧录校验通过并稳定停在 `main`；连续启停后无残留 `openocd` / `gdb` 进程、无探针锁死。 |
| **4. 防误烧旧固件反例（必测）** | 磁盘保留上一次构建成功的 `.elf` / `.axf`，故意在源码中写一行编译错误，直接点击顶栏「烧录运行」或「调试」。 | 构建阶段报错后流水线**立即熔断终止**，绝不启动 OpenOCD，板卡内原有运行固件不受触碰。 |
| **5. 工程质量门禁** | 在独立 `--target-dir` 下运行全套 Windows 自动化检查。 | `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets --locked -- -D warnings`、`cargo test --workspace --locked` 全部零警告通过，未实测硬件组合在文档中如实标注。 |
