/**
 * UI state store — panels, modals, themes
 */
import { get, writable } from 'svelte/store';
import { spaceStore } from './spaces';
import { presenceApi } from '$lib/api/tauri';
import { applyThemeTokensToDom, applyCustomCssNode } from '$lib/utils/theme-apply';
import { sanitizeCss } from '$lib/utils/css-sanitizer';
import { DEFAULT_THEME_ID, resolveThemePreference } from '$lib/utils/themePreferenceMigration';
import {
  nextCallSidebarOverride,
  reconcileCallSidebarOverride,
  type CallSidebarOverride,
} from '$lib/utils/callSidebarVisibility';

let navGen = 0;

export type Theme = 'dark' | 'light' | 'system';
export type Presence = 'online' | 'away' | 'dnd' | 'offline' | 'invisible';
export type Modal =
  | 'settings'
  | 'create-space'
  | 'create-channel'
  | 'create-group-dm'
  | 'invite'
  | 'user-profile'
  | 'channel-settings'
  | 'channel-edit'
  | 'space-settings'
  | 'role-editor'
  | 'screen-share-picker'
  | null;

export interface BgPlaylistItem {
  id: string;
  url: string;
  type: 'image' | 'video';
  title?: string;
}

/** Playback mode of the active background playlist. */
export type PlaybackMode = 'sequential' | 'shuffle' | 'timed';

/** A user-named background playlist ('uzay', 'arabalar', …). */
export interface NamedPlaylist {
  id: string;
  name: string;
  items: BgPlaylistItem[];
  createdAt: string;
}

interface UiState {
  theme: Theme;
  presetThemeId: string;
  customThemeName: string;
  customCss: string;
  customCssEnabled: boolean;
  customBgImage: string;
  customBgVideo: string;
  customBgOpacity: number;
  messageBackdropBlur: number;
  bgPlaylist: BgPlaylistItem[];
  playlists: NamedPlaylist[];
  activePlaylistId: string;
  playbackMode: PlaybackMode;
  playbackIntervalSec: number;
  activeSpaceId: string | null;
  activeChannelId: string | null;
  activeDmId: string | null;
  showMemberList: boolean;
  showVoiceMemberList: boolean;
  showDmProfile: boolean;
  /** Temporary manual right-sidebar override scoped to the active call session (never persisted). */
  callSidebarOverride: CallSidebarOverride | null;
  showChannelList: boolean;
  quickSwitcherOpen: boolean;
  watchTogetherOpen: boolean;
  openModal: Modal;
  modalData: unknown;
  compactMode: boolean;
  sidebarCollapsed: boolean;
  settingsTab: string;
  /** Current presence — drives every avatar dot and the status menu. */
  presence: Presence;
  /** Custom confirmation dialog (replaces window.confirm / webview prompts). */
  confirmDialog: { title: string; message: string; confirmLabel: string; danger: boolean } | null;
  /** Custom single-input dialog (replaces window.prompt / webview prompts). */
  inputDialog: { title: string; message: string; placeholder: string; secret: boolean; confirmLabel: string; defaultValue: string } | null;
  /** Reply target shown above the message input (per-channel, cleared on send). */
  replyTo: { channelId: string; messageId: string; author: string; content: string } | null;
}

let activeUserId: string | null = null;
const PRESET_THEME_MIGRATED_KEY = 'veilanon-preset-default-migrated-v1';
const PRESET_THEME_USER_SELECTED_KEY = 'veilanon-preset-user-selected-v1';
let timedLoop: ReturnType<typeof setInterval> | null = null;
function restartTimedLoop(state: UiState) {
  if (timedLoop) { clearInterval(timedLoop); timedLoop = null; }
  if (state.playbackMode !== 'timed') return;
  const playlist = state.playlists.find(p => p.id === state.activePlaylistId) ?? state.playlists[0];
  if (!playlist || playlist.items.length <= 1) return;
  const intervalMs = Math.max(10000, (state.playbackIntervalSec || 30) * 1000);
  timedLoop = setInterval(() => {
    if (typeof document !== 'undefined' && document.hidden) return;
    try { uiStore.advancePlayback(); } catch {}
  }, intervalMs);
}

function userBgKey(key: string, uid?: string | null): string {
  const id = uid || activeUserId;
  return id ? `${key}_${id}` : key;
}

function loadShowDmProfile(): boolean {
  if (typeof window === 'undefined') return true;
  try {
    const stored = localStorage.getItem('ldchat_show_dm_profile');
    if (stored === 'true') return true;
    if (stored === 'false') return false;
  } catch { /* ignored */ }
  return window.innerWidth >= 1100;
}

function createUiStore() {
  const { subscribe, set, update } = writable<UiState>({
    theme: 'dark',
    presetThemeId: DEFAULT_THEME_ID,
    customThemeName: 'Kişisel Tema',
    customCss: '',
    customCssEnabled: false,
    customBgImage: '',
    customBgVideo: '',
    customBgOpacity: 0.26,
    messageBackdropBlur: 8,
    bgPlaylist: [],
    playlists: [],
    activePlaylistId: '',
    playbackMode: 'sequential',
    playbackIntervalSec: 30,
    activeSpaceId: null,
    activeChannelId: null,
    activeDmId: null,
    showMemberList: true,
    showVoiceMemberList: true,
    showDmProfile: loadShowDmProfile(),
    callSidebarOverride: null,
    showChannelList: true,
    quickSwitcherOpen: false,
    watchTogetherOpen: false,
    openModal: null,
    modalData: null,
    compactMode: false,
    sidebarCollapsed: false,
    settingsTab: 'account',
    presence: 'online',
    confirmDialog: null,
    inputDialog: null,
    replyTo: null,
  });

  let confirmResolver: ((value: boolean) => void) | null = null;
  let inputResolver: ((value: string | null) => void) | null = null;

  function persistPlaylists(s: UiState, playlists: NamedPlaylist[], activeId: string): UiState {
    const next: UiState = {
      ...s,
      playlists,
      activePlaylistId: activeId,
      bgPlaylist: playlists.find(p => p.id === activeId)?.items ?? [],
    };
    if (activeUserId) {
      localStorage.setItem(userBgKey('veilanon-playlists'), JSON.stringify(playlists));
      localStorage.setItem(userBgKey('veilanon-active-playlist'), activeId);
    }
    return next;
  }

  function loadNamedPlaylists(userId: string | null): { playlists: NamedPlaylist[]; activeId: string } {
    let playlists: NamedPlaylist[] = [];
    try {
      const raw = localStorage.getItem(userBgKey('veilanon-playlists', userId));
      if (raw) {
        const parsed: unknown = JSON.parse(raw);
        if (Array.isArray(parsed)) {
          playlists = parsed.filter(
            (p): p is NamedPlaylist =>
              Boolean(p) && typeof (p as NamedPlaylist).id === 'string' && Array.isArray((p as NamedPlaylist).items)
          );
        }
      }
    } catch { /* corrupt storage — start fresh */ }

    let activeId = localStorage.getItem(userBgKey('veilanon-active-playlist', userId)) || '';

    // Legacy single-playlist migration → default 'Genel' playlist. Idempotent:
    // after the first run the playlists key is non-empty and this branch is skipped.
    if (playlists.length === 0) {
      let legacyItems: BgPlaylistItem[] = [];
      try {
        const rawLegacy = localStorage.getItem(userBgKey('veilanon-bg-playlist', userId));
        if (rawLegacy) {
          const parsedLegacy: unknown = JSON.parse(rawLegacy);
          if (Array.isArray(parsedLegacy)) legacyItems = parsedLegacy as BgPlaylistItem[];
        }
      } catch { /* ignored */ }
      const fallback: NamedPlaylist = {
        id: crypto.randomUUID(),
        name: 'Genel',
        items: legacyItems,
        createdAt: new Date().toISOString(),
      };
      playlists = [fallback];
      activeId = fallback.id;
      if (userId) {
        localStorage.setItem(userBgKey('veilanon-playlists', userId), JSON.stringify(playlists));
        localStorage.setItem(userBgKey('veilanon-active-playlist', userId), activeId);
      }
    }

    if (!playlists.some(p => p.id === activeId)) activeId = playlists[0].id;
    return { playlists, activeId };
  }

  function refreshDomTheme(state: UiState) {
    if (typeof document === 'undefined') return;

    const resolvedMode = state.theme === 'system'
      ? (window.matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'light')
      : state.theme;

    document.documentElement.setAttribute('data-theme', resolvedMode);

    const isDark = resolvedMode === 'dark';
    const accent = localStorage.getItem('veilanon-accent');
    const amoled = localStorage.getItem('veilanon-amoled') === 'true';

    applyThemeTokensToDom(state.presetThemeId, isDark, amoled, accent);
    applyCustomCssNode(state.customCss, state.customCssEnabled);

    document.documentElement.style.setProperty('--veil-msg-blur', `${state.messageBackdropBlur ?? 8}px`);
    document.documentElement.setAttribute(
      'data-has-custom-bg',
      Boolean(state.customBgImage || state.customBgVideo) ? 'true' : 'false'
    );
  }

  return {
    subscribe,

    loadUserTheme(userId: string | null) {
      activeUserId = userId;
      if (!userId) {
        this.resetThemeToDefault();
        return;
      }
      const storedTheme = (localStorage.getItem(userBgKey('veilanon-theme', userId)) || localStorage.getItem('veilanon-theme') || 'dark') as Theme;
      const userPresetKey = userBgKey('veilanon-preset', userId);
      const userPreset = localStorage.getItem(userPresetKey);
      const storedPresetRaw = userPreset || localStorage.getItem('veilanon-preset');
      const presetMigrationKey = userBgKey(PRESET_THEME_MIGRATED_KEY, userId);
      const presetSelectedKey = userBgKey(PRESET_THEME_USER_SELECTED_KEY, userId);
      const presetUserSelected = localStorage.getItem(presetSelectedKey) === '1'
        || localStorage.getItem(PRESET_THEME_USER_SELECTED_KEY) === '1';
      const presetMigrationDone = localStorage.getItem(presetMigrationKey) === '1';
      const storedPreset = resolveThemePreference(storedPresetRaw, presetUserSelected, presetMigrationDone);
      if (!presetMigrationDone) localStorage.setItem(presetMigrationKey, '1');
      if (!userPreset || userPreset !== storedPreset) localStorage.setItem(userPresetKey, storedPreset);
      const storedAccent = localStorage.getItem(userBgKey('veilanon-accent', userId)) || localStorage.getItem('veilanon-accent') || null;
      const storedAmoled = (localStorage.getItem(userBgKey('veilanon-amoled', userId)) || localStorage.getItem('veilanon-amoled')) === 'true';
      const storedImage = localStorage.getItem(userBgKey('veilanon-bg-image', userId)) || '';
      const storedVideo = localStorage.getItem(userBgKey('veilanon-bg-video', userId)) || '';
      const storedOpacity = parseFloat(localStorage.getItem(userBgKey('veilanon-bg-opacity', userId)) || '0.26');
      const storedBlur = parseFloat(localStorage.getItem(userBgKey('veilanon-msg-blur', userId)) || '8');
      
      let storedPlaylist: BgPlaylistItem[] = [];
      try {
        const raw = localStorage.getItem(userBgKey('veilanon-bg-playlist', userId));
        if (raw) storedPlaylist = JSON.parse(raw);
      } catch { /* ignored */ }

      const { playlists, activeId } = loadNamedPlaylists(userId);
      const storedModeRaw = localStorage.getItem(userBgKey('veilanon-playback-mode', userId));
      const storedMode: PlaybackMode =
        storedModeRaw === 'shuffle' || storedModeRaw === 'timed' ? storedModeRaw : 'sequential';
      const storedInterval = parseInt(localStorage.getItem(userBgKey('veilanon-playback-interval', userId)) || '', 10);

      // refreshDomTheme global anahtarı okur; per-user vurguyu da oraya yansıt.
      if (storedAccent) {
        localStorage.setItem('veilanon-accent', storedAccent);
      }

      update(s => {
        const next = {
          ...s,
          theme: storedTheme,
          presetThemeId: storedPreset,
          customBgImage: storedImage,
          customBgVideo: storedVideo,
          customBgOpacity: isNaN(storedOpacity) ? 0.26 : storedOpacity,
          messageBackdropBlur: isNaN(storedBlur) ? 8 : storedBlur,
          bgPlaylist: storedPlaylist,
          playlists,
          activePlaylistId: activeId,
          playbackMode: storedMode,
          playbackIntervalSec: Number.isFinite(storedInterval) && storedInterval > 0 ? storedInterval : 30,
        };
        refreshDomTheme(next);
        restartTimedLoop(next);
        return next;
      });
    },

    resetThemeToDefault() {
      activeUserId = null;
      update(s => {
        const next = {
          ...s,
          customBgImage: '',
          customBgVideo: '',
          customBgOpacity: 0.26,
          messageBackdropBlur: 8,
          bgPlaylist: [],
        };
        refreshDomTheme(next);
        return next;
      });
    },

    setTheme(theme: Theme) {
      update(s => {
        const next = { ...s, theme };
        localStorage.setItem('veilanon-theme', theme);
        if (activeUserId) localStorage.setItem(userBgKey('veilanon-theme'), theme);
        // Tema değişiminde eski vurgu sıfırlanır; manuel vurgu sonraki tema değişimine dek geçerli olur.
        localStorage.removeItem('veilanon-accent');
        if (activeUserId) localStorage.removeItem(userBgKey('veilanon-accent'));
        refreshDomTheme(next);
        return next;
      });
    },

    setPresetTheme(presetThemeId: string, userSelected = true, previouslySelected = false) {
      if (userSelected || previouslySelected) {
        localStorage.setItem(PRESET_THEME_USER_SELECTED_KEY, '1');
        if (activeUserId) localStorage.setItem(userBgKey(PRESET_THEME_USER_SELECTED_KEY), '1');
      }
      localStorage.setItem(PRESET_THEME_MIGRATED_KEY, '1');
      if (activeUserId) localStorage.setItem(userBgKey(PRESET_THEME_MIGRATED_KEY), '1');
      update(s => {
        const next = { ...s, presetThemeId };
        localStorage.setItem('veilanon-preset', presetThemeId);
        if (activeUserId) localStorage.setItem(userBgKey('veilanon-preset'), presetThemeId);
        // Hazır tema değişiminde vurgu temayla uyumlanır; manuel vurgu sonraki değişime dek geçerli.
        localStorage.removeItem('veilanon-accent');
        if (activeUserId) localStorage.removeItem(userBgKey('veilanon-accent'));
        refreshDomTheme(next);
        return next;
      });
    },

    setAccentColor(color: string | null) {
      if (!color) {
        localStorage.removeItem('veilanon-accent');
        if (activeUserId) localStorage.removeItem(userBgKey('veilanon-accent'));
      } else {
        localStorage.setItem('veilanon-accent', color);
        if (activeUserId) localStorage.setItem(userBgKey('veilanon-accent'), color);
      }
      update(s => {
        refreshDomTheme(s);
        return s;
      });
    },

    setAmoledMode(enabled: boolean) {
      if (enabled) {
        localStorage.setItem('veilanon-amoled', 'true');
        if (activeUserId) localStorage.setItem(userBgKey('veilanon-amoled'), 'true');
      } else {
        localStorage.removeItem('veilanon-amoled');
        if (activeUserId) localStorage.removeItem(userBgKey('veilanon-amoled'));
      }
      update(s => {
        refreshDomTheme(s);
        return s;
      });
    },

    setCustomCss(css: string) {
      const sanitized = sanitizeCss(css);
      update(s => {
        const next = { ...s, customCss: sanitized.safe };
        localStorage.setItem('veilanon-custom-css', sanitized.safe);
        if (activeUserId) localStorage.setItem(userBgKey('veilanon-custom-css'), sanitized.safe);
        refreshDomTheme(next);
        return next;
      });
    },

    toggleCustomCss(enabled: boolean) {
      update(s => {
        const next = { ...s, customCssEnabled: enabled };
        localStorage.setItem('veilanon-custom-css-enabled', enabled ? 'true' : 'false');
        if (activeUserId) localStorage.setItem(userBgKey('veilanon-custom-css-enabled'), enabled ? 'true' : 'false');
        refreshDomTheme(next);
        return next;
      });
    },

    setCustomBackground(image: string, video: string, opacity: number) {
      const clampedOpacity = Math.max(0, Math.min(1.0, opacity));
      update(s => {
        const next = {
          ...s,
          customBgImage: image,
          customBgVideo: video,
          customBgOpacity: clampedOpacity,
        };
        localStorage.setItem(userBgKey('veilanon-bg-image'), image);
        localStorage.setItem(userBgKey('veilanon-bg-video'), video);
        localStorage.setItem(userBgKey('veilanon-bg-opacity'), String(clampedOpacity));
        refreshDomTheme(next);
        return next;
      });
    },

    setMessageBlur(blur: number) {
      const clampedBlur = Math.max(0, Math.min(30, blur));
      update(s => {
        const next = { ...s, messageBackdropBlur: clampedBlur };
        localStorage.setItem(userBgKey('veilanon-msg-blur'), String(clampedBlur));
        refreshDomTheme(next);
        return next;
      });
    },

    setPlaylists(playlists: NamedPlaylist[]) {
      update(s => {
        const activeId = playlists.some(p => p.id === s.activePlaylistId)
          ? s.activePlaylistId
          : (playlists[0]?.id ?? '');
        return persistPlaylists(s, playlists, activeId);
      });
    },

    setActivePlaylist(id: string) {
      update(s => {
        if (!s.playlists.some(p => p.id === id)) return s;
        return persistPlaylists(s, s.playlists, id);
      });
    },

    addPlaylist(name: string) {
      const clean = name.trim().slice(0, 40);
      if (!clean) return;
      update(s => {
        const pl: NamedPlaylist = { id: crypto.randomUUID(), name: clean, items: [], createdAt: new Date().toISOString() };
        return persistPlaylists(s, [...s.playlists, pl], pl.id);
      });
    },

    renamePlaylist(id: string, name: string) {
      const clean = name.trim().slice(0, 40);
      if (!clean) return;
      update(s => {
        const playlists = s.playlists.map(p => (p.id === id ? { ...p, name: clean } : p));
        return persistPlaylists(s, playlists, s.activePlaylistId);
      });
    },

    deletePlaylist(id: string) {
      update(s => {
        if (s.playlists.length <= 1) return s;
        const idx = s.playlists.findIndex(p => p.id === id);
        if (idx === -1) return s;
        const playlists = s.playlists.filter(p => p.id !== id);
        const activeId = s.activePlaylistId === id ? playlists[Math.max(0, idx - 1)].id : s.activePlaylistId;
        return persistPlaylists(s, playlists, activeId);
      });
    },

    addToPlaylist(playlistId: string, item: BgPlaylistItem) {
      update(s => {
        const playlists = s.playlists.map(p =>
          p.id === playlistId ? { ...p, items: [...p.items.filter(i => i.url !== item.url), item] } : p
        );
        return persistPlaylists(s, playlists, s.activePlaylistId);
      });
    },

    removePlaylistItem(playlistId: string, itemId: string) {
      update(s => {
        const playlists = s.playlists.map(p =>
          p.id === playlistId ? { ...p, items: p.items.filter(i => i.id !== itemId) } : p
        );
        return persistPlaylists(s, playlists, s.activePlaylistId);
      });
    },

    renamePlaylistItem(id: string, title: string) {
      const clean = title.trim().slice(0, 60);
      if (!clean) return;
      update(s => {
        const playlists = s.playlists.map(p =>
          p.id === s.activePlaylistId
            ? { ...p, items: p.items.map(i => (i.id === id ? { ...i, title: clean } : i)) }
            : p
        );
        return persistPlaylists(s, playlists, s.activePlaylistId);
      });
    },

    setPlaybackMode(mode: PlaybackMode) {
      update(s => {
        localStorage.setItem(userBgKey('veilanon-playback-mode'), mode);
        const next = { ...s, playbackMode: mode };
        restartTimedLoop(next);
        return next;
      });
    },

    setPlaybackIntervalSec(sec: number) {
      const clamped = Math.max(5, Math.min(3600, Math.round(sec)));
      update(s => {
        localStorage.setItem(userBgKey('veilanon-playback-interval'), String(clamped));
        const next = { ...s, playbackIntervalSec: clamped };
        restartTimedLoop(next);
        return next;
      });
    },

    advancePlayback() {
      update(s => {
        const playlist = s.playlists.find(p => p.id === s.activePlaylistId) ?? s.playlists[0];
        if (!playlist || playlist.items.length === 0) return s;
        const curUrl = s.customBgImage || s.customBgVideo;
        const curIdx = playlist.items.findIndex(p => p.url === curUrl);
        let nextIdx: number;
        if (s.playbackMode === 'shuffle' && playlist.items.length > 1) {
          do {
            nextIdx = Math.floor(Math.random() * playlist.items.length);
          } while (nextIdx === curIdx);
        } else {
          nextIdx = (curIdx + 1) % playlist.items.length;
        }
        const target = playlist.items[nextIdx];
        if (!target) return s;
        const img = target.type === 'image' ? target.url : '';
        const vid = target.type === 'video' ? target.url : '';
        const next = {
          ...s,
          customBgImage: img,
          customBgVideo: vid,
        };
        localStorage.setItem(userBgKey('veilanon-bg-image'), img);
        localStorage.setItem(userBgKey('veilanon-bg-video'), vid);
        refreshDomTheme(next);
        return next;
      });
    },

    setCustomThemeName(customThemeName: string) {
      update(s => {
        localStorage.setItem('veilanon-custom-theme-name', customThemeName);
        if (activeUserId) localStorage.setItem(userBgKey('veilanon-custom-theme-name'), customThemeName);
        return { ...s, customThemeName };
      });
    },

    clearMediaOnError() {
      update(s => {
        localStorage.removeItem(userBgKey('veilanon-bg-image'));
        localStorage.removeItem(userBgKey('veilanon-bg-video'));
        const next = { ...s, customBgImage: '', customBgVideo: '' };
        refreshDomTheme(next);
        return next;
      });
    },

    resetCustomLayer() {
      update(s => {
        localStorage.removeItem('veilanon-custom-css');
        localStorage.removeItem('veilanon-custom-css-enabled');
        localStorage.removeItem(userBgKey('veilanon-bg-image'));
        localStorage.removeItem(userBgKey('veilanon-bg-video'));
        localStorage.removeItem(userBgKey('veilanon-bg-opacity'));
        localStorage.removeItem('veilanon-custom-theme-name');
        const next = {
          ...s,
          customThemeName: 'Kişisel Tema',
          customCss: '',
          customCssEnabled: false,
          customBgImage: '',
          customBgVideo: '',
          customBgOpacity: 0.26,
        };
        refreshDomTheme(next);
        return next;
      });
    },

    initTheme() {
      const storedTheme = (localStorage.getItem('veilanon-theme') as Theme) || 'dark';
      const storedPresetRaw = localStorage.getItem('veilanon-preset');
      const storedPreset = resolveThemePreference(
        storedPresetRaw,
        localStorage.getItem(PRESET_THEME_USER_SELECTED_KEY) === '1',
        localStorage.getItem(PRESET_THEME_MIGRATED_KEY) === '1',
      );
      if (localStorage.getItem(PRESET_THEME_MIGRATED_KEY) !== '1') {
        localStorage.setItem(PRESET_THEME_MIGRATED_KEY, '1');
      }
      if (storedPresetRaw !== storedPreset) localStorage.setItem('veilanon-preset', storedPreset);
      const customCss = localStorage.getItem('veilanon-custom-css') || '';
      const customCssEnabled = localStorage.getItem('veilanon-custom-css-enabled') === 'true';
      const customBgImage = activeUserId ? (localStorage.getItem(userBgKey('veilanon-bg-image')) || '') : '';
      const customBgVideo = activeUserId ? (localStorage.getItem(userBgKey('veilanon-bg-video')) || '') : '';
      const storedOpacity = parseFloat(localStorage.getItem(userBgKey('veilanon-bg-opacity')) || '0.26');
      const customThemeName = localStorage.getItem('veilanon-custom-theme-name') || 'Kişisel Tema';
      const { playlists, activeId } = loadNamedPlaylists(activeUserId);
      const normalizeSettingsTab = (tab: string | null | undefined): string => {
        if (!tab) return 'account';
        if (tab === 'security' || tab === 'messaging-permissions') return 'privacy';
        if (tab === 'windows' || tab === 'developer') return 'system';
        return tab;
      };
      const restoredSettingsTab = normalizeSettingsTab(localStorage.getItem('veilanon-settings-tab'));

      update(s => {
        const next = {
          ...s,
          theme: storedTheme,
          presetThemeId: storedPreset,
          customThemeName,
          customCss,
          customCssEnabled,
          customBgImage,
          customBgVideo,
          customBgOpacity: isNaN(storedOpacity) ? 0.26 : storedOpacity,
          playlists,
          activePlaylistId: activeId,
          bgPlaylist: playlists.find(p => p.id === activeId)?.items ?? [],
          settingsTab: restoredSettingsTab || s.settingsTab,
        };
        refreshDomTheme(next);
        restartTimedLoop(next);
        return next;
      });
    },

    navigate(spaceId: string | null, channelId: string | null) {
      navGen += 1;
      if (spaceId && channelId) {
        try {
          localStorage.setItem(`veil_last_channel_${spaceId}`, channelId);
        } catch { /* storage full */ }
      }
      update(s => ({
        ...s,
        activeSpaceId: spaceId,
        activeChannelId: channelId,
        activeDmId: null,
      }));
    },

    async navigateSpace(spaceId: string) {
      const myGen = ++navGen;
      let targetChannelId: string | null = null;
      try {
        targetChannelId = localStorage.getItem(`veil_last_channel_${spaceId}`);
      } catch { /* ignored */ }

      // Synchronously pick existing channels if already loaded in memory to prevent <Home /> flash
      const inMemoryChannels = get(spaceStore).channelsBySpace[spaceId] ?? [];

      if (!targetChannelId && inMemoryChannels.length > 0) {
        const defaultText = inMemoryChannels.find(c => c.channelType === 'text' && (c.name.toLowerCase() === 'genel' || c.name.toLowerCase() === 'general'))
          ?? inMemoryChannels.find(c => c.channelType === 'text')
          ?? inMemoryChannels[0];
        targetChannelId = defaultText?.id ?? null;
      }

      update(s => ({
        ...s,
        activeSpaceId: spaceId,
        activeChannelId: targetChannelId,
        activeDmId: null,
      }));

      const channels = await spaceStore.loadChannels(spaceId);
      if (myGen !== navGen) return;
      if (channels && channels.length > 0) {
        if (!targetChannelId || !channels.some(c => c.id === targetChannelId)) {
          const defaultText = channels.find(c => c.channelType === 'text' && (c.name.toLowerCase() === 'genel' || c.name.toLowerCase() === 'general' || c.name.toLowerCase() === 'welcome' || c.name.toLowerCase() === 'hosgeldiniz'))
            ?? channels.find(c => c.channelType === 'text')
            ?? channels[0];
          targetChannelId = defaultText?.id ?? null;
          if (targetChannelId) {
            try {
              localStorage.setItem(`veil_last_channel_${spaceId}`, targetChannelId);
            } catch { /* ignored */ }
          }
          update(s => {
            if (myGen !== navGen || s.activeSpaceId !== spaceId || s.activeDmId !== null) {
              return s;
            }
            return {
              ...s,
              activeChannelId: targetChannelId,
            };
          });
        }
      }
    },

    navigateDm(dmId: string) {
      navGen += 1;
      update(s => ({
        ...s,
        activeSpaceId: null,
        activeChannelId: null,
        activeDmId: dmId,
      }));
    },

    openModal(modal: Modal, data?: unknown) {
      update(s => {
        const normalizeTab = (t: string) =>
          t === 'security' || t === 'messaging-permissions'
            ? 'privacy'
            : t === 'windows' || t === 'developer'
              ? 'system'
              : t;
        const tab = (data as { tab?: string } | null)?.tab;
        if (tab && modal === 'settings') {
          const normalized = normalizeTab(tab);
          localStorage.setItem('veilanon-settings-tab', normalized);
          return { ...s, openModal: modal, modalData: data ?? null, settingsTab: normalized };
        }
        if (modal === 'settings') {
          const restored = localStorage.getItem('veilanon-settings-tab');
          if (restored) {
            const normalized = normalizeTab(restored);
            if (normalized !== restored) localStorage.setItem('veilanon-settings-tab', normalized);
            return { ...s, openModal: modal, modalData: data ?? null, settingsTab: normalized };
          }
        }
        return { ...s, openModal: modal, modalData: data ?? null };
      });
    },

    closeModal() {
      update(s => ({ ...s, openModal: null, modalData: null }));
    },

    toggleMemberList() {
      update(s => ({ ...s, showMemberList: !s.showMemberList }));
    },

    toggleVoiceMemberList() {
      update(s => ({ ...s, showVoiceMemberList: !s.showVoiceMemberList }));
    },

    setVoiceMemberList(open: boolean) {
      update(s => ({ ...s, showVoiceMemberList: open }));
    },

    toggleWatchTogether() {
      update(s => ({ ...s, watchTogetherOpen: !s.watchTogetherOpen }));
    },

    setWatchTogetherOpen(open: boolean) {
      update(s => ({ ...s, watchTogetherOpen: open }));
    },

    toggleDmProfile() {
      update(s => {
        const next = !s.showDmProfile;
        try { localStorage.setItem('ldchat_show_dm_profile', next ? 'true' : 'false'); } catch { /* ignored */ }
        return { ...s, showDmProfile: next };
      });
    },

    setDmProfile(open: boolean) {
      try { localStorage.setItem('ldchat_show_dm_profile', open ? 'true' : 'false'); } catch { /* ignored */ }
      update(s => ({ ...s, showDmProfile: open }));
    },

    toggleCallSidebarOverride(callChannelId: string) {
      update(s => ({
        ...s,
        callSidebarOverride: nextCallSidebarOverride({
          currentOverride: s.callSidebarOverride,
          activeCallChannelId: callChannelId,
        }),
      }));
    },

    syncCallSidebarOverride(isInCall: boolean, callChannelId: string | null) {
      update(s => {
        const next = reconcileCallSidebarOverride({
          currentOverride: s.callSidebarOverride,
          isInCall,
          callChannelId,
        });
        if (next === s.callSidebarOverride) return s;
        return { ...s, callSidebarOverride: next };
      });
    },

    openQuickSwitcher() {
      update(s => ({ ...s, quickSwitcherOpen: true }));
    },

    closeQuickSwitcher() {
      update(s => ({ ...s, quickSwitcherOpen: false }));
    },

    toggleQuickSwitcher() {
      update(s => ({ ...s, quickSwitcherOpen: !s.quickSwitcherOpen }));
    },

    toggleChannelList() {
      update(s => ({ ...s, showChannelList: !s.showChannelList }));
    },

    setSettingsTab(tab: string) {
      const normalized =
        tab === 'security' || tab === 'messaging-permissions'
          ? 'privacy'
          : tab === 'windows' || tab === 'developer'
            ? 'system'
            : tab;
      localStorage.setItem('veilanon-settings-tab', normalized);
      update(s => ({ ...s, settingsTab: normalized }));
    },

    setPresence(presence: Presence) {
      update(s => ({ ...s, presence }));
      presenceApi.update(presence).catch(() => {});
    },

    setCompactMode(compact: boolean) {
      update(s => ({ ...s, compactMode: compact }));
      document.documentElement.setAttribute('data-compact', compact ? 'true' : 'false');
    },

    /** Promise-based confirmation — renders ConfirmDialog instead of the
     *  browser/webview confirm(). */
    confirm(message: string, opts: { title?: string; confirmLabel?: string; danger?: boolean } = {}) {
      return new Promise<boolean>((resolve) => {
        confirmResolver = resolve;
        update(s => ({
          ...s,
          confirmDialog: {
            title: opts.title ?? 'Onayla',
            message,
            confirmLabel: opts.confirmLabel ?? 'Onayla',
            danger: opts.danger ?? false,
          },
        }));
      });
    },

    resolveConfirm(value: boolean) {
      confirmResolver?.(value);
      confirmResolver = null;
      update(s => ({ ...s, confirmDialog: null }));
    },

    /** Promise-based single-input prompt — replaces window.prompt. */
    promptInput(message: string, opts: { title?: string; placeholder?: string; secret?: boolean; confirmLabel?: string; defaultValue?: string } = {}) {
      return new Promise<string | null>((resolve) => {
        inputResolver = resolve;
        update(s => ({
          ...s,
          inputDialog: {
            title: opts.title ?? 'Giriş',
            message,
            placeholder: opts.placeholder ?? '',
            secret: opts.secret ?? false,
            confirmLabel: opts.confirmLabel ?? 'Tamam',
            defaultValue: opts.defaultValue ?? '',
          },
        }));
      });
    },

    resolveInput(value: string | null) {
      inputResolver?.(value);
      inputResolver = null;
      update(s => ({ ...s, inputDialog: null }));
    },

    setReplyTo(replyTo: { channelId: string; messageId: string; author: string; content: string } | null) {
      update(s => ({ ...s, replyTo }));
    },

    clearReplyIfChannel(channelId: string) {
      update(s => {
        if (s.replyTo && s.replyTo.channelId === channelId) {
          return { ...s, replyTo: null };
        }
        return s;
      });
    },
  };
}

export const uiStore = createUiStore();
