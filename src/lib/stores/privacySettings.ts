/**
 * Reactive cache of user privacy toggles from AppSettings so components
 * (typing indicator, link previews, auto media download, etc.) react immediately
 * when the user changes preferences without issuing repeated IPC calls.
 */
import { writable } from 'svelte/store';
import { settingsApi, type AppSettings, type PresenceVisibility } from '$lib/api/tauri';

export interface PrivacySettingsSnapshot {
  presenceVisibility: PresenceVisibility;
  showReadReceipts: boolean;
  showTypingIndicator: boolean;
  autoDownloadMedia: boolean;
  linkPreviews: boolean;
  loaded: boolean;
}

const DEFAULT_SNAPSHOT: PrivacySettingsSnapshot = {
  presenceVisibility: 'contacts_only',
  showReadReceipts: false,
  showTypingIndicator: true,
  autoDownloadMedia: true,
  linkPreviews: false,
  loaded: false,
};

function createPrivacySettingsStore() {
  const { subscribe, set } = writable<PrivacySettingsSnapshot>(DEFAULT_SNAPSHOT);

  function fromAppSettings(s: AppSettings): PrivacySettingsSnapshot {
    return {
      presenceVisibility: s.presenceVisibility ?? 'contacts_only',
      showReadReceipts: Boolean(s.showReadReceipts),
      showTypingIndicator: s.showTypingIndicator !== false,
      autoDownloadMedia: Boolean(s.autoDownloadMedia),
      linkPreviews: Boolean(s.linkPreviews),
      loaded: true,
    };
  }

  async function refresh(): Promise<void> {
    try {
      const s = await settingsApi.get();
      if (s) set(fromAppSettings(s));
    } catch {
      // Never leave `loaded=false` (and any UI waiting on it) stuck forever:
      // fall back to safe defaults outside Tauri or when unauthenticated.
      set({ ...DEFAULT_SNAPSHOT, loaded: true });
    }
  }

  function sync(s: AppSettings | null | undefined): void {
    if (!s) return;
    set(fromAppSettings(s));
  }

  function reset(): void {
    set(DEFAULT_SNAPSHOT);
  }

  if (typeof window !== 'undefined') {
    window.addEventListener('veilanon:settings-updated', () => {
      void refresh();
    });
    void refresh();
  }

  return {
    subscribe,
    refresh,
    sync,
    reset,
  };
}

export const privacySettingsStore = createPrivacySettingsStore();
