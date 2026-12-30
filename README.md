<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="desktop/assets/resona-dark.svg" />
    <source media="(prefers-color-scheme: light)" srcset="desktop/assets/resona.svg" />
    <img alt="Resona" src="desktop/assets/resona.svg" width="88" />
  </picture>
</p>

<h1 align="center">Resona</h1>

<p align="center">
  <strong>Lightweight, native self-hosted voice chat for gaming groups</strong><br />
  Rust + GPUI desktop client &middot; Single-binary Go server &middot; Noise UDP + OPAQUE &middot; Built-in 3A audio
</p>

<p align="center">
  <a href="LICENSE"><img alt="License: Apache-2.0" src="https://img.shields.io/badge/license-Apache--2.0-blue.svg" /></a>
  <a href="https://github.com/tsukiyoz/resona/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/tsukiyoz/resona/actions/workflows/ci.yml/badge.svg" /></a>
  <a href="https://github.com/tsukiyoz/resona/releases"><img alt="Releases" src="https://img.shields.io/github/v/release/tsukiyoz/resona?include_prereleases" /></a>
</p>

<p align="center">
  <strong>English</strong> &middot; <a href="README.zh-CN.md">简体中文</a>
</p>

---

**Resona** is a fast, privacy-respecting voice chat client and self-hosted server built for gaming squads that want modern voice quality and UI without browser-engine bloat, ads, or centralized data collection.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/desktop-dark.png" />
    <source media="(prefers-color-scheme: light)" srcset="docs/screenshots/desktop-light.png" />
    <img alt="Resona Desktop" src="docs/screenshots/desktop-dark.png" width="760" />
  </picture>
</p>

<details>
  <summary>More screenshots (Light theme &amp; built-in 3A audio settings)</summary>
  <br />
  <table>
    <tr>
      <td align="center"><strong>Light Theme</strong></td>
      <td align="center"><strong>3A Audio Processing (AEC / ANS / AGC2)</strong></td>
    </tr>
    <tr>
      <td><img alt="Resona Light Theme" src="docs/screenshots/desktop-light.png" width="420" /></td>
      <td><img alt="Resona Audio Settings" src="docs/screenshots/settings-audio-dark.png" width="420" /></td>
    </tr>
  </table>
</details>

## Why Resona?

- **True native desktop app**: Built with **Rust + GPUI** (no Electron or embedded browser) to minimize background CPU, RAM, and GPU interference while gaming. Supports light/dark themes and HiDPI scaling.
- **Built-in 3A voice processing**:
  - Global push-to-talk (PTT), continuous transmission, and voice activity detection (VAD) with microphone gain and local loopback test.
  - Built-in echo cancellation (AEC), noise suppression (**SpeexDSP / WebRTC / RNNoise**), and **per-member receive AGC2** so loud and quiet teammates stay balanced.
  - Per-user listening volume and mute controls.
- **Essential channel collaboration**: Bounded channel text chat with history pagination, per-channel draft isolation, lightweight "poke" notifications, and live voice-bar network quality indicators (RTT, jitter, and audio counters).
- **Clear security & privacy boundaries**:
  - Transport encrypted with **Noise UDP**; password-protected servers authenticate via **OPAQUE (PAKE)** so passwords are never sent in plaintext.
  - Saved server passwords and account tokens live in the OS credential vault (Windows Credential Manager / macOS Keychain).
  - Zero telemetry and no background disk logging; diagnostic bundles are exported only on explicit user request and strip passwords, keys, audio, and chat contents.
- **Single-binary self-hosted server**: Pure Go server (`resona-server`) listening on UDP `9988` with embedded SQLite accounts, embedded NATS JetStream channel history/KV state, and an optional web admin console — no external database required.

## Download

Get the latest builds from [GitHub Releases](https://github.com/tsukiyoz/resona/releases):

- **Windows (x64)**: Installer (with explicit in-app update checks in *Settings → About*) and portable ZIP.
- **macOS (Apple Silicon / Intel)**: PKG installer and portable `.app` ZIP.

> **Early preview note (`0.x`)**: Current `0.x` preview builds do not yet carry Windows Authenticode signing or Apple Developer ID notarization, so your OS may prompt for confirmation on first launch. See [docs/code-signing-policy.md](docs/code-signing-policy.md) for build provenance and privacy details.

## Quick Start: Self-Host a Server

Run the pure Go server with Docker Compose (default UDP port `9988`):

```sh
RESONA_BIND_IP=0.0.0.0 RESONA_PORT=9988 docker compose up -d --build
```

Or build the single binary from source:

```sh
make build-server
./build/bin/resona-server serve --listen 0.0.0.0:9988
```

For password setup, owner claim codes, permissions, and production deployment, see [docs/server.md](docs/server.md) and [deploy/README.md](deploy/README.md).

## Architecture Overview

| Directory | Responsibility |
| --- | --- |
| `desktop/` | Native Rust + GPUI desktop interface, preferences, and global hotkeys |
| `client/` | UI-independent in-process Rust core: Noise UDP, OPAQUE, session/reconnect, audio engine |
| `native/` | Bundled native audio dependencies (Opus, SpeexDSP, RNNoise, WebRTC APM C ABI) |
| `cmd/resona-server/` & `internal/` | Single-binary Go server, Noise UDP listener, embedded JetStream/SQLite, optional admin UI |
| `deploy/` | Prebuilt Linux server packaging, Dockerfiles, and rollback activation scripts |
| `docs/` | Architecture notes, ADRs, protocols, build guides, and verification records |

## Documentation

- [Documentation Index](docs/README.md)
- [Local Development & Build (macOS / Linux)](docs/development.md) &middot; [Windows Build](docs/windows-build.md)
- [Architecture](docs/architecture.md) &middot; [ADRs](docs/adr/README.md) &middot; [Roadmap](docs/roadmap.md)
- [Server Deployment & Admin](docs/server.md) &middot; [Distribution & Updates](docs/updates.md)
- [Contributing & Releases](CONTRIBUTING.md)

## License & Privacy

- Licensed under the [Apache License 2.0](LICENSE).
- Privacy and distribution policy: [docs/code-signing-policy.md](docs/code-signing-policy.md).
- *Resona is currently in `0.x` preview; wire protocol and local formats may evolve across coordinated client/server releases prior to `1.0`.*
