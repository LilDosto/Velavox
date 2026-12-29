<div align="center">
  <img src="static/velavox-logo.png" alt="Velavox" width="104" height="104" />

  <h1>Velavox</h1>

  <p>
    <strong>Privacy-first, end-to-end encrypted desktop voice, video, and chat application built with Tauri v2, Rust, and Svelte 5.</strong>
  </p>

  <p>
    <a href="https://ttmadethat.shop/velavox/">
      <img src="https://img.shields.io/badge/website-ttmadethat.shop%2Fvelavox-5b7cfa?style=flat-square&logo=googlechrome&logoColor=white" alt="Official Website" />
    </a>
    <a href="https://github.com/LilDosto/Velavox/actions/workflows/ci.yml">
      <img src="https://github.com/LilDosto/Velavox/actions/workflows/ci.yml/badge.svg" alt="CI" />
    </a>
    <a href="https://github.com/LilDosto/Velavox/actions/workflows/ci.yml">
      <img src="https://img.shields.io/github/actions/workflow/status/LilDosto/Velavox/ci.yml?style=flat-square&label=security%20audit" alt="Security Audit" />
    </a>
    <a href="https://github.com/LilDosto/Velavox/releases/latest">
      <img src="https://img.shields.io/github/v/release/LilDosto/Velavox?style=flat-square&color=10b981&logo=github" alt="Latest Release" />
    </a>
    <a href="https://github.com/LilDosto/Velavox/releases">
      <img src="https://img.shields.io/github/downloads/LilDosto/Velavox/total?style=flat-square&color=5b7cfa" alt="Total Downloads" />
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
    <a href="https://ttmadethat.shop/velavox/"><strong>Official Website &amp; AEAD Lab</strong></a>
    &nbsp;•&nbsp;
    <a href="https://github.com/LilDosto/Velavox/releases/latest"><strong>Download Latest</strong></a>
    &nbsp;•&nbsp;
    <a href="https://github.com/LilDosto/Velavox/issues"><strong>Report an Issue</strong></a>
  </p>

  <p>
    <a href="#highlights">Highlights</a>
    &nbsp;·&nbsp;
    <a href="#architecture">Architecture</a>
    &nbsp;·&nbsp;
    <a href="#security--cryptography-stack">Security &amp; E2EE</a>
    &nbsp;·&nbsp;
    <a href="#honest-privacy-model">Privacy Model</a>
    &nbsp;·&nbsp;
    <a href="#features">Features</a>
    &nbsp;·&nbsp;
    <a href="#comparison">Comparison</a>
    &nbsp;·&nbsp;
    <a href="#download--verification">Download</a>
    &nbsp;·&nbsp;
    <a href="#build-from-source">Build</a>
  </p>
</div>

---

## Highlights

| Encryption | Core | Media | Distribution |
| :--- | :--- | :--- | :--- |
| **Double Ratchet v3 & OpenMLS (RFC 9420)** | **Tauri v2 + Rust — Zero Electron** | **Native WGC · WASAPI Loopback · HW AV1 · 60 FPS** | **Minisign-Signed OTA · AGPL-3.0** |

### Lightweight Footprint (`v1.5.0`, Windows x64)

| Metric | Velavox | Discord (`Discord.exe`) |
| :--- | :--- | :--- |
| **Installer Size (NSIS)** | **24.98 MB** (`26,197,494` bytes) | ~100 – 150 MB |
| **Desktop Runtime** | **Tauri v2 + Rust (WebView2)** | Bundled Chromium (Electron) |
| **Hardware AV1 Encode (`1080p60`, Arc B580)** | **10.09 ms avg** (`zero_copy_d3d11`, `5.4 KB/frame`) | N/A |
| **Total RAM (Task Manager Private Working Set)** | **~168.5 MB** open/idle · **~124.8 MB** in tray (`LOW` mode; **~71% lower**, **~79% in tray**) | **~591 MB** (6 processes) |

### Preview

<!-- Add real masked screenshots to docs/assets/ (or static/screenshots/) and uncomment below:
<p align="center">
  <img src="docs/assets/screenshot-chat.png" alt="Velavox encrypted chat workspace" width="49%" />
  <img src="docs/assets/screenshot-voice.png" alt="Velavox 60 FPS voice & screen share room" width="49%" />
</p>
-->
> **Screenshots & Demo:** Drop `screenshot-chat.png` and `screenshot-voice.png` into `docs/assets/` (and un-ignore them in `.gitignore` or serve from `static/`) and uncomment the block above. A 10-second MP4 walkthrough can also be dragged directly onto GitHub to embed inline.

## Overview

**Velavox** is an open-source desktop communication client engineered for low overhead while gaming, verifiable client-side encryption, and full self-hostability. Powered by a **Rust** security core inside **Tauri v2** and a reactive **Svelte 5** interface, every message, attachment, local database entry, and real-time media stream is protected on-device before leaving your machine. Private keys stay strictly inside Rust and the operating system vault—never exposed to JavaScript or the DOM—with zero analytics or tracking SDKs.

---

## Architecture

A strict IPC boundary isolates the UI layer from cryptographic material and local storage. Servers route opaque encrypted envelopes and enforce row-level security (RLS) without access to plaintext content.

```mermaid
flowchart TB
  UI["Svelte 5 Frontend (WebView2 GPU)"]
  Core["Rust Security Core (Double Ratchet v3 · OpenMLS · ChaCha20 · SQLite + DPAPI/Argon2id)"]
  Control["Control Plane (Supabase RLS & Edge Functions)"]
  Storage["Object Storage (Owner & Channel RLS)"]
  Media["LiveKit SFU (48 kHz Opus · 60 FPS · SVC)"]

  UI -->|"Tauri v2 IPC"| Core
  Core -->|"Opaque Envelopes + TLS 1.3"| Control
  Core -->|"Encrypted .bin Blobs"| Storage
  Core -->|"WebRTC E2EE + Server-Derived Tokens"| Media
```

---

## Security & Cryptography Stack

| Layer | Primitives & Protocol | Guarantees |
| :--- | :--- | :--- |
| **1:1 Direct Messages** | `X25519 + HKDF-SHA256 + AES-256-GCM` (Double Ratchet v3) | Directional send/receive chains, canonical AAD binding, v3 downgrade lock, PFS & PCS |
| **Server Channels** | `OpenMLS 0.8` (RFC 9420) | Group key rotation on membership changes, fail-closed downgrade guard |
| **File Vault (≤ 25 MB)** | `ChaCha20-Poly1305` | Client-side encrypted `.bin` blobs, owner- & channel-scoped Storage RLS |
| **Real-Time Media** | LiveKit E2EE (WebRTC SFrame) + DTLS-SRTP | Server-derived room tokens (`livekit-token`), zero client room forging |
| **Local Key & DB Vault** | `Argon2id + AES-256-GCM` + Windows DPAPI / OS Keychain | Private keys stay strictly in Rust/OS vault — never exposed to JS/DOM |
| **Network & Updates** | Tor / WARP / SOCKS5 Proxy · DNS Pinning · Minisign | Optional proxy profiles (WireGuard compatible), fail-closed Watch Together SSRF guard, signed OTA |

---

## Honest Privacy Model

Content encryption and routing metadata are separated transparently—no vague claims:

| Data | Server Visibility | Protection | Status |
| :--- | :--- | :--- | :--- |
| **1:1 DM content** | None (opaque ciphertext) | `X25519 + Double Ratchet v3` | Encrypted (E2EE) |
| **Channel message content** | None (opaque group envelope) | `OpenMLS (RFC 9420)` + downgrade lock | Encrypted (E2EE) |
| **Files & original filenames** | None (encrypted `.bin` blobs only) | `ChaCha20-Poly1305` + Storage RLS | Encrypted (E2EE) |
| **Private keys & local vault** | None (never leaves device) | `Argon2id + DPAPI / OS Keychain` | Local Only |
| **Voice & video streams** | SFU routing packets only | `DTLS-SRTP` + LiveKit E2EE | Encrypted Media |
| **Channel & membership routing IDs** | Channel ID, Space ID, Sender ID | `TLS 1.3` + Postgres RLS | Visible Metadata |
| **Message timestamps** | Created / edited timestamps | `TLS 1.3` + RLS authorization | Visible Metadata |
| **Optional activity badges** | Only when enabled by user | Opt-out toggle + one-click full history wipe | Optional Metadata |

---

## Features

| Voice, Video & Streaming | Encrypted Messaging & Community |
| :--- | :--- |
| • Isolated 1:1 direct calls & low-latency voice channels | • Replies, inline edits, reactions, mentions & offline-resilient SQLite queue |
| • Native Rust **WGC + DXGI + GPU D3D11 BT.709 `BGRA→NV12`** screen sharing with custom picker modal (no yellow border) | • Watch Together synchronized co-viewing + floating in-app PiP |
| • **WASAPI Process Loopback** per-app audio isolation & self-excluding system audio (zero voice echo) | • Full-screen-aware Soundboard & masonry GIPHY picker |
| • Hardware MFT **`AV1 → VP9 → H.264`** (`zero_copy_d3d11`, `PreEncoded`, `HKDF` SFrame E2EE) + **100% auto** viewer adaptation & on-demand `screen-low` | • Bot & Automation API (slash commands, embeds, buttons, SSE) |
| • Built-in **RNNoise** & **DeepFilterNet3** WASM noise suppression | • Granular roles, channel overwrites, protected DB column triggers & voice moderation |
| • WebView2 GPU acceleration without background gaming throttling | • 10 full-app themes, 27 profile gradients & optional Steam/Epic/music badges with one-click wipe |

---

## Comparison

| Criterion | Velavox | Discord | Matrix / Element | Signal |
| :--- | :--- | :--- | :--- | :--- |
| **Default Message E2EE** | Double Ratchet v3 & OpenMLS | Server plaintext | Olm / Megolm | Signal Protocol |
| **Desktop Architecture** | Tauri v2 + Rust (WebView2) | Electron | Electron | Electron |
| **60 FPS Screen & 48 kHz Audio** | Free (up to 12 Mbps) | Paid tier limits | Limited (widgets) | Basic 1:1 / group |
| **Proxy & Network Privacy** | Tor / WARP / SOCKS5 Profiles | None | External proxy | External proxy |
| **Self-Hosting** | Full control | Closed cloud | Federated servers | Centralized |
| **Open Source & Telemetry** | AGPL-3.0 · Zero trackers | Closed source | Apache-2.0 | AGPL-3.0 |

---

## Download & Verification

> [!TIP]
> Grab the signed Windows installer (`x64`) from the **[Official Website](https://ttmadethat.shop/velavox/)** (with live OTA updates and an interactive client-side AEAD simulator) or directly from **[GitHub Releases](https://github.com/LilDosto/Velavox/releases/latest)**.

### Scoop (Available Now)

```powershell
scoop bucket add lildosto https://github.com/LilDosto/scoop-bucket
scoop install velavox
```

### Windows Package Manager (`winget` — PR [#520119](https://github.com/microsoft/winget-pkgs/pull/520119) pending)

```powershell
winget install LilDosto.Velavox
```

### Verify Installer Integrity (Windows PowerShell)

```powershell
Get-FileHash -Algorithm SHA256 .\Velavox_1.5.0_x64-setup.exe
```

Expected SHA-256 (`v1.5.0`): `36d044548109c5a1c81b87dad4734a7b7eaf0e3cc89afafdadc48ce24fdd2bfb`

Compare the output against `SHA256SUMS.txt` attached to the release before running setup.

> [!NOTE]
> Upgrading from an earlier installation preserves existing accounts, encrypted local SQLite databases, and E2EE keys automatically.

---

## Build from Source

Looking to run your own backend? See the complete 1-page **[SELF_HOSTING.md](SELF_HOSTING.md)** guide for self-hosted Supabase, LiveKit, SQL migrations, and Edge Functions.

<details>
<summary><strong>Prerequisites, Development & Verification Commands</strong></summary>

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

</details>

<details>
<summary><strong>Repository Layout</strong></summary>

```text
Velavox/
├── src/               # Svelte 5 / SvelteKit frontend, stores, audio worklets & UI
├── src-tauri/         # Rust core: crypto, SQLite vault, network, media & Tauri v2 commands
├── static/            # Icons, sound effects, RNNoise & DeepFilterNet3 WASM assets
├── CHANGELOG.md       # Release history and notable changes
├── SECURITY.md        # Vulnerability disclosure policy
└── LICENSE            # GNU Affero General Public License v3.0 or later
```

</details>

---

## Project Links

| Resource | Description |
| :--- | :--- |
| [Official Website](https://ttmadethat.shop/velavox/) | Downloads, live release notes, interactive AEAD lab & architecture overview |
| [SELF_HOSTING.md](SELF_HOSTING.md) | 1-page self-hosting guide (Supabase, LiveKit, migrations & Edge Functions) |
| [CONTRIBUTING.md](CONTRIBUTING.md) | Development setup, verification gates & PR guidelines |
| [GitHub Releases](https://github.com/LilDosto/Velavox/releases/latest) | Signed Windows installers, `.sig` files & `SHA256SUMS.txt` |
| [CHANGELOG.md](CHANGELOG.md) | Release history and notable changes |
| [SECURITY.md](SECURITY.md) | Vulnerability disclosure policy |
| [LICENSE](LICENSE) | GNU Affero General Public License v3.0 or later |

---

## Security & Support

- **Security vulnerabilities:** Report privately via **[GitHub Security Advisories](https://github.com/LilDosto/Velavox/security/advisories/new)** (see [SECURITY.md](SECURITY.md)). Do not open public issues for undisclosed vulnerabilities.
- **Bug reports & feature requests:** Open an issue on **[GitHub Issues](https://github.com/LilDosto/Velavox/issues)**.

---

## License & Attribution

- Licensed under the **[GNU Affero General Public License v3.0 or later (`AGPL-3.0-or-later`)](LICENSE)**.
- Based on **[MrSpy00/veilanon](https://github.com/MrSpy00/veilanon)** (`Copyright (C) 2026 aegisSoft`), modified and maintained by **LilDosto**.
- Distributed **"AS IS"**, without warranty of any kind. See [LICENSE](LICENSE) for full terms.
