# S-01 Windows 串口监视器

从工作台底部「串口」或标题栏的串口按钮打开面板。首次打开只枚举当前端口。选定设备、波特率和帧格式并点击「连接」后，Pinara 按 PnP 实例打开对应的 Windows 设备接口。收发格式和发送换行可分别选择。

| 检查范围 | 可观察结果 |
| --- | --- |
| 端口枚举与打开 | 支持多位 COM 编号。打开前重新匹配实例身份和端口名，独占打开失败时保留系统错误。 |
| 同一设备重连 | 已连接设备意外断开后等待原实例重新出现。用户也可手动重连或取消等待。旧会话的写队列与新连接隔离。 |
| 记录与显示 | 原始记录只写 RX 字节。视图与筛选导出包含 RX 和已确认发送的 TX，暂停滚动期间继续接收。轮转和缺口计量见 [S-02 日志验证](s02-serial-log.md)。 |
| 工作区切换与关闭 | 工程首次载入时读取串口配置。切换工作区清理选择、发送草稿和日志，并取消旧会话。正常关闭窗口会等待后台收尾。 |

## Windows 离线复验

在仓库根目录运行。工作台用例通过渲染的入口打开面板并刷新枚举，对实际存在的 COM 设备数量没有要求。

~~~powershell
cargo test --locked -p pinara-core -p pinara-engine --lib serial::
cargo test --locked -p pinara app::serial::tests -- --test-threads=1
cargo test --locked -p pinara serial_monitor_opens_and_refreshes_without_connecting
~~~

2026-12-11 本机的 `[System.IO.Ports.SerialPort]::GetPortNames()` 返回空列表。真实 USB-UART 的收发字节、串口被其他程序占用时的提示、物理拔插重连及长期硬件吞吐仍待验。硬件链路未验证。
