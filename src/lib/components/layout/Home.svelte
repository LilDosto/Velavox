<script lang="ts">
  /**
   * Home — Discord-style main surface:
   * - 'friends' (default): unified Friends bar & list with instant 1:1 DM & calling
   * - 'discover': Community discovery, user's communities, and invite redemption
   */
  import { onMount, onDestroy } from 'svelte';
  import { listen } from '@tauri-apps/api/event';
  import { friendsStore } from '$lib/stores/friends';
  import { spaceStore } from '$lib/stores/spaces';
  import { uiStore } from '$lib/stores/ui';
  import { toastStore, unreadNotificationCount } from '$lib/stores/notifications';
  import { humanizeError } from '$lib/utils/humanizeError';
  import NotificationCenter from '../ui/NotificationCenter.svelte';
  import { spaceApi, type SpaceInfo } from '$lib/api/tauri';
  import Avatar from '../ui/Avatar.svelte';
  import BannerImage from '../ui/BannerImage.svelte';
  import Icon from '../ui/Icon.svelte';
  import FriendList from '../social/FriendList.svelte';

  let notifOpen = $state(false);

  const spaces = $derived($spaceStore);
  const homeView = $derived(spaces.homeView);

  import { parseInviteInput } from '$lib/utils/invite';
  let inviteCode = $state('');
  let redeeming = $state(false);

  // Açık Toplulukları Keşfet
  let discoverSearch = $state('');
  let discoverSpaces = $state<SpaceInfo[]>([]);
  let searchingPublic = $state(false);
  let joiningSpaceId = $state<string | null>(null);

  const unlistens: Array<() => void> = [];
  let destroyed = false;
  let searchDebounce: ReturnType<typeof setTimeout> | null = null;

  function trackUnlisten(promise: Promise<() => void>) {
    promise
      .then((u) => {
        if (destroyed) {
          try { u(); } catch { /* best effort */ }
        } else {
          unlistens.push(u);
        }
      })
      .catch(() => {});
  }

  onMount(() => {
    void friendsStore.load();
    void spaceStore.loadSpaces();
    void spaceStore.loadDms();
    void searchPublicSpaces();

    trackUnlisten(listen('spaces:changed', () => {
      if (destroyed) return;
      void searchPublicSpaces();
      void spaceStore.loadSpaces();
    }));

    trackUnlisten(listen('space:deleted', () => {
      if (destroyed) return;
      void searchPublicSpaces();
      void spaceStore.loadSpaces();
    }));

    trackUnlisten(listen('channels:changed', () => {
      if (destroyed) return;
      void spaceStore.loadDms();
    }));
  });

  onDestroy(() => {
    destroyed = true;
    for (const u of unlistens) {
      try { u(); } catch { /* best effort */ }
    }
    unlistens.length = 0;
    if (searchDebounce) {
      clearTimeout(searchDebounce);
      searchDebounce = null;
    }
  });

  async function searchPublicSpaces() {
    if (destroyed) return;
    searchingPublic = true;
    try {
      const results = await spaceApi.searchPublic(discoverSearch.trim() || undefined);
      if (!destroyed) discoverSpaces = results;
    } catch {
      // ignore
    } finally {
      if (!destroyed) searchingPublic = false;
    }
  }

  function debouncedSearch() {
    if (searchDebounce) clearTimeout(searchDebounce);
    searchDebounce = setTimeout(() => {
      void searchPublicSpaces();
    }, 350);
  }

  async function joinPublicSpace(sp: SpaceInfo) {
    if (joiningSpaceId) return;
    joiningSpaceId = sp.id;
    try {
      const space = await spaceStore.joinPublic(sp.customLink || sp.id);
      toastStore.success(`Topluluğa katıldın: ${space.name}`);
      void uiStore.navigateSpace(space.id);
    } catch (err) {
      toastStore.error(humanizeError(err, 'Topluluğa katılınamadı.'));
    } finally {
      joiningSpaceId = null;
    }
  }

  async function redeemInvite() {
    const raw = parseInviteInput(inviteCode);
    if (!raw) { toastStore.error('Geçersiz davet bağlantısı veya kodu.'); return; }
    if (!raw || redeeming) return;
    redeeming = true;
    try {
      let code = raw;
      if (raw.includes('code=')) {
        code = new URLSearchParams(raw.split('?')[1] ?? '').get('code') ?? raw;
      } else {
        const cleaned = raw
          .replace(/^https?:\/\//i, '')
          .replace(/^veilanon:\/\//i, '')
          .replace(/^(?:www\.)?veilanon\.(?:com|com\.tr|online|info)\//i, '');
        const segs = cleaned.split('/').filter(Boolean);
        if (segs.length > 1 && ['invite', 'join', 'c', 'server', 'space'].includes(segs[0].toLowerCase())) {
          code = segs[1].split(/[?#]/)[0];
        } else if (segs.length === 1) {
          code = segs[0].split(/[?#]/)[0];
        }
      }
      code = code.trim().replace(/^@/, '');
      const space = await spaceStore.redeem(code);
      toastStore.success(`Topluluğa katıldın: ${space.name}`);
      inviteCode = '';
      void uiStore.navigateSpace(space.id);
    } catch {
      toastStore.error('Davet kodu veya bağlantısı geçersiz ya da süresi dolmuş.');
    } finally {
      redeeming = false;
    }
  }
</script>

<div class="veil-home">
  {#if homeView === 'friends'}
    <FriendList
      onOpenDiscover={() => spaceStore.setHomeView('discover')}
      {notifOpen}
      onToggleNotif={() => (notifOpen = !notifOpen)}
    />
  {:else}
    <!-- Discord-style Discover top bar (matches --header-height) -->
    <header class="veil-discover-header">
      <div class="veil-discover-header-left">
        <span class="veil-discover-header-icon" aria-hidden="true">
          <Icon name="compass" size={18} />
        </span>
        <h2 class="veil-discover-header-title">Toplulukları Keşfet</h2>
        <div class="veil-discover-sep" aria-hidden="true"></div>
        <button
          type="button"
          class="veil-discover-back-btn"
          onclick={() => spaceStore.setHomeView('friends')}
        >
          <Icon name="users" size={14} />
          <span>Arkadaşlar</span>
        </button>
      </div>

      <div class="veil-discover-header-right">
        <button
          type="button"
          class="veil-create-btn"
          onclick={() => uiStore.openModal('create-space')}
        >
          <Icon name="plus" size={14} />
          <span>Topluluk Oluştur</span>
        </button>
        <button
          type="button"
          class="veil-home-notif-btn"
          title="Bildirimler"
          aria-label="Bildirimler"
          aria-expanded={notifOpen}
          onclick={() => (notifOpen = !notifOpen)}
        >
          <Icon name="bell" size={16} />
          {#if $unreadNotificationCount > 0}
            <span class="veil-home-notif-badge">
              {$unreadNotificationCount > 99 ? '99+' : $unreadNotificationCount}
            </span>
          {/if}
        </button>
      </div>
    </header>

    <div class="veil-discover-scroll">
      <div class="veil-discover-inner">
        <!-- Invite Join Strip -->
        <section class="veil-discover-card" aria-label="Davet kodu ile katıl">
          <div class="veil-discover-card-head">
            <h3>Davet Linki veya Kodu ile Katıl</h3>
            <p>Bir arkadaşının paylaştığı sunucu davet bağlantısını veya kodunu yapıştırarak anında katıl.</p>
          </div>
          <div class="veil-invite-row">
            <input
              class="veil-invite-input"
              bind:value={inviteCode}
              placeholder="ttmadethat.shop/join/… veya davet kodu"
              aria-label="Davet linki veya kodu"
              maxlength={120}
              autocomplete="off"
              onkeydown={(e) => { if (e.key === 'Enter') void redeemInvite(); }}
            />
            <button
              type="button"
              class="veil-join-btn"
              onclick={() => void redeemInvite()}
              disabled={!inviteCode.trim() || redeeming}
            >
              {redeeming ? 'Katılıyor…' : 'Sunucuya Katıl'}
            </button>
          </div>
        </section>

        <!-- User's Spaces -->
        {#if spaces.spaces.length > 0}
          <section class="veil-discover-section" aria-label="Toplulukların">
            <div class="veil-discover-section-head">
              <h3>Toplulukların ({spaces.spaces.length})</h3>
            </div>
            <div class="veil-my-spaces-grid">
              {#each spaces.spaces as space (space.id)}
                <button
                  type="button"
                  class="veil-space-row"
                  onclick={() => void uiStore.navigateSpace(space.id)}
                >
                  <span class="veil-space-row-icon" aria-hidden="true">
                    <Avatar name={space.name} hash={space.iconHash} size="md" />
                  </span>
                  <span class="veil-space-row-info">
                    <span class="veil-space-row-name">{space.name}</span>
                    <span class="veil-space-row-meta">
                      {space.memberCount} üye{space.isOwner ? ' · Sahip' : ''}
                    </span>
                  </span>
                  <Icon name="arrow-right" size={14} />
                </button>
              {/each}
            </div>
          </section>
        {/if}

        <!-- Public Communities -->
        <section class="veil-discover-section" aria-label="Açık topluluklar">
          <div class="veil-discover-section-head">
            <div class="veil-discover-section-title">
              <Icon name="compass" size={16} />
              <h3>Açık Topluluklar</h3>
            </div>
            <div class="veil-discover-search-box">
              <Icon name="search" size={14} />
              <input
                type="search"
                class="veil-discover-search-input"
                placeholder="Topluluk ara…"
                bind:value={discoverSearch}
                oninput={debouncedSearch}
              />
            </div>
          </div>

          {#if searchingPublic}
            <div class="veil-home-loading">
              <div class="veil-spinner"></div>
              <span>Açık topluluklar taranıyor…</span>
            </div>
          {:else if discoverSpaces.length === 0}
            <div class="veil-home-empty">
              <div class="veil-home-empty-icon"><Icon name="compass" size={38} /></div>
              <p>Açık topluluk bulunamadı</p>
              <span>Topluluk ayarlarından kendi topluluğunu herkese açık hale getirebilirsin.</span>
            </div>
          {:else}
            <div class="veil-communities-grid">
              {#each discoverSpaces as sp (sp.id)}
                {@const isJoined = spaces.spaces.some(s => s.id === sp.id)}
                <div class="veil-community-card">
                  <div class="veil-community-card-banner">
                    {#if sp.bannerHash}
                      <BannerImage hash={sp.bannerHash} alt="" class="veil-community-banner-img" />
                    {/if}
                  </div>

                  <div class="veil-community-card-body">
                    <div class="veil-community-card-top">
                      <div class="veil-community-card-avatar-wrap">
                        <Avatar name={sp.name} hash={sp.iconHash} size="2xl" />
                      </div>
                      <div class="veil-community-card-info">
                        <span class="veil-community-name">{sp.name}</span>
                        <span class="veil-community-members">
                          • {sp.memberCount || 1} üye
                        </span>
                      </div>
                      {#if isJoined}
                        <button
                          type="button"
                          class="veil-card-btn"
                          onclick={() => void uiStore.navigateSpace(sp.id)}
                        >
                          <Icon name="check" size={13} />
                          <span>Görüntüle</span>
                        </button>
                      {:else}
                        <button
                          type="button"
                          class="veil-card-btn"
                          onclick={() => void joinPublicSpace(sp)}
                          disabled={joiningSpaceId === sp.id}
                        >
                          {joiningSpaceId === sp.id ? 'Katılıyor…' : 'Katıl'}
                        </button>
                      {/if}
                    </div>

                    <p class="veil-community-desc">
                      {sp.description || 'Bu topluluk gizlilik odaklı sohbet ve paylaşımlar için açılmıştır.'}
                    </p>

                    {#if sp.customLink}
                      <div class="veil-community-card-footer">
                        <span class="veil-community-link-tag">/{sp.customLink}</span>
                      </div>
                    {/if}
                  </div>
                </div>
              {/each}
            </div>
          {/if}
        </section>
      </div>
    </div>
  {/if}

  <NotificationCenter open={notifOpen} onClose={() => (notifOpen = false)} />
</div>

<style>
  .veil-home {
    flex: 1;
    min-width: 0;
    min-height: 0;
    height: 100%;
    display: flex;
    flex-direction: column;
    background: var(--veil-bg-base);
    overflow: hidden;
  }

  /* ---------- 48px discover top bar ---------- */
  .veil-discover-header {
    height: 48px;
    min-height: 48px;
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 0 16px;
    border-bottom: 1px solid var(--veil-border-subtle);
    background: var(--veil-bg-base);
    flex-shrink: 0;
    gap: 12px;
  }
  .veil-discover-header-left {
    display: flex;
    align-items: center;
    gap: 8px;
    min-width: 0;
  }
  .veil-discover-header-icon {
    display: inline-flex;
    align-items: center;
    color: var(--veil-text-secondary);
  }
  .veil-discover-header-title {
    font-size: 15px;
    font-weight: 600;
    color: var(--veil-text-primary);
    margin: 0;
    white-space: nowrap;
  }
  .veil-discover-sep {
    width: 1px;
    height: 18px;
    background: var(--veil-border);
    margin: 0 4px;
  }
  .veil-discover-back-btn {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    padding: 5px 10px;
    border-radius: 6px;
    border: none;
    background: transparent;
    font-size: 13px;
    font-weight: 500;
    color: var(--veil-text-secondary);
    cursor: pointer;
    transition: background 0.12s ease, color 0.12s ease;
  }
  .veil-discover-back-btn:hover {
    background: var(--veil-bg-surface);
    color: var(--veil-text-primary);
  }
  .veil-discover-header-right {
    display: flex;
    align-items: center;
    gap: 8px;
  }

  .veil-create-btn {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    background: var(--veil-brand);
    color: var(--veil-brand-foreground);
    border: none;
    border-radius: 6px;
    padding: 6px 12px;
    font-size: 12px;
    font-weight: 700;
    cursor: pointer;
    white-space: nowrap;
    transition: background 0.12s ease;
  }
  .veil-create-btn:hover {
    background: var(--veil-brand-hover);
  }

  .veil-home-notif-btn {
    position: relative;
    width: 32px;
    height: 32px;
    border-radius: 6px;
    background: transparent;
    border: none;
    color: var(--veil-text-secondary);
    display: inline-flex;
    align-items: center;
    justify-content: center;
    cursor: pointer;
    transition: background 0.12s ease, color 0.12s ease;
  }
  .veil-home-notif-btn:hover {
    background: var(--veil-bg-raised);
    color: var(--veil-text-primary);
  }
  .veil-home-notif-badge {
    position: absolute;
    top: 1px;
    right: 1px;
    min-width: 15px;
    height: 15px;
    padding: 0 4px;
    border-radius: 8px;
    background: var(--veil-brand);
    color: var(--veil-brand-foreground);
    font-size: 10px;
    font-weight: 700;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    border: 2px solid var(--veil-bg-base);
  }

  /* ---------- scroll area ---------- */
  .veil-discover-scroll {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    padding: 20px 24px;
  }
  .veil-discover-inner {
    display: flex;
    flex-direction: column;
    gap: 24px;
    max-width: 1080px;
    width: 100%;
    margin: 0 auto;
  }

  /* ---------- invite card ---------- */
  .veil-discover-card {
    background: var(--veil-bg-elevated);
    border: 1px solid var(--veil-border);
    border-radius: 12px;
    padding: 20px;
    display: flex;
    flex-direction: column;
    gap: 12px;
  }
  .veil-discover-card-head h3 {
    font-size: 14px;
    font-weight: 600;
    color: var(--veil-text-primary);
    margin: 0 0 4px;
  }
  .veil-discover-card-head p {
    font-size: 13px;
    color: var(--veil-text-secondary);
    margin: 0;
  }
  .veil-invite-row {
    display: flex;
    gap: 8px;
    align-items: center;
  }
  .veil-invite-input {
    flex: 1;
    min-width: 0;
    height: 40px;
    background: var(--veil-bg-base);
    border: 1px solid var(--veil-border-subtle);
    border-radius: 8px;
    padding: 0 12px;
    color: var(--veil-text-primary);
    font-size: 13px;
    font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
    outline: none;
    transition: border-color 0.12s ease;
  }
  .veil-invite-input::placeholder {
    color: var(--veil-text-muted);
    font-family: inherit;
  }
  .veil-invite-input:focus {
    border-color: var(--veil-brand);
  }
  .veil-join-btn {
    height: 40px;
    padding: 0 16px;
    background: var(--veil-brand);
    color: var(--veil-brand-foreground);
    border: none;
    border-radius: 8px;
    font-size: 13px;
    font-weight: 700;
    cursor: pointer;
    white-space: nowrap;
    transition: background 0.12s ease;
  }
  .veil-join-btn:hover:not(:disabled) {
    background: var(--veil-brand-hover);
  }
  .veil-join-btn:disabled {
    background: var(--veil-brand-subtle);
    color: var(--veil-text-muted);
    cursor: not-allowed;
  }

  /* ---------- sections ---------- */
  .veil-discover-section {
    display: flex;
    flex-direction: column;
    gap: 12px;
  }
  .veil-discover-section-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    flex-wrap: wrap;
  }
  .veil-discover-section-title {
    display: inline-flex;
    align-items: center;
    gap: 8px;
    color: var(--veil-text-secondary);
  }
  .veil-discover-section-head h3 {
    font-size: 11px;
    font-weight: 600;
    text-transform: uppercase;
    letter-spacing: 0.08em;
    color: var(--veil-text-secondary);
    margin: 0;
  }
  .veil-discover-search-box {
    display: flex;
    align-items: center;
    gap: 8px;
    background: var(--veil-bg-base);
    border: 1px solid var(--veil-border-subtle);
    border-radius: 8px;
    height: 34px;
    padding: 0 10px;
    color: var(--veil-text-muted);
    min-width: 240px;
    transition: border-color 0.12s ease;
  }
  .veil-discover-search-box:focus-within {
    border-color: var(--veil-brand);
  }
  .veil-discover-search-input {
    flex: 1;
    min-width: 0;
    background: transparent;
    border: none;
    outline: none;
    color: var(--veil-text-primary);
    font-size: 13px;
  }
  .veil-discover-search-input::placeholder {
    color: var(--veil-text-muted);
  }

  /* ---------- user's communities ---------- */
  .veil-my-spaces-grid {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(230px, 1fr));
    gap: 8px;
  }
  .veil-space-row {
    display: flex;
    align-items: center;
    gap: 12px;
    padding: 8px 12px;
    background: var(--veil-bg-elevated);
    border: 1px solid var(--veil-border);
    border-radius: 8px;
    cursor: pointer;
    color: var(--veil-text-secondary);
    transition: background 0.12s ease, border-color 0.12s ease, color 0.12s ease;
    text-align: left;
  }
  .veil-space-row:hover {
    background: var(--veil-bg-overlay);
    border-color: var(--veil-border);
    color: var(--veil-text-primary);
  }
  .veil-space-row-icon {
    flex-shrink: 0;
    display: inline-flex;
  }
  .veil-space-row-info {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
  }
  .veil-space-row-name {
    font-size: 13px;
    font-weight: 600;
    color: var(--veil-text-primary);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .veil-space-row-meta {
    font-size: 11px;
    color: var(--veil-text-secondary);
  }

  /* ---------- public community cards ---------- */
  .veil-communities-grid {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(260px, 1fr));
    gap: 16px;
  }
  .veil-community-card {
    background: var(--veil-bg-elevated);
    border: 1px solid var(--veil-border);
    border-radius: 12px;
    display: flex;
    flex-direction: column;
    transition: border-color 0.12s ease;
  }
  .veil-community-card:hover {
    border-color: var(--veil-brand-border);
  }
  .veil-community-card-banner {
    position: relative;
    z-index: var(--z-base);
    isolation: isolate;
    width: 100%;
    height: 104px;
    min-height: 104px;
    overflow: hidden;
    border-radius: 11px 11px 0 0;
    background: linear-gradient(180deg, var(--veil-bg-overlay) 0%, var(--veil-bg-elevated) 100%);
    flex-shrink: 0;
  }
  :global(.veil-community-banner-img) {
    width: 100%;
    height: 100%;
    object-fit: cover;
    display: block;
  }
  .veil-community-card-body {
    padding: 8px 12px 12px;
    display: flex;
    flex-direction: column;
    gap: 8px;
    flex: 1;
    min-width: 0;
  }
  .veil-community-card-top {
    display: flex;
    align-items: flex-start;
    gap: 12px;
    min-width: 0;
  }
  .veil-community-card-avatar-wrap {
    position: relative;
    z-index: var(--z-sidebar);
    width: 56px;
    height: 56px;
    flex-shrink: 0;
    margin-top: -32px;
    border: 4px solid var(--veil-bg-elevated);
    border-radius: 50%;
    background: var(--veil-bg-elevated);
    overflow: hidden;
  }
  :global(.veil-community-card-avatar-wrap .veil-avatar) {
    width: 100%;
    height: 100%;
    border-radius: 50%;
    font-size: 18px;
  }
  .veil-community-card-info {
    display: flex;
    flex-direction: column;
    min-width: 0;
    gap: 2px;
    flex: 1;
    padding-top: 6px;
  }
  .veil-community-name {
    position: relative;
    z-index: var(--z-base);
    display: block;
    min-width: 0;
    font-size: 14px;
    font-weight: 600;
    color: var(--veil-text-primary);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .veil-community-members {
    display: inline-flex;
    align-items: center;
    font-size: 12px;
    color: var(--veil-text-secondary);
  }
  .veil-card-btn {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    background: var(--veil-bg-raised);
    color: var(--veil-text-primary);
    border: 1px solid var(--veil-border-subtle);
    border-radius: 6px;
    padding: 5px 10px;
    font-size: 12px;
    font-weight: 600;
    cursor: pointer;
    white-space: nowrap;
    flex-shrink: 0;
    margin-bottom: 2px;
    transition: background 0.12s ease;
  }
  .veil-card-btn:hover:not(:disabled) {
    background: var(--veil-bg-overlay);
  }
  .veil-card-btn:disabled {
    opacity: 0.6;
    cursor: default;
  }
  .veil-community-desc {
    font-size: 12px;
    color: var(--veil-text-secondary);
    line-height: 1.5;
    margin: 0;
    display: -webkit-box;
    -webkit-line-clamp: 2;
    line-clamp: 2;
    -webkit-box-orient: vertical;
    overflow: hidden;
    flex: 1;
  }
  .veil-community-card-footer {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    margin-top: auto;
    padding-top: 8px;
  }
  .veil-community-link-tag {
    font-size: 11px;
    font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
    color: var(--veil-text-secondary);
    background: var(--veil-bg-base);
    border: 1px solid var(--veil-border-subtle);
    padding: 2px 7px;
    border-radius: 4px;
    max-width: 160px;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  /* ---------- loading / empty ---------- */
  .veil-home-loading {
    display: flex;
    align-items: center;
    justify-content: center;
    gap: 12px;
    padding: 32px;
    color: var(--veil-text-secondary);
    font-size: 13px;
  }
  .veil-home-empty {
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: 6px;
    padding: 48px 16px;
    text-align: center;
    color: var(--veil-text-secondary);
  }
  .veil-home-empty-icon {
    color: var(--veil-text-muted);
    margin-bottom: 4px;
  }
  .veil-home-empty p {
    font-size: 14px;
    font-weight: 600;
    color: var(--veil-text-primary);
    margin: 0;
  }
  .veil-home-empty span {
    font-size: 12px;
    max-width: 40ch;
    line-height: 1.5;
  }
</style>
