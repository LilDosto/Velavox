<script lang="ts">
  import { onMount, untrack } from 'svelte';
  import { get } from 'svelte/store';
  import { listen } from '@tauri-apps/api/event';
  import { invoke } from '@tauri-apps/api/core';
  import { uiStore } from '$lib/stores/ui';
  import { authStore } from '$lib/stores/auth';
  import { friendsStore } from '$lib/stores/friends';
  import { spaceStore } from '$lib/stores/spaces';
  import { mediaStore } from '$lib/stores/media';
  import { toastStore } from '$lib/stores/notifications';
  import { humanizeError } from '$lib/utils/humanizeError';
  import {
    localActivities,
    peerActivities,
    initPeerActivityListener,
    formatActivityElapsedLong,
    fetchActivityArtwork,
    type LiveActivities,
  } from '$lib/stores/activity';
  import { clockSeconds } from '$lib/stores/clock';
  import LinkifiedText from '$lib/components/ui/LinkifiedText.svelte';
  import ActivityCover from './ActivityCover.svelte';
  import ProfileActivityShowcase, { hasActivityContent } from './ProfileActivityShowcase.svelte';
  import { peerActivitySummaries, getCachedPeerActivitySummary, cachePeerActivitySummary } from '$lib/stores/activity';
  import type { ActivitySummary } from '$lib/api/tauri';
  import { socialApi, memberApi, roleApi, type UserProfileInfo, type MemberInfo, type RoleInfo } from '$lib/api/tauri';
  import { streamerMode, maskUserId } from '$lib/stores/streamerMode';
  import { open } from '@tauri-apps/plugin-dialog';
  import { identityApi } from '$lib/api/tauri';
  import Avatar, { cacheAvatar } from '../ui/Avatar.svelte';
  import BannerImage, { cacheBanner } from '../ui/BannerImage.svelte';
  import Icon from '../ui/Icon.svelte';
  import { copyText } from '$lib/utils/clipboard';
  import { readLocalImageAsDataUrl } from '$lib/utils/image-loader';
  import ImageCropModal from '../ui/ImageCropModal.svelte';
  import BannerCropModal from '../ui/BannerCropModal.svelte';
  import ContextMenu, { type ContextMenuItem } from '../ui/ContextMenu.svelte';
  import { isDevMode } from '$lib/utils/devMode';
  import { getProfileGradient } from '$lib/constants/profileGradients';
  import { resolveProfileFriendStatus, shouldResetProfileState } from './profileState';
  import ActivityBadges from '../ui/ActivityBadges.svelte';
  import { getCachedMembers } from '$lib/stores/memberListCache';

  const ui = $derived($uiStore);

  interface ProfileData {
    userId: string;
    username: string;
    displayName?: string;
    avatarHash?: string | null;
    profileGradient?: string | null;
    onlineStatus?: string;
    /** Optional initial tab when opened from a specific summary row. */
    initialTab?: ProfileTab;
    /** Bot platform account: no friendship/presence data exists for it. */
    isBot?: boolean;
    /** Bot description when the opener has it (the cached profile bio is used
     *  as the fallback, so a bot always has a description to show). */
    botDescription?: string | null;
  }

  const profile = $derived((ui.modalData as ProfileData | null) ?? null);

  // Bots have no friendship rows, no mutual spaces and no presence heartbeat.
  // The opener marks them (`isBot`); a member-list lookup covers every other
  // opener that only passes a user id.
  let spaceSaysBot = $state(false);
  const isBot = $derived(profile?.isBot === true || spaceSaysBot);

  let full = $state<UserProfileInfo | null>(null);
  let activitySummary = $state<ActivitySummary | null>(null);
  const peerActivitySummary = $derived(profile ? ($peerActivitySummaries.get(profile.userId) ?? null) : null);
  // A stale/empty live summary must never shadow the persisted Supabase history.
  const shownActivitySummary = $derived(
    hasActivityContent(peerActivitySummary) ? peerActivitySummary : activitySummary,
  );
  let loading = $state(false);

  type ProfileTab = 'overview' | 'mutual_friends' | 'mutual_spaces';
  let activeTab = $state<ProfileTab>('overview');

  $effect(() => {
    const requestedTab = profile?.initialTab;
    if (requestedTab === 'overview' || requestedTab === 'mutual_friends' || requestedTab === 'mutual_spaces') {
      activeTab = requestedTab;
    }
  });

  interface MutualFriend {
    userId: string;
    username: string;
    displayName: string;
    avatarHash?: string | null;
    onlineStatus: string;
  }

  interface MutualSpace {
    id: string;
    name: string;
    iconHash?: string | null;
    memberCount: number;
    description?: string | null;
  }

  let mutualFriends = $state<MutualFriend[]>([]);
  let mutualSpaces = $state<MutualSpace[]>([]);
  let mutualLoading = $state(false);

  // Sunucuya özel roller: profil, aktif topluluğun üye listesinden çözülür.
  let serverRoles = $state<RoleInfo[]>([]);
  let allSpaceRoles = $state<RoleInfo[]>([]);
  let canManageRoles = $state(false);
  let showRolePicker = $state(false);
  let serverRoleLoading = $state(false);

  const targetUserId = $derived(profile?.userId ?? '');
  const activeSpaceId = $derived($uiStore.activeSpaceId ?? null);
  let loadedProfileUserId = '';
  let rolesRequestGen = 0;
  let mutualsRequestGen = 0;

  const status = $derived(
    resolveProfileFriendStatus(full?.friendStatus, $friendsStore.friends, profile?.userId)
  );
  const isSelf = $derived(!!profile && profile.userId === $authStore.identity?.id);
  const badgeStats = $derived.by(() => {
    if (isBot) return { game: 0, music: 0, gamesCnt: 0, artistsCnt: 0, show: false };
    if (isSelf) {
      return {
        game: $authStore.identity?.totalGameSeconds ?? 0,
        music: $authStore.identity?.totalMusicSeconds ?? 0,
        gamesCnt: $authStore.identity?.uniqueGamesCount ?? 0,
        artistsCnt: $authStore.identity?.uniqueArtistsCount ?? 0,
        show: $authStore.identity?.showActivityBadges !== false,
      };
    }
    const uid = profile?.userId;
    const friend = uid ? $friendsStore.friends.find((f) => f.userId === uid) : undefined;
    const member = uid && activeSpaceId
      ? getCachedMembers(activeSpaceId)?.find((m) => m.userId === uid)
      : undefined;
    return {
      game: Math.max(
        full?.totalGameSeconds ?? 0,
        friend?.totalGameSeconds ?? 0,
        member?.totalGameSeconds ?? 0,
      ),
      music: Math.max(
        full?.totalMusicSeconds ?? 0,
        friend?.totalMusicSeconds ?? 0,
        member?.totalMusicSeconds ?? 0,
      ),
      gamesCnt: Math.max(
        full?.uniqueGamesCount ?? 0,
        friend?.uniqueGamesCount ?? 0,
        member?.uniqueGamesCount ?? 0,
      ),
      artistsCnt: Math.max(
        full?.uniqueArtistsCount ?? 0,
        friend?.uniqueArtistsCount ?? 0,
        member?.uniqueArtistsCount ?? 0,
      ),
      show: full?.showActivityBadges ?? friend?.showActivityBadges ?? member?.showActivityBadges ?? true,
    };
  });
  const activeProfileGradient = $derived(
    getProfileGradient(
      isSelf
        ? ($authStore.identity?.profileGradient ?? full?.profileGradient ?? null)
        : (full?.profileGradient ?? profile?.profileGradient ?? null)
    )
  );
  const onlineStatus = $derived(
    (isBot
      ? 'online'
      : isSelf
        ? $uiStore.presence
        : (full?.onlineStatus ?? profile?.onlineStatus ?? 'offline')) as 'online' | 'away' | 'dnd' | 'offline' | 'invisible'
  );

  const PRESENCE_LABELS: Record<string, string> = {
    online: 'Çevrimiçi',
    away: 'Boşta',
    dnd: 'Rahatsız Etme',
    offline: 'Çevrimdışı',
    invisible: 'Görünmez',
  };

  function formatJoinDate(ts: number): string {
    return new Date(ts * 1000).toLocaleDateString('tr-TR', {
      year: 'numeric',
      month: 'long',
      day: 'numeric',
    });
  }

  async function loadServerRoles(
    userId: string,
    spaceId: string | null,
    isCancelled: () => boolean,
  ) {
    const reqGen = ++rolesRequestGen;
    const stale = () => isCancelled() || reqGen !== rolesRequestGen;

    if (!spaceId || !userId) {
      serverRoles = [];
      allSpaceRoles = [];
      canManageRoles = false;
      showRolePicker = false;
      serverRoleLoading = false;
      return;
    }

    serverRoleLoading = true;
    try {
      const currentSpace = get(spaceStore).spaces.find(s => s.id === spaceId);
      const myId = get(authStore).identity?.id;
      const isOwner = !!(currentSpace && currentSpace.ownerId === myId);

      const [members, roles] = await Promise.all([
        memberApi.list(spaceId).catch(() => [] as MemberInfo[]),
        roleApi.list(spaceId).catch(() => [] as RoleInfo[]),
      ]);
      if (stale()) return;

      allSpaceRoles = roles;

      const myMember = members.find(m => m.userId === myId);
      const myRoles = roles.filter(r => myMember?.roleIds.includes(r.id));
      const hasPerm = myRoles.some(r => r.permissions.includes('manage_roles') || r.permissions.includes('administrator'));
      canManageRoles = isOwner || hasPerm;

      const member = members.find(m => m.userId === userId);
      if (member) {
        serverRoles = roles.filter(r => member.roleIds.includes(r.id));
        // Covers openers that only pass a user id (message author, mention…).
        if (member.isBot) spaceSaysBot = true;
      } else {
        serverRoles = [];
      }
    } catch {
      if (!stale()) serverRoles = [];
    } finally {
      if (!stale()) serverRoleLoading = false;
    }
  }

  async function loadMutuals(
    userId: string,
    targetIsSelf: boolean,
    targetIsBot: boolean,
    isCancelled: () => boolean,
  ) {
    if (!userId || targetIsSelf || targetIsBot) return;
    const reqGen = ++mutualsRequestGen;
    const stale = () => isCancelled() || reqGen !== mutualsRequestGen;

    mutualLoading = true;
    try {
      const [friends, spaces] = await Promise.all([
        invoke<MutualFriend[]>('get_mutual_friends', { userId }).catch(() => []),
        invoke<MutualSpace[]>('get_mutual_spaces', { userId }).catch(() => []),
      ]);
      if (stale()) return;
      mutualFriends = friends;
      mutualSpaces = spaces;
    } catch {
      if (!stale()) {
        mutualFriends = [];
        mutualSpaces = [];
      }
    } finally {
      if (!stale()) mutualLoading = false;
    }
  }

  async function toggleRole(roleId: string) {
    const spaceId = $uiStore.activeSpaceId;
    if (!spaceId || !profile || !canManageRoles) return;
    const currentIds = serverRoles.map(r => r.id);
    let nextIds: string[];
    if (currentIds.includes(roleId)) {
      nextIds = currentIds.filter(id => id !== roleId);
    } else {
      nextIds = [...currentIds, roleId];
    }
    try {
      await memberApi.update({ spaceId, userId: profile.userId, roleIds: nextIds });
      const [members, roles] = await Promise.all([
        memberApi.list(spaceId).catch(() => [] as MemberInfo[]),
        roleApi.list(spaceId).catch(() => [] as RoleInfo[]),
      ]);
      allSpaceRoles = roles;
      const member = members.find(m => m.userId === profile!.userId);
      serverRoles = member ? roles.filter(r => member.roleIds.includes(r.id)) : [];
      toastStore.success('Roller güncellendi.');
    } catch (err) {
      toastStore.error(humanizeError(err, 'Rol güncellenemedi.'));
    }
  }

  onMount(() => {
    friendsStore.load();
    initPeerActivityListener();
  });

  // Reactive profile loader keyed strictly on `targetUserId` so unrelated
  // store updates (unread counts, presence, clock) never wipe or re-fetch.
  $effect(() => {
    const userId = targetUserId;
    let cancelled = false;
    let unlistenProfile: (() => void) | null = null;
    let unlistenHistory: (() => void) | null = null;
    let unlistenFriends: (() => void) | null = null;

    untrack(() => {
      const myId = get(authStore).identity?.id ?? '';
      const targetIsSelf = Boolean(userId && myId && userId === myId);
      const initialIsBot = profile?.isBot === true;
      const userChanged = shouldResetProfileState(loadedProfileUserId, userId);
      loadedProfileUserId = userId;

      if (userChanged) {
        full = null;
        mutualFriends = [];
        mutualSpaces = [];
        serverRoles = [];
        allSpaceRoles = [];
        canManageRoles = false;
        showRolePicker = false;
        spaceSaysBot = false;
      }

      if (!userId) {
        activitySummary = null;
        loading = false;
        return;
      }

      loading = !full || userChanged;

      void socialApi
        .getUserProfile(userId)
        .then((next) => {
          if (!cancelled) full = next;
        })
        .catch(() => {})
        .finally(() => {
          if (!cancelled) loading = false;
        });

      const cached = targetIsSelf ? null : getCachedPeerActivitySummary(userId);
      if (cached) {
        activitySummary = cached;
      } else {
        const staleCached = targetIsSelf ? null : getCachedPeerActivitySummary(userId, true);
        if (staleCached) {
          activitySummary = staleCached;
        } else if (userChanged) {
          activitySummary = null;
        }
        void invoke<ActivitySummary>('get_activity_summary', { userId })
          .then((summary) => {
            if (cancelled) return;
            activitySummary = summary;
            if (!targetIsSelf) cachePeerActivitySummary(userId, summary);
          })
          .catch(() => {});
      }

      if (!targetIsSelf) {
        void loadMutuals(userId, targetIsSelf, initialIsBot, () => cancelled);
      }

      void listen<{ id?: string; userId?: string; user_id?: string; profile_gradient?: string | null }>(
        'user:updated',
        (event) => {
          const changedId = event.payload?.id ?? event.payload?.userId ?? event.payload?.user_id;
          if (cancelled || !changedId || changedId !== userId) return;
          void socialApi
            .getUserProfile(userId)
            .then((next) => {
              if (!cancelled && next) full = next;
            })
            .catch(() => {});
        },
      )
        .then((fn) => {
          if (cancelled) fn();
          else unlistenProfile = fn;
        })
        .catch(() => {});

      void listen('veilanon:activity-history-updated', () => {
        if (cancelled || !targetIsSelf) return;
        void invoke<ActivitySummary>('get_activity_summary', { userId })
          .then((summary) => {
            if (!cancelled) activitySummary = summary;
          })
          .catch(() => {});
      })
        .then((fn) => {
          if (cancelled) fn();
          else unlistenHistory = fn;
        })
        .catch(() => {});

      void listen('friends:changed', () => {
        if (cancelled || targetIsSelf) return;
        void socialApi
          .getUserProfile(userId)
          .then((next) => {
            if (!cancelled && next) full = next;
          })
          .catch(() => {});
      })
        .then((fn) => {
          if (cancelled) fn();
          else unlistenFriends = fn;
        })
        .catch(() => {});
    });

    return () => {
      cancelled = true;
      unlistenProfile?.();
      unlistenHistory?.();
      unlistenFriends?.();
    };
  });

  // Refresh server roles only when the target user or active space changes.
  $effect(() => {
    const userId = targetUserId;
    const spaceId = activeSpaceId;
    let cancelled = false;

    untrack(() => {
      void loadServerRoles(userId, spaceId, () => cancelled);
    });

    return () => {
      cancelled = true;
    };
  });

  const displayName = $derived(
    isSelf
      ? ($authStore.identity?.displayName || $authStore.identity?.username || '')
      : (full?.displayName ?? profile?.displayName ?? profile?.username ?? '')
  );
  const username = $derived(
    isSelf
      ? ($authStore.identity?.username || '')
      : (full?.username ?? profile?.username ?? '')
  );
  const avatarHash = $derived(
    isSelf
      ? ($authStore.identity?.avatarHash ?? null)
      : (full?.avatarHash ?? profile?.avatarHash ?? null)
  );
  const bio = $derived(
    isSelf
      ? ($authStore.identity?.bio ?? full?.bio ?? null)
      : (full?.bio ?? null)
  );
  const customStatus = $derived(
    isSelf
      ? ($authStore.identity?.customStatus ?? full?.customStatus ?? null)
      : (full?.customStatus ?? null)
  );
  const bannerHash = $derived(
    isSelf
      ? ($authStore.identity?.bannerHash ?? null)
      : (full?.bannerHash ?? null)
  );

  // Bots describe themselves instead of having a "Hakkımda": use the cached
  // description/bio, or whatever the opener passed when the profile is not
  // cached yet.
  const description = $derived(isBot ? (bio ?? profile?.botDescription ?? null) : bio);

  /** "Şu An Dinliyor / Oynuyor" — kendi aktivitelerim ya da eşin yayınladığı aktiviteler (oyun + müzik). */
  const isSelfOrMyId = $derived(isSelf || (profile?.userId !== undefined && profile.userId === $authStore.identity?.id));
  const livePair = $derived.by<LiveActivities>(() => {
    if (isSelfOrMyId) {
      return $localActivities;
    }
    return $peerActivities.get(profile?.userId ?? '') ?? { game: null, music: null };
  });

  let resolvedGameArt = $state<string | null>(null);
  let resolvedMusicArt = $state<string | null>(null);
  const liveGameArt = $derived(livePair.game?.imageUrl || resolvedGameArt);
  const liveMusicArt = $derived(livePair.music?.imageUrl || resolvedMusicArt);

  $effect(() => {
    const act = livePair.game;
    if (!act) {
      resolvedGameArt = null;
      return;
    }
    if (act.imageUrl) {
      resolvedGameArt = act.imageUrl;
      return;
    }
    let cancelled = false;
    resolvedGameArt = null;
    void fetchActivityArtwork(act).then((url) => {
      if (!cancelled) resolvedGameArt = url;
    });
    return () => {
      cancelled = true;
    };
  });

  $effect(() => {
    const act = livePair.music;
    if (!act) {
      resolvedMusicArt = null;
      return;
    }
    if (act.imageUrl) {
      resolvedMusicArt = act.imageUrl;
      return;
    }
    let cancelled = false;
    resolvedMusicArt = null;
    void fetchActivityArtwork(act).then((url) => {
      if (!cancelled) resolvedMusicArt = url;
    });
    return () => {
      cancelled = true;
    };
  });

  async function addFriend() {
    if (!profile || isSelf || profile.userId === $authStore.identity?.id) return;
    try {
      const added = await friendsStore.add(username);
      const nextStatus = added?.status ?? 'pending_outgoing';
      full = full ? { ...full, friendStatus: nextStatus } : full;
      toastStore.success(
        nextStatus === 'friends' ? 'Arkadaşlık isteği kabul edildi.' : 'Arkadaşlık isteği gönderildi.'
      );
    } catch (err) {
      toastStore.error(humanizeError(err, 'İstek gönderilemedi.'));
    }
  }

  async function accept() {
    if (!profile) return;
    try {
      await friendsStore.accept(profile.userId);
      full = full ? { ...full, friendStatus: 'friends' } : full;
      toastStore.success('Arkadaşlık isteği kabul edildi.');
    } catch {
      toastStore.error('İşlem başarısız.');
    }
  }

  async function removeFriend(): Promise<void> {
    if (!profile) return;
    const ok = await uiStore.confirm(`${displayName} adlı kullanıcıyı arkadaş listenden çıkarmak istiyor musun?`, {
      title: 'Arkadaşı Çıkar',
      confirmLabel: 'Çıkar',
      danger: true,
    });
    if (!ok) return;
    try {
      await friendsStore.remove(profile.userId);
      full = full ? { ...full, friendStatus: 'none' } : full;
      toastStore.success('Arkadaş listenden çıkarıldı.');
      uiStore.closeModal();
    } catch (err) {
      toastStore.error(humanizeError(err, 'Arkadaş çıkarılamadı.'));
    }
  }

  async function block() {
    if (!profile) return;
    const ok = await uiStore.confirm(`${displayName} adlı kullanıcıyı engellemek istediğine emin misin?`, {
      title: 'Kullanıcıyı Engelle',
      confirmLabel: 'Engelle',
      danger: true,
    });
    if (!ok) return;
    try {
      await friendsStore.block(profile.userId);
      full = full ? { ...full, friendStatus: 'blocked' } : full;
      toastStore.success('Kullanıcı engellendi.');
    } catch {
      toastStore.error('İşlem başarısız.');
    }
  }

  async function unblock() {
    if (!profile) return;
    try {
      await friendsStore.unblock(profile.userId);
      full = full ? { ...full, friendStatus: 'none' } : full;
      toastStore.success('Engel kaldırıldı.');
    } catch {
      toastStore.error('İşlem başarısız.');
    }
  }

  async function reject() {
    if (!profile) return;
    try {
      await friendsStore.reject(profile.userId);
      full = full ? { ...full, friendStatus: 'none' } : full;
      toastStore.info('İstek reddedildi.');
    } catch {
      toastStore.error('İşlem başarısız.');
    }
  }

  async function cancelOutgoing() {
    if (!profile) return;
    try {
      await friendsStore.cancel(profile.userId);
      full = full ? { ...full, friendStatus: 'none' } : full;
      toastStore.info('İstek iptal edildi.');
    } catch {
      toastStore.error('İşlem başarısız.');
    }
  }

  let dmOpenSeq = 0;

  async function startDm() {
    if (!profile) return;
    const seq = ++dmOpenSeq;
    try {
      const channel = await spaceStore.openDirectMessage(profile.userId);
      if (seq !== dmOpenSeq) return;
      uiStore.closeModal();
      uiStore.navigateDm(channel.id);
    } catch (err) {
      if (seq === dmOpenSeq) {
        toastStore.error(humanizeError(err, 'Özel sohbet açılamadı.'));
      }
    }
  }

  async function startCall(withCamera = false) {
    if (!profile) return;
    const seq = ++dmOpenSeq;
    try {
      const channel = await spaceStore.openDirectMessage(profile.userId);
      if (seq !== dmOpenSeq) return;
      uiStore.closeModal();
      uiStore.navigateDm(channel.id);
      await mediaStore.startDirectCall(profile.userId, channel.id, { video: withCamera });
    } catch (err) {
      const msg = String(err);
      if (!msg.includes('Client initiated disconnect') && !msg.includes('cancelled')) {
        toastStore.error(humanizeError(err, 'Arama başlatılamadı.'));
      }
    }
  }

  async function copyProfileLink() {
    await copyText(`https://ttmadethat.shop/u/${username}`);
    toastStore.success('Profil linki kopyalandı.');
  }

  function openFriendProfile(f: MutualFriend) {
    uiStore.openModal('user-profile', {
      userId: f.userId,
      username: f.username,
      displayName: f.displayName,
      avatarHash: f.avatarHash,
      onlineStatus: f.onlineStatus,
    });
  }

  let avatarCropSrc = $state<string | null>(null);
  let bannerCropSrc = $state<string | null>(null);
  let profileEditBusy = $state(false);

  async function changeAvatarDirect() {
    if (profileEditBusy || !isSelf) return;
    const selected = await open({
      title: 'Profil fotoğrafı seç',
      multiple: false,
      filters: [{ name: 'Görseller', extensions: ['png', 'jpg', 'jpeg', 'gif', 'webp'] }],
    });
    if (!selected || typeof selected !== 'string') return;
    avatarCropSrc = await readLocalImageAsDataUrl(selected);
  }

  async function handleAvatarCropSave(croppedDataUrl: string) {
    avatarCropSrc = null;
    profileEditBusy = true;
    try {
      const hash = await identityApi.setAvatar(croppedDataUrl);
      cacheAvatar(hash, croppedDataUrl);
      authStore.updateIdentity({ avatarHash: hash });
      toastStore.success('Profil fotoğrafı güncellendi.');
    } catch {
      toastStore.error('Profil fotoğrafı güncellenemedi.');
    } finally {
      profileEditBusy = false;
    }
  }

  async function changeBannerDirect() {
    if (profileEditBusy || !isSelf) return;
    const selected = await open({
      title: 'Profil bannerı seç',
      multiple: false,
      filters: [{ name: 'Görseller', extensions: ['png', 'jpg', 'jpeg', 'gif', 'webp'] }],
    });
    if (!selected || typeof selected !== 'string') return;
    bannerCropSrc = await readLocalImageAsDataUrl(selected);
  }

  async function handleBannerCropSave(croppedDataUrl: string) {
    bannerCropSrc = null;
    profileEditBusy = true;
    try {
      const hash = await identityApi.setBanner(croppedDataUrl);
      cacheBanner(hash, croppedDataUrl);
      authStore.updateIdentity({ bannerHash: hash });
      toastStore.success('Profil bannerı güncellendi.');
    } catch {
      toastStore.error('Profil bannerı güncellenemedi.');
    } finally {
      profileEditBusy = false;
    }
  }

  function openSpace(s: MutualSpace) {
    uiStore.closeModal();
    void uiStore.navigateSpace(s.id);
  }

  // ── Geliştirici modu: kullanıcı ID'sini kopyala ─────────────────────────
  let menuOpen = $state(false);
  let menuX = $state(0);
  let menuY = $state(0);
  let menuItems = $state<ContextMenuItem[]>([]);

  function openIdMenu(e: MouseEvent) {
    if (!isDevMode() || !profile) return;
    e.preventDefault();
    e.stopPropagation();
    const userId = profile.userId;
    menuItems = [
      {
        label: 'Kullanıcı ID Kopyala',
        icon: 'copy',
        onClick: async () => {
          if (await copyText(userId)) toastStore.success('Kullanıcı ID kopyalandı.');
          else toastStore.error('Kopyalanamadı.');
        },
      },
    ];
    menuX = e.clientX;
    menuY = e.clientY;
    menuOpen = true;
  }
</script>

{#if profile}
  <div
    class="ldp"
    data-profile-tone={activeProfileGradient ? (activeProfileGradient.tone === 'light' ? 'light' : 'dark') : undefined}
    class:has-gradient={!!activeProfileGradient}
    class:tone-light={activeProfileGradient?.tone === 'light'}
    style={activeProfileGradient ? `background: ${activeProfileGradient.gradient};` : undefined}
    role="dialog"
    aria-label="Kullanıcı profili"
  >
    <div
      class="ldp-banner"
      style={bannerHash ? '' : `background:linear-gradient(135deg, hsl(${(profile.userId.charCodeAt(0) * 7) % 360} 35% 18%), hsl(${(profile.userId.charCodeAt(1) * 11) % 360} 40% 10%));`}
    >
      {#if bannerHash}
        <BannerImage hash={bannerHash} alt="" class="ldp-banner-img" animate={true} />
      {/if}
      <div class="ldp-banner-fade"></div>
      <div class="ldp-banner-actions">
        {#if isSelf}
          <button type="button" class="ldp-glass" onclick={() => { uiStore.setSettingsTab('account'); uiStore.openModal('settings'); }} title="Profili düzenle">
            <Icon name="settings" size={13} /><span>Profili Düzenle</span>
          </button>
        {/if}
        <button type="button" class="ldp-glass ldp-close" onclick={() => uiStore.closeModal()} aria-label="Kapat" title="Kapat">
          <Icon name="x" size={14} />
        </button>
      </div>
    </div>

    <div class="ldp-avatar-row">
      <div class="ldp-avatar" oncontextmenu={openIdMenu} role="presentation">
        <Avatar name={displayName} size="2xl" hash={avatarHash} presence={onlineStatus} animate={true} />
        {#if isSelf}
          <button type="button" class="ldp-avatar-edit" onclick={changeAvatarDirect} disabled={profileEditBusy} title="Fotoğrafı değiştir">
            <Icon name="user" size={13} />
          </button>
        {/if}
      </div>
    </div>

    <div class="ldp-content">
      <div class="ldp-identity-block">
      <div class="ldp-name-row">
        <span class="ldp-name">{displayName}</span>
        <ActivityBadges
          totalGameSeconds={badgeStats.game}
          totalMusicSeconds={badgeStats.music}
          uniqueGamesCount={badgeStats.gamesCnt}
          uniqueArtistsCount={badgeStats.artistsCnt}
          showActivityBadges={badgeStats.show}
          isBot={isBot}
          size={18}
        />
        <span class="ldp-presence" class:on={onlineStatus === 'online' || onlineStatus === 'dnd' || onlineStatus === 'away'}>
          {onlineStatus === 'online' ? 'Çevrimiçi' : onlineStatus === 'dnd' ? 'Rahatsız Etme' : onlineStatus === 'away' ? 'Uzakta' : 'Çevrimdışı'}
        </span>
        {#if isBot}<span class="ldp-bot">BOT</span>{/if}
        <span class="ldp-e2ee" title="Uçtan uca şifreli mesajlaşma"><Icon name="lock" size={10} /></span>
      </div>
      <div class="ldp-username">@{username || profile.displayName || 'kullanıcı'}</div>
      {#if description}<p class="ldp-bio"><LinkifiedText text={description} /></p>{/if}
      </div>

      {#if !isSelf && !isBot}
        <div class="ldp-actions">
          {#if status === 'friends'}
            <button class="ldp-btn primary" onclick={startDm}><Icon name="chat" size={14} /><span>Mesaj</span></button>
            <button class="ldp-btn" onclick={() => void startCall(false)}><Icon name="phone" size={14} /><span>Ara</span></button>
          {:else if status === 'pending_incoming'}
            <button class="ldp-btn primary" onclick={accept}><Icon name="check" size={14} /><span>Kabul Et</span></button>
            <button class="ldp-btn" onclick={reject}><Icon name="x" size={14} /><span>Reddet</span></button>
            <button class="ldp-btn" onclick={startDm}><Icon name="chat" size={14} /><span>Mesaj</span></button>
          {:else if status === 'pending_outgoing'}
            <button class="ldp-btn" onclick={cancelOutgoing}><Icon name="clock" size={14} /><span>İstek Gönderildi</span></button>
          {:else if status === 'blocked'}
            <button class="ldp-btn" onclick={unblock}><Icon name="unlock" size={14} /><span>Engeli Kaldır</span></button>
          {:else}
            <button class="ldp-btn primary" onclick={addFriend}><Icon name="users" size={14} /><span>Arkadaş Ekle</span></button>
          {/if}
          <button
            type="button"
            class="ldp-btn ldp-more"
            title="Daha fazla"
            aria-label="Daha fazla işlem"
            onclick={(e) => {
              const items: ContextMenuItem[] = [
                { label: 'Kullanıcı ID Kopyala', icon: 'copy', onClick: async () => { await copyText(profile.userId); toastStore.success('Kullanıcı ID kopyalandı.'); } },
                { label: 'Profil Bağlantısını Kopyala', icon: 'link', onClick: copyProfileLink },
              ];
              if (status === 'friends') items.unshift({ label: 'Arkadaşı Çıkar', icon: 'users', onClick: removeFriend });
              if (!isBot) {
                if (status === 'blocked') {
                  items.push({ label: 'Engeli Kaldır', icon: 'unlock', onClick: unblock });
                } else {
                  items.push({ label: 'Engelle', icon: 'shield', danger: true, onClick: block });
                }
              }
              menuItems = items;
              menuX = (e.currentTarget as HTMLElement).getBoundingClientRect().left;
              menuY = (e.currentTarget as HTMLElement).getBoundingClientRect().bottom + 4;
              menuOpen = true;
            }}
          >⋯</button>
        </div>
      {/if}

      {#if !isSelf && !isBot}
        <div class="ldp-tabs" role="tablist">
          <button class="ldp-tab" class:active={activeTab === 'overview'} onclick={() => (activeTab = 'overview')} role="tab">Genel Bakış</button>
          <button class="ldp-tab" class:active={activeTab === 'mutual_friends'} onclick={() => (activeTab = 'mutual_friends')} role="tab">
            Ortak Arkadaşlar{#if mutualFriends.length > 0}<em>{mutualFriends.length}</em>{/if}
          </button>
          <button class="ldp-tab" class:active={activeTab === 'mutual_spaces'} onclick={() => (activeTab = 'mutual_spaces')} role="tab">
            Ortak Sunucular{#if mutualSpaces.length > 0}<em>{mutualSpaces.length}</em>{/if}
          </button>
        </div>
      {/if}

      {#if activeTab === 'overview' || isSelf}
        {#if isSelf && hasActivityContent(activitySummary)}
          <div class="ldp-activity-showcase"><ProfileActivityShowcase summary={activitySummary} /></div>
        {:else if !isSelf && hasActivityContent(shownActivitySummary)}
          <div class="ldp-activity-showcase"><ProfileActivityShowcase summary={shownActivitySummary} /></div>
        {/if}

        {#if serverRoles.length > 0 || canManageRoles}
          <div class="ldp-section">
            <div class="ldp-section-head">
              <span>Bu Sunucudaki Roller</span>
              {#if canManageRoles && allSpaceRoles.length > 0}
                <button type="button" class="ldp-add-role" title="Rol ekle" onclick={() => (showRolePicker = !showRolePicker)}>
                  <Icon name="plus" size={12} />
                </button>
              {/if}
            </div>
            <div class="ldp-roles">
              {#each serverRoles as role (role.id)}
                <span class="ldp-role" style={role.color ? `background:${role.color}1f;border-color:${role.color}4d;color:${role.color};` : ''}>
                  {#if role.color}<i style="background:{role.color}"></i>{/if}
                  {role.name}
                  {#if canManageRoles}
                    <button type="button" title="{role.name} rolünü kaldır" onclick={() => toggleRole(role.id)}>×</button>
                  {/if}
                </span>
              {/each}
              {#if serverRoles.length === 0}<span class="ldp-muted">Henüz rol atanmamış</span>{/if}
            </div>
            {#if showRolePicker && canManageRoles}
              <div class="ldp-picker">
                {#each allSpaceRoles as role (role.id)}
                  <button type="button" class="ldp-picker-item" onclick={() => toggleRole(role.id)}>
                    {#if role.color}<i style="background:{role.color}"></i>{/if}{role.name}
                  </button>
                {/each}
              </div>
            {/if}
          </div>
        {/if}

        {#if livePair.game || livePair.music}
          <div class="ldp-activity-stack">
            {#if livePair.game}
              <div class="ldp-activity-card">
                <div class="ldp-act-art">
                  <ActivityCover
                    url={liveGameArt}
                    name={livePair.game.name}
                    kind="game"
                  />
                </div>
                <div class="ldp-act-body">
                  <div class="ldp-act-kicker">
                    <span class="ldp-act-pulse"></span>
                    OYNUYOR
                  </div>
                  <div class="ldp-act-name">{livePair.game.name}</div>
                  {#if livePair.game.detail}
                    <div class="ldp-act-detail">{livePair.game.detail}</div>
                  {/if}
                  <div class="ldp-act-elapsed">
                    <Icon name="clock" size={11} />
                    <span>{formatActivityElapsedLong(livePair.game.startedAt, 'playing', $clockSeconds)}</span>
                  </div>
                </div>
              </div>
            {/if}

            {#if livePair.music}
              <div class="ldp-activity-card listening">
                <div class="ldp-act-art">
                  <ActivityCover
                    url={liveMusicArt}
                    name={livePair.music.name}
                    kind="music"
                  />
                </div>
                <div class="ldp-act-body">
                  <div class="ldp-act-kicker">
                    <span class="ldp-act-pulse"></span>
                    DİNLİYOR
                  </div>
                  <div class="ldp-act-name">{livePair.music.name}</div>
                  {#if livePair.music.detail}
                    <div class="ldp-act-detail">{livePair.music.detail}</div>
                  {/if}
                  <div class="ldp-act-elapsed">
                    <Icon name="clock" size={11} />
                    <span>{formatActivityElapsedLong(livePair.music.startedAt, 'listening', $clockSeconds)}</span>
                  </div>
                </div>
              </div>
            {/if}
          </div>
        {/if}

        <div class="ldp-joined-block">
        <div class="ldp-meta">
          <div class="ldp-meta-row"><span>Velavox'a Katılım</span><b>{full?.createdAt ? formatJoinDate(full.createdAt) : 'Bilinmiyor'}</b></div>
        </div>
        </div>
      {:else if activeTab === 'mutual_friends'}
        <div class="ldp-list">
          {#each mutualFriends as friend (friend.userId)}
            <button type="button" class="ldp-list-row" onclick={() => openFriendProfile(friend)}>
              <Avatar name={friend.displayName || friend.username} size="sm" hash={friend.avatarHash} />
              <span>{friend.displayName || friend.username}</span>
            </button>
          {/each}
          {#if mutualFriends.length === 0}<div class="ldp-muted ldp-empty">Ortak arkadaş yok.</div>{/if}
        </div>
      {:else if activeTab === 'mutual_spaces'}
        <div class="ldp-list">
          {#each mutualSpaces as mutual (mutual.id)}
            <button type="button" class="ldp-list-row" onclick={() => openSpace(mutual)}>
              <span class="ldp-space-icon">{mutual.name?.slice(0, 2).toUpperCase()}</span>
              <span>{mutual.name}</span>
            </button>
          {/each}
          {#if mutualSpaces.length === 0}<div class="ldp-muted ldp-empty">Ortak sunucu yok.</div>{/if}
        </div>
      {/if}
    </div>
  </div>

  <ContextMenu open={menuOpen} x={menuX} y={menuY} items={menuItems} onClose={() => (menuOpen = false)} />

  {#if avatarCropSrc}
    <ImageCropModal
      src={avatarCropSrc}
      shape="circle"
      aspectRatio={1}
      title="Profil Fotoğrafını Ayarla"
      onSave={handleAvatarCropSave}
      onClose={() => { avatarCropSrc = null; }}
    />
  {/if}

  {#if bannerCropSrc}
    <BannerCropModal
      src={bannerCropSrc}
      aspectRatio={3}
      title="Profil Bannerını Ayarla"
      hasAvatarPreview={true}
      avatarName={displayName}
      avatarHash={avatarHash}
      onSave={handleBannerCropSave}
      onClose={() => { bannerCropSrc = null; }}
    />
  {/if}
{:else}
  <p class="veil-empty-inline">Profil bulunamadı.</p>
{/if}

<style>
  .veil-empty-inline { padding: 24px; text-align: center; color: #8b8b93; }

  /* ── 2026 compact profile ─────────────────────────────────────────── */
  .ldp {
    width: 100%;
    max-width: 520px;
    margin: 0 auto;
    background: #111317;
    border: 1px solid rgba(255, 255, 255, 0.08);
    border-radius: 16px;
    overflow: hidden;
    box-shadow: 0 24px 60px rgba(0, 0, 0, 0.55);
    color: #e4e4e7;
  }
  .ldp-banner {
    position: relative;
    z-index: var(--z-base);
    height: 176px;
    background: linear-gradient(135deg, #1b2430, #0f1419);
  }
  .ldp-banner :global(.ldp-banner-img) { width: 100%; height: 100%; }
  .ldp-banner :global(img) { width: 100%; height: 100%; object-fit: cover; display: block; }
  .ldp-banner-fade {
    position: absolute; inset: 0;
    pointer-events: none;
    background: linear-gradient(180deg, rgba(17,19,23,0) 40%, rgba(17,19,23,.85) 100%);
  }
  .ldp-banner-actions {
    position: absolute; top: 10px; right: 10px;
    z-index: var(--z-sidebar);
    display: flex; align-items: center; gap: 6px;
  }
  .ldp-glass {
    display: inline-flex; align-items: center; gap: 5px;
    height: 28px; padding: 0 9px;
    border-radius: 999px;
    border: 1px solid rgba(255,255,255,.12);
    background: rgba(0,0,0,.45);
    color: #e4e4e7; font-size: 11px; font-weight: 500;
    backdrop-filter: blur(12px); cursor: pointer;
    position: relative;
    z-index: var(--z-sidebar);
  }
  .ldp-glass:hover { background: rgba(0,0,0,.65); }
  .ldp-close { width: 28px; padding: 0; justify-content: center; }
  .ldp-avatar-row { padding: 0 18px; position: relative; z-index: var(--z-sidebar); }
  .ldp-avatar {
    position: relative; z-index: var(--z-sidebar); width: 112px; height: 112px;
    margin-top: -56px; border-radius: 999px;
    box-shadow: 0 0 0 5px #111317;
    background: #111317;
  }
  .ldp-avatar :global(.avatar), .ldp-avatar :global(> *) { width: 112px; height: 112px; }
  .ldp-avatar :global(.veil-avatar-fallback) { font-size: 32px; font-weight: 700; letter-spacing: -0.02em; }
  .ldp-avatar-edit {
    position: absolute; right: 2px; bottom: 2px;
    z-index: calc(var(--z-header) + 2);
    width: 28px; height: 28px; border-radius: 999px;
    display: inline-flex; align-items: center; justify-content: center;
    border: 2px solid #111317; background: #1f2937; color: #d1d5db; cursor: pointer;
  }
  .ldp-content { padding: 10px 18px 18px; }
  .ldp-name-row { display: flex; align-items: center; gap: 7px; flex-wrap: wrap; }
  .ldp-name { font-size: 20px; font-weight: 700; letter-spacing: -0.02em; color: #fff; }
  .ldp-presence {
    display: inline-flex; align-items: center; gap: 4px;
    height: 18px; padding: 0 7px; border-radius: 999px;
    background: rgba(255,255,255,.05); border: 1px solid rgba(255,255,255,.08);
    font-size: 9.5px; font-weight: 600; color: #9ca3af;
  }
  .ldp-presence.on { color: #34d399; border-color: rgba(16,185,129,.3); background: rgba(16,185,129,.08); }
  .ldp-bot {
    height: 16px; padding: 0 6px; border-radius: 4px;
    background: rgba(16,185,129,.15); color: #34d399;
    font-size: 8.5px; font-weight: 800; letter-spacing: .08em;
    display: inline-flex; align-items: center;
  }
  .ldp-e2ee { display: inline-flex; color: #52525b; }
  .ldp-username { margin-top: 3px; font-family: ui-monospace, SFMono-Regular, monospace; font-size: 12px; color: #8b8b93; }
  .ldp-bio { margin: 9px 0 0; font-size: 12px; line-height: 1.45; color: #b4b4bb; white-space: pre-wrap; }
  .ldp-actions {
    display: flex;
    align-items: center;
    gap: 8px;
    margin-top: 12px;
    width: 100%;
    min-width: 0;
  }
  .ldp-btn {
    flex: 1 1 0;
    min-width: 0;
    height: 38px;
    padding: 0 10px;
    border-radius: 9px;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    gap: 6px;
    border: 1px solid rgba(255, 255, 255, 0.09);
    background: rgba(255, 255, 255, 0.04);
    color: #d4d4d8;
    font-size: 12.5px;
    font-weight: 600;
    line-height: 1;
    white-space: nowrap;
    overflow: hidden;
    cursor: pointer;
  }
  .ldp-btn :global(svg) { flex-shrink: 0; }
  .ldp-btn span { overflow: hidden; text-overflow: ellipsis; }
  .ldp-btn:hover { background: rgba(255, 255, 255, 0.08); }
  .ldp-btn.primary { background: #10b981; border-color: #10b981; color: #08110d; }
  .ldp-btn.primary:hover { background: #34d399; }
  .ldp-more {
    flex: 0 0 38px !important;
    width: 38px;
    min-width: 38px;
    padding: 0;
    font-size: 16px;
    color: #a1a1aa;
  }
  .ldp-tabs {
    display: flex;
    align-items: center;
    gap: 14px;
    margin-top: 16px;
    border-bottom: 1px solid rgba(255, 255, 255, 0.07);
    overflow-x: auto;
    scrollbar-width: none;
  }
  .ldp-tabs::-webkit-scrollbar { display: none; }
  .ldp-tab {
    position: relative;
    flex-shrink: 0;
    white-space: nowrap;
    padding: 0 0 10px;
    border: 0;
    background: transparent;
    color: #8b8b93;
    font-size: 12px;
    font-weight: 600;
    cursor: pointer;
  }
  .ldp-tab.active { color: #f4f4f5; }
  .ldp-tab.active::after {
    content: ''; position: absolute; left: 0; right: 0; bottom: -1px;
    height: 2px; border-radius: 2px; background: #10b981;
  }
  .ldp-tab em { font-style: normal; margin-left: 4px; color: #71717a; font-size: 9.5px; }
  .ldp-activity-showcase { margin-top: 12px; }
  .ldp-activity-showcase :global(.activity-showcase) { margin-top: 0; }
  .ldp-section { margin-top: 14px; }
  .ldp-section-head { display: flex; align-items: center; justify-content: space-between; margin-bottom: 7px; font-size: 10px; font-weight: 700; letter-spacing: .06em; color: #71717a; text-transform: uppercase; }
  .ldp-add-role { width: 20px; height: 20px; border-radius: 5px; border: 1px solid rgba(255,255,255,.09); background: transparent; color: #a1a1aa; cursor: pointer; display: inline-flex; align-items: center; justify-content: center; }
  .ldp-roles { display: flex; flex-wrap: wrap; gap: 5px; }
  .ldp-role {
    display: inline-flex; align-items: center; gap: 5px;
    height: 22px; padding: 0 8px; border-radius: 999px;
    font-size: 10.5px; font-weight: 600;
    background: rgba(255,255,255,.05); border: 1px solid rgba(255,255,255,.1); color: #d4d4d8;
  }
  .ldp-role i { width: 6px; height: 6px; border-radius: 999px; }
  .ldp-role button { border: 0; background: transparent; color: inherit; opacity: .5; cursor: pointer; padding: 0; font-size: 12px; line-height: 1; }
  .ldp-role button:hover { opacity: 1; }
  .ldp-muted { font-size: 11px; color: #71717a; }
  .ldp-picker { margin-top: 8px; display: grid; grid-template-columns: 1fr 1fr; gap: 4px; }
  .ldp-picker-item { display: flex; align-items: center; gap: 6px; padding: 5px 7px; border-radius: 6px; border: 1px solid rgba(255,255,255,.07); background: rgba(255,255,255,.03); color: #d4d4d8; font-size: 10.5px; cursor: pointer; text-align: left; }
  .ldp-picker-item i { width: 6px; height: 6px; border-radius: 999px; }
  .ldp-meta { display: flex; flex-direction: column; gap: 7px; }
  .ldp-meta-row { display: flex; align-items: center; justify-content: space-between; gap: 12px; font-size: 11px; color: #71717a; }
  .ldp-meta-row b { font-weight: 500; color: #d4d4d8; text-align: right; }
  .ldp-list { display: flex; flex-direction: column; gap: 2px; margin-top: 10px; max-height: 220px; overflow-y: auto; }
  .ldp-list-row { display: flex; align-items: center; gap: 8px; padding: 6px; border: 0; border-radius: 7px; background: transparent; color: #d4d4d8; font-size: 12px; text-align: left; cursor: pointer; }
  .ldp-list-row:hover { background: rgba(255,255,255,.05); }
  .ldp-space-icon { width: 24px; height: 24px; border-radius: 7px; background: #1f2937; color: #9ca3af; display: inline-flex; align-items: center; justify-content: center; font-size: 9px; font-weight: 700; }
  .ldp-empty { padding: 18px 0; text-align: center; }

  .ldp-activity-stack {
    margin-top: 12px;
    display: flex;
    flex-direction: column;
    gap: 8px;
  }
  .ldp-activity-card {
    padding: 10px 12px;
    border-radius: 12px;
    background: linear-gradient(135deg, rgba(16, 185, 129, 0.1) 0%, rgba(255, 255, 255, 0.03) 100%);
    border: 1px solid rgba(16, 185, 129, 0.24);
    display: flex;
    align-items: center;
    gap: 12px;
  }
  .ldp-activity-card.listening {
    background: linear-gradient(135deg, rgba(56, 189, 248, 0.1) 0%, rgba(255, 255, 255, 0.03) 100%);
    border-color: rgba(56, 189, 248, 0.24);
  }
  .ldp-act-art {
    width: 64px;
    height: 64px;
    border-radius: 10px;
    overflow: hidden;
    flex-shrink: 0;
    background: rgba(255, 255, 255, 0.05);
    border: 1px solid rgba(255, 255, 255, 0.08);
    display: flex;
    align-items: center;
    justify-content: center;
  }
  .ldp-act-art :global(.activity-cover) {
    width: 100%;
    height: 100%;
    aspect-ratio: 1 / 1;
    border: 0;
    border-radius: 10px;
  }
  .ldp-act-body {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 2px;
  }
  .ldp-act-kicker {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    font-size: 9.5px;
    font-weight: 800;
    letter-spacing: 0.07em;
    color: #34d399;
  }
  .ldp-activity-card.listening .ldp-act-kicker {
    color: #38bdf8;
  }
  .ldp-act-pulse {
    width: 6px;
    height: 6px;
    border-radius: 999px;
    background: currentColor;
  }
  .ldp-act-name {
    font-size: 14px;
    font-weight: 700;
    color: #f4f4f5;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .ldp-act-detail {
    font-size: 11.5px;
    color: #a1a1aa;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .ldp-act-elapsed {
    margin-top: 2px;
    display: inline-flex;
    align-items: center;
    gap: 4px;
    font-size: 11px;
    font-weight: 500;
    font-variant-numeric: tabular-nums;
    color: #cbd5e1;
  }

  .ldp.has-gradient .ldp-banner-fade {
    background: linear-gradient(180deg, rgba(0, 0, 0, 0) 45%, rgba(0, 0, 0, 0.35) 100%);
  }
  .ldp.has-gradient .ldp-avatar {
    box-shadow: 0 0 0 5px rgba(15, 23, 42, 0.55);
    background: rgba(15, 23, 42, 0.55);
  }
  .ldp.has-gradient .ldp-tabs {
    border-color: rgba(255, 255, 255, 0.14);
  }

  .ldp.tone-light {
    color: #111827;
    border-color: rgba(17, 24, 39, 0.14);
  }
  .ldp.tone-light .ldp-banner-fade {
    background: linear-gradient(180deg, rgba(255, 255, 255, 0) 45%, rgba(255, 255, 255, 0.45) 100%);
  }
  .ldp.tone-light .ldp-avatar {
    box-shadow: 0 0 0 5px rgba(255, 255, 255, 0.78);
    background: rgba(255, 255, 255, 0.78);
  }
  .ldp.tone-light .ldp-avatar-edit {
    border-color: rgba(255, 255, 255, 0.85);
    background: #1f2937;
    color: #f9fafb;
  }
  .ldp.tone-light .ldp-name,
  .ldp.tone-light .ldp-meta-row b,
  .ldp.tone-light .ldp-tab.active,
  .ldp.tone-light .ldp-list-row,
  .ldp.tone-light .ldp-act-name {
    color: #111827;
  }
  .ldp.tone-light .ldp-username,
  .ldp.tone-light .ldp-bio,
  .ldp.tone-light .ldp-muted,
  .ldp.tone-light .ldp-meta-row,
  .ldp.tone-light .ldp-section-head,
  .ldp.tone-light .ldp-tab,
  .ldp.tone-light .ldp-tab em,
  .ldp.tone-light .ldp-e2ee,
  .ldp.tone-light .ldp-act-detail,
  .ldp.tone-light .ldp-act-elapsed {
    color: #374151;
  }
  .ldp.tone-light .ldp-tabs {
    border-bottom-color: rgba(17, 24, 39, 0.14);
  }
  .ldp.tone-light .ldp-presence {
    background: rgba(17, 24, 39, 0.08);
    border-color: rgba(17, 24, 39, 0.14);
    color: #374151;
  }
  .ldp.tone-light .ldp-presence.on {
    color: #047857;
    border-color: rgba(4, 120, 87, 0.32);
    background: rgba(16, 185, 129, 0.14);
  }
  .ldp.tone-light .ldp-bot {
    color: #047857;
    background: rgba(16, 185, 129, 0.18);
  }
  .ldp.tone-light .ldp-role,
  .ldp.tone-light .ldp-picker-item,
  .ldp.tone-light .ldp-add-role,
  .ldp.tone-light .ldp-btn:not(.primary) {
    background: rgba(17, 24, 39, 0.07);
    border-color: rgba(17, 24, 39, 0.16);
    color: #111827;
  }
  .ldp.tone-light .ldp-list-row:hover,
  .ldp.tone-light .ldp-btn:not(.primary):hover {
    background: rgba(17, 24, 39, 0.12);
  }
  .ldp.tone-light .ldp-activity-card {
    background: rgba(255, 255, 255, 0.58);
    border-color: rgba(17, 24, 39, 0.14);
  }
  .ldp.tone-light .ldp-act-kicker {
    color: #047857;
  }
  .ldp.tone-light .ldp-activity-card.listening .ldp-act-kicker {
    color: #0369a1;
  }

  .ldp[data-profile-tone='dark'] {
    --pf-text: rgba(255, 255, 255, 0.96);
    --pf-text-secondary: rgba(255, 255, 255, 0.82);
    --pf-label: rgba(255, 255, 255, 0.78);
    --pf-surface: rgba(0, 0, 0, 0.28);
    --pf-border: rgba(255, 255, 255, 0.10);
    --pf-link: #7dd3fc;
  }
  .ldp[data-profile-tone='light'] {
    --pf-text: rgba(15, 23, 42, 0.95);
    --pf-text-secondary: rgba(15, 23, 42, 0.78);
    --pf-label: rgba(15, 23, 42, 0.72);
    --pf-surface: rgba(255, 255, 255, 0.48);
    --pf-border: rgba(15, 23, 42, 0.10);
    --pf-link: #0369a1;
  }
  .ldp[data-profile-tone] .ldp-name { color: var(--pf-text); }
  .ldp[data-profile-tone] .ldp-username,
  .ldp[data-profile-tone] .ldp-bio,
  .ldp[data-profile-tone] .ldp-muted,
  .ldp[data-profile-tone] .ldp-meta-row,
  .ldp[data-profile-tone] .ldp-act-detail { color: var(--pf-text-secondary); }
  .ldp[data-profile-tone] .ldp-section-head,
  .ldp[data-profile-tone] .ldp-act-kicker { color: var(--pf-label); font-weight: 700; }
  .ldp[data-profile-tone] .ldp-bio :global(a) { color: var(--pf-link); text-decoration: underline; text-underline-offset: 2px; }
  .ldp[data-profile-tone] .ldp-identity-block,
  .ldp[data-profile-tone] .ldp-activity-showcase,
  .ldp[data-profile-tone] .ldp-section,
  .ldp[data-profile-tone] .ldp-joined-block {
    background: var(--pf-surface);
    border: 1px solid var(--pf-border);
    border-radius: 12px;
    padding: 12px;
    backdrop-filter: blur(8px);
  }
  .ldp[data-profile-tone] .ldp-identity-block { margin-top: 4px; }
  .ldp[data-profile-tone] .ldp-activity-showcase,
  .ldp[data-profile-tone] .ldp-section,
  .ldp[data-profile-tone] .ldp-joined-block { margin-top: 10px; }
  .ldp[data-profile-tone] .ldp-joined-block .ldp-meta { margin-top: 0; }
  .ldp[data-profile-tone] .ldp-role {
    background: color-mix(in srgb, var(--pf-text) 10%, transparent);
    border-color: var(--pf-border);
    color: var(--pf-text);
  }
  .ldp[data-profile-tone] .ldp-meta-row b { color: var(--pf-text); }

  @media (max-width: 420px) {
    .ldp-content { padding: 10px 14px 16px; }
    .ldp-actions { gap: 6px; }
    .ldp-btn { padding: 0 8px; gap: 5px; font-size: 12px; }
    .ldp-tabs { gap: 10px; }
  }
</style>



