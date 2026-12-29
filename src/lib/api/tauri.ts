/**
 * veilanon — typed Tauri IPC wrappers
 * Single source of truth for all `invoke` calls.
 * Tauri 2 maps camelCase JS keys to snake_case Rust params automatically.
 */
import { invoke } from '@tauri-apps/api/core';

// ── Domain types (mirrors Rust structs) ─────────────────────────

export type ChannelType = 'text' | 'voice' | 'category' | 'announcement' | 'forum' | 'dm' | 'group_dm';
export type PresenceStatus = 'online' | 'away' | 'dnd' | 'offline' | 'invisible';
export type FriendStatus = 'friends' | 'pending_incoming' | 'pending_outgoing' | 'blocked' | 'none';
/** Mirrors Rust `NotificationPreview` (snake_case serde). */
export type NotificationPreview = 'full' | 'sender' | 'none';
/** Mirrors Rust `PresenceVisibility` (snake_case serde). */
export type PresenceVisibility = 'everyone' | 'contacts_only' | 'nobody';
/** Mirrors Rust `NoiseSuppressionMode` (snake_case serde). */
export type NoiseSuppressionMode = 'off' | 'webrtc' | 'rnnoise' | 'deepfilternet3';

export interface SpaceInfo {
  id: string;
  name: string;
  iconHash: string | null;
  ownerId: string;
  memberCount: number;
  isOwner: boolean;
  myRoles: string[];
  bannerHash?: string | null;
  description?: string | null;
  /** Bir kez alınabilen özel kısa bağlantı (sahip belirler). */
  customLink?: string | null;
  isPublic?: boolean;
}

export interface ChannelInfo {
  id: string;
  spaceId: string | null;
  name: string;
  channelType: ChannelType;
  position: number;
  isNsfw: boolean;
  isE2ee: boolean;
  unreadCount: number;
  mentioned: boolean;
  mentionCount?: number;
  lastMessageId: string | null;
  lastReadMessageId?: string | null;
  lastReadAt?: number;
  topic?: string | null;
  slowModeSeconds?: number;
  avatarHash?: string | null;
  peerId?: string | null;
  onlineStatus?: string | null;
  permissionOverrides?: ChannelOverrideItem[];
  isPrivate?: boolean;
}

export interface RoleInfo {
  id: string;
  spaceId: string;
  name: string;
  color: string | null;
  permissions: string[];
  position: number;
  isDefault: boolean;
}

export interface ChannelOverrideItem {
  targetId: string;
  targetType: 'role' | 'member';
  allow: string[];
  deny: string[];
}

export interface InviteInfo {
  id: string;
  code: string;
  spaceId: string;
  creatorId: string;
  creatorName: string | null;
  maxUses: number | null;
  usedCount: number;
  uses: number;
  expiresAt: number | null;
  createdAt: number;
  url: string;
}

export interface MemberInfo {
  userId: string;
  username: string;
  displayName: string;
  avatarHash: string | null;
  profileGradient?: string | null;
  roleIds: string[];
  onlineStatus: PresenceStatus;
  /** Bot platform accounts carry a BOT badge. */
  isBot?: boolean;
  timeoutUntil?: number | null;
  totalGameSeconds?: number;
  totalMusicSeconds?: number;
  showActivityBadges?: boolean;
  uniqueGamesCount?: number;
  uniqueArtistsCount?: number;
}

export interface BanInfo {
  userId: string;
  username: string;
  displayName: string;
  bannedBy: string;
  reason: string | null;
  createdAt: number;
}

export interface FriendInfo {
  userId: string;
  username: string;
  displayName: string;
  avatarHash?: string | null;
  profileGradient?: string | null;
  status: FriendStatus;
  onlineStatus: PresenceStatus;
  totalGameSeconds?: number;
  totalMusicSeconds?: number;
  showActivityBadges?: boolean;
  uniqueGamesCount?: number;
  uniqueArtistsCount?: number;
}

export interface IdentityInfo {
  id: string;
  username: string;
  displayName: string;
  avatarHash?: string | null;
  bannerHash?: string | null;
  profileGradient?: string | null;
  totalGameSeconds?: number;
  totalMusicSeconds?: number;
  showActivityBadges?: boolean;
  uniqueGamesCount?: number;
  uniqueArtistsCount?: number;
  bio?: string | null;
  customStatus?: string | null;
  deviceId: string;
  /** DevicePublicIdentity — Rust serializes with snake_case fields (no serde rename). */
  publicKey: {
    dh_public_key: string;
    signing_public_key: string;
    fingerprint: string;
  };
  /** Only returned once at identity creation. */
  recoveryCode?: string | null;
}

export interface IdentityHint {
  hasIdentity: boolean;
  username: string | null;
  displayName: string | null;
  avatarHash: string | null;
  bannerHash?: string | null;
}

export interface MessageInfo {
  id: string;
  channelId: string;
  senderId: string;
  senderName: string | null;
  senderAvatarHash: string | null;
  senderRoleColor: string | null;
  content: string | null;
  messageType: string;
  status: string;
  replyToId: string | null;
  pinned: boolean;
  reactions: Array<{ emoji: string; userIds: string[]; count: number }>;
  attachments: unknown[];
  editedAt: number | null;
  createdAt: number;
  disappearsAt: number | null;
  /** Bot platform payloads — optional, opaque here; normalized in `$lib/bots/api`. */
  embed?: unknown;
  components?: unknown;
  authorIsBot?: boolean;
  senderTotalGameSeconds?: number;
  senderTotalMusicSeconds?: number;
  senderShowActivityBadges?: boolean;
  senderUniqueGamesCount?: number;
  senderUniqueArtistsCount?: number;
}

export interface VoiceJoinResponse {
  token: string;
  url: string;
  roomName: string;
  isE2ee: boolean;
  e2eeScope: string;
  e2eeKey?: string | null;
  mlsEpoch?: number;
}

export interface DeviceInfo {
  id: string;
  name: string;
  os: string;
}

export interface SessionInfo {
  deviceId: string;
  name: string;
  platform?: string;
  lastActiveAt: number;
  isCurrent: boolean;
}

export interface AboutInfo {
  appName: string;
  version: string;
  description: string;
  developer: string;
  developerUrl: string;
  developerGithub: string;
  projectGithub: string;
  supportUrl: string;
  license: string;
  buildDate: string;
  rustVersion: string;
  platform: string;
}

export interface FileInfo {
  fileId: string;
  sizeBytes: number;
  uploadUrl: string | null;
  isEncrypted: boolean;
  r2Key: string | null;
  contentKeyCiphertext?: string | null;
}

export type NetworkProxyMode =
  | 'direct'
  | 'tor'
  | 'custom_socks'
  | 'custom_http'
  | 'wireguard'
  | 'cloudflare_warp'
  | 'shadowsocks';

export interface ShadowsocksSettings {
  server: string;
  port: number;
  method: string;
  password: string;
  uri?: string | null;
  localPort: number;
}

export interface NetworkPrivacySettings {
  mode: NetworkProxyMode;
  proxyHost: string;
  proxyPort: number;
  strictMode: boolean;
  routeAppOnly: boolean;
  customProxyUrl?: string | null;
  wireguardProfile?: string | null;
  shadowsocks?: ShadowsocksSettings | null;
  autoStartTor?: boolean;
  verifyExitNode?: boolean;
  torBridgeType?: string | null;
  activePreset?: string | null;
  wireguardEndpoint?: string | null;
  wireguardPublicKey?: string | null;
  wireguardAllowedIps?: string | null;
}

/**
 * App settings — mirrors `AppSettings` in Rust (`src-tauri/src/state.rs`).
 * Rust uses `#[serde(rename_all = "camelCase", default)]`, so these keys match
 * the wire format exactly and missing fields are defaulted server-side.
 */
export interface AppSettings {
  // Privacy
  presenceVisibility: PresenceVisibility;
  showReadReceipts: boolean;
  showTypingIndicator: boolean;
  autoDownloadMedia: boolean;
  linkPreviews: boolean;
  notificationPreview: NotificationPreview;
  telemetryEnabled: boolean;
  /** Kayıt tarihi profilde görünsün mü? Açıkken herkes görür; kapalıyken yalnızca kendin. */
  showJoinDate: boolean;
  showActivity: boolean;
  /** Ağ & Bağlantı Gizliliği (Tor / SOCKS5 / WireGuard) */
  networkPrivacy?: NetworkPrivacySettings;
  // Appearance
  theme?: string;
  fontSize?: number;
  reduceMotion?: boolean;
  compactMode?: boolean;
  accentColor?: string | null;
  amoledMode?: boolean;
  presetThemeId?: string;
  presetThemeUserSelected?: boolean;
  customThemeName?: string;
  customCss?: string;
  customCssEnabled?: boolean;
  customBgImage?: string;
  customBgVideo?: string;
  customBgOpacity?: number;
  savedThemes?: string;
  // Notifications
  desktopNotifications?: boolean;
  notificationSound?: boolean;
  mentionOnly?: boolean;
  notificationVolume?: number;
  soundMessages?: boolean;
  soundMentions?: boolean;
  soundFriends?: boolean;
  soundCalls?: boolean;
  dndSuppressNotifications?: boolean;
  // Audio/Video
  inputDeviceId?: string | null;
  outputDeviceId?: string | null;
  videoDeviceId?: string | null;
  inputVolume?: number;
  outputVolume?: number;
  noiseSuppression?: boolean;
  noiseSuppressionMode?: NoiseSuppressionMode;
  echoCancellation?: boolean;
  autoGainControl?: boolean;
  pushToTalk?: boolean;
  pushToTalkKey?: string | null;
  mirrorCamera?: boolean;
  // System
  startOnLogin?: boolean;
  minimizeToTray?: boolean;
  closeToTray?: boolean;
  hardwareAcceleration?: boolean;
  language?: string;
  /** Açılışta GitHub'dan sürüm kontrolü. */
  autoUpdateCheck?: boolean;
  /** Bu cihazda parola hatırlanıp açılışta sorulmasın. */
  autoUnlock?: boolean;
  /** DM gizlilik ayarı: herkes, arkadaşlar, aynı sunucu, hiçbiri */
  dmPrivacy?: 'everyone' | 'friends' | 'same_server' | 'nobody';
}

export interface KeyPairResponse {
  publicKey: string;
  keyType: string;
}

// ── Identity & device ────────────────────────────────────────────

const avatarCache = new Map<string, string>();
const avatarInFlight = new Map<string, Promise<string>>();

export const identityApi = {
  setAutoUnlock(enabled: boolean, passphrase?: string) {
    return invoke<void>('set_auto_unlock', { enabled, passphrase });
  },
  hasAutoUnlock() {
    return invoke<boolean>('has_auto_unlock');
  },
  updateProfile(input: {
    displayName: string;
    username?: string;
    avatarHash?: string | null;
    bio?: string | null;
    bannerHash?: string | null;
    profileGradient?: string | null;
    customStatus?: string | null;
    clearAvatar?: boolean;
    clearBanner?: boolean;
    clearProfileGradient?: boolean;
    showActivityBadges?: boolean;
  }) {
    const payload = {
      ...input,
      clearAvatar: input.clearAvatar ?? (input.avatarHash === null ? true : undefined),
      clearBanner: input.clearBanner ?? (input.bannerHash === null ? true : undefined),
      clearProfileGradient:
        input.clearProfileGradient ??
        (input.profileGradient === null || input.profileGradient === 'none' ? true : undefined),
    };
    return invoke<void>('update_profile', { input: payload });
  },
  checkUsernameAvailable(username: string) {
    return invoke<boolean>('check_username_available', { username });
  },
  setAvatar(path: string) {
    return invoke<string>('set_avatar', { path });
  },
  setBanner(path: string) {
    return invoke<string>('set_banner', { path });
  },
  getAvatar(hash: string, refresh = false): Promise<string> {
    if (!hash || typeof hash !== 'string' || !hash.trim()) {
      return Promise.reject(new Error('Empty avatar hash'));
    }
    // Cache-busting retry: drop both the resolved value and any in-flight call
    // so the backend is asked again instead of replaying a bad result.
    if (refresh) {
      avatarCache.delete(hash);
      avatarInFlight.delete(hash);
    }
    const cached = avatarCache.get(hash);
    if (cached) return Promise.resolve(cached);
    const existing = avatarInFlight.get(hash);
    if (existing) return existing;
    const promise = invoke<string>('get_avatar', { hash })
      .then((data) => {
        avatarCache.set(hash, data);
        avatarInFlight.delete(hash);
        return data;
      })
      .catch((err) => {
        avatarInFlight.delete(hash);
        throw err;
      });
    avatarInFlight.set(hash, promise);
    return promise;
  },
  verifyPassphrase(passphrase: string) {
    return invoke<boolean>('verify_passphrase', { passphrase });
  },
  getRecoveryCode(passphrase: string) {
    return invoke<string>('get_recovery_code', { passphrase });
  },
  getDeviceInfo() {
    return invoke<DeviceInfo>('get_device_info');
  },
  listSessions() {
    return invoke<SessionInfo[]>('list_sessions');
  },
  revokeSession(deviceId: string) {
    return invoke<void>('revoke_session', { deviceId });
  },
};

// ── Crypto & verification ────────────────────────────────────────

export const cryptoApi = {
  fingerprint() {
    return invoke<string>('fingerprint');
  },
};

// ── Messages ─────────────────────────────────────────────────────

export const messageApi = {
  edit(messageId: string, content: string) {
    return invoke<MessageInfo>('edit_message', { messageId, newContent: content });
  },
  addReaction(messageId: string, emoji: string) {
    return invoke<void>('add_reaction', { messageId, emoji });
  },
  removeReaction(messageId: string, emoji: string) {
    return invoke<void>('remove_reaction', { messageId, emoji });
  },
  pin(messageId: string) {
    return invoke<void>('pin_message', { messageId });
  },
  unpin(messageId: string) {
    return invoke<void>('unpin_message', { messageId });
  },
  markAsRead(channelId: string, lastReadMessageId?: string | null) {
    return invoke<void>('mark_as_read', {
      channelId,
      lastReadMessageId: lastReadMessageId ?? null,
    });
  },
  syncReadStates() {
    return invoke<number>('sync_read_states');
  },
};

// ── Voice / video (LiveKit) ──────────────────────────────────────

export const voiceApi = {
  getLivekitToken(input: { channelId: string }) {
    return invoke<VoiceJoinResponse>('get_livekit_token', { input });
  },
  setAudioDevice(input: { deviceId: string | null; deviceType?: 'input' | 'output' }) {
    return invoke<void>('set_audio_device', {
      input: { deviceId: input.deviceId, deviceType: input.deviceType ?? 'input' },
    });
  },
  setVideoDevice(input: { deviceId: string | null }) {
    return invoke<void>('set_video_device', { input });
  },
  moveMember(input: {
    spaceId: string;
    targetUserId: string;
    fromChannelId: string;
    targetChannelId: string;
    targetChannelName?: string;
  }) {
    return invoke<void>('move_voice_member', { input });
  },
  moderateMember(input: {
    spaceId: string;
    targetUserId: string;
    action: 'server_mute' | 'server_unmute' | 'server_deafen' | 'server_undeafen' | 'disconnect';
  }) {
    return invoke<void>('moderate_voice_member', { input });
  },
};

export const nativeMediaApi = {
  probeCapabilities() {
    return invoke<import('$lib/utils/screenShareQuality').NativeMediaCapabilities>(
      'native_media_probe_capabilities',
    );
  },
  listSources(includeThumbnails = true, onlyKind?: 'window' | 'monitor') {
    return invoke<import('$lib/utils/screenShareQuality').NativeCaptureSourceList>(
      'native_media_list_sources',
      { includeThumbnails, onlyKind: onlyKind ?? null },
    );
  },
  releasePreviewResources() {
    return invoke<void>('native_media_release_preview_resources');
  },
  startShare(input: {
    channelId: string;
    sourceId: string;
    sourceKind: 'window' | 'monitor';
    sourcePid?: number | null;
    width?: number | null;
    height?: number | null;
    fps: number;
    contentMode: 'motion' | 'detail';
    codecPref?: string | null;
    audioMode: 'app' | 'system' | 'none';
    estimatedUplinkKbps?: number | null;
    e2eeKeyIndex?: number | null;
  }) {
    return invoke<NativeShareStatus>('native_media_start_share', { input });
  },
  stopShare() {
    return invoke<void>('native_media_stop_share');
  },
  updateShareSettings(input: {
    width?: number | null;
    height?: number | null;
    fps: number;
    audioEnabled: boolean;
  }) {
    return invoke<NativeShareStatus>('native_media_update_share_settings', { input });
  },
  requestKeyframe() {
    return invoke<void>('native_media_request_keyframe');
  },
  updateE2eeKey(e2eeKey: string, mlsEpoch: number) {
    return invoke<void>('native_media_update_e2ee_key', { e2eeKey, mlsEpoch });
  },
  getShareStatus() {
    return invoke<NativeShareStatus>('native_media_get_share_status');
  },
  setSecondaryLayer(input: {
    enabled: boolean;
    maxHeight?: number | null;
    fps?: number | null;
  }) {
    return invoke<NativeShareStatus>('native_media_set_secondary_layer', { input });
  },
};

export interface NativeShareStatus {
  active: boolean;
  channelId: string | null;
  sourceId: string | null;
  codec: string | null;
  encoderName: string | null;
  zeroCopyD3d11: boolean;
  audioBackend: string | null;
  width: number;
  height: number;
  fps: number;
  bitrateKbps: number;
  framesEncoded: number;
  keyframesSent: number;
  e2eeEpoch: number;
  secondaryActive?: boolean;
  secondaryWidth?: number;
  secondaryHeight?: number;
  secondaryFps?: number;
  pausedMinimized?: boolean;
  measuredFps?: number;
  measuredBitrateKbps?: number;
}

// ── Files ────────────────────────────────────────────────────────

export const fileApi = {
  upload(input: { path: string; channelId: string; fileName?: string | null; mimeTypeHint?: string | null }) {
    return invoke<FileInfo>('upload_file', { input });
  },
  uploadBytes(input: { bytes: number[] | Uint8Array; channelId: string; fileName?: string | null; mimeTypeHint?: string | null }) {
    const bytesArray = input.bytes instanceof Uint8Array ? Array.from(input.bytes) : input.bytes;
    return invoke<FileInfo>('upload_bytes', {
      input: {
        bytes: bytesArray,
        channelId: input.channelId,
        fileName: input.fileName ?? null,
        mimeTypeHint: input.mimeTypeHint ?? null,
      },
    });
  },
  download(input: { fileId: string; destinationPath: string }) {
    return invoke<string>('download_file', { input });
  },
  getDataUrl(fileId: string) {
    return invoke<string>('get_file_data_url', { fileId });
  },
};

// ── Settings ─────────────────────────────────────────────────────

export interface StartupBehaviorInfo {
  startOnLogin: boolean;
  minimizeToTray: boolean;
}

export const settingsApi = {
  get() {
    return invoke<AppSettings>('get_settings');
  },
  update(newSettings: Partial<AppSettings>) {
    return invoke<AppSettings>('update_settings', { newSettings });
  },
  getAboutInfo() {
    return invoke<AboutInfo>('get_about_info');
  },
  getStartupBehavior() {
    return invoke<StartupBehaviorInfo>('get_startup_behavior');
  },
  setStartupBehavior(startOnLogin: boolean, minimizeToTray: boolean) {
    return invoke<void>('set_startup_behavior', { startOnLogin, minimizeToTray });
  },
};

export interface Diagnostics {
  appVersion: string;
  platform: string;
  supabaseConfigured: boolean;
  supabaseReachable: boolean;
  livekitConfigured: boolean;
  r2Configured: boolean;
  realtimeConnected: boolean;
  messageCount: number;
  friendCount: number;
  spaceCount: number;
  queuedCount: number;
  fileCount: number;
  databaseSizeBytes: number;
  logDirectory: string;
}

export const diagnosticsApi = {
  get() {
    return invoke<Diagnostics>('get_diagnostics');
  },
  getLogDirectory() {
    return invoke<string>('get_log_directory');
  },
  openLogFolder() {
    return invoke<void>('open_log_folder');
  },
};

// ── Data management ──────────────────────────────────────────────

export const dataApi = {
  exportData(outputPath: string) {
    return invoke<string>('export_data', { outputPath });
  },
  importData(input: { archivePath: string; passphrase: string }) {
    return invoke<void>('import_data', { archivePath: input.archivePath, passphrase: input.passphrase });
  },
  clearLocalData(passphrase: string) {
    return invoke<void>('clear_local_data', { passphrase });
  },
};

// ── Spaces (NEW) ─────────────────────────────────────────────────

export const spaceApi = {
  list() {
    return invoke<SpaceInfo[]>('spaces_list');
  },
  banner(spaceId: string) {
    return invoke<string | null>('space_banner', { spaceId });
  },
  create(input: { name: string; iconHash?: string | null; isPublic?: boolean }) {
    return invoke<SpaceInfo>('spaces_create', { input });
  },
  update(input: {
    id: string;
    name?: string;
    iconHash?: string | null;
    bannerHash?: string | null;
    clearIcon?: boolean;
    clearBanner?: boolean;
    description?: string | null;
    isPublic?: boolean;
  }) {
    const payload = {
      ...input,
      clearIcon: input.clearIcon ?? (input.iconHash === null ? true : undefined),
      clearBanner: input.clearBanner ?? (input.bannerHash === null ? true : undefined),
    };
    return invoke<SpaceInfo>('spaces_update', { input: payload });
  },
  setBanner(spaceId: string, path: string) {
    return invoke<string>('spaces_set_banner', { spaceId, path });
  },
  setIcon(spaceId: string, path: string) {
    return invoke<string>('spaces_set_icon', { spaceId, path });
  },
  setCustomLink(spaceId: string, link: string) {
    return invoke<SpaceInfo>('spaces_set_custom_link', { input: { spaceId, link } });
  },
  transferOwnership(spaceId: string, newOwnerId: string) {
    return invoke<SpaceInfo>('spaces_transfer_ownership', { input: { spaceId, newOwnerId } });
  },
  searchPublic(query?: string) {
    return invoke<SpaceInfo[]>('spaces_search_public', { query: query ?? null });
  },
  joinPublic(spaceIdOrLink: string) {
    return invoke<SpaceInfo>('spaces_join_public', { spaceIdOrLink });
  },
  delete(spaceId: string) {
    return invoke<void>('spaces_delete', { spaceId });
  },
  leave(spaceId: string) {
    return invoke<void>('spaces_leave', { spaceId });
  },
  listInvites(spaceId: string) {
    return invoke<InviteInfo[]>('invites_list', { spaceId });
  },
  createInvite(input: {
    spaceId: string;
    maxUses?: number | null;
    expiresInSeconds?: number | null;
    expiresAt?: number | null;
  }) {
    return invoke<InviteInfo>('invites_create', { input });
  },
  revokeInvite(spaceId: string, code: string) {
    return invoke<void>('invites_revoke', { spaceId, code });
  },
};

export const channelApi = {
  list(spaceId: string) {
    return invoke<ChannelInfo[]>('channels_list', { spaceId });
  },
  listAllLocal() {
    return invoke<ChannelInfo[]>('channels_list_all_local');
  },
  create(input: { spaceId: string; name: string; channelType: ChannelType; position?: number; e2ee?: boolean }) {
    return invoke<ChannelInfo>('channels_create', { input });
  },
  update(input: { id: string; name?: string; position?: number; topic?: string; slowModeSeconds?: number; isNsfw?: boolean }) {
    return invoke<ChannelInfo>('channels_update', { input });
  },
  reorder(input: { spaceId: string; channelIds: string[] }) {
    return invoke<ChannelInfo[]>('channels_reorder', { input });
  },
  delete(channelId: string) {
    return invoke<void>('channels_delete', { channelId });
  },
  getOverrides(channelId: string) {
    return invoke<ChannelOverrideItem[]>('channels_get_overrides', { channelId });
  },
  updateOverrides(input: { channelId: string; overrides: ChannelOverrideItem[] }) {
    return invoke<void>('channels_update_overrides', { input });
  },
};

export const roleApi = {
  list(spaceId: string) {
    return invoke<RoleInfo[]>('roles_list', { spaceId });
  },
  listLocal(spaceId: string) {
    return invoke<RoleInfo[]>('roles_list_local', { spaceId });
  },
  create(input: { spaceId: string; name: string; color?: string | null; permissions: string[]; position?: number }) {
    return invoke<RoleInfo>('roles_create', { input });
  },
  update(input: { id: string; name?: string; color?: string | null; permissions?: string[]; position?: number }) {
    return invoke<RoleInfo>('roles_update', { input });
  },
  reorder(input: { spaceId: string; roleIds: string[] }) {
    return invoke<RoleInfo[]>('roles_reorder', { input });
  },
  deleteRole(roleId: string) {
    return invoke<void>('roles_delete', { roleId });
  },
};

export const inviteApi = {
  create(input: {
    spaceId: string;
    maxUses?: number | null;
    expiresInSeconds?: number | null;
    expiresAt?: number | null;
  }) {
    return invoke<InviteInfo>('invites_create', { input });
  },
  redeem(code: string) {
    return invoke<SpaceInfo>('invites_redeem', { code });
  },
};

export const memberApi = {
  list(spaceId: string) {
    return invoke<MemberInfo[]>('members_list', { spaceId });
  },
  listLocal(spaceId: string) {
    return invoke<MemberInfo[]>('members_list_local', { spaceId });
  },
  update(input: { spaceId: string; userId: string; roleIds: string[] }) {
    return invoke<void>('members_update', { input });
  },
  kick(input: { spaceId: string; userId: string; reason?: string | null }) {
    return invoke<void>('spaces_kick_member', { input });
  },
  ban(input: { spaceId: string; userId: string; reason?: string | null }) {
    return invoke<void>('spaces_ban_member', { input });
  },
  unban(input: { spaceId: string; userId: string }) {
    return invoke<void>('spaces_unban_member', { input: { spaceId: input.spaceId, userId: input.userId } });
  },
  timeout(input: { spaceId: string; userId: string; until: number | null }) {
    return invoke<void>('spaces_timeout_member', { input });
  },
  listBans(spaceId: string) {
    return invoke<BanInfo[]>('spaces_bans_list', { spaceId });
  },
};

// ── Friends & DMs (NEW) ──────────────────────────────────────────

export const friendApi = {
  add(input: { username: string }) {
    return invoke<void>('friends_add', { input });
  },
  accept(userId: string) {
    return invoke<void>('friends_accept', { userId });
  },
  reject(userId: string) {
    return invoke<void>('friends_reject', { userId });
  },
  cancel(userId: string) {
    return invoke<void>('friends_cancel', { userId });
  },
  remove(userId: string) {
    return invoke<void>('friends_remove', { userId });
  },
  block(userId: string) {
    return invoke<void>('friends_block', { userId });
  },
  unblock(userId: string) {
    return invoke<void>('friends_unblock', { userId });
  },
  list() {
    return invoke<FriendInfo[]>('friends_list');
  },
};

export const dmApi = {
  list() {
    return invoke<ChannelInfo[]>('dm_list');
  },
  members(channelId: string) {
    return invoke<MemberInfo[]>('channel_members_list', { channelId });
  },
  open(userId: string) {
    return invoke<ChannelInfo>('dm_open', { input: { userId } });
  },
  createGroup(input: { name?: string; memberIds: string[] }) {
    return invoke<ChannelInfo>('group_dm_create', { input });
  },
};

// ── Presence & typing (NEW) ──────────────────────────────────────

export const presenceApi = {
  update(status: PresenceStatus) {
    return invoke<void>('presence_update', { status });
  },
  setTyping(input: { channelId: string; isTyping: boolean }) {
    return invoke<void>('typing_set', { input });
  },
};

export interface UserProfileInfo {
  userId: string;
  username: string;
  displayName: string;
  avatarHash: string | null;
  bio: string | null;
  customStatus?: string | null;
  onlineStatus: PresenceStatus;
  friendStatus: FriendStatus;
  bannerHash?: string | null;
  profileGradient?: string | null;
  totalGameSeconds?: number;
  totalMusicSeconds?: number;
  showActivityBadges?: boolean;
  uniqueGamesCount?: number;
  uniqueArtistsCount?: number;
  /** Kayıt/hesap açma tarihi (unix saniye); showJoinDate kapalıysa yalnızca kendi profilinde. */
  createdAt?: number | null;
  showJoinDate?: boolean;
}

export const socialApi = {
  getUserProfile(userId: string) {
    return invoke<UserProfileInfo>('get_user_profile', { userId });
  },
  refreshProfile() {
    return invoke<UserProfileInfo>('refresh_profile');
  },
  resolveUsername(username: string) {
    return invoke<UserProfileInfo>('resolve_username', { username });
  },
};

// ── GIF search (Tenor / Giphy, keys stay server-side) ───────────────────────

export interface GifResult {
  id: string;
  title: string;
  url: string;
  preview: string;
  width: number;
  height: number;
  provider: string;
}

export const gifApi = {
  search(query: string, limit = 24) {
    return invoke<GifResult[]>('gif_search', { query, limit });
  },
  trending(limit = 24) {
    return invoke<GifResult[]>('gif_trending', { limit });
  },
};

// ── MLS group E2EE ───────────────────────────────────────────────────────────

export interface MlsKeyPackage {
  id?: string;
  keyPackage: string;
}

export interface MlsChannelStatus {
  channelId: string;
  ready: boolean;
  pendingHandshake: boolean;
  epoch: number;
  memberCount: number;
  addedMembers: number;
  appliedCommits: number;
  consumedWelcome: boolean;
  statusMessage: string | null;
}

export const mlsApi = {
  createKeyPackage(channelId: string) {
    return invoke<MlsKeyPackage>('mls_create_key_package', { channelId });
  },
  addMember(input: { channelId: string; userId: string; keyPackage: string }) {
    return invoke<void>('mls_add_member', { input });
  },
  consumeWelcome(input: { channelId: string; keyPackage?: string }) {
    return invoke<void>('mls_consume_welcome', {
      input: {
        channelId: input.channelId,
        keyPackage: input.keyPackage ?? '',
      },
    });
  },
  callKey(channelId: string) {
    return invoke<string | null>('mls_call_key', { channelId });
  },
  publishKeyPackages() {
    return invoke<number>('mls_publish_key_packages');
  },
  syncChannel(channelId: string) {
    return invoke<MlsChannelStatus>('mls_sync_channel', { channelId });
  },
  syncSpace(spaceId: string) {
    return invoke<MlsChannelStatus[]>('mls_sync_space', { spaceId });
  },
  syncAll() {
    return invoke<MlsChannelStatus[]>('mls_sync_all');
  },
  channelStatus(channelId: string) {
    return invoke<MlsChannelStatus>('mls_channel_status', { channelId });
  },
};

// ── In-app Updater ──────────────────────────────────────────────────────────

export interface PlatformAsset {
  name: string;
  size: number;
  downloadUrl: string;
  kind: string;
}

export interface UpdateCheckResult {
  currentVersion: string;
  latestVersion: string;
  updateAvailable: boolean;
  isSameVersionNewerBuild: boolean;
  releaseName: string;
  releaseNotes: string;
  publishedAt: string;
  downloadUrl?: string | null;
  assetName?: string | null;
  assetSize?: number | null;
  platform: string;
  allAssets: PlatformAsset[];
  statusMessage: string;
  detectionMethod: string;
}

// ── Security & Link Utilities ─────────────────────────────────────────────────

export interface PwnedCheckResponse {
  isPwned: boolean;
  breachCount: number;
  hashPrefix: string;
}

export interface UrlScanResult {
  queryStatus: string;
  isMalicious: boolean;
  urlStatus?: string | null;
  threat?: string | null;
  tags: string[];
  urlhausReference?: string | null;
}

export type LinkThreatLevel = 'safe' | 'unknown' | 'dangerous';

export interface LinkVerdict {
  level: LinkThreatLevel;
  reasons: string[];
  normalizedUrl: string;
  displayDomain: string;
  registrableDomain?: string | null;
  isPunycode: boolean;
  isHttp: boolean;
}

export interface OnlineScanResult {
  status: 'clean' | 'suspicious' | 'malicious' | string;
  finalUrl: string;
  redirects: number;
  contentType: string;
  matches: string[];
  warnings: string[];
}

export interface EmbedResult {
  kind: string;
  url: string;
  title: string;
  description?: string | null;
  author?: string | null;
  avatar?: string | null;
  image?: string | null;
  siteName?: string | null;
  videoId?: string | null;
  videoUrl?: string | null;
  audioUrl?: string | null;
  embedUrl?: string | null;
  start: number;
  badge?: string | null;
  blocked: boolean;
  empty: boolean;
}

export interface GameActivityStat {
  name: string;
  totalMinutes: number;
  lastPlayedAt: number;
  coverUrl?: string | null;
  appId?: string | null;
}

export interface TrackActivityStat {
  title: string;
  artist: string;
  artUrl?: string | null;
  playedAt: number;
  playCount: number;
}

export interface ActivitySummary {
  recentGames: GameActivityStat[];
  topGames: GameActivityStat[];
  recentTracks: TrackActivityStat[];
  topTracks: TrackActivityStat[];
}

export interface YouTubeStreamResult {
  mode: 'direct' | 'embed';
  streamUrl?: string | null;
  embedUrl: string;
  mimeType?: string | null;
  title: string;
  author: string;
}

export interface LinkPreviewResult {
  url: string;
  title: string | null;
  description: string | null;
  image: string | null;
  siteName: string | null;
  favicon: string | null;
  isSafe: boolean;
}

export const privacyToolsApi = {
  checkPasswordPwned(password: string) {
    return invoke<PwnedCheckResponse>('check_password_pwned', { password });
  },
  scanLinkStatic(url: string) {
    return invoke<LinkVerdict>('scan_link', { url });
  },
  scanLinkOnline(url: string) {
    return invoke<OnlineScanResult>('scan_link_online', { url });
  },
  resolveYouTubeStream(videoId: string) {
    return invoke<YouTubeStreamResult>('resolve_youtube_stream', { videoId });
  },
  resolveEmbed(url: string) {
    return invoke<EmbedResult>('resolve_embed', { url });
  },
  getActivitySummary(userId?: string) {
    return invoke<ActivitySummary>('get_activity_summary', { userId: userId ?? null });
  },
  clearAllActivityHistory() {
    return invoke<{
      localCleared: boolean;
      remoteCleared: boolean;
      remoteError: string | null;
    }>('clear_all_activity_history');
  },
  fetchLinkPreview(url: string) {
    return invoke<LinkPreviewResult>('fetch_link_preview', { url });
  },
  probeLocalPort(host: string, port: number) {
    return invoke<boolean>('probe_local_port', { host, port });
  },
};

export interface NotificationTarget {
  spaceId: string | null;
  channelId: string;
}

export const notificationApi = {
  setUiState(input: {
    activeChannelId: string | null;
    chatAtBottom?: boolean;
    mutedChannels?: string[];
    mutedSpaces?: string[];
    taskbarFlash?: boolean;
    unreadBadgeEnabled?: boolean;
    soundCurrentChannelMessage?: boolean;
  }) {
    return invoke<void>('set_notification_ui_state', { input });
  },
  refreshTrayBadge() {
    return invoke<void>('refresh_tray_badge');
  },
  consumeLastTarget() {
    return invoke<NotificationTarget | null>('consume_last_notification_target');
  },
  sendTest() {
    return invoke<void>('send_test_notification');
  },
};

