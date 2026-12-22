import { describe, expect, it } from 'vitest';
import {
  LEGACY_THEME_MIGRATED_KEY,
  scrubLegacyThemeOverrides,
} from './settingsPrefs';
import { applyThemeTokensToDom } from '$lib/utils/theme-apply';

function installMockDomAndStorage(initial: Record<string, string> = {}) {
  const store = new Map<string, string>(Object.entries(initial));
  const attrs = new Map<string, string>([['data-app-theme', 'ld-obsidian']]);
  const props = new Map<string, string>();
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
  const mockDocument = {
    head: { appendChild() {} },
    getElementById() {
      return { textContent: '', id: '' };
    },
    createElement() {
      return { textContent: '', id: '' };
    },
    documentElement: {
      hasAttribute(name: string) {
        return attrs.has(name);
      },
      setAttribute(name: string, val: string) {
        attrs.set(name, val);
      },
      removeAttribute(name: string) {
        attrs.delete(name);
      },
      style: {
        setProperty(k: string, v: string) {
          props.set(k, v);
        },
        removeProperty(k: string) {
          props.delete(k);
        },
      },
    },
  };
  const prevWindow = (globalThis as { window?: unknown }).window;
  const prevLocalStorage = (globalThis as { localStorage?: unknown }).localStorage;
  const prevDocument = (globalThis as { document?: unknown }).document;
  Object.defineProperty(globalThis, 'localStorage', { value: mockStorage, configurable: true });
  Object.defineProperty(globalThis, 'document', { value: mockDocument, configurable: true });
  Object.defineProperty(globalThis, 'window', {
    value: { localStorage: mockStorage },
    configurable: true,
  });
  return {
    store,
    attrs,
    props,
    restore() {
      Object.defineProperty(globalThis, 'window', { value: prevWindow, configurable: true });
      Object.defineProperty(globalThis, 'localStorage', { value: prevLocalStorage, configurable: true });
      Object.defineProperty(globalThis, 'document', { value: prevDocument, configurable: true });
    },
  };
}

describe('settingsPrefs legacy theme cleanup & DOM isolation', () => {
  it('removes legacy veilanon-accent and veilanon-amoled keys once and prevents override on data-app-theme', () => {
    const env = installMockDomAndStorage({
      'veilanon-accent': '#ff00ff',
      'veilanon-amoled': 'true',
      'veilanon-accent:user-1': '#123456',
      'veilanon-amoled:user-1': 'true',
      ldchat_app_theme_v1: 'amethyst-dusk',
    });

    try {
      scrubLegacyThemeOverrides();
      expect(env.store.get(LEGACY_THEME_MIGRATED_KEY)).toBe('1');
      expect(env.store.has('veilanon-accent')).toBe(false);
      expect(env.store.has('veilanon-amoled')).toBe(false);
      expect(env.store.has('veilanon-accent:user-1')).toBe(false);
      expect(env.store.has('veilanon-amoled:user-1')).toBe(false);
      expect(env.store.get('ldchat_app_theme_v1')).toBe('amethyst-dusk');

      // Does not strip without force after migration marker is set, until force=true
      env.store.set('veilanon-accent', '#abcdef');
      scrubLegacyThemeOverrides();
      expect(env.store.has('veilanon-accent')).toBe(true);
      scrubLegacyThemeOverrides(true);
      expect(env.store.has('veilanon-accent')).toBe(false);

      // Even if legacy accent/amoled are passed directly while data-app-theme is active,
      // applyThemeTokensToDom refuses to stamp inline --veil-brand or data-amoled.
      env.props.set('--veil-brand', '#ff0000');
      env.attrs.set('data-amoled', 'true');
      applyThemeTokensToDom('obsidian', true, true, '#ff0000');
      expect(env.props.has('--veil-brand')).toBe(false);
      expect(env.attrs.has('data-amoled')).toBe(false);
    } finally {
      env.restore();
    }
  });
});
