/**
 * Spaces (communities) store
 */
import { get, writable } from 'svelte/store';
import { spaceApi, channelApi, dmApi, inviteApi, mlsApi, type ChannelType, type ChannelOverrideItem, type SpaceInfo } from '$lib/api/tauri';
export type { ChannelType };

export interface Space {
  id: string;
  name: string;
  iconHash: string | null;
  ownerId: string;
  memberCount: number;
  isOwner: boolean;
  myRoles: string[];
  bannerHash?: string | null;
  description?: string | null;
  customLink?: string | null;
}

export interface Channel {
  id: string;
  spaceId: string | null;
  name: string;
  channelType: 'text' | 'voice' | 'category' | 'announcement' | 'forum' | 'dm' | 'group_dm';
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

export type HomeView = 'friends' | 'discover';

interface SpaceState {
  spaces: Space[];
  channelsBySpace: Record<string, Channel[]>;
  dmChannels: Channel[];
  hiddenDmIds: string[];
  homeView: HomeView;
  loading: boolean;
}

const HIDDEN_DMS_STORAGE_KEY = 'veil_hidden_dm_ids';
const pendingUnreadByChannel = new Map<string, { unreadCount: number; mentionCount: number; mentioned: boolean }>();
let loadSpacesInFlight: Promise<void> | null = null;
let loadDmsInFlight: Promise<void> | null = null;
let loadDmsPending = false;
const recentlyOpenedDms = new Map<string, Channel>();
const loadChannelsInFlight = new Map<string, Promise<any[]>>();

function loadHiddenDmIds(): string[] {
  if (typeof window === 'undefined') return [];
  try {
    const raw = localStorage.getItem(HIDDEN_DMS_STORAGE_KEY);
    if (!raw) return [];
    const parsed: unknown = JSON.parse(raw);
    return Array.isArray(parsed) ? parsed.filter((x): x is string => typeof x === 'string') : [];
  } catch {
    return [];
  }
}

function saveHiddenDmIds(ids: string[]) {
  if (typeof window === 'undefined') return;
  try {
    localStorage.setItem(HIDDEN_DMS_STORAGE_KEY, JSON.stringify(ids));
  } catch {
    // ignore storage quota errors
  }
}

function samePermissionOverrides(a?: ChannelOverrideItem[], b?: ChannelOverrideItem[]): boolean {
  if (!a?.length && !b?.length) return true;
  if ((a?.length ?? 0) !== (b?.length ?? 0)) return false;
  if (!a || !b) return false;
  for (let i = 0; i < a.length; i += 1) {
    const x = a[i];
    const y = b[i];
    if (
      x.targetType !== y.targetType ||
      x.targetId !== y.targetId ||
      x.allow !== y.allow ||
      x.deny !== y.deny
    ) {
      return false;
    }
  }
  return true;
}

function sameChannelList(a: Channel[], b: Channel[]): boolean {
  if (a === b) return true;
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i += 1) {
    const x = a[i];
    const y = b[i];
    if (
      x.id !== y.id ||
      x.spaceId !== y.spaceId ||
      x.name !== y.name ||
      x.channelType !== y.channelType ||
      x.position !== y.position ||
      x.isNsfw !== y.isNsfw ||
      x.isE2ee !== y.isE2ee ||
      x.unreadCount !== y.unreadCount ||
      x.mentioned !== y.mentioned ||
      (x.mentionCount ?? 0) !== (y.mentionCount ?? 0) ||
      x.lastMessageId !== y.lastMessageId ||
      (x.lastReadMessageId ?? null) !== (y.lastReadMessageId ?? null) ||
      (x.lastReadAt ?? 0) !== (y.lastReadAt ?? 0) ||
      (x.topic ?? null) !== (y.topic ?? null) ||
      (x.slowModeSeconds ?? 0) !== (y.slowModeSeconds ?? 0) ||
      (x.avatarHash ?? null) !== (y.avatarHash ?? null) ||
      (x.peerId ?? null) !== (y.peerId ?? null) ||
      (x.onlineStatus ?? null) !== (y.onlineStatus ?? null) ||
      Boolean(x.isPrivate) !== Boolean(y.isPrivate) ||
      !samePermissionOverrides(x.permissionOverrides, y.permissionOverrides)
    ) {
      return false;
    }
  }
  return true;
}

function normalizeDmChannels(existing: Channel[], channels: Channel[]): Channel[] {
  // One conversation per channel id AND per peer. When the backend list
  // still carries a stale duplicate for a peer, keep the id the UI already
  // knows about so `ui.activeDmId` stays resolvable.
  const knownIds = new Set(existing.map(c => c.id));
  const keeperByPeer = new Map<string, string>();
  for (const ch of channels) {
    if (ch.peerId && knownIds.has(ch.id)) keeperByPeer.set(ch.peerId, ch.id);
  }
  const seenIds = new Set<string>();
  const seenPeers = new Set<string>();
  return channels
    .filter(ch => {
      if (seenIds.has(ch.id)) return false;
      seenIds.add(ch.id);
      if (!ch.peerId) return true;
      const keeper = keeperByPeer.get(ch.peerId);
      if (keeper && keeper !== ch.id) return false;
      if (!keeper && seenPeers.has(ch.peerId)) return false;
      seenPeers.add(ch.peerId);
      return true;
    })
    .map(ch => {
      const pending = pendingUnreadByChannel.get(ch.id);
      if (!pending) return ch;
      return {
        ...ch,
        unreadCount: Math.max(ch.unreadCount || 0, pending.unreadCount),
        mentionCount: Math.max(ch.mentionCount || 0, pending.mentionCount),
        mentioned: Boolean(ch.mentioned || pending.mentioned),
      };
    });
}

function sameStringArray(a: string[], b: string[]): boolean {
  if (a === b) return true;
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i += 1) {
    if (a[i] !== b[i]) return false;
  }
  return true;
}

function sameSpaceList(a: Space[], b: Space[]): boolean {
  if (a === b) return true;
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i += 1) {
    const x = a[i];
    const y = b[i];
    if (x === y) continue;
    if (
      x.id !== y.id ||
      x.name !== y.name ||
      x.iconHash !== y.iconHash ||
      x.ownerId !== y.ownerId ||
      x.memberCount !== y.memberCount ||
      x.isOwner !== y.isOwner ||
      (x.bannerHash ?? null) !== (y.bannerHash ?? null) ||
      (x.description ?? null) !== (y.description ?? null) ||
      (x.customLink ?? null) !== (y.customLink ?? null) ||
      !sameStringArray(x.myRoles, y.myRoles)
    ) {
      return false;
    }
  }
  return true;
}

function createSpaceStore() {
  const { subscribe, update, set } = writable<SpaceState>({
    spaces: [],
    channelsBySpace: {},
    dmChannels: [],
    hiddenDmIds: loadHiddenDmIds(),
    homeView: 'friends',
    loading: false,
  });

  return {
    subscribe,

    // ── Loading ─────────────────────────────────────────────
    async loadSpaces() {
      if (loadSpacesInFlight) return loadSpacesInFlight;
      loadSpacesInFlight = (async () => {
        const initial = get({ subscribe });
        if (initial.spaces.length === 0 && !initial.loading) {
          update(s => (s.loading ? s : { ...s, loading: true }));
        }
        try {
          const spaces = await spaceApi.list();
          const nextSpaces = spaces.map((sp) => ({
            ...sp,
            bannerHash: sp.bannerHash ?? null,
            iconHash: sp.iconHash ?? null,
          }));
          const current = get({ subscribe });
          if (!current.loading && sameSpaceList(current.spaces, nextSpaces)) {
            return;
          }
          update(s =>
            !s.loading && sameSpaceList(s.spaces, nextSpaces)
              ? s
              : { ...s, loading: false, spaces: nextSpaces },
          );
        } catch {
          if (get({ subscribe }).loading) {
            update(s => ({ ...s, loading: false }));
          }
        } finally {
          loadSpacesInFlight = null;
        }
      })();
      return loadSpacesInFlight;
    },

    async loadChannels(spaceId: string) {
      const existing = loadChannelsInFlight.get(spaceId);
      if (existing) return existing;
      const run = channelApi.list(spaceId).then(
        (channels) => {
          this.setChannels(spaceId, channels);
          void mlsApi.syncSpace(spaceId).catch(() => {});
          return channels;
        },
        () => [] as Channel[]
      ).finally(() => {
        if (loadChannelsInFlight.get(spaceId) === run) {
          loadChannelsInFlight.delete(spaceId);
        }
      });
      loadChannelsInFlight.set(spaceId, run);
      return run;
    },

    async loadAllLocalChannels() {
      try {
        const all = await channelApi.listAllLocal();
        const bySpace: Record<string, Channel[]> = {};
        for (const ch of all) {
          if (!ch.spaceId) continue;
          (bySpace[ch.spaceId] ??= []).push(ch);
        }
        update(s => {
          const nextBySpace = { ...s.channelsBySpace };
          for (const [sid, list] of Object.entries(bySpace)) {
            nextBySpace[sid] = list.map(ch => {
              const pending = pendingUnreadByChannel.get(ch.id);
              if (!pending) return ch;
              return {
                ...ch,
                unreadCount: Math.max(ch.unreadCount || 0, pending.unreadCount),
                mentionCount: Math.max(ch.mentionCount || 0, pending.mentionCount),
                mentioned: Boolean(ch.mentioned || pending.mentioned),
              };
            });
          }
          return { ...s, channelsBySpace: nextBySpace };
        });
      } catch {
        // Best-effort local hydration
      }
    },

    async loadDms() {
      if (loadDmsInFlight) {
        loadDmsPending = true;
        return loadDmsInFlight;
      }
      loadDmsInFlight = (async () => {
        try {
          const dms = await dmApi.list();
          this.setDmChannels(dms);
        } catch {
          // Ignore — UI keeps previous state.
        } finally {
          loadDmsInFlight = null;
          if (loadDmsPending) {
            loadDmsPending = false;
            void this.loadDms();
          }
        }
      })();
      return loadDmsInFlight;
    },

    refreshDms() {
      void this.loadDms();
    },

    setHomeView(homeView: HomeView) {
      update(s => ({ ...s, homeView }));
    },

    hideDm(channelId: string) {
      update(s => {
        if (s.hiddenDmIds.includes(channelId)) return s;
        const hiddenDmIds = [...s.hiddenDmIds, channelId];
        saveHiddenDmIds(hiddenDmIds);
        return { ...s, hiddenDmIds };
      });
    },

    unhideDm(channelId: string) {
      update(s => {
        if (!s.hiddenDmIds.includes(channelId)) return s;
        const hiddenDmIds = s.hiddenDmIds.filter(id => id !== channelId);
        saveHiddenDmIds(hiddenDmIds);
        return { ...s, hiddenDmIds };
      });
    },

    /**
     * Open (or create) a strictly 1:1 DM with `userId`, immediately insert/update
     * it in `dmChannels` (and un-hide if previously closed), then sync in background.
     *
     * Dedupe by channel id AND by peer id: a conversation is identified by the
     * peer, so a stale entry with another channel id for the same person is
     * dropped instead of showing a second chat.
     */
    async openDirectMessage(userId: string): Promise<Channel> {
      const channel = await dmApi.open(userId);
      const normalized: Channel = {
        ...channel,
        channelType: 'dm',
        isE2ee: true,
        peerId: channel.peerId ?? userId,
      };
      const peerId = normalized.peerId ?? userId;
      for (const [id, ch] of recentlyOpenedDms) {
        if (id !== normalized.id && (ch.peerId ?? ch.id) === peerId) {
          recentlyOpenedDms.delete(id);
        }
      }
      recentlyOpenedDms.set(normalized.id, normalized);
      update(s => {
        const existing = s.dmChannels.find(c => c.id === normalized.id);
        const dmChannels = existing
          ? s.dmChannels
              .filter(c => c.id === normalized.id || (c.peerId ?? c.id) !== peerId)
              .map(c => (c.id === normalized.id ? { ...c, ...normalized } : c))
          : [
              normalized,
              ...s.dmChannels.filter(c => c.id !== normalized.id && (c.peerId ?? c.id) !== peerId),
            ];
        const hiddenDmIds = s.hiddenDmIds.filter(id => id !== normalized.id);
        if (hiddenDmIds.length !== s.hiddenDmIds.length) {
          saveHiddenDmIds(hiddenDmIds);
        }
        return { ...s, dmChannels, hiddenDmIds };
      });
      void this.loadDms();
      return normalized;
    },

    // ── Mutations ───────────────────────────────────────────
    async createSpace(name: string, iconHash?: string | null, isPublic = true): Promise<SpaceInfo> {
      const space = await spaceApi.create({ name, iconHash: iconHash ?? null, isPublic });
      update(s => ({ ...s, spaces: [...s.spaces, space] }));
      return space;
    },

    async createChannel(spaceId: string, name: string, channelType: ChannelType, position?: number, e2ee = true) {
      const channel = await channelApi.create({ spaceId, name, channelType, position, e2ee });
      update(s => {
        const existing = s.channelsBySpace[spaceId] ?? [];
        const nextChannels = existing.some(c => c.id === channel.id)
          ? existing.map(c => (c.id === channel.id ? channel : c))
          : [...existing, channel];
        return {
          ...s,
          channelsBySpace: {
            ...s.channelsBySpace,
            [spaceId]: nextChannels,
          },
        };
      });
      // Backend `channels_create` already spawns background MLS Welcome sync —
      // avoid firing a duplicate competing `mlsApi.syncChannel` here.
      return channel;
    },

    async invite(spaceId: string, maxUses?: number | null, expiresAt?: number | null) {
      return inviteApi.create({ spaceId, maxUses: maxUses ?? null, expiresAt: expiresAt ?? null });
    },

    async redeem(code: string): Promise<SpaceInfo> {
      const space = await inviteApi.redeem(code);
      update(s => ({
        ...s,
        spaces: s.spaces.some(sp => sp.id === space.id)
          ? s.spaces.map(sp => (sp.id === space.id ? space : sp))
          : [...s.spaces, space],
      }));
      void mlsApi
        .publishKeyPackages()
        .then(() => mlsApi.syncSpace(space.id))
        .catch(() => {});
      void this.loadChannels(space.id);
      return space;
    },

    async joinPublic(spaceIdOrLink: string): Promise<SpaceInfo> {
      const space = await spaceApi.joinPublic(spaceIdOrLink);
      update(s => ({
        ...s,
        spaces: s.spaces.some(sp => sp.id === space.id)
          ? s.spaces.map(sp => (sp.id === space.id ? space : sp))
          : [...s.spaces, space],
      }));
      void mlsApi
        .publishKeyPackages()
        .then(() => mlsApi.syncSpace(space.id))
        .catch(() => {});
      void this.loadChannels(space.id);
      return space;
    },

    async transferOwnership(spaceId: string, newOwnerId: string): Promise<SpaceInfo> {
      const space = await spaceApi.transferOwnership(spaceId, newOwnerId);
      update(s => ({
        ...s,
        spaces: s.spaces.map(sp => (sp.id === space.id ? { ...sp, ...space } : sp)),
      }));
      if (typeof window !== 'undefined') {
        window.dispatchEvent(new CustomEvent('spaces:changed'));
      }
      return space;
    },

    async deleteSpace(spaceId: string): Promise<void> {
      await spaceApi.delete(spaceId);
      update(s => ({
        ...s,
        spaces: s.spaces.filter(sp => sp.id !== spaceId),
      }));
    },

    async leaveSpace(spaceId: string): Promise<void> {
      await spaceApi.leave(spaceId);
      update(s => ({
        ...s,
        spaces: s.spaces.filter(sp => sp.id !== spaceId),
      }));
    },

    applySpace(space: SpaceInfo, opts?: { clearBanner?: boolean }) {
      update(s => ({
        ...s,
        spaces: s.spaces.map(sp => (sp.id === space.id
          ? {
              ...sp,
              ...space,
              bannerHash: opts?.clearBanner
                ? null
                : (space.bannerHash === undefined ? sp.bannerHash : space.bannerHash),
            }
          : sp)),
      }));
    },

    setSpaceBanner(spaceId: string, bannerHash: string | null) {
      update(s => ({
        ...s,
        spaces: s.spaces.map(sp => sp.id === spaceId ? { ...sp, bannerHash } : sp),
      }));
    },

    addSpace(space: Space) {
      update(s => ({ ...s, spaces: [...s.spaces, space] }));
    },

    setChannels(spaceId: string, channels: Channel[]) {
      update(s => ({
        ...s,
        channelsBySpace: {
          ...s.channelsBySpace,
          [spaceId]: channels.map(ch => {
            const pending = pendingUnreadByChannel.get(ch.id);
            if (!pending) return ch;
            return {
              ...ch,
              unreadCount: Math.max(ch.unreadCount || 0, pending.unreadCount),
              mentionCount: Math.max(ch.mentionCount || 0, pending.mentionCount),
              mentioned: Boolean(ch.mentioned || pending.mentioned),
            };
          }),
        },
      }));
    },

    setDmChannels(channels: Channel[]) {
      const remoteIds = new Set(channels.map(c => c.id));
      const remotePeers = new Set(
        channels.map(c => c.peerId).filter((p): p is string => Boolean(p))
      );
      for (const [id, ch] of recentlyOpenedDms) {
        if (remoteIds.has(id) || (ch.peerId && remotePeers.has(ch.peerId))) {
          recentlyOpenedDms.delete(id);
        }
      }
      const mergedChannels =
        recentlyOpenedDms.size > 0
          ? [...recentlyOpenedDms.values(), ...channels]
          : channels;
      const current = get({ subscribe });
      const nextDmChannels = normalizeDmChannels(current.dmChannels, mergedChannels);
      if (sameChannelList(current.dmChannels, nextDmChannels)) return;

      update(s => {
        const dmChannels = normalizeDmChannels(s.dmChannels, mergedChannels);
        return sameChannelList(s.dmChannels, dmChannels) ? s : { ...s, dmChannels };
      });
    },

    markRead(channelId: string, lastReadMessageId?: string | null) {
      pendingUnreadByChannel.delete(channelId);
      const current = get({ subscribe });
      const needsChannelReadUpdate = (ch: Channel) => {
        if (ch.id !== channelId) return false;
        const nextLastReadId = lastReadMessageId ?? ch.lastMessageId ?? ch.lastReadMessageId ?? null;
        return (
          (ch.unreadCount || 0) !== 0 ||
          (ch.mentionCount || 0) !== 0 ||
          Boolean(ch.mentioned) ||
          nextLastReadId !== (ch.lastReadMessageId ?? null)
        );
      };
      const hasSpaceChange = Object.values(current.channelsBySpace).some(list =>
        list.some(needsChannelReadUpdate)
      );
      const hasDmChange = current.dmChannels.some(needsChannelReadUpdate);
      if (!hasSpaceChange && !hasDmChange) return;

      const readAt = Math.floor(Date.now() / 1000);
      update(s => {
        const nextBySpace: Record<string, Channel[]> = {};
        for (const spaceId in s.channelsBySpace) {
          nextBySpace[spaceId] = s.channelsBySpace[spaceId].map(ch =>
            ch.id === channelId
              ? {
                  ...ch,
                  unreadCount: 0,
                  mentionCount: 0,
                  mentioned: false,
                  lastReadMessageId: lastReadMessageId ?? ch.lastMessageId ?? ch.lastReadMessageId ?? null,
                  lastReadAt: Math.max(ch.lastReadAt ?? 0, readAt),
                }
              : ch
          );
        }
        const dmChannels = s.dmChannels.map(ch =>
          ch.id === channelId
            ? {
                ...ch,
                unreadCount: 0,
                mentionCount: 0,
                mentioned: false,
                lastReadMessageId: lastReadMessageId ?? ch.lastMessageId ?? ch.lastReadMessageId ?? null,
                lastReadAt: Math.max(ch.lastReadAt ?? 0, readAt),
              }
            : ch
        );
        return { ...s, channelsBySpace: nextBySpace, dmChannels };
      });
    },

    applyChannelUnreadSnapshot(
      channelId: string,
      unreadCount: number,
      mentionCount: number,
      mentioned?: boolean,
      lastMessageId?: string | null
    ) {
      const normalizedUnread = Math.max(0, unreadCount);
      const normalizedMentions = Math.max(0, mentionCount);
      const isMentioned = Boolean(mentioned || normalizedMentions > 0);
      if (normalizedUnread > 0 || normalizedMentions > 0) {
        pendingUnreadByChannel.set(channelId, {
          unreadCount: normalizedUnread,
          mentionCount: normalizedMentions,
          mentioned: isMentioned,
        });
      } else {
        pendingUnreadByChannel.delete(channelId);
      }
      let foundInAnyList = false;
      update(s => {
        const nextBySpace: Record<string, Channel[]> = {};
        for (const spaceId in s.channelsBySpace) {
          nextBySpace[spaceId] = s.channelsBySpace[spaceId].map(ch => {
            if (ch.id !== channelId) return ch;
            foundInAnyList = true;
            return {
              ...ch,
              unreadCount: normalizedUnread,
              mentionCount: normalizedMentions,
              mentioned: isMentioned,
              lastMessageId: lastMessageId ?? ch.lastMessageId,
            };
          });
        }
        const dmMatch = s.dmChannels.some(ch => ch.id === channelId);
        if (dmMatch) foundInAnyList = true;
        const dmChannels = s.dmChannels.map(ch =>
          ch.id === channelId
            ? {
                ...ch,
                unreadCount: normalizedUnread,
                mentionCount: normalizedMentions,
                mentioned: isMentioned,
                lastMessageId: lastMessageId ?? ch.lastMessageId,
              }
            : ch
        );
        let hiddenDmIds = s.hiddenDmIds;
        if ((normalizedUnread > 0 || normalizedMentions > 0) && hiddenDmIds.includes(channelId)) {
          hiddenDmIds = hiddenDmIds.filter(id => id !== channelId);
          saveHiddenDmIds(hiddenDmIds);
        }
        return { ...s, channelsBySpace: nextBySpace, dmChannels, hiddenDmIds };
      });
      if (!foundInAnyList && (normalizedUnread > 0 || normalizedMentions > 0)) {
        void this.loadDms();
      }
    },

    incrementUnread(channelId: string, isMention = false) {
      const prev = pendingUnreadByChannel.get(channelId);
      pendingUnreadByChannel.set(channelId, {
        unreadCount: (prev?.unreadCount ?? 0) + 1,
        mentionCount: (prev?.mentionCount ?? 0) + (isMention ? 1 : 0),
        mentioned: Boolean(prev?.mentioned || isMention),
      });
      update(s => {
        const nextBySpace: Record<string, Channel[]> = {};
        for (const spaceId in s.channelsBySpace) {
          nextBySpace[spaceId] = s.channelsBySpace[spaceId].map(ch =>
            ch.id === channelId
              ? {
                  ...ch,
                  unreadCount: Math.max((ch.unreadCount || 0) + 1, pendingUnreadByChannel.get(channelId)?.unreadCount ?? 1),
                  mentionCount: Math.max((ch.mentionCount || 0) + (isMention ? 1 : 0), pendingUnreadByChannel.get(channelId)?.mentionCount ?? (isMention ? 1 : 0)),
                  mentioned: ch.mentioned || isMention,
                }
              : ch
          );
        }
        const dmMatch = s.dmChannels.some(ch => ch.id === channelId);
        const dmChannels = s.dmChannels.map(ch =>
          ch.id === channelId
            ? {
                ...ch,
                unreadCount: Math.max((ch.unreadCount || 0) + 1, pendingUnreadByChannel.get(channelId)?.unreadCount ?? 1),
                mentionCount: Math.max((ch.mentionCount || 0) + (isMention ? 1 : 0), pendingUnreadByChannel.get(channelId)?.mentionCount ?? (isMention ? 1 : 0)),
                mentioned: ch.mentioned || isMention,
              }
            : ch
        );
        let hiddenDmIds = s.hiddenDmIds;
        if (dmMatch && hiddenDmIds.includes(channelId)) {
          hiddenDmIds = hiddenDmIds.filter(id => id !== channelId);
          saveHiddenDmIds(hiddenDmIds);
        }
        return { ...s, channelsBySpace: nextBySpace, dmChannels, hiddenDmIds };
      });
    },

    reset() {
      pendingUnreadByChannel.clear();
      loadSpacesInFlight = null;
      loadDmsInFlight = null;
      loadDmsPending = false;
      recentlyOpenedDms.clear();
      loadChannelsInFlight.clear();
      set({
        spaces: [],
        channelsBySpace: {},
        dmChannels: [],
        hiddenDmIds: loadHiddenDmIds(),
        homeView: 'friends',
        loading: false,
      });
    },
  };
}

export const spaceStore = createSpaceStore();
