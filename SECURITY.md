# Security Policy

## Supported Versions

Security fixes are delivered for the latest release line:

| Version | Supported |
| :--- | :--- |
| `1.3.x` | Yes |
| `< 1.3.0` | No (please upgrade to the latest release) |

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

Official Windows installers published on [GitHub Releases](https://github.com/LilDosto/Velavox/releases) are accompanied by `SHA256SUMS.txt`. Always verify the installer checksum before execution:

```powershell
Get-FileHash -Algorithm SHA256 .\Velavox_1.3.0_x64-setup.exe
```

## Non-Security Bugs

For regular bugs, crashes, or feature requests, please use [GitHub Issues](https://github.com/LilDosto/Velavox/issues).
