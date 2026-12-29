//! veilanon — Privacy-first, open-source desktop communication platform
//! Copyright © 2026 aegisSoft — https://www.aegissoft.com.tr/
//! AGPL-3.0 License — https://github.com/MrSpy00/veilanon
//!
//! Security boundary: ALL cryptographic operations, key management,
//! local encrypted storage, and sensitive network logic MUST remain
//! in this Rust core. The UI (WebView) ONLY communicates via narrow,
//! schema-validated IPC commands.

mod commands;
mod config;
mod crypto;
mod db;
mod error;
mod models;
pub mod native_media;
mod network;
mod secrets;
mod state;

use commands::{activity, activity_history, auth, bots, embeds, link_security, youtube, saved_accounts, soundboard, watch, crypto as crypto_cmd, files, gifs, logging, media, media_cards, messages, mls, native_media as native_media_cmd, notifications, privacy_tools, settings, social, spaces, translate};
use state::AppState;
use tauri::{Emitter, Manager};
use tracing::info;
use tracing_subscriber::prelude::*;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    std::panic::set_hook(Box::new(|info| {
        use std::io::Write;
        let dir = std::env::var("APPDATA").unwrap_or_else(|_| ".".into());
        let path = std::path::Path::new(&dir).join("com.ldchat.desktop").join("crash.log");
        if let Some(parent) = path.parent() { let _ = std::fs::create_dir_all(parent); }
        if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(file, "\n=== {} ===", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0));
            let _ = writeln!(file, "thread={:?} location={:?}\n{}", std::thread::current().name(), info.location(), info);
            let _ = writeln!(file, "{}", std::backtrace::Backtrace::force_capture());
            let _ = file.flush();
        }
    }));
    // Load .env from multiple candidate locations.
    // Values are consumed by std::env::var readers; nothing is logged.
    dotenvy::dotenv().ok();
    dotenvy::from_path(std::path::Path::new("..").join(".env")).ok();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            dotenvy::from_path(parent.join(".env")).ok();
        }
    }

    init_logging();

    tauri::Builder::default()
        // â”€â”€ Plugins â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_process::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            Some(vec![]),
        ))
        .plugin(tauri_plugin_deep_link::init())
        // Tek örnek: ikinci bir başlatmada (örn. `ldchat://` deep link) yeni
        // pencere açılmaz; pencere öne getirilir ve URL mevcut örneğe iletilir.
        .plugin(tauri_plugin_single_instance::init(|app, argv, _cwd| {
            crate::commands::notifications::set_window_visible(true);
            crate::commands::notifications::set_window_focused(app, true);
            if let Some(window) = app.get_webview_window("main") {
                crate::set_webview_memory_level(&window, false);
                let _ = window.show();
                let _ = window.unminimize();
                let _ = window.set_focus();
            }
            let app_clone = app.clone();
            tauri::async_runtime::spawn(async move {
                if let Some(target) =
                    crate::commands::notifications::take_last_notification_target().await
                {
                    let _ = app_clone.emit("veilanon:navigate-notification", target);
                }
            });
            for arg in argv {
                if arg.starts_with("ldchat://") || arg.starts_with("veilanon://") || arg.contains("veilanon.com") {
                    let _ = app.emit("deep-link://new-url", vec![arg.clone()]);
                    let _ = app.emit("plugin:deep-link|new-url", vec![arg]);
                    break;
                }
            }
        }))
        // â”€â”€ Application State â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€
        .setup(|app| {
            let app_state = AppState::new(app.handle().clone())?;
            app.manage(app_state);
            crate::commands::notifications::setup_notification_handlers(app);
            crate::commands::activity::spawn_activity_watcher(app.handle().clone());
            crate::commands::settings::sync_windows_autostart_path();
            info!("Velavox setup complete");

            // `register_all` Windows registry + Linux xdg-mime üzerinde
            // `ldchat://`'yu OS handler olarak kaydeder; sadece `init()` yetmez.
            #[cfg(any(windows, target_os = "linux"))]
            {
                use tauri_plugin_deep_link::DeepLinkExt;
                if let Err(e) = app.deep_link().register_all() {
                    tracing::warn!(
                        "LD Chat: failed to register ldchat:// scheme at runtime: {e}"
                    );
                } else {
                    info!("ldchat:// scheme registered for current user");
                }
            }

            // Şifreli secrets store (OS keychain korumalı) + bir kerelik .env migration'ı.
            let data_dir = app
                .path()
                .app_data_dir()
                .unwrap_or_else(|_| std::path::PathBuf::from("."));
            secrets::init(&data_dir);

            // İlk örnek bir deep link URL'siyle başlatıldıysa (Windows/Linux'ta
            // CLI argümanı olarak gelir) arayüze ilet — frontend onOpenUrl ile
            // yakalar. Kısa gecikme, WebView dinleyicisinin hazır olmasını
            // garanti eder (event kaçarsa kullanıcı bağlantıyı yine de kopyalar).
            let mut first_url: Option<String> = None;
            for arg in std::env::args().skip(1) {
                if arg.starts_with("ldchat://") || arg.starts_with("veilanon://") || arg.contains("veilanon.com") {
                    first_url = Some(arg);
                    break;
                }
            }
            if let Some(url) = first_url {
                let handle = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_millis(600)).await;
                    let _ = handle.emit("deep-link://new-url", vec![url.clone()]);
                    let _ = handle.emit("plugin:deep-link|new-url", vec![url]);
                });
            }

            // WebView2 media permissions (Windows): auto-allow microphone,
            // camera and screen capture so the WebView2 permission dialog never
            // appears — the app owns these choices via its settings UI.
            #[cfg(windows)]
            {
                if let Some(window) = app.get_webview_window("main") {
                    use webview2_com::Microsoft::Web::WebView2::Win32::{
                        COREWEBVIEW2_PERMISSION_KIND, COREWEBVIEW2_PERMISSION_KIND_CAMERA,
                        COREWEBVIEW2_PERMISSION_KIND_MICROPHONE,
                        COREWEBVIEW2_PERMISSION_STATE_ALLOW, COREWEBVIEW2_PERMISSION_STATE_DENY,
                        ICoreWebView2SetPermissionStateCompletedHandler, ICoreWebView2Profile6,
                        ICoreWebView2_13,
                    };
                    use webview2_com::PermissionRequestedEventHandler;
                    use windows_core::Interface;

                    // webview2-com-sys 0.38.2, ekran yakalama sabitlerini henüz
                    // üretmez (SDK 1.0.2792+); resmi CoreWebView2PermissionKind
                    // numaraları kullanılır: 15=SCREEN_CAPTURE, 16=WITH_AUDIO,
                    // 17=WITHOUT_AUDIO. Yeni SDK'larla eşleşir.
                    const COREWEBVIEW2_PERMISSION_KIND_SCREEN_CAPTURE: COREWEBVIEW2_PERMISSION_KIND =
                        COREWEBVIEW2_PERMISSION_KIND(15);
                    const COREWEBVIEW2_PERMISSION_KIND_SCREEN_CAPTURE_WITH_AUDIO: COREWEBVIEW2_PERMISSION_KIND =
                        COREWEBVIEW2_PERMISSION_KIND(16);
                    const COREWEBVIEW2_PERMISSION_KIND_SCREEN_CAPTURE_WITHOUT_AUDIO: COREWEBVIEW2_PERMISSION_KIND =
                        COREWEBVIEW2_PERMISSION_KIND(17);

                    let _ = window.with_webview(move |webview| {
                        let controller = webview.controller();
                        unsafe {
                            if let Ok(core) = controller.CoreWebView2() {
                                // Tarayıcı otomatik doldurma ("kaydedilmiş bilgiler")
                                // ve parola kaydı asla gösterilmez — uygulama kendi
                                // kimlik akışını kullanır.
                                if let Ok(core13) = core.cast::<ICoreWebView2_13>() {
                                    if let Ok(profile) = core13.Profile() {
                                        if let Ok(p6) = profile.cast::<ICoreWebView2Profile6>() {
                                            p6.SetIsGeneralAutofillEnabled(false).ok();
                                            p6.SetIsPasswordAutosaveEnabled(false).ok();
                                        }
                                        // İzinler yalnızca güvenilir uygulama orijinleri için önceden tanımlanır.
                                        if let Ok(p7) =
                                            profile.cast::<webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Profile7>()
                                        {
                                            #[cfg(debug_assertions)]
                                            let pregrant_origins = [
                                                "http://localhost:1420",
                                                "http://tauri.localhost",
                                                "https://tauri.localhost",
                                            ];
                                            #[cfg(not(debug_assertions))]
                                            let pregrant_origins = [
                                                "http://tauri.localhost",
                                                "https://tauri.localhost",
                                            ];
                                            for origin in pregrant_origins {
                                                let _ = p7.SetPermissionState(
                                                    COREWEBVIEW2_PERMISSION_KIND_MICROPHONE,
                                                    &windows_core::HSTRING::from(origin),
                                                    COREWEBVIEW2_PERMISSION_STATE_ALLOW,
                                                    None::<&ICoreWebView2SetPermissionStateCompletedHandler>,
                                                );
                                                let _ = p7.SetPermissionState(
                                                    COREWEBVIEW2_PERMISSION_KIND_CAMERA,
                                                    &windows_core::HSTRING::from(origin),
                                                    COREWEBVIEW2_PERMISSION_STATE_ALLOW,
                                                    None::<&ICoreWebView2SetPermissionStateCompletedHandler>,
                                                );
                                            }
                                        }
                                    }
                                }
                                let handler = PermissionRequestedEventHandler::create(Box::new(
                                    |_, args| {
                                        let Some(args) = args else { return Ok(()) };
                                        let mut kind = COREWEBVIEW2_PERMISSION_KIND::default();
                                        args.PermissionKind(&mut kind)?;
                                        let is_media = kind == COREWEBVIEW2_PERMISSION_KIND_MICROPHONE
                                            || kind == COREWEBVIEW2_PERMISSION_KIND_CAMERA
                                            || kind == COREWEBVIEW2_PERMISSION_KIND_SCREEN_CAPTURE
                                            || kind == COREWEBVIEW2_PERMISSION_KIND_SCREEN_CAPTURE_WITH_AUDIO
                                            || kind == COREWEBVIEW2_PERMISSION_KIND_SCREEN_CAPTURE_WITHOUT_AUDIO;
                                        if !is_media {
                                            return Ok(());
                                        }
                                        let mut uri_ptr = windows_core::PWSTR::null();
                                        args.Uri(&mut uri_ptr)?;
                                        let uri_str = if !uri_ptr.is_null() {
                                            let s = uri_ptr.to_string().unwrap_or_default();
                                            windows::Win32::System::Com::CoTaskMemFree(Some(
                                                uri_ptr.0 as *const core::ffi::c_void,
                                            ));
                                            s
                                        } else {
                                            String::new()
                                        };
                                        if is_trusted_webview_origin(&uri_str) {
                                            args.SetState(COREWEBVIEW2_PERMISSION_STATE_ALLOW)?;
                                        } else {
                                            args.SetState(COREWEBVIEW2_PERMISSION_STATE_DENY)?;
                                        }
                                        Ok(())
                                    },
                                ));
                                let mut token: i64 = 0;
                                let _ = core.add_PermissionRequested(&handler, &mut token);
                            }
                        }
                    });
                }
            }

            // Background tasks: offline-queue flush, expired-message purge and
            // realtime connection. Setup is synchronous: tokio::spawn panics
            // here ("no reactor"); tauri::async_runtime::spawn runs on Tauri's
            // own Tokio runtime.
            let flush_handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                let mut interval = tokio::time::interval(std::time::Duration::from_secs(20));
                loop {
                    interval.tick().await;
                    let Some(state) = flush_handle.try_state::<AppState>() else {
                        continue;
                    };
                    let Some((device_id, sender_id)) = ({
                        let identity = state.get_or_restore_identity().await;
                        identity.as_ref().map(|i| (i.device_id, i.id))
                    }) else {
                        continue;
                    };
                    let _ = crate::network::NetworkManager::flush_offline_queue_locked(
                        &state, device_id, sender_id,
                    )
                    .await;
                    messages::flush_pending_dm_messages(&state).await;
                    messages::flush_pending_mls_messages(&state).await;
                }
            });

            let rt_handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                let Some(state) = rt_handle.try_state::<AppState>() else {
                    return;
                };
                let realtime = state.network.read().await.realtime.clone();
                let _ = realtime.run(rt_handle).await;
            });

            // Token refresh loop: wake every 60 s and check wall-clock elapsed time
            // + JWT expiry so Windows sleep/hibernate jumps never leave an expired token.
            let refresh_handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                let mut interval = tokio::time::interval(std::time::Duration::from_secs(60));
                interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                let mut last_refresh = chrono::Utc::now();
                let mut maintenance_ticks: u32 = 0;
                loop {
                    interval.tick().await;
                    let Some(state) = refresh_handle.try_state::<AppState>() else {
                        continue;
                    };
                    maintenance_ticks = maintenance_ticks.wrapping_add(1);
                    if maintenance_ticks % 10 == 0 {
                        let db = state.db.clone();
                        tauri::async_runtime::spawn_blocking(move || {
                            if let Ok(guard) = db.try_read() {
                                guard.trim_memory();
                            }
                        });
                    }
                    if state.supabase_refresh_token.read().await.is_none() {
                        continue;
                    }
                    let token = state.network.read().await.api.current_access_token();
                    let elapsed_secs = (chrono::Utc::now() - last_refresh).num_seconds();
                    let token_expiring = token
                        .as_deref()
                        .map(|jwt| crate::network::realtime::jwt_is_expired_or_expiring(jwt, 300))
                        .unwrap_or(true);
                    if elapsed_secs < 45 * 60 && !token_expiring {
                        continue;
                    }
                    // Process-wide single-flight: never race a 401-driven refresh
                    // for the same one-time refresh token.
                    let refreshed = tokio::time::timeout(
                        std::time::Duration::from_secs(15),
                        crate::commands::auth::force_refresh_supabase_session(&state),
                    )
                    .await
                    .unwrap_or(false);
                    if refreshed {
                        last_refresh = chrono::Utc::now();
                    }
                }
            });

            // ── Presence Heartbeat — Rust-owned 30s presence keepalive ────
            // Runs inside Rust regardless of window visibility / WebView2
            // throttling so tray-minimized users stay online and synced.
            let presence_handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                let mut interval = tokio::time::interval(std::time::Duration::from_secs(30));
                interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                loop {
                    interval.tick().await;
                    let Some(state) = presence_handle.try_state::<AppState>() else { continue };
                    if state.get_or_restore_identity().await.is_none() {
                        continue;
                    }
                    let status = state.current_presence.read().await.clone();
                    if status != "invisible" && status != "offline" {
                        let _ = crate::commands::social::broadcast_presence_inner(&state, &status, false).await;
                    }
                }
            });

            // â”€â”€ System Tray Icon Setup (Tauri v2) â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€
            use tauri::menu::{MenuBuilder, MenuItemBuilder, PredefinedMenuItem};
            use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};

            let show_item = MenuItemBuilder::with_id("show", "Velavox'u Aç").build(app)?;
            let sep1 = PredefinedMenuItem::separator(app)?;
            let status_online = MenuItemBuilder::with_id("status_online", "Çevrimiçi").build(app)?;
            let status_away = MenuItemBuilder::with_id("status_away", "Boşta").build(app)?;
            let status_dnd = MenuItemBuilder::with_id("status_dnd", "Rahatsız Etmeyin").build(app)?;
            let status_invisible = MenuItemBuilder::with_id("status_invisible", "Görünmez").build(app)?;
            let sep2 = PredefinedMenuItem::separator(app)?;
            let mute_item = MenuItemBuilder::with_id("toggle_mute", "Mikrofonu Sustur / Aç").build(app)?;
            let deafen_item = MenuItemBuilder::with_id("toggle_deafen", "Kulaklığı Kapat / Aç").build(app)?;
            let leave_voice_item = MenuItemBuilder::with_id("leave_voice", "Sesten Ayrıl").build(app)?;
            let settings_item = MenuItemBuilder::with_id("settings", "Ayarlar").build(app)?;
            let sep3 = PredefinedMenuItem::separator(app)?;
            let quit_item = MenuItemBuilder::with_id("quit", "Çıkış").build(app)?;

            let tray_menu = MenuBuilder::new(app)
                .item(&show_item)
                .item(&sep1)
                .item(&status_online)
                .item(&status_away)
                .item(&status_dnd)
                .item(&status_invisible)
                .item(&sep2)
                .item(&mute_item)
                .item(&deafen_item)
                .item(&leave_voice_item)
                .item(&settings_item)
                .item(&sep3)
                .item(&quit_item)
                .build()?;

            // Kapatma (X) uygulamayı sonlandırmaz: pencere tepsiye küçülür.
            // Gerçek çıkış yalnızca tepsi menüsündeki "Çıkış" ile olur.
            if let Some(main_window) = app.get_webview_window("main") {
                let window_for_close = main_window.clone();
                main_window.on_window_event(move |event| {
                    match event {
                        tauri::WindowEvent::CloseRequested { api, .. } => {
                            api.prevent_close();
                            crate::commands::notifications::set_window_visible(false);
                            let _ = window_for_close.hide();
                            if let Some(state) = window_for_close.app_handle().try_state::<AppState>() {
                                let voice_active = state.voice_session_active.load(std::sync::atomic::Ordering::Acquire);
                                let wt_active = state.watch_together_active.load(std::sync::atomic::Ordering::Acquire);
                                let share_active = crate::native_media::publisher::is_native_share_active_fast();
                                if crate::commands::media::should_enter_tray_low_memory(voice_active, wt_active, share_active) {
                                    crate::set_webview_memory_level(&window_for_close, true);
                                }
                                let db = state.db.clone();
                                tauri::async_runtime::spawn_blocking(move || {
                                    if let Ok(guard) = db.try_read() {
                                        guard.trim_memory();
                                    }
                                });
                            }
                            let _ = window_for_close.app_handle().emit("window:hidden-to-tray", ());
                        }
                        tauri::WindowEvent::Focused(focused) => {
                            crate::commands::notifications::set_window_focused(
                                window_for_close.app_handle(),
                                *focused,
                            );
                        }
                        _ => {}
                    }
                });
            }

            let app_icon = app
                .default_window_icon()
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("missing default window icon"))?;
            let _tray = TrayIconBuilder::with_id("main-tray")
                .icon(app_icon)
                .menu(&tray_menu)
                .show_menu_on_left_click(false)
                .tooltip("Velavox")
                .on_menu_event(|app, event| {
                    match event.id().as_ref() {
                        "show" => {
                            crate::commands::notifications::set_window_visible(true);
                            crate::commands::notifications::set_window_focused(app, true);
                            if let Some(window) = app.get_webview_window("main") {
                                crate::set_webview_memory_level(&window, false);
                                let _ = window.show();
                                let _ = window.unminimize();
                                let _ = window.set_focus();
                            }
                            let app_clone = app.clone();
                            tauri::async_runtime::spawn(async move {
                                if let Some(target) = crate::commands::notifications::take_last_notification_target().await {
                                    let _ = app_clone.emit("veilanon:navigate-notification", target);
                                }
                            });
                        }
                        "status_online" => {
                            let _ = app.emit("tray:set-presence", "online");
                        }
                        "status_away" => {
                            let _ = app.emit("tray:set-presence", "away");
                        }
                        "status_dnd" => {
                            let _ = app.emit("tray:set-presence", "dnd");
                        }
                        "status_invisible" => {
                            let _ = app.emit("tray:set-presence", "invisible");
                        }
                        "toggle_mute" => {
                            let _ = app.emit("tray:toggle-mute", ());
                        }
                        "toggle_deafen" => {
                            let _ = app.emit("tray:toggle-deafen", ());
                        }
                        "leave_voice" => {
                            let _ = app.emit("tray:leave-voice", ());
                            tauri::async_runtime::spawn(async {
                                crate::native_media::publisher::stop_native_share().await;
                            });
                        }
                        "settings" => {
                            if let Some(window) = app.get_webview_window("main") {
                                crate::set_webview_memory_level(&window, false);
                                let _ = window.show();
                                let _ = window.unminimize();
                                let _ = window.set_focus();
                            }
                            let _ = app.emit("tray:open-settings", "account");
                        }
                        "quit" => {
                            let _ = app.emit("tray:leave-voice", ());
                            let app_handle = app.clone();
                            tauri::async_runtime::spawn(async move {
                                if let Some(state) = app_handle.try_state::<AppState>() {
                                    let _ = tokio::time::timeout(
                                        std::time::Duration::from_secs(3),
                                        async {
                                            crate::native_media::publisher::stop_native_share().await;
                                            crate::commands::media::broadcast_voice_leave(&state).await;
                                            crate::commands::activity::flush_and_shutdown(&state).await;
                                            let _ = crate::commands::social::broadcast_presence_inner(
                                                &state,
                                                "offline",
                                                false,
                                            )
                                            .await;
                                        },
                                    )
                                    .await;
                                }
                                tokio::time::sleep(std::time::Duration::from_millis(120)).await;
                                app_handle.exit(0);
                            });
                        }
                        _ => {}
                    }
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        let app = tray.app_handle();
                        crate::commands::notifications::set_window_visible(true);
                        crate::commands::notifications::set_window_focused(app, true);
                        if let Some(window) = app.get_webview_window("main") {
                            crate::set_webview_memory_level(&window, false);
                            let is_visible = window.is_visible().unwrap_or(false);
                            let is_minimized = window.is_minimized().unwrap_or(false);
                            if !is_visible || is_minimized {
                                let _ = window.show();
                                let _ = window.unminimize();
                                let _ = window.set_focus();
                            } else {
                                let _ = window.set_focus();
                            }
                        }
                        let app_clone = app.clone();
                        tauri::async_runtime::spawn(async move {
                            if let Some(target) =
                                crate::commands::notifications::take_last_notification_target()
                                    .await
                            {
                                let _ = app_clone.emit("veilanon:navigate-notification", target);
                            }
                        });
                    }
                })
                .build(app)?;

            Ok(())
        })
        // ── IPC Commands (narrow surface — no raw key/plaintext exposure) ─────
        .invoke_handler(tauri::generate_handler![
            // Auth
            auth::create_identity,
            auth::login_with_credentials,
            auth::load_identity,
            auth::try_auto_unlock,
            auth::set_auto_unlock,
            auth::has_auto_unlock,
            auth::recover_identity,
            auth::get_identity_hint,
            auth::verify_passphrase,
            auth::sign_out,
            auth::get_recovery_code,
            auth::get_device_info,
            auth::list_sessions,
            auth::revoke_session,
            auth::update_profile,
            auth::check_username_available,
            auth::set_avatar,
            auth::set_banner,
            auth::get_avatar,
            auth::reset_identity,
            auth::resume_realtime_session,
            // Crypto
            crypto_cmd::fingerprint,
            // Messages
            messages::send_message,
            messages::load_messages,
            messages::sync_messages,
            messages::edit_message,
            messages::delete_message,
            messages::purge_channel_messages,
            messages::clear_channel_messages,
            messages::add_reaction,
            messages::remove_reaction,
            messages::pin_message,
            messages::unpin_message,
            messages::mark_as_read,
            messages::sync_read_states,
            messages::get_pinned_messages,
            messages::search_messages,
            // Notifications
            notifications::set_notification_ui_state,
            notifications::refresh_tray_badge,
            notifications::consume_last_notification_target,
            notifications::send_test_notification,
            // Media
            media::join_voice_channel,
            media::leave_voice_channel,
            media::set_voice_session_active,
            media::set_watch_together_active,
            media::get_livekit_token,
            media::set_audio_device,
            media::set_video_device,
            media::broadcast_voice_state,
            media::broadcast_call_signal,
            media::move_voice_member,
            media::moderate_voice_member,
            media::read_image_as_base64,
            // Native media (companion screen:<userId> discovery & preview)
            native_media_cmd::native_media_probe_capabilities,
            native_media_cmd::native_media_list_sources,
            native_media_cmd::native_media_release_preview_resources,
            native_media_cmd::native_media_start_share,
            native_media_cmd::native_media_stop_share,
            native_media_cmd::native_media_update_share_settings,
            native_media_cmd::native_media_request_keyframe,
            native_media_cmd::native_media_update_e2ee_key,
            native_media_cmd::native_media_get_share_status,
            native_media_cmd::native_media_set_secondary_layer,
            // Files
            files::upload_file,
            files::upload_bytes,
            files::download_file,
            files::get_file_data_url,
            // Settings
            settings::get_settings,
            settings::update_settings,
            bots::bot_api_request,
            settings::get_about_info,
            settings::get_startup_behavior,
            settings::set_startup_behavior,
            settings::export_data,
            settings::import_data,
            settings::clear_local_data,
            // Spaces
            spaces::spaces_list,
            spaces::spaces_create,
            spaces::spaces_update,
            spaces::spaces_transfer_ownership,
            spaces::spaces_set_banner,
            spaces::spaces_set_icon,
            spaces::spaces_set_custom_link,
            spaces::spaces_delete,
            spaces::spaces_leave,
            spaces::channels_list,
            spaces::channels_list_all_local,
            spaces::channels_create,
            spaces::channels_update,
            spaces::channels_reorder,
            spaces::channels_delete,
            spaces::roles_list,
            spaces::roles_create,
            spaces::roles_update,
            spaces::roles_delete,
            spaces::roles_reorder,
            spaces::space_banner,
            soundboard::soundboard_register_play,
            soundboard::soundboard_toggle_favorite,
            soundboard::fetch_myinstants,
            watch::resolve_watch_media,
            auth::banner_public_url,
            saved_accounts::list_saved_accounts,
            saved_accounts::login_with_saved_account,
            saved_accounts::remember_current_account,
            saved_accounts::forget_saved_account,
            spaces::channels_update_overrides,
            spaces::channels_get_overrides,
            spaces::invites_create,
            spaces::invites_list,
            spaces::invites_revoke,
            spaces::invites_redeem,
            spaces::members_list,
            spaces::members_list_local,
            spaces::roles_list_local,
            spaces::members_update,
            spaces::spaces_kick_member,
            spaces::spaces_ban_member,
            spaces::spaces_unban_member,
            spaces::spaces_timeout_member,
            spaces::spaces_bans_list,
            spaces::spaces_search_public,
            spaces::spaces_join_public,
            // Social
            social::friends_add,
            social::friends_accept,
            social::friends_reject,
            social::friends_cancel,
            social::friends_remove,
            social::friends_block,
            social::friends_unblock,
            social::friends_list,
            social::dm_open,
            social::dm_list,
            social::group_dm_create,
            social::channel_members_list,
            social::presence_update,
            social::typing_set,
            activity::get_local_activity,
            activity::get_local_activities,
            activity_history::record_game_activity,
            activity_history::record_track_activity,
            activity_history::get_activity_summary,
            activity_history::clear_all_activity_history,
            activity::get_activity_artwork,
            activity::broadcast_activity,
            activity::sync_activity_summary,
            social::get_user_profile,
            social::refresh_profile,
            social::resolve_username,
            social::get_mutual_spaces,
            social::get_mutual_friends,
            // Diagnostics
            logging::log_client_error,
            logging::get_diagnostics,
            logging::get_log_directory,
            logging::open_log_folder,
            // GIF search
            gifs::gif_search,
            gifs::gif_trending,
            // MLS group E2EE
            mls::mls_create_key_package,
            mls::mls_add_member,
            mls::mls_consume_welcome,
            mls::mls_call_key,
            mls::mls_publish_key_packages,
            mls::mls_sync_channel,
            mls::mls_sync_space,
            mls::mls_sync_all,
            mls::mls_channel_status,
            // Privacy Tools & Diagnostics
            privacy_tools::check_password_pwned,
            link_security::scan_link,
            embeds::resolve_embed,
            youtube::resolve_youtube_stream,
            link_security::scan_link_online,
            link_security::open_external_url,
            privacy_tools::scan_urlhaus,
            privacy_tools::fetch_link_preview,
            privacy_tools::probe_local_port,
            settings::check_legacy_msi_conflict,
            translate::translate_text,
            media_cards::fetch_media_card,
        ])
        .build(tauri::generate_context!())
        .expect("Velavox: fatal error while building application")
        .run(|_app, event| {
            if matches!(
                event,
                tauri::RunEvent::Exit | tauri::RunEvent::ExitRequested { .. }
            ) {
                tauri::async_runtime::block_on(async {
                    let _ = tokio::time::timeout(
                        std::time::Duration::from_secs(2),
                        crate::native_media::publisher::stop_native_share(),
                    )
                    .await;
                });
            }
        });
}

/// Hint WebView2 to release V8/Blink/GPU caches while hidden in the tray
/// (only when no voice/call/screen-share session is active). Never calls `TrySuspend()`.
#[cfg(windows)]
pub(crate) fn set_webview_memory_level(window: &tauri::WebviewWindow, low: bool) {
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW,
        COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL,
        ICoreWebView2_19,
    };
    use windows_core::Interface;

    let target = if low {
        COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW
    } else {
        COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL
    };
    let _ = window.with_webview(move |webview| unsafe {
        if let Ok(core) = webview.controller().CoreWebView2() {
            if let Ok(core19) = core.cast::<ICoreWebView2_19>() {
                let _ = core19.SetMemoryUsageTargetLevel(target);
            }
        }
    });
}

#[cfg(not(windows))]
pub(crate) fn set_webview_memory_level(_window: &tauri::WebviewWindow, _low: bool) {}

/// Strict origin check for WebView2 auto-granted media permissions.
/// Subframes (YouTube, Twitch, WatchTogether, etc.) are explicitly denied
/// camera, microphone, and desktop screen-capture access.
pub(crate) fn is_trusted_webview_origin(uri: &str) -> bool {
    let Ok(parsed) = url::Url::parse(uri.trim()) else {
        return false;
    };
    let scheme = parsed.scheme();
    let Some(host) = parsed.host_str() else {
        return false;
    };
    if host.eq_ignore_ascii_case("tauri.localhost")
        && (scheme == "http" || scheme == "https")
        && parsed.port().is_none()
    {
        return true;
    }
    #[cfg(debug_assertions)]
    if scheme == "http"
        && (host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1")
        && parsed.port() == Some(1420)
    {
        return true;
    }
    false
}

/// Initialize tracing: console output plus a rolling daily file log in the
/// app data directory. No PII, keys, tokens or plaintext content is logged.
fn init_logging() {
    #[cfg(debug_assertions)]
    let default_filter = "ld_chat=debug,tauri=warn,tokio=warn";
    #[cfg(not(debug_assertions))]
    let default_filter = "ld_chat=info,tauri=warn,tokio=warn";
    let env_filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| default_filter.into());
    let log_dir = default_log_dir();
    // Rolling daily file appender producing `ld-chat.YYYY-MM-DD.log`; the file
    // layer must be ANSI-free so escape codes never corrupt the log file.
    if std::fs::create_dir_all(&log_dir).is_ok() {
        if let Ok(file_appender) = tracing_appender::rolling::RollingFileAppender::builder()
            .rotation(tracing_appender::rolling::Rotation::DAILY)
            .filename_prefix("ld-chat")
            .filename_suffix("log")
            .build(&log_dir)
        {
            let (file_writer, guard) = tracing_appender::non_blocking(file_appender);
            let file_layer = tracing_subscriber::fmt::layer()
                .with_writer(file_writer)
                .with_target(true)
                .with_ansi(false)
                .compact();
            let console_layer = tracing_subscriber::fmt::layer().with_target(false).compact();
            tracing_subscriber::registry()
                .with(console_layer)
                .with(file_layer)
                .with(env_filter)
                .init();
            // Keep the non-blocking writer alive for the whole process lifetime.
            std::mem::forget(guard);
            info!(
                "LD Chat logging initialized — log file: {}/ld-chat.YYYY-MM-DD.log",
                log_dir.display()
            );
            return;
        }
    }
    tracing_subscriber::fmt()
        .with_env_filter(env_filter)
        .with_target(false)
        .compact()
        .init();
}

pub(crate) fn default_log_dir() -> std::path::PathBuf {
    #[cfg(windows)]
    {
        if let Ok(appdata) = std::env::var("APPDATA") {
            return std::path::PathBuf::from(appdata)
                .join("com.ldchat.desktop")
                .join("logs");
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        return std::path::PathBuf::from(home)
            .join(".config")
            .join("ld-chat")
            .join("logs");
    }
    std::path::PathBuf::from("logs")
}





#[cfg(test)]
mod mojibake_guard {
    use std::path::{Path, PathBuf};

    fn collect(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                collect(&path, out);
            } else if matches!(path.extension().and_then(|e| e.to_str()), Some("rs" | "svelte" | "ts" | "js" | "json" | "html" | "css")) {
                out.push(path);
            }
        }
    }

    #[test]
    fn source_has_no_utf8_mojibake() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().expect("workspace root");
        let mut files = Vec::new();
        collect(&root.join("src"), &mut files);
        collect(&root.join("src-tauri/src"), &mut files);
        let needles = ["\u{00c3}", "\u{00c4}", "\u{00c5}", "\u{00e2}\u{20ac}", "\u{00f0}\u{0178}", "\u{feff}"];
        let mut bad = Vec::new();
        for path in files {
            let Ok(text) = std::fs::read_to_string(&path) else { continue };
            for (index, line) in text.lines().enumerate() {
                if needles.iter().any(|needle| line.contains(needle)) {
                    bad.push(format!("{}:{}", path.display(), index + 1));
                }
            }
        }
        assert!(bad.is_empty(), "UTF-8 mojibake found: {bad:?}");
    }

    #[test]
    fn p0_8_trusted_webview_origin_allows_only_app_origins() {
        assert!(crate::is_trusted_webview_origin("http://tauri.localhost/"));
        assert!(crate::is_trusted_webview_origin("https://tauri.localhost/chat"));
        assert!(!crate::is_trusted_webview_origin("https://ttmadethat.shop/watch-player.html"));
        assert!(!crate::is_trusted_webview_origin("https://www.youtube.com/embed/dQw4w9WgXcQ"));
        assert!(!crate::is_trusted_webview_origin("https://tauri.localhost.evil.com/"));
        assert!(!crate::is_trusted_webview_origin("https://tauri.localhost:8443/"));
        assert!(!crate::is_trusted_webview_origin("data:text/html,<script>alert(1)</script>"));
        assert!(!crate::is_trusted_webview_origin("file:///C:/Windows/win.ini"));
        assert!(!crate::is_trusted_webview_origin(""));
    }

    #[test]
    fn p0_3_and_p0_5_capabilities_and_mls_ipc_invariants() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let cap = std::fs::read_to_string(root.join("capabilities/default.json")).unwrap();
        assert!(!cap.contains("opener:allow-open-path"), "opener:allow-open-path must remain removed");
        assert!(cap.contains("$APPDATA/com.ldchat.desktop/logs/**"));

        let mls_src = std::fs::read_to_string(root.join("src/commands/mls.rs")).unwrap();
        let fn_start = mls_src.find("pub async fn mls_create_key_package").unwrap();
        let fn_slice = &mls_src[fn_start..fn_start + 900];
        assert!(!fn_slice.contains("\"signerPrivate\""), "mls_create_key_package must not expose signerPrivate");
        assert!(!fn_slice.contains("\"storage\""), "mls_create_key_package must not expose storage");
    }
}
