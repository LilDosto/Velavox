<script lang="ts">
  import { onMount, onDestroy } from 'svelte';
  import { uiStore } from '$lib/stores/ui';
  import { spaceStore } from '$lib/stores/spaces';
  import { toastStore, mutedChannelsStore, mutedSpacesStore, toggleSpaceMute, notificationStore } from '$lib/stores/notifications';
  import { settingsPrefs } from '$lib/stores/settingsPrefs';
  import { humanizeError } from '$lib/utils/humanizeError';
  import Avatar from '../ui/Avatar.svelte';
  import Icon from '../ui/Icon.svelte';
  import AppLogo from '../ui/AppLogo.svelte';
  import ContextMenu, { type ContextMenuItem } from '../ui/ContextMenu.svelte';
  import { copyText } from '$lib/utils/clipboard';
  import { isDevMode } from '$lib/utils/devMode';
  import { spaceApi, messageApi, type SpaceInfo } from '$lib/api/tauri';
  import { friendsStore } from '$lib/stores/friends';

  interface ServerFolder {
    id: string;
    name: string;
    color: string;
    spaceIds: string[];
    expanded: boolean;
  }

  interface RailTooltip {
    label: string;
    sub?: string;
    top: number;
    left: number;
  }

  const spaces = $derived($spaceStore.spaces);
  const ui = $derived($uiStore);
  const friendsState = $derived($friendsStore);
  const pendingCount = $derived(friendsState.friends.filter(f => f.status === 'pending_incoming').length);
  const isHomeActive = $derived(!ui.activeSpaceId);

  let folders = $state<ServerFolder[]>([]);
  let tooltip = $state<RailTooltip | null>(null);

  function showTooltip(e: MouseEvent | FocusEvent, label: string, sub?: string) {
    if (!label) return;
    const el = e.currentTarget as HTMLElement | null;
    if (!el) return;
    const rect = el.getBoundingClientRect();
    tooltip = {
      label,
      sub,
      top: Math.round(rect.top + rect.height / 2),
      left: Math.round(rect.right + 12),
    };
  }

  function hideTooltip() {
    if (tooltip !== null) tooltip = null;
  }

  onMount(() => {
    try {
      const stored = localStorage.getItem('veil_server_folders');
      if (stored) folders = JSON.parse(stored);
    } catch { /* defaults */ }

    window.addEventListener('blur', hideTooltip);
    window.addEventListener('resize', hideTooltip);
  });

  onDestroy(() => {
    if (typeof window !== 'undefined') {
      window.removeEventListener('blur', hideTooltip);
      window.removeEventListener('resize', hideTooltip);
    }
  });

  function saveFolders(next: ServerFolder[]) {
    folders = next;
    try {
      localStorage.setItem('veil_server_folders', JSON.stringify(next));
    } catch { /* storage full */ }
  }

  const spaceById = $derived(new Map(spaces.map(s => [s.id, s])));

  const spaceFolderMap = $derived(
    new Map(folders.flatMap(f => f.spaceIds.map(id => [id, f.id])))
  );

  const looseSpaces = $derived(
    spaces.filter(s => !spaceFolderMap.has(s.id))
  );

  const dmUnreadCount = $derived.by(() => {
    if (!$settingsPrefs.unreadBadgeEnabled) return 0;
    const mutedCh = $mutedChannelsStore;
    let total = 0;
    for (const dm of $spaceStore.dmChannels) {
      if (mutedCh.has(dm.id)) continue;
      total += dm.unreadCount || 0;
    }
    return total;
  });

  const spaceBadges = $derived.by(() => {
    const map = new Map<string, { hasUnread: boolean; mentions: number }>();
    if (!$settingsPrefs.unreadBadgeEnabled) return map;
    const mutedCh = $mutedChannelsStore;
    const mutedSp = $mutedSpacesStore;
    const bySpace = $spaceStore.channelsBySpace;
    for (const sp of spaces) {
      const chs = bySpace[sp.id] ?? [];
      const spaceMuted = mutedSp.has(sp.id);
      let hasUnread = false;
      let mentions = 0;
      for (const ch of chs) {
        const chMuted = spaceMuted || mutedCh.has(ch.id);
        if (!chMuted && ch.unreadCount > 0) hasUnread = true;
        const mCount = ch.mentionCount ?? (ch.mentioned ? Math.max(1, ch.unreadCount || 1) : 0);
        if (mCount > 0) mentions += mCount;
      }
      if (hasUnread || mentions > 0) {
        map.set(sp.id, { hasUnread, mentions });
      }
    }
    return map;
  });

  async function markSpaceAsRead(sp: SpaceInfo) {
    const chs = $spaceStore.channelsBySpace[sp.id] ?? [];
    const targets = chs.filter(c => c.unreadCount > 0 || (c.mentionCount ?? 0) > 0 || c.mentioned);
    for (const ch of targets) {
      spaceStore.markRead(ch.id);
      notificationStore.markChannelRead(ch.id);
      void messageApi.markAsRead(ch.id).catch(() => {});
    }
    toastStore.success(`"${sp.name}" okundu olarak işaretlendi.`);
  }

  async function copyQuickInvite(sp: SpaceInfo) {
    if (sp.customLink) {
      await copyText(`https://ttmadethat.shop/join/${sp.customLink}`);
      toastStore.success('Davet bağlantısı kopyalandı.');
      return;
    }
    try {
      const existing = await spaceApi.listInvites(sp.id).catch(() => []);
      const active = existing.find(i => !i.expiresAt || i.expiresAt * 1000 > Date.now());
      if (active) {
        await copyText(`https://ttmadethat.shop/invite/${active.code}`);
        toastStore.success('Davet bağlantısı kopyalandı.');
        return;
      }
      const created = await spaceApi.createInvite({ spaceId: sp.id });
      await copyText(`https://ttmadethat.shop/invite/${created.code}`);
      toastStore.success('Davet bağlantısı oluşturuldu ve kopyalandı.');
    } catch {
      uiStore.openModal('invite', { spaceId: sp.id });
    }
  }

  let menuOpen = $state(false);
  let menuX = $state(0);
  let menuY = $state(0);
  let menuItems = $state<ContextMenuItem[]>([]);

  function toggleFolder(folderId: string) {
    saveFolders(folders.map(x => x.id === folderId ? { ...x, expanded: !x.expanded } : x));
  }

  function getFolderSpaces(folder: ServerFolder): SpaceInfo[] {
    const out: SpaceInfo[] = [];
    for (const id of folder.spaceIds) {
      const sp = spaceById.get(id);
      if (sp) out.push(sp);
    }
    return out;
  }

  async function createFolderForSpace(sp: SpaceInfo) {
    const name = await uiStore.promptInput('Klasör Adı:', {
      title: 'Sunucu Klasörü Oluştur',
      placeholder: 'Örn: Topluluklar, Oyunlar',
      confirmLabel: 'Oluştur',
    });
    if (!name) return;
    const newFolder: ServerFolder = {
      id: crypto.randomUUID(),
      name,
      color: 'var(--veil-brand)',
      spaceIds: [sp.id],
      expanded: true,
    };
    saveFolders([...folders, newFolder]);
    toastStore.success(`"${sp.name}" yeni klasöre eklendi.`);
  }

  function addSpaceToFolder(sp: SpaceInfo, folderId: string) {
    saveFolders(folders.map(f => {
      if (f.id === folderId) {
        return { ...f, spaceIds: [...f.spaceIds.filter(id => id !== sp.id), sp.id] };
      }
      return { ...f, spaceIds: f.spaceIds.filter(id => id !== sp.id) };
    }));
    toastStore.success(`"${sp.name}" klasöre taşındı.`);
  }

  function removeSpaceFromFolder(sp: SpaceInfo) {
    saveFolders(
      folders.map(f => ({
        ...f,
        spaceIds: f.spaceIds.filter(id => id !== sp.id),
      })).filter(f => f.spaceIds.length > 0)
    );
    toastStore.success(`"${sp.name}" klasörden çıkarıldı.`);
  }

  async function leaveOrDeleteSpace(sp: SpaceInfo) {
    if (sp.isOwner) {
      const ok = await uiStore.confirm(
        `"${sp.name}" topluluğunu kalıcı olarak silmek istediğine emin misin? Bu işlem tüm kanalları ve mesajları yok eder.`,
        { title: 'Topluluğu Sil', confirmLabel: 'Sil', danger: true }
      );
      if (!ok) return;
      try {
        await spaceApi.delete(sp.id);
        await spaceStore.loadSpaces();
        uiStore.navigate(null, null);
        toastStore.success('Topluluk silindi.');
      } catch (err) {
        toastStore.error(humanizeError(err, 'Topluluk silinemedi.'));
      }
    } else {
      const ok = await uiStore.confirm(
        `"${sp.name}" topluluğundan ayrılmak istediğine emin misin?`,
        { title: 'Topluluktan Ayrıl', confirmLabel: 'Ayrıl', danger: true }
      );
      if (!ok) return;
      try {
        await spaceApi.leave(sp.id);
        await spaceStore.loadSpaces();
        uiStore.navigate(null, null);
        toastStore.success('Topluluktan ayrıldın.');
      } catch (err) {
        toastStore.error(humanizeError(err, 'Topluluktan ayrılınamadı.'));
      }
    }
  }

  function openSpaceMenu(e: MouseEvent, sp: SpaceInfo) {
    e.preventDefault();
    e.stopPropagation();
    hideTooltip();
    const currentFolderId = spaceFolderMap.get(sp.id);
    const canManage = sp.isOwner || (sp.myRoles && sp.myRoles.length > 0);
    const items: ContextMenuItem[] = [];

    if (canManage) {
      items.push(
        {
          label: 'Sunucu Ayarları',
          icon: 'settings',
          onClick: () => uiStore.openModal('channel-settings', { spaceId: sp.id }),
        },
        {
          label: 'Kanal Oluştur',
          icon: 'plus',
          onClick: () => uiStore.openModal('create-channel', { spaceId: sp.id }),
        },
      );
    }

    const isMuted = $mutedSpacesStore.has(sp.id);
    items.push(
      {
        label: 'Okundu Olarak İşaretle',
        icon: 'check',
        onClick: () => void markSpaceAsRead(sp),
      },
      {
        label: isMuted ? 'Sunucu Bildirimlerini Aç' : 'Sunucuyu Sustur',
        icon: isMuted ? 'bell' : 'volume-x',
        onClick: () => {
          const nowMuted = toggleSpaceMute(sp.id);
          toastStore.success(nowMuted ? `"${sp.name}" susturuldu.` : `"${sp.name}" bildirimleri açıldı.`);
        },
      },
      {
        label: 'Davet Kopyala',
        icon: 'copy',
        onClick: () => void copyQuickInvite(sp),
      },
      {
        label: 'Davet Penceresi',
        icon: 'link',
        onClick: () => uiStore.openModal('invite', { spaceId: sp.id }),
      },
      {
        label: 'Sunucu Bağlantısını Kopyala',
        icon: 'link',
        onClick: async () => {
          await copyText(`https://ttmadethat.shop/server/${sp.id}`);
          toastStore.success('Sunucu bağlantısı kopyalandı.');
        },
      },
      { label: '', separator: true },
    );

    if (isDevMode()) {
      items.push({
        label: 'Sunucu ID Kopyala',
        icon: 'copy',
        onClick: async () => {
          await copyText(sp.id);
          toastStore.success('Sunucu ID kopyalandı.');
        },
      });
      items.push({ label: '', separator: true });
    }

    if (currentFolderId) {
      items.push({
        label: 'Klasörden Çıkar',
        icon: 'x',
        onClick: () => removeSpaceFromFolder(sp),
      });
    } else {
      items.push({
        label: 'Yeni Klasör Oluştur',
        icon: 'plus',
        onClick: () => void createFolderForSpace(sp),
      });
      if (folders.length > 0) {
        for (const f of folders) {
          items.push({
            label: `"${f.name}" Klasörüne Ekle`,
            icon: 'shield',
            onClick: () => addSpaceToFolder(sp, f.id),
          });
        }
      }
    }

    items.push(
      { label: '', separator: true },
      {
        label: sp.isOwner ? 'Sunucuyu Sil' : 'Sunucudan Ayrıl',
        icon: 'logout',
        danger: true,
        onClick: () => void leaveOrDeleteSpace(sp),
      },
    );

    menuItems = items;
    menuX = e.clientX;
    menuY = e.clientY;
    menuOpen = true;
  }

  function openFolderMenu(e: MouseEvent, f: ServerFolder) {
    e.preventDefault();
    e.stopPropagation();
    hideTooltip();
    menuItems = [
      {
        label: 'Klasör Adını Değiştir',
        icon: 'edit',
        onClick: async () => {
          const name = await uiStore.promptInput('Klasör Adı:', {
            title: 'Klasörü Yeniden Adlandır',
            defaultValue: f.name,
          });
          if (name?.trim()) {
            saveFolders(folders.map(fold => fold.id === f.id ? { ...fold, name: name.trim() } : fold));
            toastStore.success('Klasör adı güncellendi.');
          }
        },
      },
      {
        label: 'Klasör Rengini Değiştir',
        icon: 'sparkle',
        onClick: async () => {
          const color = await uiStore.promptInput('Renk Kodu (HEX):', {
            title: 'Klasör Rengi',
            defaultValue: f.color || '#2589c8',
          });
          if (color?.trim()) {
            saveFolders(folders.map(fold => fold.id === f.id ? { ...fold, color: color.trim() } : fold));
            toastStore.success('Klasör rengi güncellendi.');
          }
        },
      },
      { label: '', separator: true },
      {
        label: 'Klasörü Dağıt',
        icon: 'trash',
        danger: true,
        onClick: () => {
          saveFolders(folders.filter(fold => fold.id !== f.id));
          toastStore.success(`"${f.name}" klasörü dağıtıldı.`);
        },
      },
    ];
    menuX = e.clientX;
    menuY = e.clientY;
    menuOpen = true;
  }
</script>

<nav
  class="veil-sidebar"
  aria-label="Sunucular"
  onscroll={hideTooltip}
  onmouseleave={hideTooltip}
>
  <!-- Home / Velavox logo button -->
  <div class="veil-sidebar-item" class:active={isHomeActive}>
    <button
      type="button"
      class="veil-sidebar-logo"
      class:active={isHomeActive}
      aria-label="Ana Menü"
      aria-pressed={isHomeActive}
      onclick={() => uiStore.navigate(null, null)}
      onmouseenter={(e) => showTooltip(e, 'Ana Menü')}
      onmouseleave={hideTooltip}
      onfocus={(e) => showTooltip(e, 'Ana Menü')}
      onblur={hideTooltip}
    >
      <AppLogo size={26} radius={0} alt="Velavox" />
    </button>
    {#if dmUnreadCount > 0}
      <span class="veil-space-mention-badge" aria-label="{dmUnreadCount} okunmamış DM">
        {dmUnreadCount > 99 ? '99+' : dmUnreadCount}
      </span>
    {/if}
  </div>

  {#if pendingCount > 0}
    <div class="veil-sidebar-item">
      <button
        type="button"
        class="veil-sidebar-friends-badge"
        aria-label="{pendingCount} bekleyen arkadaşlık isteği"
        onclick={() => uiStore.navigate(null, null)}
        onmouseenter={(e) => showTooltip(e, `${pendingCount} bekleyen arkadaşlık isteği`)}
        onmouseleave={hideTooltip}
        onfocus={(e) => showTooltip(e, `${pendingCount} bekleyen arkadaşlık isteği`)}
        onblur={hideTooltip}
      >
        <Icon name="users" size={18} />
        <span class="veil-sidebar-badge-count">{pendingCount > 99 ? '99+' : pendingCount}</span>
      </button>
    </div>
  {/if}

  <div class="veil-sidebar-divider" role="separator"></div>

  <!-- Server Folders -->
  {#each folders as folder (folder.id)}
    {@const folderSpaces = getFolderSpaces(folder)}
    {#if folderSpaces.length > 0}
      <div class="veil-folder-wrap">
        <div class="veil-sidebar-item">
          <button
            type="button"
            class="veil-folder-icon"
            class:expanded={folder.expanded}
            style="--folder-bg: {folder.color};"
            aria-label="{folder.name} klasörü"
            aria-expanded={folder.expanded}
            onclick={() => toggleFolder(folder.id)}
            oncontextmenu={(e) => openFolderMenu(e, folder)}
            onmouseenter={(e) => showTooltip(e, folder.name, `${folderSpaces.length} sunucu`)}
            onmouseleave={hideTooltip}
            onfocus={(e) => showTooltip(e, folder.name, `${folderSpaces.length} sunucu`)}
            onblur={hideTooltip}
          >
            {#if !folder.expanded}
              <div class="veil-folder-grid">
                {#each folderSpaces.slice(0, 4) as sp (sp.id)}
                  <div class="veil-folder-mini-avatar">
                    {sp.name.slice(0, 1).toUpperCase()}
                  </div>
                {/each}
              </div>
            {:else}
              <Icon name="shield" size={20} />
            {/if}
          </button>
        </div>

        {#if folder.expanded}
          <div class="veil-folder-children" style="--folder-bg: {folder.color};">
            {#each folderSpaces as space (space.id)}
              {@const badge = spaceBadges.get(space.id)}
              <div
                class="veil-sidebar-item"
                class:active={ui.activeSpaceId === space.id}
                class:has-unread={Boolean(badge?.hasUnread) && ui.activeSpaceId !== space.id}
              >
                <button
                  type="button"
                  class="veil-space-icon"
                  class:active={ui.activeSpaceId === space.id}
                  class:has-image={Boolean(space.iconHash)}
                  aria-label={space.name}
                  aria-pressed={ui.activeSpaceId === space.id}
                  onclick={() => void uiStore.navigateSpace(space.id)}
                  oncontextmenu={(e) => openSpaceMenu(e, space)}
                  onmouseenter={(e) => showTooltip(e, space.name)}
                  onmouseleave={hideTooltip}
                  onfocus={(e) => showTooltip(e, space.name)}
                  onblur={hideTooltip}
                >
                  <Avatar name={space.name} hash={space.iconHash} size="lg" />
                </button>
                {#if badge && badge.mentions > 0}
                  <span class="veil-space-mention-badge" aria-label="{badge.mentions} bahsedilme">
                    {badge.mentions > 99 ? '99+' : badge.mentions}
                  </span>
                {/if}
              </div>
            {/each}
          </div>
        {/if}
      </div>
    {/if}
  {/each}

  <!-- Loose (non-foldered) Spaces -->
  {#each looseSpaces as space (space.id)}
    {@const badge = spaceBadges.get(space.id)}
    <div
      class="veil-sidebar-item"
      class:active={ui.activeSpaceId === space.id}
      class:has-unread={Boolean(badge?.hasUnread) && ui.activeSpaceId !== space.id}
    >
      <button
        type="button"
        class="veil-space-icon"
        class:active={ui.activeSpaceId === space.id}
        class:has-image={Boolean(space.iconHash)}
        aria-label={space.name}
        aria-pressed={ui.activeSpaceId === space.id}
        onclick={() => void uiStore.navigateSpace(space.id)}
        oncontextmenu={(e) => openSpaceMenu(e, space)}
        onmouseenter={(e) => showTooltip(e, space.name)}
        onmouseleave={hideTooltip}
        onfocus={(e) => showTooltip(e, space.name)}
        onblur={hideTooltip}
      >
        <Avatar name={space.name} hash={space.iconHash} size="lg" />
      </button>
      {#if badge && badge.mentions > 0}
        <span class="veil-space-mention-badge" aria-label="{badge.mentions} bahsedilme">
          {badge.mentions > 99 ? '99+' : badge.mentions}
        </span>
      {/if}
    </div>
  {/each}

  <!-- Add space button -->
  <div class="veil-sidebar-item">
    <button
      type="button"
      class="veil-space-icon veil-space-icon-add"
      aria-label="Yeni sunucu oluştur"
      onclick={() => uiStore.openModal('create-space')}
      onmouseenter={(e) => showTooltip(e, 'Yeni Sunucu Oluştur')}
      onmouseleave={hideTooltip}
      onfocus={(e) => showTooltip(e, 'Yeni Sunucu Oluştur')}
      onblur={hideTooltip}
    >
      <Icon name="plus" size={22} />
    </button>
  </div>
</nav>

{#if tooltip}
  <div
    class="veil-sidebar-tooltip"
    role="tooltip"
    style="top: {tooltip.top}px; left: {tooltip.left}px;"
  >
    <span class="veil-sidebar-tooltip-label">{tooltip.label}</span>
    {#if tooltip.sub}
      <span class="veil-sidebar-tooltip-sub">{tooltip.sub}</span>
    {/if}
  </div>
{/if}

{#if menuOpen}
  <ContextMenu open={menuOpen} x={menuX} y={menuY} items={menuItems} onClose={() => (menuOpen = false)} />
{/if}

<style>
  .veil-sidebar-friends-badge {
    position: relative;
    width: 48px;
    height: 48px;
    border-radius: 12px;
    background: var(--veil-brand-subtle);
    color: var(--veil-brand);
    border: 1px solid var(--veil-brand-border);
    display: flex;
    align-items: center;
    justify-content: center;
    cursor: pointer;
    transition: background-color var(--t-fast), border-color var(--t-fast);
  }
  .veil-sidebar-friends-badge:hover {
    background: color-mix(in srgb, var(--veil-brand) 20%, var(--veil-bg-elevated));
    border-color: var(--veil-brand);
  }
  .veil-sidebar-badge-count {
    position: absolute;
    top: -4px;
    right: -4px;
    min-width: 16px;
    height: 16px;
    padding: 0 4px;
    border-radius: 999px;
    background: var(--veil-danger);
    color: #fff;
    font-size: 10px;
    font-weight: 700;
    display: flex;
    align-items: center;
    justify-content: center;
  }

  .veil-space-mention-badge {
    position: absolute;
    right: 8px;
    bottom: -2px;
    min-width: 17px;
    height: 17px;
    padding: 0 5px;
    border-radius: 999px;
    background: #dc2626;
    border: 2px solid var(--veil-sidebar-bg);
    color: #fff;
    font-size: 10px;
    font-weight: 700;
    line-height: 1;
    display: flex;
    align-items: center;
    justify-content: center;
    pointer-events: none;
    z-index: 2;
  }

  .veil-sidebar-tooltip {
    position: fixed;
    z-index: var(--z-modal);
    pointer-events: none;
    transform: translateY(-50%);
    display: inline-flex;
    align-items: center;
    gap: 8px;
    max-width: 240px;
    padding: 7px 12px;
    border-radius: 8px;
    background: var(--veil-bg-raised);
    color: var(--veil-text-primary);
    border: 1px solid var(--veil-border);
    box-shadow: 0 8px 22px rgba(0, 0, 0, 0.48);
    font-size: 13px;
    font-weight: 600;
    line-height: 1.25;
    white-space: nowrap;
    animation: veil-rail-tip-in 90ms var(--ease-out);
  }
  .veil-sidebar-tooltip::before {
    content: '';
    position: absolute;
    left: -5px;
    top: 50%;
    width: 8px;
    height: 8px;
    background: var(--veil-bg-raised);
    border-left: 1px solid var(--veil-border);
    border-bottom: 1px solid var(--veil-border);
    transform: translateY(-50%) rotate(45deg);
  }
  .veil-sidebar-tooltip-label {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .veil-sidebar-tooltip-sub {
    font-size: 11px;
    font-weight: 500;
    color: var(--veil-text-muted);
    flex-shrink: 0;
  }

  @keyframes veil-rail-tip-in {
    from {
      opacity: 0;
      transform: translate3d(-4px, -50%, 0);
    }
    to {
      opacity: 1;
      transform: translate3d(0, -50%, 0);
    }
  }

  :global([data-reduce-motion='true']) .veil-sidebar-tooltip {
    animation: none;
  }
</style>
