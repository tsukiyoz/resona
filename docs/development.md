# 本地构建与开发

Resona 采用单仓库组织：桌面客户端与客户端核心使用 Rust（GPUI + 原生音频 C/C++ 库），服务端使用纯 Go（不依赖 CGO）。

## 工具链要求

- **Go 1.26**（服务端与跨语言互通测试）
- **Rust**（stable）与原生 C/C++ 编译工具
- **CMake、pkg-config、Meson、Ninja**（用于构建固定版本的官方 Opus 与可选 WebRTC/RNNoise 音频库）
- macOS 需要 Xcode Command Line Tools；Windows 本地构建请见 [Windows 构建说明](windows-build.md)。

## 常用构建命令（macOS / Linux）

```sh
make                 # 构建桌面客户端与服务端
make build-desktop   # 仅构建桌面（macOS 输出 desktop/dist/Resona.app）
make build-server    # 仅构建纯 Go 服务端（输出 build/bin/resona-server）
make build-core      # 仅构建 Rust 客户端库（client/target/release/）
make deploy          # 生成 Linux 服务端部署包（输出到 build/deploy/，不执行远端操作）
make dev             # 构建原生库并启动调试版桌面
make clean           # 清理 build/bin/、build/deploy/、desktop/dist/
make clean-all       # 额外清理 Rust target 缓存（下次构建会重新编译依赖）
make help            # 查看全部目标
```

注意事项：
- 不要在同一次 `make` 调用中混用 `clean` 和构建目标，按顺序分开执行。
- `VERSION` 文件是唯一版本号来源，构建时会自动同步到 Go 与 Rust 元数据；服务端支持交叉编译（例如 `GOOS=linux GOARCH=amd64 make build-server`）。
- Linux 桌面产物位于 `build/bin/resona-desktop`，运行时需与同目录的 `libresona_webrtc_apm.so` 放在一起；Windows 产物为 `resona-desktop.exe` 与同目录的 `resona_webrtc_apm.dll`。

## macOS 本机签名

执行 `./desktop/scripts/package-macos.sh` 或 `make build-desktop` 时，若本机存在唯一有效的代码签名证书会自动使用；存在多个证书时需通过环境变量指定 SHA-1：

```sh
RESONA_CODESIGN_IDENTITY='<40-char SHA-1>' make build-desktop
```

没有证书时会生成 ad-hoc 开发包，每次重建后可能重新触发系统钥匙串授权。本机开发证书仅用于开发签名，未经过 Apple Developer ID 公证。

## 测试与静态检查

```sh
make test-native
go test ./internal/... ./cmd/... ./tools/desktop-perf
make lint
```

默认测试全部使用本机临时回环服务器，不会连接公网服务。更多贡献规范与发版门禁见 [CONTRIBUTING.md](../CONTRIBUTING.md)。
