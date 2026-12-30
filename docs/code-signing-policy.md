# Privacy & Distribution Policy

This document describes the privacy, build provenance, and distribution practices for **Resona** (`https://github.com/tsukiyoz/resona`).

## Privacy Policy

Resona is a self-hosted voice chat client and server designed with minimal network footprint and explicit user consent:

- **No telemetry or analytics**: Resona does not collect or transmit usage statistics, telemetry, crash dumps, or personal data to the developer or any third-party analytics service.
- **User-selected servers only**: Voice audio, channel text chat, and server account credentials are only transmitted to the specific server address explicitly configured and connected by the user, protected in transit by Noise UDP encryption and OPAQUE password-authenticated key exchange (PAKE).
- **Local credential storage**: Saved server passwords and account recovery tokens are stored in the operating system's credential vault (Windows Credential Manager / macOS Keychain), not in plain-text configuration files.
- **No background diagnostic logging**: The client does not write runtime logs to disk by default. Diagnostic bundles are only exported locally when the user explicitly clicks "Export diagnostics", and exclude passwords, private keys, audio payloads, and chat contents.
- **Explicit update checks only**: The client does not check for updates automatically on startup or in the background. Update metadata is fetched over HTTPS from GitHub Releases only when the user explicitly triggers "Check for updates" in Settings → About, and update manifests are verified with an embedded Ed25519 public key.
- This program will not transfer any information to other networked systems unless specifically requested by the user.

## Build Provenance & Signing Policy

- Official release packages are built automatically from immutable, annotated release tags (`vMAJOR.MINOR.PATCH`) on the `main` branch via GitHub Actions (`.github/workflows/release.yml`).
- Release packages are currently distributed without Windows Authenticode signing or macOS Developer ID notarization; integrity of update feeds is verified via Ed25519-signed manifests.
- **Maintainer**: `tsukiyoz` (GitHub account protected by Multi-Factor Authentication).
- **License**: Distributed free of charge under the [Apache License 2.0](../LICENSE).
