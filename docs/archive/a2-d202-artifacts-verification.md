# v0.2 / A2-01、A2-02 与 D2-02（产物层、五类真样本集成与集中审查九项修复）验证与交付报告

- **任务 ID**：`A2-01`、`A2-02`、`D2-02`（产物层、五类真实编译器产物对账、含中文与空格路径 GDB/MI3 兼容加固及 Codex 集中审查 9 项修复；对应 `docs/archive/Pinara_Development_Plan_v0.2.md` §4.2、§5.2）
- **验证日期**：2026-12-12
- **验证平台**：Windows 11 x64 MSVC（独立工作树 `v02/artifacts`，`UV4.exe 5.43.1.0`，`ARMCC V5.06 update 7 (build 960)` / `armlink 5.06.0.97`，`Arm Compiler for Embedded V6.24` / `armlink 6.24.0.21`，`arm-none-eabi-gcc 15.3.1`，`mingw32-make 4.4.1`，`arm-none-eabi-gdb 16.3.90` MI3，`xPack OpenOCD 0.12.0-7`，`gpui-kit = "=0.13.0"`）
- **硬件验证状态**：**硬件链路未验证**（按规范与主控调度要求仅执行本机离线编译、生产 `ArtifactStore`/`elf_size` 对账、GPUI 工作台联动、真实 `arm-none-eabi-gdb --interpreter=mi3` 与真实 `openocd.exe` 离线 Tcl 脚本核验，未接触开发板、USB 探针或任何 `TOOLS.INI`/许可证串）

## 1. 实现了什么（含集中审查 9 项修复与可用 API）

1. **统一调试下载与独立烧录镜像计划 + Intel HEX 非空预检（修复审查项 1、3）**：
   - 新增共享格式/偏移构造入口 `pinara_core::openocd_image_offset_and_type` 与 `FlashImageFormat::openocd_type`（`elf` / `ihex` / `bin`）：
     - `build_openocd_debug_flash_plan` / `build_openocd_debug_flash_plan_in_dir`：对未绑定派生镜像的 `.elf`/`.axf` 同样生成 `monitor_write_command = Some("flash write_image erase \"<snapshot>.elf\" 0 elf")` 与 `monitor_verify_command = "verify_image \"<snapshot>.elf\" 0 elf"`，使 Keil 多加载区 `.sct` `.axf`（如 `AC6_CustomSCT` 中 BFD section 头 VMA 为 `0x20000000`/`0x20004000`、而 `PT_LOAD` 物理初值位于 Flash `0x08000580..0x08000588` 的 8 B RW 初值）在调试启动与独立烧录两路均由 OpenOCD 按同一 `PT_LOAD` 写入和校验，GDB 继续从 `symbol_elf_path` 加载符号；
     - `build_openocd_flash_plan` / `build_openocd_flash_plan_for_artifact`：统一向 OpenOCD `program` 传递显式 `"<offset> <elf|ihex|bin>"`（经本机真实 `xPack OpenOCD 0.12.0-7` 内置 `proc program` 验证转发至 `flash write_image erase` 与 `verify_image`），消除前置空白行 `.hex` 被自动探测误判为裸二进制的问题；
     - `validate_flash_image_bytes`（`IntelHex`）：严格校验记录类型（`0x00..=0x05`）、禁止 EOF 后尾随记录，并要求同时具备合法 `:00000001FF` 终止记录与至少一条非空数据记录（`0x00` 且 `byte_count > 0`），拦截仅含 EOF 或零长记录的空 HEX。
2. **未更新派生镜像已配对核验、打开后有界分块读取与捕获取消/截止时间传播（修复审查项 2、5）**：
   - `FlashImageCaptureInput::updated_this_run` + `ArtifactStore::capture_with_budget_sync(&self, input, cancel, deadline)` + `read_file_bounded_sync`：
     - 构建前在后台记录候选派生镜像的存在性、`mtime` 与有界 SHA-256；当某轮构建未重新生成镜像（`updated_this_run == false`）时，仅在 `ArtifactStore` 已存在同一目标、同一有效配置、同一工具链指纹且同时配对相同 `(elf_sha256, image_sha256, format, base_address)` 的历史成功记录时允许增量复用，彻底阻断「链接成功但漏生成镜像 → 无改动重试把新 ELF 与旧签名镜像绑定落盘」的三步漏洞；
     - `read_file_bounded_sync` 在 `File::open` 打开常规文件句柄后按 `64 KiB` 分块读取并强制实施实际字节上限（ELF `128 MiB`、烧录镜像 `64 MiB`、`CMakeCache.txt` `8 MiB`、记录 JSON `4 MiB`、符号源码扫描 `2 MiB`），每块轮询 `CancelToken` 与 `deadline`；在写快照前与提交 JSON 记录前双重检查取消/超时，取消或超限时零记录残留并立即释放 `BuildDirGuard`。
3. **半开区间静态空间归账、DWARF 真实调试资格预检与基线配置身份（修复审查项 4、6、7）**：
   - `analyze_elf_memory_usage`：全面改用 `u128` 半开区间 `[start, end)` 校验与区间并集去重（`merge_and_sum_intervals`）：Flash 直接按全部 `PT_LOAD`（`p_filesz > 0`）统计并映射节跨多 `PT_LOAD` 的加载字节，RAM 按驻留 `SHF_ALLOC` 节 VMA 区间去重（合法 `OVERLAY` 不重复计费并标记 `has_ram_vma_overlap`，Flash 加载重叠标记 `has_flash_lma_overlap`）；区域溢出同时比较累计字节与地址上界 `max_end - (origin + capacity)`（如 64 KiB Flash 上 `0x0800FF00..0x08010100` 的 512 B 段准确报 `+256 B` 溢出并省去误导性的 `<100%` 百分比；无法证明落在已知声明区域内的区间一律省去分母百分比）；
   - `inspect_elf_debug_sections` / `inspect_elf_debug_info`：始终解压校验 `.debug_line_str`、`.debug_addr` 及其他压缩调试节（捕获损坏的压缩 `.debug_line_str`）；保留 CU 头部 `dwarf_versions` 供徽标展示，同时仅在存在至少一个可解析 `.debug_abbrev` + 根 CU DIE 的编译单元且 `.debug_line` 行程序实际产出至少一条非空源码路径有效行记录时才放行 `supports_full_source_debug()`；
   - `BuildArtifact::build_configuration` 与 `BuildArtifact::matches_target_of`：同时校验 `workspace_root`、`configure_preset`、`build_configuration`、`configuration_digest`、`toolchain_fingerprint`、`target_id` 与 `target_name`；跨构建提供者（CMake / Makefile / Keil `.uvprojx`）在 `B2-01..04` 合入时统一通过 `ArtifactCaptureInput` 填入各提供者的真实目标、有效配置与编译器指纹完成最终组装。
4. **严格 C/C++ 符号定义识别、移除第 1 行静默回退、GDB MI 返回路径字节级文件存在性解码与空间栏目标过滤（修复审查项 8、9）**：
   - `find_c_symbol_definition_line_with_kind` & `locate_firmware_symbol_source_with_kind_sync`：基于词法与花括号作用域区分文件级/静态局部定义与 `extern` 声明、函数原型及 `g_value++` 等表达式引用；hint 文件无确认定义时移除 `.unwrap_or(1)`，继续有界工作区搜索，仍无确认定义时返回 `None` 并由工作台提示 `symbol_source_unavailable`；
   - `pinara_engine::debug`（`control.rs`、`transport.rs`、`session.rs`、`inspection.rs`）：保留 GDB MI `fullname`/`file` 原始 `Vec<u8>` 字节，在后台 `spawn_blocking`（带会话级路径缓存）按文件存在性依次尝试 UTF-8、宿主 `CP_ACP` 与严格 GB18030/CP936 解码，修复 CP936 下 `目录`（`C4 BF C2 BC`）因恰好满足 UTF-8 编码被误解为 `Ŀ¼` 的返回路径缺口；
   - `BuildPanelState::active_memory_artifact(selected_preset, selected_target)` / `PinaraWorkbench::active_memory_artifact`：严格按当前选中的 `preset` 与 `target` 过滤空间进度条、溢出横幅与展开明细抽屉，切换目标后不再无提示展示上一目标的数据。
   - **与 `v02/devices` 合入兼容说明**：完整保留 `ProbeSelector`（含 CMSIS-DAP 原始大小写序列号）、`DeviceProfile`、`DeviceLockRegistry`、`DebugRequest`、`FlashRequest`、`SourceLine { path, line }` 与 `OpenOcdDebugFlashPlan { symbol_elf_path, write_image_path, monitor_write_command: Option<String>, monitor_verify_command }` 既有签名，零破坏性接口变更。

## 2. 五份真实参考固件通过生产 `ArtifactStore` / `elf_size` 与中文缓存路径 GDB MI3 的实测对账

在 `crates/pinara-engine/tests/artifact_memory_dwarf.rs::a2_d202_five_real_reference_firmwares_and_chinese_cache_gdb_mi3` 中，使用五份固件各自真实的构建配置、工具链版本指纹与目标身份送入中文+空格路径 `ArtifactStore`：

| 真实固件产物 | 真实目标 / 配置身份 | `PT_LOAD` 段数 | 生产统计 Flash / RAM | `armlink Program Size` 对账 | 实测 DWARF | 关键 Top 符号与生产解析源行 | 调试/烧录计划与真实 GDB MI3 |
| --- | --- | --- | --- | --- | --- | --- | --- |
| `pinara_f103_minimal.elf` | `Debug` / `pinara_f103_minimal.elf` (GCC 15.3.1) | `2` | **`320 B`** / **`12 B`** | —（GNU `size`: `316/4/8`） | **DWARF v5** | `main -> main.c:22`<br/>`pinara_accumulate -> main.c:17`<br/>`g_boot_magic -> main.c:5` | OpenOCD `0 elf`；MI3 `main` 落于 `:23` |
| `pinara_f103_makefile.elf`（绑定 `.hex`） | `Makefile` (`all`) / `pinara_f103_makefile.elf` (GCC 15.3.1) | `2` | **`320 B`** / **`12 B`** | —（GNU `size`: `316/4/8`） | **DWARF v5** | `main -> Core/Src/main.c:22`<br/>`g_boot_magic -> Core/Src/main.c:5` | OpenOCD `0 ihex`；MI3 `main` 落于 `:29` |
| `pinara_f103_ac5.axf` | `Keil_UV4` / `AC5_Debug` (`armcc 5.06u7`) | `1` | **`260 B`** / **`12 B`** | `Code=192 RO-data=64 RW-data=4 ZI-data=8` | **DWARF v3** | `g_isr_vector -> startup_stm32f103_keil.c:83`<br/>`main -> Core/Src/main.c:31`<br/>`g_boot_magic..g_last_sum -> :4..:6` | OpenOCD `0 elf`；MI3 `main` 落于 `:42` |
| `pinara_f103_ac6.axf` | `Keil_UV4` / `AC6_Debug` (`armclang 6.24`) | `1` | **`368 B`** / **`12 B`** | `Code=300 RO-data=64 RW-data=4 ZI-data=8` | **DWARF v4** | `g_isr_vector -> startup_stm32f103_keil.c:83`<br/>`main -> Core/Src/main.c:31` | OpenOCD `0 elf`；MI3 `main` 落于 `:42` |
| `pinara_f103_custom_sct.axf` | `Keil_UV4` / `AC6_CustomSCT`（双加载区 `.sct`） | `2`（`0x08000000..0x44`、`0x08000400..0x588`，8 B RW 初值位于 `0x08000580..0x588`） | **`460 B`** / **`20 B`**（与 `AC6_Debug` 不同目标不跨配置比较 `Δ=None`；同目标同配置重建 `+32 B` RAM 精确可比） | `Code=384 RO-data=68 RW-data=8 ZI-data=12` | **DWARF v4** | `g_sct_banner_word -> Core/Src/main.c:10`<br/>`g_fast_step_seed -> :13`<br/>`g_fast_loop_hits -> :16` | 两路统一 OpenOCD `0 elf` 写 Flash `PT_LOAD`；MI3 `main` 落于 `:40` |

## 3. 精确运行命令

```powershell
Get-Location
git status --short --branch
$env:CARGO_TARGET_DIR = "E:\code\Pinara\.worktrees\v02-artifacts\target"
$env:CARGO_BUILD_JOBS = "2"

cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings

cargo test --locked -p pinara-core -- --test-threads=2
cargo test --locked -p pinara-engine --lib --test artifact_memory_dwarf --test gdb_mi --test flash_openocd --test probe_selection -- --test-threads=2
cargo test --locked -p pinara a202_workbench_memory_bars_delta_overflow_and_top_symbol_click_jumps_to_source -- --nocapture
cargo test --locked -p pinara d04_discards_late_inspection_replies -- --nocapture
cargo test --locked -p pinara esp_project_uses_idf_panels_before_trust -- --nocapture
```

## 4. 已执行检查与结果

- `cargo fmt --all -- --check`：**通过**
- `cargo clippy --workspace --all-targets --locked -- -D warnings`：**通过**（全工作区零错误、零告警，`Cargo.lock` 零改动）
- 自动化回归测试：**全部通过（0 失败）**：
  - `pinara-core`：**122/122 通过**（`lib` 112、`display_language` 1、`serial_log` 9）；
  - `pinara-engine`（`--lib` 90、`artifact_memory_dwarf` 3、`flash_openocd` 4、`gdb_mi` 6、`probe_selection` 3）：**106 项通过，0 项失败，3 项硬件/环境用例 `#[ignore]`**；
  - `pinara`（GPUI 工作台空间栏与目标切换、调试停点防护、烧录面板信任门禁）：**3/3 通过**。

## 5. 未验证项与下一步任务

- **硬件链路未验证**：遵循 `AGENTS.md` 第 6 条与主控硬件独占要求，本轮未连接物理 STM32 开发板与 ST-LINK / CMSIS-DAP 探针执行 SWD 在板擦写与单步调试。
- **下一步任务**：
  1. 在主控合入 `B2-01..04`（多构建提供者）与 `v02/devices` 后，将 Keil `.uvprojx` / `Makefile` 提供者的目标、构建配置与编译器指纹接入 `ArtifactCaptureInput` 统一组装点；
  2. 由主控调度开发板窗口期，执行五份基准固件（含 `AC6_CustomSCT` 双加载区 RW 初值复位搬运）的真板 OpenOCD + GDB MI3 端到端签收。
