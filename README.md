<div align="center">
  <img src="apps/pinara/assets/app/pinara-512.png" width="128" alt="Pinara logo" />
  <h1>Pinara</h1>
  <p>English · <a href="README.zh-CN.md">简体中文</a></p>
  <a href="https://github.com/Ariember/Pinara/actions/workflows/windows.yml"><img alt="Windows CI" src="https://github.com/Ariember/Pinara/actions/workflows/windows.yml/badge.svg?branch=main" /></a>
</div>

Pinara is a native firmware IDE for **Windows 11 x64**, built with Rust and GPUI. Open an existing STM32 or ESP-IDF project, use your local toolchain, and follow the firmware from a line of C or C++ to a breakpoint on the board.

[Get started](#get-started) · [Debug an STM32](#debug-an-stm32) · [Hardware support](#hardware-support) · [Run from source](#run-from-source) · [Acknowledgments](#acknowledgments)

## Inside the workbench

- **Edit and navigate.** Browse the document outline, accept inline suggestions with `Tab`, and use clangd to jump between definitions and references.
- **Build and inspect.** Select a target, jump from compiler diagnostics to source, and review memory usage. Pinara records the firmware artifact from each successful build for flashing and debugging.
- **Debug on the board.** Launch or attach with GDB, step through source, and inspect expressions, memory, and peripheral registers. Load the device’s SVD file for register names and fields.
- **Monitor and collaborate.** View serial data as text or hex, record logs, run commands in terminal tabs, and review Git changes and history alongside the editor.

## Get started

Download the Windows x64 ZIP from [Releases](https://github.com/Ariember/Pinara/releases), verify it against the matching `.zip.sha256` file, then extract it and run `pinara.exe`. If no release is available, download the `pinara-windows-x64` artifact from a successful [Windows CI run](https://github.com/Ariember/Pinara/actions/workflows/windows.yml).

Use **Settings → About** to check for updates or opt into automatic updates at startup. Pinara verifies the GitHub release ZIP against its SHA-256 digest and updates the complete Windows x64 portable package. Restart to use the new version. Stable builds receive stable releases only. Prerelease builds also receive prereleases. The previous package stays in `.pinara-backup-<version>` beside the executable.

### Choose a toolchain

Pinara uses your local tools. Install the tools for your project separately, plus **clangd** for code completion and navigation.

| Project | Build tools |
| --- | --- |
| STM32 CMake or CubeMX Makefile | Arm GNU Toolchain and Ninja, plus CMake for CMake projects |
| Keil MDK (`.uvprojx`) | Arm Compiler 5 or 6, matching the selected target |
| ESP-IDF | ESP-IDF with the toolchain for your chip |

### Build your first project

1. Open the project folder. Confirm workspace trust only if you trust its contents.
2. For CMake, press **Ctrl+Shift+M** to load the project. For ESP-IDF, select the SDK in the toolchain settings if needed.
3. If the project has multiple targets, select one in the project panel. Press **Ctrl+Shift+B** to build.

### Project settings

- **Keil MDK** — Choose the target in your `.uvprojx` project and check that the selected Arm compiler matches it.
- **ESP-IDF** — Pinara recognizes the ESP-IDF `project.cmake` include in the top-level `CMakeLists.txt`. For a custom entry point, set `provider = "esp-idf"` under `[build]` in `.pinara/project.toml`.

## Debug an STM32

Open your own STM32 project and build it with debug symbols. These steps assume a 64 KiB STM32F103 and ST-LINK/V2.

1. Open **Flash**. With STM32CubeProgrammer CLI available, Pinara automatically reads the selected ST-LINK target and matches the STM32F1 script and flash size. If no match appears, select the probe and set the target in **Configure…**. Confirm that the board and firmware match before flashing and verifying the image. Flashing replaces the firmware on the board.
2. Press **F9** on a line inside the main loop to set a breakpoint.
3. Start source debugging. When execution stops, add a variable in scope to Watch. Continue to the next stop to compare its value.

### Useful shortcuts

| Action | Shortcut |
| --- | --- |
| Open folder / Build target | `Ctrl+Shift+O` / `Ctrl+Shift+B` |
| Go to definition / Find references | `F12` / `Shift+F12` |
| Open Problems / Next diagnostic | `Ctrl+Shift+D` / `F8` |
| Toggle breakpoint / Open serial monitor | `F9` / `Ctrl+Shift+U` |

## Hardware support

Flashing, verification, and source-level debugging have been tested on an STM32F103 (64 KiB) with ST-LINK/V2. The board list shows only detected targets. To use another device, choose a target script or enter a part number supported by your local toolchain in **Configure…**.

ESP32 and ESP32-C3 builds have passed on Windows. ESP serial flashing, JTAG debugging, and USB-to-UART communication still need hardware verification. See the [hardware test notes](docs/archive/v02-system.md) and [open checks](docs/README.md) (in Chinese).

## Run from source

Install Visual Studio 2022 with MSVC and Rust via rustup. The repository pins Rust in [rust-toolchain.toml](rust-toolchain.toml). The repository does not include example projects. Run the following command from the repository root, replacing `C:\path\to\firmware` with your project folder.

```powershell
cargo run --locked -p pinara -- "C:\path\to\firmware"
```

See the [development baseline](docs/baseline.md) and [contributing guide](CONTRIBUTING.md) for setup, checks, and the contributor license agreement (CLA).

## Acknowledgments

Thanks to [DEEIX-AI/Winc](https://github.com/DEEIX-AI/Winc) for design inspiration, including the outline below the file tree, floating editor controls, settings, Git history and terminal tabs.

We also thank the [GPUI](https://www.gpui.rs/) and [gpui-kit](https://crates.io/crates/gpui-kit) contributors for the UI framework and editor components.

## License

Copyright © 2026 [Ariember](https://github.com/Ariember). Pinara is distributed under [GPL-3.0-only](LICENSE). Components with separate licenses retain their terms. See the [distribution guide](docs/licensing.md) and [contributor agreement](CONTRIBUTING.md#4-贡献者许可协议cla). Separate commercial terms would require rights clearance and a written agreement. Please identify unofficial builds clearly.
