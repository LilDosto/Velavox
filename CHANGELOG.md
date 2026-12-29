# Changelog

All notable changes to **Velavox** are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [1.4.6] - 2026-12-29

### Performance & Memory Optimization
- **Dramatic RAM Reduction:** Lowered Windows Task Manager Private Working Set from `233.4 MB` to **`168.5 MB`** (open/idle, `−27.8%`) and **`124.8 MB`** (system tray `LOW` mode, `−46.5%`), shrinking the Rust main process from `58.2 MB` to **`17.7 MB`**.
- **Lean Runtime & Caching:** Split `livekit-client` into a lazy bundle chunk (`~545 KB`), added a reference-counted `blob:` avatar/banner LRU cache, capped in-memory channel history to an 8-channel LRU, consolidated HTTP clients into a shared proxy-aware `reqwest::Client` pool, switched `sysinfo` polling to lightweight targeted refreshes, and tuned SQLite cache/mmap sizing with `PRAGMA shrink_memory`.

### Fixed & Stabilized
- **Watch Together (YouTube) Sync Engine:** Added remote echo suppression (`createRemoteSyncGuard`), isolated `BUFFERING (3)` states on both client and bridge (`watch-player.html`), introduced clock-skew-immune expected playback time (`playbackRate`-aware), smart drift thresholds (`< 1.5s` ignore, `>= 2.0s` + `3.5s` cooldown), monotonic sequence numbers with deterministic `(updatedAt, actorId)` tie-breaks, reconnect `wt:request_state`, and WebView2 tray `LOW`-mode protection during active co-viewing.

### Added
- **Smart AV1 + BPP Screen Share & Camera Engine:** Prioritized hardware `powerEfficient: true` verified `AV1 → VP9 → H.264 → VP8` codecs, added **Game / Smooth (`motion`)** and **Desktop / Crisp Text (`detail`)** content modes (`detail` preserves 1080p sharpness at 12–15 FPS on constrained links; `motion` scales cleanly to 720p30 / 540p24), added a `< 2.5 Mbps` weak-uplink protector (disables simulcast and `backupCodec`, camera `480p @ 20–24 FPS` floor with 20% upload headroom), and applied dynamic `x-google-start-bitrate` SDP (`3500–5000 kbps` fiber vs `800–1200 kbps` weak link).

## [1.4.5] - 2026-12-25

### Security
- **Watch Together SSRF Hardening:** `validate_watch_url` now fails closed on DNS lookup errors and re-validates resolved `yt-dlp` stream and audio URLs against loopback/private IP ranges.
- **Activity Badge RPC Sync:** Migrated activity badge counter updates to the server-side `sync_own_activity_badges` RPC (with graceful `404` fallback for older deployments).
- **Windows Log Folder Opener:** Removed the unescaped PowerShell fallback from `open_log_folder` in favor of native `explorer.exe` and the Tauri opener.

## [1.4.4] - 2026-12-24

### Added & Changed
- **Automatic High-Clarity Webcam:** Added GPU-accelerated SVC / tight simulcast webcam quality profiles.
- **Expanded Screen Sharing:** Added Ultra profiles up to 12 Mbps / 60 FPS, optional simulcast, and viewer-side adaptive/manual quality selection.
- **WebView2 GPU Flags & Diagnostics:** Enabled hardware video encode/decode flags and incoming stream `decoderImplementation` diagnostics.

## [1.4.3] - 2026-12-24

### Added & Fixed
- **Unthrottled Game Screen Share:** Added WebView2 background/occlusion anti-throttling flags, screen share codec selector, live encoder/ICE diagnostics, and local preview toggle.
- **UI & Privacy Controls:** Fixed fullscreen Soundboard overlay layering, restored right-click/paste context menus in editable inputs, and added one-click **Clear All Game & Music Activity History**.

## [1.4.2] - 2026-12-23

### Changed
- Refreshed Velavox app icon, NSIS installer visuals, titlebar typography, and switched the default theme to Royal Indigo.

## [1.4.1] - 2026-12-23

### Fixed
- Aligned community banner cropping ratios and repaired Back 4 Blood cover backfill.

## [1.4.0] - 2026-12-23

### Security & Performance
- Rolled up Phase 1–4 security hardening (Double Ratchet v3 AAD/downgrade lock, MLS downgrade guard, DPAPI vault migration, IPC/path allowlists, SSRF DNS pinning), Tokio lock/SQLite `v29` optimizations, LiveKit lifecycle cleanup, and stale voice presence reconciliation.

## [1.3.1] - 2026-12-22

### Changed
- Enlarged and refined the Windows taskbar and system tray icon set for improved visibility on dark taskbars.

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
