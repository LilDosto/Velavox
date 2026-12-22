# Changelog

All notable changes to **Velavox** are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [1.3.0] - 2026-12-22

### Added
- **Velavox Brand Identity & Emblem:** Introduced the Velavox name, minimalist vector emblem, full native Windows taskbar/tray/store icon set, and matching NSIS installer artwork.
- **Seamless Legacy Migration:** Windows NSIS installer silently migrates existing installations (cleaning up legacy application folders, shortcuts, and autostart paths) while preserving all user data, encrypted SQLite databases, sessions, and E2EE keys.
- **Reproducible Binary Path Privacy:** Added build-time path remapping and release-only environment isolation so local developer paths are never embedded in release binaries.
- **Repository Standards:** Added `SECURITY.md`, `CHANGELOG.md`, and structured GitHub Issue templates.

### Fixed
- **Message Composer Height Reset:** Fixed `MessageInput.svelte` staying expanded after sending or clearing multi-line messages; added reactive height synchronization, `min(40vh, 320px)` scrollable cap, and bottom-aligned composer controls.
- **Operational Privacy Hardening:** Removed hardcoded deployment details from release scripts in favor of environment variables and untracked local overrides.

## [1.2.18] - 2026-12-22

### Fixed
- Added Epic Games Launcher v2 (`installations.jsonl`) and Windows Uninstall registry fallback for game activity detection, including anti-cheat protected executables and title normalization.

## [1.2.14] - 2026-12-17

### Changed & Fixed
- Isolated 1:1 direct call architecture from server voice channels to prevent mode collisions and premature joins.
- Hardened DM E2EE reconciliation, friendship/DM RLS policies, wake-from-sleep realtime recovery, and microphone fallback handling.
- Fixed DM call participant background flicker and high-FPS screen sharing encoding/viewer subscription behavior.
- Added masonry layout for GIF picker, faster voice join audio cues, and persistent music listening history.

## [1.2.8] - 2026-12-15

### Added
- Minimalist flat-vector 5–100h game and music activity badges with category-specific hover totals and account-level visibility privacy toggles.

## [1.2.0] - 2026-12-13

### Added & Fixed
- Comprehensive security, performance, concurrency, and stability hardening pass across Rust backend, SQLite indexing, E2EE pending queues, SSRF/path-traversal defenses, and desktop notifications.

## [1.0.0] - 2026-12-01

### Added
- Initial release line with Double Ratchet 1:1 E2EE, OpenMLS (RFC 9420) server channels, WebRTC SFrame voice/video, Watch Together, 10 themes, global keybinds, and encrypted local SQLite vault.
