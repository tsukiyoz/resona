# Resona / 共鸣

轻量、低占用的原生桌面游戏语音软件，配一个单文件即可跑起来的自托管服务端。

纯原生桌面实现，打开就能和朋友进频道开黑，尽量少占游戏的 CPU、内存和显卡。

## 主要功能

- **原生轻量桌面**：Rust + GPUI 原生渲染，支持深浅主题切换、高分屏自适应缩放与紧凑界面。
- **为开黑打磨的语音体验**：
  - 支持按键发言（全局 PTT）、持续发言、音量阈值三种模式，支持麦克风增益与本地试听；
  - 内置回声消除（AEC）、降噪（SpeexDSP / WebRTC / RNNoise）以及按成员独立的自动增益（AGC2）；
  - 可单独调节每位队友的收听音量或单人静音，互不干扰。
- **频道文字与常用协作**：支持频道聊天、近期历史分页回看、跨频道草稿隔离，以及轻量「戳一下」提醒。
- **实时网络质量提示**：语音栏直接显示当前连接质量，悬停即可查看往返延迟（RTT）、波动和音频计数，方便排查卡顿。
- **清晰的安全与隐私边界**：
  - 传输全程基于 Noise UDP 加密，有密码服务器通过 PAKE 认证连接，不以明文传输密码；
  - 服务器密码与账号登录凭据保存在系统钥匙串（macOS Keychain）或 Windows 凭据管理器中，不落明文配置；
  - 客户端默认不向磁盘写运行日志，仅在你手动点击「导出诊断」时生成不含密码与聊天正文的排障文件。
- **轻装自托管服务端**：单二进制 Go 服务端即可运行，自带频道/账号持久化与可选的网页管理后台（支持权限分配、频道管理、踢出/封禁与在线改密）。

## 下载与使用

前往本仓库的 **Releases** 页面下载对应平台的安装包或便携包：

- **Windows（x64）**：提供安装版（支持设置内手动检查并应用更新）与免安装便携 ZIP。
- **macOS（Apple Silicon / Intel）**：提供 PKG 安装包与便携 `.app` ZIP。

> **关于系统拦截提示与代码签名**：Windows 官方发布构建采用 [SignPath Foundation](https://signpath.org/) 开源代码签名政策（详见 [Code Signing Policy](docs/code-signing-policy.md)）。当前早期 `0.x` 预览版在完成 Windows Authenticode 签名与 Apple Developer ID 公证接入前，首次安装或打开时系统可能会弹出未知开发者提示，按系统引导放行即可。
>
> Free code signing provided by [SignPath.io](https://signpath.io/), certificate by [SignPath Foundation](https://signpath.org/).

### 连接到服务器

1. 打开 Resona，点击左侧 `+` 添加服务器书签；
2. 填写服务器地址、昵称，以及服主提供的连接密码（公开无密码服需使用带公钥的邀请信息）；
3. 点击连接即可进入频道，可在「设置 → 身份」注册当前服务器的固定账号，或在「设置 → 声音 / 设备」调整麦克风与降噪方案。

你的书签与偏好保存在系统用户配置目录的 `resona/` 下，升级或重装客户端不会覆盖这些数据。

## 自己搭一台服务器

服务端只需要单个二进制文件（或 Docker 容器），默认监听 UDP `9988` 端口，不依赖外部数据库或音频库。

- 部署与运行指南：[服务端说明](docs/server.md) · [Linux 打包与部署](deploy/README.md)

## 开发者与更多文档

如果你想从源码构建、参与调试或了解协议与架构细节：

- [本地构建与开发](docs/development.md)（macOS / Linux）· [Windows 构建](docs/windows-build.md)
- [完整文档索引](docs/README.md) · [桌面端说明](desktop/README.md) · [贡献与发布流程](CONTRIBUTING.md)

## 许可证与安全政策

- **开源协议**：本项目采用 [Apache License 2.0](LICENSE) 开源发布。
- **代码签名与隐私政策**：见 [Code Signing Policy & Privacy Policy](docs/code-signing-policy.md)。
- *当前仍处于 `0.x` 预览阶段，协议与配置格式在 `1.0` 前仍可能随版本协同调整。*
