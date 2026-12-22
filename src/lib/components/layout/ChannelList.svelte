<script lang="ts">
  import { onMount, untrack } from 'svelte';
  import { listen } from '@tauri-apps/api/event';
  import { invoke } from '@tauri-apps/api/core';
  import { uiStore } from '$lib/stores/ui';
  import { spaceStore, type Channel } from '$lib/stores/spaces';
  import { authStore } from '$lib/stores/auth';
  import { mediaStore } from '$lib/stores/media';
  import { mediaSpeakingStore, isRemoteSpeaking } from '$lib/stores/mediaLiveState';
  import { getCachedMembers, setCachedMembers, memberCacheVersion } from '$lib/stores/memberListCache';
  import { friendsStore } from '$lib/stores/friends';
  import { toastStore, mutedChannelsStore, toggleChannelMute, notificationStore } from '$lib/stores/notifications';
  import { settingsPrefs } from '$lib/stores/settingsPrefs';
  import { humanizeError } from '$lib/utils/humanizeError';
  import { channelNameFor } from '$lib/utils/channel';
  import { channelApi, spaceApi, memberApi, voiceApi, messageApi } from '$lib/api/tauri';
  import { permissionsStore, resolveChannelPermissionsFromState } from '$lib/stores/permissions';
  import { isChannelPrivate, type EffectivePermissions } from '$lib/utils/permissions';
  import { playSound } from '$lib/utils/soundEngine';
  import { streamerMode, maskDmText } from '$lib/stores/streamerMode';
  import Avatar from '../ui/Avatar.svelte';
  import BannerImage from '../ui/BannerImage.svelte';
  import Icon, { type IconName } from '../ui/Icon.svelte';
  import ContextMenu, { type ContextMenuItem } from '../ui/ContextMenu.svelte';
  import { copyText } from '$lib/utils/clipboard';
  import { isDevMode } from '$lib/utils/devMode';
  import { computeBannerCollapsed } from './bannerCollapse';
  import ActivityBadges from '../ui/ActivityBadges.svelte';
  import {
    VOICE_PRESENCE_HEARTBEAT_MS,
    VOICE_PRESENCE_TTL_MS,
    VOICE_ROOM_RECONCILE_GRACE_MS,
    pruneStaleVoicePresence,
    reconcileVoicePresenceWithRoom,
  } from '$lib/utils/voicePresence';

  /** Mobile overlay state — controlled by AppLayout */
  let { open = false }: { open?: boolean } = $props();

  const ui = $derived($uiStore);
  const spaces = $derived($spaceStore);
  const permCache = permissionsStore.cache;
  let memberAvatars = $state<Record<string, string | null>>({});
  let memberAvatarsByName = $state<Record<string, string | null>>({});
  type CachedBadgeInfo = { game: number; music: number; gamesCnt: number; artistsCnt: number; show: boolean; isBot: boolean };
  let memberGradients = $state<Record<string, string | null>>({});
  let memberGradientsByName = $state<Record<string, string | null>>({});
  let memberBadges = $state<Record<string, CachedBadgeInfo>>({});
  let memberBadgesByName = $state<Record<string, CachedBadgeInfo>>({});
  let memberRefreshTick = $state(0);
  const auth = $derived($authStore);
  const media = $derived($mediaStore);
  const friends = $derived($friendsStore);

  const currentSpace = $derived(spaces.spaces.find(s => s.id === ui.activeSpaceId) ?? null);
  const hasSpaceBanner = $derived(Boolean(currentSpace?.bannerHash));
  let bannerCollapsed = $state(false);
  let lastHeroSpaceId = $state<string | null>(null);
  let bannerTransitionUntil = 0;

  $effect(() => {
    const sid = ui.activeSpaceId ?? null;
    if (sid !== lastHeroSpaceId) {
      lastHeroSpaceId = sid;
      bannerCollapsed = false;
      bannerTransitionUntil = 0;
      if (channelScrollEl) channelScrollEl.scrollTop = 0;
    }
  });

  $effect(() => {
    if (!hasSpaceBanner && bannerCollapsed) {
      bannerCollapsed = false;
      bannerTransitionUntil = 0;
    }
  });

  function handleChannelScroll(e: Event) {
    if (!hasSpaceBanner) {
      if (bannerCollapsed) bannerCollapsed = false;
      return;
    }
    const now = typeof performance !== 'undefined' ? performance.now() : Date.now();
    if (now < bannerTransitionUntil) return;
    const el = e.currentTarget as HTMLElement;
    const next = computeBannerCollapsed({
      hasSpaceBanner,
      currentlyCollapsed: bannerCollapsed,
      scrollTop: el.scrollTop,
      scrollHeight: el.scrollHeight,
      clientHeight: el.clientHeight,
    });
    if (next !== bannerCollapsed) {
      bannerCollapsed = next;
      bannerTransitionUntil = now + 200;
    }
  }

  function applyMemberRows(rows: Awaited<ReturnType<typeof memberApi.list>>) {
    const map: Record<string, string | null> = {};
    const byName: Record<string, string | null> = {};
    const grads: Record<string, string | null> = {};
    const gradsByName: Record<string, string | null> = {};
    const badges: Record<string, CachedBadgeInfo> = {};
    const badgesByName: Record<string, CachedBadgeInfo> = {};
    for (const m of rows) {
      const badgeInfo: CachedBadgeInfo = {
        game: m.totalGameSeconds ?? 0,
        music: m.totalMusicSeconds ?? 0,
        gamesCnt: m.uniqueGamesCount ?? 0,
        artistsCnt: m.uniqueArtistsCount ?? 0,
        show: m.showActivityBadges ?? true,
        isBot: Boolean(m.isBot),
      };
      map[m.userId] = m.avatarHash ?? null;
      grads[m.userId] = m.profileGradient ?? null;
      badges[m.userId] = badgeInfo;
      if (m.username) {
        byName[m.username.toLowerCase()] = m.avatarHash ?? null;
        gradsByName[m.username.toLowerCase()] = m.profileGradient ?? null;
        badgesByName[m.username.toLowerCase()] = badgeInfo;
      }
      if (m.displayName) {
        byName[m.displayName.toLowerCase()] = m.avatarHash ?? null;
        gradsByName[m.displayName.toLowerCase()] = m.profileGradient ?? null;
        badgesByName[m.displayName.toLowerCase()] = badgeInfo;
      }
    }
    memberAvatars = map;
    memberAvatarsByName = byName;
    memberGradients = grads;
    memberGradientsByName = gradsByName;
    memberBadges = badges;
    memberBadgesByName = badgesByName;
  }

  $effect(() => {
    void $memberCacheVersion;
    const refreshTick = memberRefreshTick;
    const spaceId = ui.activeSpaceId;
    if (!spaceId) return;
    const cached = getCachedMembers(spaceId);
    if (cached && refreshTick === 0) {
      applyMemberRows(cached);
      return;
    }
    if (cached) {
      applyMemberRows(cached);
    }
    let cancelled = false;
    untrack(() => {
      void memberApi.list(spaceId).then((rows) => {
        if (cancelled) return;
        setCachedMembers(spaceId, rows);
        applyMemberRows(rows);
      }).catch(() => {});
    });
    return () => { cancelled = true; };
  });

  $effect(() => {
    let disposed = false;
    let timer: ReturnType<typeof setTimeout> | null = null;
    const unlistenP = listen('user:updated', () => {
      if (disposed) return;
      if (timer) clearTimeout(timer);
      timer = setTimeout(() => {
        if (!disposed) memberRefreshTick += 1;
      }, 180);
    });
    return () => {
      disposed = true;
      if (timer) clearTimeout(timer);
      void unlistenP.then((fn) => fn()).catch(() => {});
    };
  });

  const checkedBannerSpaceIds = new Set<string>();

  $effect(() => {
    const spaceId = ui.activeSpaceId;
    const bannerHash = currentSpace?.bannerHash ?? null;
    if (!spaceId || bannerHash || checkedBannerSpaceIds.has(spaceId)) return;
    checkedBannerSpaceIds.add(spaceId);
    let cancelled = false;
    untrack(() => {
      void spaceApi.banner(spaceId).then((hash: string | null) => {
        if (cancelled || !hash) return;
        console.info('[ChannelList] banner hash hydrated for', spaceId, hash);
        spaceStore.setSpaceBanner(spaceId, hash);
      }).catch((error: unknown) => console.warn('[ChannelList] banner lookup failed', spaceId, error));
    });
    return () => { cancelled = true; };
  });
  const channels = $derived(
    ui.activeSpaceId
      ? (spaces.channelsBySpace[ui.activeSpaceId] ?? [])
      : []
  );

  const channelPermsMap = $derived.by(() => {
    const map = new Map<string, EffectivePermissions>();
    const myId = auth.identity?.id;
    for (const c of channels) {
      map.set(
        c.id,
        resolveChannelPermissionsFromState(
          $permCache,
          spaces.spaces,
          spaces.channelsBySpace,
          myId,
          c.spaceId ?? ui.activeSpaceId,
          c,
        ),
      );
    }
    return map;
  });

  function channelPerms(ch: Channel): EffectivePermissions {
    return (
      channelPermsMap.get(ch.id) ??
      resolveChannelPermissionsFromState(
        $permCache,
        spaces.spaces,
        spaces.channelsBySpace,
        auth.identity?.id,
        ch.spaceId ?? ui.activeSpaceId,
        ch,
      )
    );
  }

  const visibleTextChannels = $derived(
    channels.filter(
      (c) =>
        (c.channelType === 'text' || c.channelType === 'announcement' || c.channelType === 'forum') &&
        channelPerms(c).has('view_channel'),
    )
  );
  const visibleVoiceChannels = $derived(
    channels.filter((c) => c.channelType === 'voice' && channelPerms(c).has('view_channel'))
  );

  // Rol veya kanal izni canlı olarak kaldırılırsa aktif kanalı / ses bağlantısını güvenli şekilde güncelle
  $effect(() => {
    const sid = ui.activeSpaceId;
    if (!sid || $permCache.loading || $permCache.spaceId !== sid) return;
    if (channels.length === 0) return;

    if (ui.activeChannelId) {
      const activeCh = channels.find((c) => c.id === ui.activeChannelId);
      if (activeCh && !channelPerms(activeCh).has('view_channel')) {
        const fallback = visibleTextChannels[0] ?? visibleVoiceChannels[0] ?? null;
        uiStore.navigate(sid, fallback?.id ?? null);
      }
    }

    if (media.isInCall && media.channelId) {
      const isDmCall = spaces.dmChannels.some((d) => d.id === media.channelId);
      if (isDmCall) {
        void mediaStore.setSpeakAllowed(true);
      } else {
        const allSpaceChannels = Object.values(spaces.channelsBySpace).flat();
        const voiceCh = allSpaceChannels.find((c) => c.id === media.channelId);
        // Only evaluate & enforce channel permissions when the active voice channel
        // belongs to the currently loaded permission cache space; switching to
        // another space/DM must never silently clear a speak restriction.
        if (voiceCh && voiceCh.spaceId === $permCache.spaceId) {
          const p = channelPerms(voiceCh);
          void mediaStore.setSpeakAllowed(p.has('speak'));
          if (!p.has('view_channel') || !p.has('connect_voice')) {
            void mediaStore.leaveVoice();
            toastStore.warning('Bu ses kanalına erişim iznin kaldırıldı.');
          }
        }
      }
    } else {
      void mediaStore.setSpeakAllowed(true);
    }
  });

  const pendingIncomingCount = $derived(
    friends.friends.filter(f => f.status === 'pending_incoming').length
  );
  const friendById = $derived(new Map(friends.friends.map(f => [f.userId, f])));

  function resolveVoiceBadges(id: string, name?: string, isBot?: boolean): CachedBadgeInfo {
    const cleanId = id.replace(/^bot-/, '');
    if (isBot || id.startsWith('bot-')) {
      return { game: 0, music: 0, gamesCnt: 0, artistsCnt: 0, show: false, isBot: true };
    }
    if (id === auth.identity?.id) {
      return {
        game: auth.identity?.totalGameSeconds ?? 0,
        music: auth.identity?.totalMusicSeconds ?? 0,
        gamesCnt: auth.identity?.uniqueGamesCount ?? 0,
        artistsCnt: auth.identity?.uniqueArtistsCount ?? 0,
        show: auth.identity?.showActivityBadges !== false,
        isBot: false,
      };
    }
    const cached =
      memberBadges[id] ??
      memberBadges[cleanId] ??
      (name ? memberBadgesByName[name.toLowerCase()] : undefined);
    const friend = friendById.get(id) ?? friendById.get(cleanId);
    return {
      game: Math.max(cached?.game ?? 0, friend?.totalGameSeconds ?? 0),
      music: Math.max(cached?.music ?? 0, friend?.totalMusicSeconds ?? 0),
      gamesCnt: Math.max(cached?.gamesCnt ?? 0, friend?.uniqueGamesCount ?? 0),
      artistsCnt: Math.max(cached?.artistsCnt ?? 0, friend?.uniqueArtistsCount ?? 0),
      show: friend?.showActivityBadges ?? cached?.show ?? true,
      isBot: Boolean(cached?.isBot),
    };
  }

  function resolveDmMeta(dm: Channel) {
    const isGroup = dm.channelType === 'group_dm';
    if (isGroup) {
      return {
        isGroup: true,
        name: dm.name || 'Grup Sohbeti',
        avatarHash: null as string | null,
        presence: null as 'online' | 'away' | 'dnd' | 'offline' | null,
        peerId: null as string | null,
        username: '',
        totalGameSeconds: 0,
        totalMusicSeconds: 0,
        uniqueGamesCount: 0,
        uniqueArtistsCount: 0,
        showActivityBadges: false,
      };
    }
    const peer = dm.peerId ? friendById.get(dm.peerId) : undefined;
    const rawPresence = peer?.onlineStatus ?? dm.onlineStatus ?? 'offline';
    const presence = (rawPresence === 'invisible' ? 'offline' : rawPresence) as 'online' | 'away' | 'dnd' | 'offline';
    return {
      isGroup: false,
      name: peer?.displayName || peer?.username || dm.name || 'Direkt Mesaj',
      avatarHash: peer?.avatarHash ?? dm.avatarHash ?? null,
      presence,
      peerId: dm.peerId ?? peer?.userId ?? null,
      username: peer?.username ?? '',
      totalGameSeconds: peer?.totalGameSeconds ?? 0,
      totalMusicSeconds: peer?.totalMusicSeconds ?? 0,
      uniqueGamesCount: peer?.uniqueGamesCount ?? 0,
      uniqueArtistsCount: peer?.uniqueArtistsCount ?? 0,
      showActivityBadges: peer?.showActivityBadges ?? true,
    };
  }

  const visibleDms = $derived.by(() => {
    const hiddenSet = new Set(spaces.hiddenDmIds);
    return spaces.dmChannels.filter(dm => {
      if (hiddenSet.has(dm.id) && ui.activeDmId !== dm.id && dm.unreadCount === 0) {
        return false;
      }
      return true;
    });
  });

  function openHomeView(view: 'friends' | 'discover') {
    spaceStore.setHomeView(view);
    uiStore.navigate(null, null);
  }

  function hideDmChannel(dmId: string) {
    spaceStore.hideDm(dmId);
    if (ui.activeDmId === dmId) {
      uiStore.navigate(null, null);
    }
  }

  async function startCallInDm(dmId: string, withCamera: boolean) {
    uiStore.navigateDm(dmId);
    const dm = spaces.dmChannels.find((d) => d.id === dmId);
    const isOneToOne = dm ? dm.channelType !== 'group_dm' : true;
    try {
      if (isOneToOne) {
        const peerId = dm ? (resolveDmMeta(dm).peerId ?? dm.peerId ?? null) : null;
        if (!peerId) {
          toastStore.error('Arama yapılacak kullanıcı bulunamadı.');
          return;
        }
        await mediaStore.startDirectCall(peerId, dmId, { video: withCamera });
        return;
      }
      if (media.isInCall && media.channelId === dmId) {
        if (withCamera && !media.isCameraOn) {
          await mediaStore.toggleCamera();
        }
        return;
      }
      if (media.isInCall) {
        await mediaStore.switchVoiceChannel(dmId, withCamera);
      } else {
        await mediaStore.joinVoice(dmId, withCamera);
      }
    } catch (err) {
      const msg = String(err);
      // A failed join may still have announced presence server-side (the Rust
      // join broadcast happens before the LiveKit connect); clear the ghost.
      void invoke('leave_voice_channel').catch(() => {});
      if (!msg.includes('Client initiated disconnect') && !msg.includes('cancelled')) {
        toastStore.error(humanizeError(err, 'Arama başlatılamadı.'));
      }
    }
  }

  // Channel type icon
  function channelIcon(type: string): IconName {
    switch (type) {
      case 'voice': return 'volume';
      case 'announcement': return 'megaphone';
      case 'forum': return 'chat';
      default: return 'hash';
    }
  }

  const channelName = $derived(
    (function() {
      const name = channelNameFor(spaces.channelsBySpace, spaces.dmChannels, ui.activeSpaceId, media.channelId);
      if (name && name.length === 36 && name.includes('-')) return 'Ses Kanalı';
      return name || 'Ses Kanalı';
    })()
  );

  let joiningChannelId = $state<string | null>(null);
  let joiningSafetyTimer: ReturnType<typeof setTimeout> | null = null;

  function clearJoiningSpinner() {
    joiningChannelId = null;
    if (joiningSafetyTimer) {
      clearTimeout(joiningSafetyTimer);
      joiningSafetyTimer = null;
    }
  }

  $effect(() => {
    if (!joiningChannelId) return;
    if (
      (media.channelId === joiningChannelId && media.connectionState === 'connected') ||
      (media.channelId !== null && media.channelId !== joiningChannelId)
    ) {
      clearJoiningSpinner();
    }
  });
  interface VoiceUserEntry {
    id: string;
    name: string;
    avatarHash: string | null;
    isMuted?: boolean;
    isDeafened?: boolean;
    isVideoOn?: boolean;
    isScreenSharing?: boolean;
    isSpeaking?: boolean;
    isBot?: boolean;
    /** Wall-clock of the last `voice_presence` seen for this user (ghost TTL). */
    lastSeen: number;
  }
  let remoteVoiceUsers = $state<Record<string, VoiceUserEntry[]>>({});

  // Presence is ephemeral: a client that crashes or loses the network never sends
  // `leave`. Active voice clients re-announce every 20 s, entries older than
  // 65 s are pruned as ghosts, and active LiveKit rooms reconcile ghosts immediately.
  let presencePruneTimer: ReturnType<typeof setInterval> | null = null;

  /**
   * Broadcast this client's voice state. The only presence command the Rust side
   * exposes is `broadcast_voice_state`; an empty `channel_id` is the presence
   * *query* marker (the receiver answers with its real channel), which is how a
   * space switch asks "who is in voice?" without a dedicated Rust command.
   */
  function broadcastVoiceState(channelId: string) {
    // Exclude ephemeral VAD `is_speaking` from 20 s heartbeats / query replies
    // so non-connected viewers never see a speaking ring stuck on for 20 s and
    // callers inside `$effect` never subscribe to `$mediaSpeakingStore`.
    void invoke('broadcast_voice_state', {
      input: {
        channel_id: channelId,
        is_muted: media.isMuted,
        is_deafened: media.isDeafened,
        is_camera_on: media.isCameraOn,
        is_screen_sharing: media.isScreenSharing,
        is_speaking: false,
      },
    }).catch(() => {});
  }

  function requestVoicePresence() {
    broadcastVoiceState('');
  }

  function isVoicePresenceRequest(p: any): boolean {
    if (p?.type === 'request_voice_presence' || p?.action === 'query_voice_presence') return true;
    // Query shape emitted by requestVoicePresence() through broadcast_voice_state.
    return p?.type === 'voice_presence' && p?.action === 'state' && !p?.channel_id;
  }

  function pruneStaleVoiceUsers() {
    const pruned = pruneStaleVoicePresence(remoteVoiceUsers, Date.now(), VOICE_PRESENCE_TTL_MS);
    if (pruned) remoteVoiceUsers = pruned;
  }

  function reconcileActiveVoiceRoom() {
    if (
      !media.isInCall ||
      media.callMode !== 'voice_channel' ||
      media.connectionState !== 'connected' ||
      !media.channelId
    ) {
      return;
    }
    const liveIds = new Set<string>();
    for (const p of media.participants) {
      if (p.id) liveIds.add(p.id);
      if (p.userId) liveIds.add(p.userId);
    }
    const reconciled = reconcileVoicePresenceWithRoom(remoteVoiceUsers, media.channelId, liveIds);
    if (reconciled) remoteVoiceUsers = reconciled;
  }

  onMount(() => {
    let destroyed = false;
    const unlisten = listen('veilanon:broadcast', (e: any) => {
      if (destroyed) return;
      const p = e.payload;

      if (isVoicePresenceRequest(p)) {
        // Someone switched space / opened a voice channel: answer only for server/group voice channels.
        if (media.isInCall && media.callMode === 'voice_channel' && media.channelId) {
          broadcastVoiceState(media.channelId);
        }
        return;
      }

      if (p?.type === 'voice_presence') {
        const cid = p.channel_id;
        const uid = p.user_id;
        const name = p.display_name || p.username || 'Kullanıcı';
        const avatarHash = p.avatar_hash || null;
        if (!uid) return;
        // Ignore our own echo — our row is rendered from media.participants.
        if ($authStore.identity?.id === uid) return;
        if ((p.action === 'join' || p.action === 'state') && cid) {
          // A user can only be in one voice channel: scrub stale copies from any
          // other channel before upserting the fresh entry.
          const next: Record<string, VoiceUserEntry[]> = { ...remoteVoiceUsers };
          for (const other of Object.keys(next)) {
            if (other === cid) continue;
            const remaining = next[other].filter((u) => u.id !== uid);
            if (remaining.length !== next[other].length) {
              if (remaining.length > 0) next[other] = remaining;
              else delete next[other];
            }
          }
          const list = next[cid] ?? [];
          const existingIdx = list.findIndex((u) => u.id === uid);
          const entry: VoiceUserEntry = {
            id: uid,
            name,
            avatarHash,
            isMuted: p.is_muted ?? false,
            isDeafened: p.is_deafened ?? false,
            isVideoOn: p.is_camera_on ?? false,
            isScreenSharing: p.is_screen_sharing ?? false,
            isSpeaking: p.is_speaking ?? false,
            isBot: p.is_bot === true || p.isBot === true,
            lastSeen: Date.now(),
          };
          if (existingIdx !== -1) {
            const copy = [...list];
            copy[existingIdx] = { ...copy[existingIdx], ...entry };
            next[cid] = copy;
          } else {
            next[cid] = [...list, entry];
          }
          remoteVoiceUsers = next;
          mediaStore.setRemoteDeafened(uid, Boolean(p.is_deafened));
        } else if (p.action === 'leave') {
          const updated: Record<string, VoiceUserEntry[]> = {};
          for (const c in remoteVoiceUsers) {
            const remaining = (remoteVoiceUsers[c] ?? []).filter((u) => u.id !== uid);
            if (remaining.length > 0) updated[c] = remaining;
          }
          remoteVoiceUsers = updated;
          mediaStore.setRemoteDeafened(uid, false);
        }
      }
    });

    const onVisibilityChange = () => {
      if (!destroyed && document.visibilityState === 'visible') {
        pruneStaleVoiceUsers();
      }
    };
    document.addEventListener('visibilitychange', onVisibilityChange);

    presencePruneTimer = setInterval(() => {
      if (!destroyed) {
        pruneStaleVoiceUsers();
        reconcileActiveVoiceRoom();
      }
    }, 15_000);

    return () => {
      destroyed = true;
      document.removeEventListener('visibilitychange', onVisibilityChange);
      if (presencePruneTimer) clearInterval(presencePruneTimer);
      presencePruneTimer = null;
      clearJoiningSpinner();
      cleanupPointer();
      cleanupMemberDragListeners();
      unlisten.then((fn) => fn()).catch(() => {});
    };
  });

  // Dedicated 20 s heartbeat timer that ONLY exists while connected to a server
  // voice channel, fires once immediately on connect, and is guaranteed cleared
  // on disconnect/unmount.
  $effect(() => {
    const active =
      media.isInCall &&
      media.callMode === 'voice_channel' &&
      media.connectionState === 'connected';
    const cid = media.channelId;
    if (!active || !cid) return;
    untrack(() => broadcastVoiceState(cid));
    const timer = setInterval(() => {
      broadcastVoiceState(cid);
    }, VOICE_PRESENCE_HEARTBEAT_MS);
    return () => clearInterval(timer);
  });

  // Reconcile cached `remoteVoiceUsers` for our active voice channel against the
  // authoritative LiveKit participant list (with a post-grace follow-up sweep so
  // ghosts caught inside the 3.5 s grace window are still evicted cleanly).
  $effect(() => {
    const connected =
      media.isInCall &&
      media.callMode === 'voice_channel' &&
      media.connectionState === 'connected';
    const cid = media.channelId;
    const participants = media.participants;
    if (!connected || !cid) return;
    void participants;
    untrack(() => reconcileActiveVoiceRoom());
    const graceSweep = setTimeout(() => {
      reconcileActiveVoiceRoom();
    }, VOICE_ROOM_RECONCILE_GRACE_MS + 150);
    return () => clearTimeout(graceSweep);
  });

  // Query voice presence when the active space changes (and again once its voice
  // channels have loaded) so the sidebar immediately shows who is connected.
  let presenceRequestKey = '';
  $effect(() => {
    const spaceId = ui.activeSpaceId;
    if (!spaceId) {
      presenceRequestKey = '';
      return;
    }
    const voiceIds = channels.filter((c) => c.channelType === 'voice').map((c) => c.id);
    const key = `${spaceId}:${voiceIds.join(',')}`;
    if (key === presenceRequestKey) return;
    presenceRequestKey = key;
    untrack(() => requestVoicePresence());
  });

  // Also query when we subscribe to a server voice channel, so we learn about peers
  // who joined before us and never re-announced their state.
  let presenceChannelId: string | null = null;
  $effect(() => {
    const inCall = media.isInCall && media.callMode === 'voice_channel';
    const channelId = media.channelId;
    if (!inCall || !channelId) {
      presenceChannelId = null;
      return;
    }
    if (channelId === presenceChannelId) return;
    presenceChannelId = channelId;
    untrack(() => requestVoicePresence());
  });

  // Broadcast local voice state to space members when active in a server/group voice channel
  // (exclude `media.isSpeaking` so VAD ticks do not flood Realtime broadcasts).
  $effect(() => {
    const inCall = media.isInCall && media.callMode === 'voice_channel';
    const cid = media.channelId;
    const isMuted = media.isMuted;
    const isDeafened = media.isDeafened;
    const isCameraOn = media.isCameraOn;
    const isScreenSharing = media.isScreenSharing;
    if (inCall && cid) {
      void invoke('broadcast_voice_state', {
        input: {
          channel_id: cid,
          is_muted: isMuted,
          is_deafened: isDeafened,
          is_camera_on: isCameraOn,
          is_screen_sharing: isScreenSharing,
          is_speaking: false,
        },
      }).catch(() => {});
    }
  });

  async function handleVoiceClick(ch: Channel | { id: string; name: string; channelType: string }) {
    const fullCh = channels.find((c) => c.id === ch.id);
    if (fullCh) {
      const p = channelPerms(fullCh);
      if (!p.has('view_channel')) {
        toastStore.warning('Bu kanalı görüntüleme iznin yok.');
        return;
      }
      if (!p.has('connect_voice')) {
        toastStore.warning('Bu ses kanalına bağlanma iznin yok');
        return;
      }
    }
    uiStore.navigate(ui.activeSpaceId, ch.id);
    if (media.isInCall && media.channelId === ch.id) {
      return;
    }
    joiningChannelId = ch.id;
    if (joiningSafetyTimer) clearTimeout(joiningSafetyTimer);
    joiningSafetyTimer = setTimeout(() => {
      joiningSafetyTimer = null;
      joiningChannelId = null;
    }, 15_000);
    try {
      if (media.isInCall) {
        await mediaStore.switchVoiceChannel(ch.id);
      } else {
        await mediaStore.joinVoice(ch.id);
      }
    } catch {
      // The join announced presence before connecting; only clear if no newer
      // room session has already replaced this attempt.
      if (!mediaStore.getRoom() || (media.channelId === ch.id && media.connectionState !== 'connected')) {
        void invoke('leave_voice_channel').catch(() => {});
      }
    } finally {
      clearJoiningSpinner();
    }
  }

  let menuOpen = $state(false);
  let menuX = $state(0);
  let menuY = $state(0);
  let menuItems = $state<ContextMenuItem[]>([]);

  async function deleteChannel(ch: { id: string; name: string }) {
    const ok = await uiStore.confirm(
      `"${ch.name}" kanalını ve tüm içeriklerini silmek istediğine emin misin?`,
      { title: 'Kanalı Sil', confirmLabel: 'Sil', danger: true }
    );
    if (!ok) return;
    try {
      await channelApi.delete(ch.id);
      if (currentSpace) {
        await spaceStore.loadChannels(currentSpace.id);
      }
      toastStore.success('Kanal silindi.');
    } catch (err) {
      toastStore.error(humanizeError(err, 'Kanal silinemedi.'));
    }
  }

  function openChannelMenu(e: MouseEvent, ch: { id: string; name: string; channelType: string }) {
    e.preventDefault();
    e.stopPropagation();
    const perms = $permissionsStore;
    const canManageChannel = perms.isOwner || perms.has('manage_channels');

    const isMuted = $mutedChannelsStore.has(ch.id);

    const items: ContextMenuItem[] = [
      {
        label: ch.channelType === 'voice' ? 'Sese Bağlan' : 'Kanalı Aç',
        icon: ch.channelType === 'voice' ? 'volume' : 'chat',
        onClick: () => {
          if (ch.channelType === 'voice') {
            void handleVoiceClick(ch);
          } else {
            uiStore.navigate(ui.activeSpaceId, ch.id);
          }
        },
      },
    ];

    if (ch.channelType !== 'voice') {
      items.push({
        label: 'Okundu Olarak İşaretle',
        icon: 'check',
        onClick: () => {
          spaceStore.markRead(ch.id);
          notificationStore.markChannelRead(ch.id);
          void messageApi.markAsRead(ch.id).catch(() => {});
          toastStore.success(`#${ch.name} okundu olarak işaretlendi.`);
        },
      });
    }

    items.push({
      label: isMuted ? 'Kanalın Sesini Aç' : 'Kanalı Sustur',
      icon: isMuted ? 'bell' : 'volume-x',
      onClick: () => {
        const nowMuted = toggleChannelMute(ch.id);
        toastStore.success(nowMuted ? `#${ch.name} susturuldu.` : `#${ch.name} bildirimleri açıldı.`);
      },
    });

    if (canManageChannel) {
      items.push({
        label: 'Kanalı Düzenle & İzinler',
        icon: 'settings',
        onClick: () => {
          uiStore.openModal('channel-edit', { spaceId: currentSpace?.id, channelId: ch.id });
        },
      });
    }

    items.push(
      { label: '', separator: true },
      {
        label: 'Kanal Bağlantısını Kopyala',
        icon: 'link',
        onClick: async () => {
          await copyText(`https://ttmadethat.shop/channel/${ch.id}`);
          toastStore.success('Kanal bağlantısı kopyalandı.');
        },
      },
    );

    if (typeof localStorage === 'undefined' || localStorage.getItem('ldchat_dev_mode') !== 'false') {
      items.push({
        label: 'Kanal ID\'sini Kopyala',
        icon: 'copy',
        onClick: async () => {
          await copyText(ch.id);
          toastStore.success('Kanal ID\'si kopyalandı.');
        },
      });
    }

    if (ch.channelType === 'voice') {
      items.push(
        { label: '', separator: true },
        {
          label: media.isInCall && media.channelId === ch.id ? 'Kanaldan Ayrıl' : 'Sese Katıl',
          icon: media.isInCall && media.channelId === ch.id ? 'phone-off' : 'volume',
          onClick: () => {
            if (media.isInCall && media.channelId === ch.id) {
              void mediaStore.leaveVoice();
            } else {
              void handleVoiceClick(ch);
            }
          },
        },
      );
    }

    if (canManageChannel) {
      items.push(
        { label: '', separator: true },
        {
          label: 'Kanalı Sil',
          icon: 'x',
          danger: true,
          onClick: () => void deleteChannel(ch),
        },
      );
    }

    menuItems = items;
    menuX = e.clientX;
    menuY = e.clientY;
    menuOpen = true;
  }

  function openDmMenu(e: MouseEvent, dm: Channel) {
    e.preventDefault();
    e.stopPropagation();
    const meta = resolveDmMeta(dm);
    const isMuted = $mutedChannelsStore.has(dm.id);
    const items: ContextMenuItem[] = [
      {
        label: 'Sohbeti Aç',
        icon: 'chat',
        onClick: () => uiStore.navigateDm(dm.id),
      },
      {
        label: 'Okundu Olarak İşaretle',
        icon: 'check',
        onClick: () => {
          spaceStore.markRead(dm.id);
          notificationStore.markChannelRead(dm.id);
          void messageApi.markAsRead(dm.id).catch(() => {});
          toastStore.success(`${meta.name} okundu olarak işaretlendi.`);
        },
      },
      {
        label: isMuted ? 'Sohbetin Sesini Aç' : 'Sohbeti Sustur',
        icon: isMuted ? 'bell' : 'volume-x',
        onClick: () => {
          const nowMuted = toggleChannelMute(dm.id);
          toastStore.success(nowMuted ? `${meta.name} susturuldu.` : `${meta.name} bildirimleri açıldı.`);
        },
      },
      {
        label: 'Sesli Ara',
        icon: 'phone',
        onClick: () => void startCallInDm(dm.id, false),
      },
      {
        label: 'Görüntülü Ara',
        icon: 'video',
        onClick: () => void startCallInDm(dm.id, true),
      },
    ];

    if (!meta.isGroup && meta.peerId) {
      items.push({
        label: 'Profili Gör',
        icon: 'user',
        onClick: () => {
          uiStore.openModal('user-profile', {
            userId: meta.peerId!,
            username: meta.username || meta.name,
            displayName: meta.name,
            avatarHash: meta.avatarHash,
            onlineStatus: meta.presence ?? 'offline',
          });
        },
      });
    }

    const devItems: ContextMenuItem[] = [];
    if (isDevMode()) {
      devItems.push({
        label: 'Kanal ID\'sini Kopyala',
        icon: 'copy',
        onClick: async () => {
          await copyText(dm.id);
          toastStore.success('ID kopyalandı.');
        },
      });
    }

    items.push(
      { label: '', separator: true },
      {
        label: 'Sohbeti Listeden Gizle',
        icon: 'x',
        onClick: () => hideDmChannel(dm.id),
      },
      {
        label: 'DM Bağlantısını Kopyala',
        icon: 'link',
        onClick: async () => {
          await copyText(`https://ttmadethat.shop/dm/${dm.id}`);
          toastStore.success('DM bağlantısı kopyalandı.');
        },
      },
      ...devItems,
    );

    menuItems = items;
    menuX = e.clientX;
    menuY = e.clientY;
    menuOpen = true;
  }

  // Collapsible categories state
  let collapsedCategories = $state<Record<string, boolean>>({});
  function toggleCategory(catKey: string) {
    collapsedCategories[catKey] = !collapsedCategories[catKey];
  }

  // Audio quick popover state in voice bar
  let audioPopOpen = $state(false);
  let masterVolume = $state(100);

  function voiceRowId(id: string): string {
    return id.replace(/^bot-/, '');
  }

  function openVoiceProfile(p: { id: string; userId?: string; name: string; avatarHash?: string | null; isBot?: boolean }, event?: MouseEvent): void {
    event?.preventDefault();
    event?.stopPropagation();
    if (memberDragJustEnded) return;
    const userId = p.userId ?? voiceRowId(p.id);
    if (!userId || userId.length < 8) return;
    const avatar = p.avatarHash
      ?? memberAvatars[p.id]
      ?? memberAvatars[userId]
      ?? memberAvatarsByName[p.name?.toLowerCase()]
      ?? null;
    const gradient = memberGradients[p.id]
      ?? memberGradients[userId]
      ?? memberGradientsByName[p.name?.toLowerCase()]
      ?? null;
    uiStore.openModal('user-profile', {
      userId,
      username: p.name,
      displayName: p.name,
      avatarHash: avatar,
      profileGradient: gradient,
      onlineStatus: 'online',
      isBot: !!p.isBot || p.id.startsWith('bot-'),
    });
  }

  function openVoiceParticipantMenu(
    e: MouseEvent,
    p: { id: string; userId?: string; name: string; avatarHash?: string | null; isMuted?: boolean; isDeafened?: boolean; isBot?: boolean },
    channelIdCtx?: string,
  ) {
    e.preventDefault();
    e.stopPropagation();
    const uid = p.userId ?? voiceRowId(p.id);
    const volKey = uid;
    const isSelf = auth.identity?.id === uid;
    const pIsBot = !!p.isBot || p.id.startsWith('bot-');
    const targetIsOwner = currentSpace?.ownerId === uid;
    let currentVol = Math.round(mediaStore.getParticipantVolume(volKey) * 100);
    const items: ContextMenuItem[] = [
      {
        label: 'Kullanıcı Sesi',
        icon: 'volume',
        isSlider: true,
        sliderValue: currentVol,
        sliderMin: 0,
        sliderMax: 200,
        onSliderChange: (val: number) => {
          currentVol = val;
          mediaStore.setParticipantVolume(volKey, val / 100);
        },
      },
      {
        label: currentVol === 0 ? 'Sesi Aç' : 'Kullanıcıyı Sustur',
        icon: currentVol === 0 ? 'volume' : 'volume-x',
        onClick: () => {
          const next = currentVol === 0 ? 100 : 0;
          currentVol = next;
          mediaStore.setParticipantVolume(volKey, next / 100);
        },
      },
      { label: '', separator: true },
      {
        label: 'Profili Gör',
        icon: 'user',
        onClick: () => {
          uiStore.openModal('user-profile', {
            userId: uid,
            username: p.name,
            displayName: p.name,
            avatarHash: p.avatarHash,
            isBot: pIsBot,
          });
        },
      },
      {
        label: 'Kullanıcı Adını Kopyala',
        icon: 'copy',
        onClick: async () => {
          await copyText(`@${p.name}`);
          toastStore.success('Kullanıcı adı kopyalandı.');
        },
      },
    ];

    if (currentSpace && !isSelf && !pIsBot && uid.length >= 8) {
      const canMuteTarget = permissionsStore.canManageTarget(uid, targetIsOwner, 'mute_members');
      const canDeafenTarget = permissionsStore.canManageTarget(uid, targetIsOwner, 'deafen_members');
      const canMoveTarget = permissionsStore.canManageTarget(uid, targetIsOwner, 'move_members');
      const otherVoiceChannels = visibleVoiceChannels.filter((vc) => vc.id !== channelIdCtx);

      if (canMuteTarget || canDeafenTarget || canMoveTarget) {
        items.push({ label: '', separator: true });
      }
      if (canMuteTarget) {
        items.push({
          label: p.isMuted ? 'Sunucu Susturmasını Kaldır' : 'Sunucuda Sustur',
          icon: p.isMuted ? 'mic' : 'mic-off',
          onClick: async () => {
            try {
              await voiceApi.moderateMember({
                spaceId: currentSpace.id,
                targetUserId: uid,
                action: p.isMuted ? 'server_unmute' : 'server_mute',
              });
              toastStore.success(p.isMuted ? `${p.name} sunucu susturması kaldırıldı.` : `${p.name} sunucuda susturuldu.`);
            } catch (err) {
              toastStore.error(humanizeError(err, 'Susturma işlemi başarısız oldu.'));
            }
          },
        });
      }
      if (canDeafenTarget) {
        items.push({
          label: p.isDeafened ? 'Sunucu Sağırlaştırmasını Kaldır' : 'Sunucuda Sağırlaştır',
          icon: p.isDeafened ? 'volume' : 'volume-x',
          onClick: async () => {
            try {
              await voiceApi.moderateMember({
                spaceId: currentSpace.id,
                targetUserId: uid,
                action: p.isDeafened ? 'server_undeafen' : 'server_deafen',
              });
              toastStore.success(p.isDeafened ? `${p.name} sağırlaştırması kaldırıldı.` : `${p.name} sunucuda sağırlaştırıldı.`);
            } catch (err) {
              toastStore.error(humanizeError(err, 'Sağırlaştırma işlemi başarısız oldu.'));
            }
          },
        });
      }
      if (canMoveTarget && channelIdCtx) {
        for (const vc of otherVoiceChannels) {
          items.push({
            label: `Taşı: ${vc.name}`,
            icon: 'arrow-right',
            onClick: () =>
              void executeVoiceMove({ userId: uid, userName: p.name, fromChannelId: channelIdCtx }, vc),
          });
        }
      }
      if (canMoveTarget) {
        items.push({
          label: 'Bağlantıyı Kes',
          icon: 'phone-off',
          danger: true,
          onClick: async () => {
            try {
              await voiceApi.moderateMember({
                spaceId: currentSpace.id,
                targetUserId: uid,
                action: 'disconnect',
              });
              toastStore.success(`${p.name} ses kanalından çıkarıldı.`);
            } catch (err) {
              toastStore.error(humanizeError(err, 'Bağlantı kesilemedi.'));
            }
          },
        });
      }
    }

    menuItems = items;
    menuX = e.clientX;
    menuY = e.clientY;
    menuOpen = true;
  }

  function openVoiceSelfMenu(e: MouseEvent) {
    e.preventDefault();
    e.stopPropagation();
    menuItems = [
      {
        label: media.isMuted ? 'Mikrofonu Aç' : 'Mikrofonu Kapat',
        icon: media.isMuted ? 'mic-off' : 'mic',
        onClick: () => void mediaStore.toggleMute(),
      },
      {
        label: media.isDeafened ? 'Kulaklığı Aç' : 'Kulaklığı Kapat',
        icon: media.isDeafened ? 'volume-x' : 'volume',
        onClick: () => void mediaStore.toggleDeafen(),
      },
      {
        label: media.isCameraOn ? 'Kamerayı Kapat' : 'Kamerayı Aç',
        icon: media.isCameraOn ? 'camera' : 'video-off',
        onClick: () => void mediaStore.toggleCamera(),
      },
      { label: '', separator: true },
      {
        label: 'Ses Ayarları',
        icon: 'settings',
        onClick: () => {
          uiStore.setSettingsTab('audio-video');
          uiStore.openModal('settings');
        },
      },
    ];
    menuX = e.clientX;
    menuY = e.clientY;
    menuOpen = true;
  }

  const canManageSpace = $derived(
    $permissionsStore.isOwner ||
    $permissionsStore.has('manage_space') ||
    $permissionsStore.has('manage_roles') ||
    $permissionsStore.has('manage_channels')
  );

  // ── Kanal sıralama (Pointer Events — WebView2'de HTML5 drag çalışmıyor) ──
  const activeSpaceForPerms = $derived(
    $spaceStore.spaces.find(s => s.id === ui.activeSpaceId) ?? null
  );
  const canReorderChannels = $derived(
    $permissionsStore.isOwner ||
    $permissionsStore.has('manage_channels') ||
    activeSpaceForPerms?.isOwner === true
  );
  let channelScrollEl = $state<HTMLElement | null>(null);
  let dragChannelId = $state<string | null>(null);
  let dragActive = $state(false);
  let dragOverId = $state<string | null>(null);
  let dragOverAfter = $state(false);
  let reorderBusy = $state(false);
  let suppressNextClick = false;
  let pointerStart: { x: number; y: number } | null = null;
  let pointerCleanup: (() => void) | null = null;

  function channelGroup(ch: Channel): 'text' | 'voice' {
    return ch.channelType === 'voice' ? 'voice' : 'text';
  }

  function resetDrag() {
    dragChannelId = null;
    dragOverId = null;
    dragOverAfter = false;
    dragActive = false;
    pointerStart = null;
  }

  function cleanupPointer() {
    pointerCleanup?.();
    pointerCleanup = null;
    if (typeof document !== 'undefined') document.body.style.userSelect = '';
  }

  function onChannelPointerDown(event: PointerEvent, ch: Channel) {
    console.debug('[channel-reorder] pointerdown', { channel: ch.name, canReorder: canReorderChannels, button: event.button });
    if (!canReorderChannels || event.button !== 0) return;
    if ((event.target as Element | null)?.closest('[data-no-drag]')) return;
    if ((event.target as Element | null)?.closest('.veil-drag-handle')) {
      event.preventDefault();
    }
    cleanupPointer();
    resetDrag();
    dragChannelId = ch.id;
    pointerStart = { x: event.clientX, y: event.clientY };

    const move = (e: PointerEvent) => onWindowPointerMove(e);
    const up = (e: PointerEvent) => onWindowPointerUp();
    const blur = () => onWindowPointerUp();
    pointerCleanup = () => {
      window.removeEventListener('pointermove', move);
      window.removeEventListener('pointerup', up);
      window.removeEventListener('pointercancel', up);
      window.removeEventListener('blur', blur);
    };
    window.addEventListener('pointermove', move);
    window.addEventListener('pointerup', up, { once: true });
    window.addEventListener('pointercancel', up, { once: true });
    window.addEventListener('blur', blur, { once: true });
  }

  function onWindowPointerMove(event: PointerEvent) {
    if (!pointerStart || !dragChannelId) return;
    const dx = Math.abs(event.clientX - pointerStart.x);
    const dy = Math.abs(event.clientY - pointerStart.y);
    if (!dragActive) {
      if (dx < 10 && dy < 10) return; // a plain click, let it through
      dragActive = true;
      console.debug('[channel-reorder] drag start', { channel: dragChannelId });
      if (typeof document !== 'undefined') document.body.style.userSelect = 'none';
    }

    const dragged = channels.find(c => c.id === dragChannelId);
    if (!dragged || !channelScrollEl) return;
    const group = channelGroup(dragged);
    const rows = Array.from(
      channelScrollEl.querySelectorAll<HTMLElement>(
        `[data-channel-row][data-channel-group="${group}"]`
      )
    );
    let overId: string | null = null;
    let overAfter = false;
    let bestDist = Number.POSITIVE_INFINITY;
    for (const row of rows) {
      const id = row.dataset.channelRow;
      if (!id || id === dragChannelId) continue;
      const rect = row.getBoundingClientRect();
      const mid = rect.top + rect.height / 2;
      const dist = Math.abs(event.clientY - mid);
      if (dist < bestDist) {
        bestDist = dist;
        overId = id;
        overAfter = event.clientY > mid;
      }
    }
    if (overId !== dragOverId) {
      console.debug('[channel-reorder] target', { overId, overAfter });
    }
    dragOverId = overId;
    dragOverAfter = overAfter;
  }

  function onWindowPointerUp() {
    const wasActive = dragActive;
    const draggedId = dragChannelId;
    const targetId = dragOverId;
    const after = dragOverAfter;
    cleanupPointer();
    resetDrag();
    if (!wasActive) return; // normal click continues
    suppressNextClick = true;
    window.setTimeout(() => { suppressNextClick = false; }, 300);
    console.debug('[channel-reorder] drop', { draggedId, targetId, after });
    if (draggedId && targetId) void applyChannelReorder(draggedId, targetId, after);
    else console.debug('[channel-reorder] no target, keeping order');
  }

  function handleChannelClick(ch: Channel) {
    if (suppressNextClick) {
      suppressNextClick = false;
      return;
    }
    if (!channelPerms(ch).has('view_channel')) {
      toastStore.warning('Bu kanalı görüntüleme iznin yok.');
      return;
    }
    if (ch.channelType === 'voice') {
      void handleVoiceClick(ch);
    } else {
      uiStore.navigate(ui.activeSpaceId, ch.id);
    }
  }

  // ── Ses Kanalı Üye Taşıma (Yöneticiler için Sürükle-Bırak / Pointer Events) ─
  const canMoveVoiceMembers = $derived(
    $permissionsStore.isOwner ||
    $permissionsStore.isAdmin ||
    $permissionsStore.has('move_members') ||
    $permissionsStore.has('manage_channels') ||
    activeSpaceForPerms?.isOwner === true
  );

  interface MemberDragState {
    userId: string;
    userName: string;
    fromChannelId: string;
  }

  let memberDrag = $state<MemberDragState | null>(null);
  let memberDragActive = $state(false);
  let memberDropChannelId = $state<string | null>(null);
  let memberDragPos = $state({ x: 0, y: 0 });
  let memberDragStart: { x: number; y: number } | null = null;
  let memberDragCleanup: (() => void) | null = null;
  let memberDragJustEnded = false;

  function resetMemberDrag() {
    memberDrag = null;
    memberDragActive = false;
    memberDropChannelId = null;
    memberDragStart = null;
  }

  function cleanupMemberDragListeners() {
    memberDragCleanup?.();
    memberDragCleanup = null;
    if (typeof document !== 'undefined') document.body.style.userSelect = '';
  }

  function onVoiceMemberPointerDown(
    event: PointerEvent,
    userId: string,
    userName: string,
    fromChannelId: string,
    isBot = false,
  ) {
    if (!canMoveVoiceMembers || isBot || event.button !== 0 || !userId || userId.length < 8) return;
    if (
      auth.identity?.id !== userId &&
      !permissionsStore.canManageTarget(userId, currentSpace?.ownerId === userId, 'move_members') &&
      !permissionsStore.canManageTarget(userId, currentSpace?.ownerId === userId, 'manage_channels')
    ) {
      return;
    }
    event.stopPropagation();
    cleanupMemberDragListeners();
    resetMemberDrag();
    memberDrag = { userId, userName, fromChannelId };
    memberDragStart = { x: event.clientX, y: event.clientY };
    memberDragPos = { x: event.clientX, y: event.clientY };

    const onMove = (e: PointerEvent) => {
      if (!memberDragStart || !memberDrag) return;
      const dx = Math.abs(e.clientX - memberDragStart.x);
      const dy = Math.abs(e.clientY - memberDragStart.y);
      if (!memberDragActive) {
        if (dx < 10 && dy < 10) return;
        memberDragActive = true;
        if (typeof document !== 'undefined') document.body.style.userSelect = 'none';
      }
      memberDragPos = { x: e.clientX, y: e.clientY };
      const el = document.elementFromPoint(e.clientX, e.clientY);
      const dropEl = el?.closest<HTMLElement>('[data-voice-drop-channel]');
      const targetId = dropEl?.dataset.voiceDropChannel ?? null;
      memberDropChannelId = targetId && targetId !== memberDrag.fromChannelId ? targetId : null;
    };

    const onUp = () => {
      const wasActive = memberDragActive;
      const dragged = memberDrag;
      const targetChannelId = memberDropChannelId;
      cleanupMemberDragListeners();
      resetMemberDrag();

      if (!wasActive || !dragged) return;
      memberDragJustEnded = true;
      window.setTimeout(() => { memberDragJustEnded = false; }, 250);

      if (!targetChannelId || targetChannelId === dragged.fromChannelId) return;
      const targetCh = channels.find((c) => c.id === targetChannelId && c.channelType === 'voice');
      if (!targetCh || !currentSpace) return;

      void executeVoiceMove(dragged, targetCh);
    };

    memberDragCleanup = () => {
      window.removeEventListener('pointermove', onMove);
      window.removeEventListener('pointerup', onUp);
      window.removeEventListener('pointercancel', onUp);
      window.removeEventListener('blur', onUp);
    };
    window.addEventListener('pointermove', onMove);
    window.addEventListener('pointerup', onUp, { once: true });
    window.addEventListener('pointercancel', onUp, { once: true });
    window.addEventListener('blur', onUp, { once: true });
  }

  async function executeVoiceMove(dragged: MemberDragState, targetCh: Channel) {
    if (!currentSpace) return;
    if (auth.identity?.id === dragged.userId) {
      toastStore.info(`${targetCh.name} kanalına taşındın.`);
      await mediaStore.joinVoice(targetCh.id, media.isCameraOn);
      return;
    }

    try {
      await voiceApi.moveMember({
        spaceId: currentSpace.id,
        targetUserId: dragged.userId,
        fromChannelId: dragged.fromChannelId,
        targetChannelId: targetCh.id,
        targetChannelName: targetCh.name,
      });
      playSound('userMoved');
      toastStore.success(`${dragged.userName}, ${targetCh.name} kanalına taşındı.`);
    } catch (err) {
      toastStore.error(humanizeError(err, 'Üye ses kanalına taşınamadı.'));
    }
  }

  async function applyChannelReorder(draggedId: string, targetId: string, after: boolean) {
    if (!ui.activeSpaceId || reorderBusy) return;
    const dragged = channels.find(c => c.id === draggedId);
    const target = channels.find(c => c.id === targetId);
    if (!dragged || !target || channelGroup(dragged) !== channelGroup(target)) return;

    const groupMembers = channels.filter(c => channelGroup(c) === channelGroup(dragged));
    const fromIdx = groupMembers.findIndex(c => c.id === draggedId);
    const targetIdx = groupMembers.findIndex(c => c.id === targetId);
    if (fromIdx < 0 || targetIdx < 0) return;

    let insertAt = targetIdx + (after ? 1 : 0);
    const nextGroup = [...groupMembers];
    nextGroup.splice(fromIdx, 1);
    if (fromIdx < insertAt) insertAt -= 1;
    if (insertAt === fromIdx) return;
    nextGroup.splice(insertAt, 0, dragged);

    let cursor = 0;
    const orderedIds = channels.map(c =>
      channelGroup(c) === channelGroup(dragged) ? nextGroup[cursor++].id : c.id
    );
    const byId = new Map(channels.map(c => [c.id, c]));
    const optimistic = orderedIds.map((id, index) => ({ ...byId.get(id)!, position: index }));
    const spaceId = ui.activeSpaceId;
    const previous = channels;
    spaceStore.setChannels(spaceId, optimistic);
    reorderBusy = true;
    try {
      const updated = await channelApi.reorder({ spaceId, channelIds: orderedIds });
      console.debug('[channel-reorder] saved', { spaceId, count: orderedIds.length });
      spaceStore.setChannels(spaceId, updated);
    } catch (err) {
      spaceStore.setChannels(spaceId, previous);
      console.error('[channel-reorder] failed', err);
      toastStore.error(humanizeError(err, 'Kanal sırası kaydedilemedi.'));
    } finally {
      reorderBusy = false;
    }
  }
</script>

<aside class="veil-channels" class:open>
  <!-- Space name header -->
  {#if currentSpace}
    <div
      class="veil-space-hero-wrap"
      class:has-banner={hasSpaceBanner}
      class:collapsed={bannerCollapsed}
    >
      {#if hasSpaceBanner}
        <div class="veil-channel-banner-container">
          <BannerImage hash={currentSpace.bannerHash} alt="" class="veil-channel-banner" />
        </div>
      {/if}
      <div class="veil-channel-header" class:overlay={hasSpaceBanner && !bannerCollapsed}>
        {#if canManageSpace}
          <button
            type="button"
            class="veil-space-header-btn"
            onclick={() => {
              if (currentSpace) {
                uiStore.openModal('channel-settings', { spaceId: currentSpace.id });
              }
            }}
            title="Topluluk Ayarları"
          >
            <span class="veil-space-header-name">{currentSpace.name}</span>
          </button>
        {:else}
          <span class="veil-space-header-name">{currentSpace.name}</span>
        {/if}
        <div class="veil-space-header-actions">
          <button
            type="button"
            class="btn-icon veil-space-header-icon-btn"
            title="Hızlı Davet"
            aria-label="Sunucuya davet et"
            onclick={() => {
              if (currentSpace) {
                uiStore.openModal('invite', { spaceId: currentSpace.id });
              }
            }}
          >
            <Icon name="link" size={16} />
          </button>
          {#if canManageSpace}
            <button
              type="button"
              class="btn-icon veil-space-settings-btn veil-space-header-icon-btn"
              title="Topluluk Ayarları"
              aria-label="Topluluk ayarları"
              onclick={() => {
                if (currentSpace) {
                  uiStore.openModal('channel-settings', { spaceId: currentSpace.id });
                }
              }}
            >
              <Icon name="cog" size={16} />
            </button>
          {/if}
        </div>
      </div>
    </div>
  {:else}
    <div class="veil-channel-header veil-dm-search-header" role="banner">
      <button
        type="button"
        class="veil-dm-quick-btn"
        onclick={() => uiStore.openQuickSwitcher()}
        title="Hızlı Geçiş (Ctrl+K)"
        aria-label="Sohbet bul ya da başlat"
      >
        <span>Sohbet bul ya da başlat</span>
      </button>
    </div>
  {/if}

  <!-- Channel scroll area -->
  <div
    class="veil-channel-scroll"
    bind:this={channelScrollEl}
    onscroll={handleChannelScroll}
  >
    {#if ui.activeSpaceId}
      <!-- Text channels (text, announcement, forum) -->
      <div
        class="veil-category"
        role="button"
        tabindex="0"
        onclick={() => toggleCategory('text')}
        onkeydown={(e) => { if (e.key === 'Enter' || e.key === ' ') toggleCategory('text'); }}
      >
        <div class="veil-category-left">
          <span class="veil-category-caret" class:expanded={!collapsedCategories['text']} aria-hidden="true">
            <Icon name="arrow-right" size={10} />
          </span>
          <span>METİN KANALLARI</span>
        </div>
        {#if $permissionsStore.isOwner || $permissionsStore.has('manage_channels')}
          <button
            type="button"
            class="veil-category-action"
            title="Kanal Oluştur"
            aria-label="Metin Kanalı Oluştur"
            onclick={(e) => {
              e.stopPropagation();
              uiStore.openModal('create-channel', { spaceId: currentSpace?.id, defaultType: 'text' });
            }}
          >
            <Icon name="plus" size={14} />
          </button>
        {/if}
      </div>

      {#if !collapsedCategories['text']}
        {#each visibleTextChannels as ch (ch.id)}
          {@const chMuted = $mutedChannelsStore.has(ch.id)}
          {@const isActiveCh = ui.activeChannelId === ch.id}
          {@const canEditCh = $permissionsStore.isOwner || $permissionsStore.has('manage_channels')}
          {@const chPrivate = isChannelPrivate(ch, $permCache.roles)}
            {@const hasMentions = Boolean(ch.mentioned || (ch.mentionCount ?? 0) > 0)}
            <div
            class="veil-channel-row-wrap"
            class:active={isActiveCh}
            class:unread={$settingsPrefs.unreadBadgeEnabled && !chMuted && ch.unreadCount > 0}
            class:mentioned={$settingsPrefs.unreadBadgeEnabled && hasMentions}
          >
            <button
              class="veil-channel-item"
              class:active={isActiveCh}
              class:unread={$settingsPrefs.unreadBadgeEnabled && !chMuted && ch.unreadCount > 0}
              class:mentioned={$settingsPrefs.unreadBadgeEnabled && hasMentions}
              class:muted-channel={chMuted}
              class:dragging={dragChannelId === ch.id && dragActive}
              class:drag-before={dragOverId === ch.id && !dragOverAfter}
              class:drag-after={dragOverId === ch.id && dragOverAfter}
              class:reorderable={canReorderChannels}
              class:grabbing={dragActive && dragChannelId === ch.id}
              data-channel-row={ch.id}
              data-channel-group="text"
              aria-current={isActiveCh ? 'page' : undefined}
              title={canReorderChannels ? 'Sürükleyerek sırala' : undefined}
              onpointerdown={(e) => onChannelPointerDown(e, ch)}
              onclick={() => handleChannelClick(ch)}
              oncontextmenu={(e) => openChannelMenu(e, ch)}
            >
              {#if canReorderChannels}
                <span class="veil-drag-handle" aria-hidden="true"><i></i><i></i><i></i><i></i><i></i><i></i></span>
              {/if}
              <span
                class="veil-channel-icon"
                class:is-private={chPrivate}
                title={chPrivate ? 'Özel kanal (@everyone için gizli)' : undefined}
                aria-hidden="true"
              >
                <Icon name={channelIcon(ch.channelType)} size={17} />
                {#if chPrivate}
                  <span class="veil-channel-lock-badge" aria-label="Özel kanal">
                    <svg width="9" height="9" viewBox="0 0 16 16" fill="currentColor" aria-hidden="true">
                      <path d="M5.5 7V5a2.5 2.5 0 0 1 5 0v2h1a1.5 1.5 0 0 1 1.5 1.5v5a1.5 1.5 0 0 1-1.5 1.5h-7A1.5 1.5 0 0 1 3 13.5v-5A1.5 1.5 0 0 1 4.5 7h1Zm1.5 0h2V5a1 1 0 1 0-2 0v2Z" />
                    </svg>
                  </span>
                {/if}
              </span>
              <span class="veil-channel-name">{ch.name}</span>
              <span class="veil-channel-badges">
                {#if chMuted}
                  <span class="veil-channel-muted-icon" title="Kanal susturuldu" aria-label="Susturuldu">
                    <Icon name="volume-x" size={12} />
                  </span>
                {/if}
                {#if $settingsPrefs.unreadBadgeEnabled && hasMentions}
                  <span class="veil-badge" aria-label="Mention">
                    {(ch.mentionCount ?? 0) > 1 ? ch.mentionCount : '@'}
                  </span>
                {:else if $settingsPrefs.unreadBadgeEnabled && !chMuted && ch.unreadCount > 0}
                  <span class="veil-badge" aria-label="{ch.unreadCount} unread">
                    {ch.unreadCount > 99 ? '99+' : ch.unreadCount}
                  </span>
                {/if}
              </span>
            </button>
            <div class="veil-channel-inline-actions" data-no-drag>
              <button
                type="button"
                class="veil-channel-inline-btn"
                title="Davet Oluştur"
                aria-label="Kanala davet et"
                onclick={(e) => {
                  e.stopPropagation();
                  if (currentSpace) uiStore.openModal('invite', { spaceId: currentSpace.id, channelId: ch.id });
                }}
              >
                <Icon name="link" size={13} />
              </button>
              {#if canEditCh}
                <button
                  type="button"
                  class="veil-channel-inline-btn"
                  title="Kanalı Düzenle"
                  aria-label="Kanal ayarları"
                  onclick={(e) => {
                    e.stopPropagation();
                    if (currentSpace) uiStore.openModal('channel-edit', { spaceId: currentSpace.id, channelId: ch.id });
                  }}
                >
                  <Icon name="cog" size={13} />
                </button>
              {/if}
            </div>
          </div>
        {/each}
      {/if}

      <!-- Voice channels -->
      {#if visibleVoiceChannels.length > 0}
        <div
          class="veil-category"
          role="button"
          tabindex="0"
          onclick={() => toggleCategory('voice')}
          onkeydown={(e) => { if (e.key === 'Enter' || e.key === ' ') toggleCategory('voice'); }}
        >
          <div class="veil-category-left">
            <span class="veil-category-caret" class:expanded={!collapsedCategories['voice']} aria-hidden="true">
              <Icon name="arrow-right" size={10} />
            </span>
            <span>SES KANALLARI</span>
          </div>
          {#if $permissionsStore.isOwner || $permissionsStore.has('manage_channels')}
            <button
              type="button"
              class="veil-category-action"
              title="Ses Kanalı Oluştur"
              aria-label="Ses Kanalı Oluştur"
              onclick={(e) => {
                e.stopPropagation();
                uiStore.openModal('create-channel', { spaceId: currentSpace?.id, defaultType: 'voice' });
              }}
            >
              <Icon name="plus" size={14} />
            </button>
          {/if}
        </div>

        {#if !collapsedCategories['voice']}
          {#each visibleVoiceChannels as ch (ch.id)}
            {@const isActiveCh = ui.activeChannelId === ch.id}
            {@const canEditCh = $permissionsStore.isOwner || $permissionsStore.has('manage_channels')}
            {@const chPrivate = isChannelPrivate(ch, $permCache.roles)}
            {@const canConnect = channelPerms(ch).has('connect_voice')}
            {@const isChJoining = (joiningChannelId === ch.id || (media.channelId === ch.id && media.connectionState === 'connecting')) && !(media.channelId === ch.id && media.connectionState === 'connected')}
            <div
              class="veil-voice-channel"
              class:voice-drop-target={memberDragActive && memberDropChannelId === ch.id}
              data-voice-drop-channel={ch.id}
            >
              <div class="veil-channel-row-wrap" class:active={isActiveCh}>
                <button
                  class="veil-channel-item veil-voice-item"
                  class:active={isActiveCh}
                  class:locked={!canConnect}
                  class:connected={media.isInCall && media.channelId === ch.id && media.connectionState === 'connected'}
                  class:joining={isChJoining}
                  class:dragging={dragChannelId === ch.id && dragActive}
                  class:drag-before={dragOverId === ch.id && !dragOverAfter}
                  class:drag-after={dragOverId === ch.id && dragOverAfter}
                  class:reorderable={canReorderChannels}
                  class:grabbing={dragActive && dragChannelId === ch.id}
                  data-channel-row={ch.id}
                  data-channel-group="voice"
                  aria-pressed={media.isInCall && media.channelId === ch.id}
                  title={!canConnect ? 'Bu ses kanalına bağlanma iznin yok' : canReorderChannels ? 'Sürükleyerek sırala' : undefined}
                  onpointerdown={(e) => onChannelPointerDown(e, ch)}
                  onclick={() => handleChannelClick(ch)}
                  oncontextmenu={(e) => openChannelMenu(e, ch)}
                >
                  <span
                    class="veil-channel-icon"
                    class:is-private={chPrivate || !canConnect}
                    title={!canConnect ? 'Bağlanma izni kapalı' : chPrivate ? 'Özel kanal (@everyone için gizli)' : undefined}
                    aria-hidden="true"
                  >
                    {#if isChJoining}
                      <div class="veil-spinner veil-spinner-sm"></div>
                    {:else}
                      <Icon name="volume" size={17} />
                    {/if}
                    {#if chPrivate || !canConnect}
                      <span class="veil-channel-lock-badge" aria-label={!canConnect ? 'Kilitli ses kanalı' : 'Özel kanal'}>
                        <svg width="9" height="9" viewBox="0 0 16 16" fill="currentColor" aria-hidden="true">
                          <path d="M5.5 7V5a2.5 2.5 0 0 1 5 0v2h1a1.5 1.5 0 0 1 1.5 1.5v5a1.5 1.5 0 0 1-1.5 1.5h-7A1.5 1.5 0 0 1 3 13.5v-5A1.5 1.5 0 0 1 4.5 7h1Zm1.5 0h2V5a1 1 0 1 0-2 0v2Z" />
                        </svg>
                      </span>
                    {/if}
                  </span>
                  <span class="veil-channel-name">{ch.name}</span>
                  {#if media.isInCall && media.channelId === ch.id}
                    <span class="veil-live-badge" title="Bağlısın" aria-label="Bağlısın"><span class="veil-live-dot" aria-hidden="true"></span></span>
                  {/if}
                </button>
                <div class="veil-channel-inline-actions" data-no-drag>
                  <button
                    type="button"
                    class="veil-channel-inline-btn"
                    title="Davet Oluştur"
                    aria-label="Ses kanalına davet et"
                    onclick={(e) => {
                      e.stopPropagation();
                      if (currentSpace) uiStore.openModal('invite', { spaceId: currentSpace.id, channelId: ch.id });
                    }}
                  >
                    <Icon name="link" size={13} />
                  </button>
                  {#if canEditCh}
                    <button
                      type="button"
                      class="veil-channel-inline-btn"
                      title="Kanalı Düzenle"
                      aria-label="Ses kanalı ayarları"
                      onclick={(e) => {
                        e.stopPropagation();
                        if (currentSpace) uiStore.openModal('channel-edit', { spaceId: currentSpace.id, channelId: ch.id });
                      }}
                    >
                      <Icon name="cog" size={13} />
                    </button>
                  {/if}
                </div>
              </div>
              {#if media.isInCall && media.channelId === ch.id}
                <div class="veil-voice-members" role="list" aria-label="Ses kanalındakiler">
                  {#each media.participants as p (p.id)}
                    {@const pUserId = p.userId ?? voiceRowId(p.id)}
                    {@const pIsBot = !!p.isBot || p.id.startsWith('bot-')}
                    {@const pBadges = resolveVoiceBadges(p.id, p.name, pIsBot)}
                    <!-- svelte-ignore a11y_click_events_have_key_events a11y_no_noninteractive_element_interactions -->
<div
                      class="veil-voice-member"
                      class:movable={canMoveVoiceMembers && !pIsBot}
                      class:is-dragging={memberDragActive && memberDrag?.userId === pUserId}
                      role="button"
                      tabindex="0"
                      onkeydown={(e) => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); (e.currentTarget as HTMLElement).click(); } }}
                      title={canMoveVoiceMembers && !pIsBot ? `${p.name} (Başka ses kanalına sürükle)` : p.name}
                      onpointerdown={(e) => onVoiceMemberPointerDown(e, pUserId, p.name, ch.id, pIsBot)}
                      oncontextmenu={(e) => openVoiceParticipantMenu(e, p, ch.id)}
                      onclick={(e) => openVoiceProfile(p, e)}
                    >
                      <Avatar name={p.name} hash={p.avatarHash ?? memberAvatars[p.id] ?? memberAvatars[p.id.replace(/^bot-/, '')] ?? memberAvatarsByName[p.name?.toLowerCase()] ?? null} size="sm" speaking={!p.isMuted && isRemoteSpeaking($mediaSpeakingStore, p.id, p.userId, p.name)} />
                      <span class="veil-voice-name-wrap">
                        <span class="veil-voice-member-name" class:speaking={!p.isMuted && isRemoteSpeaking($mediaSpeakingStore, p.id, p.userId, p.name)}>{p.name}</span>
                        <ActivityBadges
                          totalGameSeconds={pBadges.game}
                          totalMusicSeconds={pBadges.music}
                          uniqueGamesCount={pBadges.gamesCnt}
                          uniqueArtistsCount={pBadges.artistsCnt}
                          showActivityBadges={pBadges.show}
                          isBot={pBadges.isBot}
                          size={16}
                        />
                      </span>
                      {#if p.isBot || p.id.startsWith('bot-')}
                        <span class="veil-bot-badge" title="Bot hesabı">BOT</span>
                      {/if}
                      <div class="veil-voice-badges">
                        {#if p.isMuted}
                          <span class="veil-voice-status-icon muted" title="Mikrofon Kapalı"><Icon name="mic-off" size={12} /></span>
                        {/if}
                        {#if p.isDeafened}
                          <span class="veil-voice-status-icon deafened" title="Kulaklık Kapalı"><Icon name="volume-x" size={12} /></span>
                        {/if}
                        {#if p.isVideoOn}
                          <span class="veil-voice-status-icon camera" title="Kamera Açık"><Icon name="camera" size={12} /></span>
                        {/if}
                        {#if p.isScreenSharing}
                          <span class="veil-voice-status-icon screen" title="Ekran Paylaşıyor"><Icon name="broadcast" size={12} /></span>
                        {/if}
                      </div>
                    </div>
                  {/each}
                  <!-- svelte-ignore a11y_click_events_have_key_events a11y_no_noninteractive_element_interactions -->
<div
                    class="veil-voice-member"
                    class:movable={canMoveVoiceMembers}
                    class:is-dragging={memberDragActive && memberDrag?.userId === auth.identity?.id}
                    role="button"
                    tabindex="0"
                    onkeydown={(e) => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); (e.currentTarget as HTMLElement).click(); } }}
                    onpointerdown={(e) => {
                      const selfId = auth.identity?.id;
                      const selfName = auth.identity?.displayName || auth.identity?.username || 'Sen';
                      if (selfId) onVoiceMemberPointerDown(e, selfId, selfName, ch.id, false);
                    }}
                    oncontextmenu={openVoiceSelfMenu}
                    onclick={(e) => { e.stopPropagation(); if (memberDragJustEnded) return; const id = auth.identity?.id; if (id) uiStore.openModal('user-profile', { userId: id, username: auth.identity?.username, displayName: auth.identity?.displayName, avatarHash: auth.identity?.avatarHash, onlineStatus: 'online' }); }}
                  >
                    <Avatar
                      name={auth.identity?.displayName || auth.identity?.username || 'Sen'}
                      hash={auth.identity?.avatarHash}
                      size="sm"
                      speaking={!media.isMuted && $mediaSpeakingStore.local}
                    />
                    <span class="veil-voice-name-wrap">
                      <span class="veil-voice-member-name" class:speaking={!media.isMuted && $mediaSpeakingStore.local}>
                        {auth.identity?.displayName || auth.identity?.username || 'Sen'}
                      </span>
                      <ActivityBadges
                        totalGameSeconds={auth.identity?.totalGameSeconds ?? 0}
                        totalMusicSeconds={auth.identity?.totalMusicSeconds ?? 0}
                        uniqueGamesCount={auth.identity?.uniqueGamesCount ?? 0}
                        uniqueArtistsCount={auth.identity?.uniqueArtistsCount ?? 0}
                        showActivityBadges={auth.identity?.showActivityBadges !== false}
                        isBot={false}
                        size={16}
                      />
                    </span>
                    <div class="veil-voice-badges">
                      {#if media.isMuted}
                        <span class="veil-voice-status-icon muted" title="Mikrofon Kapalı"><Icon name="mic-off" size={12} /></span>
                      {/if}
                      {#if media.isDeafened}
                        <span class="veil-voice-status-icon deafened" title="Kulaklık Kapalı"><Icon name="volume-x" size={12} /></span>
                      {/if}
                      {#if media.isCameraOn}
                        <span class="veil-voice-status-icon camera" title="Kamera Açık"><Icon name="camera" size={12} /></span>
                      {/if}
                      {#if media.isScreenSharing}
                        <span class="veil-voice-status-icon screen" title="Ekran Paylaşıyor"><Icon name="broadcast" size={12} /></span>
                      {/if}
                    </div>
                  </div>
                </div>
              {:else if (remoteVoiceUsers[ch.id]?.length ?? 0) > 0}
                <div class="veil-voice-members" role="list" aria-label="Ses kanalındakiler">
                  {#each remoteVoiceUsers[ch.id] as user (user.id)}
                    {@const rUserId = voiceRowId(user.id)}
                    {@const rBadges = resolveVoiceBadges(user.id, user.name, !!user.isBot)}
                    <!-- svelte-ignore a11y_click_events_have_key_events a11y_no_noninteractive_element_interactions -->
<div
                      class="veil-voice-member"
                      class:movable={canMoveVoiceMembers && !user.isBot}
                      class:is-dragging={memberDragActive && memberDrag?.userId === rUserId}
                      role="button"
                      tabindex="0"
                      onkeydown={(e) => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); (e.currentTarget as HTMLElement).click(); } }}
                      title={canMoveVoiceMembers && !user.isBot ? `${user.name} (Başka ses kanalına sürükle)` : user.name}
                      onpointerdown={(e) => onVoiceMemberPointerDown(e, rUserId, user.name, ch.id, !!user.isBot)}
                      oncontextmenu={(e) => openVoiceParticipantMenu(e, user, ch.id)}
                      onclick={(e) => openVoiceProfile(user, e)}
                    >
                      <Avatar name={user.name} hash={user.avatarHash ?? memberAvatars[user.id] ?? memberAvatars[user.id.replace(/^bot-/, '')] ?? memberAvatarsByName[user.name?.toLowerCase()] ?? null} size="sm" speaking={user.isSpeaking} />
                      <span class="veil-voice-name-wrap">
                        <span class="veil-voice-member-name" class:speaking={user.isSpeaking}>{user.name}</span>
                        <ActivityBadges
                          totalGameSeconds={rBadges.game}
                          totalMusicSeconds={rBadges.music}
                          uniqueGamesCount={rBadges.gamesCnt}
                          uniqueArtistsCount={rBadges.artistsCnt}
                          showActivityBadges={rBadges.show}
                          isBot={rBadges.isBot}
                          size={16}
                        />
                      </span>
                      {#if user.isBot}
                        <span class="veil-bot-badge" title="Bot hesabı">BOT</span>
                      {/if}
                      <div class="veil-voice-badges">
                        {#if user.isMuted}
                          <span class="veil-voice-status-icon muted" title="Mikrofon Kapalı"><Icon name="mic-off" size={12} /></span>
                        {/if}
                        {#if user.isDeafened}
                          <span class="veil-voice-status-icon deafened" title="Kulaklık Kapalı"><Icon name="volume-x" size={12} /></span>
                        {/if}
                        {#if user.isVideoOn}
                          <span class="veil-voice-status-icon camera" title="Kamera Açık"><Icon name="camera" size={12} /></span>
                        {/if}
                        {#if user.isScreenSharing}
                          <span class="veil-voice-status-icon screen" title="Ekran Paylaşıyor"><Icon name="broadcast" size={12} /></span>
                        {/if}
                      </div>
                    </div>
                  {/each}
                </div>
              {/if}
            </div>
          {/each}
        {/if}
      {/if}
    {:else}
      <!-- Discord-style Home top navigation -->
      <nav class="veil-home-nav" aria-label="Ana gezinme">
        <button
          type="button"
          class="veil-home-nav-btn"
          class:active={!ui.activeDmId && spaces.homeView === 'friends'}
          onclick={() => openHomeView('friends')}
        >
          <span class="veil-home-nav-icon" aria-hidden="true">
            <Icon name="users" size={18} />
          </span>
          <span class="veil-home-nav-label">Arkadaşlar</span>
          {#if pendingIncomingCount > 0}
            <span class="veil-badge veil-home-nav-badge" aria-label="{pendingIncomingCount} bekleyen istek">
              {pendingIncomingCount > 99 ? '99+' : pendingIncomingCount}
            </span>
          {/if}
        </button>

        <button
          type="button"
          class="veil-home-nav-btn"
          class:active={!ui.activeDmId && spaces.homeView === 'discover'}
          onclick={() => openHomeView('discover')}
        >
          <span class="veil-home-nav-icon" aria-hidden="true">
            <Icon name="compass" size={18} />
          </span>
          <span class="veil-home-nav-label">Toplulukları Keşfet</span>
        </button>
      </nav>

      <!-- Direct Messages section header -->
      <div class="veil-dm-section-header">
        <span class="veil-dm-section-title">DİREKT MESAJLAR</span>
        <button
          type="button"
          class="veil-dm-create-group-btn"
          title="Grup DM Oluştur"
          aria-label="Grup DM Oluştur"
          onclick={() => uiStore.openModal('create-group-dm')}
        >
          <Icon name="plus" size={14} />
        </button>
      </div>

      <!-- DM list -->
      {#if visibleDms.length === 0}
        <div class="veil-dm-sidebar-empty">
          <span>Henüz açık sohbet yok. Bir arkadaşına tıklayıp mesaj yaz.</span>
        </div>
      {:else}
        <div class="veil-dm-sidebar-list" role="list" aria-label="Direkt mesajlar">
          {#each visibleDms as dm (dm.id)}
            {@const meta = resolveDmMeta(dm)}
            {@const dmMuted = $mutedChannelsStore.has(dm.id)}
            {@const isInThisCall = media.isInCall && media.channelId === dm.id}
            <div
              class="veil-dm-row-wrap"
              class:active={ui.activeDmId === dm.id}
              class:unread={$settingsPrefs.unreadBadgeEnabled && !dmMuted && dm.unreadCount > 0}
              role="listitem"
            >
              <button
                type="button"
                class="veil-channel-item veil-dm-item-btn"
                class:active={ui.activeDmId === dm.id}
                class:unread={$settingsPrefs.unreadBadgeEnabled && !dmMuted && dm.unreadCount > 0}
                class:muted-channel={dmMuted}
                onclick={() => {
                  uiStore.navigateDm(dm.id);
                }}
                oncontextmenu={(e) => openDmMenu(e, dm)}
              >
                {#if meta.isGroup}
                  <div class="veil-dm-group-icon" aria-hidden="true">
                    <Icon name="users" size={14} />
                  </div>
                {:else}
                  <div class="veil-dm-avatar-wrap" aria-hidden="true">
                    <Avatar
                      name={meta.name}
                      hash={meta.avatarHash}
                      presence={meta.presence}
                      size="md"
                    />
                  </div>
                {/if}
                <div class="veil-dm-text-col">
                  {#if meta.isGroup}
                    <span class="veil-channel-name" data-streamer-mask="dm">
                      {$streamerMode.enabled && $streamerMode.hideDmContent ? maskDmText(meta.name) : meta.name}
                    </span>
                    <span class="veil-dm-sub-label">Grup DM</span>
                  {:else}
                    <span class="veil-dm-name-row">
                      <span class="veil-channel-name" data-streamer-mask="dm">
                        {$streamerMode.enabled && $streamerMode.hideDmContent ? maskDmText(meta.name) : meta.name}
                      </span>
                      <ActivityBadges
                        totalGameSeconds={meta.totalGameSeconds}
                        totalMusicSeconds={meta.totalMusicSeconds}
                        uniqueGamesCount={meta.uniqueGamesCount}
                        uniqueArtistsCount={meta.uniqueArtistsCount}
                        showActivityBadges={meta.showActivityBadges}
                        size={16}
                      />
                    </span>
                  {/if}
                </div>
                {#if isInThisCall}
                  <span class="veil-dm-call-live" title="Aktif arama" aria-label="Aktif arama">
                    <Icon name="volume" size={13} />
                  </span>
                {/if}
                {#if dmMuted}
                  <span class="veil-channel-muted-icon" title="Sohbet susturuldu" aria-label="Susturuldu">
                    <Icon name="volume-x" size={12} />
                  </span>
                {:else if $settingsPrefs.unreadBadgeEnabled && dm.unreadCount > 0}
                  <span class="veil-badge">{dm.unreadCount > 99 ? '99+' : dm.unreadCount}</span>
                {/if}
              </button>
              <button
                type="button"
                class="veil-dm-close-btn"
                title="Sohbeti gizle"
                aria-label="{meta.name} sohbetini gizle"
                onclick={(e) => {
                  e.stopPropagation();
                  hideDmChannel(dm.id);
                }}
              >
                <Icon name="x" size={13} />
              </button>
            </div>
          {/each}
        </div>
      {/if}
    {/if}
  </div>
  {#if memberDragActive && memberDrag}
    <div
      class="veil-member-drag-ghost"
      style="left:{memberDragPos.x + 12}px; top:{memberDragPos.y + 10}px;"
      aria-hidden="true"
    >
      <Icon name="volume" size={13} />
      <span>{memberDrag.userName}</span>
    </div>
  {/if}
</aside>

<style>
  .veil-voice-channel {
    position: relative;
    border-radius: 6px;
    transition: background-color 0.12s ease, box-shadow 0.12s ease;
  }
  .veil-voice-channel.voice-drop-target {
    background: color-mix(in srgb, var(--veil-brand, #10b981) 14%, transparent);
    box-shadow: inset 0 0 0 1.5px var(--veil-brand, #10b981);
  }
  .veil-channel-icon {
    position: relative;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    flex-shrink: 0;
  }
  .veil-channel-lock-badge {
    z-index: 2;
    overflow: visible;
    line-height: 0;
    position: absolute;
    top: -3px;
    right: -4px;
    width: 12px;
    height: 12px;
    border-radius: 999px;
    background: var(--veil-lock-cutout, var(--veil-channel-bg));
    box-shadow: 0 0 0 1.5px var(--veil-lock-cutout, var(--veil-channel-bg));
    color: currentColor;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    pointer-events: none;
  }
  .veil-space-hero-wrap {
    display: flex;
    flex-direction: column;
    flex-shrink: 0;
    position: relative;
    padding: 0;
    margin: 0;
    background: var(--veil-bg-elevated);
    border-bottom: 1px solid var(--veil-border-subtle);
    overflow: hidden;
  }
  .veil-space-hero-wrap.has-banner {
    position: relative;
    display: block;
    width: 100%;
    height: var(--community-banner-height, 135px);
    min-height: var(--community-banner-height, 135px);
    max-height: var(--community-banner-height, 135px);
    overflow: hidden;
    padding: 0;
    margin: 0;
    border-bottom: none;
    transition: height 180ms ease, min-height 180ms ease, max-height 180ms ease;
  }
  .veil-space-hero-wrap.has-banner.collapsed {
    height: 48px;
    min-height: 48px;
    max-height: 48px;
    border-bottom: 1px solid var(--veil-border-subtle);
  }
  .veil-channel-banner-container {
    position: absolute;
    inset: 0;
    width: 100%;
    height: 100%;
    min-height: 0;
    max-height: none;
    aspect-ratio: auto;
    overflow: hidden;
    padding: 0;
    margin: 0;
    background: var(--veil-bg-surface);
    transition: opacity 180ms ease;
  }
  .veil-space-hero-wrap.has-banner.collapsed .veil-channel-banner-container {
    opacity: 0;
  }
  .veil-space-hero-wrap.has-banner :global(.veil-banner-wrapper.veil-channel-banner) {
    position: absolute;
    inset: 0;
    width: 100%;
    height: 100%;
    min-height: 0;
    max-height: none;
    aspect-ratio: auto;
    display: block;
    overflow: hidden;
    padding: 0;
    margin: 0;
  }
  .veil-space-hero-wrap.has-banner :global(.veil-banner-wrapper.veil-channel-banner img),
  .veil-space-hero-wrap.has-banner :global(.veil-banner-wrapper.veil-channel-banner video) {
    position: absolute;
    inset: 0;
    width: 100%;
    height: 100%;
    min-width: 100%;
    min-height: 100%;
    max-width: none;
    max-height: none;
    aspect-ratio: auto;
    object-fit: cover;
    object-position: center center;
    display: block;
    margin: 0;
    padding: 0;
    transform: none;
  }
  .veil-space-hero-wrap.has-banner :global(.veil-banner-wrapper.veil-channel-banner .veil-banner-gradient) {
    display: none;
  }
  .veil-channels {
    width: 100%;
    min-width: 0;
    min-height: 0;
    height: 100%;
    display: flex;
    flex-direction: column;
    overflow: hidden;
    background: var(--veil-channel-bg);
  }
  .veil-channel-header {
    height: 48px;
    min-height: 48px;
    max-height: 48px;
    display: flex;
    align-items: center;
    padding: 0 12px 0 16px;
    font-weight: 700;
    font-size: 15px;
    letter-spacing: -0.01em;
    flex-shrink: 0;
    gap: 8px;
    box-sizing: border-box;
    background: var(--veil-channel-bg);
    transition: background-color 180ms ease;
  }
  .veil-space-hero-wrap.has-banner .veil-channel-header {
    position: absolute;
    top: 0;
    left: 0;
    right: 0;
    height: 48px;
    padding: 0 12px;
    z-index: 2;
  }
  .veil-channel-header.overlay {
    background: linear-gradient(180deg, rgba(0, 0, 0, 0.72) 0%, rgba(0, 0, 0, 0) 100%);
  }
  .veil-space-header-btn {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    background: transparent;
    border: none;
    font-size: 15px;
    font-weight: 700;
    letter-spacing: -0.01em;
    color: var(--veil-text-primary);
    cursor: pointer;
    flex: 1;
    min-width: 0;
    text-align: left;
    padding: 0;
  }
  .veil-space-header-name {
    flex: 1;
    min-width: 0;
    font-size: 15px;
    font-weight: 700;
    letter-spacing: -0.01em;
    color: var(--veil-text-primary);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .veil-channel-header.overlay .veil-space-header-name {
    color: #ffffff;
    text-shadow: 0 1px 3px rgba(0, 0, 0, 0.55);
  }
  .veil-space-header-actions {
    display: inline-flex;
    align-items: center;
    gap: 2px;
    flex-shrink: 0;
  }
  .veil-space-header-icon-btn {
    width: 28px;
    height: 28px;
    border-radius: 6px;
    color: var(--veil-text-secondary);
  }
  .veil-channel-header.overlay .veil-space-header-icon-btn {
    color: #f3f4f6;
  }
  .veil-channel-header.overlay .veil-space-header-icon-btn:hover {
    background: rgba(0, 0, 0, 0.35);
    color: #ffffff;
  }
  .veil-category {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 0 6px;
    margin: 14px 8px 3px;
    font-size: 11px;
    font-weight: 700;
    letter-spacing: 0.03em;
    text-transform: uppercase;
    color: #9ca3af;
  }
  .veil-category-left { gap: 4px; }
  .veil-channel-row-wrap {
    position: relative;
    display: flex;
    align-items: center;
    margin: 1px 8px;
  }
  .veil-channel-item {
    position: relative;
    height: 36px;
    min-height: 36px;
    padding: 0 8px;
    margin: 0;
    width: 100%;
    border-radius: 5px;
    gap: 7px;
    color: #9ca3af;
    font-size: 15.5px;
    font-weight: 500;
    line-height: 1.3;
  }
  .veil-channel-item:not(.veil-dm-item-btn) .veil-channel-name {
    font-size: 15.5px;
    font-weight: 500;
    line-height: 1.3;
  }
  .veil-channel-item:hover,
  .veil-channel-row-wrap:hover .veil-channel-item {
    background: color-mix(in srgb, var(--veil-text-primary) 5%, transparent);
    color: var(--veil-text-primary);
  }
  .veil-channel-row-wrap:hover .veil-channel-item,
  .veil-channel-row-wrap.active .veil-channel-item {
    padding-right: 48px;
  }
  .veil-channel-inline-actions {
    position: absolute;
    right: 6px;
    top: 50%;
    transform: translateY(-50%);
    display: none;
    align-items: center;
    gap: 2px;
    z-index: 2;
  }
  .veil-channel-row-wrap:hover .veil-channel-inline-actions,
  .veil-channel-row-wrap.active .veil-channel-inline-actions {
    display: inline-flex;
  }
  .veil-channel-inline-btn {
    width: 20px;
    height: 20px;
    border: none;
    border-radius: 4px;
    background: transparent;
    color: var(--veil-text-muted);
    display: inline-flex;
    align-items: center;
    justify-content: center;
    cursor: pointer;
    padding: 0;
  }
  .veil-channel-inline-btn:hover {
    color: var(--veil-text-primary);
    background: color-mix(in srgb, currentColor 10%, transparent);
  }
  .veil-channel-item.reorderable {
    cursor: grab;
    touch-action: none;
  }
  .veil-drag-handle {
    display: inline-grid;
    grid-template-columns: repeat(2, 3px);
    grid-template-rows: repeat(3, 3px);
    gap: 2px;
    width: 8px;
    flex-shrink: 0;
    margin-right: -2px;
    cursor: grab;
    opacity: 0;
    transition: opacity 0.12s ease;
  }
  .veil-channel-item:hover .veil-drag-handle,
  .veil-channel-item.grabbing .veil-drag-handle {
    opacity: 1;
  }
  .veil-drag-handle i {
    display: block;
    width: 3px;
    height: 3px;
    border-radius: 50%;
    background: #64748b;
  }
  .veil-channel-item.grabbing .veil-drag-handle i {
    background: #10b981;
  }
  .veil-channel-item.grabbing {
    cursor: grabbing;
  }
  .veil-channel-item.dragging {
    opacity: 0.45;
  }
  .veil-channel-item.drag-before::before,
  .veil-channel-item.drag-after::after {
    content: '';
    position: absolute;
    left: 8px;
    right: 8px;
    height: 2px;
    border-radius: 2px;
    background: #10b981;
    pointer-events: none;
  }
  .veil-channel-item.drag-before::before {
    top: -1px;
  }
  .veil-channel-item.drag-after::after {
    bottom: -1px;
  }
  .veil-channel-item:hover {
    --veil-lock-cutout: var(--veil-channel-hover);
  }
  .veil-channel-item.active {
    --veil-lock-cutout: var(--veil-channel-active);
    background: color-mix(in srgb, var(--veil-text-primary) 9%, transparent);
    color: var(--veil-text-primary);
    font-weight: 600;
  }
  .veil-channel-item.muted-channel {
    opacity: 0.56;
  }
  .veil-channel-muted-icon {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    color: #6b7280;
    flex-shrink: 0;
  }
  .veil-channel-name {
    font-size: 14px;
    font-weight: 500;
  }
  .veil-channel-scroll {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    overflow-x: hidden;
    padding: var(--space-2) 0 var(--space-4);
  }
  .veil-voice-item.connected { color: var(--veil-success); }
  .veil-voice-item.connected .veil-channel-icon { color: var(--veil-success); }
  .veil-voice-item.locked { opacity: 0.62; }
  .veil-voice-item.joining { opacity: 0.7; }
  .veil-live-badge {
    display: inline-flex;
    align-items: center;
    flex-shrink: 0;
    margin-left: auto;
  }
  .veil-live-dot {
    width: 8px;
    height: 8px;
    border-radius: var(--radius-full);
    background: var(--veil-success);
    animation: veil-pulse 1.6s ease-in-out infinite;
  }
  @keyframes veil-pulse {
    0%, 100% { opacity: 1; }
    50% { opacity: 0.35; }
  }
  .veil-voice-members {
    display: flex;
    flex-direction: column;
    gap: 1px;
    padding: 4px 8px 4px 28px;
  }
  .veil-voice-member {
    cursor: pointer;
    display: flex;
    align-items: center;
    gap: var(--space-2);
    padding: 5px 6px;
    border-radius: var(--radius-md);
    min-width: 0;
  }
  .veil-voice-member :global(.veil-avatar) {
    width: 28px;
    height: 28px;
    font-size: 12px;
    flex-shrink: 0;
  }
  .veil-voice-member:hover { background: var(--veil-channel-hover); }
  .veil-voice-member.movable { cursor: grab; touch-action: none; }
  .veil-voice-member.is-dragging { opacity: 0.45; }
  .veil-member-drag-ghost {
    position: fixed;
    z-index: var(--z-tooltip, 300);
    pointer-events: none;
    display: inline-flex;
    align-items: center;
    gap: 6px;
    padding: 5px 10px;
    border-radius: 999px;
    background: var(--veil-bg-surface);
    border: 1px solid var(--veil-brand);
    color: var(--veil-text-primary);
    font-size: 12.5px;
    font-weight: 600;
    box-shadow: 0 10px 26px rgba(0, 0, 0, 0.45);
  }
  .veil-voice-name-wrap {
    flex: 1;
    min-width: 0;
    display: flex;
    align-items: center;
    gap: 5px;
  }
  .veil-voice-name-wrap .veil-voice-member-name {
    flex: 0 1 auto;
  }
  .veil-voice-member-name {
    flex: 1;
    min-width: 0;
    font-size: 15px;
    font-weight: 500;
    color: var(--veil-text-secondary);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .veil-voice-member-name.speaking { color: var(--veil-text-primary); }

  .veil-bot-badge {
    background: rgba(16, 185, 129, 0.15);
    color: #10B981;
    font-size: 10px;
    font-weight: 700;
    padding: 1px 6px;
    border-radius: 4px;
    text-transform: uppercase;
    letter-spacing: 0.04em;
    display: inline-flex;
    align-items: center;
    flex-shrink: 0;
  }
  .veil-voice-badges {
    display: flex;
    align-items: center;
    gap: 4px;
    margin-left: auto;
    flex-shrink: 0;
  }
  .veil-voice-status-icon {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    font-size: 11px;
    line-height: 1;
    opacity: 0.85;
  }
  .veil-voice-status-icon.muted { color: var(--veil-danger); }
  .veil-voice-status-icon.deafened { color: var(--veil-danger); }
  .veil-voice-status-icon.camera { color: var(--veil-success); }
  .veil-voice-status-icon.screen { color: var(--veil-brand); }

  .veil-dm-search-header {
    border-bottom: 1px solid var(--veil-border-subtle);
    padding: 0 10px !important;
  }
  .veil-dm-quick-btn {
    width: 100%;
    height: 28px;
    padding: 0 10px;
    background: var(--veil-bg-void);
    border: 1px solid var(--veil-border-subtle);
    border-radius: 5px;
    color: var(--veil-text-muted);
    font-size: 12.5px;
    font-weight: 500;
    font-family: var(--font-sans);
    text-align: left;
    display: flex;
    align-items: center;
    cursor: pointer;
    transition: background var(--t-fast), border-color var(--t-fast), color var(--t-fast);
  }
  .veil-dm-quick-btn:hover {
    background: var(--veil-bg-surface);
    border-color: var(--veil-border);
    color: var(--veil-text-secondary);
  }

  .veil-home-nav {
    display: flex;
    flex-direction: column;
    gap: 2px;
    padding: 6px 8px;
  }
  .veil-home-nav-btn {
    display: flex;
    align-items: center;
    gap: 10px;
    width: 100%;
    height: 38px;
    padding: 0 10px;
    border-radius: 6px;
    background: transparent;
    color: var(--veil-text-secondary);
    font-size: var(--text-base);
    font-weight: 500;
    transition: background var(--t-fast), color var(--t-fast);
  }
  .veil-home-nav-btn:hover {
    background: var(--veil-channel-hover);
    color: var(--veil-text-primary);
  }
  .veil-home-nav-btn.active {
    background: var(--veil-channel-active);
    color: var(--veil-text-primary);
    font-weight: 600;
  }
  .veil-home-nav-icon {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 22px;
    flex-shrink: 0;
    color: var(--veil-text-secondary);
  }
  .veil-home-nav-btn:hover .veil-home-nav-icon {
    color: #e5e7eb;
  }
  .veil-home-nav-btn.active .veil-home-nav-icon {
    color: #ffffff;
  }
  .veil-home-nav-label {
    flex: 1;
    min-width: 0;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .veil-home-nav-badge {
    background: var(--veil-danger);
    color: #fff;
    margin-left: auto;
  }

  .veil-dm-section-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: var(--space-3) var(--space-3) var(--space-1) var(--space-4);
    margin-top: 2px;
    border-top: 1px solid var(--veil-border-subtle);
  }
  .veil-dm-section-title {
    font-size: 11px;
    font-weight: 700;
    letter-spacing: var(--tracking-wider);
    color: var(--veil-text-muted);
    user-select: none;
  }
  .veil-dm-create-group-btn {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 22px;
    height: 22px;
    border-radius: var(--radius-sm);
    color: var(--veil-text-muted);
    transition: background var(--t-fast), color var(--t-fast);
  }
  .veil-dm-create-group-btn:hover {
    background: var(--veil-channel-hover);
    color: var(--veil-text-primary);
  }

  .veil-dm-sidebar-empty {
    padding: var(--space-4) var(--space-4);
    font-size: var(--text-xs);
    color: var(--veil-text-muted);
    line-height: var(--leading-relaxed);
  }
  .veil-dm-sidebar-list {
    display: flex;
    flex-direction: column;
    gap: 1px;
  }
  .veil-dm-row-wrap {
    position: relative;
    display: flex;
    align-items: center;
    margin: 1px 8px;
  }
  .veil-dm-item-btn {
    flex: 1;
    min-width: 0;
    height: 44px;
    min-height: 44px;
    padding: 4px 28px 4px 8px !important;
    border-radius: 6px;
    gap: 10px;
  }
  .veil-dm-item-btn .veil-channel-name {
    font-size: 15px;
    font-weight: 500;
  }
  .veil-dm-avatar-wrap {
    display: flex;
    align-items: center;
    flex-shrink: 0;
  }
  .veil-dm-text-col {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 1px;
  }
  .veil-dm-name-row {
    display: flex;
    align-items: center;
    gap: 5px;
    min-width: 0;
  }
  .veil-dm-name-row .veil-channel-name {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .veil-dm-sub-label {
    font-size: 10px;
    color: var(--veil-text-muted);
    line-height: 1.1;
  }
  .veil-dm-call-live {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    color: var(--veil-success);
    flex-shrink: 0;
  }
  .veil-dm-close-btn {
    position: absolute;
    right: 12px;
    top: 50%;
    transform: translateY(-50%);
    width: 20px;
    height: 20px;
    border-radius: var(--radius-sm);
    display: inline-flex;
    align-items: center;
    justify-content: center;
    color: var(--veil-text-muted);
    opacity: 0;
    pointer-events: none;
    transition: opacity var(--t-fast), color var(--t-fast), background var(--t-fast);
  }
  .veil-dm-row-wrap:hover .veil-dm-close-btn,
  .veil-dm-row-wrap:focus-within .veil-dm-close-btn {
    opacity: 1;
    pointer-events: auto;
  }
  .veil-dm-close-btn:hover {
    color: var(--veil-text-primary);
    background: var(--veil-bg-overlay);
  }
  .veil-dm-group-icon {
    width: 28px;
    height: 28px;
    border-radius: var(--radius-full);
    background: var(--veil-brand-subtle);
    border: 1px solid var(--veil-brand-border);
    color: var(--veil-brand);
    display: flex;
    align-items: center;
    justify-content: center;
    flex-shrink: 0;
  }
  .veil-dm-avatar-wrap {
    flex-shrink: 0;
  }

  .veil-channel-row-wrap.active .veil-channel-inline-btn,
  .veil-channel-item.active .veil-channel-icon,
  .veil-channel-item.active .veil-channel-name {
    color: var(--veil-text-primary);
  }
  .veil-channel-row-wrap:hover .veil-channel-inline-btn {
    color: var(--veil-text-primary);
  }

  /* DM rows follow the same theme tone as channel rows; home nav is untouched. */
  .veil-dm-item-btn {
    color: var(--veil-text-secondary);
  }
  .veil-dm-item-btn .veil-channel-name {
    color: inherit;
  }
  .veil-dm-item-btn.active {
    background: color-mix(in srgb, var(--veil-text-primary) 9%, transparent);
    color: var(--veil-text-primary);
  }
  .veil-dm-item-btn.active .veil-channel-name {
    color: var(--veil-text-primary);
    font-weight: 600;
  }
  .veil-dm-item-btn .veil-dm-sub-label {
    color: color-mix(in srgb, currentColor 68%, transparent);
  }
  .veil-dm-item-btn.active .veil-dm-sub-label {
    color: var(--veil-text-secondary);
  }
  .veil-dm-item-btn.unread:not(.active),
  .veil-dm-item-btn.unread:not(.active) .veil-channel-name {
    color: #ffffff;
    font-weight: 600;
  }
  .veil-dm-close-btn {
    color: var(--veil-text-muted);
  }
  .veil-dm-close-btn:hover {
    color: var(--veil-text-primary);
    background: color-mix(in srgb, currentColor 10%, transparent);
  }
</style>

<ContextMenu open={menuOpen} x={menuX} y={menuY} items={menuItems} onClose={() => (menuOpen = false)} />
