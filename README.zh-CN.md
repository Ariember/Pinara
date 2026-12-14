<div align="center">
  <img src="apps/pinara/assets/app/pinara-512.png" width="128" alt="Pinara logo" />
  <h1>Pinara</h1>
  <p><a href="README.md">English</a> · 简体中文</p>
  <a href="https://github.com/Ariember/Pinara/actions/workflows/windows.yml"><img alt="Windows CI" src="https://github.com/Ariember/Pinara/actions/workflows/windows.yml/badge.svg?branch=main" /></a>
</div>

Pinara 是一款面向 **Windows 11 x64** 的原生嵌入式 IDE，使用 Rust 和 GPUI 开发。打开已有的 STM32 或 ESP-IDF 工程，就能沿用本机工具链，在同一窗口里编写 C/C++、构建固件和调试开发板。

[快速开始](#快速开始) · [调试 STM32](#调试-stm32) · [硬件支持](#硬件支持) · [从源码运行](#从源码运行) · [致敬与感谢](#致敬与感谢)

## 工作台一览

- **编辑与导航**　通过文档大纲浏览函数，按 `Tab` 接受行内补全，借助 clangd 跳转到定义或查找引用。从左侧打开[代码图谱](docs/code-graph.md)，追踪调用路径与函数内的分支，从队列接收点反查候选发送方，或跳到回调注册处。
- **构建与分析**　选择构建目标，从编译诊断跳到源码，查看固件的存储空间占用。构建成功后，Pinara 会记录本次产物，供烧录和调试使用。
- **板上调试**　通过 GDB 启动或附加调试会话，单步执行源码，查看表达式、内存和外设寄存器。加载芯片的 SVD 文件后，还可以查看寄存器名称和字段。
- **串口与协作**　以文本或十六进制查看串口数据、记录日志，在多标签终端中运行命令，或在编辑器旁查看 Git 变更和提交历史。

## 快速开始

从 [Releases](https://github.com/Ariember/Pinara/releases) 选择 Windows x64 发行包，用同名 `.sha256` 文件核对校验值。

- **安装版**（`*-setup.exe`）安装到当前用户的 `%LOCALAPPDATA%\Programs\Pinara`，从开始菜单启动，在 Windows 设置中卸载。默认开启自动更新。
- **便携版**（`*-portable.zip`）解压后运行 `pinara.exe`。默认关闭自动更新。

在 **设置 → 关于** 检查更新或切换自动更新。两版分别保存开关。开启后，Pinara 启动时从 GitHub Releases 获取新版 ZIP，校验 SHA-256 后更新程序文件，重启生效。稳定版只接收稳定版，预发布版也接收预发布更新。卸载时保留用户配置和程序目录中的 `.pinara-backup-<版本>` 备份。

### 选择工具链

Pinara 使用本机工具。请按工程类型单独安装构建工具，代码补全和跳转还需要 **clangd**。

单独打开本地 C/C++ 文件即可使用基础语言服务。信任工作区后，Pinara 优先使用已配置的工程目标。没有 CMake File API 回复时，Pinara 会依次检查当前构建目录、工程根目录和 `build` 下的 `compile_commands.json`。例如，ESP-IDF 工程可以直接复用 `idf.py` 生成的编译数据库。点击状态栏的语言服务图标可查看当前使用的目录。基础模式下，部分工程头文件和宏可能无法解析。

| 工程类型 | 构建工具 |
| --- | --- |
| STM32 CMake 或 CubeMX Makefile | Arm GNU Toolchain 和 Ninja，CMake 工程另需 CMake |
| Keil MDK（`.uvprojx`） | 与所选目标匹配的 Arm Compiler 5 或 6 |
| ESP-IDF | ESP-IDF 及目标芯片对应的工具链 |

### 首次构建

1. 打开工程目录，确认来源可靠后再信任工作区。
2. CMake 工程按 **Ctrl+Shift+M** 载入。ESP-IDF 工程可在「设置 → 工具链 → ESP-IDF 版本」中选择 SDK。
3. 若有多个目标，先在工程面板中选择目标，再按 **Ctrl+Shift+B** 构建。

### 工程设置

- **Keil MDK**　打开 `.uvprojx` 工程后选择目标，核对本机 Arm 编译器版本是否与目标配置一致。
- **ESP-IDF**　Pinara 通过顶层 `CMakeLists.txt` 对 ESP-IDF `project.cmake` 的引用识别工程。若使用自定义入口，可在 `.pinara/project.toml` 的 `[build]` 下设置 `provider = "esp-idf"`。

## 调试 STM32

打开自己的 STM32 工程，构建包含调试符号的固件。以下步骤以 STM32F103（64 KiB）和 ST-LINK/V2 为例。

1. 打开「烧录」。本机有 STM32CubeProgrammer CLI 时，Pinara 会自动读取所选 ST-LINK 的目标，匹配 STM32F1 脚本和 Flash 容量。若未匹配，请选择探针，在「配置…」中指定目标。确认板卡和固件匹配后执行「烧录并校验」。烧录会覆盖板上的原有固件。
2. 在主循环中选择一行可执行代码，按 **F9** 设置断点。
3. 启动源码调试。命中断点后，将当前作用域内的变量加入监视列表。继续运行到下次命中，比较变量的值。

暂停时，点击当前栈帧旁的图谱按钮，可在[代码图谱](docs/code-graph.md)中查看当前线程的调用栈和断点。选中一帧后，点 **栈帧源码** 跳到该帧所在行。

### 常用快捷键

| 操作 | 快捷键 |
| --- | --- |
| 打开文件夹 / 构建目标 | `Ctrl+Shift+O` / `Ctrl+Shift+B` |
| 跳转定义 / 查找引用 | `F12` / `Shift+F12` |
| 打开问题面板 / 下一条诊断 | `Ctrl+Shift+D` / `F8` |
| 切换断点 / 打开串口监视器 | `F9` / `Ctrl+Shift+U` |

## 硬件支持

STM32F103（64 KiB）搭配 ST-LINK/V2 已通过真板烧录、校验和源码调试验证。板卡列表只显示实际检测到的目标。其他型号可按本机工具链的支持范围配置，详见[烧录配置与验证范围](docs/baseline.md#stm32-探针选择与调试验收)。

ESP32 和 ESP32-C3 工程已在 Windows 上编译通过。ESP 串口烧录、JTAG 调试及 USB-UART 收发的硬件链路未验证。详见[联调记录](docs/archive/v02-system.md)和[待验项目](docs/README.md)。

## 从源码运行

安装 Visual Studio 2022（含 MSVC），通过 rustup 安装 Rust。仓库在 [rust-toolchain.toml](rust-toolchain.toml) 中指定了 Rust 版本。仓库不包含示例工程。将下方的 `C:\path\to\firmware` 换成自己的工程目录，在仓库根目录运行命令。

```powershell
cargo run --locked -p pinara -- "C:\path\to\firmware"
```

开发环境、检查命令和贡献者许可协议（CLA）见[开发基线](docs/baseline.md)和[贡献指南](CONTRIBUTING.md)。

## 致敬与感谢

感谢 [DEEIX-AI/Winc](https://github.com/DEEIX-AI/Winc) 为文件树下方的大纲、编辑器浮动控件、设置、Git 历史和终端标签提供设计参考。

也感谢 [GPUI](https://www.gpui.rs/) 和 [gpui-kit](https://crates.io/crates/gpui-kit) 的贡献者提供原生界面框架和编辑器组件。

Pinara 认可并支持 [LINUX DO](https://linux.do/) 社区，认同其开放交流、互帮互助的理念。

## 许可证

Copyright © 2026 [Ariember](https://github.com/Ariember)。Pinara 按 [GPL-3.0-only](LICENSE) 分发，单独授权的组件保留各自条款。参见[发布许可规范](docs/licensing.md)与[贡献者许可协议](CONTRIBUTING.md#4-贡献者许可协议cla)。另行商业授权须先确认相关权利并签署书面协议。请明确标识非官方构建。
