<script lang="ts">
  import { uiStore } from '$lib/stores/ui';
  import { spaceStore } from '$lib/stores/spaces';
  import { friendsStore } from '$lib/stores/friends';
  import { authStore } from '$lib/stores/auth';
  import { memberApi, roleApi, dmApi, type MemberInfo, type RoleInfo } from '$lib/api/tauri';
  import { toastStore } from '$lib/stores/notifications';
  import { humanizeError } from '$lib/utils/humanizeError';
  import { permissionsStore } from '$lib/stores/permissions';
  import { streamerMode, maskUserId } from '$lib/stores/streamerMode';
  import Avatar from '../ui/Avatar.svelte';
  import Icon from '../ui/Icon.svelte';
  import ActivityBadges from '../ui/ActivityBadges.svelte';
  import ContextMenu, { type ContextMenuItem } from '../ui/ContextMenu.svelte';
  import { copyText } from '$lib/utils/clipboard';
  import { isDevMode } from '$lib/utils/devMode';
  import {
    localActivities,
    peerActivities,
    initPeerActivityListener,
    formatActivityElapsedShort,
    type LocalActivity,
  } from '$lib/stores/activity';
  import { clockSeconds } from '$lib/stores/clock';
  import {
    getMemberCacheKey,
    getCachedMembers,
    setCachedMembers,
    getCachedRoles,
    setCachedRoles,
    markRemoteSyncAt,
    shouldSkipThrottledSync,
    runDedupedMemberSync,
    applySinglePresenceUpdate,
    applyPresencePayloadToMembers,
  } from '$lib/stores/memberListCache';

  const ui = $derived($uiStore);
  const auth = $derived($authStore);

  let members = $state<MemberInfo[]>([]);
  let roles = $state<RoleInfo[]>([]);
  let loading = $state(false);

  let loadSeq = 0;
  let activeCacheKey: string | null = null;
  let destroyed = false;

  let menuOpen = $state(false);
  let menuX = $state(0);
  let menuY = $state(0);
  let menuItems = $state<ContextMenuItem[]>([]);

  const spaceId = $derived(ui.activeSpaceId);
  const activeDmChannel = $derived($spaceStore.dmChannels.find(d => d.id === ui.activeDmId) ?? null);
  const groupDmId = $derived(!spaceId && activeDmChannel?.channelType === 'group_dm' ? activeDmChannel.id : null);
  const isOwner = $derived(spaceId ? ($spaceStore.spaces.find(s => s.id === spaceId)?.isOwner ?? false) : false);

  import { onMount } from 'svelte';
  import { listen } from '@tauri-apps/api/event';

  function sameMemberList(a: MemberInfo[], b: MemberInfo[]): boolean {
    if (a === b) return true;
    if (a.length !== b.length) return false;
    for (let i = 0; i < a.length; i += 1) {
      const x = a[i];
      const y = b[i];
      if (
        x.userId !== y.userId ||
        x.username !== y.username ||
        x.displayName !== y.displayName ||
        (x.avatarHash ?? null) !== (y.avatarHash ?? null) ||
        x.onlineStatus !== y.onlineStatus ||
        (x.isBot ?? false) !== (y.isBot ?? false) ||
        (x.totalGameSeconds ?? 0) !== (y.totalGameSeconds ?? 0) ||
        (x.totalMusicSeconds ?? 0) !== (y.totalMusicSeconds ?? 0) ||
        (x.uniqueGamesCount ?? 0) !== (y.uniqueGamesCount ?? 0) ||
        (x.uniqueArtistsCount ?? 0) !== (y.uniqueArtistsCount ?? 0) ||
        (x.showActivityBadges ?? true) !== (y.showActivityBadges ?? true) ||
        x.roleIds.length !== y.roleIds.length ||
        x.roleIds.some((id, idx) => id !== y.roleIds[idx])
      ) {
        return false;
      }
    }
    return true;
  }

  function sameRoleList(a: RoleInfo[], b: RoleInfo[]): boolean {
    if (a === b) return true;
    if (a.length !== b.length) return false;
    for (let i = 0; i < a.length; i += 1) {
      if (a[i].id !== b[i].id || a[i].name !== b[i].name || a[i].color !== b[i].color) return false;
    }
    return true;
  }

  function withTimeout<T>(promise: Promise<T>, ms: number): Promise<T> {
    return new Promise<T>((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error('timeout')), ms);
      promise.then(
        (value) => { clearTimeout(timer); resolve(value); },
        (err) => { clearTimeout(timer); reject(err); }
      );
    });
  }

  async function refreshMembers(
    targetSpaceId: string | null = spaceId,
    targetGroupDmId: string | null = groupDmId,
    forceRemote = false
  ): Promise<void> {
    const cacheKey = getMemberCacheKey(targetSpaceId, targetGroupDmId);
    if (!cacheKey) {
      activeCacheKey = null;
      members = [];
      roles = [];
      loading = false;
      return;
    }

    const seq = ++loadSeq;
    const switchedTarget = activeCacheKey !== cacheKey;
    activeCacheKey = cacheKey;

    const cachedMembers = getCachedMembers(cacheKey);
    const cachedRoles = targetSpaceId ? getCachedRoles(targetSpaceId) : [];

    if (cachedMembers) {
      if (!sameMemberList(members, cachedMembers)) members = cachedMembers;
    } else if (switchedTarget) {
      members = [];
    }

    if (cachedRoles && cachedRoles.length > 0) {
      if (!sameRoleList(roles, cachedRoles)) roles = cachedRoles;
    } else if (switchedTarget || !targetSpaceId) {
      roles = [];
    }

    // Fast path: populate from local SQLite in ~1–3 ms whenever RAM cache is cold.
    if (!cachedMembers && targetSpaceId) {
      void Promise.all([
        memberApi.listLocal(targetSpaceId),
        roleApi.listLocal(targetSpaceId),
      ])
        .then(([localMembers, localRoles]) => {
          if (destroyed || seq !== loadSeq) return;
          if (localMembers.length > 0 && members.length === 0) {
            members = localMembers;
            setCachedMembers(cacheKey, localMembers);
          }
          if (localRoles.length > 0 && roles.length === 0) {
            roles = localRoles;
            setCachedRoles(targetSpaceId, localRoles);
          }
          if (localMembers.length > 0) loading = false;
        })
        .catch(() => {});
    }

    if (shouldSkipThrottledSync(cacheKey, forceRemote, Boolean(cachedMembers))) {
      loading = false;
      return;
    }

    const showSpinner = !cachedMembers && members.length === 0;
    if (showSpinner) loading = true;

    try {
      const { members: nextMembers, roles: nextRoles } = await withTimeout(
        runDedupedMemberSync(cacheKey, async () => {
          if (targetSpaceId) {
            // `members_list` syncs both memberships and roles into SQLite concurrently,
            // so `roles_list_local` gives fresh roles with zero duplicate HTTP calls.
            const nextMembers = await memberApi.list(targetSpaceId);
            const nextRoles = await roleApi.listLocal(targetSpaceId);
            markRemoteSyncAt(cacheKey);
            return { members: nextMembers, roles: nextRoles };
          }
          const nextMembers = await dmApi.members(targetGroupDmId!);
          markRemoteSyncAt(cacheKey);
          return { members: nextMembers, roles: [] as RoleInfo[] };
        }),
        8000
      );
      if (destroyed || seq !== loadSeq) return;
      setCachedMembers(cacheKey, nextMembers);
      if (targetSpaceId) setCachedRoles(targetSpaceId, nextRoles);
      if (!sameMemberList(members, nextMembers)) members = nextMembers;
      if (!sameRoleList(roles, nextRoles)) roles = nextRoles;
    } catch {
      // Keep whatever is on screen; a failed refresh must never blank the list.
    } finally {
      if (!destroyed && seq === loadSeq) loading = false;
    }
  }

  $effect(() => {
    const id = spaceId;
    const dmId = groupDmId;
    if (!id && !dmId) {
      members = [];
      roles = [];
      loading = false;
      return;
    }
    void refreshMembers(id, dmId);
  });

  onMount(() => {
    const unlisteners: Array<Promise<() => void>> = [];

    // Eşlerin "Şu An Dinliyor / Oynuyor" yayını (paylaşılan store'a yazar).
    initPeerActivityListener();

    unlisteners.push(
      listen('roles:changed', (e: { payload?: { spaceId?: string } }) => {
        if (destroyed) return;
        if (spaceId && (!e.payload?.spaceId || e.payload.spaceId === spaceId)) {
          reloadMembers();
        }
      })
    );

    unlisteners.push(
      listen('members:changed', (e: { payload?: { spaceId?: string; channelId?: string } }) => {
        if (destroyed) return;
        if ((spaceId && (!e.payload?.spaceId || e.payload.spaceId === spaceId)) || (groupDmId && e.payload?.channelId === groupDmId)) {
          reloadMembers();
        }
      })
    );

    unlisteners.push(
      listen('presence:changed', (e: any) => {
        if (destroyed) return;
        const p = e.payload;
        if (!p) return;
        const uid = p.user_id || p.userId;
        const status = p.status || 'online';
        if (uid) {
          const { next, changed } = applySinglePresenceUpdate(members, uid, status);
          if (changed) {
            members = next;
            if (activeCacheKey) setCachedMembers(activeCacheKey, next);
          }
        }
      })
    );

    unlisteners.push(
      listen('veilanon:presence', (e: any) => {
        if (destroyed) return;
        const { next, changed } = applyPresencePayloadToMembers(members, e.payload);
        if (changed) {
          members = next;
          if (activeCacheKey) setCachedMembers(activeCacheKey, next);
        }
      })
    );

    unlisteners.push(
      listen('user:updated', () => {
        if (destroyed) return;
        reloadMembers();
      })
    );

    unlisteners.push(
      listen('space:updated', (e: any) => {
        if (destroyed) return;
        if (spaceId && (!e.payload?.spaceId || e.payload.spaceId === spaceId)) {
          reloadMembers();
        }
      })
    );

    unlisteners.push(
      listen('veilanon:broadcast', (e: any) => {
        if (destroyed) return;
        const payload = e.payload;
        if (payload?.type === 'presence' && payload.user_id && payload.status) {
          const { next, changed } = applySinglePresenceUpdate(members, payload.user_id, payload.status);
          if (changed) {
            members = next;
            if (activeCacheKey) setCachedMembers(activeCacheKey, next);
          }
        }
      })
    );

    return () => {
      destroyed = true;
      if (reloadTimer) {
        clearTimeout(reloadTimer);
        reloadTimer = null;
      }
      unlisteners.forEach((p) => p.then((fn) => fn()).catch(() => {}));
    };
  });

  const roleById = $derived(new Map(roles.map(r => [r.id, r])));

  // Kendi satırını canlı kimlikle senkronla: ayarlardan görünen ad/avatar
  // değişince üye listesi de anında güncellenir.
  const me = $derived($authStore.identity);

  const activeMembers = $derived(members.filter(m => isMemberActive(m)));
  const offlineMembers = $derived(members.filter(m => !isMemberActive(m)));

  function isMemberActive(m: MemberInfo): boolean {
    // Bots have no presence heartbeat: an install is always "online" and must
    // never drop into the collapsible offline group (or be dimmed by it).
    if (m.isBot) return true;
    const p = myPresence(m);
    return p === 'online' || p === 'away' || p === 'dnd';
  }

  function memberRoleColor(m: MemberInfo): string | null {
    if (!m.roleIds || m.roleIds.length === 0) return null;
    for (const role of roles) {
      if (m.roleIds.includes(role.id) && role.color) {
        return role.color;
      }
    }
    for (const rid of m.roleIds) {
      const r = roleById.get(rid);
      if (r?.color) return r.color;
    }
    return null;
  }

  function myDisplayName(m: MemberInfo): string {
    return m.userId === me?.id && me?.displayName ? me.displayName : (m.displayName || m.username);
  }

  function myAvatar(m: MemberInfo): string | null | undefined {
    return m.userId === me?.id && me?.avatarHash !== undefined ? me.avatarHash : m.avatarHash;
  }

  function myPresence(m: MemberInfo): 'online' | 'away' | 'dnd' | 'offline' | 'invisible' {
    // Bots are always online (the backend reports "online" too); a stale
    // presence event must never make an installed bot look offline.
    if (m.isBot) return 'online';
    if (m.userId === me?.id) return ui.presence;
    return m.onlineStatus === 'invisible' ? 'offline' : m.onlineStatus;
  }

  /** "Oynuyor: Valorant" / "Dinliyor: Şarkı — Sanatçı" */
  function activityLabel(activity: LocalActivity): string {
    if (activity.kind === 'listening') {
      return activity.detail ? `Dinliyor: ${activity.name} — ${activity.detail}` : `Dinliyor: ${activity.name}`;
    }
    return `Oynuyor: ${activity.name}`;
  }

  function openProfile(m: MemberInfo) {
    uiStore.openModal('user-profile', {
      userId: m.userId,
      username: m.username,
      displayName: m.displayName,
      avatarHash: m.avatarHash,
      profileGradient: m.profileGradient ?? null,
      onlineStatus: m.isBot ? 'online' : m.onlineStatus,
      // Bots have no friendship/mutual data; tell the modal so it skips those
      // sections instead of querying (or rendering) them.
      isBot: !!m.isBot,
    });
  }

  async function openDm(m: MemberInfo) {
    try {
      const channel = await spaceStore.openDirectMessage(m.userId);
      uiStore.navigateDm(channel.id);
    } catch {
      toastStore.error('DM kanalı açılamadı.');
    }
  }

  async function addFriend(m: MemberInfo) {
    try {
      await friendsStore.add(m.username);
      toastStore.success('Arkadaşlık isteği gönderildi.');
    } catch {
      toastStore.error('İstek gönderilemedi.');
    }
  }

  const myHighestRolePosition = $derived.by(() => {
    if (isOwner) return Infinity;
    const myMember = members.find(m => m.userId === me?.id);
    if (!myMember) return 0;
    let highest = 0;
    for (const rid of myMember.roleIds) {
      const r = roleById.get(rid);
      if (r && r.position > highest) highest = r.position;
    }
    return highest;
  });

  function getMemberHighestRolePosition(m: MemberInfo): number {
    let highest = 0;
    for (const rid of m.roleIds) {
      const r = roleById.get(rid);
      if (r && r.position > highest) highest = r.position;
    }
    return highest;
  }

  function canManageTarget(m: MemberInfo): boolean {
    if (m.userId === me?.id) return false;
    if (isOwner) return true;
    const myRank = myHighestRolePosition;
    const targetRank = getMemberHighestRolePosition(m);
    return myRank > targetRank;
  }

  function openMemberMenu(e: MouseEvent, m: MemberInfo) {
    e.preventDefault();
    e.stopPropagation();
    const isSelf = m.userId === me?.id;
    const items: ContextMenuItem[] = [];

    if (isSelf) {
      items.push(
        { label: 'Profilimi Gör', icon: 'user', onClick: () => openProfile(m) },
        { label: 'Ayarlar', icon: 'settings', onClick: () => uiStore.openModal('settings') },
        { label: '', separator: true },
        {
          label: 'Profil Bağlantısını Kopyala',
          icon: 'link',
          onClick: async () => {
            await copyText(`https://ttmadethat.shop/u/${m.username}`);
            toastStore.success('Profil bağlantısı kopyalandı.');
          },
        },
        {
          label: 'Kullanıcı Adını Kopyala',
          icon: 'copy',
          onClick: async () => {
            await copyText(`@${m.username}`);
            toastStore.success('Kullanıcı adı kopyalandı.');
          },
        },
      );
    } else {
      items.push({ label: 'Profili Gör', icon: 'user', onClick: () => openProfile(m) });
      // Bots cannot receive DMs or friendships: an install is not a person.
      // Their management lives in the bot settings, not in member moderation.
      if (!m.isBot) {
        items.push(
          { label: 'Mesaj Gönder (DM)', icon: 'chat', onClick: () => void openDm(m) },
          { label: 'Arkadaş Ekle', icon: 'plus', onClick: () => void addFriend(m) },
        );
      }
      items.push(
        { label: '', separator: true },
        {
          label: 'Profil Bağlantısını Kopyala',
          icon: 'link',
          onClick: async () => {
            await copyText(`https://ttmadethat.shop/u/${m.username}`);
            toastStore.success('Profil bağlantısı kopyalandı.');
          },
        },
        {
          label: 'Kullanıcı Adını Kopyala',
          icon: 'copy',
          onClick: async () => {
            await copyText(`@${m.username}`);
            toastStore.success('Kullanıcı adı kopyalandı.');
          },
        },
      );
      const effective = $permissionsStore;
      const canManageRank = Boolean(spaceId) && canManageTarget(m);

      if (spaceId && !m.isBot && (effective.isOwner || (canManageRank && (effective.has('manage_roles') || effective.has('timeout_members') || effective.has('kick_members') || effective.has('ban_members'))))) {
        items.push({ label: '', separator: true });

        if (effective.isOwner || (canManageRank && effective.has('manage_roles'))) {
          items.push({
            label: 'Rolleri Yönet…',
            icon: 'shield',
            onClick: () => {
              if (spaceId) uiStore.openModal('channel-settings', { spaceId, tab: 'members' });
            },
          });
        }
        if (effective.isOwner || (canManageRank && effective.has('timeout_members'))) {
          items.push({
            label: 'Sustur…',
            icon: 'moon',
            onClick: () => void timeoutMember(m),
          });
        }
        if (effective.isOwner || (canManageRank && effective.has('kick_members'))) {
          items.push({ label: 'Sunucudan At (Kick)', icon: 'logout', onClick: () => void kickMember(m) });
        }
        if (effective.isOwner || (canManageRank && effective.has('ban_members'))) {
          items.push({ label: 'Sunucudan Yasakla (Ban)', icon: 'x', danger: true, onClick: () => void banMember(m) });
        }
      }
    }
    if (isDevMode()) {
      items.push({ label: '', separator: true });
      items.push({
        label: 'Kullanıcı ID Kopyala',
        icon: 'copy',
        onClick: async () => {
          if (await copyText(m.userId)) toastStore.success('Kullanıcı ID kopyalandı.');
          else toastStore.error('Kopyalanamadı.');
        },
      });
    }
    menuItems = items;
    menuX = e.clientX;
    menuY = e.clientY;
    menuOpen = true;
  }

  async function kickMember(m: MemberInfo) {
    if (!spaceId) return;
    const ok = await uiStore.confirm(
      `${m.displayName || m.username} kullanıcısını topluluktan atmak istiyor musun?`,
      { title: 'Üyeyi At', confirmLabel: 'At', danger: true }
    );
    if (!ok) return;
    try {
      await memberApi.kick({ spaceId, userId: m.userId });
      toastStore.success('Üye atıldı.');
      reloadMembers();
    } catch (err) {
      toastStore.error(humanizeError(err, 'Üye topluluktan atılamadı.'));
    }
  }

  async function banMember(m: MemberInfo) {
    if (!spaceId) return;
    const reason = await uiStore.promptInput(
      `Yasaklama nedeni (isteğe bağlı):`,
      { title: `${m.displayName || m.username} kullanıcısını yasakla`, confirmLabel: 'Yasakla' }
    );
    if (reason === null) return;
    const ok = await uiStore.confirm(
      `${m.displayName || m.username} kullanıcısı yasaklanacak ve davetle bile geri dönemeyecek.`,
      { title: 'Yasakla', confirmLabel: 'Yasakla', danger: true }
    );
    if (!ok) return;
    try {
      await memberApi.ban({ spaceId, userId: m.userId, reason: reason.trim() || null });
      toastStore.success('Üye yasaklandı.');
      reloadMembers();
    } catch (err) {
      toastStore.error(humanizeError(err, 'Üye yasaklanamadı.'));
    }
  }

  async function timeoutMember(m: MemberInfo) {
    if (!spaceId) return;
    const minutes = await uiStore.promptInput(
      `Susturma süresi (dakika, 0 = kaldır):`,
      { title: `${m.displayName || m.username} kullanıcısını sustur`, confirmLabel: 'Sustur', defaultValue: '30' }
    );
    if (minutes === null) return;
    const n = Number(minutes.trim());
    if (!Number.isFinite(n) || n < 0) {
      toastStore.error('Geçerli bir dakika değeri gir.');
      return;
    }
    const until = n === 0 ? null : Math.floor(Date.now() / 1000) + n * 60;
    try {
      await memberApi.timeout({ spaceId, userId: m.userId, until });
      toastStore.success(n === 0 ? 'Susturma kaldırıldı.' : `${n} dakikalık susturma uygulandı.`);
    } catch (err) {
      toastStore.error(humanizeError(err, 'Üye susturulamadı.'));
    }
  }

  // Group members by role / presence
  const memberGroups = $derived.by(() => {
    const groups: Array<{ name: string; color?: string | null; count: number; members: MemberInfo[] }> = [];
    const assigned = new Set<string>();

    // 1. Custom Space Roles (sorted by position descending)
    const customRoles = [...roles]
      .filter((r) => !r.isDefault && r.name !== '@everyone')
      .sort((a, b) => b.position - a.position);

    for (const role of customRoles) {
      const roleMembers = activeMembers.filter(
        (m) => m.roleIds.includes(role.id) && !assigned.has(m.userId)
      );
      if (roleMembers.length > 0) {
        roleMembers.forEach((m) => assigned.add(m.userId));
        groups.push({
          name: role.name,
          color: role.color,
          count: roleMembers.length,
          members: roleMembers,
        });
      }
    }

    // 2. Remaining active members
    const unassignedActive = activeMembers.filter((m) => !assigned.has(m.userId));
    if (unassignedActive.length > 0) {
      groups.push({
        name: 'Çevrimiçi',
        count: unassignedActive.length,
        members: unassignedActive,
      });
    }

    // 3. Offline members
    if (offlineMembers.length > 0) {
      groups.push({
        name: 'Çevrimdışı',
        count: offlineMembers.length,
        members: offlineMembers,
      });
    }

    return groups;
  });

  let reloadTimer: ReturnType<typeof setTimeout> | null = null;

  async function reloadMembersImmediate() {
    if (destroyed) return;
    await refreshMembers(spaceId, groupDmId, true);
  }

  function reloadMembers() {
    if (destroyed) return;
    if (reloadTimer) clearTimeout(reloadTimer);
    reloadTimer = setTimeout(reloadMembersImmediate, 300);
  }
</script>

<aside class="veil-member-list" aria-label="Üyeler">
  <div class="veil-member-scroll">
    {#if loading && members.length === 0}
      <div class="veil-member-loading"><div class="veil-spinner veil-spinner-sm"></div></div>
    {:else}
      {#each memberGroups as group (group.name)}
        <div class="veil-member-category">
          {group.name} — {group.count}
        </div>
        {#each group.members as m (m.userId)}
          {@const roleColor = memberRoleColor(m)}
          {@const isSelfMember = m.userId === auth.identity?.id}
          {@const pair = isSelfMember ? $localActivities : (isMemberActive(m) ? ($peerActivities.get(m.userId) ?? null) : null)}
          {@const gameAct = pair?.game ?? null}
          {@const musicAct = pair?.music ?? null}
          {@const activity = gameAct ?? musicAct}
          {@const hasDual = Boolean(gameAct && musicAct)}
          {@const customStatus = (m as MemberInfo & { customStatus?: string | null }).customStatus?.trim() || ''}
          {@const elapsed = activity ? formatActivityElapsedShort(activity.startedAt, $clockSeconds) : ''}
          {@const musicTooltip = musicAct ? (musicAct.detail ? `Dinliyor: ${musicAct.name} — ${musicAct.detail}` : `Dinliyor: ${musicAct.name}`) : ''}
          {@const baseLabel = activity ? (elapsed ? `${activityLabel(activity)} · ${elapsed}` : activityLabel(activity)) : customStatus}
          {@const fullLabel = hasDual && musicTooltip ? `${baseLabel} • ${musicTooltip}` : baseLabel}
          <button
            class="veil-member-row"
            class:offline={!isMemberActive(m)}
            onclick={() => openProfile(m)}
            oncontextmenu={(e) => openMemberMenu(e, m)}
          >
            <Avatar name={myDisplayName(m)} size="md" hash={myAvatar(m)} presence={myPresence(m)} />
            <div class="veil-member-info">
              <span class="veil-member-name-row">
                <span class="veil-member-name" style={roleColor ? `color:${roleColor};` : ''}>
                  {myDisplayName(m)}
                </span>
                <ActivityBadges
                  totalGameSeconds={m.userId === me?.id ? (me?.totalGameSeconds ?? m.totalGameSeconds ?? 0) : (m.totalGameSeconds ?? 0)}
                  totalMusicSeconds={m.userId === me?.id ? (me?.totalMusicSeconds ?? m.totalMusicSeconds ?? 0) : (m.totalMusicSeconds ?? 0)}
                  uniqueGamesCount={m.userId === me?.id ? (me?.uniqueGamesCount ?? m.uniqueGamesCount ?? 0) : (m.uniqueGamesCount ?? 0)}
                  uniqueArtistsCount={m.userId === me?.id ? (me?.uniqueArtistsCount ?? m.uniqueArtistsCount ?? 0) : (m.uniqueArtistsCount ?? 0)}
                  showActivityBadges={m.userId === me?.id ? (me?.showActivityBadges !== false) : (m.showActivityBadges ?? true)}
                  isBot={Boolean(m.isBot || (m as MemberInfo & { is_bot?: boolean }).is_bot)}
                  size={16}
                />
                {#if m.isBot || (m as MemberInfo & { is_bot?: boolean }).is_bot}
                  <span class="veil-bot-badge" title="Bot hesabı">BOT</span>
                {/if}
              </span>
              {#if activity}
                <span class="veil-member-activity is-rich" title={fullLabel}>
                  <span class="veil-act-dot" class:listening={activity.kind === 'listening'} aria-hidden="true"></span>
                  <span class="veil-act-verb">{activity.kind === 'listening' ? 'Dinliyor:' : 'Oynuyor:'}</span>
                  <span class="veil-act-title">{activity.name}</span>
                  {#if elapsed}
                    <span class="veil-act-time">· {elapsed}</span>
                  {/if}
                  {#if hasDual}
                    <span class="veil-act-music-badge" title={musicTooltip} aria-label={musicTooltip}>♪</span>
                  {/if}
                </span>
              {:else if customStatus}
                <span class="veil-member-activity" title={customStatus}>
                  {customStatus}
                </span>
              {/if}
            </div>
          </button>
        {/each}
      {/each}

      {#if members.length === 0 && !loading}
        <div class="veil-member-empty">
          Bu toplulukta henüz üye yok. Davet linki paylaşarak arkadaşlarını davet et!
        </div>
      {/if}
    {/if}
  </div>
</aside>

<ContextMenu open={menuOpen} x={menuX} y={menuY} items={menuItems} onClose={() => (menuOpen = false)} />

<style>
  .veil-member-list {
    grid-area: members;
    width: var(--member-sidebar-width, 250px);
    min-width: 0;
    background: var(--veil-channel-bg);
    border-left: 1px solid var(--veil-border-subtle);
    display: flex;
    flex-direction: column;
    overflow: hidden;
  }
  .veil-member-scroll {
    flex: 1;
    overflow-y: auto;
    overflow-x: hidden;
    padding: 8px;
    display: flex;
    flex-direction: column;
    gap: 1px;
  }
  .veil-member-category {
    font-family: 'Inter', 'Segoe UI', system-ui, -apple-system, sans-serif;
    font-size: 12px;
    font-weight: 500;
    letter-spacing: 0.01em;
    color: var(--veil-text-muted);
    padding: 14px 8px 4px;
    -webkit-font-smoothing: antialiased;
  }
  .veil-member-category:first-child {
    padding-top: 6px;
  }
  .veil-member-row {
    display: flex;
    align-items: center;
    gap: 10px;
    width: 100%;
    min-width: 0;
    overflow: hidden;
    height: 48px;
    min-height: 48px;
    padding: 0 8px;
    border: none;
    background: transparent;
    border-radius: 6px;
    cursor: pointer;
    color: var(--veil-text-secondary);
    text-align: left;
    transition: background var(--t-fast), color var(--t-fast);
  }
  .veil-member-row :global(.veil-avatar.veil-avatar-md) {
    width: 38px;
    height: 38px;
    font-size: 15px;
  }
  .veil-member-row :global(.veil-avatar.veil-avatar-md .veil-presence) {
    width: 12px;
    height: 12px;
    border-width: 2px;
    bottom: -1px;
    right: -1px;
  }
  .veil-member-row:hover { background: var(--veil-channel-hover); color: var(--veil-text-primary); }
  .veil-member-info {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 1px;
  }
  .veil-member-name-row {
    display: flex;
    align-items: center;
    gap: 6px;
    min-width: 0;
  }
  .veil-member-name {
    font-family: 'Inter', 'Segoe UI', system-ui, -apple-system, sans-serif;
    font-size: 14.5px;
    font-weight: 400;
    line-height: 1.25;
    letter-spacing: 0;
    -webkit-font-smoothing: antialiased;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .veil-member-activity {
    display: flex;
    align-items: center;
    gap: 4px;
    font-size: 11.5px;
    line-height: 1.25;
    color: var(--veil-text-muted);
    min-width: 0;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .veil-act-dot {
    width: 6px;
    height: 6px;
    border-radius: 999px;
    background: var(--veil-success);
    flex-shrink: 0;
  }
  .veil-act-dot.listening {
    background: var(--veil-brand);
  }
  .veil-act-verb {
    color: var(--veil-text-muted);
    flex-shrink: 0;
  }
  .veil-act-title {
    color: var(--veil-text-secondary);
    font-weight: 500;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .veil-act-time {
    color: var(--veil-text-muted);
    font-size: 11px;
    font-variant-numeric: tabular-nums;
    flex-shrink: 0;
  }
  .veil-act-music-badge {
    color: var(--veil-brand);
    font-size: 11px;
    font-weight: 700;
    line-height: 1;
    flex-shrink: 0;
    margin-left: 1px;
  }
  .veil-member-row.offline { opacity: 0.58; }

  .veil-bot-badge {
    background: rgba(16, 185, 129, 0.15);
    color: #10B981;
    font-size: 9.5px;
    font-weight: 700;
    padding: 1px 5px;
    border-radius: 4px;
    text-transform: uppercase;
    letter-spacing: 0.04em;
    display: inline-flex;
    align-items: center;
    flex-shrink: 0;
  }
  .veil-member-empty {
    font-size: var(--text-sm);
    color: var(--veil-text-muted);
    padding: var(--space-3) var(--space-2);
    line-height: var(--leading-relaxed);
  }
  .veil-member-loading {
    display: flex;
    justify-content: center;
    padding: var(--space-6) 0;
  }
</style>
