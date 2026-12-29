# Code Signing Policy & Privacy Policy

This document describes the Windows code signing and privacy practices for **Resona** (`https://github.com/tsukiyoz/resona`).

## Code Signing Policy

Free code signing is intended to be provided by [SignPath.io](https://signpath.io/), with certificates issued by the [SignPath Foundation](https://signpath.org/).

### Scope of Signed Artifacts

- Only official Windows release binaries and installers built directly from this public repository on GitHub-hosted runners (`windows-2022`) are eligible for code signing:
  - Desktop application binary (`resona-desktop.exe`) and bundled audio processing library (`resona_webrtc_apm.dll`) packaged in the portable ZIP and update package (`.nupkg`).
  - Windows Velopack installer (`Resona-Setup.exe`).
- Release signing is restricted to immutable, annotated release tags (`vMAJOR.MINOR.PATCH`) on the `main` branch verified by `.github/workflows/release.yml`.
- Local developer builds and unverified branch artifacts are never submitted for release code signing.
- Private signing keys are managed exclusively inside SignPath's Hardware Security Module (HSM) and never enter this repository, GitHub Actions runners, or maintainer workstations.

### Team Roles

- **Author / Committer / Reviewer / Approver**: `tsukiyoz` (project maintainer)
- Maintainer accounts on GitHub and SignPath are protected by Multi-Factor Authentication (MFA).

### Open Source License

- Resona is distributed free of charge under the [Apache License 2.0](../LICENSE).

## Privacy Policy

Resona is a self-hosted voice chat client and server designed with minimal network footprint and explicit user consent:

- **No telemetry or analytics**: Resona does not collect or transmit usage statistics, telemetry, crash dumps, or personal data to the developer or any third-party analytics service.
- **User-selected servers only**: Voice audio, channel text chat, and server account credentials are only transmitted to the specific server address explicitly configured and connected by the user, protected in transit by Noise UDP encryption and OPAQUE password-authenticated key exchange (PAKE).
- **Local credential storage**: Saved server passwords and account recovery tokens are stored in the operating system's credential vault (Windows Credential Manager / macOS Keychain), not in plain-text configuration files.
- **No background diagnostic logging**: The client does not write runtime logs to disk by default. Diagnostic bundles are only exported locally when the user explicitly clicks "Export diagnostics", and exclude passwords, private keys, audio payloads, and chat contents.
- **Explicit update checks only**: The client does not check for updates automatically on startup or in the background. Update metadata is fetched over HTTPS from GitHub Releases only when the user explicitly triggers "Check for updates" in Settings → About, and update manifests are verified with an embedded Ed25519 public key.
- This program will not transfer any information to other networked systems unless specifically requested by the user.
