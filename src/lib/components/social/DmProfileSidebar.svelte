<script lang="ts">
  import { invoke } from '@tauri-apps/api/core';
  import { listen } from '@tauri-apps/api/event';
  import { onMount, untrack } from 'svelte';
  import { uiStore } from '$lib/stores/ui';
  import { friendsStore } from '$lib/stores/friends';
  import { authStore } from '$lib/stores/auth';
  import { socialApi, type UserProfileInfo, type ActivitySummary } from '$lib/api/tauri';
  import { getProfileGradient } from '$lib/constants/profileGradients';
  import {
    localActivities,
    peerActivities,
    peerActivitySummaries,
    initPeerActivityListener,
    getCachedPeerActivitySummary,
    cachePeerActivitySummary,
    fetchActivityArtwork,
    formatActivityElapsedLong,
    type LiveActivities,
  } from '$lib/stores/activity';
  import { clockSeconds } from '$lib/stores/clock';
  import type { Channel } from '$lib/stores/spaces';
  import Avatar from '../ui/Avatar.svelte';
  import BannerImage from '../ui/BannerImage.svelte';
  import Icon from '../ui/Icon.svelte';
  import LinkifiedText from '../ui/LinkifiedText.svelte';
  import ActivityCover from './ActivityCover.svelte';
  import ProfileActivityShowcase, { hasActivityContent } from './ProfileActivityShowcase.svelte';
  import ActivityBadges from '../ui/ActivityBadges.svelte';

  let { dmChannel }: { dmChannel: Channel } = $props();

  const friends = $derived($friendsStore.friends);

  const peerFriend = $derived.by(() => {
    if (dmChannel.peerId) {
      const byId = friends.find(f => f.userId === dmChannel.peerId);
      if (byId) return byId;
    }
    if (dmChannel.name) {
      return (
        friends.find(
          f =>
            f.displayName === dmChannel.name ||
            f.username === dmChannel.name ||
            `@${f.username}` === dmChannel.name
        ) ?? null
      );
    }
    return null;
  });

  const targetUserId = $derived(dmChannel.peerId || peerFriend?.userId || '');

  let fullProfile = $state<UserProfileInfo | null>(null);
  let activitySummary = $state<ActivitySummary | null>(null);
  let mutualSpacesCount = $state(0);
  let mutualFriendsCount = $state(0);
  let loading = $state(false);
  let loadedUserId = '';

  const isSelf = $derived(Boolean(targetUserId && targetUserId === $authStore.identity?.id));
  const peerBadges = $derived.by(() => {
    if (isSelf) {
      return {
        game: $authStore.identity?.totalGameSeconds ?? 0,
        music: $authStore.identity?.totalMusicSeconds ?? 0,
        gamesCnt: $authStore.identity?.uniqueGamesCount ?? 0,
        artistsCnt: $authStore.identity?.uniqueArtistsCount ?? 0,
        show: $authStore.identity?.showActivityBadges !== false,
      };
    }
    return {
      game: Math.max(fullProfile?.totalGameSeconds ?? 0, peerFriend?.totalGameSeconds ?? 0),
      music: Math.max(fullProfile?.totalMusicSeconds ?? 0, peerFriend?.totalMusicSeconds ?? 0),
      gamesCnt: Math.max(fullProfile?.uniqueGamesCount ?? 0, peerFriend?.uniqueGamesCount ?? 0),
      artistsCnt: Math.max(fullProfile?.uniqueArtistsCount ?? 0, peerFriend?.uniqueArtistsCount ?? 0),
      show: fullProfile?.showActivityBadges ?? peerFriend?.showActivityBadges ?? true,
    };
  });
  const peerLiveSummary = $derived(targetUserId ? ($peerActivitySummaries.get(targetUserId) ?? null) : null);
  const shownActivitySummary = $derived(
    hasActivityContent(peerLiveSummary) ? peerLiveSummary : activitySummary,
  );
  const livePair = $derived.by<LiveActivities>(() => {
    if (isSelf) {
      return $localActivities;
    }
    return targetUserId
      ? ($peerActivities.get(targetUserId) ?? { game: null, music: null })
      : { game: null, music: null };
  });

  let resolvedGameArt = $state<string | null>(null);
  let resolvedMusicArt = $state<string | null>(null);
  const liveGameArt = $derived(livePair.game?.imageUrl || resolvedGameArt);
  const liveMusicArt = $derived(livePair.music?.imageUrl || resolvedMusicArt);

  onMount(() => {
    initPeerActivityListener();
  });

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

  $effect(() => {
    const uid = targetUserId;
    const self = isSelf;
    let cancelled = false;
    let unlistenUser: (() => void) | null = null;
    let unlistenHist: (() => void) | null = null;

    untrack(() => {
      const userChanged = uid !== loadedUserId;
      loadedUserId = uid;
      if (userChanged) {
        fullProfile = null;
        mutualSpacesCount = 0;
        mutualFriendsCount = 0;
      }
      if (!uid) {
        activitySummary = null;
        loading = false;
        return;
      }

      loading = !fullProfile || userChanged;
      const refreshPeer = () => {
        Promise.all([
          socialApi.getUserProfile(uid).catch(() => null),
          invoke<Array<{ id: string }>>('get_mutual_spaces', { userId: uid }).catch(() => []),
          invoke<Array<{ userId: string }>>('get_mutual_friends', { userId: uid }).catch(() => []),
        ])
          .then(([profile, spaces, mFriends]) => {
            if (cancelled) return;
            if (profile || userChanged) fullProfile = profile;
            mutualSpacesCount = Array.isArray(spaces) ? spaces.length : 0;
            mutualFriendsCount = Array.isArray(mFriends) ? mFriends.length : 0;
          })
          .finally(() => {
            if (!cancelled) loading = false;
          });
      };
      refreshPeer();

      const cachedSummary = self ? null : getCachedPeerActivitySummary(uid);
      const staleSummary = !self && !cachedSummary ? getCachedPeerActivitySummary(uid, true) : null;
      if (cachedSummary || staleSummary || userChanged) {
        activitySummary = cachedSummary ?? staleSummary;
      }
      if (!cachedSummary) {
        void invoke<ActivitySummary>('get_activity_summary', { userId: uid })
          .then((summary) => {
            if (cancelled) return;
            activitySummary = summary;
            if (!self) cachePeerActivitySummary(uid, summary);
          })
          .catch(() => {});
      }

      void listen<{ id?: string; userId?: string; user_id?: string }>('user:updated', (e) => {
        const evId = e.payload?.id ?? e.payload?.userId ?? e.payload?.user_id;
        if (!cancelled && evId === uid) {
          socialApi.getUserProfile(uid).then((profile) => {
            if (!cancelled && profile) fullProfile = profile;
          }).catch(() => {});
        }
      }).then((fn) => {
        if (cancelled) fn();
        else unlistenUser = fn;
      }).catch(() => {});

      void listen('veilanon:activity-history-updated', () => {
        if (cancelled || !self) return;
        void invoke<ActivitySummary>('get_activity_summary', { userId: uid })
          .then((summary) => {
            if (!cancelled) activitySummary = summary;
          })
          .catch(() => {});
      }).then((fn) => {
        if (cancelled) fn();
        else unlistenHist = fn;
      }).catch(() => {});
    });

    return () => {
      cancelled = true;
      unlistenUser?.();
      unlistenHist?.();
    };
  });

  const displayName = $derived(
    fullProfile?.displayName ||
      peerFriend?.displayName ||
      dmChannel.name ||
      'Kullanıcı'
  );
  const username = $derived(
    fullProfile?.username || peerFriend?.username || ''
  );
  const avatarHash = $derived(
    fullProfile?.avatarHash ?? peerFriend?.avatarHash ?? dmChannel.avatarHash ?? null
  );
  const bannerHash = $derived(fullProfile?.bannerHash ?? null);
  const activeProfileGradient = $derived(
    getProfileGradient(fullProfile?.profileGradient ?? peerFriend?.profileGradient ?? null)
  );
  const gradientTopColor = $derived(
    activeProfileGradient?.gradient.match(/#[0-9a-fA-F]{6}/)?.[0] ?? null
  );
  const bio = $derived(fullProfile?.bio?.trim() || '');
  const customStatus = $derived(fullProfile?.customStatus?.trim() || '');
  const onlineStatus = $derived.by(() => {
    const raw =
      fullProfile?.onlineStatus ||
      peerFriend?.onlineStatus ||
      dmChannel.onlineStatus ||
      'offline';
    return (raw === 'invisible' ? 'offline' : raw) as 'online' | 'away' | 'dnd' | 'offline';
  });

  const joinedLabel = $derived.by(() => {
    const ts = fullProfile?.createdAt;
    if (!ts || ts <= 0) return null;
    return new Date(ts * 1000).toLocaleDateString('tr-TR', {
      day: 'numeric',
      month: 'long',
      year: 'numeric',
    });
  });

  const fallbackGradient = $derived.by(() => {
    const seedStr = username || displayName || targetUserId || 'ld';
    let h = 0;
    for (let i = 0; i < seedStr.length; i++) {
      h = (h * 31 + seedStr.charCodeAt(i)) >>> 0;
    }
    const hue = h % 360;
    const hue2 = (hue + 28) % 360;
    return `linear-gradient(135deg, hsl(${hue} 24% 20%) 0%, hsl(${hue2} 18% 12%) 100%)`;
  });

  function openFullProfile(initialTab: 'overview' | 'mutual_spaces' | 'mutual_friends' = 'overview') {
    if (!targetUserId) return;
    uiStore.openModal('user-profile', {
      userId: targetUserId,
      username: username || displayName,
      displayName,
      avatarHash,
      profileGradient: activeProfileGradient?.id ?? null,
      onlineStatus,
      initialTab,
    });
  }
</script>

<aside
  class="veil-dm-profile-sidebar"
  class:has-gradient={!!activeProfileGradient}
  class:tone-light={activeProfileGradient?.tone === 'light'}
  style={activeProfileGradient
    ? `background: ${activeProfileGradient.gradient};${gradientTopColor ? ` --dmp-surface-tone: ${gradientTopColor};` : ''}`
    : undefined}
  aria-label="Kullanıcı profili paneli"
>
  <div class="veil-dmp-scroll">
    <!-- Banner -->
    <div class="veil-dmp-banner" style="background: {fallbackGradient};">
      {#if bannerHash}
        <BannerImage hash={bannerHash} alt="{displayName} banner" class="veil-dmp-banner-img" animate />
      {/if}
    </div>

    <!-- Avatar overhanging bottom-left of banner -->
    <div class="veil-dmp-avatar-row">
      <div class="veil-dmp-avatar-ring">
        <Avatar name={displayName} hash={avatarHash} presence={onlineStatus} size="2xl" animate />
      </div>
    </div>

    <!-- Identity block -->
    <div class="veil-dmp-identity">
      <div class="veil-dmp-name-row">
        <h2 class="veil-dmp-name">{displayName}</h2>
        <ActivityBadges
          totalGameSeconds={peerBadges.game}
          totalMusicSeconds={peerBadges.music}
          uniqueGamesCount={peerBadges.gamesCnt}
          uniqueArtistsCount={peerBadges.artistsCnt}
          showActivityBadges={peerBadges.show}
          size={18}
        />
      </div>
      {#if username}
        <div class="veil-dmp-handle">@{username}</div>
      {/if}
      {#if customStatus}
        <div class="veil-dmp-status">{customStatus}</div>
      {/if}
    </div>

    <!-- Details card -->
    <div class="veil-dmp-card">
      {#if bio}
        <div class="veil-dmp-section">
          <div class="veil-dmp-label">HAKKIMDA</div>
          <p class="veil-dmp-bio"><LinkifiedText text={bio} /></p>
        </div>
        <div class="veil-dmp-divider"></div>
      {/if}

      <div class="veil-dmp-section">
        <div class="veil-dmp-label">ŞU TARİHTEN BERİ ÜYE</div>
        <div class="veil-dmp-meta-value">
          {#if loading && !fullProfile}
            Yükleniyor…
          {:else}
            {joinedLabel ?? 'Gizli'}
          {/if}
        </div>
      </div>

      <div class="veil-dmp-divider"></div>

      <div class="veil-dmp-mutuals">
        <button
          type="button"
          class="veil-dmp-mutual-row"
          disabled={!targetUserId}
          onclick={() => openFullProfile('mutual_spaces')}
        >
          <span>{mutualSpacesCount} Ortak Sunucu</span>
          <Icon name="arrow-right" size={13} />
        </button>
        <button
          type="button"
          class="veil-dmp-mutual-row"
          disabled={!targetUserId}
          onclick={() => openFullProfile('mutual_friends')}
        >
          <span>{mutualFriendsCount} Ortak Arkadaş</span>
          <Icon name="arrow-right" size={13} />
        </button>
      </div>
    </div>

    {#if livePair.game || livePair.music}
      <div class="veil-dmp-activity-stack">
        {#if livePair.game}
          <div class="veil-dmp-activity-card">
            <div class="veil-dmp-act-art">
              <ActivityCover
                url={liveGameArt}
                name={livePair.game.name}
                kind="game"
              />
            </div>
            <div class="veil-dmp-act-body">
              <div class="veil-dmp-act-kicker">
                <span class="veil-dmp-act-dot"></span>
                OYNUYOR
              </div>
              <div class="veil-dmp-act-name" title={livePair.game.name}>{livePair.game.name}</div>
              {#if livePair.game.detail}
                <div class="veil-dmp-act-detail" title={livePair.game.detail}>{livePair.game.detail}</div>
              {/if}
              <div class="veil-dmp-act-elapsed">
                <Icon name="clock" size={11} />
                <span>{formatActivityElapsedLong(livePair.game.startedAt, 'playing', $clockSeconds)}</span>
              </div>
            </div>
          </div>
        {/if}

        {#if livePair.music}
          <div class="veil-dmp-activity-card listening">
            <div class="veil-dmp-act-art">
              <ActivityCover
                url={liveMusicArt}
                name={livePair.music.name}
                kind="music"
              />
            </div>
            <div class="veil-dmp-act-body">
              <div class="veil-dmp-act-kicker">
                <span class="veil-dmp-act-dot"></span>
                DİNLİYOR
              </div>
              <div class="veil-dmp-act-name" title={livePair.music.name}>{livePair.music.name}</div>
              {#if livePair.music.detail}
                <div class="veil-dmp-act-detail" title={livePair.music.detail}>{livePair.music.detail}</div>
              {/if}
              <div class="veil-dmp-act-elapsed">
                <Icon name="clock" size={11} />
                <span>{formatActivityElapsedLong(livePair.music.startedAt, 'listening', $clockSeconds)}</span>
              </div>
            </div>
          </div>
        {/if}
      </div>
    {/if}

    {#if hasActivityContent(shownActivitySummary)}
      <div class="veil-dmp-showcase-wrap">
        <ProfileActivityShowcase summary={shownActivitySummary} />
      </div>
    {/if}
  </div>

  <!-- Footer CTA -->
  <div class="veil-dmp-footer">
    <button
      type="button"
      class="veil-dmp-full-btn"
      disabled={!targetUserId}
      onclick={() => openFullProfile('overview')}
    >
      Profilin Tamamını Görüntüle
    </button>
  </div>
</aside>

<style>
  .veil-dm-profile-sidebar {
    grid-area: members;
    width: 330px;
    height: 100%;
    min-height: 0;
    background: var(--veil-bg-elevated);
    border-left: 1px solid var(--veil-border-subtle);
    display: flex;
    flex-direction: column;
    overflow: hidden;
  }

  .veil-dmp-scroll {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    padding-bottom: 16px;
  }

  .veil-dmp-banner {
    width: 100%;
    height: auto;
    aspect-ratio: 12 / 5;
    position: relative;
    overflow: hidden;
    flex-shrink: 0;
    /* Circular cutout centered on the 80px avatar (left: 16px + 40px = 56px, bottom: 0)
       with a 5px breathing gap so the sidebar background/gradient shows cleanly around
       the avatar without an opaque dark halo. */
    -webkit-mask-image: radial-gradient(circle 45px at 56px 100%, transparent 98.5%, #000 100%);
    mask-image: radial-gradient(circle 45px at 56px 100%, transparent 98.5%, #000 100%);
  }

  .veil-dmp-banner :global(.veil-dmp-banner-img) {
    width: 100%;
    height: 100%;
    min-height: 0;
    display: block;
  }

  .veil-dmp-banner :global(.veil-dmp-banner-img img) {
    width: 100%;
    height: 100%;
    object-fit: cover;
    object-position: center center;
    display: block;
  }

  .veil-dmp-avatar-row {
    padding: 0 16px;
    margin-top: -40px;
    position: relative;
    z-index: 2;
    display: flex;
    align-items: flex-end;
  }

  .veil-dmp-avatar-ring {
    width: 80px;
    height: 80px;
    border-radius: 50%;
    background: transparent;
    padding: 0;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    box-shadow: 0 2px 10px rgba(0, 0, 0, 0.24);
  }

  .veil-dmp-avatar-ring :global(.veil-avatar-2xl) {
    width: 80px;
    height: 80px;
  }

  .veil-dmp-avatar-ring :global(.veil-avatar-2xl .veil-presence) {
    width: 20px;
    height: 20px;
    border-width: 3px;
    border-color: var(--dmp-surface-tone, var(--veil-bg-elevated));
    bottom: 0;
    right: 0;
    box-shadow: 0 1px 4px rgba(0, 0, 0, 0.35);
  }

  .veil-dmp-identity {
    padding: 10px 16px 12px;
  }

  .veil-dmp-name-row {
    display: flex;
    align-items: center;
    gap: 6px;
    flex-wrap: wrap;
  }

  .veil-dmp-name {
    margin: 0;
    font-size: 18px;
    font-weight: 700;
    color: var(--veil-text-primary);
    line-height: 1.25;
    word-break: break-word;
  }

  .veil-dmp-handle {
    font-size: 13px;
    font-weight: 500;
    color: var(--veil-text-secondary);
    margin-top: 2px;
  }

  .veil-dmp-status {
    margin-top: 8px;
    font-size: 12.5px;
    color: var(--veil-text-secondary);
    line-height: 1.4;
    word-break: break-word;
  }

  .veil-dmp-card {
    margin: 0 16px;
    padding: 12px;
    background: var(--veil-bg-surface);
    border: 1px solid var(--veil-border);
    border-radius: 10px;
    display: flex;
    flex-direction: column;
    gap: 10px;
  }

  .veil-dmp-section {
    display: flex;
    flex-direction: column;
    gap: 4px;
  }

  .veil-dmp-label {
    font-size: 10.5px;
    font-weight: 700;
    letter-spacing: 0.04em;
    color: var(--veil-text-muted);
  }

  .veil-dmp-bio {
    margin: 0;
    font-size: 13px;
    color: var(--veil-text-primary);
    line-height: 1.45;
    white-space: pre-wrap;
    word-break: break-word;
  }

  .veil-dmp-meta-value {
    font-size: 13px;
    color: var(--veil-text-primary);
    font-weight: 500;
  }

  .veil-dmp-divider {
    height: 1px;
    background: var(--veil-border-subtle);
  }

  .veil-dmp-mutuals {
    display: flex;
    flex-direction: column;
    gap: 2px;
  }

  .veil-dmp-mutual-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    width: 100%;
    padding: 6px 4px;
    border-radius: 6px;
    background: transparent;
    border: none;
    color: var(--veil-text-secondary);
    font-size: 13px;
    font-weight: 500;
    cursor: pointer;
    text-align: left;
    transition: background var(--t-fast), color var(--t-fast);
  }

  .veil-dmp-mutual-row:hover:not(:disabled) {
    background: var(--veil-bg-overlay);
    color: var(--veil-text-primary);
  }

  .veil-dmp-mutual-row:disabled {
    opacity: 0.5;
    cursor: default;
  }

  .veil-dmp-footer {
    padding: 12px 16px;
    border-top: 1px solid var(--veil-border-subtle);
    background: var(--veil-bg-elevated);
    flex-shrink: 0;
  }

  .veil-dmp-full-btn {
    width: 100%;
    height: 36px;
    display: flex;
    align-items: center;
    justify-content: center;
    border: 1px solid var(--veil-border-subtle);
    border-radius: 8px;
    background: var(--veil-bg-surface);
    color: var(--veil-text-primary);
    font-size: 13px;
    font-weight: 500;
    cursor: pointer;
    transition: background var(--t-fast), color var(--t-fast);
  }

  .veil-dmp-full-btn:hover:not(:disabled) {
    background: var(--veil-bg-overlay);
    color: var(--veil-text-primary);
  }

  .veil-dmp-activity-stack {
    margin: 12px 16px 0;
    display: flex;
    flex-direction: column;
    gap: 8px;
  }

  .veil-dmp-activity-card {
    margin: 0;
    padding: 10px 12px;
    background: var(--veil-bg-surface);
    border: 1px solid var(--veil-border);
    border-radius: 10px;
    display: flex;
    align-items: center;
    gap: 10px;
  }

  .veil-dmp-act-art {
    width: 50px;
    height: 50px;
    flex-shrink: 0;
    border-radius: 8px;
    overflow: hidden;
  }

  .veil-dmp-act-art :global(.activity-cover) {
    width: 100%;
    height: 100%;
    aspect-ratio: 1 / 1;
    border-radius: 8px;
  }

  .veil-dmp-act-body {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 2px;
  }

  .veil-dmp-act-kicker {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    font-size: 9.5px;
    font-weight: 800;
    letter-spacing: 0.06em;
    color: #10b981;
  }

  .veil-dmp-activity-card.listening .veil-dmp-act-kicker {
    color: #0ea5e9;
  }

  .veil-dmp-act-dot {
    width: 6px;
    height: 6px;
    border-radius: 999px;
    background: currentColor;
  }

  .veil-dmp-act-name {
    font-size: 13px;
    font-weight: 700;
    color: var(--veil-text-primary);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .veil-dmp-act-detail,
  .veil-dmp-act-elapsed {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    font-size: 11px;
    color: var(--veil-text-secondary);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
    font-variant-numeric: tabular-nums;
  }

  .veil-dmp-showcase-wrap {
    margin: 12px 16px 0;
    padding: 10px 12px;
    background: var(--veil-bg-surface);
    border: 1px solid var(--veil-border);
    border-radius: 10px;
    color: var(--veil-text-primary);
  }

  .veil-dmp-showcase-wrap :global(.activity-showcase) {
    margin-top: 0;
  }

  .veil-dm-profile-sidebar.has-gradient .veil-dmp-activity-card,
  .veil-dm-profile-sidebar.has-gradient .veil-dmp-showcase-wrap {
    background: rgba(12, 16, 24, 0.56);
    border-color: rgba(255, 255, 255, 0.14);
    backdrop-filter: blur(10px);
    color: #e4e4e7;
  }

  .veil-dm-profile-sidebar.has-gradient .veil-dmp-act-name {
    color: #f8fafc;
  }

  .veil-dm-profile-sidebar.has-gradient .veil-dmp-act-detail,
  .veil-dm-profile-sidebar.has-gradient .veil-dmp-act-elapsed {
    color: rgba(241, 245, 249, 0.82);
  }

  .veil-dm-profile-sidebar.tone-light .veil-dmp-activity-card,
  .veil-dm-profile-sidebar.tone-light .veil-dmp-showcase-wrap {
    background: rgba(255, 255, 255, 0.62);
    border-color: rgba(17, 24, 39, 0.14);
    color: #111827;
  }

  .veil-dm-profile-sidebar.tone-light .veil-dmp-act-name {
    color: #111827;
  }

  .veil-dm-profile-sidebar.tone-light .veil-dmp-act-detail,
  .veil-dm-profile-sidebar.tone-light .veil-dmp-act-elapsed {
    color: #374151;
  }

  .veil-dm-profile-sidebar.tone-light .veil-dmp-act-kicker {
    color: #047857;
  }

  .veil-dm-profile-sidebar.tone-light .veil-dmp-activity-card.listening .veil-dmp-act-kicker {
    color: #0369a1;
  }

  .veil-dmp-full-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .veil-dm-profile-sidebar.has-gradient {
    color: #e4e4e7;
  }
  .veil-dm-profile-sidebar.has-gradient .veil-dmp-avatar-ring {
    background: transparent;
    box-shadow: 0 3px 12px rgba(0, 0, 0, 0.32);
  }
  .veil-dm-profile-sidebar.has-gradient .veil-dmp-name {
    color: #f8fafc;
  }
  .veil-dm-profile-sidebar.has-gradient .veil-dmp-handle,
  .veil-dm-profile-sidebar.has-gradient .veil-dmp-status {
    color: rgba(241, 245, 249, 0.82);
  }
  .veil-dm-profile-sidebar.has-gradient .veil-dmp-card {
    background: rgba(12, 16, 24, 0.56);
    border-color: rgba(255, 255, 255, 0.14);
    backdrop-filter: blur(10px);
  }
  .veil-dm-profile-sidebar.has-gradient .veil-dmp-footer {
    background: rgba(10, 13, 20, 0.42);
    border-top-color: rgba(255, 255, 255, 0.14);
  }
  .veil-dm-profile-sidebar.has-gradient .veil-dmp-full-btn {
    background: rgba(255, 255, 255, 0.08);
    border-color: rgba(255, 255, 255, 0.16);
    color: #f3f4f6;
  }
  .veil-dm-profile-sidebar.has-gradient .veil-dmp-full-btn:hover:not(:disabled) {
    background: rgba(255, 255, 255, 0.15);
    color: #ffffff;
  }

  .veil-dm-profile-sidebar.tone-light {
    color: #111827;
    border-left-color: rgba(17, 24, 39, 0.14);
  }
  .veil-dm-profile-sidebar.tone-light .veil-dmp-avatar-ring {
    background: transparent;
    box-shadow: 0 2px 10px rgba(15, 23, 42, 0.16);
  }
  .veil-dm-profile-sidebar.tone-light .veil-dmp-avatar-ring :global(.veil-avatar-2xl .veil-presence) {
    box-shadow: 0 1px 3px rgba(15, 23, 42, 0.22);
  }
  .veil-dm-profile-sidebar.tone-light .veil-dmp-name,
  .veil-dm-profile-sidebar.tone-light .veil-dmp-bio,
  .veil-dm-profile-sidebar.tone-light .veil-dmp-meta-value {
    color: #111827;
  }
  .veil-dm-profile-sidebar.tone-light .veil-dmp-handle,
  .veil-dm-profile-sidebar.tone-light .veil-dmp-status,
  .veil-dm-profile-sidebar.tone-light .veil-dmp-label,
  .veil-dm-profile-sidebar.tone-light .veil-dmp-mutual-row {
    color: #374151;
  }
  .veil-dm-profile-sidebar.tone-light .veil-dmp-card {
    background: rgba(255, 255, 255, 0.62);
    border-color: rgba(17, 24, 39, 0.14);
  }
  .veil-dm-profile-sidebar.tone-light .veil-dmp-divider {
    background: rgba(17, 24, 39, 0.12);
  }
  .veil-dm-profile-sidebar.tone-light .veil-dmp-mutual-row:hover:not(:disabled) {
    background: rgba(17, 24, 39, 0.09);
    color: #111827;
  }
  .veil-dm-profile-sidebar.tone-light .veil-dmp-footer {
    background: rgba(255, 255, 255, 0.46);
    border-top-color: rgba(17, 24, 39, 0.12);
  }
  .veil-dm-profile-sidebar.tone-light .veil-dmp-full-btn {
    background: rgba(17, 24, 39, 0.07);
    border-color: rgba(17, 24, 39, 0.16);
    color: #111827;
  }
  .veil-dm-profile-sidebar.tone-light .veil-dmp-full-btn:hover:not(:disabled) {
    background: rgba(17, 24, 39, 0.14);
    color: #111827;
  }
</style>
