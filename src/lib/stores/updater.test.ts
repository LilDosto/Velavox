import { describe, expect, it, vi } from 'vitest';
import { get } from 'svelte/store';

vi.mock('$lib/stores/media', () => ({
  mediaStore: {
    subscribe: (fn: (v: { isInCall: boolean }) => void) => {
      fn({ isInCall: false });
      return () => {};
    },
  },
}));

const updaterUtilsMock = vi.hoisted(() => ({
  checkAvailableUpdate: vi.fn(async () => null),
  downloadAndApplyUpdate: vi.fn(async () => undefined),
  restartApplication: vi.fn(async () => undefined),
  closeCachedUpdate: vi.fn(async () => undefined),
  UpdateCheckError: class extends Error {
    kind: string;
    constructor(message: string, kind = 'unknown') {
      super(message);
      this.kind = kind;
    }
  },
}));

vi.mock('$lib/utils/updater', () => updaterUtilsMock);

import { toastStore } from '$lib/stores/notifications';
import {
  evaluatePendingUpdate,
  PENDING_UPDATE_KEY,
  updaterStore,
} from './updater';

function installMockStorage(initial: Record<string, string> = {}) {
  const store = new Map<string, string>(Object.entries(initial));
  const mockStorage = {
    get length() {
      return store.size;
    },
    key(index: number) {
      return [...store.keys()][index] ?? null;
    },
    getItem(k: string) {
      return store.get(k) ?? null;
    },
    setItem(k: string, v: string) {
      store.set(k, v);
    },
    removeItem(k: string) {
      store.delete(k);
    },
    clear() {
      store.clear();
    },
  };
  const prevWindow = (globalThis as { window?: unknown }).window;
  const prevLocalStorage = (globalThis as { localStorage?: unknown }).localStorage;
  Object.defineProperty(globalThis, 'localStorage', { value: mockStorage, configurable: true });
  Object.defineProperty(globalThis, 'window', {
    value: {
      localStorage: mockStorage,
      addEventListener() {},
      removeEventListener() {},
    },
    configurable: true,
  });
  return {
    store,
    restore() {
      Object.defineProperty(globalThis, 'window', { value: prevWindow, configurable: true });
      Object.defineProperty(globalThis, 'localStorage', { value: prevLocalStorage, configurable: true });
    },
  };
}

describe('updaterStore pending update verification', () => {
  it('evaluates pending vs current semver cleanly', () => {
    expect(evaluatePendingUpdate(null, '1.2.4')).toBe('none');
    expect(evaluatePendingUpdate('v1.2.5', '1.2.5')).toBe('applied');
    expect(evaluatePendingUpdate('1.2.5', '1.2.6')).toBe('applied');
    expect(evaluatePendingUpdate('1.2.5', '1.2.4')).toBe('failed');
  });

  it('clears pending key on success without warning and warns with manual link on failed update', async () => {
    const warnSpy = vi.spyOn(toastStore, 'warn').mockImplementation(() => '');
    const mock = installMockStorage({ [PENDING_UPDATE_KEY]: '1.2.5' });

    try {
      const applied = await updaterStore.verifyPendingUpdate('1.2.5');
      expect(applied).toBe('applied');
      expect(mock.store.has(PENDING_UPDATE_KEY)).toBe(false);
      expect(warnSpy).not.toHaveBeenCalled();

      mock.store.set(PENDING_UPDATE_KEY, '1.2.6');
      const failed = await updaterStore.verifyPendingUpdate('1.2.4');
      expect(failed).toBe('failed');
      expect(mock.store.has(PENDING_UPDATE_KEY)).toBe(false);
      expect(warnSpy).toHaveBeenCalledTimes(1);
      const [msg, duration, action] = warnSpy.mock.calls[0];
      expect(msg).toContain('Güncelleme uygulanamadı');
      expect(duration).toBe(12000);
      expect(action?.label).toBe('Manuel İndir');
    } finally {
      warnSpy.mockRestore();
      mock.restore();
    }
  });

  it('surfaces error banner and manual-download toast instead of silently failing when install fails', async () => {
    const warnSpy = vi.spyOn(toastStore, 'warn').mockImplementation(() => '');
    const mock = installMockStorage();
    updaterUtilsMock.checkAvailableUpdate.mockResolvedValueOnce({
      version: '1.2.13',
      currentVersion: '1.2.12',
      body: 'Fix',
    } as never);
    updaterUtilsMock.downloadAndApplyUpdate.mockRejectedValueOnce(new Error('signature mismatch'));

    try {
      await updaterStore.checkForUpdates(true, false);
      await updaterStore.startInstall();

      const st = get(updaterStore);
      expect(st.status).toBe('error');
      expect(st.isBannerVisible).toBe(true);
      expect(mock.store.has(PENDING_UPDATE_KEY)).toBe(false);
      expect(warnSpy).toHaveBeenCalledTimes(1);
      const [msg, , action] = warnSpy.mock.calls[0];
      expect(msg).toContain('signature mismatch');
      expect(action?.label).toBe('Manuel İndir');
    } finally {
      warnSpy.mockRestore();
      mock.restore();
    }
  });
});
