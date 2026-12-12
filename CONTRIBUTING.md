# 参与贡献（Contributing）

感谢你关注并参与 **Pinara** 的开发。提交 Issue 或 Pull Request 前，请先阅读本指南及 [AGENTS.md](AGENTS.md)。

## 1. 开发原则与工程边界

- **先读文档**：动工前请阅读 [开发待办](docs/README.md)、[原始开发方案](docs/archive/Pinara_Development_Plan_v0.1.md) 与 [基线文档](docs/baseline.md)，每次 PR 聚焦一个明确任务。
- **模块边界**：
  - `crates/pinara-core`：纯领域模型、编解码与协议解析，不得依赖 GPUI、进程启动或 USB/串口库。
  - `crates/pinara-engine`：后台 I/O、进程树管理、CMake / LSP / Git 与设备后端。
  - `apps/pinara`：GPUI 界面层，UI 线程不得执行阻塞 I/O 或直接启动外部进程。
- **真实数据原则**：禁止在正式 UI 中使用模拟串口日志、假变量树或伪烧录状态；测试替身仅允许放在 `tests/` 与 `fixtures/`。

### 面板与操作反馈

- 常驻状态优先合并为一行摘要，避免为一组标签单独占行。次要信息可在悬停时展开，操作前需要核对的风险、按钮禁用原因和执行进度应直接可见。
- 操作成功、一般提示、警告和报错统一使用工作台右下角的 `ui::banner`。在操作得到结果时发送通知，面板内不重复占行，重绘和加载历史记录时不重放。保留任务日志、历史记录和原有的重试、定位等操作。
- 普通成功和信息提示自动消失，警告与错误提供关闭入口。“构建与烧录成功提示”开关只控制对应的成功通知。目标连接检测等独立操作的结果始终显示。

### 边栏过渡

- 工作台和面板内的可折叠边栏统一使用 [`motion::sample_sidebar_width`](apps/pinara/src/motion.rs)。每栏使用独立、稳定的 ID，每帧采样一次。点击开关、切换页面或关闭所属面板时都要连续过渡，允许中途反向。
- 标题和正文共用采样宽度。外层按当前宽度裁剪，正文保持展开宽度，避免文字和表格反复重排。收起时保留内容，采样返回 `None` 后再卸载。保持开关可点击，收起时移除拖动手柄。边栏内切换标签页时用 `motion::tab_body_fade` 淡入正文。
- 拖动调宽时跟随指针。关闭应用动画或系统要求减少动态效果时直接到位。用 GPUI 窗口测试核对中间帧、反向操作、收起后卸载和关闭动画时的首帧结果。

### 界面文案与术语

学术名词、专业术语和专有名称保留原文，例如 `API Key`、`Base URL`、`Flash`、`RTT`、`Assembly` 和 `Linker Script`。保留命令、路径、单位符号和外部工具的原始输出。术语周围的普通文字随界面语言切换，例如 `flasher_args.json modified` 在中文界面显示为“flasher_args.json 已修改”。

按钮、菜单、输入提示、通知以及 Pinara 生成的日志说明和错误详情均需提供中英文。切换语言时同步更新已有控件的提示，保留用户输入和选区。

界面文案维护在 `crates/pinara-core/locales/`。按功能模块放置 TOML 文件，每个语义键同时填写 `zh` 和 `en`。例如 `workbench/language.toml` 中的 `[changed]` 可通过 `pinara_core::tr!("workbench.language.changed")` 读取。动态消息用 Rust 格式占位符，在调用处显式传入命名参数，以便两种语言调整词序。控件 ID、配置值和协议字段使用稳定标识符。

## 2. 本地检查与提交说明

提交 PR 前，请在本地运行以下检查并在 PR 描述中如实列出结果（未运行的项不得标记为通过；无真实硬件时须标注“硬件链路未验证”）：

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

提交信息建议使用 Conventional Commits 风格（例如 `feat(ui): ...`、`fix(engine): ...`、`docs(license): ...`）。

## 3. 第三方依赖许可要求

Pinara 按 [GPL-3.0-only](LICENSE) 分发。引入依赖、素材或现有实现时，按[代码来源与发布许可规范](docs/licensing.md)说明用途、上游版本、改动和适用条款，并核对构建脚本嵌入的组件。

优先选用宽松许可。新增 GPL、AGPL、LGPL、MPL 等依赖须先说明链接、修改、分发方式及源码交付要求，取得维护者确认后再更新许可策略。

## 4. 贡献者许可协议（CLA）

请在 PR 中明确确认以下条款，列出不属于你授权范围的第三方内容及其许可。维护者应保存确认记录和对应的提交范围。历史贡献按当时的授权处理，本指南不追溯变更权利。

1. **版权归属与合法授权**：你保留对自己原创贡献的版权，并声明你拥有合法权利提交该贡献（若贡献属于职务作品或受雇佣协议约束，你已获得雇主或权利方的书面许可），且该贡献不侵犯任何第三方的知识产权。
2. **双许可授权**：你授予项目版权方 **[Ariember](https://github.com/Ariember)** 永久的、全球范围的、不可撤销的、免版税的、非排他性的版权与专利许可，允许其使用、复制、修改、公开展示、分发及再许可（sublicense）你的贡献，包括但不限于在 **GPL-3.0-only** 开源协议下以及独立的**商业许可协议**下分发包含你贡献的版本。
3. **免责声明**：除非另有书面约定，你的贡献均按“现状（AS IS）”提供，不附带任何明示或暗示的担保。

如有疑问或需商业合作，请联系 [zzzfraternity@gmail.com](mailto:zzzfraternity@gmail.com)。
