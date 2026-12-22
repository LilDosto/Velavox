<script lang="ts">
  import { tick } from 'svelte';
  import Icon, { type IconName } from './Icon.svelte';
  import Avatar from './Avatar.svelte';
  import { spaceStore, type Channel } from '$lib/stores/spaces';
  import { uiStore } from '$lib/stores/ui';
  import { friendsStore } from '$lib/stores/friends';
  import { mediaStore } from '$lib/stores/media';
  import { toastStore, mutedChannelsStore } from '$lib/stores/notifications';
  import { humanizeError } from '$lib/utils/humanizeError';

  let {
    open = false,
    onClose,
  }: {
    open: boolean;
    onClose: () => void;
  } = $props();

  type SwitcherKind = 'text' | 'voice' | 'dm' | 'group_dm' | 'space' | 'friend';

  interface SwitcherEntry {
    id: string;
    kind: SwitcherKind;
    title: string;
    subtitle: string;
    badge?: string;
    unreadCount?: number;
    mentioned?: boolean;
    avatarHash?: string | null;
    icon: IconName;
    spaceId?: string | null;
    channel?: Channel;
    userId?: string;
    scoreHint: number;
  }

  let query = $state('');
  let selectedIndex = $state(0);
  let inputEl = $state<HTMLInputElement | null>(null);
  let listEl = $state<HTMLDivElement | null>(null);

  const spaces = $derived($spaceStore);
  const friends = $derived($friendsStore.friends);
  const muted = $derived($mutedChannelsStore);
  const ui = $derived($uiStore);

  $effect(() => {
    if (open) {
      query = '';
      selectedIndex = 0;
      void tick().then(() => {
        inputEl?.focus();
        inputEl?.select();
      });
    }
  });

  function fuzzyScore(text: string, pattern: string): number {
    if (!pattern) return 1;
    const hay = text.toLowerCase();
    const q = pattern.toLowerCase();
    if (hay === q) return 200;
    if (hay.startsWith(q)) return 140 - Math.min(40, hay.length - q.length);
    const idx = hay.indexOf(q);
    if (idx !== -1) return 100 - Math.min(40, idx);

    // Ordered character subsequence match
    let qi = 0;
    let gapPenalty = 0;
    let lastHit = -1;
    for (let i = 0; i < hay.length && qi < q.length; i++) {
      if (hay[i] === q[qi]) {
        if (lastHit !== -1) gapPenalty += i - lastHit - 1;
        lastHit = i;
        qi++;
      }
    }
    if (qi === q.length) {
      return Math.max(10, 60 - gapPenalty);
    }
    return 0;
  }

  const allEntries = $derived.by<SwitcherEntry[]>(() => {
    const out: SwitcherEntry[] = [];
    const spaceNameById = new Map(spaces.spaces.map((s) => [s.id, s.name]));
    const existingDmPeerIds = new Set<string>();

    for (const dm of spaces.dmChannels) {
      if (dm.peerId) existingDmPeerIds.add(dm.peerId);
      const isGroup = dm.channelType === 'group_dm';
      const isMuted = muted.has(dm.id);
      out.push({
        id: `dm:${dm.id}`,
        kind: isGroup ? 'group_dm' : 'dm',
        title: dm.name || (isGroup ? 'Grup Sohbeti' : 'Direkt Mesaj'),
        subtitle: isGroup ? 'Grup DM' : 'Direkt Mesaj',
        unreadCount: isMuted ? 0 : dm.unreadCount,
        mentioned: !isMuted && dm.mentioned,
        avatarHash: dm.avatarHash ?? null,
        icon: isGroup ? 'users' : 'chat',
        channel: dm,
        scoreHint: ui.activeDmId === dm.id ? -10 : dm.unreadCount > 0 ? 15 : 5,
      });
    }

    for (const [spaceId, chs] of Object.entries(spaces.channelsBySpace)) {
      const spName = spaceNameById.get(spaceId) || 'Sunucu';
      for (const ch of chs) {
        if (ch.channelType === 'category') continue;
        const isVoice = ch.channelType === 'voice';
        const isMuted = muted.has(ch.id);
        out.push({
          id: `ch:${ch.id}`,
          kind: isVoice ? 'voice' : 'text',
          title: ch.name,
          subtitle: spName,
          badge: isVoice ? 'SES' : undefined,
          unreadCount: isMuted ? 0 : ch.unreadCount,
          mentioned: !isMuted && ch.mentioned,
          icon: isVoice ? 'volume' : ch.channelType === 'announcement' ? 'megaphone' : 'hash',
          spaceId,
          channel: ch,
          scoreHint:
            ui.activeChannelId === ch.id
              ? -10
              : !isMuted && ch.mentioned
                ? 25
                : !isMuted && ch.unreadCount > 0
                  ? 12
                  : 0,
        });
      }
    }

    for (const sp of spaces.spaces) {
      out.push({
        id: `sp:${sp.id}`,
        kind: 'space',
        title: sp.name,
        subtitle: `${sp.memberCount ?? 0} üye · Sunucu`,
        avatarHash: sp.iconHash,
        icon: 'server',
        spaceId: sp.id,
        scoreHint: ui.activeSpaceId === sp.id ? -12 : -2,
      });
    }

    for (const f of friends) {
      if (f.status !== 'friends') continue;
      if (existingDmPeerIds.has(f.userId)) continue;
      const label = f.displayName || f.username;
      out.push({
        id: `fr:${f.userId}`,
        kind: 'friend',
        title: label,
        subtitle: `@${f.username} · Arkadaş`,
        avatarHash: f.avatarHash ?? null,
        icon: 'user',
        userId: f.userId,
        scoreHint: -4,
      });
    }

    return out;
  });

  const filteredEntries = $derived.by<SwitcherEntry[]>(() => {
    const raw = query.trim();
    let mode: 'all' | 'dm' | 'text' | 'voice' | 'space' = 'all';
    let q = raw;
    if (raw.startsWith('@')) {
      mode = 'dm';
      q = raw.slice(1).trim();
    } else if (raw.startsWith('#')) {
      mode = 'text';
      q = raw.slice(1).trim();
    } else if (raw.startsWith('!')) {
      mode = 'voice';
      q = raw.slice(1).trim();
    } else if (raw.startsWith('*')) {
      mode = 'space';
      q = raw.slice(1).trim();
    }

    const candidates = allEntries.filter((entry) => {
      if (mode === 'dm') return entry.kind === 'dm' || entry.kind === 'group_dm' || entry.kind === 'friend';
      if (mode === 'text') return entry.kind === 'text';
      if (mode === 'voice') return entry.kind === 'voice';
      if (mode === 'space') return entry.kind === 'space';
      return true;
    });

    if (!q) {
      return [...candidates]
        .sort((a, b) => b.scoreHint - a.scoreHint || a.title.localeCompare(b.title, 'tr'))
        .slice(0, 14);
    }

    const scored: Array<{ entry: SwitcherEntry; score: number }> = [];
    for (const entry of candidates) {
      const titleScore = fuzzyScore(entry.title, q);
      const subScore = fuzzyScore(entry.subtitle, q) * 0.65;
      const best = Math.max(titleScore, subScore);
      if (best > 0) {
        scored.push({ entry, score: best + entry.scoreHint * 0.35 });
      }
    }

    return scored
      .sort((a, b) => b.score - a.score || a.entry.title.localeCompare(b.entry.title, 'tr'))
      .slice(0, 14)
      .map((s) => s.entry);
  });

  $effect(() => {
    void filteredEntries;
    if (selectedIndex >= filteredEntries.length) {
      selectedIndex = Math.max(0, filteredEntries.length - 1);
    }
  });

  function scrollActiveIntoView() {
    void tick().then(() => {
      const el = listEl?.querySelector<HTMLElement>('.veil-qs-item.active');
      el?.scrollIntoView({ block: 'nearest' });
    });
  }

  async function selectEntry(entry: SwitcherEntry) {
    onClose();
    if (entry.kind === 'dm' || entry.kind === 'group_dm') {
      if (entry.channel) {
        spaceStore.unhideDm(entry.channel.id);
        uiStore.navigateDm(entry.channel.id);
      }
      return;
    }
    if (entry.kind === 'text' && entry.spaceId && entry.channel) {
      uiStore.navigate(entry.spaceId, entry.channel.id);
      return;
    }
    if (entry.kind === 'voice' && entry.spaceId && entry.channel) {
      uiStore.navigate(entry.spaceId, null);
      await mediaStore.joinVoice(entry.channel.id).catch((err) => {
        toastStore.error(humanizeError(err, 'Ses kanalına katılınamadı.'));
      });
      return;
    }
    if (entry.kind === 'space' && entry.spaceId) {
      await uiStore.navigateSpace(entry.spaceId);
      return;
    }
    if (entry.kind === 'friend' && entry.userId) {
      try {
        const dm = await spaceStore.openDirectMessage(entry.userId);
        uiStore.navigateDm(dm.id);
      } catch (err) {
        toastStore.error(humanizeError(err, 'Sohbet açılamadı.'));
      }
    }
  }

  function handleKeydown(e: KeyboardEvent) {
    if (e.key === 'Escape') {
      e.preventDefault();
      e.stopPropagation();
      onClose();
      return;
    }
    if (e.key === 'ArrowDown') {
      e.preventDefault();
      if (filteredEntries.length > 0) {
        selectedIndex = (selectedIndex + 1) % filteredEntries.length;
        scrollActiveIntoView();
      }
      return;
    }
    if (e.key === 'ArrowUp') {
      e.preventDefault();
      if (filteredEntries.length > 0) {
        selectedIndex = (selectedIndex - 1 + filteredEntries.length) % filteredEntries.length;
        scrollActiveIntoView();
      }
      return;
    }
    if (e.key === 'Enter') {
      e.preventDefault();
      const target = filteredEntries[selectedIndex];
      if (target) void selectEntry(target);
    }
  }
</script>

{#if open}
  <div
    class="veil-qs-backdrop"
    role="presentation"
    onmousedown={(e) => {
      if (e.target === e.currentTarget) onClose();
    }}
  >
    <div
      class="veil-qs-dialog"
      role="dialog"
      aria-modal="true"
      aria-label="Hızlı Geçiş"
      tabindex="-1"
      onkeydown={handleKeydown}
    >
      <div class="veil-qs-input-wrap">
        <span class="veil-qs-search-icon" aria-hidden="true">
          <Icon name="search" size={16} />
        </span>
        <input
          bind:this={inputEl}
          bind:value={query}
          type="text"
          class="veil-qs-input"
          placeholder="Nereye gitmek istersin? (@ kişi, # kanal, ! ses, * sunucu)"
          aria-label="Kanal, DM veya sunucu ara"
          autocomplete="off"
          spellcheck="false"
        />
        <kbd class="veil-qs-kbd">ESC</kbd>
      </div>

      <div class="veil-qs-list" bind:this={listEl} role="listbox" aria-label="Sonuçlar">
        {#if filteredEntries.length === 0}
          <div class="veil-qs-empty">Eşleşen kanal, kişi veya sunucu bulunamadı.</div>
        {:else}
          {#each filteredEntries as item, i (item.id)}
            <button
              type="button"
              role="option"
              aria-selected={i === selectedIndex}
              class="veil-qs-item"
              class:active={i === selectedIndex}
              onmouseenter={() => (selectedIndex = i)}
              onclick={() => void selectEntry(item)}
            >
              <span class="veil-qs-leading">
                {#if item.kind === 'dm' || item.kind === 'friend' || item.kind === 'space'}
                  <Avatar name={item.title} hash={item.avatarHash ?? null} size="sm" />
                {:else}
                  <span class="veil-qs-icon-box" class:voice={item.kind === 'voice'}>
                    <Icon name={item.icon} size={15} />
                  </span>
                {/if}
              </span>
              <span class="veil-qs-meta">
                <span class="veil-qs-title">{item.title}</span>
                <span class="veil-qs-sub">{item.subtitle}</span>
              </span>
              <span class="veil-qs-trailing">
                {#if item.badge}
                  <span class="veil-qs-tag">{item.badge}</span>
                {/if}
                {#if item.mentioned}
                  <span class="veil-badge">@</span>
                {:else if item.unreadCount && item.unreadCount > 0}
                  <span class="veil-badge">{item.unreadCount > 99 ? '99+' : item.unreadCount}</span>
                {/if}
              </span>
            </button>
          {/each}
        {/if}
      </div>

      <div class="veil-qs-footer">
        <span><kbd>↑</kbd><kbd>↓</kbd> Seç</span>
        <span><kbd>Enter</kbd> Git</span>
        <span><kbd>@</kbd> Kişiler <kbd>#</kbd> Kanallar <kbd>!</kbd> Ses</span>
      </div>
    </div>
  </div>
{/if}

<style>
  .veil-qs-backdrop {
    position: fixed;
    inset: 0;
    z-index: calc(var(--z-modal, 200) + 10);
    background: rgba(0, 0, 0, 0.58);
    display: flex;
    align-items: flex-start;
    justify-content: center;
    padding-top: min(14vh, 110px);
  }
  .veil-qs-dialog {
    width: min(540px, calc(100vw - 32px));
    background: #11141a;
    border: 1px solid #222732;
    border-radius: 12px;
    box-shadow: 0 20px 50px rgba(0, 0, 0, 0.65);
    overflow: hidden;
    display: flex;
    flex-direction: column;
  }
  .veil-qs-input-wrap {
    display: flex;
    align-items: center;
    gap: 10px;
    padding: 12px 14px;
    border-bottom: 1px solid #1e232d;
    background: #0e1116;
  }
  .veil-qs-search-icon {
    color: #10b981;
    display: inline-flex;
    flex-shrink: 0;
  }
  .veil-qs-input {
    flex: 1;
    min-width: 0;
    background: transparent;
    border: none;
    outline: none;
    color: #f3f4f6;
    font-size: 14px;
    font-weight: 500;
  }
  .veil-qs-input::placeholder {
    color: #6b7280;
  }
  .veil-qs-kbd {
    font-size: 10px;
    font-weight: 600;
    color: #9ca3af;
    background: #181c24;
    border: 1px solid #262c38;
    border-radius: 5px;
    padding: 2px 6px;
    flex-shrink: 0;
  }
  .veil-qs-list {
    max-height: 360px;
    overflow-y: auto;
    padding: 6px;
    display: flex;
    flex-direction: column;
    gap: 2px;
  }
  .veil-qs-empty {
    padding: 28px 16px;
    text-align: center;
    font-size: 13px;
    color: #6b7280;
  }
  .veil-qs-item {
    display: flex;
    align-items: center;
    gap: 10px;
    width: 100%;
    padding: 8px 10px;
    border: 1px solid transparent;
    border-radius: 8px;
    background: transparent;
    color: #d1d5db;
    text-align: left;
    cursor: pointer;
  }
  .veil-qs-item.active,
  .veil-qs-item:hover {
    background: #1a1f28;
    border-color: rgba(16, 185, 129, 0.35);
    color: #ffffff;
  }
  .veil-qs-leading {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    flex-shrink: 0;
  }
  .veil-qs-icon-box {
    width: 24px;
    height: 24px;
    border-radius: 6px;
    background: #14181f;
    border: 1px solid #222732;
    color: #9ca3af;
    display: inline-flex;
    align-items: center;
    justify-content: center;
  }
  .veil-qs-icon-box.voice {
    color: #10b981;
  }
  .veil-qs-meta {
    flex: 1;
    min-width: 0;
    display: flex;
    align-items: baseline;
    gap: 8px;
  }
  .veil-qs-title {
    font-size: 13.5px;
    font-weight: 600;
    color: #f3f4f6;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .veil-qs-sub {
    font-size: 11.5px;
    color: #6b7280;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .veil-qs-trailing {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    flex-shrink: 0;
  }
  .veil-qs-tag {
    font-size: 10px;
    font-weight: 700;
    letter-spacing: 0.04em;
    color: #10b981;
    background: rgba(16, 185, 129, 0.12);
    border: 1px solid rgba(16, 185, 129, 0.28);
    border-radius: 4px;
    padding: 1px 5px;
  }
  .veil-qs-footer {
    display: flex;
    align-items: center;
    gap: 14px;
    padding: 8px 14px;
    border-top: 1px solid #1e232d;
    background: #0e1116;
    font-size: 11px;
    color: #6b7280;
  }
  .veil-qs-footer kbd {
    font-size: 10px;
    color: #d1d5db;
    background: #181c24;
    border: 1px solid #262c38;
    border-radius: 4px;
    padding: 1px 4px;
    margin-right: 3px;
  }
</style>
