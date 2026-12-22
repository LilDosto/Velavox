<script lang="ts" module>
  const dayDateFormatter = new Intl.DateTimeFormat('tr-TR', {
    year: 'numeric',
    month: 'long',
    day: 'numeric',
  });

  function dayKey(d: Date): number {
    return d.getFullYear() * 10000 + d.getMonth() * 100 + d.getDate();
  }
</script>

<script lang="ts">
  import { onMount, tick, untrack } from 'svelte';
  import { messageStore, chatAtBottom } from '$lib/stores/messages';
  import { spaceStore } from '$lib/stores/spaces';
  import { authStore } from '$lib/stores/auth';
  import { notificationStore } from '$lib/stores/notifications';
  import { messageApi } from '$lib/api/tauri';
  import MessageItem from './MessageItem.svelte';
  import type { Message } from '$lib/stores/messages';

  let { channelId, channelName = 'kanal' } = $props<{ channelId: string; channelName?: string }>();

  // Kanal adı UUID'ye benziyorsa (kanal bilgisi henüz yüklenmediyse) ham kimlik
  // yerine okunabilir etiket göster — ad yüklenince otomatik güncellenir.
  const safeName = $derived(
    channelName && channelName.length === 36 && channelName.includes('-')
      ? 'kanal'
      : (channelName || 'kanal')
  );

  const auth = $derived($authStore);
  const store = $derived($messageStore);
  const rawMessages = $derived(store.byChannel[channelId] ?? []);
  const messages = $derived(rawMessages.filter(m => !m.deletedAt));
  const hasMore = $derived(store.hasMore[channelId] ?? false);

  let scrollEl = $state<HTMLDivElement | null>(null);
  let messagesInnerEl = $state<HTMLDivElement | null>(null);
  let isAtBottom = $state(true);
  let isPinnedToBottom = $state(true);
  $effect(() => {
    chatAtBottom.set(isAtBottom);
  });
  let lastScrollTop = 0;
  let loadingOlder = false;
  let lastScrolledChannelId: string | null = null;
  let lastTailMessageId: string | null = null;
  let lastMessageCount = 0;
  let firstUnreadMessageId = $state<string | null>(null);
  let capturedAnchorChannel: string | null = null;
  let capturedUnreadCount = 0;
  let capturedLastReadId: string | null = null;
  let resolvedAnchorChannel: string | null = null;
  let lastMarkedKey = '';
  // Unread arrivals while the user is scrolled up. Drives the "Yeni mesajlar"
  // label; 0 means the jump control is a neutral "En alta in".
  let unreadWhileAway = $state(0);
  const BOTTOM_TOLERANCE_PX = 100;

  function isWindowActive(): boolean {
    if (typeof document === 'undefined') return true;
    return document.hasFocus() && document.visibilityState === 'visible';
  }

  function findUnreadAnchor(msgs: Message[], unreadCount: number, lastReadMessageId?: string | null): string | null {
    if (msgs.length === 0) return null;
    const selfId = auth.identity?.id ?? null;
    const isOwnMsg = (m: Message) => Boolean(m.isOwn || m.senderId === 'self' || (selfId && m.senderId === selfId));
    if (lastReadMessageId) {
      const idx = msgs.findIndex(m => m.id === lastReadMessageId);
      if (idx >= 0) {
        for (let i = idx + 1; i < msgs.length; i++) {
          if (!isOwnMsg(msgs[i])) return msgs[i].id;
        }
        return null;
      }
    }
    if (!unreadCount) return null;
    let remaining = unreadCount;
    let anchor: string | null = null;
    for (let i = msgs.length - 1; i >= 0 && remaining > 0; i--) {
      if (!isOwnMsg(msgs[i])) {
        anchor = msgs[i].id;
        remaining -= 1;
      }
    }
    return anchor;
  }

  function markChannelReadIfActive() {
    if (!isWindowActive() || !isAtBottom) return;
    if (resolvedAnchorChannel !== channelId && (capturedUnreadCount > 0 || capturedLastReadId)) {
      return;
    }
    const tailId = messages.length > 0 ? messages[messages.length - 1].id : null;
    const key = `${channelId}:${tailId ?? 'none'}`;
    if (key === lastMarkedKey) return;
    lastMarkedKey = key;
    spaceStore.markRead(channelId, tailId);
    notificationStore.markChannelRead(channelId);
    void messageApi.markAsRead(channelId, tailId).catch(() => {});
  }

  function loadMoreOlder() {
    if (!scrollEl || loadingOlder) return;
    const oldest = messages[0]?.id;
    if (!oldest) return;
    loadingOlder = true;
    const prevScrollHeight = scrollEl.scrollHeight;
    const prevScrollTop = scrollEl.scrollTop;
    Promise.resolve(messageStore.loadMessages(channelId, oldest))
      .then(() => tick())
      .then(() => {
        if (!scrollEl) return;
        const delta = scrollEl.scrollHeight - prevScrollHeight;
        if (delta > 0) {
          scrollEl.scrollTop = prevScrollTop + delta;
        }
      })
      .finally(() => {
        loadingOlder = false;
      });
  }

  function measureBottom(): boolean {
    const el = scrollEl;
    if (!el) return true;
    return el.scrollHeight - el.scrollTop - el.clientHeight <= BOTTOM_TOLERANCE_PX;
  }

  function settleAtBottom() {
    isAtBottom = measureBottom();
    isPinnedToBottom = isAtBottom;
    if (isAtBottom) {
      unreadWhileAway = 0;
      markChannelReadIfActive();
    }
  }

  function pinToBottom() {
    if (!scrollEl) return;
    scrollEl.scrollTop = scrollEl.scrollHeight;
    lastScrollTop = scrollEl.scrollTop;
    isAtBottom = true;
    isPinnedToBottom = true;
    unreadWhileAway = 0;
    markChannelReadIfActive();
  }

  onMount(() => {
    tick().then(() => requestAnimationFrame(() => pinToBottom()));
    if (typeof ResizeObserver === 'undefined') return;
    const el = scrollEl;
    const inner = messagesInnerEl;
    if (!el) return;
    const ro = new ResizeObserver(() => {
      if (isPinnedToBottom) {
        pinToBottom();
      } else {
        settleAtBottom();
      }
    });
    ro.observe(el);
    if (inner) ro.observe(inner);
    return () => ro.disconnect();
  });

  function isOwnTail(): boolean {
    if (messages.length === 0) return false;
    const tail = messages[messages.length - 1];
    const selfId = auth.identity?.id ?? null;
    return Boolean(tail?.isOwn || tail?.senderId === 'self' || (selfId && tail?.senderId === selfId));
  }

  // Auto-scroll when switching channels / initial load (instant) or when a new message arrives while at bottom
  $effect(() => {
    const ch = channelId;
    const count = messages.length;
    const tailId = count > 0 ? messages[count - 1].id : null;
    if (!scrollEl) return;

    if (ch !== lastScrolledChannelId) {
      lastScrolledChannelId = ch;
      lastTailMessageId = tailId;
      lastMessageCount = count;
      isAtBottom = true;
      isPinnedToBottom = true;
      lastScrollTop = 0;
      unreadWhileAway = 0;
      loadingOlder = false;
      lastMarkedKey = '';
      if (ch !== capturedAnchorChannel) {
        capturedAnchorChannel = ch;
        resolvedAnchorChannel = null;
        firstUnreadMessageId = null;
        const activeChInfo = untrack(() => {
          const sp = $spaceStore;
          return (
            sp.dmChannels.find(c => c.id === ch) ??
            Object.values(sp.channelsBySpace).flat().find(c => c.id === ch)
          );
        });
        capturedUnreadCount = activeChInfo?.unreadCount ?? 0;
        capturedLastReadId = activeChInfo?.lastReadMessageId ?? null;
      }
      if (count > 0 && resolvedAnchorChannel !== ch) {
        resolvedAnchorChannel = ch;
        firstUnreadMessageId = findUnreadAnchor(messages, capturedUnreadCount, capturedLastReadId);
      }
      tick().then(() => requestAnimationFrame(() => pinToBottom()));
      return;
    }

    if (count > 0 && resolvedAnchorChannel !== ch) {
      resolvedAnchorChannel = ch;
      firstUnreadMessageId = findUnreadAnchor(messages, capturedUnreadCount, capturedLastReadId);
    }

    const shrank = count < lastMessageCount;
    lastMessageCount = count;

    if (tailId && tailId !== lastTailMessageId) {
      lastTailMessageId = tailId;
      if (shrank) {
        // A delete/tombstone changed the tail: never treat it as a new message.
        tick().then(settleAtBottom);
      } else if (isPinnedToBottom || isOwnTail()) {
        firstUnreadMessageId = null;
        tick().then(() => requestAnimationFrame(() => pinToBottom()));
      } else {
        const selfId = auth.identity?.id ?? null;
        const tail = messages[count - 1];
        if (!(tail?.isOwn || tail?.senderId === 'self' || (selfId && tail?.senderId === selfId))) {
          unreadWhileAway += 1;
          if (!firstUnreadMessageId && tail) {
            firstUnreadMessageId = tail.id;
          }
        }
      }
    } else if (shrank) {
      tick().then(settleAtBottom);
    }
  });

  function onScroll() {
    if (!scrollEl) return;
    const { scrollTop } = scrollEl;
    const distance = scrollEl.scrollHeight - scrollTop - scrollEl.clientHeight;
    // Content growth fires passive scroll events without moving upward; only a
    // real upward user gesture should release the pin.
    if (scrollTop < lastScrollTop - 2 && distance > BOTTOM_TOLERANCE_PX) {
      isPinnedToBottom = false;
    }
    if (distance <= BOTTOM_TOLERANCE_PX) {
      isPinnedToBottom = true;
    }
    lastScrollTop = scrollTop;
    isAtBottom = measureBottom();
    if (isAtBottom) {
      unreadWhileAway = 0;
      markChannelReadIfActive();
    }

    // Load more when scrolled to top (guarded to prevent overlapping IPC bursts)
    if (scrollTop < 100 && hasMore && !loadingOlder) {
      loadMoreOlder();
    }
  }

  interface RenderedMessageItem {
    msg: Message;
    showDivider: boolean;
    dayText: string;
    grouped: boolean;
    groupStart: boolean;
    isOwn: boolean;
  }

  // Single O(n) pass for day dividers, message grouping, and ownership flags
  const renderedItems = $derived.by<RenderedMessageItem[]>(() => {
    const len = messages.length;
    if (len === 0) return [];

    const selfId = auth.identity?.id ?? null;
    const today = new Date();
    const todayKey = dayKey(today);
    const yesterday = new Date(today.getFullYear(), today.getMonth(), today.getDate() - 1);
    const yesterdayKey = dayKey(yesterday);

    const out: RenderedMessageItem[] = new Array(len);
    let prevDayKey = -1;
    let prevSender = '';
    let prevTs = 0;

    for (let i = 0; i < len; i++) {
      const msg = messages[i];
      const d = new Date(msg.createdAt * 1000);
      const dk = dayKey(d);
      const showDivider = i === 0 || dk !== prevDayKey;

      let dayText = '';
      if (showDivider) {
        if (dk === todayKey) dayText = 'Bugün';
        else if (dk === yesterdayKey) dayText = 'Dün';
        else dayText = dayDateFormatter.format(d);
      }

      const isOwn = Boolean(msg.isOwn || (selfId && msg.senderId === selfId) || msg.senderId === 'self');
      const effectiveSender = isOwn ? (selfId || 'self') : msg.senderId;

      const grouped =
        i > 0 &&
        !showDivider &&
        !msg.replyToId &&
        effectiveSender === prevSender &&
        Math.abs(msg.createdAt - prevTs) < 300;

      const groupStart = i > 0 && !grouped && !showDivider;

      out[i] = { msg, showDivider, dayText, grouped, groupStart, isOwn };
      prevDayKey = dk;
      prevSender = effectiveSender;
      prevTs = msg.createdAt;
    }

    return out;
  });
</script>

<div
  class="veil-messages veil-selectable"
  bind:this={scrollEl}
  onscroll={onScroll}
  role="log"
  aria-label="Mesajlar"
  aria-live="polite"
>
  <div class="veil-messages-inner" bind:this={messagesInnerEl}>
  {#if hasMore}
    <div class="veil-load-more">
      <button
        class="btn btn-secondary btn-sm"
        onclick={loadMoreOlder}
      >
        Daha fazla yükle
      </button>
    </div>
  {/if}

  <!-- Welcome message for empty channel -->
  {#if messages.length === 0}
    <div class="veil-channel-welcome">
      <div class="veil-welcome-icon" aria-hidden="true">
        <svg width="40" height="40" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">
          <path d="M21 11.5a8.5 8.5 0 0 1-8.5 8.5c-1.5 0-3-.4-4.2-1.1L3 20l1.1-5.3a8.5 8.5 0 1 1 16.9-3.2Z"/>
          <path d="M8 11.5h.01M12 11.5h.01M16 11.5h.01"/>
        </svg>
      </div>
      <h3>Burası #{safeName} kanalının başlangıcı</h3>
      <p>İlk mesajı sen gönder — sohbeti başlat! 💬</p>
    </div>
  {/if}

  {#each renderedItems as item (item.msg.localKey ?? item.msg.id)}
    {#if item.showDivider}
      <div class="veil-day-divider" role="separator" aria-label={item.dayText}>
        {item.dayText}
      </div>
    {/if}

    {#if firstUnreadMessageId === item.msg.id}
      <div class="veil-unread-divider" role="separator" aria-label="Okunmamış yeni mesajlar">
        <span>YENİ</span>
      </div>
    {/if}

    <MessageItem
      message={item.msg}
      grouped={item.grouped}
      groupStart={item.groupStart}
      isOwn={item.isOwn}
    />
  {/each}
  </div>
</div>

<!-- Scroll-to-bottom button -->
{#if !isAtBottom && messages.length > 0}
  <button
    class="veil-scroll-bottom"
    class:has-new={unreadWhileAway > 0}
    onclick={() => {
      unreadWhileAway = 0;
      firstUnreadMessageId = null;
      spaceStore.markRead(channelId);
      scrollEl?.scrollTo({ top: scrollEl.scrollHeight, behavior: 'smooth' });
      isPinnedToBottom = true;
      tick().then(() => setTimeout(settleAtBottom, 220));
    }}
    aria-label={unreadWhileAway > 0 ? `${unreadWhileAway} yeni mesaj — en alta git` : 'En alta git'}
  >
    {#if unreadWhileAway > 0}
      ↓ Yeni mesajlar var — Aşağı in ({unreadWhileAway})
    {:else}
      En alta in
    {/if}
  </button>
{/if}

<style>
  .veil-unread-divider {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 4px var(--space-4);
    margin: 4px 0;
  }
  .veil-unread-divider::before,
  .veil-unread-divider::after {
    content: '';
    flex: 1;
    height: 1px;
    background: #ef4444;
    opacity: 0.75;
  }
  .veil-unread-divider span {
    font-size: 10px;
    font-weight: 800;
    letter-spacing: 0.06em;
    color: #ef4444;
    background: rgba(239, 68, 68, 0.12);
    border: 1px solid rgba(239, 68, 68, 0.35);
    border-radius: 999px;
    padding: 1px 8px;
    line-height: 1.4;
  }
  .veil-load-more {
    display: flex;
    justify-content: center;
    padding: var(--space-4);
  }
  .veil-channel-welcome {
    display: flex;
    flex-direction: column;
    gap: 0.5rem;
    padding: var(--space-8) var(--space-6);
    color: var(--veil-text-muted);
  }
  .veil-welcome-icon {
    color: var(--veil-brand);
    background: var(--veil-brand-subtle);
    width: 72px;
    height: 72px;
    border-radius: var(--radius-2xl);
    display: flex;
    align-items: center;
    justify-content: center;
    margin-bottom: var(--space-1);
  }
  .veil-channel-welcome h3 {
    font-size: var(--text-xl);
    font-weight: 700;
    color: var(--veil-text-primary);
  }
  .veil-scroll-bottom {
    position: absolute;
    bottom: 5rem;
    left: 50%;
    transform: translateX(-50%);
    background: var(--veil-brand);
    color: #fff;
    border: none;
    border-radius: var(--radius-full);
    padding: var(--space-2) var(--space-4);
    font-size: var(--text-sm);
    font-weight: 600;
    cursor: pointer;
    box-shadow: var(--shadow-md);
    transition: transform var(--t-fast), opacity var(--t-fast);
  }
  .veil-scroll-bottom:hover { transform: translateX(-50%) scale(1.05); }
</style>
