# 开发文档归档

[原始开发方案 v0.1](Pinara_Development_Plan_v0.1.md) 保留了任务编号、设计依据、性能预算与验收条件。下列报告保留各阶段交付时的实现范围和实测环境，其中的“下一步”按记录日期理解。当前仍需实现或补验的事项见[开发待办](../README.md)。

| 阶段 | 交付记录 |
| --- | --- |
| P0 技术验证 | [主机、工具链与 CLI 真板基线](baseline-p0.md) · [Windows 窗口、编辑器、进程树与交叉编译](p0-verification.md) |
| 编辑器与工具 | [E-02 文件树与多标签](e02-verification.md) · [E-03 保存与编码](e03-verification.md) · [E-04 外部修改与恢复](e04-verification.md) · [R-02 工具探测](r02-verification.md) |
| CMake 与构建 | [B-01 Preset 与 File API](b01-verification.md) · [B-02 构建与取消](b02-verification.md) · [B-03 产物快照](b03-verification.md) · [B-04 诊断导航](b04-verification.md) |
| clangd 协议 | [L-01 进程与报文](l01-verification.md) · [L-02 文档同步与位置转换](l02-verification.md) |
| 代码图谱 | [原始规划与调用层级验证](code-graph-plan.md) · [当前实现与验收记录](../code-graph.md) |
| 烧录 | [F-01 设备配置与探针互斥](f01-verification.md) · [F-02 工作台烧录与校验](f02-verification.md) |
| 源码调试 | [D-01 MI3 解析](d01-verification.md) · [D-02 启动、附加与停止](d02-verification.md) · [D-03 断点与步进](d03-verification.md) · [D-04 栈帧、变量与寄存器](d04-verification.md) |
| 便携包 | [V1-01 Windows x64 便携包打包与核验](v1-01-verification.md) |

## 混合工具链与联调

[开发方案 v0.2](Pinara_Development_Plan_v0.2.md) 保留架构、任务分工和验收矩阵。各模块的测试环境不同，合并后的实测范围以[系统联调记录](v02-system.md)为准。

| 范围 | 记录 |
| --- | --- |
| 工程与工具链 | [集成进度、工程切换与本机验收命令](v02-integration.md) · [L-03 语言服务](l03-verification.md) |
| 固件与产物 | [F103 参考固件](v02-reference-firmware.md) · [A2 / D2-02 产物与 MI](a2-d202-artifacts-verification.md) |
| 设备与调试 | [设备后端](v02-devices.md) · [调试检查器](v02-debug-inspection.md) · [D-05 断线与重建](d05-verification.md) |
| 串口 | [S-01 会话](s01-verification.md) · [S-02 日志](s02-serial-log.md) |
| 发布性能 | [V2-01 测量条件](v2-01-verification.md) · [原始数据](v2-01-df0a816.json) |

## 常用参考

[技术基线](../baseline.md) · [编辑器与基础设置](../editor-and-settings.md) · [代码来源与发布许可](../licensing.md)
