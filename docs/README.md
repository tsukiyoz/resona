# Resona 文档索引

Resona 由内嵌 Rust 客户端核心的 GPUI 桌面应用与纯 Go 语音转发服务端组成，唯一传输协议为 Noise UDP。

## 核心文档

| 文档 | 内容 |
| --- | --- |
| [本地构建与开发](development.md) | 工具链、Makefile 常用命令、macOS 签名与本地测试 |
| [Windows 构建](windows-build.md) | Windows 工具链与原生打包说明 |
| [服务端说明](server.md) | 本地运行、容器部署、账号管理、权限与所有者认领 |
| [架构说明](architecture.md) | 进程边界、资源同步、语音链路与安全模型 |
| [产品与验收约定](product.md) | 交互流程与体验验收标准 |
| [推进路线图](roadmap.md) | 当前能力与后续优先级 |
| [更新与分发](updates.md) | 便携版/安装版分发、签名清单与更新校验机制 |
| [客户端诊断](client-diagnostics.md) | 自动重连、诊断导出与语音/网络计数说明 |
| [控制与语音协议](native-protocol.md) | Protobuf 控制帧、语音包头与身份机制 |
| [Noise 传输](noise-protocol.md) | 握手、加密、可靠控制流与后台换钥 |
| [代码签名与隐私政策](code-signing-policy.md) | SignPath 签名范围、构建溯源与零遥测隐私说明 |

## 决策、验收与归档

| 位置 | 内容 |
| --- | --- |
| [设计决策（ADR）](adr/README.md) | 当前生效的架构决策记录 |
| [当前验证记录](verification.md) | 近期自动化与实机验收记录（历史记录见 [archive/](archive/verification-2026-09-to-10.md)） |
| [验收清单](native-acceptance.md) | 自动化测试与真实设备测试边界 |
| [发行说明](releases/) | 各版本变更记录 |

## 调研、基准工具与第三方许可

| 位置 | 内容 |
| --- | --- |
| [音频 3A 审查](research/audio-processing-review.md) | 发送/接收 3A 处理链选型与默认值审查 |
| [日志调研](research/diagnostic-logging-research.md) | 内存诊断环与文件缓冲取舍 |
| [唤醒排查记录](research/wakeup-investigation.md) | 最小化与空闲唤醒测量排查 |
| [性能对比工具](../tools/desktop-perf/README.md) | Windows 进程资源与 GPU 采样分析（手动基准流水线：`desktop-perf.yml`、`audio-3a-benchmark.yml`、`opus-benchmark.yml`） |
| [第三方许可](licenses/) | 随包分发的 Noise / PAKE / NATS 第三方许可文本 |
