# V1-01 便携包打包与核验记录

> 记录日期：2026-12-11（Windows 11 x64）
>
> 主分支 `df0a816f7ce3` 已完成 Windows x64 Release 构建、便携包完整性核验和含空格路径解压。

## 1. 便携包入口与产物版式

唯一打包入口为 [scripts/package-portable.ps1](../../scripts/package-portable.ps1)。直接执行时固定按 `x86_64-pc-windows-msvc` 宿主校验工具链、运行 `cargo build --release --locked -p pinara`、校验产物为 Windows x64 PE（`0x8664`）可执行文件，并在临时暂存目录完成打包与可选自检后，才原子移入按版本与提交号隔离的输出子目录（`<OutputDir>/<packageName>/`，如目录已存在则追加毫秒 UTC 后缀，不覆盖历史产物；中途失败不破坏已有文件）。

归档名固定由 Cargo 元数据与 Git 提交生成：`pinara-<version>-<short_commit>[-dirty]-windows-x64-portable.zip`，并同目录输出旁路校验文件 `<archive>.zip.sha256`。压缩包顶层目录固定包含 5 个文件，不附带开发机基线文档、不泄露本机绝对路径或探针序列号，也不捆绑第三方 SDK 或外部工具链：

| 包内路径 | 来源与用途 |
| --- | --- |
| `pinara.exe` | `cargo build --release --locked -p pinara` 产出的 Windows x64 PE (`0x8664`) 可执行文件 |
| `LICENSE` | 原样复制仓库根目录 `LICENSE`（`GPL-3.0-only`） |
| `PORTABLE_NOTES.md` | 快速开始、支持矩阵、外部工具独立安装说明、已知限制与 PowerShell 校验命令 |
| `VERSION.json` | 由 `cargo metadata --locked --format-version 1` 与 Git/工具链生成的版本、许可证、目标三元组、提交号、规范构建命令与直接锁定依赖清单 |
| `SHA256SUMS.txt` | 包内其余 4 个文件的排序 SHA-256 清单（`<sha256> *<relative-path>`） |

## 2. 本机核验（复用现有 x64 Release 产物离线验证打包逻辑）

为避免在独立分支重复编译产品，本轮通过 dot-source 调用脚本内 `New-PinaraPortablePackage`、`Test-PinaraPortableArchive` 与 `Assert-Win64PeBinary`，直接复用本机已存在的真实 Windows x64 Release 二进制 `E:/code/Pinara/target/release/pinara.exe`（83,765,760 字节）在系统临时目录完成测试，并在结束后清理临时目录（不发布未集成产物）。

### 已执行检查与结果

| 检查项 | 执行环境 | 结果 | 观测摘要 |
| --- | --- | --- | --- |
| PowerShell 语法解析 | `pwsh` | **通过** | `Parser::ParseFile` 0 错误 |
| 非法二进制 PE 拦截 | `pwsh` | **通过** | 向 `Assert-Win64PeBinary` 传入非 PE 占位文件被拒绝（`Binary too small to be a PE executable`） |
| 真实 x64 `pinara.exe` 打包与 `-Verify` 自检 | `pwsh` | **通过** | 生成含 5 个文件的 ZIP 与 `.zip.sha256`；解压至 `...\Pinara Portable Verify ...\Extract Path With Spaces\...`，PE x64 核验、`VERSION.json`、`PORTABLE_NOTES.md`（无控制字符/未替换变量、含实际 commitTag 与字面反引号工具名）与 `SHA256SUMS.txt` 4/4 全通过 |
| 非覆盖历史产物与失败保留检查 | `pwsh` | **通过** | 连续两次输出到同一目录时，第二次自动写入带毫秒 UTC 后缀的新目录，首次产物 SHA-256 不变；随后注入失败打包任务，两份历史产物均完好保留 |
| `Expand-Archive` 含空格路径解压与直接提取校验片段执行 | `pwsh` | **通过** | 解压至 `...\Expand Space Path\...` 后直接提取并原样执行 `PORTABLE_NOTES.md` 内 PowerShell 校验代码块通过 |
| 元数据隐私与路径隔离检查 | `pwsh` | **通过** | `VERSION.json` 与 `PORTABLE_NOTES.md` 不含开发机探针序列号、不含本机绝对路径、不含悬空相对链接 |
| 主分支完整 Release 构建和打包 | Windows x64 MSVC | **通过** | `pinara-0.1.0-alpha.0-df0a816f7ce3-windows-x64-portable.zip` 为 20,542,488 字节。解压后的 `pinara.exe` 为 84,841,984 字节，和本次构建产物的 SHA-256 一致。 |

正式 ZIP 的 SHA-256 为 `e5a8463dd120fea64e3e2908985c1f5c3e55db5655620460256154906419b7f1`。包内 `VERSION.json` 记载的提交号为 `df0a816f7ce3`，工作树干净。空工作台启停实测见 [V2-01](../validation/v2-01-verification.md)。

### 复现命令

在仓库根目录执行 Windows x64 Release 构建和便携包验证。

~~~powershell
pwsh -NoProfile -File scripts/package-portable.ps1 `
    -TargetDir E:/code/Pinara/target `
    -Verify
~~~
