<script lang="ts">
  import { onMount } from 'svelte';
  import { get } from 'svelte/store';
  import { friendsStore, normalizeFriendInput } from '$lib/stores/friends';
  import { spaceStore } from '$lib/stores/spaces';
  import { uiStore } from '$lib/stores/ui';
  import { authStore } from '$lib/stores/auth';
  import { mediaStore } from '$lib/stores/media';
  import { toastStore, unreadNotificationCount } from '$lib/stores/notifications';
  import Avatar from '../ui/Avatar.svelte';
  import Icon from '../ui/Icon.svelte';
  import ContextMenu, { type ContextMenuItem } from '../ui/ContextMenu.svelte';
  import { copyText } from '$lib/utils/clipboard';
  import type { FriendInfo } from '$lib/api/tauri';

  let {
    onOpenDiscover,
    notifOpen = false,
    onToggleNotif,
  }: {
    onOpenDiscover?: () => void;
    notifOpen?: boolean;
    onToggleNotif?: () => void;
  } = $props();

  type FriendTab = 'online' | 'all' | 'pending' | 'blocked' | 'add';
  let activeTab = $state<FriendTab>('online');
  let searchQuery = $state('');
  let newUsername = $state('');
  let adding = $state(false);
  let refreshing = $state(false);
  let busyUserId = $state<string | null>(null);
  let openingDmUserId = $state<string | null>(null);
  let dmOpenSeq = 0;

  let menuOpen = $state(false);
  let menuX = $state(0);
  let menuY = $state(0);
  let menuItems = $state<ContextMenuItem[]>([]);

  const friendsState = $derived($friendsStore);
  const allList = $derived(friendsState.friends);
  const auth = $derived($authStore);
  const media = $derived($mediaStore);

  const onlineFriends = $derived(
    allList.filter(f => f.status === 'friends' && f.onlineStatus !== 'offline' && f.onlineStatus !== 'invisible')
  );
  const acceptedFriends = $derived(
    allList.filter(f => f.status === 'friends')
  );
  const incomingRequests = $derived(
    allList.filter(f => f.status === 'pending_incoming')
  );
  const outgoingRequests = $derived(
    allList.filter(f => f.status === 'pending_outgoing')
  );
  const pendingTotal = $derived(incomingRequests.length + outgoingRequests.length);
  const blockedList = $derived(
    allList.filter(f => f.status === 'blocked')
  );

  const filteredList = $derived.by(() => {
    const q = searchQuery.trim().toLowerCase().replace(/^@/, '');
    let base: FriendInfo[] = [];
    if (activeTab === 'online') base = onlineFriends;
    else if (activeTab === 'all') base = acceptedFriends;
    else if (activeTab === 'blocked') base = blockedList;
    else return [];

    if (!q) return base;
    return base.filter(
      f =>
        f.username.toLowerCase().includes(q) ||
        (f.displayName && f.displayName.toLowerCase().includes(q))
    );
  });

  onMount(() => {
    void friendsStore.load();
  });

  async function refresh() {
    refreshing = true;
    try {
      await friendsStore.load(true);
      const loadErr = get(friendsStore).error;
      if (loadErr) {
        toastStore.error(loadErr);
      } else {
        toastStore.success('Arkadaş listesi güncellendi.');
      }
    } catch {
      toastStore.error('Güncelleme başarısız oldu.');
    } finally {
      refreshing = false;
    }
  }

  function formatErr(err: unknown, fallback: string): string {
    const raw = err instanceof Error ? err.message : String(err ?? '');
    const clean = raw.replace(/^Error:\s*/i, '').trim();
    return clean || fallback;
  }

  async function handleAddFriend() {
    const raw = newUsername.trim();
    const handle = normalizeFriendInput(raw);
    if (!handle || adding) return;
    adding = true;
    try {
      const matched = await friendsStore.add(raw);
      newUsername = '';
      if (matched?.status === 'friends') {
        toastStore.success(`@${matched.username} ile karşılıklı istek eşleşti — artık arkadaşsınız!`);
        activeTab = 'all';
      } else {
        toastStore.success(`@${matched?.username || handle} kullanıcısına arkadaşlık isteği gönderildi!`);
        activeTab = 'pending';
      }
    } catch (err) {
      toastStore.error(formatErr(err, 'İstek gönderilemedi. Kullanıcı adını kontrol edin.'));
    } finally {
      adding = false;
    }
  }

  async function copyMyProfileLink() {
    if (!auth.identity?.username) return;
    await copyText(`https://ttmadethat.shop/u/${auth.identity.username}`);
    toastStore.success('Profil bağlantın kopyalandı.');
  }

  async function acceptRequest(f: FriendInfo) {
    if (busyUserId === f.userId) return;
    busyUserId = f.userId;
    try {
      await friendsStore.accept(f.userId);
      toastStore.success(`${f.displayName || f.username} ile artık arkadaşsınız!`);
    } catch (err) {
      toastStore.error(formatErr(err, 'İstek kabul edilirken bir hata oluştu.'));
    } finally {
      busyUserId = null;
    }
  }

  async function rejectRequest(f: FriendInfo) {
    if (busyUserId === f.userId) return;
    busyUserId = f.userId;
    try {
      await friendsStore.reject(f.userId);
      toastStore.success('Arkadaşlık isteği reddedildi.');
    } catch (err) {
      toastStore.error(formatErr(err, 'İstek reddedilemedi.'));
    } finally {
      busyUserId = null;
    }
  }

  async function cancelRequest(f: FriendInfo) {
    if (busyUserId === f.userId) return;
    busyUserId = f.userId;
    try {
      await friendsStore.cancel(f.userId);
      toastStore.success('Arkadaşlık isteği iptal edildi.');
    } catch (err) {
      toastStore.error(formatErr(err, 'İstek iptal edilemedi.'));
    } finally {
      busyUserId = null;
    }
  }

  async function removeFriend(f: FriendInfo) {
    const ok = await uiStore.confirm(
      `${f.displayName || f.username} kullanıcısını arkadaş listenizden çıkarmak istediğinize emin misiniz?`,
      { title: 'Arkadaşı Çıkar', confirmLabel: 'Çıkar', danger: true }
    );
    if (!ok) return;
    try {
      await friendsStore.remove(f.userId);
      toastStore.success(`${f.displayName || f.username} arkadaş listesinden çıkarıldı.`);
    } catch {
      toastStore.error('Arkadaş listeden çıkarılamadı.');
    }
  }

  async function blockUser(f: FriendInfo) {
    const ok = await uiStore.confirm(
      `${f.displayName || f.username} kullanıcısını engellemek istiyor musunuz? Engellenen kullanıcılar size mesaj veya istek gönderemez.`,
      { title: 'Kullanıcıyı Engelle', confirmLabel: 'Engelle', danger: true }
    );
    if (!ok) return;
    try {
      await friendsStore.block(f.userId);
      toastStore.success('Kullanıcı engellendi.');
    } catch {
      toastStore.error('Kullanıcı engellenemedi.');
    }
  }

  async function unblockUser(f: FriendInfo) {
    try {
      await friendsStore.unblock(f.userId);
      toastStore.success('Engel kaldırıldı.');
    } catch {
      toastStore.error('Engel kaldırılamadı.');
    }
  }

  async function openDm(f: FriendInfo) {
    if (openingDmUserId === f.userId) return;
    const seq = ++dmOpenSeq;
    openingDmUserId = f.userId;
    try {
      const channel = await spaceStore.openDirectMessage(f.userId);
      if (seq !== dmOpenSeq) return;
      uiStore.navigateDm(channel.id);
    } catch (err) {
      if (seq === dmOpenSeq) {
        const msg = formatErr(err, 'Özel sohbet açılamadı.');
        toastStore.error(msg);
      }
    } finally {
      if (seq === dmOpenSeq) {
        openingDmUserId = null;
      }
    }
  }

  async function callFriend(f: FriendInfo, withCamera = false) {
    if (openingDmUserId === f.userId) return;
    const seq = ++dmOpenSeq;
    openingDmUserId = f.userId;
    try {
      const channel = await spaceStore.openDirectMessage(f.userId);
      if (seq !== dmOpenSeq) return;
      uiStore.navigateDm(channel.id);
      await mediaStore.startDirectCall(f.userId, channel.id, { video: withCamera });
    } catch (err) {
      const msg = formatErr(err, 'Arama başlatılamadı.');
      if (!msg.includes('Client initiated disconnect') && !msg.includes('cancelled')) {
        toastStore.error(msg);
      }
    } finally {
      if (seq === dmOpenSeq) {
        openingDmUserId = null;
      }
    }
  }

  function openProfile(f: FriendInfo) {
    uiStore.openModal('user-profile', {
      userId: f.userId,
      username: f.username,
      displayName: f.displayName,
      avatarHash: f.avatarHash,
      onlineStatus: f.onlineStatus,
    });
  }

  function openFriendMenu(e: MouseEvent, f: FriendInfo) {
    e.preventDefault();
    e.stopPropagation();
    const items: ContextMenuItem[] = [
      { label: 'Profili Gör', icon: 'user', onClick: () => openProfile(f) },
    ];

    if (f.status === 'blocked') {
      items.push({
        label: 'Engeli Kaldır',
        icon: 'shield',
        onClick: () => void unblockUser(f),
      });
    } else if (f.status === 'friends') {
      items.push(
        { label: 'Mesaj Gönder', icon: 'chat', onClick: () => void openDm(f) },
        { label: 'Sesli Ara', icon: 'phone', onClick: () => void callFriend(f, false) },
        { label: 'Görüntülü Ara', icon: 'video', onClick: () => void callFriend(f, true) },
        { label: '', separator: true },
        {
          label: 'Profil Bağlantısını Kopyala',
          icon: 'link',
          onClick: async () => {
            await copyText(`https://ttmadethat.shop/u/${f.username}`);
            toastStore.success('Profil bağlantısı kopyalandı.');
          },
        },
        {
          label: 'Kullanıcı Adını Kopyala',
          icon: 'copy',
          onClick: async () => {
            await copyText(`@${f.username}`);
            toastStore.success('Kullanıcı adı kopyalandı.');
          },
        },
        { label: '', separator: true },
        {
          label: 'Arkadaşlıktan Çıkar',
          icon: 'x',
          danger: true,
          onClick: () => void removeFriend(f),
        },
        {
          label: 'Engelle',
          icon: 'x',
          danger: true,
          onClick: () => void blockUser(f),
        },
      );
    } else {
      items.push(
        { label: 'Mesaj Gönder', icon: 'chat', onClick: () => void openDm(f) },
        {
          label: 'Engelle',
          icon: 'x',
          danger: true,
          onClick: () => void blockUser(f),
        },
      );
    }

    menuItems = items;
    menuX = e.clientX;
    menuY = e.clientY;
    menuOpen = true;
  }

  function statusLabel(status: string): string {
    switch (status) {
      case 'online': return 'Çevrimiçi';
      case 'away': return 'Boşta';
      case 'dnd': return 'Rahatsız Etmeyin';
      default: return 'Çevrimdışı';
    }
  }
</script>

<div class="veil-friends-manager">
  <header class="veil-friends-topbar">
    <div class="veil-friends-topbar-left">
      <h2 class="veil-friends-title">Arkadaşlar</h2>
      <div class="veil-friends-separator" aria-hidden="true"></div>

      <nav class="veil-friends-tabs" aria-label="Arkadaş filtreleri">
        <button
          type="button"
          class="veil-subnav-tab"
          class:active={activeTab === 'online'}
          onclick={() => (activeTab = 'online')}
        >
          <span>Çevrimiçi</span>
          {#if onlineFriends.length > 0}
            <span class="veil-tab-count">{onlineFriends.length}</span>
          {/if}
        </button>

        <button
          type="button"
          class="veil-subnav-tab"
          class:active={activeTab === 'all'}
          onclick={() => (activeTab = 'all')}
        >
          <span>Tümü</span>
          {#if acceptedFriends.length > 0}
            <span class="veil-tab-count">{acceptedFriends.length}</span>
          {/if}
        </button>

        <button
          type="button"
          class="veil-subnav-tab"
          class:active={activeTab === 'pending'}
          onclick={() => (activeTab = 'pending')}
        >
          <span>Bekleyen</span>
          {#if pendingTotal > 0}
            <span class="veil-tab-badge" class:has-incoming={incomingRequests.length > 0}>
              {incomingRequests.length > 0 ? incomingRequests.length : pendingTotal}
            </span>
          {/if}
        </button>

        <button
          type="button"
          class="veil-subnav-tab"
          class:active={activeTab === 'blocked'}
          onclick={() => (activeTab = 'blocked')}
        >
          <span>Engellenenler</span>
          {#if blockedList.length > 0}
            <span class="veil-tab-count">{blockedList.length}</span>
          {/if}
        </button>
      </nav>
    </div>

    <div class="veil-friends-topbar-right">
      <button
        type="button"
        class="veil-add-friend-btn"
        class:active={activeTab === 'add'}
        onclick={() => (activeTab = 'add')}
      >
        Arkadaş Ekle
      </button>

      {#if onOpenDiscover}
        <button
          type="button"
          class="veil-topbar-icon"
          title="Toplulukları Keşfet / Davetle Katıl"
          aria-label="Toplulukları Keşfet"
          onclick={onOpenDiscover}
        >
          <Icon name="compass" size={16} />
        </button>
      {/if}
      <button
        type="button"
        class="veil-topbar-icon"
        class:spin={refreshing}
        title="Listeyi Yenile"
        aria-label="Yenile"
        onclick={refresh}
        disabled={refreshing}
      >
        <Icon name="refresh-cw" size={15} />
      </button>
      {#if onToggleNotif}
        <button
          type="button"
          class="veil-topbar-icon veil-friends-notif-btn"
          title="Bildirimler"
          aria-label="Bildirimler"
          aria-expanded={notifOpen}
          onclick={onToggleNotif}
        >
          <Icon name="bell" size={16} />
          {#if $unreadNotificationCount > 0}
            <span class="veil-friends-notif-badge">
              {$unreadNotificationCount > 99 ? '99+' : $unreadNotificationCount}
            </span>
          {/if}
        </button>
      {/if}
    </div>
  </header>

  <div class="veil-friends-body">
    <!-- Main Content -->
    <div class="veil-friends-content">
      {#if activeTab === 'add'}
        <!-- ARKADAŞ EKLE -->
        <div class="veil-add-friend-panel">
          <div class="veil-add-header">
            <h3>ARKADAŞ EKLE</h3>
            <p>Kullanıcı adını veya profil bağlantısını girerek arkadaşlık isteği gönderebilirsin.</p>
          </div>

          <div class="veil-add-input-box">
            <span class="veil-add-prefix" aria-hidden="true">@</span>
            <!-- svelte-ignore a11y_autofocus -->
            <input
              class="veil-add-input"
              bind:value={newUsername}
              placeholder="kullanici_adi veya profil bağlantısı"
              maxlength={128}
              autocomplete="off"
              autofocus
              onkeydown={(e) => { if (e.key === 'Enter') void handleAddFriend(); }}
            />
            <button
              type="button"
              class="veil-primary-btn"
              onclick={() => void handleAddFriend()}
              disabled={!newUsername.trim() || adding}
            >
              {adding ? 'Gönderiliyor…' : 'Arkadaşlık İsteği Gönder'}
            </button>
          </div>

          <div class="veil-add-tips">
            <div class="veil-tip-item">
              <Icon name="shield" size={14} />
              <span>Kullanıcı adları büyük/küçük harfe duyarsızdır.</span>
            </div>
            <div class="veil-tip-item">
              <Icon name="lock" size={14} />
              <span>Tüm 1:1 özel sohbetler ve sesli/görüntülü aramalar uçtan uca şifrelidir (E2EE).</span>
            </div>
          </div>

          {#if auth.identity?.username}
            <div class="veil-add-share-box">
              <span class="veil-add-share-label">Kendi profil bağlantını paylaş</span>
              <div class="veil-add-share-row">
                <code>ttmadethat.shop/u/{auth.identity.username}</code>
                <button type="button" class="veil-neutral-btn" onclick={copyMyProfileLink}>
                  <Icon name="copy" size={13} />
                  <span>Kopyala</span>
                </button>
              </div>
            </div>
          {/if}
        </div>

      {:else if activeTab === 'pending'}
        <!-- BEKLEYEN İSTEKLER -->
        <div class="veil-pending-manager">
          <div class="veil-pending-section">
            <div class="veil-list-header">
              <span>GELEN İSTEKLER — {incomingRequests.length}</span>
            </div>
            {#if incomingRequests.length === 0}
              <p class="veil-section-empty">Gelen arkadaşlık isteği yok.</p>
            {:else}
              <div class="veil-friends-rows">
                {#each incomingRequests as req (req.userId)}
                  <!-- svelte-ignore a11y_no_static_element_interactions -->
                  <div class="veil-friend-row" oncontextmenu={(e) => openFriendMenu(e, req)}>
                    <button type="button" class="veil-friend-row-main" onclick={() => openProfile(req)}>
                      <Avatar
                        name={req.displayName || req.username}
                        hash={req.avatarHash}
                        size="lg"
                        presence={req.onlineStatus === 'invisible' ? 'offline' : (req.onlineStatus as any || 'offline')}
                      />
                      <div class="veil-friend-meta">
                        <div class="veil-friend-name-line">
                          <span class="veil-friend-display">{req.displayName || req.username}</span>
                          <span class="veil-friend-handle">@{req.username}</span>
                        </div>
                        <span class="veil-friend-status">Gelen Arkadaşlık İsteği</span>
                      </div>
                    </button>
                    <div class="veil-friend-actions">
                      <button
                        type="button"
                        class="veil-circle-action veil-circle-accept"
                        onclick={() => void acceptRequest(req)}
                        disabled={busyUserId === req.userId}
                        title="Kabul Et"
                        aria-label="İsteği kabul et"
                      >
                        <Icon name="check" size={16} />
                      </button>
                      <button
                        type="button"
                        class="veil-circle-action veil-circle-danger"
                        onclick={() => void rejectRequest(req)}
                        disabled={busyUserId === req.userId}
                        title="Reddet"
                        aria-label="İsteği reddet"
                      >
                        <Icon name="x" size={16} />
                      </button>
                    </div>
                  </div>
                {/each}
              </div>
            {/if}
          </div>

          <div class="veil-pending-section">
            <div class="veil-list-header">
              <span>GİDEN İSTEKLER — {outgoingRequests.length}</span>
            </div>
            {#if outgoingRequests.length === 0}
              <p class="veil-section-empty">Giden arkadaşlık isteği yok.</p>
            {:else}
              <div class="veil-friends-rows">
                {#each outgoingRequests as req (req.userId)}
                  <!-- svelte-ignore a11y_no_static_element_interactions -->
                  <div class="veil-friend-row" oncontextmenu={(e) => openFriendMenu(e, req)}>
                    <button type="button" class="veil-friend-row-main" onclick={() => openProfile(req)}>
                      <Avatar
                        name={req.displayName || req.username}
                        hash={req.avatarHash}
                        size="lg"
                        presence={req.onlineStatus === 'invisible' ? 'offline' : (req.onlineStatus as any || 'offline')}
                      />
                      <div class="veil-friend-meta">
                        <div class="veil-friend-name-line">
                          <span class="veil-friend-display">{req.displayName || req.username}</span>
                          <span class="veil-friend-handle">@{req.username}</span>
                        </div>
                        <span class="veil-friend-status">Giden Arkadaşlık İsteği</span>
                      </div>
                    </button>
                    <div class="veil-friend-actions">
                      <button
                        type="button"
                        class="veil-circle-action veil-circle-danger"
                        onclick={() => void cancelRequest(req)}
                        disabled={busyUserId === req.userId}
                        title="İsteği İptal Et"
                        aria-label="İsteği iptal et"
                      >
                        <Icon name="x" size={16} />
                      </button>
                    </div>
                  </div>
                {/each}
              </div>
            {/if}
          </div>
        </div>

      {:else}
        <!-- ÇEVRİMİÇİ / TÜMÜ / ENGELLENENLER -->
        <div class="veil-list-container">
          <div class="veil-search-bar">
            <Icon name="search" size={15} />
            <input
              class="veil-search-input"
              bind:value={searchQuery}
              placeholder="Ara"
              aria-label="Arkadaşlarda ara"
              maxlength={40}
            />
            {#if searchQuery}
              <button type="button" class="veil-search-clear" onclick={() => (searchQuery = '')} aria-label="Aramayı Temizle">
                <Icon name="x" size={14} />
              </button>
            {/if}
          </div>

          <div class="veil-list-header">
            <span>
              {activeTab === 'online'
                ? `ÇEVRİMİÇİ — ${filteredList.length}`
                : activeTab === 'all'
                  ? `TÜM ARKADAŞLAR — ${filteredList.length}`
                  : `ENGELLENENLER — ${filteredList.length}`}
            </span>
          </div>

          {#if friendsState.loading && allList.length === 0}
            <div class="veil-empty-state">
              <div class="veil-spinner veil-spinner-sm"></div>
              <p class="veil-empty-title">Arkadaşlar yükleniyor…</p>
            </div>
          {:else if filteredList.length === 0}
            <div class="veil-empty-state">
              <div class="veil-empty-state-icon">
                <Icon name={activeTab === 'blocked' ? 'shield' : 'users'} size={40} />
              </div>
              <p class="veil-empty-title">
                {#if searchQuery}
                  Eşleşen arkadaş bulunamadı
                {:else if activeTab === 'online'}
                  Şu anda çevrimiçi arkadaşın yok
                {:else if activeTab === 'blocked'}
                  Engellenen kullanıcı yok
                {:else}
                  Henüz arkadaş listen boş
                {/if}
              </p>
              <span class="veil-empty-hint">
                {#if searchQuery}
                  Farklı bir kullanıcı adı deneyebilirsin.
                {:else if activeTab === 'online'}
                  Arkadaşların bağlandığında burada görünür. Tüm arkadaşların için <strong>Tümü</strong> sekmesine bakabilirsin.
                {:else if activeTab === 'blocked'}
                  Engellediğin kullanıcılar burada listelenir.
                {:else}
                  Kullanıcı adı ile arkadaş ekleyerek başlayabilirsin.
                {/if}
              </span>
              {#if !searchQuery && activeTab !== 'blocked'}
                <button type="button" class="veil-neutral-btn veil-empty-action" onclick={() => (activeTab = 'add')}>
                  Arkadaş Ekle
                </button>
              {/if}
            </div>
          {:else}
            <div class="veil-friends-rows" role="list">
              {#each filteredList as f (f.userId)}
                <!-- svelte-ignore a11y_no_static_element_interactions -->
                <div
                  class="veil-friend-row"
                  role="listitem"
                  oncontextmenu={(e) => openFriendMenu(e, f)}
                >
                  <button
                    type="button"
                    class="veil-friend-row-main"
                    title={activeTab === 'blocked' ? 'Profili Gör' : `${f.displayName || f.username} ile özel sohbet aç`}
                    onclick={() => (activeTab === 'blocked' ? openProfile(f) : void openDm(f))}
                  >
                    <Avatar
                      name={f.displayName || f.username}
                      hash={f.avatarHash}
                      size="lg"
                      presence={activeTab === 'blocked' ? 'offline' : (f.onlineStatus === 'invisible' ? 'offline' : (f.onlineStatus as any))}
                    />
                    <div class="veil-friend-meta">
                      <div class="veil-friend-name-line">
                        <span class="veil-friend-display">{f.displayName || f.username}</span>
                        <span class="veil-friend-handle">@{f.username}</span>
                      </div>
                      <span class="veil-friend-status" class:online={activeTab !== 'blocked' && f.onlineStatus === 'online'}>
                        {activeTab === 'blocked' ? 'Engellendi' : statusLabel(f.onlineStatus)}
                      </span>
                    </div>
                  </button>

                  <div class="veil-friend-actions">
                    {#if activeTab === 'blocked'}
                      <button
                        type="button"
                        class="veil-neutral-btn"
                        onclick={() => void unblockUser(f)}
                        title="Engeli Kaldır"
                      >
                        <Icon name="check" size={14} />
                        <span>Engeli Kaldır</span>
                      </button>
                    {:else}
                      <button
                        type="button"
                        class="veil-circle-action"
                        onclick={() => void openDm(f)}
                        disabled={openingDmUserId === f.userId}
                        title="Mesaj Gönder"
                        aria-label="{f.displayName || f.username} kişisine mesaj gönder"
                      >
                        <Icon name="chat" size={16} />
                      </button>
                      <button
                        type="button"
                        class="veil-circle-action"
                        onclick={() => void callFriend(f, false)}
                        disabled={openingDmUserId === f.userId}
                        title="Sesli Ara"
                        aria-label="{f.displayName || f.username} kişisini sesli ara"
                      >
                        <Icon name="phone" size={16} />
                      </button>
                      <button
                        type="button"
                        class="veil-circle-action"
                        onclick={(e) => openFriendMenu(e, f)}
                        title="Daha Fazla"
                        aria-label="Daha fazla seçenek"
                      >
                        <svg width="16" height="16" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true">
                          <circle cx="12" cy="5" r="2" />
                          <circle cx="12" cy="12" r="2" />
                          <circle cx="12" cy="19" r="2" />
                        </svg>
                      </button>
                    {/if}
                  </div>
                </div>
              {/each}
            </div>
          {/if}
        </div>
      {/if}
    </div>

    <!-- Right "active now" panel (wide screens only) -->
    <aside class="veil-friends-aside" aria-label="Şu Anda Aktif">
      <h3 class="veil-aside-heading">Şu Anda Aktif</h3>
      {#if onlineFriends.length > 0}
        <div class="veil-aside-list">
          {#each onlineFriends as f (f.userId)}
            <button type="button" class="veil-aside-row" onclick={() => void openDm(f)} title="Mesaj Gönder">
              <Avatar
                name={f.displayName || f.username}
                hash={f.avatarHash}
                size="md"
                presence={f.onlineStatus === 'invisible' ? 'offline' : (f.onlineStatus as any)}
              />
              <span class="veil-aside-meta">
                <span class="veil-aside-name">{f.displayName || f.username}</span>
                <span class="veil-aside-status">{statusLabel(f.onlineStatus)}</span>
              </span>
            </button>
          {/each}
        </div>
      {:else}
        <p class="veil-aside-empty">Şu anda seste olan kimse yok.</p>
      {/if}
    </aside>
  </div>
</div>

<ContextMenu
  open={menuOpen}
  x={menuX}
  y={menuY}
  items={menuItems}
  onClose={() => (menuOpen = false)}
/>

<style>
  .veil-friends-manager {
    display: flex;
    flex-direction: column;
    width: 100%;
    height: 100%;
    min-height: 0;
    background: var(--veil-bg-base);
    color: var(--veil-text-primary);
  }

  /* ---------- 48px top bar ---------- */
  .veil-friends-topbar {
    height: 48px;
    min-height: 48px;
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 0 16px;
    border-bottom: 1px solid var(--veil-border-subtle);
    background: var(--veil-bg-base);
    gap: 12px;
    flex-shrink: 0;
  }
  .veil-friends-topbar-left {
    display: flex;
    align-items: center;
    gap: 8px;
    min-width: 0;
    overflow-x: auto;
  }
  .veil-friends-title {
    font-size: 15px;
    font-weight: 600;
    color: var(--veil-text-primary);
    margin: 0;
    white-space: nowrap;
    flex-shrink: 0;
  }
  .veil-friends-separator {
    width: 1px;
    height: 18px;
    background: var(--veil-border);
    margin: 0 4px;
    flex-shrink: 0;
  }
  .veil-friends-tabs {
    display: flex;
    align-items: center;
    gap: 2px;
  }

  .veil-subnav-tab {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    padding: 5px 10px;
    border-radius: 6px;
    font-size: 13px;
    font-weight: 500;
    color: var(--veil-text-secondary);
    background: transparent;
    border: none;
    cursor: pointer;
    white-space: nowrap;
    transition: background 0.12s ease, color 0.12s ease;
  }
  .veil-subnav-tab:hover {
    background: var(--veil-bg-surface);
    color: var(--veil-text-primary);
  }
  .veil-subnav-tab.active {
    background: var(--veil-bg-overlay);
    color: var(--veil-text-primary);
  }

  .veil-tab-count {
    font-size: 11px;
    color: var(--veil-text-secondary);
    font-weight: 600;
  }
  .veil-tab-badge {
    min-width: 17px;
    height: 17px;
    padding: 0 5px;
    border-radius: 9px;
    background: var(--veil-bg-overlay);
    color: var(--veil-text-primary);
    font-size: 11px;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    font-weight: 700;
  }
  .veil-tab-badge.has-incoming {
    background: var(--veil-brand);
    color: var(--veil-brand-foreground);
  }

  .veil-friends-topbar-right {
    display: flex;
    align-items: center;
    gap: 6px;
    flex-shrink: 0;
  }
  .veil-add-friend-btn {
    background: var(--veil-brand);
    color: var(--veil-brand-foreground);
    font-size: 12px;
    font-weight: 700;
    padding: 4px 12px;
    border-radius: 6px;
    border: none;
    cursor: pointer;
    white-space: nowrap;
    transition: background 0.12s ease;
  }
  .veil-add-friend-btn:hover,
  .veil-add-friend-btn.active {
    background: var(--veil-brand-hover);
  }

  .veil-topbar-icon {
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
    position: relative;
    transition: background 0.12s ease, color 0.12s ease;
  }
  .veil-topbar-icon:hover {
    background: var(--veil-bg-overlay);
    color: var(--veil-text-primary);
  }
  .veil-topbar-icon:disabled {
    opacity: 0.5;
    cursor: wait;
  }
  .veil-friends-notif-badge {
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

  /* ---------- body: content + right panel ---------- */
  .veil-friends-body {
    display: flex;
    flex: 1;
    min-height: 0;
  }
  .veil-friends-content {
    display: flex;
    flex-direction: column;
    flex: 1;
    min-width: 0;
    min-height: 0;
    overflow-y: auto;
    padding: 20px 24px;
    background: var(--veil-bg-base);
  }

  .veil-list-container {
    display: flex;
    flex-direction: column;
    gap: 8px;
    max-width: 960px;
    width: 100%;
  }

  /* ---------- search ---------- */
  .veil-search-bar {
    display: flex;
    align-items: center;
    gap: 8px;
    background: var(--veil-bg-elevated);
    border: 1px solid var(--veil-border-subtle);
    border-radius: 8px;
    height: 38px;
    padding: 0 10px;
    color: var(--veil-text-muted);
    max-width: 480px;
    width: 100%;
    transition: border-color 0.12s ease;
  }
  .veil-search-bar:focus-within {
    border-color: var(--veil-border-focus);
  }
  .veil-search-input {
    flex: 1;
    min-width: 0;
    background: transparent;
    border: none;
    outline: none;
    color: var(--veil-text-primary);
    font-size: 14px;
  }
  .veil-search-input::placeholder {
    color: var(--veil-text-muted);
  }
  .veil-search-clear {
    background: transparent;
    border: none;
    color: var(--veil-text-secondary);
    cursor: pointer;
    display: inline-flex;
    align-items: center;
  }
  .veil-search-clear:hover {
    color: var(--veil-text-primary);
  }

  .veil-list-header {
    font-size: 11px;
    font-weight: 600;
    letter-spacing: 0.08em;
    text-transform: uppercase;
    color: var(--veil-text-secondary);
    padding: 4px 2px 0;
    user-select: none;
  }

  /* ---------- friend rows ---------- */
  .veil-friends-rows {
    display: flex;
    flex-direction: column;
  }
  .veil-friend-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    padding: 8px 10px;
    background: transparent;
    border-bottom: 1px solid var(--veil-border-subtle);
    border-radius: 8px;
    transition: background 0.12s ease;
  }
  .veil-friend-row:last-child {
    border-bottom: none;
  }
  .veil-friend-row:hover {
    background: var(--veil-bg-surface);
  }

  .veil-friend-row-main {
    display: flex;
    align-items: center;
    gap: 12px;
    flex: 1;
    min-width: 0;
    background: transparent;
    border: none;
    text-align: left;
    cursor: pointer;
    padding: 2px 0;
  }
  .veil-friend-meta {
    display: flex;
    flex-direction: column;
    min-width: 0;
    gap: 2px;
  }
  .veil-friend-name-line {
    display: flex;
    align-items: baseline;
    gap: 6px;
    min-width: 0;
  }
  .veil-friend-display {
    font-size: 14px;
    font-weight: 600;
    color: var(--veil-text-primary);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .veil-friend-handle {
    font-size: 12px;
    color: var(--veil-text-secondary);
    opacity: 0;
    transition: opacity 0.12s ease;
    white-space: nowrap;
  }
  .veil-friend-row:hover .veil-friend-handle {
    opacity: 1;
  }
  .veil-friend-status {
    font-size: 12px;
    color: var(--veil-text-secondary);
  }
  .veil-friend-status.online {
    color: var(--veil-brand);
  }

  .veil-friend-actions {
    display: flex;
    align-items: center;
    gap: 4px;
    flex-shrink: 0;
  }
  .veil-circle-action {
    width: 32px;
    height: 32px;
    border-radius: 8px;
    background: transparent;
    border: none;
    color: var(--veil-text-secondary);
    display: inline-flex;
    align-items: center;
    justify-content: center;
    cursor: pointer;
    transition: background 0.12s ease, color 0.12s ease;
  }
  .veil-circle-action:hover {
    background: var(--veil-bg-overlay);
    color: var(--veil-text-primary);
  }
  .veil-circle-action:disabled {
    opacity: 0.5;
    cursor: wait;
  }
  .veil-circle-danger:hover {
    color: var(--veil-danger);
  }

  .veil-neutral-btn {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    background: var(--veil-bg-overlay);
    color: var(--veil-text-primary);
    border: none;
    border-radius: 6px;
    padding: 5px 10px;
    font-size: 12px;
    font-weight: 600;
    cursor: pointer;
    transition: background 0.12s ease;
  }
  .veil-neutral-btn:hover {
    background: var(--veil-bg-raised);
  }

  .veil-primary-btn {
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
  .veil-primary-btn:hover:not(:disabled) {
    background: var(--veil-brand-hover);
  }
  .veil-primary-btn:disabled {
    background: var(--veil-brand-subtle);
    color: var(--veil-text-muted);
    cursor: not-allowed;
  }

  /* ---------- add friend flow ---------- */
  .veil-add-friend-panel {
    display: flex;
    flex-direction: column;
    gap: 16px;
    max-width: 680px;
    padding-top: 4px;
  }
  .veil-add-header h3 {
    font-size: 12px;
    font-weight: 700;
    letter-spacing: 0.08em;
    text-transform: uppercase;
    color: var(--veil-text-primary);
    margin: 0 0 4px;
  }
  .veil-add-header p {
    font-size: 13px;
    color: var(--veil-text-secondary);
    margin: 0;
  }
  .veil-add-input-box {
    display: flex;
    align-items: center;
    background: var(--veil-bg-elevated);
    border: 1px solid var(--veil-border-subtle);
    border-radius: 8px;
    padding: 6px 8px 6px 12px;
    gap: 8px;
    transition: border-color 0.12s ease;
  }
  .veil-add-input-box:focus-within {
    border-color: var(--veil-border-focus);
  }
  .veil-add-prefix {
    color: var(--veil-text-secondary);
    font-weight: 700;
    font-size: 14px;
    user-select: none;
  }
  .veil-add-input {
    flex: 1;
    min-width: 0;
    background: transparent;
    border: none;
    color: var(--veil-text-primary);
    font-size: 14px;
    outline: none;
  }
  .veil-add-input::placeholder {
    color: var(--veil-text-muted);
  }
  .veil-add-tips {
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  .veil-tip-item {
    display: flex;
    align-items: center;
    gap: 8px;
    font-size: 12px;
    color: var(--veil-text-secondary);
  }
  .veil-add-share-box {
    margin-top: 4px;
    padding: 12px 16px;
    background: var(--veil-bg-elevated);
    border: 1px solid var(--veil-border);
    border-radius: 8px;
    display: flex;
    flex-direction: column;
    gap: 8px;
  }
  .veil-add-share-label {
    font-size: 12px;
    color: var(--veil-text-secondary);
    font-weight: 600;
  }
  .veil-add-share-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
  }
  .veil-add-share-row code {
    font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
    font-size: 13px;
    color: var(--veil-text-secondary);
    font-weight: 600;
  }

  /* ---------- pending ---------- */
  .veil-pending-manager {
    display: flex;
    flex-direction: column;
    gap: 20px;
    max-width: 960px;
    width: 100%;
  }
  .veil-pending-section {
    display: flex;
    flex-direction: column;
    gap: 4px;
  }
  .veil-section-empty {
    font-size: 13px;
    color: var(--veil-text-secondary);
    padding: 12px 2px;
    margin: 0;
  }

  /* ---------- empty / loading ---------- */
  .veil-empty-state {
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: 8px;
    padding: 64px 16px;
    text-align: center;
    color: var(--veil-text-secondary);
  }
  .veil-empty-state-icon {
    color: var(--veil-text-muted);
    margin-bottom: 4px;
  }
  .veil-empty-title {
    font-size: 14px;
    font-weight: 600;
    color: var(--veil-text-primary);
    margin: 0;
  }
  .veil-empty-hint {
    font-size: 12px;
    max-width: 44ch;
    line-height: 1.5;
  }
  .veil-empty-action {
    margin-top: 8px;
  }

  /* ---------- right panel ---------- */
  .veil-friends-aside {
    display: none;
  }
  @media (min-width: 1100px) {
    .veil-friends-aside {
      display: flex;
      flex-direction: column;
      gap: 8px;
      width: 320px;
      flex-shrink: 0;
      border-left: 1px solid var(--veil-border-subtle);
      padding: 20px 16px;
      overflow-y: auto;
      background: var(--veil-bg-elevated);
    }
  }
  .veil-aside-heading {
    font-size: 11px;
    font-weight: 600;
    letter-spacing: 0.08em;
    text-transform: uppercase;
    color: var(--veil-text-secondary);
    margin: 0 0 2px;
  }
  .veil-aside-list {
    display: flex;
    flex-direction: column;
    gap: 2px;
  }
  .veil-aside-row {
    display: flex;
    align-items: center;
    gap: 10px;
    padding: 6px 8px;
    border-radius: 6px;
    border: none;
    background: transparent;
    color: var(--veil-text-primary);
    cursor: pointer;
    text-align: left;
    width: 100%;
    transition: background 0.12s ease;
  }
  .veil-aside-row:hover {
    background: var(--veil-bg-surface);
  }
  .veil-aside-meta {
    display: flex;
    flex-direction: column;
    min-width: 0;
    gap: 1px;
  }
  .veil-aside-name {
    font-size: 13px;
    font-weight: 600;
    color: var(--veil-text-primary);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .veil-aside-status {
    font-size: 11px;
    color: var(--veil-text-secondary);
  }
  .veil-aside-empty {
    font-size: 12px;
    color: var(--veil-text-muted);
    margin: 0;
    line-height: 1.5;
  }

  .spin {
    animation: veil-spin 1s linear infinite;
  }
  @keyframes veil-spin {
    to {
      transform: rotate(360deg);
    }
  }
</style>
