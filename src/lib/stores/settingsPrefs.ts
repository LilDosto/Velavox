import { writable } from 'svelte/store';
import {
  APP_THEME_STORAGE_KEY,
  APP_THEME_TONE_STORAGE_KEY,
  DEFAULT_APP_THEME_ID,
  applyAppTheme,
  getAppTheme,
} from '$lib/constants/appThemes';
import { resolveThemePreference } from '$lib/utils/themePreferenceMigration';

export type ContentFilterLevel = 'show' | 'blur' | 'block';
export type SpamFilterMode = 'all' | 'non_friends' | 'none';
export type ProfileDiscoverability = 'everyone' | 'friends' | 'nobody';
export type ReactionNotifyMode = 'all' | 'own_messages' | 'off';
export type InGameDmFilter = 'all' | 'same_game' | 'none';
export type InputProfile = 'voice_isolation' | 'studio' | 'custom';
export type AvSubsystem = 'standard' | 'legacy' | 'experimental';

export interface IgnoredUserEntry {
  userId: string;
  username: string;
  displayName: string;
}

export interface CustomKeybindEntry {
  id: string;
  action: string;
  shortcut: string;
  enabled: boolean;
}

export interface SettingsPrefsState {
  // App Theme (device UI theme; profile gradient lives on the user profile)
  appThemeId: string;

  // Privacy additions
  profileDiscoverability: ProfileDiscoverability;
  profileActivityShare: boolean;
  callE2eeEnabled: boolean;
  callE2eeVerifyPrompt: boolean;

  // Messaging Permissions
  dmFilterFriends: ContentFilterLevel;
  dmFilterOthers: ContentFilterLevel;
  serverChannelFilter: ContentFilterLevel;
  ageRestrictedDmCommands: boolean;
  spamFilterMode: SpamFilterMode;
  dmScopeSpaceId: string;
  allowMessageRequests: boolean;
  friendReqEveryone: boolean;
  friendReqMutualFriends: boolean;
  friendReqServerMembers: boolean;
  friendReqCustomMessage: boolean;
  inGameDmEnabled: boolean;
  inGameDmFilter: InGameDmFilter;
  ignoredUsers: IgnoredUserEntry[];

  // Notifications additions
  taskbarFlash: boolean;
  notifyUpcomingEvents: boolean;
  notifyFriendProfileUpdate: boolean;
  reactionNotifyMode: ReactionNotifyMode;
  soundCurrentChannelMessage: boolean;
  soundIncomingRing: boolean;
  unreadBadgeEnabled: boolean;
  emailMissedMessages: boolean;
  emailSecurityAlerts: boolean;
  emailProductUpdates: boolean;
  pushInactivityTimeoutMin: '1' | '5' | '10' | '15';
  notifyThreadReplies: boolean;

  // Audio & Video additions
  inputProfile: InputProfile;
  autoInputSensitivity: boolean;
  manualInputThreshold: number;
  soundboardIncomingVolume: number;
  entranceSoundSpaceId: string;
  entranceSoundId: string;
  attenuationPercent: number;
  hardwareAcceleration: boolean;
  audioDiagnostics: boolean;
  avSubsystem: AvSubsystem;

  // Custom Keybinds
  customKeybinds: CustomKeybindEntry[];
}

const STORAGE_KEY = 'ldchat_settings_prefs_v1';
export const LEGACY_THEME_MIGRATED_KEY = 'ldchat_legacy_theme_migrated_v1';
export const APP_THEME_DEFAULT_MIGRATED_KEY = 'ldchat_app_theme_default_migrated_v1';
export const APP_THEME_USER_SELECTED_KEY = 'ldchat_app_theme_user_selected_v1';

export function scrubLegacyThemeOverrides(force = false): void {
  if (typeof localStorage === 'undefined') return;
  try {
    if (!force && localStorage.getItem(LEGACY_THEME_MIGRATED_KEY) === '1') return;
    const toRemove: string[] = [];
    for (let i = 0; i < localStorage.length; i += 1) {
      const k = localStorage.key(i);
      if (!k) continue;
      if (
        k === 'veilanon-accent' ||
        k === 'veilanon-amoled' ||
        k.startsWith('veilanon-accent:') ||
        k.startsWith('veilanon-amoled:')
      ) {
        toRemove.push(k);
      }
    }
    for (const k of toRemove) {
      localStorage.removeItem(k);
    }
    localStorage.setItem(LEGACY_THEME_MIGRATED_KEY, '1');
  } catch { /* storage unavailable */ }
}

export const DEFAULT_SETTINGS_PREFS: SettingsPrefsState = {
  // App Theme
  appThemeId: DEFAULT_APP_THEME_ID,

  // Privacy additions
  profileDiscoverability: 'everyone',
  profileActivityShare: true,
  callE2eeEnabled: true,
  callE2eeVerifyPrompt: true,

  // Messaging Permissions
  dmFilterFriends: 'show',
  dmFilterOthers: 'blur',
  serverChannelFilter: 'show',
  ageRestrictedDmCommands: false,
  spamFilterMode: 'non_friends',
  dmScopeSpaceId: 'all',
  allowMessageRequests: true,
  friendReqEveryone: true,
  friendReqMutualFriends: true,
  friendReqServerMembers: true,
  friendReqCustomMessage: true,
  inGameDmEnabled: true,
  inGameDmFilter: 'all',
  ignoredUsers: [],

  // Notifications additions
  taskbarFlash: true,
  notifyUpcomingEvents: true,
  notifyFriendProfileUpdate: false,
  reactionNotifyMode: 'own_messages',
  soundCurrentChannelMessage: true,
  soundIncomingRing: true,
  unreadBadgeEnabled: true,
  emailMissedMessages: false,
  emailSecurityAlerts: true,
  emailProductUpdates: false,
  pushInactivityTimeoutMin: '5',
  notifyThreadReplies: true,

  // Audio & Video additions
  inputProfile: 'voice_isolation',
  autoInputSensitivity: true,
  manualInputThreshold: -45,
  soundboardIncomingVolume: 80,
  entranceSoundSpaceId: 'all',
  entranceSoundId: 'none',
  attenuationPercent: 20,
  hardwareAcceleration: true,
  audioDiagnostics: false,
  avSubsystem: 'standard',

  // Custom Keybinds
  customKeybinds: [],
};

function isEnum<T extends string>(val: unknown, allowed: readonly T[], fallback: T): T {
  return typeof val === 'string' && (allowed as readonly string[]).includes(val) ? (val as T) : fallback;
}

function isBool(val: unknown, fallback: boolean): boolean {
  return typeof val === 'boolean' ? val : fallback;
}

function isStr(val: unknown, fallback: string): string {
  return typeof val === 'string' && val.trim().length > 0 ? val : fallback;
}

function isNum(val: unknown, min: number, max: number, fallback: number): number {
  return typeof val === 'number' && Number.isFinite(val) ? Math.min(max, Math.max(min, val)) : fallback;
}

function migrateReactionNotifyMode(raw: unknown, fallback: ReactionNotifyMode): ReactionNotifyMode {
  if (raw === 'dm_only') return 'own_messages';
  if (raw === 'never') return 'off';
  return isEnum(raw, ['all', 'own_messages', 'off'] as const, fallback);
}

function loadPrefs(): SettingsPrefsState {
  if (typeof localStorage === 'undefined') return { ...DEFAULT_SETTINGS_PREFS };
  scrubLegacyThemeOverrides();
  try {
    const raw = localStorage.getItem(STORAGE_KEY);
    const p = raw ? JSON.parse(raw) as Partial<SettingsPrefsState> : {};
    const d = DEFAULT_SETTINGS_PREFS;
    const manualTheme = localStorage.getItem(APP_THEME_USER_SELECTED_KEY) === '1';
    const themeMigrationDone = localStorage.getItem(APP_THEME_DEFAULT_MIGRATED_KEY) === '1';
    const storedThemeId = isStr(p.appThemeId, localStorage.getItem(APP_THEME_STORAGE_KEY) || d.appThemeId);
    const appThemeId = resolveThemePreference(storedThemeId, manualTheme, themeMigrationDone);
    if (!themeMigrationDone) localStorage.setItem(APP_THEME_DEFAULT_MIGRATED_KEY, '1');
    if (localStorage.getItem(APP_THEME_STORAGE_KEY) !== appThemeId) {
      localStorage.setItem(APP_THEME_STORAGE_KEY, appThemeId);
      localStorage.setItem(APP_THEME_TONE_STORAGE_KEY, getAppTheme(appThemeId).tone);
    }
    if (!raw) return { ...d, appThemeId };

    const ignoredUsers: IgnoredUserEntry[] = Array.isArray(p.ignoredUsers)
      ? p.ignoredUsers.filter(
          (u): u is IgnoredUserEntry =>
            !!u &&
            typeof u === 'object' &&
            typeof u.userId === 'string' &&
            typeof u.username === 'string' &&
            typeof u.displayName === 'string'
        )
      : [];

    const customKeybinds: CustomKeybindEntry[] = Array.isArray(p.customKeybinds)
      ? p.customKeybinds.filter(
          (k): k is CustomKeybindEntry =>
            !!k &&
            typeof k === 'object' &&
            typeof k.id === 'string' &&
            typeof k.action === 'string' &&
            typeof k.shortcut === 'string' &&
            typeof k.enabled === 'boolean'
        )
      : [];

    const loaded: SettingsPrefsState = {
      appThemeId,
      profileDiscoverability: isEnum(p.profileDiscoverability, ['everyone', 'friends', 'nobody'] as const, d.profileDiscoverability),
      profileActivityShare: isBool(p.profileActivityShare, d.profileActivityShare),
      callE2eeEnabled: isBool(p.callE2eeEnabled, d.callE2eeEnabled),
      callE2eeVerifyPrompt: isBool(p.callE2eeVerifyPrompt, d.callE2eeVerifyPrompt),

      dmFilterFriends: isEnum(p.dmFilterFriends, ['show', 'blur', 'block'] as const, d.dmFilterFriends),
      dmFilterOthers: isEnum(p.dmFilterOthers, ['show', 'blur', 'block'] as const, d.dmFilterOthers),
      serverChannelFilter: isEnum(p.serverChannelFilter, ['show', 'blur', 'block'] as const, d.serverChannelFilter),
      ageRestrictedDmCommands: isBool(p.ageRestrictedDmCommands, d.ageRestrictedDmCommands),
      spamFilterMode: isEnum(p.spamFilterMode, ['all', 'non_friends', 'none'] as const, d.spamFilterMode),
      dmScopeSpaceId: isStr(p.dmScopeSpaceId, d.dmScopeSpaceId),
      allowMessageRequests: isBool(p.allowMessageRequests, d.allowMessageRequests),
      friendReqEveryone: isBool(p.friendReqEveryone, d.friendReqEveryone),
      friendReqMutualFriends: isBool(p.friendReqMutualFriends, d.friendReqMutualFriends),
      friendReqServerMembers: isBool(p.friendReqServerMembers, d.friendReqServerMembers),
      friendReqCustomMessage: isBool(p.friendReqCustomMessage, d.friendReqCustomMessage),
      inGameDmEnabled: isBool(p.inGameDmEnabled, d.inGameDmEnabled),
      inGameDmFilter: isEnum(p.inGameDmFilter, ['all', 'same_game', 'none'] as const, d.inGameDmFilter),
      ignoredUsers,

      taskbarFlash: isBool(p.taskbarFlash, d.taskbarFlash),
      notifyUpcomingEvents: isBool(p.notifyUpcomingEvents, d.notifyUpcomingEvents),
      notifyFriendProfileUpdate: isBool(p.notifyFriendProfileUpdate, d.notifyFriendProfileUpdate),
      reactionNotifyMode: migrateReactionNotifyMode(p.reactionNotifyMode, d.reactionNotifyMode),
      soundCurrentChannelMessage: isBool(p.soundCurrentChannelMessage, d.soundCurrentChannelMessage),
      soundIncomingRing: isBool(p.soundIncomingRing, d.soundIncomingRing),
      unreadBadgeEnabled: isBool(p.unreadBadgeEnabled, d.unreadBadgeEnabled),
      emailMissedMessages: isBool(p.emailMissedMessages, d.emailMissedMessages),
      emailSecurityAlerts: isBool(p.emailSecurityAlerts, d.emailSecurityAlerts),
      emailProductUpdates: isBool(p.emailProductUpdates, d.emailProductUpdates),
      pushInactivityTimeoutMin: isEnum(p.pushInactivityTimeoutMin, ['1', '5', '10', '15'] as const, d.pushInactivityTimeoutMin),
      notifyThreadReplies: isBool(p.notifyThreadReplies, d.notifyThreadReplies),

      inputProfile: isEnum(p.inputProfile, ['voice_isolation', 'studio', 'custom'] as const, d.inputProfile),
      autoInputSensitivity: isBool(p.autoInputSensitivity, d.autoInputSensitivity),
      manualInputThreshold: isNum(p.manualInputThreshold, -80, 0, d.manualInputThreshold),
      soundboardIncomingVolume: isNum(p.soundboardIncomingVolume, 0, 100, d.soundboardIncomingVolume),
      entranceSoundSpaceId: isStr(p.entranceSoundSpaceId, d.entranceSoundSpaceId),
      entranceSoundId: isStr(p.entranceSoundId, d.entranceSoundId),
      attenuationPercent: isNum(p.attenuationPercent, 0, 100, d.attenuationPercent),
      hardwareAcceleration: isBool(p.hardwareAcceleration, d.hardwareAcceleration),
      audioDiagnostics: isBool(p.audioDiagnostics, d.audioDiagnostics),
      avSubsystem: isEnum(p.avSubsystem, ['standard', 'legacy', 'experimental'] as const, d.avSubsystem),

      customKeybinds,
    };
    if (p.appThemeId !== appThemeId) savePrefs(loaded);
    return loaded;
  } catch {
    return { ...DEFAULT_SETTINGS_PREFS };
  }
}

function savePrefs(state: SettingsPrefsState): void {
  if (typeof localStorage === 'undefined') return;
  try {
    localStorage.setItem(STORAGE_KEY, JSON.stringify(state));
  } catch { /* storage unavailable */ }
}

function createSettingsPrefsStore() {
  const { subscribe, update } = writable<SettingsPrefsState>(loadPrefs());

  function mutate(updater: (s: SettingsPrefsState) => SettingsPrefsState): void {
    update((s) => {
      const next = updater(s);
      savePrefs(next);
      return next;
    });
  }

  return {
    subscribe,

    update(patch: Partial<SettingsPrefsState>): void {
      if (patch.appThemeId !== undefined) {
        try {
          localStorage.setItem(APP_THEME_USER_SELECTED_KEY, '1');
        } catch { /* storage unavailable */ }
        scrubLegacyThemeOverrides(true);
        applyAppTheme(patch.appThemeId);
      }
      mutate((s) => ({ ...s, ...patch }));
    },

    removeIgnoredUser(userId: string): void {
      mutate((s) => ({
        ...s,
        ignoredUsers: s.ignoredUsers.filter((u) => u.userId !== userId),
      }));
    },

    addCustomKeybind(entry: CustomKeybindEntry): void {
      mutate((s) => ({
        ...s,
        customKeybinds: [...s.customKeybinds, entry],
      }));
    },

    updateCustomKeybind(id: string, patch: Partial<CustomKeybindEntry>): void {
      mutate((s) => ({
        ...s,
        customKeybinds: s.customKeybinds.map((k) => (k.id === id ? { ...k, ...patch } : k)),
      }));
    },

    removeCustomKeybind(id: string): void {
      mutate((s) => ({
        ...s,
        customKeybinds: s.customKeybinds.filter((k) => k.id !== id),
      }));
    },

    resetAudioVideoPrefs(): void {
      mutate((s) => ({
        ...s,
        inputProfile: DEFAULT_SETTINGS_PREFS.inputProfile,
        autoInputSensitivity: DEFAULT_SETTINGS_PREFS.autoInputSensitivity,
        manualInputThreshold: DEFAULT_SETTINGS_PREFS.manualInputThreshold,
        soundboardIncomingVolume: DEFAULT_SETTINGS_PREFS.soundboardIncomingVolume,
        entranceSoundSpaceId: DEFAULT_SETTINGS_PREFS.entranceSoundSpaceId,
        entranceSoundId: DEFAULT_SETTINGS_PREFS.entranceSoundId,
        attenuationPercent: DEFAULT_SETTINGS_PREFS.attenuationPercent,
        hardwareAcceleration: DEFAULT_SETTINGS_PREFS.hardwareAcceleration,
        audioDiagnostics: DEFAULT_SETTINGS_PREFS.audioDiagnostics,
        avSubsystem: DEFAULT_SETTINGS_PREFS.avSubsystem,
      }));
    },
  };
}

export const settingsPrefs = createSettingsPrefsStore();
