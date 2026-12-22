import { writable, get } from 'svelte/store';
import { getVersion } from '@tauri-apps/api/app';
import {
  checkAvailableUpdate,
  downloadAndApplyUpdate,
  restartApplication,
  closeCachedUpdate,
  UpdateCheckError,
  type UpdateInfo,
  type UpdateProgress,
} from '$lib/utils/updater';
import { toastStore } from '$lib/stores/notifications';
import { mediaCallActiveStore, getLoadedMediaStore } from '$lib/stores/mediaLiveState';
import { openExternalUrl } from '$lib/utils/openExternal';

export type UpdaterStatus =
  | 'idle'
  | 'checking'
  | 'available'
  | 'uptodate'
  | 'downloading'
  | 'installing'
  | 'ready'
  | 'error';

export interface UpdaterState {
  status: UpdaterStatus;
  currentVersion: string;
  updateInfo: UpdateInfo | null;
  progress: UpdateProgress;
  errorMessage: string | null;
  isBannerVisible: boolean;
  isModalOpen: boolean;
  lastCheckedAt: number | null;
  skippedVersion: string | null;
  snoozeUntil: number | null;
}

const SKIP_KEY = 'ldchat-update-skip-version';
const SNOOZE_KEY = 'ldchat-update-snooze-until';
const AUTO_CHECK_KEY = 'ldchat-auto-update-check';
export const PENDING_UPDATE_KEY = 'ldchat-pending-update-version';
export const MANUAL_DOWNLOAD_URL = 'https://github.com/LilDosto/Velavox/releases/latest';
const CHECK_INTERVAL_MS = 45 * 60 * 1000;
const SNOOZE_MS = 24 * 60 * 60 * 1000;

export function compareSemver(a: string, b: string): number {
  const pa = a
    .replace(/^v/i, '')
    .split(/[.-]/)
    .slice(0, 3)
    .map((n) => Number.parseInt(n, 10) || 0);
  const pb = b
    .replace(/^v/i, '')
    .split(/[.-]/)
    .slice(0, 3)
    .map((n) => Number.parseInt(n, 10) || 0);
  for (let i = 0; i < 3; i += 1) {
    const diff = (pa[i] ?? 0) - (pb[i] ?? 0);
    if (diff !== 0) return diff > 0 ? 1 : -1;
  }
  return 0;
}

export function evaluatePendingUpdate(
  pendingVersion: string | null | undefined,
  currentVersion: string,
): 'none' | 'applied' | 'failed' {
  const cleanPending = (pendingVersion ?? '').replace(/^v/i, '').trim();
  if (!cleanPending) return 'none';
  return compareSemver(currentVersion, cleanPending) >= 0 ? 'applied' : 'failed';
}

const initialProgress: UpdateProgress = {
  status: 'idle',
  downloadedBytes: 0,
  totalBytes: 0,
  percentage: 0,
  speedBps: 0,
  etaSeconds: 0,
};

function readStorage(key: string): string | null {
  if (typeof localStorage === 'undefined') return null;
  try {
    return localStorage.getItem(key);
  } catch {
    return null;
  }
}

function writeStorage(key: string, value: string | null) {
  if (typeof localStorage === 'undefined') return;
  try {
    if (value === null) localStorage.removeItem(key);
    else localStorage.setItem(key, value);
  } catch {
    /* storage may be unavailable */
  }
}

function createUpdaterStore() {
  const store = writable<UpdaterState>({
    status: 'idle',
    currentVersion: '0.1.3',
    updateInfo: null,
    progress: { ...initialProgress },
    errorMessage: null,
    isBannerVisible: false,
    isModalOpen: false,
    lastCheckedAt: null,
    skippedVersion: readStorage(SKIP_KEY),
    snoozeUntil: Number(readStorage(SNOOZE_KEY)) || null,
  });

  const { subscribe, update } = store;
  let inFlight = false;
  let autoInstalledVersion: string | null = null;
  let runtimeDismissedVersion: string | null = null;
  let readyWatchStarted = false;
  let pendingUpdateVerified = false;

  /** In a voice/video call the update is installed quietly and waits for the call to end. */
  function inCall(): boolean {
    return Boolean(get(mediaCallActiveStore));
  }

  function watchCallEnd() {
    if (readyWatchStarted) return;
    readyWatchStarted = true;
    const unsubscribe = mediaCallActiveStore.subscribe((active) => {
      if (!active && get(store).status === 'ready') {
        unsubscribe();
        readyWatchStarted = false;
        void restartApplication().catch(() => {});
      }
    });
  }

  function autoCheckEnabled(): boolean {
    return readStorage(AUTO_CHECK_KEY) !== 'false';
  }

  function isSnoozed(): boolean {
    const until = get(store).snoozeUntil;
    return typeof until === 'number' && until > Date.now();
  }

  async function resolveCurrentVersion(): Promise<string> {
    if (typeof window === 'undefined' || !('__TAURI_INTERNALS__' in window)) {
      return get(store).currentVersion;
    }
    try {
      const version = (await getVersion()).replace(/^v/i, '');
      update((s) => ({ ...s, currentVersion: version }));
      return version;
    } catch {
      return get(store).currentVersion;
    }
  }

  async function startInstallImpl(): Promise<void> {
    const state = get(store);
    if (!state.updateInfo) return;
    if (
      state.status === 'downloading' ||
      state.status === 'installing' ||
      state.status === 'ready'
    ) {
      return;
    }

    update((s) => ({
      ...s,
      status: 'downloading',
      errorMessage: null,
      isModalOpen: false,
      isBannerVisible: true,
      progress: { ...initialProgress, status: 'downloading' },
    }));

    try {
      writeStorage(PENDING_UPDATE_KEY, state.updateInfo.version);
      await downloadAndApplyUpdate((progress) => {
        update((s) => ({
          ...s,
          status:
            progress.status === 'idle' || progress.status === 'error'
              ? s.status
              : progress.status,
          progress,
          errorMessage: progress.errorMessage ?? null,
        }));
      });

      update((s) => ({
        ...s,
        status: 'ready',
        progress: { ...s.progress, status: 'ready', percentage: 100 },
        isBannerVisible: true,
        isModalOpen: false,
      }));

      if (inCall()) {
        // Do not cut an active call: a single "restart" strip waits for the call to end.
        watchCallEnd();
      } else {
        setTimeout(() => {
          void restartApplication().catch(() => {});
        }, 800);
      }
    } catch (err: unknown) {
      writeStorage(PENDING_UPDATE_KEY, null);
      const message = err instanceof Error ? err.message : String(err ?? '');
      update((s) => ({
        ...s,
        status: 'error',
        errorMessage: message || 'Güncelleme indirilemedi.',
        isBannerVisible: true,
        isModalOpen: false,
      }));
      toastStore.warn(
        message
          ? `Güncelleme kurulamadı: ${message}`
          : 'Güncelleme indirilemedi veya kurulamadı. Manuel olarak indirip kurabilirsin.',
        12000,
        {
          label: 'Manuel İndir',
          onClick: () => {
            void openExternalUrl(MANUAL_DOWNLOAD_URL);
          },
        },
      );
    }
  }

  return {
    subscribe,

    shouldAutoCheck: autoCheckEnabled,
    checkIntervalMs: CHECK_INTERVAL_MS,

    setAutoCheck(enabled: boolean) {
      writeStorage(AUTO_CHECK_KEY, enabled ? 'true' : 'false');
      update((s) => ({ ...s }));
    },

    async verifyPendingUpdate(
      overrideCurrentVersion?: string,
    ): Promise<'none' | 'applied' | 'failed'> {
      const pending = readStorage(PENDING_UPDATE_KEY);
      if (!pending) return 'none';
      const current = overrideCurrentVersion ?? (await resolveCurrentVersion());
      writeStorage(PENDING_UPDATE_KEY, null);
      const outcome = evaluatePendingUpdate(pending, current);
      if (outcome === 'failed') {
        toastStore.warn(
          'Güncelleme uygulanamadı — uygulama Yönetici olarak açık kalmış veya eski bir kurulum çakışıyor olabilir.',
          12000,
          {
            label: 'Manuel İndir',
            onClick: () => {
              void openExternalUrl(MANUAL_DOWNLOAD_URL);
            },
          },
        );
      }
      return outcome;
    },

    async initVersion() {
      const version = await resolveCurrentVersion();
      if (!pendingUpdateVerified) {
        pendingUpdateVerified = true;
        await this.verifyPendingUpdate(version);
        if (typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window) {
          void import('@tauri-apps/api/core')
            .then(({ invoke }) => invoke<string | null>('check_legacy_msi_conflict'))
            .then((conflictPath) => {
              if (conflictPath) {
                toastStore.warn(
                  `Program Files altında eski bir kurulum tespit edildi (${conflictPath}). Güncellemelerin sağlıklı uygulanması için Windows Ayarları → Uygulamalar’dan eski LD Chat sürümünü kaldırın.`,
                  15000,
                );
              }
            })
            .catch(() => {});
        }
      }
    },

    async checkForUpdates(
      silent = false,
      autoInstall = false,
      options?: { forceShowBanner?: boolean },
    ): Promise<UpdateInfo | null> {
      const current = get(store);
      if (
        current.status === 'downloading' ||
        current.status === 'installing' ||
        inFlight
      ) {
        return current.updateInfo;
      }

      await resolveCurrentVersion();
      inFlight = true;
      update((s) => ({ ...s, status: 'checking', errorMessage: null }));

      try {
        const info = await checkAvailableUpdate();

        if (!info) {
          update((s) => ({
            ...s,
            status: 'uptodate',
            updateInfo: null,
            isBannerVisible: false,
            lastCheckedAt: Date.now(),
          }));
          return null;
        }

        const state = get(store);
        const version = info.version;
        const skipped = state.skippedVersion === version;
        const showBanner =
          !skipped &&
          (Boolean(options?.forceShowBanner) ||
            (!isSnoozed() && runtimeDismissedVersion !== version));

        update((s) => ({
          ...s,
          status: 'available',
          currentVersion: info.currentVersion || s.currentVersion,
          updateInfo: info,
          isBannerVisible: showBanner,
          lastCheckedAt: Date.now(),
          errorMessage: null,
        }));

        if (!silent) {
          if (skipped) {
            toastStore.info(`v${version} bu sürüm için atlandı olarak işaretli.`);
          } else {
            toastStore.info(`Yeni sürüm mevcut: v${version}`);
          }
        }

        // Zero-prompt OTA: download and install quietly right away. The banner is
        // only a status strip; nothing asks the user for confirmation.
        if (autoInstall && !skipped && autoInstalledVersion !== version) {
          if (inCall()) {
            // Startup found an update while a voice call is already active:
            // never disconnect the user or auto-install. Fall back to the
            // runtime banner and let the user press "Güncelle".
            update((s) => ({ ...s, isBannerVisible: true }));
          } else {
            autoInstalledVersion = version;
            setTimeout(() => {
              void startInstallImpl();
            }, 400);
          }
        }
        return info;
      } catch (err: unknown) {
        const message =
          err instanceof UpdateCheckError
            ? err.message
            : err instanceof Error
              ? err.message
              : String(err ?? 'Güncelleme denetimi başarısız.');
        update((s) => ({
          ...s,
          status: 'error',
          errorMessage: message,
          isBannerVisible: false,
          lastCheckedAt: Date.now(),
        }));
        if (!silent) {
          toastStore.error(message);
        }
        return null;
      } finally {
        inFlight = false;
      }
    },

    async startInstall(): Promise<void> {
      // User explicitly asked to update: end an active call cleanly first so
      // the installer never closes the app underneath a live voice session.
      if (inCall()) {
        toastStore.info('Sesli görüşme kapatılıyor, güncelleme hazırlanıyor…');
        try {
          const loaded = getLoadedMediaStore();
          if (loaded) {
            await loaded.leaveVoice();
          } else {
            const { mediaStore } = await import('$lib/stores/media');
            await mediaStore.leaveVoice();
          }
        } catch {
          // Continue; the installer still replaces the app.
        }
      }
      await startInstallImpl();
    },

    /** Relaunch into the freshly installed build. */
    async restartNow(automatic = false): Promise<void> {
      try {
        await restartApplication();
      } catch {
        update((s) => ({
          ...s,
          status: s.status === 'ready' ? 'ready' : s.status,
          errorMessage: automatic
            ? null
            : 'Uygulama otomatik yeniden başlatılamadı. LD Chat’i kapatıp yeniden açın.',
        }));
        if (!automatic) {
          toastStore.info('LD Chat’i kapatıp yeniden açarak güncellemeyi tamamlayabilirsin.');
        }
      }
    },

    /** Hide the banner for 24 hours without losing the pending update. */
    snoozeBanner() {
      const until = Date.now() + SNOOZE_MS;
      writeStorage(SNOOZE_KEY, String(until));
      update((s) => ({ ...s, snoozeUntil: until, isBannerVisible: false }));
    },

    /** Never nag again for this exact version (still reachable from Settings). */
    skipVersion() {
      const version = get(store).updateInfo?.version ?? null;
      writeStorage(SKIP_KEY, version);
      update((s) => ({
        ...s,
        skippedVersion: version,
        isBannerVisible: false,
        isModalOpen: false,
      }));
    },

    clearSkip() {
      writeStorage(SKIP_KEY, null);
      update((s) => ({ ...s, skippedVersion: null }));
    },

    openModal() {
      update((s) => ({ ...s, isModalOpen: true, isBannerVisible: false }));
    },

    dismissModal() {
      const state = get(store);
      if (
        state.status === 'downloading' ||
        state.status === 'installing' ||
        state.status === 'ready'
      ) {
        return;
      }
      update((s) => ({
        ...s,
        isModalOpen: false,
        isBannerVisible: s.updateInfo ? !isSnoozed() && s.skippedVersion !== s.updateInfo.version : s.isBannerVisible,
      }));
    },

    dismissBanner() {
      // Hide only for this session. The next cold start runs the startup check
      // again and installs automatically; periodic checks never re-spam it.
      const version = get(store).updateInfo?.version ?? null;
      runtimeDismissedVersion = version;
      update((s) => ({ ...s, isBannerVisible: false }));
    },

    async dispose() {
      await closeCachedUpdate();
    },
  };
}

export const updaterStore = createUpdaterStore();
