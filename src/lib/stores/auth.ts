/**
 * veilanon auth store
 * Manages identity state without exposing private keys to the store.
 */
import { writable, derived } from 'svelte/store';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import type { IdentityInfo, IdentityHint } from '$lib/api/tauri';
import { spaceStore } from './spaces';
import { messageStore } from './messages';
import { friendsStore } from './friends';
import { uiStore } from './ui';
import { toastStore, resetNotificationStore } from './notifications';
import { draftStore } from './drafts';
import { privacySettingsStore } from './privacySettings';
import { clearAvatarCache } from '$lib/components/ui/Avatar.svelte';
import { clearBannerCache } from '$lib/components/ui/BannerImage.svelte';
import { clearAllRecentMedia } from '$lib/utils/recentMedia';
import { resetActivityStore } from './activity';
import { clearMediaBlobCache } from './mediaBlobCache';
import { clearMemberListCache } from './memberListCache';
import { runSessionCleanup } from './sessionCleanup';

export type { IdentityInfo };

interface AuthState {
  isAuthenticated: boolean;
  identity: IdentityInfo | null;
  identityHint: IdentityHint | null;
  loading: boolean;
  error: string | null;
  dmPrivacy: 'everyone' | 'friends' | 'same_server' | 'nobody';
}

const initialState: AuthState = {
  isAuthenticated: false,
  identity: null,
  identityHint: null,
  loading: false,
  error: null,
  dmPrivacy: 'everyone',
};

function resetAllStores() {
  if (typeof localStorage !== 'undefined') {
    try {
      const toRemove: string[] = [];
      for (let i = 0; i < localStorage.length; i++) {
        const k = localStorage.key(i);
        if (!k) continue;
        if (
          k.startsWith('veilanon_msg_cache_') ||
          k.startsWith('veil_last_channel_') ||
          k === 'veil_server_folders' ||
          k === 'veil_hidden_dm_ids' ||
          k === 'veilanon_hidden_dms' ||
          k === 'veilanon_dm_privacy' ||
          k === 'veilanon_notifications_history_v1' ||
          k === 'ldchat_muted_channels' ||
          k === 'ldchat_muted_spaces' ||
          k === 'veilanon-settings-tab' ||
          k === 'veilanon-pending-deeplink' ||
          k.startsWith('veil_voice_vol_') ||
          k.startsWith('veil_screen_vol_')
        ) {
          toRemove.push(k);
        }
      }
      for (const k of toRemove) {
        localStorage.removeItem(k);
      }
    } catch { /* ignored */ }
  }
  resetNotificationStore();
  spaceStore.reset();
  messageStore.reset();
  friendsStore.reset();
  draftStore.clearAll();
  privacySettingsStore.reset();
  clearAvatarCache();
  clearBannerCache();
  clearAllRecentMedia();
  resetActivityStore();
  clearMediaBlobCache();
  clearMemberListCache();
  runSessionCleanup();
  uiStore.navigate(null, null);
  uiStore.closeModal();
  uiStore.resetThemeToDefault();
}

function createAuthStore() {
  const { subscribe, set, update } = writable<AuthState>(initialState);

  if (typeof window !== 'undefined') {
    listen('auth:unauthenticated', () => {
      set(initialState);
      resetAllStores();
      void loadIdentityHint();
    }).catch(() => {});
  }

  async function loadIdentityHint() {
    try {
      const hint = await invoke<IdentityHint>('get_identity_hint');
      update(s => ({ ...s, identityHint: hint }));
      return hint;
    } catch {
      update(s => ({ ...s, identityHint: null }));
      return null;
    }
  }

  return {
    subscribe,

    async initialize() {
      update(s => ({ ...s, loading: true }));
      try {
        const auto = await invoke<IdentityInfo | null>('try_auto_unlock');
        if (auto) {
          uiStore.loadUserTheme(auto.id);
          update(s => ({
            ...s,
            isAuthenticated: true,
            identity: auto,
            loading: false,
            error: null,
          }));
          void this.refreshRemoteProfile();
          return;
        }
      } catch { /* proceed to manual login */ }
      resetAllStores();
      await loadIdentityHint();
      update(s => ({ ...s, loading: false }));
    },

    async getIdentityHint() {
      return loadIdentityHint();
    },

    /** Kendi profilini Supabase'ten yeniden çeker ve kimlik durumuna uygular. */
    async refreshRemoteProfile() {
      try {
        const { socialApi } = await import('$lib/api/tauri');
        const p = await socialApi.refreshProfile();
        update(s => {
          if (!s.identity) return s;
          const next = { ...s.identity };
          if (p.displayName) next.displayName = p.displayName;
          if (p.username) next.username = p.username;
          if (p.avatarHash) next.avatarHash = p.avatarHash;
          if (p.bannerHash) next.bannerHash = p.bannerHash;
          if (p.profileGradient !== undefined) next.profileGradient = p.profileGradient ?? null;
          if (p.totalGameSeconds !== undefined) {
            next.totalGameSeconds = Math.max(next.totalGameSeconds ?? 0, p.totalGameSeconds);
          }
          if (p.totalMusicSeconds !== undefined) {
            next.totalMusicSeconds = Math.max(next.totalMusicSeconds ?? 0, p.totalMusicSeconds);
          }
          if (p.showActivityBadges !== undefined) {
            next.showActivityBadges = p.showActivityBadges;
          }
          if (p.uniqueGamesCount !== undefined) {
            next.uniqueGamesCount = Math.max(next.uniqueGamesCount ?? 0, p.uniqueGamesCount);
          }
          if (p.uniqueArtistsCount !== undefined) {
            next.uniqueArtistsCount = Math.max(next.uniqueArtistsCount ?? 0, p.uniqueArtistsCount);
          }
          return { ...s, identity: next };
        });
      } catch { /* best-effort: yerel durum korunur */ }
    },

    /** One-click login from an OS-keyring saved account; password stays in Rust. */
    async loginWithSavedAccount(username: string, rememberSession = false) {
      update(s => ({ ...s, loading: true, error: null }));
      try {
        const response = await invoke<IdentityInfo>('login_with_saved_account', {
          username,
          rememberSession,
        });
        if (rememberSession) {
          const auto = await invoke<boolean>('has_auto_unlock').catch(() => false);
          if (!auto) toastStore.warning('Oturum otomatik açma bu cihazda etkinleştirilemedi.');
        }
        uiStore.loadUserTheme(response.id);
        update(s => ({
          ...s,
          isAuthenticated: true,
          identity: response,
          loading: false,
          error: null,
        }));
        void this.refreshRemoteProfile();
        return response;
      } catch (err) {
        const error = String(err);
        update(s => ({ ...s, loading: false, error }));
        throw new Error(error);
      }
    },

    async createIdentity(username: string, displayName: string, passphrase: string, rememberMe = false) {
      update(s => ({ ...s, loading: true, error: null }));
      try {
        const response = await invoke<IdentityInfo>('create_identity', {
          input: { username, displayName, passphrase }
        });
        if (rememberMe) {
          await invoke('set_auto_unlock', { enabled: true, passphrase }).catch(() => {});
        }
        uiStore.loadUserTheme(response.id);
        update(s => ({
          ...s,
          isAuthenticated: true,
          identity: response,
          loading: false,
          error: null,
        }));
        void this.refreshRemoteProfile();
        return response;
      } catch (err) {
        const error = String(err);
        update(s => ({ ...s, loading: false, error }));
        throw new Error(error);
      }
    },

    async loginWithCredentials(username: string, passphrase: string, rememberMe = false, savePassword = false) {
      update(s => ({ ...s, loading: true, error: null }));
      try {
        const response = await invoke<IdentityInfo>('login_with_credentials', {
          input: { username, passphrase, saveCredentialsOnDevice: savePassword }
        });
        if (rememberMe) {
          await invoke('set_auto_unlock', { enabled: true, passphrase }).catch(() => {
            toastStore.warning('Oturum otomatik açma bu cihazda etkinleştirilemedi.');
          });
        }
        if (savePassword) {
          const saved = await invoke<Array<{ accountKey: string }>>('list_saved_accounts').catch(() => []);
          if (!saved.some((row) => row.accountKey === username.trim().toLowerCase())) {
            toastStore.warning('Şifre bu cihazda güvenli olarak saklanamadı.');
          }
        } else {
          await invoke('forget_saved_account', { username }).catch(() => {});
        }
        uiStore.loadUserTheme(response.id);
        update(s => ({
          ...s,
          isAuthenticated: true,
          identity: response,
          loading: false,
          error: null,
        }));
        void this.refreshRemoteProfile();
        return response;
      } catch (err) {
        const error = String(err);
        update(s => ({ ...s, loading: false, error }));
        throw new Error(error);
      }
    },

    async loadIdentity(passphrase: string, rememberMe = false, savePassword = false) {
      update(s => ({ ...s, loading: true, error: null }));
      try {
        const response = await invoke<IdentityInfo>('load_identity', { passphrase });
        if (rememberMe) {
          await invoke('set_auto_unlock', { enabled: true, passphrase }).catch(() => {
            toastStore.warning('Oturum otomatik açma bu cihazda etkinleştirilemedi.');
          });
        }
        if (savePassword) {
          await invoke('remember_current_account', { passphrase }).catch(() => {
            toastStore.warning('Şifre bu cihazda güvenli olarak saklanamadı.');
          });
        }
        uiStore.loadUserTheme(response.id);
        update(s => ({
          ...s,
          isAuthenticated: true,
          identity: response,
          loading: false,
          error: null,
        }));
        return response;
      } catch (err) {
        const error = String(err);
        update(s => ({ ...s, loading: false, error }));
        throw new Error(error);
      }
    },

    async recoverIdentity(recoveryCode: string, newPassphrase: string, username?: string) {
      update(s => ({ ...s, loading: true, error: null }));
      try {
        const response = await invoke<IdentityInfo>('recover_identity', {
          recoveryCode,
          newPassphrase,
          username: username || null,
        });
        uiStore.loadUserTheme(response.id);
        update(s => ({
          ...s,
          isAuthenticated: true,
          identity: response,
          loading: false,
          error: null,
        }));
        void this.refreshRemoteProfile();
        return response;
      } catch (err) {
        const error = String(err);
        update(s => ({ ...s, loading: false, error }));
        throw new Error(error);
      }
    },

    async signOut() {
      await invoke('set_auto_unlock', { enabled: false }).catch(() => {});
      await invoke('sign_out');
      set(initialState);
      resetAllStores();
      // Re-read the hint so the onboarding screen doesn't offer "create a new
      // identity" for a device that already has one.
      await loadIdentityHint();
    },

    /**
     * Factory-reset the device: wipes the local identity, keychain and all
     * local data WITHOUT requiring the passphrase. Irreversible — the UI must
     * show a double confirmation before calling this.
     */
    async resetIdentity() {
      await invoke('reset_identity');
      set(initialState);
      resetAllStores();
      await loadIdentityHint();
    },

    updateIdentity(partial: Partial<IdentityInfo>) {
      update(s => {
        // Spread-merge keeps every omitted field; bannerHash is pinned
        // explicitly so `undefined` in a partial can never drop the banner.
        const identity = s.identity
          ? {
              ...s.identity,
              ...partial,
              bannerHash: partial.bannerHash !== undefined ? partial.bannerHash : s.identity.bannerHash,
              avatarHash: partial.avatarHash !== undefined ? partial.avatarHash : s.identity.avatarHash,
              profileGradient:
                partial.profileGradient !== undefined
                  ? partial.profileGradient
                  : s.identity.profileGradient,
              totalGameSeconds:
                partial.totalGameSeconds !== undefined
                  ? partial.totalGameSeconds
                  : s.identity.totalGameSeconds,
              totalMusicSeconds:
                partial.totalMusicSeconds !== undefined
                  ? partial.totalMusicSeconds
                  : s.identity.totalMusicSeconds,
              showActivityBadges:
                partial.showActivityBadges !== undefined
                  ? partial.showActivityBadges
                  : s.identity.showActivityBadges,
              uniqueGamesCount:
                partial.uniqueGamesCount !== undefined
                  ? partial.uniqueGamesCount
                  : s.identity.uniqueGamesCount,
              uniqueArtistsCount:
                partial.uniqueArtistsCount !== undefined
                  ? partial.uniqueArtistsCount
                  : s.identity.uniqueArtistsCount,
            }
          : s.identity;
        const hint = s.identityHint
          ? {
              ...s.identityHint,
              ...(partial.displayName !== undefined ? { displayName: partial.displayName } : {}),
              ...(partial.username !== undefined ? { username: partial.username } : {}),
              ...(partial.avatarHash !== undefined ? { avatarHash: partial.avatarHash } : {}),
              ...(partial.bannerHash !== undefined ? { bannerHash: partial.bannerHash } : {}),
            }
          : s.identityHint;
        return { ...s, identity, identityHint: hint };
      });
    },

    setDmPrivacy(privacy: AuthState['dmPrivacy']) {
      update(s => ({ ...s, dmPrivacy: privacy }));
      try {
        localStorage.setItem('veilanon_dm_privacy', privacy);
      } catch { /* ignored */ }
      import('$lib/api/tauri').then(({ settingsApi }) =>
        settingsApi.get().then(s => settingsApi.update({ ...s, dmPrivacy: privacy }))
      ).catch(() => {});
    },

    clearError() {
      update(s => ({ ...s, error: null }));
    },
  };
}

export const authStore = createAuthStore();
