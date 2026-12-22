<script lang="ts">
  import '../app.css';
  import { onMount, onDestroy } from 'svelte';
  import { invoke } from '@tauri-apps/api/core';
  import { listen } from '@tauri-apps/api/event';
  import { get } from 'svelte/store';
  import { authStore } from '$lib/stores/auth';
  import { spaceStore } from '$lib/stores/spaces';
  import { shouldApplyServerVoiceModeration } from '$lib/utils/voiceModeration';
  import { mediaCallActiveStore } from '$lib/stores/mediaLiveState';
  import { uiStore } from '$lib/stores/ui';
  import { streamerMode } from '$lib/stores/streamerMode';
  import { privacyShield, isShieldActive, isScreenShareActive } from '$lib/stores/privacyShield';
  import { installWebviewGuard } from '$lib/utils/webview-guard';
  import { handleDeepLink } from '$lib/utils/deeplink';
  import { toastStore } from '$lib/stores/notifications';
  import ToastContainer from '$lib/components/ui/ToastContainer.svelte';
  import AppLogo from '$lib/components/ui/AppLogo.svelte';
  import Titlebar from '$lib/components/layout/Titlebar.svelte';
  import UpdateBanner from '$lib/components/ui/UpdateBanner.svelte';
  import UpdateModal from '$lib/components/ui/UpdateModal.svelte';
  import { updaterStore } from '$lib/stores/updater';
  import { startActivityWatcher, stopActivityWatcher } from '$lib/stores/activity';
  import { callStore } from '$lib/stores/call';
  import IncomingCall from '$lib/components/media/IncomingCall.svelte';
  import { applyAppTheme } from '$lib/constants/appThemes';
  import { settingsPrefs } from '$lib/stores/settingsPrefs';

  let { children } = $props();
  let mounted = $state(false);
  let cleanupWebviewGuard: (() => void) | undefined;

  /** Resolves null if `p` doesn't settle within `ms` — keeps startup resilient
   *  against slow IPC / Argon2 / keychain stalls instead of hanging the splash. */
  function withTimeout<T>(p: Promise<T>, ms: number): Promise<T | null> {
    return Promise.race([
      p,
      new Promise<null>((resolve) => setTimeout(() => resolve(null), ms)),
    ]);
  }

  function syncHtmlAttr(name: string, value: string | null) {
    const docEl = document.documentElement;
    if (value === null) {
      if (docEl.hasAttribute(name)) docEl.removeAttribute(name);
    } else if (docEl.getAttribute(name) !== value) {
      docEl.setAttribute(name, value);
    }
  }

  $effect(() => {
    if (typeof document === 'undefined') return;
    const sm = $streamerMode;
    const shield = $privacyShield;
    const screenSharing = $isScreenShareActive;
    const shieldActive = $isShieldActive;

    syncHtmlAttr('data-streamer-mode', sm.enabled ? 'true' : null);
    syncHtmlAttr('data-mask-style', sm.enabled ? sm.maskStyle : null);
    syncHtmlAttr('data-screen-sharing', screenSharing ? 'true' : null);
    syncHtmlAttr('data-privacy-shield', shieldActive || sm.enabled ? 'true' : null);
    syncHtmlAttr(
      'data-streamer-blur-media',
      (sm.enabled && sm.blurMediaAttachments) || (screenSharing && shield.blurMediaOnShare) ? 'true' : null
    );
  });

  // Track only custom-bg presence separately so channel/modal/reply updates in uiStore
  // never re-run streamer/privacy DOM attribute work.
  const hasCustomBg = $derived(Boolean($uiStore.customBgImage || $uiStore.customBgVideo));
  $effect(() => {
    if (typeof document === 'undefined') return;
    syncHtmlAttr('data-has-custom-bg', hasCustomBg ? 'true' : null);
  });

  $effect(() => {
    if (typeof document === 'undefined') return;
    void $uiStore.theme;
    void $uiStore.presetThemeId;
    applyAppTheme($settingsPrefs.appThemeId);
  });

  // Cached Push-to-Talk config — updated on startup and whenever the Settings modal closes
  // so global keydown/keyup handlers stay strictly synchronous O(1) with ZERO IPC overhead.
  let pttEnabled = false;
  let pttKey = 'V';
  let pttKeyDown = false;
  let cachedAutoUpdateCheck: boolean | null = null;
  let cachedTauriApi: typeof import('$lib/api/tauri') | null = null;
  let cachedMediaStore: (typeof import('$lib/stores/media'))['mediaStore'] | null = null;
  let pttRefreshInFlight: Promise<void> | null = null;

  async function getTauriApi() {
    if (cachedTauriApi) return cachedTauriApi;
    cachedTauriApi = await import('$lib/api/tauri');
    return cachedTauriApi;
  }

  /** If a saved tunnel mode is dead at startup, fall back to a direct connection
   *  instead of leaving the app unable to reach chat/voice. */
  async function ensureProxyReachable(api: any, np: any) {
    if (!np || np.mode === 'direct' || np.mode === 'wireguard') return;
    let port = 0;
    if (np.mode === 'tor') port = np.proxyPort || 9050;
    else if (np.mode === 'cloudflare_warp') port = np.proxyPort || 40000;
    else if (np.mode === 'shadowsocks') port = np.shadowsocks?.localPort || np.proxyPort || 1080;
    else if (np.mode === 'custom_socks' || np.mode === 'custom_http') port = np.proxyPort || 1080;
    if (!port) return;
    let reachable = false;
    try {
      reachable = await api.privacyToolsApi.probeLocalPort('127.0.0.1', port);
    } catch {
      return;
    }
    if (reachable) return;
    try {
      await api.settingsApi.update({ networkPrivacy: { ...np, mode: 'direct' } });
      toastStore.info('Önceki tünel bulunamadı, doğrudan bağlantıya geçildi.');
    } catch { /* keep saved mode if the update fails */ }
  }

  async function getMediaStore() {
    if (cachedMediaStore) return cachedMediaStore;
    const mod = await import('$lib/stores/media');
    cachedMediaStore = mod.mediaStore;
    return cachedMediaStore;
  }

  function normalizePttKey(raw: string | null | undefined): string {
    const val = (raw || 'V').trim();
    if (val === ' ') return 'SPACE';
    return val.toUpperCase();
  }

  async function refreshPttCache() {
    if (pttRefreshInFlight) return pttRefreshInFlight;
    pttRefreshInFlight = (async () => {
      try {
        const { settingsApi } = await getTauriApi();
        const s = await withTimeout(settingsApi.get(), 3000);
        if (s) {
          pttEnabled = Boolean(s.pushToTalk);
          pttKey = normalizePttKey(s.pushToTalkKey);
          cachedAutoUpdateCheck = s.autoUpdateCheck ?? true;
        }
      } catch { /* ignored */ } finally {
        pttRefreshInFlight = null;
      }
    })();
    return pttRefreshInFlight;
  }

  let prevOpenModal: string | null = null;
  $effect(() => {
    const currentModal = $uiStore.openModal;
    if (prevOpenModal === 'settings' && currentModal !== 'settings') {
      void refreshPttCache();
    }
    prevOpenModal = currentModal;
  });

  $effect(() => {
    if (mounted && $authStore.isAuthenticated && typeof window !== 'undefined') {
      const pending = localStorage.getItem('veilanon-pending-deeplink');
      if (pending) {
        localStorage.removeItem('veilanon-pending-deeplink');
        setTimeout(() => {
          void handleDeepLink(pending);
        }, 350);
      }
    }
  });

  const unlistenHandles: Array<() => void> = [];
  let layoutDestroyed = false;

  function trackUnlisten(p: Promise<() => void>) {
    p.then((unlisten) => {
      if (layoutDestroyed) {
        unlisten();
      } else {
        unlistenHandles.push(unlisten);
      }
    }).catch(() => {});
  }

  onMount(async () => {
    splashTimeout = setTimeout(() => {
      if (!mounted) mounted = true;
    }, 15000);

    uiStore.initTheme();

    // Start auth unlock (Argon2 / keychain) concurrently with settings hydration
    // so neither stalls the other on cold start.
    const authInitPromise = withTimeout(authStore.initialize(), 6000).catch(() => null);

    try {
      const { settingsApi } = await getTauriApi();
      if (layoutDestroyed) return;
      const s = await withTimeout(settingsApi.get(), 4000);
      if (layoutDestroyed) return;
      if (s) {
        pttEnabled = Boolean(s.pushToTalk);
        pttKey = normalizePttKey(s.pushToTalkKey);
        cachedAutoUpdateCheck = s.autoUpdateCheck ?? true;
        if (s.theme) {
          uiStore.setTheme(s.theme as any);
        }
        if (s.presetThemeId) {
          uiStore.setPresetTheme(s.presetThemeId, false, s.presetThemeUserSelected === true);
        }
        if (s.customCss !== undefined) {
          uiStore.setCustomCss(s.customCss);
        }
        if (s.customCssEnabled !== undefined) {
          uiStore.toggleCustomCss(s.customCssEnabled);
        }
        if (s.customThemeName) {
          uiStore.setCustomThemeName(s.customThemeName);
        }
        if (s.fontSize && s.fontSize !== 14) {
          document.documentElement.style.fontSize = `${s.fontSize}px`;
        }
        if (s.reduceMotion) {
          document.documentElement.setAttribute('data-reduce-motion', 'true');
        }
        if (s.compactMode) {
          document.documentElement.setAttribute('data-compact', 'true');
        }
        if (s.accentColor) uiStore.setAccentColor(s.accentColor);
        if (s.amoledMode !== undefined) uiStore.setAmoledMode(s.amoledMode);
        const api = await getTauriApi();
        void ensureProxyReachable(api, s.networkPrivacy);
      }
    } catch { /* backend yok (tarayıcı önizleme) */ }

    if ('__TAURI_INTERNALS__' in window) {
      let registered = false;
      try {
        const { onOpenUrl } = await import('@tauri-apps/plugin-deep-link');
        if (layoutDestroyed) return;
        // Register without awaiting resolution — the listener attaches synchronously
        // and a stalled plugin promise must not block the splash.
        trackUnlisten(onOpenUrl((urls) => {
          if (layoutDestroyed) return;
          for (const u of urls) {
            if ($authStore.isAuthenticated) {
              void handleDeepLink(u);
            } else {
              localStorage.setItem('veilanon-pending-deeplink', u);
            }
          }
        }));
        registered = true;
      } catch { /* fallback to event listener if plugin hook fails */ }

      if (!registered) {
        trackUnlisten(listen<string[] | string>('deep-link://new-url', (e) => {
          const payload = e.payload;
          const urls = Array.isArray(payload) ? payload : [payload];
          for (const u of urls) {
            if (u && typeof u === 'string') {
              if ($authStore.isAuthenticated) {
                void handleDeepLink(u);
              } else {
                localStorage.setItem('veilanon-pending-deeplink', u);
              }
            }
          }
        }));
      }
    }

    if ('__TAURI_INTERNALS__' in window) {
      const onError = (e: ErrorEvent) => {
        invoke('log_client_error', { level: 'error', message: String(e.message ?? e.error).slice(0, 500) }).catch(() => {});
      };
      const onUnhandledRejection = (e: PromiseRejectionEvent) => {
        invoke('log_client_error', { level: 'error', message: String(e.reason).slice(0, 500) }).catch(() => {});
      };
      window.addEventListener('error', onError);
      window.addEventListener('unhandledrejection', onUnhandledRejection);
      unlistenHandles.push(() => {
        window.removeEventListener('error', onError);
        window.removeEventListener('unhandledrejection', onUnhandledRejection);
      });

      // Only bridge warn & error to backend log (never debug/info/log) to avoid
      // JSON.stringify + IPC overhead on high-frequency media/realtime logs.
      const origWarn = console.warn.bind(console);
      const origError = console.error.bind(console);
      let logWindowStart = 0;
      let logCountInWindow = 0;

      const formatArg = (a: unknown): string => {
        if (typeof a === 'string') return a;
        if (a instanceof Error) return `${a.name}: ${a.message}`;
        if (typeof a === 'number' || typeof a === 'boolean' || a == null) return String(a);
        try {
          return JSON.stringify(a);
        } catch {
          return String(a);
        }
      };

      const bridge = (orig: (...args: any[]) => void, level: string) => (...args: unknown[]) => {
        try { orig(...args); } catch { /* best effort */ }
        const now = Date.now();
        if (now - logWindowStart > 1000) {
          logWindowStart = now;
          logCountInWindow = 0;
        }
        if (logCountInWindow >= 20) return;
        logCountInWindow++;

        let text = args.map(formatArg).join(' ').slice(0, 1000);
        if (!text) return;
        const lower = text.toLowerCase();
        if (lower.includes('token') || lower.includes('passphrase') || lower.includes('ciphertext') || lower.includes('veilanon_supabase') || lower.includes('livekit_secret') || lower.includes('authorization')) {
          text = `[redacted ${level}]`;
        }
        invoke('log_client_error', { level, message: text }).catch(() => {});
      };
      console.warn = bridge(origWarn, 'warn');
      console.error = bridge(origError, 'error');
      unlistenHandles.push(() => {
        console.warn = origWarn;
        console.error = origError;
      });

      trackUnlisten(listen<string>('tray:set-presence', async (e) => {
        try {
          const { presenceApi } = await getTauriApi();
          const p = e.payload as any;
          await presenceApi.update(p);
          uiStore.setPresence(p);
        } catch { /* ignored */ }
      }));

      trackUnlisten(listen('tray:toggle-mute', async () => {
        try {
          const ms = await getMediaStore();
          await ms.toggleMute();
        } catch { /* ignored */ }
      }));

      trackUnlisten(listen('tray:toggle-deafen', async () => {
        try {
          const ms = await getMediaStore();
          await ms.toggleDeafen();
        } catch { /* ignored */ }
      }));

      trackUnlisten(listen('tray:leave-voice', async () => {
        try {
          const ms = await getMediaStore();
          if (get(ms).callMode === 'direct_call' || ms.getDirectCallInfo()) {
            const { callStore: cs } = await import('$lib/stores/call');
            cs.end();
          } else {
            await ms.leaveVoice();
          }
        } catch { /* ignored */ }
      }));

      trackUnlisten(listen<string>('tray:open-settings', (e) => {
        const tab = typeof e.payload === 'string' ? e.payload : 'account';
        uiStore.openModal('settings', { tab });
      }));

      let lastMoveEventKey = '';
      let lastModerateEventKey = '';
      trackUnlisten(listen<Record<string, unknown>>('veilanon:broadcast', async (e) => {
        const p = e.payload;
        if (!p) return;
        const myId = $authStore.identity?.id;
        if (!myId) return;

        if (p.type === 'voice:moderate_member') {
          if (p._verified !== true) return;
          const targetUserId = typeof p.targetUserId === 'string' ? p.targetUserId : '';
          const action = typeof p.action === 'string' ? p.action : '';
          const spaceId = typeof p.spaceId === 'string' ? p.spaceId.trim() : '';
          if (targetUserId !== myId || !action || !spaceId) return;
          const modKey = `${spaceId}:${action}:${String(p.sentAt ?? '')}`;
          if (modKey === lastModerateEventKey) return;
          lastModerateEventKey = modKey;
          const actorName = typeof p.actorName === 'string' && p.actorName.trim()
            ? p.actorName.trim()
            : 'Bir yönetici';
          try {
            const ms = await getMediaStore();
            const snap = get(ms);
            if (!shouldApplyServerVoiceModeration(snap, get(spaceStore).channelsBySpace, spaceId)) {
              return;
            }
            await ms.applyServerVoiceModeration(
              action as 'server_mute' | 'server_unmute' | 'server_deafen' | 'server_undeafen' | 'disconnect',
              actorName,
              spaceId,
            );
          } catch { /* ignored */ }
          return;
        }

        if (p.type !== 'voice:move_member') return;
        if (p._verified !== true) return;
        const targetUserId = typeof p.targetUserId === 'string' ? p.targetUserId : '';
        const targetChannelId = typeof p.targetChannelId === 'string' ? p.targetChannelId : '';
        const spaceId = typeof p.spaceId === 'string' ? p.spaceId.trim() : '';
        if (targetUserId !== myId || !targetChannelId || !spaceId) return;

        const dedupeKey = `${spaceId}:${targetChannelId}:${String(p.sentAt ?? '')}`;
        if (dedupeKey === lastMoveEventKey) return;
        lastMoveEventKey = dedupeKey;

        try {
          const ms = await getMediaStore();
          const snap = get(ms);
          if (!shouldApplyServerVoiceModeration(snap, get(spaceStore).channelsBySpace, spaceId)) {
            return;
          }
          if (snap.channelId === targetChannelId) return;

          const moverName = typeof p.movedByName === 'string' && p.movedByName.trim()
            ? p.movedByName.trim()
            : 'Bir yönetici';
          const targetName = typeof p.targetChannelName === 'string' && p.targetChannelName.trim()
            ? p.targetChannelName.trim()
            : 'Ses Kanalı';

          toastStore.info(`${moverName} seni ${targetName} kanalına taşıdı`);
          uiStore.navigate(spaceId, targetChannelId);
          await ms.switchVoiceChannel(targetChannelId, !!snap.isCameraOn);
        } catch { /* ignored */ }
      }));

      cleanupWebviewGuard = installWebviewGuard();
    }

    // Global Push-to-Talk window listener — synchronous O(1) check, zero IPC on normal typing
    const onWindowKeyDown = (e: KeyboardEvent) => {
      if (!pttEnabled || pttKeyDown || e.repeat) return;
      if (normalizePttKey(e.key) !== pttKey) return;
      const target = e.target as HTMLElement | null;
      if (target && (target.tagName === 'INPUT' || target.tagName === 'TEXTAREA' || target.isContentEditable)) {
        return;
      }
      pttKeyDown = true;
      void getMediaStore().then((ms) => ms.pttPress()).catch(() => {});
    };

    const onWindowKeyUp = (e: KeyboardEvent) => {
      if (!pttKeyDown) return;
      if (normalizePttKey(e.key) !== pttKey) return;
      pttKeyDown = false;
      void getMediaStore().then((ms) => ms.pttRelease()).catch(() => {});
    };

    const onWindowBlur = () => {
      if (!pttKeyDown) return;
      pttKeyDown = false;
      void getMediaStore().then((ms) => ms.pttRelease()).catch(() => {});
    };

    const onSettingsUpdated = () => {
      void refreshPttCache();
    };

    window.addEventListener('keydown', onWindowKeyDown);
    window.addEventListener('keyup', onWindowKeyUp);
    window.addEventListener('blur', onWindowBlur);
    window.addEventListener('veilanon:settings-updated', onSettingsUpdated);

    cleanupPtt = () => {
      window.removeEventListener('keydown', onWindowKeyDown);
      window.removeEventListener('keyup', onWindowKeyUp);
      window.removeEventListener('blur', onWindowBlur);
      window.removeEventListener('veilanon:settings-updated', onSettingsUpdated);
    };

    let lastHiddenAt = 0;
    let lastWakeResyncAt = 0;

    function triggerWakeResync(reason: 'online' | 'visibility') {
      if (!get(authStore).isAuthenticated) return;
      const now = Date.now();
      if (reason === 'visibility' && now - lastWakeResyncAt < 15_000) {
        return;
      }
      lastWakeResyncAt = now;
      if ('__TAURI_INTERNALS__' in window) {
        void invoke('resume_realtime_session').catch(() => {});
      }
      void import('$lib/stores/messages')
        .then(({ messageStore }) => messageStore.resyncActive(reason))
        .catch(() => {});
    }

    const handleVisibilityChange = () => {
      if (document.visibilityState === 'hidden') {
        lastHiddenAt = Date.now();
        return;
      }
      if (document.visibilityState === 'visible') {
        const hiddenMs = lastHiddenAt > 0 ? Date.now() - lastHiddenAt : 0;
        if (hiddenMs >= 10_000) {
          triggerWakeResync('visibility');
        }
      }
    };

    const handleOnline = () => {
      isOffline = false;
      toastStore.success('İnternet bağlantısı yeniden kuruldu.');
      triggerWakeResync('online');
    };
    const handleOffline = () => {
      isOffline = true;
      toastStore.warn('İnternet bağlantısı kesildi. Çevrimdışı moddasınız.');
    };

    window.addEventListener('online', handleOnline);
    window.addEventListener('offline', handleOffline);
    document.addEventListener('visibilitychange', handleVisibilityChange);

    // Rust (`ActivityEngine` + 30s presence heartbeat) owns background
    // activity scanning, playtime persistence, and presence tracking;
    // WebView2 only subscribes as a thin reactive mirror.
    if ('__TAURI_INTERNALS__' in window) {
      void startActivityWatcher();
      void callStore.init();
    }

    const onBeforeUnload = () => {
      if ($mediaCallActiveStore) {
        try {
          invoke('leave_voice_channel').catch(() => {});
        } catch { /* best effort */ }
      }
      if ($authStore.isAuthenticated) {
        try {
          invoke('presence_update', { status: 'offline' }).catch(() => {});
        } catch { /* best effort */ }
      }
    };
    window.addEventListener('beforeunload', onBeforeUnload);

    // Ensure concurrent auth initialization settles (or hits its 6 s splash cap).
    try {
      await authInitPromise;
    } catch { /* initialize keeps running; auth state updates reactively */ }
    if (layoutDestroyed) return;
    if (splashTimeout) clearTimeout(splashTimeout);
    mounted = true;

    // Silent background OTA update check (reuses cached startup settings).
    // The store decides whether to show the banner (skipped/snoozed versions stay quiet).
    if ('__TAURI_INTERNALS__' in window) {
      void import('$lib/stores/keybinds').then(({ keybindsStore }) => {
        if (!layoutDestroyed) keybindsStore.init();
      }).catch(() => {});
      void updaterStore.initVersion();
      updaterTimer = setTimeout(async () => {
        if (layoutDestroyed) return;
        let shouldCheck = cachedAutoUpdateCheck;
        try {
          if (shouldCheck === null) {
            const { settingsApi } = await getTauriApi();
            if (layoutDestroyed) return;
            const s = await withTimeout(settingsApi.get(), 3000);
            if (layoutDestroyed) return;
            shouldCheck = s?.autoUpdateCheck ?? true;
          }
        } catch { /* keep default */ }
        if (layoutDestroyed) return;
        updaterStore.setAutoCheck(shouldCheck !== false);
        if (shouldCheck !== false && updaterStore.shouldAutoCheck()) {
          await updaterStore.checkForUpdates(true, true);
        }
        if (layoutDestroyed) return;
        // Re-check periodically while the app stays open (6h).
        if (updaterInterval) clearInterval(updaterInterval);
        updaterInterval = setInterval(() => {
          if (layoutDestroyed) return;
          if (updaterStore.shouldAutoCheck() && navigator.onLine) {
            void updaterStore.checkForUpdates(true, false, { forceShowBanner: true });
          }
        }, updaterStore.checkIntervalMs);
      }, 2500);
    }

    cleanupNetwork = () => {
      stopActivityWatcher();
      window.removeEventListener('beforeunload', onBeforeUnload);
      window.removeEventListener('online', handleOnline);
      window.removeEventListener('offline', handleOffline);
      document.removeEventListener('visibilitychange', handleVisibilityChange);
    };
  });

  let cleanupPtt: (() => void) | undefined;
  let cleanupNetwork: (() => void) | undefined;
  let isOffline = $state(typeof navigator !== 'undefined' ? !navigator.onLine : false);
  let splashTimeout: ReturnType<typeof setTimeout> | undefined;
  let updaterTimer: ReturnType<typeof setTimeout> | undefined;
  let updaterInterval: ReturnType<typeof setInterval> | undefined;

  onDestroy(() => {
    layoutDestroyed = true;
    if (splashTimeout) clearTimeout(splashTimeout);
    if (updaterTimer) clearTimeout(updaterTimer);
    if (updaterInterval) clearInterval(updaterInterval);
    cleanupWebviewGuard?.();
    cleanupPtt?.();
    cleanupNetwork?.();
    void import('$lib/stores/keybinds').then(({ keybindsStore }) => keybindsStore.destroy()).catch(() => {});
    callStore.dispose();
    for (const u of unlistenHandles) {
      try { u(); } catch { /* ignore */ }
    }
    unlistenHandles.length = 0;
  });
</script>

<div class="veil-shell">
  <Titlebar />
  <UpdateBanner />
  <div class="veil-shell-body">
    {#if mounted}
      {#if isOffline}
        <div class="veil-offline-banner" role="status" aria-live="polite">
          <span class="veil-offline-pulse"></span>
          <span>Bağlantı kesildi. Çevrimdışı mod — internet sağlandığında otomatik senkronize edilecek.</span>
        </div>
      {/if}
      {@render children()}
    {:else}
      <div class="veil-splash">
        <div class="veil-splash-content">
          <AppLogo size={88} radius={0} alt="Velavox" />
          <div class="veil-spinner"></div>
        </div>
      </div>
    {/if}
  </div>
</div>

<UpdateModal />
<IncomingCall />
<ToastContainer />

<style>
  .veil-splash {
    position: absolute;
    inset: 0;
    width: 100%;
    height: 100%;
    display: grid;
    place-items: center;
    align-content: center;
    justify-content: center;
    background: var(--veil-bg-void);
    z-index: var(--z-toast);
    margin: 0;
    padding: 0;
    text-align: center;
    box-sizing: border-box;
  }
  .veil-splash-content {
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    text-align: center;
    gap: var(--space-6, 1.5rem);
    margin: auto;
    animation: veil-fade-in 0.3s ease-out;
  }
  .veil-splash-content :global(.veil-app-logo) {
    display: block;
    margin: 0 auto;
    filter: drop-shadow(0 16px 32px rgba(0, 0, 0, 0.55));
  }
  .veil-splash-content :global(.veil-spinner) {
    display: block;
    margin: 0 auto;
  }
  .veil-offline-banner {
    position: fixed;
    top: var(--titlebar-height, 36px);
    left: 0;
    right: 0;
    z-index: var(--z-toast);
    background: color-mix(in srgb, var(--veil-warning) 90%, black);
    color: #fff;
    font-size: var(--text-xs);
    font-weight: 600;
    display: flex;
    align-items: center;
    justify-content: center;
    gap: var(--space-2);
    padding: 6px var(--space-3);
    text-align: center;
    box-shadow: var(--shadow-md);
    animation: veil-fade-in 0.25s ease-out;
  }
  .veil-offline-pulse {
    width: 8px;
    height: 8px;
    border-radius: 50%;
    background: #fff;
    box-shadow: 0 0 8px #fff;
    animation: offline-blink 1.5s infinite ease-in-out;
  }
  @keyframes offline-blink {
    0%, 100% { opacity: 1; transform: scale(1); }
    50% { opacity: 0.3; transform: scale(0.8); }
  }
</style>
