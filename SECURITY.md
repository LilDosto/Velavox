# Security Policy

## Supported Versions

Security fixes are delivered for the latest release line:

| Version | Supported |
| :--- | :--- |
| `1.5.x` | Yes |
| `< 1.5.0` | No (please upgrade to the latest release) |

## Reporting a Vulnerability

Please **do not** report security vulnerabilities through public GitHub Issues, discussions, or pull requests.

Instead, report vulnerabilities privately through GitHub's built-in **Private Vulnerability Reporting**:

- **[Submit a Private Security Advisory](https://github.com/LilDosto/Velavox/security/advisories/new)**

When submitting a report, please include:

- Affected component (e.g., E2EE Double Ratchet/MLS, local SQLite vault, Tauri IPC/CSP, media/LiveKit, file handling, or updater).
- Clear reproduction steps or a minimal proof of concept.
- Potential impact and any suggested remediation.

### Response Process

1. Reports are acknowledged via the GitHub Security Advisory thread.
2. Confirmed issues are triaged by severity and patched privately before coordinated disclosure.
3. Once a fix is released, the advisory is published with credit if desired.

## Verifying Official Releases

Official Windows installers published on [GitHub Releases](https://github.com/LilDosto/Velavox/releases) are accompanied by `SHA256SUMS.txt` and a Minisign `.sig` signature. Always verify the installer checksum before execution:

```powershell
Get-FileHash -Algorithm SHA256 .\Velavox_1.5.6_x64-setup.exe
```

## E2EE Threat Model Summary

Velavox enforces a strict Rust/UI boundary where private keys remain in Rust and OS-protected key storage—never exposed to JavaScript or the DOM:

- **Protected client-side (E2EE / local only):** 1:1 DM bodies (`X25519 + HKDF-SHA256 + AES-256-GCM`, Double Ratchet v3 with AAD binding and downgrade lock), server channel bodies (`OpenMLS 0.8`, RFC 9420), file attachments and filenames (`ChaCha20-Poly1305`, ≤ 25 MB, owner/channel-scoped Storage RLS), local SQLite vault (`Argon2id + AES-256-GCM` + Windows DPAPI / OS Keychain), and real-time media streams (LiveKit E2EE / WebRTC SFrame with server-derived room tokens).
- **Visible metadata (routing / authorization):** Channel IDs, space IDs, sender IDs, message timestamps, and optional user-controlled activity badges (opt-out toggle + one-click permanent history wipe).
- **Out of scope:** Compromised endpoint operating systems, malware running with user privileges, or screenshots/recordings taken by authorized room participants.

## Non-Security Bugs

For regular bugs, crashes, or feature requests, please use [GitHub Issues](https://github.com/LilDosto/Velavox/issues).
