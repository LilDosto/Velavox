<div align="center">
  <img src="static/velavox-logo.png" alt="Velavox" width="112" height="112" />

  <h1>Velavox</h1>

  <p>
    <strong>Privacy-first, end-to-end encrypted desktop voice, video, and chat application built with Tauri v2, Rust, and Svelte 5.</strong>
  </p>

  <p>
    <a href="https://github.com/LilDosto/Velavox/releases/latest">
      <img src="https://img.shields.io/github/v/release/LilDosto/Velavox?style=flat-square&color=10b981&logo=github" alt="Latest Release" />
    </a>
    <a href="LICENSE">
      <img src="https://img.shields.io/badge/license-AGPL--3.0--or--later-10b981?style=flat-square" alt="License: AGPL-3.0-or-later" />
    </a>
    <a href="https://github.com/LilDosto/Velavox/releases/latest">
      <img src="https://img.shields.io/badge/platform-Windows%2010%2F11%20(x64)-0078d4?style=flat-square" alt="Platform: Windows 10/11 x64" />
    </a>
    <a href="https://v2.tauri.app">
      <img src="https://img.shields.io/badge/Tauri-v2-f97316?style=flat-square&logo=tauri&logoColor=white" alt="Tauri v2" />
    </a>
    <a href="https://www.rust-lang.org">
      <img src="https://img.shields.io/badge/Rust-stable-dea584?style=flat-square&logo=rust&logoColor=black" alt="Rust" />
    </a>
    <a href="https://svelte.dev">
      <img src="https://img.shields.io/badge/Svelte-5-ff3e00?style=flat-square&logo=svelte&logoColor=white" alt="Svelte 5" />
    </a>
  </p>

  <p>
    <a href="#overview">Overview</a>
    &nbsp;•&nbsp;
    <a href="#privacy--e2ee-architecture">Privacy &amp; E2EE</a>
    &nbsp;•&nbsp;
    <a href="#features">Features</a>
    &nbsp;•&nbsp;
    <a href="#download--install">Download</a>
    &nbsp;•&nbsp;
    <a href="#build-from-source">Build from Source</a>
    &nbsp;•&nbsp;
    <a href="#security--support">Security</a>
  </p>
</div>

---

## Overview

**Velavox** is an open-source, lightweight desktop communication client engineered for speed and strong client-side privacy. Powered by a **Rust** core via **Tauri v2** and a reactive **Svelte 5** interface, Velavox encrypts messages, attachments, local storage, and real-time media on-device before anything touches the network.

---

## Privacy & E2EE Architecture

Velavox follows a zero-knowledge control-plane design where servers route opaque encrypted payloads without access to plaintext content or user key material:

- **1:1 Direct Messages (Double Ratchet):** Per-message forward secrecy (PFS) and post-compromise security (PCS) built on `HKDF-SHA256` and audited `ring` / `ed25519-dalek` / `x25519-dalek` primitives.
- **Server Channels (OpenMLS — RFC 9420):** Tree-based group key agreement with `KeyPackage` and automated `Welcome` handshakes.
- **Encrypted File Vault (`ChaCha20-Poly1305`):** Media and file attachments are encrypted client-side prior to upload and decrypted in memory on demand.
- **Real-Time Media E2EE (WebRTC SFrame):** End-to-end encrypted voice, camera, and screen share streams over LiveKit SFU.
- **Encrypted Local Vault:** Local SQLite storage protected with application-layer **AES-256-GCM**, **Argon2id** key derivation, and OS keyring integration.
- **Zero Telemetry:** No analytics SDKs, no ad tracking, and full self-hosting support via `.env.example`.

```text
+-----------------------------------------------------------------------+
|                    Svelte 5 / SvelteKit Frontend                      |
|   ChatView · VideoCall · WatchTogether · ChannelList · MemberList     |
+-----------------------------------+-----------------------------------+
                                    | Tauri v2 IPC (invoke / events)
                                    v
+-----------------------------------------------------------------------+
|                         Rust Core Layer                               |
|  Auth & Keys · Double Ratchet · OpenMLS · Vault (SQLite) · Updater    |
+-------------------+-------------------------------+-------------------+
                    |                               |
                    v                               v
+-----------------------------------+ +---------------------------------+
|   Control Plane & Blob Storage    | |     Real-Time Media             |
|   Supabase (Envelopes/RT) · R2    | |     LiveKit SFU (WebRTC E2EE)   |
+-----------------------------------+ +---------------------------------+
```

---

## Features

- **Encrypted Messaging:** Replies, inline edits, reactions, mentions, encrypted media previews, and offline-resilient message queuing.
- **Voice, Video & High-FPS Screen Sharing:** Low-latency voice channels, isolated 1:1 direct calls, adaptive camera profiles, 720p/1080p/Source screen sharing at up to 60 FPS, and independent per-stream volume (`0% – 200%`).
- **AI Noise Suppression:** Built-in RNNoise and DeepFilterNet3 WebAssembly audio processing.
- **Watch Together & Split View:** Synchronized co-viewing alongside active screen shares and floating in-app Picture-in-Picture.
- **Granular Roles & Permissions:** Role hierarchy, channel overwrites, private channels, and voice moderation controls.
- **Desktop Ergonomics:** 10 full-app themes, 27 profile gradients, global push-to-talk / mute / deafen keybinds, system tray integration, and optional Rich Presence / activity badges with strict privacy toggles.

---

## Download & Install

Prebuilt Windows installers (`x64`) and SHA-256 checksums are published on **[GitHub Releases](https://github.com/LilDosto/Velavox/releases/latest)**.

### Verify Installer Integrity (Windows PowerShell)

```powershell
Get-FileHash -Algorithm SHA256 .\Velavox_1.3.0_x64-setup.exe
```

Compare the resulting hash against `SHA256SUMS.txt` attached to the release before running the installer.

> **Upgrading from an earlier installation:** Existing accounts, encrypted local databases, and E2EE keys are preserved automatically during installation.

---

## Build from Source

### Prerequisites

- **Rust:** `stable` toolchain (`edition = "2021"`)
- **Node.js:** `22+`
- **Platform SDKs:** [Tauri v2 Prerequisites](https://v2.tauri.app/start/prerequisites/) (Windows WebView2 & MSVC Build Tools, Linux `libwebkit2gtk-4.1-dev`, or macOS Xcode Command Line Tools)

### Local Development

```bash
git clone https://github.com/LilDosto/Velavox.git
cd Velavox
npm install
cp .env.example .env
npm run tauri:dev
```

### Verification & Production Build

```bash
# TypeScript & Svelte checks
npm run check

# Frontend unit tests
npm run test:unit

# Rust backend unit tests
cargo test --manifest-path src-tauri/Cargo.toml --lib -- --test-threads=1

# Production desktop bundle
npm run tauri:build
```

---

## Project Links

| Document | Description |
| :--- | :--- |
| [CHANGELOG.md](CHANGELOG.md) | Release history and notable changes |
| [SECURITY.md](SECURITY.md) | Vulnerability disclosure policy |
| [LICENSE](LICENSE) | GNU Affero General Public License v3.0 or later |

---

## Security & Support

- **Security vulnerabilities:** Please report privately via **[GitHub Security Advisories](https://github.com/LilDosto/Velavox/security/advisories/new)** (see [SECURITY.md](SECURITY.md)). Do not open public issues for undisclosed security vulnerabilities.
- **Bug reports & feature requests:** Use **[GitHub Issues](https://github.com/LilDosto/Velavox/issues)**.

---

## License & Attribution

- Licensed under the **[GNU Affero General Public License v3.0 or later (`AGPL-3.0-or-later`)](LICENSE)**.
- Based on **[MrSpy00/veilanon](https://github.com/MrSpy00/veilanon)** (`Copyright (C) 2026 aegisSoft`), modified and maintained by **LilDosto**.
- Distributed **"AS IS"**, without warranty of any kind. See [LICENSE](LICENSE) for full terms.
