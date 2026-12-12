# 代码来源与发布许可规范

本规范适用于 Pinara 的源码、可下载的 CI 构建和正式发行包。引入依赖和提交贡献时同时遵循[贡献指南](../CONTRIBUTING.md)。

## 引入代码和资源

- 复用已有代码时，记录来源项目、版本或提交、使用范围和许可依据。跨项目复用自有代码时，单独核对其中的第三方内容。
- 引入图标、字体、主题、生成代码或预编译库时，检查资源自身的许可。框架的许可证可能只覆盖框架代码。
- 按适用条款保留版权、许可和免责信息。修改上游文件时，按要求标明改动及日期。来源或授权范围不明确的内容，核实后再合入。

## 检查 Windows 依赖

在待发布的提交上，使用仓库锁定的版本和实际构建选项检查依赖。以下命令适用于默认特性的 Windows x64 包，最后一条需要安装 `cargo-deny`。

```powershell
cargo tree --locked -p pinara --target x86_64-pc-windows-msvc -e normal,build
cargo deny check licenses sources
```

对照[依赖策略](../deny.toml)检查结果。对仅指定 `license-file` 的包读取许可原文，对多重许可记录所选条款及需要同时满足的条件。区分仅用于构建的工具与实际交付的代码和资源，另查依赖中嵌入的素材和随包文件。

工作区应用按 GPL-3.0-only 发布。来自 WeftLeaf 的 [pinara-markdown](../crates/pinara-markdown/Cargo.toml) 保留其 MIT OR Apache-2.0 声明。单独使用该模块时仍须考虑它依赖的 `pinara-core` 及第三方内容。

## 安装包、便携包与对应源码

同时生成 Windows x64 安装包和便携包时，安装 NSIS 3.12 后运行 `pwsh -NoProfile -File scripts/package-portable.ps1 -Verify -WithInstaller`。两个包从相同的暂存目录构建，均附带声明与源码。NSIS 仅用于构建当前用户安装器和卸载程序。

在干净的 Windows x64 MSVC 检出目录运行以下命令。使用 PowerShell 7、Git 和 rustup 的标准库文档组件。保留 Cargo 下载的原始 `.crate` 缓存。

```powershell
rustup component add rust-docs
pwsh -NoProfile -File scripts/package-portable.ps1 -Verify
```

[打包脚本](../scripts/package-portable.ps1)与 CI 使用同一份[声明生成器](../scripts/portable-notices.ps1)。提交变更后重新构建，勿分发带 `-dirty` 标记的本地测试包。下载入口应说明对应源码随包提供。

- `VERSION.json` 记录完整的 `source_commit`、工具版本和构建命令。解压 `source/pinara-<source_commit>.zip`，在源码根目录按[技术基线](baseline.md)准备工具，运行 `cargo build --release --locked -p pinara`。Cargo 按锁文件获取依赖，包内的 `THIRD_PARTY_NOTICES.md` 也提供各版本源码链接。
- 清单按目标平台列出普通依赖、过程宏与只经构建或宏引入的包。普通路径不代表代码一定进入最终二进制。另行检查原生库、生成的着色器、语法查询与图标。不要将测试资源、外部工具或系统 DLL 当作已捆绑文件。
- `licenses/` 包含标准库声明、第三方许可原文以及 Lucide 和 Feather 图标声明。更新依赖时核对[补充声明](../licenses/supplemental.txt)中的版本与来源。[Apache 条款](../licenses/Apache-2.0.txt)取自 [GPUI Kit 对应提交](https://github.com/longbridge/gpui-kit/blob/24bbe05a8345e463355792e6d070f2269aec2e7a/LICENSE-APACHE)。同时满足 `encoding_rs` 的 WHATWG BSD 条款和 `unicode-ident` 的 Unicode 条款。
- `source/option-ext-0.2.0.crate` 是 MPL-2.0 组件的源码。`source/libusb1-sys-0.7.0.crate` 包含 Rust 绑定和静态编入的 libusb 1.0.27，后者适用 LGPL-2.1-or-later。两份源码包均为 tar.gz 格式，按 `Cargo.lock` 校验。

如需替换 libusb，在解压的 Pinara 源码副本根目录执行以下命令。将第一行路径改为实际便携包目录。修改后的构建使用本地路径依赖，Cargo 会更新该副本的锁文件。

```powershell
$portable = 'C:\Pinara'
tar -xf "$portable\source\libusb1-sys-0.7.0.crate"
# 按需修改 libusb1-sys-0.7.0/libusb 中的源码
cargo build --release -p pinara --config 'patch.crates-io.libusb1-sys.path="libusb1-sys-0.7.0"'
```

另行分发静态链接版本前，按 [LGPL 第 6 节](https://www.gnu.org/licenses/old-licenses/lgpl-2.1.html#section6)落实允许修改及调试、替换库和重新链接所需的条款和材料。若不交付完整应用源码，需另行准备适用的目标文件或采用符合条款的链接方式。

## 发布前检查

- [ ] 确认发行版本、源码提交和构建选项一致。检查各组件的授权是否覆盖本次分发方式。另行提供商业许可时，确认对相关内容拥有相应的再许可权。
- [ ] 按适用许可准备项目许可证、第三方版权声明、许可原文和必要的修改说明。核对界面中需要展示的法律信息。
- [ ] 通过网络提供 GPL 二进制下载时，按[项目许可证](../LICENSE)第 6(d) 节在下载处提供无额外费用的对应源码访问。若源码托管在另一处，紧邻二进制下载入口给出明确指引。
- [ ] 从接收者角度解压[打包脚本](../scripts/package-portable.ps1)生成的实际发行包，检查声明文件，并验证对应源码包含必要的构建、安装脚本和修改。对[持续集成](../.github/workflows/windows.yml)提供的可下载构建执行相同检查。
- [ ] 更换下载地址或迁移仓库前，核对仍需提供的各版源码及许可材料，确保接收者可继续获取。
