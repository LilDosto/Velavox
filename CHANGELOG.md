# Changelog

All notable changes to **Velavox** are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [1.5.7] - 2026-12-30

### Fixed
- **Ses Kanalı Geçişi Sonrası Ekran Paylaşımının Kendi Kendine Kapanması Düzeltildi:** `switchVoiceChannel` sırasında eski kanalın gecikmeli `leave_voice_channel` çağrısının yeni oturumun `voice_session_active` bayrağını `false` yapması ve Rust watchdog'un (`VOICE_INACTIVE_GRACE = 2s`) yeni yayını 2–3 saniyede kapatması yarış hatası giderildi; watchdog ve video thread durdurma nedenleri detaylı loglandı.

## [1.5.6] - 2026-12-30

### Fixed
- **3 Katmanlı Ekran Paylaşımı Durdurma Garantisi:** Rust gönderen tarafında `stop_active_share_inner` artık `watchdog` abort + `Arc<Room>` serbest bırakma sonrası tüm yayınlanan track'leri (`screen`, `screen-low`, `screen-audio`) paralel `<= 1s` `unpublish_track` edip ardından `3.5s` timeout ile `room.close()` çağırıyor ve `Room` handle'ını kesin drop ediyor.
- **Anlık Veri Kanalı & İzleyici Temizliği:** `stopScreenShare()` ana oda üzerinden güvenilir `screen_stopped` sinyali yayınlayıp `stopShare()` hatasında/zaman aşımında 1 kez yeniden deniyor; izleyiciler `TrackUnpublished` / `TrackUnsubscribed` / `ParticipantDisconnected` / `screen_stopped` geldiğinde `videoTrackHandoff` gecikmesini bypass ederek anında `detach()` + `videoEl.srcObject = null` yapıyor ve yalnız-ses/hayalet `screen:<userId>` tile oluşumu engelleniyor.

## [1.5.5] - 2026-12-30

### Fixed
- **Ekran Paylaşımı Başlatma & SDP Düzeltmesi:** `webrtc-sys` Constrained Baseline SDP (`42e01f`) ile çakışan H.264 High Profile (`100`) zorlaması ve `SetInputType` sonrası MFT `ICodecAPI` tekrar yazımı kaldırıldı; `TrackSubscribed` içindeki `this.` çağrı hatası giderildi ve izleyici yükleme perdesine `2.5 sn` failsafe eklendi.
- **Kilitlenmeyen Kapatma & Önizleme Yarış Koruması:** `LIFECYCLE_LOCK` içindeki yakalama/bağlantı/yayın adımları `CANCEL_NOTIFY` + timeout ile iptal edilebilir yapıldı, `stopScreenShare()` anında iyimser UI temizliğine alındı; geç gelen Faz 2 önizleme IPC'lerinin aktif yayınla WGC çakışması ve WASAPI Process Loopback başlatma regresyonu giderildi.

## [1.5.4] - 2026-12-29

### Improved
- **Rust Native Ekran Paylaşımı Motoru (Faz 1–2):** Yalnızca bitrate yöneten `NativeBitrateController` (2.5 sn başlangıç koruması + asimetrik histerezis, başlangıç çözünürlük/FPS kırpma yok), çapraz GPU MFT sertleştirmesi (async MFT müzakeresi, post-negotiation `ICodecAPI`, `MF_E_TRANSFORM_STREAM_CHANGE`, tek-thread TDR kurtarma ve CPU staging'li Windows Inbox Software H.264 son çare yedeği), WASAPI `WAVEFORMATEXTENSIBLE` `SubFormat` (`i16`/`i24`/`i32`/`f32`) + sürekli-fazlı `44.1/48/96 kHz` resampler + normalize 5.1/7.1 downmix + gerçek fade-out + cihaz kopma kurtarması (`AUDCLNT_E_DEVICE_INVALIDATED`), `FramePacer` + monotonik PTS, SDR'ye dokunmayan HDR koruması, UWP `CoreWindow` ses PID çözümlemesi, UAC pencere uyarısı ve küçültülmüş pencere zarif duraklatma (`pausedMinimized`).
- **Webcam, Sıfır-Flaş Geçişler, Performans & UX (Faz 3–4):** `mediaStatsStore` izolasyonuyla 2 sn'lik kök store render fırtınasının giderilmesi, `dynacast` korumalı 4.5 sn kamera stall bekçisi + çıplak `{ video: true }` ve debounced `mute`/uyku-uyanma kurtarması, tek kalıcı keyed DOM ağaçları + ertelenmiş detach (`videoTrackHandoff`) ile sıfır-flaş görünüm/PiP geçişleri, `nativeShareStarting` keyframe kuyruklaması + `[200, 700, 1500, 3000] ms` başlangıç IDR + `hasFirstFrame` korumasıyla hızlı TTFF, iki aşamalı anında açılan ekran seçici (aktif sekme öncelikli küçük resimler), merkezi Türkçe `humanizeMediaError` katmanı ve `ConnectionStatsPopover` yerel Rust + delta paket kaybı istatistikleri.

## [1.5.3] - 2026-12-29

### Fixed
- **Screen Share Reliability & Shutdown Overhaul (K1–K7, Y1–Y8, O1–O5):** Prioritized timeout-bounded `room.close()` on share shutdown, eliminated the `NativeAudioSource(..., 0)` audio lock/deadlock, moved COM/MFT initialization and teardown onto a single thread, guarded `start_share` with pre-HTTP `SHARE_GEN`, added a 3-layer Fail-Safe Watchdog (`voice_session_active` + `owner_seen`), synchronized live popover settings (`reconfiguring` + coalescing), preserved true `Kaynak` resolution/FPS, and restored PiP `screen-low` layer support.
- **Camera Pipeline Reliability & Black Screen Fixes (K1–K6, Y1–Y5, O1–O4):** Disabled AV1 in E2EE rooms in favor of `VP9 HW → H.264 HW → VP8` (matching `livekit-client` `FrameCryptor` support), added `isCameraBusy` + `cameraGen` serialization and true `unpublishTrack` shutdown (removing the zombie muted publication trap), removed the invalid `'default'` `videoinput` constraint, fixed Settings camera preview hardware lock (`NotReadableError`), upgraded `ParticipantTile` with `mediaStreamTrack.id`-keyed re-attach, muted autoplay, and `opacity`-based `adaptiveStream` layout preservation, added single-attempt unexpected `onended` recovery, and added a 20 s cooldown to `EncryptionError` key refresh.

## [1.5.2] - 2026-12-29

### Fixed
- **Selected Screen Share Resolution & FPS Enforcement:** Removed startup clamping driven by untrusted audio-only WebRTC `availableOutgoingBitrate` estimates in `startScreenShare` / `compute_native_encode_plan` and eliminated WGC downscale-reopen in `open_capture_and_plan`, so `Kaynak` (native 1440p/4K), `1080p`, and `60 FPS` always start at the exact user-selected resolution and frame rate instead of silently dropping to `1280×720 @ 30 FPS`.
- **Explicit `"source"` Preset Forwarding:** Added `resolutionPreset` to `ScreenShareOptions` and `ScreenSharePickerModal` so choosing `Kaynak` never falls back to stale `localStorage` resolution presets.

## [1.5.1] - 2026-12-29

### Fixed
- **Screen Share Black Screen & E2EE Sync:** Switched E2EE-room hardware encoder selection to `H.264 HW → VP9 HW` (avoiding `livekit-client` JS E2EE worker's AV1 rejection), synchronized Rust `FrameCryptor` `key_index` using `mls_epoch % 16` across all published tracks and live epoch rotations (verified byte-for-byte against `livekit-client` WebCrypto HKDF via automated unit test), removed pipelined async MFT wait stalls, added startup (`0.5s` / `1.5s` / `3.0s`), periodic (`2s`), and viewer-requested forced IDR keyframes (including static desktops), and added live MFT rebuild on window resize.
- **Ghost `screen:<userId>` Session Cleanup:** Added serialized lifecycle locking (`LIFECYCLE_LOCK`, `SHARE_GEN`, lock-free `ACTIVE_STOP_FLAG`) with guaranteed `room.close().await` on every error/cancel/close path, unconditional `nativeMediaApi.stopShare()` on voice leave/switch/disconnect/restart, `native-media:stopped` / `native-media:error` UI sync events, and tray quit / `RunEvent::Exit` teardown.
- **True `"source"` Native Resolution:** Removed the silent `1920×1080` clamp for `Kaynak` captures so native `1440p` / `4K` monitors and windows keep their real resolution (with up to `14–18 Mbps` bitrate headroom on healthy uplinks).

### Improved
- **Simplified Picker Modal & Live Quality Popover:** Streamlined `ScreenSharePickerModal` and `ScreenShareQualityPopover` to `Çözünürlük`, `30 / 60 FPS`, and a single `Sesi Paylaş` toggle (window → app-only WASAPI Process Loopback, monitor → system audio excluding Velavox), showing native pixel hints on `Kaynak`.
- **Live Native Settings Update:** Added `native_media_update_share_settings` so changing resolution, FPS, or toggling audio from the popover updates the active Rust stream live (audio toggles without dropping video).

## [1.5.0] - 2026-12-29

### Added
- **Native Rust Screen Share & Media Engine:** Completely replaced `getDisplayMedia()` and the `http://tauri.localhost` system picker with a direct **Windows Graphics Capture (WGC)** + DXGI + zero-CPU-copy **GPU D3D11 BT.709 `BGRA→NV12`** pipeline (with `IsBorderRequired(false)` to hide the yellow Windows capture border).
- **Custom Velavox Screen & Window Picker Modal:** Live thumbnail cards with cloaked/ghost UWP/shell/self-window filtering, unified Resolution / FPS / **Game (`motion`)**–**Desktop (`detail`)** / Codec / Audio selection, and immediate `release_preview_resources` + `IDXGIDevice3::Trim()` cleanup on close.
- **Per-Application Audio Isolation (WASAPI Process Loopback):** Window shares isolate the target process tree (`INCLUDE_TARGET_PROCESS_TREE`), while full-screen shares capture system audio excluding Velavox itself (`EXCLUDE_TARGET_PROCESS_TREE`) as `48 kHz` stereo PCM — zero voice-chat echo.
- **Hardware Media Foundation MFT + Rust LiveKit `PreEncoded` + `HKDF` SFrame E2EE:** Vendor-matched hardware `AV1 HW → VP9 HW → H.264 HW` (`zero_copy_d3d11`, `B-frame = 0`, instant forced IDR), publish-only `screen:<userId>` companion publisher, track-level self-unsubscribe, full UI merging (hidden from participant counts, speaking rings, and join/leave SFX; owner stream volume slider controls companion audio), and live mid-share `mls_epoch` key rotation.
- **100% Automatic Viewer Adaptation & Low Latency:** Removed manual viewer quality selectors; added asymmetric subscriber hysteresis (`0 ms` step-down / `10 s` clean dwell step-up), video-only `0.10 s` `playoutDelayHint`, and an on-demand GPU `NV12→NV12` `screen-low` (`720p30` / `480p30`) secondary spatial layer with make-before-break switching.

### Performance & Benchmarks (Intel Arc B580, `--release`, `1920×1080 @ 60`)
- **AV1 HW:** `avg 10.09 ms`, `p50 9.56 ms`, `p95 13.20 ms`, `max 16.02 ms`, `first_idr 16.02 ms`, `5.4 KB/frame` (`zero_copy_d3d11=true`).
- **H.264 HW:** `avg 23.15 ms`, `p50 20.25 ms`, `p95 37.35 ms`, `max 53.84 ms`, `first_idr 10.49 ms`, `6.4 KB/frame` (`zero_copy_d3d11=true`).

### Build & Security
- Enabled MSVC `+crt-static` in CI (`rust-tests`) and clean release wrapper, plus `/DNDEBUG /d1trimfile:` C/C++ path trimming to eliminate UTF-16 `cxx-1.0.206/src/cxx.cc` assert paths from release binaries (`0` path/secret leaks).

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
