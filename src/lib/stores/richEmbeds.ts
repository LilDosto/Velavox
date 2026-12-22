import { writable } from 'svelte/store';

const KEY = 'ldchat.richEmbeds.enabled';

function initial(): boolean {
  if (typeof window === 'undefined') return true;
  try {
    return localStorage.getItem(KEY) !== '0';
  } catch {
    return true;
  }
}

const store = writable<boolean>(initial());

export const richEmbedsEnabled = {
  subscribe: store.subscribe,
  set(enabled: boolean) {
    store.set(enabled);
    try {
      localStorage.setItem(KEY, enabled ? '1' : '0');
    } catch {
      // ignore storage failures
    }
  },
};
