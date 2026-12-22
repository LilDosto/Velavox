import { check, type Update } from '@tauri-apps/plugin-updater';
import { relaunch } from '@tauri-apps/plugin-process';

export interface UpdateInfo {
  version: string;
  currentVersion: string;
  body: string;
  date?: string;
}

export interface UpdateProgress {
  status: 'idle' | 'downloading' | 'installing' | 'ready' | 'error';
  downloadedBytes: number;
  totalBytes: number;
  percentage: number;
  /** Smoothed download speed in bytes/second (0 while unknown). */
  speedBps?: number;
  /** Seconds left at the current speed (0 while unknown). */
  etaSeconds?: number;
  errorMessage?: string;
}

export type UpdateErrorKind = 'network' | 'server' | 'unsupported' | 'unknown';

export class UpdateCheckError extends Error {
  readonly kind: UpdateErrorKind;

  constructor(message: string, kind: UpdateErrorKind = 'unknown') {
    super(message);
    this.name = 'UpdateCheckError';
    this.kind = kind;
  }
}

let cachedUpdate: Update | null = null;

function hasTauri(): boolean {
  return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
}

function describeCheckError(error: unknown): UpdateCheckError {
  const raw = error instanceof Error ? error.message : String(error ?? '');
  const lower = raw.toLowerCase();

  if (lower.includes('404') || lower.includes('not found') || lower.includes('status')) {
    return new UpdateCheckError(
      'Güncelleme sunucusu yanıt vermedi (sürüm dosyası bulunamadı). Biraz sonra tekrar dene.',
      'server'
    );
  }
  if (
    lower.includes('reqwest') ||
    lower.includes('network') ||
    lower.includes('timeout') ||
    lower.includes('connect') ||
    lower.includes('dns') ||
    lower.includes('unreachable')
  ) {
    return new UpdateCheckError(
      'Güncelleme sunucusuna ulaşılamadı. İnternet bağlantını kontrol edip tekrar dene.',
      'network'
    );
  }
  if (lower.includes('unsupported') || lower.includes('platform')) {
    return new UpdateCheckError('Bu platform için otomatik güncelleme desteklenmiyor.', 'unsupported');
  }
  return new UpdateCheckError(
    raw || 'Güncelleme denetimi başarısız oldu.',
    'unknown'
  );
}

/**
 * Ask the update endpoint for a newer release.
 * Returns `null` when the app is already up to date, and throws
 * {@link UpdateCheckError} when the server/network actually failed — that
 * distinction is what keeps the UI from wrongly reporting "güncel".
 */
export async function checkAvailableUpdate(): Promise<UpdateInfo | null> {
  if (!hasTauri()) return null;

  let update: Update | null;
  try {
    update = await check();
  } catch (error) {
    throw describeCheckError(error);
  }

  if (!update) {
    if (cachedUpdate) {
      await cachedUpdate.close().catch(() => {});
      cachedUpdate = null;
    }
    return null;
  }

  cachedUpdate = update;
  return {
    version: update.version.replace(/^v/i, ''),
    currentVersion: update.currentVersion.replace(/^v/i, ''),
    body: (update.body ?? '').trim() || 'Yeni sürüm iyileştirmeleri ve hata düzeltmeleri içerir.',
    date: update.date,
  };
}

/**
 * Download and hand the signed package to the installer.
 * The caller decides when to relaunch (`restartApplication`), so a passive
 * install is never raced by an immediate relaunch.
 */
export async function downloadAndApplyUpdate(
  onProgress: (progress: UpdateProgress) => void
): Promise<void> {
  if (!cachedUpdate) {
    throw new UpdateCheckError(
      'İndirilecek güncelleme bulunamadı. Güncellemeleri yeniden denetle.',
      'unknown'
    );
  }

  const update = cachedUpdate;
  let totalBytes = 0;
  let downloadedBytes = 0;
  let speedBps = 0;
  let lastSampleAt = Date.now();
  let lastSampleBytes = 0;
  let lastEmitAt = 0;

  const emit = (status: UpdateProgress['status'], force = false) => {
    const now = Date.now();
    if (!force && now - lastEmitAt < 120) return;
    lastEmitAt = now;

    const elapsed = (now - lastSampleAt) / 1000;
    if (elapsed >= 0.5) {
      const delta = downloadedBytes - lastSampleBytes;
      if (delta > 0) {
        const instant = delta / elapsed;
        speedBps = speedBps > 0 ? speedBps * 0.65 + instant * 0.35 : instant;
      }
      lastSampleAt = now;
      lastSampleBytes = downloadedBytes;
    }

    const percentage = totalBytes > 0
      ? Math.min(100, Math.round((downloadedBytes / totalBytes) * 100))
      : 0;
    const remaining = totalBytes > 0 ? Math.max(0, totalBytes - downloadedBytes) : 0;
    const etaSeconds = speedBps > 0 && remaining > 0 ? Math.round(remaining / speedBps) : 0;

    onProgress({
      status,
      downloadedBytes,
      totalBytes,
      percentage,
      speedBps,
      etaSeconds,
    });
  };

  try {
    emit('downloading', true);

    await update.downloadAndInstall((event) => {
      switch (event.event) {
        case 'Started':
          totalBytes = event.data.contentLength ?? 0;
          lastSampleAt = Date.now();
          lastSampleBytes = 0;
          emit('downloading', true);
          break;
        case 'Progress':
          downloadedBytes += event.data.chunkLength;
          emit('downloading');
          break;
        case 'Finished':
          downloadedBytes = totalBytes || downloadedBytes;
          emit('installing', true);
          break;
      }
    });

    onProgress({
      status: 'ready',
      downloadedBytes: totalBytes || downloadedBytes,
      totalBytes: totalBytes || downloadedBytes,
      percentage: 100,
      speedBps: 0,
      etaSeconds: 0,
    });
  } catch (err: unknown) {
    const message = err instanceof Error ? err.message : String(err ?? '');
    onProgress({
      status: 'error',
      downloadedBytes,
      totalBytes,
      percentage: totalBytes > 0 ? Math.min(100, Math.round((downloadedBytes / totalBytes) * 100)) : 0,
      errorMessage: message || 'Güncelleme indirilemedi.',
    });
    throw err;
  } finally {
    await cachedUpdate?.close().catch(() => {});
    cachedUpdate = null;
  }
}

/** Relaunch the app so the freshly installed build becomes active. */
export async function restartApplication(): Promise<void> {
  if (!hasTauri()) return;
  await relaunch();
}

export async function closeCachedUpdate(): Promise<void> {
  if (cachedUpdate) {
    try {
      await cachedUpdate.close();
    } catch {
      // Ignore cleanup error
    }
    cachedUpdate = null;
  }
}
