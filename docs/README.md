# Resona 文档索引

Resona 由内嵌 Rust 客户端核心的 GPUI 桌面应用与纯 Go 语音转发服务端组成，唯一传输协议为 Noise UDP。

| 文档 | 内容 |
| --- | --- |
| [本地构建与开发](development.md) | 工具链、Makefile 常用命令、macOS 签名与本地测试 |
| [Windows 构建](windows-build.md) | Windows 工具链与原生打包说明 |
| [服务端说明](server.md) | 本地运行、容器部署、账号管理、权限与所有者认领 |
| [架构说明](architecture.md) | 进程边界、资源同步、语音链路与安全模型 |
| [产品与验收约定](product.md) | 交互流程与体验验收标准 |
| [推进路线图](roadmap.md) | 当前能力与后续优先级 |
| [客户端诊断](client-diagnostics.md) | 自动重连、诊断导出与语音/网络计数说明 |
| [控制与语音协议](native-protocol.md) | Protobuf 控制帧、语音包头与身份机制 |
| [Noise 传输](noise-protocol.md) | 握手、加密、可靠控制流与后台换钥 |
| [设计决策（ADR）](adr/README.md) | 当前生效的架构决策记录 |
| [验证记录](verification.md) | 各阶段自动化与实机验收记录 |
| [验收清单](native-acceptance.md) | 自动化测试与真实设备测试边界 |
| [日志调研](diagnostic-logging-research.md) | 内存诊断环与文件缓冲取舍 |
| [性能对比工具](../tools/desktop-perf/README.md) | Windows 进程资源与 GPU 采样分析 |
