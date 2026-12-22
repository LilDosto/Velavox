import { get, writable } from 'svelte/store';
import { mediaStore } from '$lib/stores/media';
import { toastStore } from '$lib/stores/notifications';

export type KeybindAction = 'toggleMute' | 'toggleDeafen' | 'pushToTalk';

export type KeybindMap = Record<KeybindAction, string | null>;

const STORAGE_KEY = 'ldchat_global_keybinds_v1';

const DEFAULT_KEYBINDS: KeybindMap = {
  toggleMute: null,
  toggleDeafen: null,
  pushToTalk: null,
};

function isTauriRuntime(): boolean {
  return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
}

function loadStoredKeybinds(): KeybindMap {
  if (typeof localStorage === 'undefined') return { ...DEFAULT_KEYBINDS };
  try {
    const raw = localStorage.getItem(STORAGE_KEY);
    if (!raw) return { ...DEFAULT_KEYBINDS };
    const parsed = JSON.parse(raw) as Partial<Record<KeybindAction, unknown>>;
    return {
      toggleMute: typeof parsed.toggleMute === 'string' && parsed.toggleMute.trim() ? parsed.toggleMute.trim() : null,
      toggleDeafen: typeof parsed.toggleDeafen === 'string' && parsed.toggleDeafen.trim() ? parsed.toggleDeafen.trim() : null,
      pushToTalk: typeof parsed.pushToTalk === 'string' && parsed.pushToTalk.trim() ? parsed.pushToTalk.trim() : null,
    };
  } catch {
    return { ...DEFAULT_KEYBINDS };
  }
}

function saveStoredKeybinds(map: KeybindMap): void {
  if (typeof localStorage === 'undefined') return;
  try {
    localStorage.setItem(STORAGE_KEY, JSON.stringify(map));
  } catch { /* storage unavailable */ }
}

const MODIFIER_CODES = new Set([
  'ControlLeft', 'ControlRight',
  'ShiftLeft', 'ShiftRight',
  'AltLeft', 'AltRight',
  'MetaLeft', 'MetaRight',
]);

const SPECIAL_CODE_MAP: Record<string, string> = {
  Space: 'Space',
  Enter: 'Enter',
  NumpadEnter: 'Enter',
  Tab: 'Tab',
  Backspace: 'Backspace',
  Delete: 'Delete',
  Insert: 'Insert',
  Home: 'Home',
  End: 'End',
  PageUp: 'PageUp',
  PageDown: 'PageDown',
  ArrowUp: 'Up',
  ArrowDown: 'Down',
  ArrowLeft: 'Left',
  ArrowRight: 'Right',
  Backquote: 'Backquote',
  Minus: 'Minus',
  Equal: 'Equal',
  BracketLeft: 'BracketLeft',
  BracketRight: 'BracketRight',
  Backslash: 'Backslash',
  Semicolon: 'Semicolon',
  Quote: 'Quote',
  Comma: 'Comma',
  Period: 'Period',
  Slash: 'Slash',
  CapsLock: 'CapsLock',
  ScrollLock: 'ScrollLock',
  Pause: 'Pause',
  PrintScreen: 'PrintScreen',
  NumpadAdd: 'NumpadAdd',
  NumpadSubtract: 'NumpadSubtract',
  NumpadMultiply: 'NumpadMultiply',
  NumpadDivide: 'NumpadDivide',
  NumpadDecimal: 'NumpadDecimal',
};

/**
 * KeyboardEvent'i `@tauri-apps/plugin-global-shortcut` accelerator biçimine çevirir
 * (örn. `Ctrl+Shift+M`, `F9`, `Alt+Space`). Yalnızca modifiye tuşuna basıldıysa `null` döner.
 */
export function keyboardEventToAccelerator(e: KeyboardEvent): string | null {
  if (MODIFIER_CODES.has(e.code) || e.key === 'Control' || e.key === 'Shift' || e.key === 'Alt' || e.key === 'Meta') {
    return null;
  }

  let mainKey: string | null = null;

  if (/^Key([A-Z])$/.test(e.code)) {
    mainKey = e.code.slice(3);
  } else if (/^Digit([0-9])$/.test(e.code)) {
    mainKey = e.code.slice(5);
  } else if (/^Numpad([0-9])$/.test(e.code)) {
    mainKey = `Numpad${e.code.slice(6)}`;
  } else if (/^F([1-9]|1[0-9]|2[0-4])$/.test(e.code)) {
    mainKey = e.code;
  } else if (SPECIAL_CODE_MAP[e.code]) {
    mainKey = SPECIAL_CODE_MAP[e.code];
  } else if (e.key && e.key.length === 1 && e.key !== ' ') {
    mainKey = e.key.toUpperCase();
  }

  if (!mainKey) return null;

  const mods: string[] = [];
  if (e.ctrlKey) mods.push('Ctrl');
  if (e.altKey) mods.push('Alt');
  if (e.shiftKey) mods.push('Shift');
  if (e.metaKey) mods.push('Super');

  return mods.length > 0 ? `${mods.join('+')}+${mainKey}` : mainKey;
}

const ACTION_LABELS: Record<KeybindAction, string> = {
  toggleMute: 'Mikrofonu Sustur / Aç',
  toggleDeafen: 'Sağırlaştır / Aç',
  pushToTalk: 'Bas-Konuş (Push-to-Talk)',
};

function createKeybindsStore() {
  const store = writable<KeybindMap>(loadStoredKeybinds());
  const registeredByAction: Partial<Record<KeybindAction, string>> = {};
  let initialized = false;
  let capturing = false;
  let pttHeld = false;

  async function registerActionShortcut(action: KeybindAction, accelerator: string): Promise<void> {
    if (!isTauriRuntime()) return;
    const { register, unregister, isRegistered } = await import('@tauri-apps/plugin-global-shortcut');

    try {
      if (await isRegistered(accelerator)) {
        await unregister(accelerator).catch(() => {});
      }
    } catch { /* ignore pre-check errors */ }

    await register(accelerator, (event) => {
      if (capturing) return;

      if (action === 'toggleMute') {
        if (event.state === 'Pressed') {
          void mediaStore.toggleMute();
        }
      } else if (action === 'toggleDeafen') {
        if (event.state === 'Pressed') {
          void mediaStore.toggleDeafen();
        }
      } else if (action === 'pushToTalk') {
        if (event.state === 'Pressed') {
          if (pttHeld) return;
          pttHeld = true;
          void mediaStore.pttPress();
        } else if (event.state === 'Released') {
          if (!pttHeld) return;
          pttHeld = false;
          void mediaStore.pttRelease();
        }
      }
    });

    registeredByAction[action] = accelerator;
  }

  async function unregisterActionShortcut(action: KeybindAction): Promise<void> {
    const existing = registeredByAction[action];
    if (!existing) return;
    delete registeredByAction[action];
    if (action === 'pushToTalk' && pttHeld) {
      pttHeld = false;
      void mediaStore.pttRelease();
    }
    if (!isTauriRuntime()) return;
    try {
      const { unregister } = await import('@tauri-apps/plugin-global-shortcut');
      await unregister(existing);
    } catch { /* ignore cleanup errors */ }
  }

  return {
    subscribe: store.subscribe,

    setCapturing(active: boolean) {
      capturing = active;
    },

    async init(): Promise<void> {
      if (initialized) return;
      initialized = true;
      const saved = loadStoredKeybinds();
      store.set(saved);

      if (!isTauriRuntime()) return;

      const actions: KeybindAction[] = ['toggleMute', 'toggleDeafen', 'pushToTalk'];
      for (const action of actions) {
        const accel = saved[action];
        if (!accel) continue;
        try {
          await registerActionShortcut(action, accel);
        } catch {
          toastStore.warning(`"${ACTION_LABELS[action]}" kısayolu (${accel}) kaydedilemedi; başka bir uygulama kullanıyor olabilir.`);
        }
      }
    },

    async setBinding(action: KeybindAction, accelerator: string | null): Promise<boolean> {
      const current = get(store);
      const prev = current[action];

      if (accelerator) {
        const conflict = (Object.keys(current) as KeybindAction[]).find(
          (k) => k !== action && current[k]?.toLowerCase() === accelerator.toLowerCase(),
        );
        if (conflict) {
          toastStore.error(`"${accelerator}" kısayolu zaten "${ACTION_LABELS[conflict]}" için atanmış.`);
          return false;
        }
      }

      if (prev === accelerator) return true;

      await unregisterActionShortcut(action);

      if (!accelerator) {
        const next: KeybindMap = { ...current, [action]: null };
        store.set(next);
        saveStoredKeybinds(next);
        return true;
      }

      try {
        await registerActionShortcut(action, accelerator);
        const next: KeybindMap = { ...current, [action]: accelerator };
        store.set(next);
        saveStoredKeybinds(next);
        toastStore.success(`"${ACTION_LABELS[action]}" kısayolu kaydedildi: ${accelerator}`);
        return true;
      } catch {
        // Eski kısayolu geri yükle
        if (prev) {
          await registerActionShortcut(action, prev).catch(() => {});
        }
        toastStore.error(`"${accelerator}" kısayolu sistemde kaydedilemedi. Başka bir tuş kombinasyonu deneyin.`);
        return false;
      }
    },

    async clearBinding(action: KeybindAction): Promise<void> {
      await unregisterActionShortcut(action);
      const current = get(store);
      if (current[action] === null) return;
      const next: KeybindMap = { ...current, [action]: null };
      store.set(next);
      saveStoredKeybinds(next);
      toastStore.info(`"${ACTION_LABELS[action]}" kısayolu temizlendi.`);
    },

    async destroy(): Promise<void> {
      initialized = false;
      pttHeld = false;
      const actions: KeybindAction[] = ['toggleMute', 'toggleDeafen', 'pushToTalk'];
      for (const action of actions) {
        await unregisterActionShortcut(action);
      }
    },
  };
}

export const keybindsStore = createKeybindsStore();
