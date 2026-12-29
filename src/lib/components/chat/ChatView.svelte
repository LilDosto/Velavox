<script lang="ts">
  import { onMount, tick, untrack } from 'svelte';
  import { get } from 'svelte/store';
  import { getCurrentWebview } from '@tauri-apps/api/webview';
  import { messageStore, chatAtBottom } from '$lib/stores/messages';
  import { permissionsStore } from '$lib/stores/permissions';
  import { spaceStore } from '$lib/stores/spaces';
  import { uiStore } from '$lib/stores/ui';
  import { authStore } from '$lib/stores/auth';
  import { notificationStore, toastStore, unreadNotificationCount } from '$lib/stores/notifications';
  import { isChannelPrivate } from '$lib/utils/permissions';
  import { humanizeError } from '$lib/utils/humanizeError';
  import {
    isCallStageActiveInView,
    resolveCallSidebarVisibility,
  } from '$lib/utils/callSidebarVisibility';
  import NotificationCenter from '../ui/NotificationCenter.svelte';
  import MessageList from './MessageList.svelte';
  import MessageInput from './MessageInput.svelte';
  import TypingIndicator from './TypingIndicator.svelte';
  import { invoke } from '@tauri-apps/api/core';
  import { mediaStore } from '$lib/stores/media';
  import { callStore } from '$lib/stores/call';
  import { friendsStore } from '$lib/stores/friends';
  import { socialApi, messageApi, type UserProfileInfo } from '$lib/api/tauri';
  import Avatar from '../ui/Avatar.svelte';
  import Icon from '../ui/Icon.svelte';
  import type { Message } from '$lib/stores/messages';

  let videoCallModPromise: Promise<typeof import('../media/VideoCall.svelte')> | null = null;
  function loadVideoCall() {
    return (videoCallModPromise ??= import('../media/VideoCall.svelte'));
  }

  let { channelId, isDm = false } = $props<{ channelId: string; isDm?: boolean }>();

  const messages = $derived($messageStore);
  const auth = $derived($authStore);
  const spaces = $derived($spaceStore);
  const ui = $derived($uiStore);
  const media = $derived($mediaStore);
  const friends = $derived($friendsStore);
  const permCache = permissionsStore.cache;

  const currentChannel = $derived(
    isDm
      ? spaces.dmChannels.find(c => c.id === channelId)
      : Object.values(spaces.channelsBySpace).flat().find(c => c.id === channelId)
  );

  const isGroupDm = $derived(currentChannel?.channelType === 'group_dm');
  const isVoiceChannel = $derived(currentChannel?.channelType === 'voice');
  $effect(() => {
    if (channelId) notificationStore.markChannelRead(channelId);
  });

  const isCurrentChannelPrivate = $derived(!isDm && isChannelPrivate(currentChannel, $permCache.roles));
  const isInThisDmCall = $derived(isDm && media.isInCall && media.channelId === channelId);
  const isInThisVoiceCall = $derived(isVoiceChannel && media.isInCall && media.channelId === channelId);
  const isCallStageActiveHere = $derived(
    isCallStageActiveInView({
      isInCall: media.isInCall,
      callChannelId: media.channelId,
      activeViewChannelId: channelId,
    })
  );
  const effectiveShowDmProfile = $derived(
    resolveCallSidebarVisibility({
      persistedOpen: ui.showDmProfile,
      isCallStageActive: isCallStageActiveHere,
      activeCallChannelId: media.channelId,
      override: ui.callSidebarOverride,
    })
  );
  const effectiveShowVoiceMembers = $derived(
    resolveCallSidebarVisibility({
      persistedOpen: ui.showVoiceMemberList,
      isCallStageActive: isCallStageActiveHere,
      activeCallChannelId: media.channelId,
      override: ui.callSidebarOverride,
    })
  );
  const effectiveShowMembers = $derived(
    resolveCallSidebarVisibility({
      persistedOpen: ui.showMemberList,
      isCallStageActive: isCallStageActiveHere,
      activeCallChannelId: media.channelId,
      override: ui.callSidebarOverride,
    })
  );
  let voiceChatOpen = $state(false);
  let dragActive = $state(false);
  let lastNativeDropAt = 0;
  $effect(() => {
    void channelId;
    voiceChatOpen = false;
  });
  onMount(() => {
    let destroyed = false;
    let unlisten: (() => void) | undefined;
    void getCurrentWebview().onDragDropEvent((event) => {
      if (destroyed) return;
      if (event.payload.type === 'enter' || event.payload.type === 'over') dragActive = true;
      else if (event.payload.type === 'leave') dragActive = false;
      else if (event.payload.type === 'drop') {
        dragActive = false;
        const now = Date.now();
        if (now - lastNativeDropAt < 800) return;
        lastNativeDropAt = now;
        const paths = event.payload.paths ?? [];
        if (paths.length) window.dispatchEvent(new CustomEvent('ldchat:files-dropped', { detail: paths }));
      }
    }).then((fn) => {
      if (destroyed) {
        try { fn(); } catch { /* best effort */ }
      } else {
        unlisten = fn;
      }
    }).catch(() => {});
    return () => {
      destroyed = true;
      unlisten?.();
    };
  });

  const channelMessages = $derived(messages.byChannel[channelId] ?? []);
  const currentSpaceName = $derived(
    spaces.spaces.find(s => s.id === ui.activeSpaceId)?.name ?? 'Sunucu'
  );
  const channelTopic = $derived(currentChannel?.topic?.trim() ?? '');

  // 1:1 DM'de karşı kullanıcıyı önce kesin `peerId` üzerinden çöz (isim çakışmasından kaçın)
  const peerFriend = $derived.by(() => {
    if (!isDm || isGroupDm || !currentChannel) return null;
    if (currentChannel.peerId) {
      const byId = friends.friends.find(f => f.userId === currentChannel.peerId);
      if (byId) return byId;
    }
    if (currentChannel.name) {
      return (
        friends.friends.find(
          f =>
            f.displayName === currentChannel.name ||
            f.username === currentChannel.name ||
            `@${f.username}` === currentChannel.name
        ) ?? null
      );
    }
    return null;
  });

  // Arkadaş listesinde olmayan 1:1 DM muhatapları için profil önbelleği
  let fetchedPeerProfile = $state<UserProfileInfo | null>(null);

  $effect(() => {
    const pid = isDm && !isGroupDm ? (currentChannel?.peerId ?? null) : null;
    if (!pid || peerFriend) {
      fetchedPeerProfile = null;
      return;
    }
    let cancelled = false;
    socialApi
      .getUserProfile(pid)
      .then(profile => {
        if (!cancelled) fetchedPeerProfile = profile;
      })
      .catch(() => {
        if (!cancelled) fetchedPeerProfile = null;
      });
    return () => {
      cancelled = true;
    };
  });

  const peerUserId = $derived(
    currentChannel?.peerId || peerFriend?.userId || fetchedPeerProfile?.userId || ''
  );
  const peerDisplayName = $derived(
    peerFriend?.displayName ||
      fetchedPeerProfile?.displayName ||
      currentChannel?.name ||
      'Direkt Mesaj'
  );
  const peerUsername = $derived(
    peerFriend?.username || fetchedPeerProfile?.username || ''
  );
  const peerAvatarHash = $derived(
    peerFriend?.avatarHash ?? fetchedPeerProfile?.avatarHash ?? currentChannel?.avatarHash ?? null
  );
  const peerPresence = $derived.by(() => {
    const raw =
      peerFriend?.onlineStatus ||
      fetchedPeerProfile?.onlineStatus ||
      currentChannel?.onlineStatus ||
      'offline';
    return (raw === 'invisible' ? 'offline' : raw) as 'online' | 'away' | 'dnd' | 'offline';
  });

  const inputPlaceholder = $derived.by(() => {
    if (isDm && !isGroupDm) {
      return `@${peerUsername || peerDisplayName} kişisine mesaj gönder`;
    }
    if (isGroupDm) {
      return `${currentChannel?.name ?? 'Grup'} grubuna mesaj gönder`;
    }
    return currentChannel ? `#${currentChannel.name} kanalına mesaj yaz` : 'Mesaj yaz...';
  });

  function openPeerProfile() {
    if (!peerUserId) return;
    uiStore.openModal('user-profile', {
      userId: peerUserId,
      username: peerUsername || peerDisplayName,
      displayName: peerDisplayName,
      avatarHash: peerAvatarHash,
      onlineStatus: peerPresence,
    });
  }

  let loading = $state(false);
  let joiningVoice = $state(false);

  // Header panelleri: arama + sabitlenmiş mesajlar
  let searchOpen = $state(false);
  let searchQuery = $state('');
  let searchResults = $state<Message[]>([]);
  let searchBusy = $state(false);
  let searchDone = $state(false);
  let pinnedOpen = $state(false);
  let pinnedList = $state<Message[]>([]);
  let pinnedBusy = $state(false);
  let notifOpen = $state(false);
  let topicOpen = $state(false);
  let lastResetChannelId = $state<string | null>(null);
  let unreadBannerChannelId = $state<string | null>(null);
  let unreadBannerCount = $state(0);
  let unreadBannerSinceTs = $state<number | null>(null);

  function formatUnreadSince(tsSec: number | null): string {
    if (!tsSec) return 'Bugün';
    const d = new Date(tsSec * 1000);
    const dd = String(d.getDate()).padStart(2, '0');
    const mm = String(d.getMonth() + 1).padStart(2, '0');
    const yyyy = d.getFullYear();
    const hh = String(d.getHours()).padStart(2, '0');
    const min = String(d.getMinutes()).padStart(2, '0');
    return `${dd}.${mm}.${yyyy} ${hh}:${min}`;
  }

  function isWindowActive(): boolean {
    if (typeof document === 'undefined') return true;
    return document.hasFocus() && document.visibilityState === 'visible';
  }

  function markChannelReadIfActive(cid: string) {
    if (!cid || isVoiceChannel || !isWindowActive() || !get(chatAtBottom)) return;
    const msgs = $messageStore.byChannel[cid] ?? [];
    const lastId = msgs.length > 0 ? msgs[msgs.length - 1]?.id ?? null : null;
    if (cid === channelId) {
      unreadBannerCount = 0;
      unreadBannerSinceTs = null;
    }
    spaceStore.markRead(cid, lastId);
    notificationStore.markChannelRead(cid);
    void messageApi.markAsRead(cid, lastId).catch(() => {});
  }

  function dismissUnreadBanner() {
    unreadBannerCount = 0;
    unreadBannerSinceTs = null;
    if (channelId) {
      const msgs = $messageStore.byChannel[channelId] ?? [];
      const lastId = msgs.length > 0 ? msgs[msgs.length - 1]?.id ?? null : null;
      spaceStore.markRead(channelId, lastId);
      notificationStore.markChannelRead(channelId);
      void messageApi.markAsRead(channelId, lastId).catch(() => {});
    }
  }

  $effect(() => {
    const ch = channelId;
    if (ch !== lastResetChannelId) {
      lastResetChannelId = ch;
      searchOpen = false;
      searchQuery = '';
      searchResults = [];
      searchDone = false;
      pinnedOpen = false;
      pinnedList = [];
      notifOpen = false;
      topicOpen = false;

      unreadBannerChannelId = ch;
      const initialUnread = untrack(() => (!isVoiceChannel ? (currentChannel?.unreadCount ?? 0) : 0));
      unreadBannerCount = initialUnread;
      unreadBannerSinceTs = null;
    }
  });

  $effect(() => {
    if (!channelId || isVoiceChannel || !auth.isAuthenticated) {
      unreadBannerCount = 0;
      unreadBannerSinceTs = null;
      return;
    }
    if (
      unreadBannerChannelId === channelId &&
      unreadBannerCount > 0 &&
      (currentChannel?.unreadCount ?? 0) === 0
    ) {
      unreadBannerCount = 0;
      unreadBannerSinceTs = null;
    }
  });

  $effect(() => {
    if (
      unreadBannerChannelId === channelId &&
      unreadBannerCount > 0 &&
      unreadBannerSinceTs === null &&
      channelMessages.length > 0
    ) {
      const idx = Math.max(0, channelMessages.length - unreadBannerCount);
      unreadBannerSinceTs = channelMessages[idx]?.createdAt ?? channelMessages[0]?.createdAt ?? null;
    }
  });

  async function runSearch() {
    const q = searchQuery.trim();
    if (q.length < 2 || searchBusy) return;
    searchBusy = true;
    searchDone = true;
    try {
      searchResults = await invoke<Message[]>('search_messages', {
        channelId,
        query: q,
        limit: 25,
      });
    } catch {
      searchResults = [];
    } finally {
      searchBusy = false;
    }
  }

  async function openPinned() {
    pinnedOpen = !pinnedOpen;
    if (pinnedOpen && !pinnedBusy) {
      pinnedBusy = true;
      try {
        pinnedList = await invoke<Message[]>('get_pinned_messages', { channelId });
      } catch {
        pinnedList = [];
      } finally {
        pinnedBusy = false;
      }
    }
  }

  function goToMessage(msg: Message) {
    searchOpen = false;
    const targetChannelId = msg.channelId || channelId;
    const switching = Boolean(msg.channelId && msg.channelId !== channelId);
    if (switching) {
      uiStore.navigate(ui.activeSpaceId, msg.channelId);
    }
    setTimeout(() => {
      window.dispatchEvent(
        new CustomEvent('velavox:scroll-to-message', {
          detail: { channelId: targetChannelId, messageId: msg.id },
        }),
      );
    }, switching ? 250 : 0);
  }

  $effect(() => {
    const ch = channelId;
    const voice = isVoiceChannel;
    const dm = isDm;
    if (!ch) return;
    untrack(() => {
      if (!voice) {
        void messageStore.loadMessages(ch).then(() => {
          if (channelId === ch) {
            queueMicrotask(() => markChannelReadIfActive(ch));
          }
        });
      }
      if (!currentChannel) {
        const spaceId = ui.activeSpaceId;
        if (!dm && spaceId) {
          void spaceStore.loadChannels(spaceId);
        } else if (dm) {
          void spaceStore.loadDms();
        }
      }
    });
  });

  $effect(() => {
    const onWindowFocus = () => {
      if (channelId && !isVoiceChannel) {
        markChannelReadIfActive(channelId);
      }
    };
    window.addEventListener('focus', onWindowFocus);
    return () => {
      window.removeEventListener('focus', onWindowFocus);
    };
  });

  onMount(async () => {
    const initialCh = channelId;
    if (!isVoiceChannel) {
      await messageStore.loadMessages(initialCh);
      markChannelReadIfActive(initialCh);
    }
    if (!currentChannel) {
      if (!isDm && ui.activeSpaceId) {
        await spaceStore.loadChannels(ui.activeSpaceId);
      } else if (isDm) {
        await spaceStore.loadDms();
      }
    }
  });

  async function handleJoinVoice(withCamera = false) {
    if (joiningVoice) return;
    joiningVoice = true;
    const timeout = new Promise<never>((_, reject) =>
      setTimeout(() => reject(new Error('Bağlantı zaman aşımına uğradı.')), 20000)
    );
    try {
      if (media.isInCall && media.channelId !== channelId) {
        await Promise.race([mediaStore.switchVoiceChannel(channelId, withCamera), timeout]);
      } else {
        await Promise.race([mediaStore.joinVoice(channelId, withCamera), timeout]);
      }
    } catch (err) {
      const msg = String(err);
      if (!msg.includes('Client initiated disconnect') && !msg.includes('cancelled')) {
        toastStore.error(humanizeError(err, 'Ses kanalına katılınamadı.'));
      }
    } finally {
      joiningVoice = false;
    }
  }

  async function handleDmCall(withCamera: boolean) {
    if (joiningVoice) return;
    if (media.isInCall && media.channelId === channelId) {
      if (withCamera) {
        await mediaStore.toggleCamera();
      }
      return;
    }
    joiningVoice = true;
    callStageMode = 'split';
    try {
      let started = true;
      if (isDm && !isGroupDm) {
        if (!peerUserId) {
          toastStore.error('Arama yapılacak kullanıcı bulunamadı.');
          return;
        }
        started = await mediaStore.startDirectCall(peerUserId, channelId, { video: withCamera });
      } else if (media.isInCall) {
        started = await mediaStore.switchVoiceChannel(channelId, withCamera);
      } else {
        started = await mediaStore.joinVoice(channelId, withCamera);
      }
      if (started) {
        toastStore.success(withCamera ? 'Görüntülü arama başlatıldı.' : 'Sesli arama başlatıldı.');
      }
    } catch (err) {
      const msg = String(err);
      if (!msg.includes('Client initiated disconnect') && !msg.includes('cancelled')) {
        toastStore.error(humanizeError(err, 'Arama başlatılamadı.'));
      }
    } finally {
      joiningVoice = false;
    }
  }

  async function handleLeaveDmCall() {
    callStore.end();
    callStageMode = 'split';
  }

  async function clearHistory() {
    if (!channelId) return;
    const ok = await uiStore.confirm(
      'Bu kanaldaki tüm mesajları silmek istediğine emin misin? Bu işlem geri alınamaz.',
      { title: 'Sohbeti Temizle', confirmLabel: 'Tümünü Sil', danger: true }
    );
    if (!ok) return;
    try {
      await messageStore.clearChannel(channelId);
      toastStore.success('Sohbet geçmişi temizlendi.');
    } catch (err) {
      toastStore.error(humanizeError(err, 'Sohbet geçmişi temizlenemedi.'));
    }
  }

  let callStageMode = $state<'full' | 'split'>('split');

  const DM_CALL_RATIO_KEY = 'veil_dm_call_ratio';
  const DM_CALL_DEFAULT_RATIO = 0.5;
  const DM_CALL_MIN_CHAT_H = 180;

  function readDmCallRatio(): number {
    if (typeof window === 'undefined') return DM_CALL_DEFAULT_RATIO;
    try {
      const raw = localStorage.getItem(DM_CALL_RATIO_KEY);
      if (!raw) return DM_CALL_DEFAULT_RATIO;
      const n = Number(raw);
      if (!Number.isFinite(n)) return DM_CALL_DEFAULT_RATIO;
      return Math.min(0.75, Math.max(0.25, n));
    } catch {
      return DM_CALL_DEFAULT_RATIO;
    }
  }

  function saveDmCallRatio(val: number) {
    try {
      localStorage.setItem(DM_CALL_RATIO_KEY, String(val));
    } catch { /* quota */ }
  }

  let dmCallRatio = $state(readDmCallRatio());
  let dmSplitAvailHeight = $state(0);
  let dmCallDrag = $state<{ pointerId: number; startY: number; startHeight: number } | null>(null);
  const isResizingDmCall = $derived(dmCallDrag !== null);

  function computeDmCallBounds(availH: number) {
    if (availH <= 0) return { minH: 220, maxH: 520 };
    const rawMin = Math.max(220, Math.round(availH * 0.25));
    const maxFromChat = Math.max(120, availH - DM_CALL_MIN_CHAT_H);
    const maxH = Math.min(Math.round(availH * 0.75), maxFromChat);
    const minH = Math.min(rawMin, maxH);
    return { minH, maxH: Math.max(minH, maxH) };
  }

  const dmCallBounds = $derived(computeDmCallBounds(dmSplitAvailHeight));
  const dmCallHeightPx = $derived.by(() => {
    if (dmSplitAvailHeight <= 0) return 360;
    const desired = Math.round(dmSplitAvailHeight * dmCallRatio);
    return Math.min(dmCallBounds.maxH, Math.max(dmCallBounds.minH, desired));
  });

  function onDmResizerPointerDown(e: PointerEvent) {
    if (e.button !== 0 || dmSplitAvailHeight <= 0) return;
    e.preventDefault();
    const el = e.currentTarget as HTMLElement;
    try {
      el.setPointerCapture(e.pointerId);
    } catch { /* fallback if unsupported */ }
    dmCallDrag = {
      pointerId: e.pointerId,
      startY: e.clientY,
      startHeight: dmCallHeightPx,
    };
  }

  function onDmResizerPointerMove(e: PointerEvent) {
    if (!dmCallDrag || e.pointerId !== dmCallDrag.pointerId || dmSplitAvailHeight <= 0) return;
    const dy = e.clientY - dmCallDrag.startY;
    const { minH, maxH } = computeDmCallBounds(dmSplitAvailHeight);
    const nextH = Math.min(maxH, Math.max(minH, Math.round(dmCallDrag.startHeight + dy)));
    dmCallRatio = Math.min(0.75, Math.max(0.25, nextH / dmSplitAvailHeight));
  }

  function onDmResizerPointerEnd(e: PointerEvent) {
    if (!dmCallDrag || e.pointerId !== dmCallDrag.pointerId) return;
    dmCallDrag = null;
    const el = e.currentTarget as HTMLElement;
    try {
      if (el.hasPointerCapture(e.pointerId)) {
        el.releasePointerCapture(e.pointerId);
      }
    } catch { /* ignore */ }
    saveDmCallRatio(dmCallRatio);
  }

  function resetDmCallRatio() {
    dmCallDrag = null;
    dmCallRatio = DM_CALL_DEFAULT_RATIO;
    saveDmCallRatio(DM_CALL_DEFAULT_RATIO);
  }
</script>

<div class="veil-chat" class:is-voice-stage={isVoiceChannel}>
  {#if dragActive}<div class="veil-dropzone"><div class="veil-dropzone-card"><Icon name="upload" size={28} /><strong>Fotoğraf veya dosyayı sohbete bırak</strong><span>Birden fazla dosya bırakabilirsin</span></div></div>{/if}
  <!-- Header -->
  <header class="veil-chat-header" class:is-voice={isVoiceChannel}>
    <button
      class="btn-icon"
      onclick={() => uiStore.toggleChannelList()}
      title="Kanal listesi"
      aria-label="Toggle channel list"
      style="display: none;" 
    >☰</button>

    <div class="veil-chat-title-group">
      {#if isDm && !isGroupDm}
        <button
          type="button"
          class="veil-chat-dm-peer"
          onclick={openPeerProfile}
          title="Tam Profili Görüntüle"
        >
          <Avatar name={peerDisplayName} hash={peerAvatarHash} presence={peerPresence} size="sm" />
          <span class="veil-chat-dm-name">{peerDisplayName}</span>
        </button>
        <span
          class="veil-dm-e2ee-lock"
          title="Uçtan uca şifreli sohbet (E2EE). Mesaj içeriği sunucu tarafından okunamaz."
          aria-label="Uçtan uca şifreli (E2EE)"
          role="status"
        >
          <Icon name="lock" size={13} />
        </span>
      {:else}
        <span class="veil-chat-title">
          <span
            class="veil-chat-type-icon-wrap"
            class:is-private={isCurrentChannelPrivate}
            title={isCurrentChannelPrivate ? 'Özel kanal (@everyone için gizli)' : undefined}
          >
            {#if currentChannel?.channelType === 'voice'}
              <Icon name="volume" size={18} class="veil-chat-type-icon" />
            {:else if currentChannel?.channelType === 'announcement'}
              <Icon name="megaphone" size={18} class="veil-chat-type-icon" />
            {:else if currentChannel?.channelType === 'forum'}
              <Icon name="chat" size={18} class="veil-chat-type-icon" />
            {:else if isGroupDm}
              <Icon name="users" size={18} class="veil-chat-type-icon" />
            {:else}
              <span class="veil-chat-type-icon veil-chat-hash">#</span>
            {/if}
            {#if isCurrentChannelPrivate}
              <span class="veil-channel-lock-badge" aria-label="Özel kanal">
                <Icon name="lock" size={9} />
              </span>
            {/if}
          </span>
          <span>{currentChannel?.name && currentChannel.name.length === 36 && currentChannel.name.includes('-') ? (currentChannel.channelType === 'voice' ? 'Ses Kanalı' : 'Kanal') : (currentChannel?.name ?? 'Kanal')}</span>
        </span>
        {#if currentChannel?.isE2ee || isGroupDm || isVoiceChannel}
          <span
            class="veil-dm-e2ee-lock"
            title="Uçtan Uca Şifreli (E2EE). Görüşme ve mesaj içeriği sunucu tarafından okunamaz."
            aria-label="Uçtan Uca Şifreli (E2EE)"
            role="status"
          >
            <Icon name="lock" size={13} />
          </span>
        {/if}
        {#if channelTopic && !isVoiceChannel}
          <span class="veil-header-topic-sep" aria-hidden="true"></span>
          <div class="veil-header-panel-wrap veil-topic-wrap">
            <button
              type="button"
              class="veil-header-topic-btn"
              title="Kanal konusunu görüntüle"
              aria-expanded={topicOpen}
              onclick={() => {
                topicOpen = !topicOpen;
                searchOpen = false;
                pinnedOpen = false;
                notifOpen = false;
              }}
            >
              {channelTopic}
            </button>
            {#if topicOpen}
              <div class="veil-header-panel veil-topic-popover veil-pop-in" role="dialog" aria-label="Kanal konusu">
                <div class="veil-header-panel-title">Kanal Konusu</div>
                <div class="veil-topic-popover-body">{channelTopic}</div>
              </div>
            {/if}
          </div>
        {/if}
      {/if}
    </div>

    {#if currentChannel?.channelType === 'announcement'}
      <span class="veil-announcement-badge" title="Duyuru kanalı">
        Duyuru
      </span>
    {/if}

    <div class="veil-header-actions">
      {#if isDm && !isGroupDm}
        <button
          type="button"
          class="btn-icon veil-dm-call-action"
          class:in-call={isInThisDmCall}
          disabled={joiningVoice}
          title={isInThisDmCall ? 'Sesli arama aktif' : 'Sesli Ara'}
          aria-label={isInThisDmCall ? 'Sesli arama aktif' : 'Sesli Ara'}
          onclick={() => void handleDmCall(false)}
        >
          <Icon name="phone" size={17} />
        </button>
        <button
          type="button"
          class="btn-icon veil-dm-call-action"
          class:in-call={isInThisDmCall && media.isCameraOn}
          disabled={joiningVoice}
          title={isInThisDmCall ? (media.isCameraOn ? 'Kamerayı Kapat' : 'Kamerayı Aç') : 'Görüntülü Ara'}
          aria-label={isInThisDmCall ? 'Kamerayı aç/kapat' : 'Görüntülü Ara'}
          onclick={() => void handleDmCall(true)}
        >
          <Icon name="video" size={17} />
        </button>
        {#if isInThisDmCall}
          <button
            type="button"
            class="btn-icon veil-dm-hangup-action"
            title="Aramayı Sonlandır"
            aria-label="Aramayı sonlandır"
            onclick={() => void handleLeaveDmCall()}
          >
            <Icon name="phone-off" size={16} />
          </button>
        {/if}

        <div class="veil-header-panel-wrap">
          <button
            type="button"
            class="btn-icon"
            class:active={pinnedOpen}
            title="Sabitlenenler"
            aria-label="Sabitlenmiş mesajlar"
            aria-expanded={pinnedOpen}
            onclick={() => { openPinned(); searchOpen = false; notifOpen = false; }}
          ><Icon name="pin" size={16} /></button>
          {#if pinnedOpen}
            <div class="veil-header-panel veil-pop-in" role="dialog" aria-label="Sabitlenmiş mesajlar">
              <div class="veil-header-panel-title">Sabitlenmiş Mesajlar</div>
              <div class="veil-header-panel-results">
                {#if pinnedBusy}
                  <div class="veil-panel-state"><div class="veil-spinner veil-spinner-sm"></div></div>
                {:else if pinnedList.length === 0}
                  <p class="veil-panel-state">Bu sohbette sabitlenmiş mesaj yok.</p>
                {:else}
                  {#each pinnedList as msg (msg.id)}
                    <button class="veil-search-hit" onclick={() => goToMessage(msg)}>
                      <span class="veil-search-hit-pin"><Icon name="pin" size={11} /></span>
                      <span class="veil-search-hit-text">{msg.content ?? ''}</span>
                    </button>
                  {/each}
                {/if}
              </div>
            </div>
          {/if}
        </div>

        <button
          type="button"
          class="btn-icon"
          class:active={effectiveShowDmProfile}
          title={effectiveShowDmProfile ? 'Profil Panelini Gizle' : 'Profil Panelini Göster'}
          aria-label="Profil panelini aç/kapat"
          aria-pressed={effectiveShowDmProfile}
          onclick={() => (isInThisDmCall ? uiStore.toggleCallSidebarOverride(channelId) : uiStore.toggleDmProfile())}
        ><Icon name="user" size={16} /></button>

        <div class="veil-header-panel-wrap veil-dm-inline-search-wrap">
          <div class="veil-dm-inline-search" class:has-value={searchQuery.length > 0}>
            <input
              type="text"
              class="veil-dm-inline-search-input"
              placeholder="@{peerUsername || peerDisplayName} sohbetinde ara"
              aria-label="Sohbette ara"
              autocomplete="off"
              bind:value={searchQuery}
              onfocus={() => { pinnedOpen = false; notifOpen = false; }}
              onkeydown={(e) => {
                if (e.key === 'Enter') {
                  e.preventDefault();
                  searchOpen = true;
                  void runSearch();
                } else if (e.key === 'Escape') {
                  searchOpen = false;
                }
              }}
            />
            {#if searchQuery}
              <button
                type="button"
                class="veil-dm-inline-search-clear"
                title="Temizle"
                aria-label="Aramayı temizle"
                onclick={() => {
                  searchQuery = '';
                  searchResults = [];
                  searchDone = false;
                  searchOpen = false;
                }}
              >
                <Icon name="x" size={12} />
              </button>
            {:else}
              <span class="veil-dm-inline-search-icon" aria-hidden="true">
                <Icon name="search" size={13} />
              </span>
            {/if}
          </div>
          {#if searchOpen && (searchBusy || searchDone)}
            <div class="veil-header-panel veil-pop-in" role="dialog" aria-label="Arama sonuçları">
              <div class="veil-header-panel-title">Arama Sonuçları</div>
              <div class="veil-header-panel-results">
                {#if searchBusy}
                  <div class="veil-panel-state"><div class="veil-spinner veil-spinner-sm"></div></div>
                {:else if searchDone && searchResults.length === 0}
                  <p class="veil-panel-state">Sonuç bulunamadı.</p>
                {:else}
                  {#each searchResults as msg (msg.id)}
                    <button class="veil-search-hit" onclick={() => goToMessage(msg)}>
                      <span class="veil-search-hit-author">{msg.senderId === auth.identity?.id ? 'Sen' : (msg.senderName ?? msg.senderId.slice(0, 8))}</span>
                      <span class="veil-search-hit-text">{msg.content ?? ''}</span>
                    </button>
                  {/each}
                {/if}
              </div>
            </div>
          {/if}
        </div>
      {:else}
      {#if isDm}
        <button
          type="button"
          class="btn-icon veil-dm-call-action"
          class:in-call={isInThisDmCall}
          disabled={joiningVoice}
          title={isInThisDmCall ? 'Sesli arama aktif' : 'Sesli Arama Başlat'}
          aria-label={isInThisDmCall ? 'Sesli arama aktif' : 'Sesli arama başlat'}
          onclick={() => void handleDmCall(false)}
        >
          <Icon name="phone" size={17} />
        </button>
        <button
          type="button"
          class="btn-icon veil-dm-call-action"
          class:in-call={isInThisDmCall && media.isCameraOn}
          disabled={joiningVoice}
          title={isInThisDmCall ? (media.isCameraOn ? 'Kamerayı Kapat' : 'Kamerayı Aç') : 'Görüntülü Arama Başlat'}
          aria-label={isInThisDmCall ? 'Kamerayı aç/kapat' : 'Görüntülü arama başlat'}
          onclick={() => void handleDmCall(true)}
        >
          <Icon name="video" size={17} />
        </button>
        {#if isInThisDmCall}
          <button
            type="button"
            class="btn-icon veil-dm-hangup-action"
            title="Aramayı Sonlandır"
            aria-label="Aramayı sonlandır"
            onclick={() => void handleLeaveDmCall()}
          >
            <Icon name="phone-off" size={16} />
          </button>
        {/if}
        <span class="veil-header-divider" aria-hidden="true"></span>
      {/if}

      {#if !isVoiceChannel}
        <button
          type="button"
          class="btn-icon veil-header-bell-btn"
          class:active={notifOpen}
          title="Bildirimler"
          aria-label="Bildirimler"
          aria-expanded={notifOpen}
          onclick={() => { notifOpen = !notifOpen; searchOpen = false; pinnedOpen = false; topicOpen = false; }}
        >
          <Icon name="bell" size={16} />
          {#if $unreadNotificationCount > 0}
            <span class="veil-header-notif-dot" aria-hidden="true"></span>
          {/if}
        </button>
      {/if}

      {#if !isVoiceChannel}
        <div class="veil-header-panel-wrap">
          <button class="btn-icon" class:active={pinnedOpen} title="Sabitlenmiş mesajlar" aria-label="Sabitlenmiş mesajlar" aria-expanded={pinnedOpen} onclick={() => { openPinned(); searchOpen = false; notifOpen = false; topicOpen = false; }}><Icon name="pin" size={16} /></button>
          {#if pinnedOpen}
            <div class="veil-header-panel veil-pop-in" role="dialog" aria-label="Sabitlenmiş mesajlar">
              <div class="veil-header-panel-title">Sabitlenmiş Mesajlar</div>
              <div class="veil-header-panel-results">
                {#if pinnedBusy}
                  <div class="veil-panel-state"><div class="veil-spinner veil-spinner-sm"></div></div>
                {:else if pinnedList.length === 0}
                  <p class="veil-panel-state">Bu kanalda sabitlenmiş mesaj yok.</p>
                {:else}
                  {#each pinnedList as msg (msg.id)}
                    <button class="veil-search-hit" onclick={() => goToMessage(msg)}>
                      <span class="veil-search-hit-pin"><Icon name="pin" size={11} /></span>
                      <span class="veil-search-hit-text">{msg.content ?? ''}</span>
                    </button>
                  {/each}
                {/if}
              </div>
            </div>
          {/if}
        </div>
      {/if}
      {#if !isVoiceChannel && channelMessages.length > 0 && ($permissionsStore.isOwner || $permissionsStore.isAdmin || $permissionsStore.has('manage_messages'))}
        <button
          class="btn-icon"
          title="Sohbeti Temizle"
          aria-label="Sohbet geçmişini temizle"
          onclick={clearHistory}
        ><Icon name="trash" size={16} /></button>
      {/if}
      {#if isVoiceChannel}
        <button
          type="button"
          class="btn-icon"
          class:active={effectiveShowVoiceMembers}
          title="Üye listesi"
          aria-label="Üye listesini aç/kapat"
          aria-pressed={effectiveShowVoiceMembers}
          onclick={() => (isInThisVoiceCall ? uiStore.toggleCallSidebarOverride(channelId) : uiStore.toggleVoiceMemberList())}
        ><Icon name="users" size={16} /></button>
        <button
          type="button"
          class="btn-icon"
          class:active={voiceChatOpen}
          title={voiceChatOpen ? 'Sohbeti Gizle' : 'Sohbeti Göster'}
          aria-label={voiceChatOpen ? 'Ses kanalı sohbetini gizle' : 'Ses kanalı sohbetini göster'}
          aria-pressed={voiceChatOpen}
          onclick={() => (voiceChatOpen = !voiceChatOpen)}
        ><Icon name="chat" size={16} /></button>
      {:else if !isDm || isGroupDm}
        <button
          class="btn-icon"
          class:active={effectiveShowMembers}
          title="Üye listesi"
          aria-label="Üye listesini aç/kapat"
          aria-pressed={effectiveShowMembers}
          onclick={() => (isInThisDmCall ? uiStore.toggleCallSidebarOverride(channelId) : uiStore.toggleMemberList())}
        ><Icon name="users" size={16} /></button>
      {/if}
      {#if !isVoiceChannel}
        <div class="veil-header-panel-wrap veil-dm-inline-search-wrap">
          <div class="veil-dm-inline-search veil-space-inline-search" class:has-value={searchQuery.length > 0}>
            <input
              type="text"
              class="veil-dm-inline-search-input"
              placeholder={isGroupDm ? 'Sohbette ara' : `${currentSpaceName} sunucusunu ara`}
              aria-label="Kanalda ara"
              autocomplete="off"
              bind:value={searchQuery}
              onfocus={() => { pinnedOpen = false; notifOpen = false; topicOpen = false; }}
              onkeydown={(e) => {
                if (e.key === 'Enter') {
                  e.preventDefault();
                  searchOpen = true;
                  void runSearch();
                } else if (e.key === 'Escape') {
                  searchOpen = false;
                }
              }}
            />
            {#if searchQuery}
              <button
                type="button"
                class="veil-dm-inline-search-clear"
                title="Temizle"
                aria-label="Aramayı temizle"
                onclick={() => {
                  searchQuery = '';
                  searchResults = [];
                  searchDone = false;
                  searchOpen = false;
                }}
              >
                <Icon name="x" size={12} />
              </button>
            {:else}
              <span class="veil-dm-inline-search-icon" aria-hidden="true">
                <Icon name="search" size={13} />
              </span>
            {/if}
          </div>
          {#if searchOpen && (searchBusy || searchDone)}
            <div class="veil-header-panel veil-pop-in" role="dialog" aria-label="Arama sonuçları">
              <div class="veil-header-panel-title">Arama Sonuçları</div>
              <div class="veil-header-panel-results">
                {#if searchBusy}
                  <div class="veil-panel-state"><div class="veil-spinner veil-spinner-sm"></div></div>
                {:else if searchDone && searchResults.length === 0}
                  <p class="veil-panel-state">Sonuç bulunamadı.</p>
                {:else}
                  {#each searchResults as msg (msg.id)}
                    <button class="veil-search-hit" onclick={() => goToMessage(msg)}>
                      <span class="veil-search-hit-author">{msg.senderId === auth.identity?.id ? 'Sen' : (msg.senderName ?? msg.senderId.slice(0, 8))}</span>
                      <span class="veil-search-hit-text">{msg.content ?? ''}</span>
                    </button>
                  {/each}
                {/if}
              </div>
            </div>
          {/if}
        </div>
      {/if}
      {/if}
    </div>
  </header>

  {#if !isVoiceChannel && unreadBannerCount > 0}
    <div class="veil-unread-strip" role="status">
      <span class="veil-unread-strip-text">
        {formatUnreadSince(unreadBannerSinceTs)} tarihinden beri {unreadBannerCount} yeni mesaj
      </span>
      <button
        type="button"
        class="veil-unread-strip-btn"
        onclick={dismissUnreadBanner}
      >
        Okunmuş Olarak İşaretle
      </button>
    </div>
  {/if}

  <NotificationCenter open={notifOpen} onClose={() => (notifOpen = false)} />

  <!-- Content -->
  {#if isVoiceChannel}
    <div class="veil-voice-stage-full">
      <div class="veil-voice-stage-main">
        {#if media.isInCall && media.channelId === channelId}
          {#await loadVideoCall() then { default: VideoCall }}
            <VideoCall hideTopbar={true} />
          {/await}
        {:else}
          <div class="veil-voice-lobby">
            <div class="veil-voice-lobby-card">
              <div class="veil-voice-lobby-icon">
                <Icon name="volume" size={36} />
              </div>
              <h3>{currentChannel?.name && currentChannel.name.length === 36 && currentChannel.name.includes('-') ? 'Ses Kanalı' : (currentChannel?.name ?? 'Ses Kanalı')}</h3>
              <p class="veil-voice-lobby-desc">
                {#if joiningVoice}
                  Ses kanalına bağlanılıyor…
                {:else}
                  Bu ses kanalına bağlı değilsiniz. Diğer üyelerle sesli veya görüntülü görüşmek için odaya katılın.
                {/if}
              </p>
              <div class="veil-voice-lobby-actions">
                <button
                  type="button"
                  class="btn btn-primary"
                  style="padding: 10px 24px; font-size: 14px; font-weight: 600; gap: 8px;"
                  disabled={joiningVoice}
                  onclick={() => handleJoinVoice(false)}
                >
                  {#if joiningVoice}
                    <div class="veil-spinner veil-spinner-sm"></div>
                    <span>Bağlanılıyor…</span>
                  {:else}
                    <Icon name="phone" size={16} />
                    <span>Sese Katıl</span>
                  {/if}
                </button>
                <button
                  type="button"
                  class="btn btn-secondary"
                  style="padding: 10px 20px; font-size: 14px; font-weight: 600; gap: 8px;"
                  disabled={joiningVoice}
                  onclick={() => handleJoinVoice(true)}
                >
                  <Icon name="camera" size={16} />
                  <span>Kamera ile Katıl</span>
                </button>
              </div>
            </div>
          </div>
        {/if}
      </div>

      {#if voiceChatOpen}
        <aside class="veil-voice-chat-drawer" aria-label="Ses kanalı sohbeti">
          <div class="veil-voice-chat-drawer-head">
            <span>Kanal Sohbeti</span>
            <button
              type="button"
              class="btn-icon"
              title="Kapat"
              aria-label="Kanal sohbetini kapat"
              onclick={() => (voiceChatOpen = false)}
            >
              <Icon name="x" size={15} />
            </button>
          </div>
          <div class="veil-voice-chat-drawer-body">
            {#if loading}
              <div class="veil-loading-messages">
                <div class="veil-spinner"></div>
              </div>
            {:else if channelMessages.length === 0}
              <div class="veil-empty-state">
                <Icon name="chat" size={28} />
                <p>Henüz mesaj yok</p>
              </div>
            {:else}
              <MessageList {channelId} channelName={currentChannel?.name ?? 'ses'} />
            {/if}
          </div>
          <TypingIndicator {channelId} />
          <div class="veil-input-area">
            <MessageInput
              {channelId}
              placeholder={inputPlaceholder}
              slowModeSeconds={currentChannel?.slowModeSeconds ?? 0}
            />
          </div>
        </aside>
      {/if}
    </div>
  {:else}
    <div
      class="veil-dm-split-container"
      class:is-resizing-dm-call={isResizingDmCall}
      bind:clientHeight={dmSplitAvailHeight}
    >
      {#if isInThisDmCall}
        <!-- Single persistent VideoCall instance (K6): switching split <-> full never remounts tracks. -->
        <div
          class={callStageMode === 'full' ? 'veil-voice-stage-full veil-dm-full-stage' : 'veil-dm-call-panel'}
          style={callStageMode === 'split' ? `height: ${dmCallHeightPx}px;` : undefined}
        >
          {#if callStageMode === 'full'}
            <div class="veil-dm-stage-header">
              <button
                type="button"
                class="btn btn-secondary btn-sm"
                onclick={() => (callStageMode = 'split')}
                title="Sohbeti Göster (Bölünmüş Görünüm)"
              >
                <Icon name="chat" size={14} />
                <span>Sohbeti Göster</span>
              </button>
            </div>
          {:else}
            <div class="veil-dm-stage-header-mini">
              <button
                type="button"
                class="btn-icon veil-dm-expand-btn"
                onclick={() => (callStageMode = 'full')}
                title="Tam Sahne Görünümü"
                aria-label="Tam sahne görünümü"
              >
                <Icon name="maximize-2" size={14} />
              </button>
            </div>
          {/if}
          {#await loadVideoCall() then { default: VideoCall }}
            <VideoCall />
          {/await}
        </div>

        {#if callStageMode === 'split'}
          <div
            class="veil-dm-call-resizer"
            class:active={isResizingDmCall}
            role="separator"
            aria-orientation="horizontal"
            aria-label="Arama ve sohbet yüksekliğini ayarla"
            title="Sürükleyerek arama yüksekliğini ayarla (sıfırlamak için çift tıkla)"
            onpointerdown={onDmResizerPointerDown}
            onpointermove={onDmResizerPointerMove}
            onpointerup={onDmResizerPointerEnd}
            onpointercancel={onDmResizerPointerEnd}
            onlostpointercapture={onDmResizerPointerEnd}
            ondblclick={resetDmCallRatio}
          >
            <span class="veil-dm-call-resizer-pill" aria-hidden="true"></span>
          </div>
        {/if}
      {/if}

      {#if !isInThisDmCall || callStageMode === 'split'}
        <div class="veil-dm-chat-pane">
          <!-- Text channel / DM view -->
          {#if loading}
            <div class="veil-loading-messages">
              <div class="veil-spinner"></div>
            </div>
          {:else if channelMessages.length === 0}
            {#if isDm && !isGroupDm}
              <div class="veil-dm-welcome">
                <div class="veil-dm-welcome-card">
                  <Avatar name={peerDisplayName} hash={peerAvatarHash} presence={peerPresence} size="2xl" />
                  <h3 class="veil-dm-welcome-name">{peerDisplayName}</h3>
                  {#if peerUsername}
                    <span class="veil-dm-welcome-handle">@{peerUsername}</span>
                  {/if}
                  <p class="veil-dm-welcome-desc">
                    Bu, <strong>{peerDisplayName}</strong> ile uçtan uca şifreli özel sohbet geçmişinin başlangıcı.
                  </p>
                  <div class="veil-dm-welcome-actions">
                    <button
                      type="button"
                      class="btn btn-primary btn-sm"
                      disabled={joiningVoice}
                      onclick={() => void handleDmCall(false)}
                    >
                      <Icon name="phone" size={14} />
                      <span>Sesli Ara</span>
                    </button>
                    <button
                      type="button"
                      class="btn btn-secondary btn-sm"
                      disabled={joiningVoice}
                      onclick={() => void handleDmCall(true)}
                    >
                      <Icon name="video" size={14} />
                      <span>Görüntülü Ara</span>
                    </button>
                    {#if peerUserId}
                      <button type="button" class="btn btn-ghost btn-sm" onclick={openPeerProfile}>
                        <Icon name="user" size={14} />
                        <span>Profil</span>
                      </button>
                    {/if}
                  </div>
                </div>
              </div>
            {:else}
              <div class="veil-empty-state">
                <Icon name="chat" size={32} />
                <p>Henüz mesaj yok</p>
              </div>
            {/if}
          {:else}
            <MessageList {channelId} channelName={isDm && !isGroupDm ? peerDisplayName : (currentChannel?.name ?? 'kanal')} />
          {/if}

          <TypingIndicator {channelId} />

          <div class="veil-input-area">
            <MessageInput
              {channelId}
              placeholder={inputPlaceholder}
              slowModeSeconds={currentChannel?.slowModeSeconds ?? 0}
            />
          </div>
        </div>
      {/if}
    </div>
  {/if}
</div>

<style>
  .veil-chat.is-voice-stage {
    background: #000000;
    color: #f3f4f6;
  }
  .veil-chat-header.is-voice {
    background: #000000 !important;
    border-bottom-color: rgba(255, 255, 255, 0.08) !important;
    color: #f3f4f6;
  }
  .veil-chat-header.is-voice :global(.veil-chat-title),
  .veil-chat-header.is-voice :global(.veil-chat-type-icon),
  .veil-chat-header.is-voice :global(.veil-chat-dm-name) {
    color: #f3f4f6;
  }
  .veil-chat-header.is-voice :global(.btn-icon) {
    color: #cbd5e1;
  }
  .veil-chat-header.is-voice :global(.btn-icon:hover),
  .veil-chat-header.is-voice :global(.btn-icon.active) {
    background: rgba(255, 255, 255, 0.12);
    color: #ffffff;
  }
  .veil-voice-stage-full {
    flex: 1;
    width: 100%;
    height: 100%;
    min-height: 0;
    min-width: 0;
    display: flex;
    flex-direction: row;
    overflow: hidden;
    padding-bottom: 0;
    background: #000000;
  }
  .veil-voice-stage-main {
    flex: 1;
    min-width: 0;
    min-height: 0;
    display: flex;
    overflow: hidden;
  }
  .veil-voice-chat-drawer {
    width: 340px;
    flex-shrink: 0;
    display: flex;
    flex-direction: column;
    min-height: 0;
    background: var(--veil-bg-elevated);
    border-left: 1px solid var(--veil-border-subtle);
  }
  .veil-voice-chat-drawer-head {
    height: 44px;
    padding: 0 12px;
    display: flex;
    align-items: center;
    justify-content: space-between;
    border-bottom: 1px solid var(--veil-border-subtle);
    font-size: 13px;
    font-weight: 600;
    color: var(--veil-text-primary, #f2f3f5);
  }
  .veil-voice-chat-drawer-body {
    flex: 1;
    min-height: 0;
    display: flex;
    flex-direction: column;
    overflow: hidden;
  }
  .veil-voice-lobby {
    flex: 1;
    display: flex;
    align-items: center;
    justify-content: center;
    padding: var(--space-6, 1.5rem);
    background: transparent;
  }
  .veil-voice-lobby-card {
    display: flex;
    flex-direction: column;
    align-items: center;
    text-align: center;
    max-width: 420px;
    padding: var(--space-6, 1.5rem);
    background: rgba(20, 23, 30, 0.96);
    border: 1px solid rgba(255, 255, 255, 0.12);
    border-radius: var(--radius-xl, 1rem);
    box-shadow: 0 16px 40px rgba(0, 0, 0, 0.55);
    gap: var(--space-3, 0.75rem);
  }
  .veil-voice-lobby-icon {
    width: 72px;
    height: 72px;
    border-radius: 50%;
    background: var(--veil-brand-subtle, rgba(124, 58, 237, 0.12));
    border: 1px solid var(--veil-brand-border, rgba(124, 58, 237, 0.25));
    color: var(--veil-brand, #7c3aed);
    display: flex;
    align-items: center;
    justify-content: center;
    margin-bottom: var(--space-2, 0.5rem);
  }
  .veil-voice-lobby-card h3 {
    font-size: var(--text-lg, 1.125rem);
    font-weight: 700;
    color: #f3f4f6;
    margin: 0;
  }
  .veil-voice-lobby-desc {
    font-size: var(--text-sm, 0.875rem);
    color: #9ca3af;
    line-height: 1.5;
    margin: 0;
  }
  .veil-voice-lobby-actions {
    display: flex;
    align-items: center;
    gap: var(--space-3, 0.75rem);
    margin-top: var(--space-2, 0.5rem);
    flex-wrap: wrap;
    justify-content: center;
  }
  .veil-dm-full-stage {
    position: relative;
    flex: 1;
    width: 100%;
    height: 100%;
    min-height: 0;
    display: flex;
    flex-direction: column;
    background: #000000;
    color: #f3f4f6;
  }
  .veil-dm-stage-header {
    position: absolute;
    top: 12px;
    right: 16px;
    z-index: var(--z-header);
    display: flex;
    align-items: center;
    gap: 8px;
    background: rgba(22, 25, 32, 0.95);
    padding: 4px 8px;
    border-radius: var(--radius-lg);
    border: 1px solid rgba(255, 255, 255, 0.14);
    color: #f3f4f6;
  }
  .veil-dm-stage-header :global(.btn-secondary) {
    background: rgba(34, 39, 50, 0.92);
    border-color: rgba(255, 255, 255, 0.14);
    color: #f3f4f6;
  }
  .veil-dm-stage-header :global(.btn-secondary:hover) {
    background: rgba(52, 59, 74, 0.96);
    color: #ffffff;
  }
  .veil-dm-stage-header-mini {
    position: absolute;
    top: 8px;
    right: 12px;
    z-index: var(--z-header);
  }
  .veil-dm-expand-btn {
    width: 28px;
    height: 28px;
    border-radius: var(--radius-md, 8px);
    background: rgba(22, 25, 32, 0.88);
    border: 1px solid rgba(255, 255, 255, 0.14);
    color: #e5e7eb;
  }
  .veil-dm-expand-btn:hover {
    background: rgba(38, 43, 55, 0.95);
    color: #ffffff;
  }

  .veil-dm-split-container {
    flex: 1;
    min-height: 0;
    min-width: 0;
    display: flex;
    flex-direction: column;
    overflow: hidden;
  }
  .veil-dm-split-container.is-resizing-dm-call,
  .veil-dm-split-container.is-resizing-dm-call * {
    user-select: none !important;
    cursor: row-resize !important;
  }
  .veil-dm-split-container.is-resizing-dm-call .veil-dm-call-panel,
  .veil-dm-split-container.is-resizing-dm-call .veil-dm-chat-pane {
    pointer-events: none !important;
  }

  .veil-dm-call-panel {
    min-height: 220px;
    background: #000000;
    color: #f3f4f6;
    display: flex;
    flex-direction: column;
    overflow: hidden;
    flex-shrink: 0;
    position: relative;
  }

  .veil-dm-call-resizer {
    position: relative;
    height: 10px;
    flex-shrink: 0;
    cursor: row-resize;
    touch-action: none;
    background: var(--veil-bg-base);
    display: flex;
    align-items: center;
    justify-content: center;
    z-index: var(--z-header);
  }
  .veil-dm-call-resizer::before {
    content: '';
    position: absolute;
    left: 0;
    right: 0;
    top: 4px;
    height: 1px;
    background: var(--veil-border-subtle);
    transition: background-color 140ms ease, height 140ms ease;
    pointer-events: none;
  }
  .veil-dm-call-resizer-pill {
    position: relative;
    z-index: 1;
    width: 36px;
    height: 4px;
    border-radius: 999px;
    background: var(--veil-border);
    transition: background-color 140ms ease, width 140ms ease;
    pointer-events: none;
  }
  .veil-dm-call-resizer:hover::before,
  .veil-dm-call-resizer.active::before {
    height: 2px;
    background: color-mix(in srgb, var(--veil-brand) 75%, transparent);
  }
  .veil-dm-call-resizer:hover .veil-dm-call-resizer-pill,
  .veil-dm-call-resizer.active .veil-dm-call-resizer-pill {
    width: 52px;
    background: var(--veil-brand);
  }

  .veil-dm-chat-pane {
    flex: 1;
    min-height: 180px;
    min-width: 0;
    display: flex;
    flex-direction: column;
    overflow: hidden;
  }
  .veil-header-divider {
    width: 1px;
    height: 18px;
    background: var(--veil-border);
    margin: 0 4px;
    flex-shrink: 0;
  }
  .veil-dm-call-action.in-call {
    color: var(--veil-success);
    background: color-mix(in srgb, var(--veil-success) 16%, transparent);
  }
  .veil-dm-hangup-action {
    color: var(--veil-danger);
    background: color-mix(in srgb, var(--veil-danger) 14%, transparent);
  }
  .veil-dm-hangup-action:hover {
    background: var(--veil-danger);
    color: #fff;
  }
  .veil-dm-welcome {
    flex: 1;
    display: flex;
    align-items: flex-end;
    justify-content: flex-start;
    padding: var(--space-6);
    overflow-y: auto;
  }
  .veil-dm-welcome-card {
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: var(--space-2);
    max-width: 520px;
  }
  .veil-dm-welcome-name {
    font-size: var(--text-2xl);
    font-weight: 700;
    color: var(--veil-text-primary);
    margin: var(--space-1) 0 0;
    line-height: 1.2;
  }
  .veil-dm-welcome-handle {
    font-size: var(--text-sm);
    font-weight: 600;
    color: var(--veil-text-muted);
  }
  .veil-dm-welcome-desc {
    font-size: var(--text-sm);
    color: var(--veil-text-secondary);
    line-height: var(--leading-relaxed);
    margin: var(--space-1) 0 var(--space-2);
  }
  .veil-dm-welcome-actions {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    flex-wrap: wrap;
  }
  .veil-loading-messages {
    flex: 1;
    display: flex;
    align-items: center;
    justify-content: center;
  }
  .veil-empty-state {
    flex: 1;
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: var(--space-3);
    color: var(--veil-text-muted);
    font-size: var(--text-sm);
  }
  .veil-chat-title-group {
    display: flex;
    align-items: center;
    min-width: 0;
    gap: var(--space-2);
  }
  .veil-chat-dm-peer {
    display: inline-flex;
    align-items: center;
    gap: 8px;
    background: transparent;
    border: none;
    padding: 3px 6px 3px 4px;
    border-radius: 6px;
    cursor: pointer;
    text-align: left;
    min-width: 0;
    transition: background var(--t-fast);
  }
  .veil-chat-dm-peer:hover {
    background: var(--veil-channel-hover);
  }
  .veil-chat-dm-name {
    font-size: 14.5px;
    font-weight: 700;
    color: var(--veil-text-primary);
    line-height: 1.2;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .veil-dm-e2ee-lock {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    color: #6b7280;
    cursor: help;
    flex-shrink: 0;
    transition: color var(--t-fast);
  }
  .veil-dm-e2ee-lock:hover {
    color: #10b981;
  }
  .veil-dm-inline-search-wrap {
    margin-left: 4px;
  }
  .veil-dm-inline-search {
    display: flex;
    align-items: center;
    gap: 6px;
    width: 160px;
    height: 28px;
    padding: 0 8px;
    background: var(--veil-bg-void);
    border: 1px solid var(--veil-border-subtle);
    border-radius: 6px;
    transition: width 160ms ease, border-color var(--t-fast);
  }
  .veil-dm-inline-search:focus-within {
    width: 220px;
    border-color: var(--veil-border);
  }
  .veil-space-inline-search {
    width: 180px;
  }
  .veil-space-inline-search:focus-within {
    width: 240px;
  }
  .veil-header-topic-sep {
    width: 1px;
    height: 16px;
    background: var(--veil-border);
    flex-shrink: 0;
  }
  .veil-topic-wrap {
    min-width: 0;
    flex: 1;
  }
  .veil-header-topic-btn {
    max-width: 100%;
    border: none;
    background: transparent;
    padding: 2px 4px;
    border-radius: 4px;
    color: var(--veil-text-secondary);
    font-size: 13px;
    font-weight: 400;
    text-align: left;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
    cursor: pointer;
    display: block;
    transition: color var(--t-fast), background var(--t-fast);
  }
  .veil-header-topic-btn:hover {
    color: var(--veil-text-primary);
    background: var(--veil-bg-overlay);
  }
  .veil-topic-popover {
    left: 0;
    right: auto;
    width: 360px;
  }
  .veil-topic-popover-body {
    padding: 4px 12px 12px;
    font-size: 13px;
    line-height: 1.45;
    color: var(--veil-text-secondary);
    white-space: pre-wrap;
    word-break: break-word;
  }
  .veil-unread-strip {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    padding: 5px 14px;
    background: var(--veil-bg-surface);
    border-bottom: 1px solid var(--veil-border);
    font-size: 12px;
    font-weight: 600;
    color: var(--veil-text-primary);
    flex-shrink: 0;
  }
  .veil-unread-strip-text {
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .veil-unread-strip-btn {
    border: none;
    background: rgba(16, 185, 129, 0.14);
    color: #10b981;
    border-radius: 5px;
    padding: 3px 9px;
    font-size: 11.5px;
    font-weight: 600;
    cursor: pointer;
    flex-shrink: 0;
    transition: background var(--t-fast), color var(--t-fast);
  }
  .veil-unread-strip-btn:hover {
    background: rgba(16, 185, 129, 0.24);
    color: #34d399;
  }
  .veil-dm-inline-search-input {
    flex: 1;
    min-width: 0;
    background: transparent;
    border: none;
    outline: none;
    color: var(--veil-text-primary);
    font-size: 12px;
    font-family: var(--font-sans);
  }
  .veil-dm-inline-search-input::placeholder {
    color: #6b7280;
  }
  .veil-dm-inline-search-icon {
    display: inline-flex;
    align-items: center;
    color: #6b7280;
    flex-shrink: 0;
    pointer-events: none;
  }
  .veil-dm-inline-search-clear {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 16px;
    height: 16px;
    border: none;
    border-radius: 4px;
    background: transparent;
    color: #9ca3af;
    cursor: pointer;
    flex-shrink: 0;
  }
  .veil-dm-inline-search-clear:hover {
    color: #ffffff;
    background: rgba(255, 255, 255, 0.08);
  }
  .veil-header-bell-btn {
    position: relative;
  }
  .veil-header-notif-dot {
    position: absolute;
    top: 6px;
    right: 6px;
    width: 6px;
    height: 6px;
    border-radius: 50%;
    background: var(--veil-brand, #10b981);
  }
  .veil-chat-type-icon-wrap {
    position: relative;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    flex-shrink: 0;
  }
  .veil-channel-lock-badge {
    position: absolute;
    top: -3px;
    right: -5px;
    width: 12px;
    height: 12px;
    border-radius: 999px;
    background: var(--veil-bg-base, #111318);
    color: #cbd5e1;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    pointer-events: none;
  }
  .veil-chat-type-icon {
    color: var(--veil-text-muted);
    display: inline-flex;
    flex-shrink: 0;
  }
  .veil-chat-hash {
    font-weight: 700;
    font-size: var(--text-md);
  }

  .veil-announcement-badge {
    display: inline-flex;
    align-items: center;
    padding: 2px 8px;
    border-radius: var(--radius-full);
    background: color-mix(in srgb, var(--veil-warning) 14%, transparent);
    border: 1px solid color-mix(in srgb, var(--veil-warning) 30%, transparent);
    color: var(--veil-warning);
    font-size: var(--text-xs);
    font-weight: 700;
    text-transform: uppercase;
    letter-spacing: 0.05em;
  }

  .veil-header-panel-wrap { position: relative; }
  .veil-header-panel {
    position: absolute;
    top: calc(100% + 8px);
    right: 0;
    z-index: var(--z-popover);
    width: 320px;
    max-width: calc(100vw - var(--space-4));
    background: var(--veil-bg-raised);
    border: 1px solid var(--veil-border);
    border-radius: var(--radius-xl);
    box-shadow: var(--veil-shadow-menu);
    display: flex;
    flex-direction: column;
    overflow: hidden;
  }
  .veil-header-panel-title {
    padding: var(--space-3) var(--space-3) var(--space-1);
    font-size: var(--text-xs);
    font-weight: 700;
    text-transform: uppercase;
    letter-spacing: var(--tracking-wider);
    color: var(--veil-text-muted);
  }
  .veil-header-panel-results {
    max-height: 320px;
    overflow-y: auto;
    padding: var(--space-1);
    display: flex;
    flex-direction: column;
    gap: 2px;
  }
  .veil-search-hit {
    display: flex;
    align-items: baseline;
    gap: var(--space-2);
    padding: var(--space-2) var(--space-3);
    border: none;
    background: transparent;
    border-radius: var(--radius-md);
    color: var(--veil-text-secondary);
    font-size: var(--text-sm);
    text-align: left;
    cursor: pointer;
    transition: background var(--t-fast), color var(--t-fast);
  }
  .veil-search-hit:hover { background: var(--veil-bg-overlay); color: var(--veil-text-primary); }
  .veil-search-hit-author { font-weight: 600; color: var(--veil-brand); flex-shrink: 0; }
  .veil-search-hit-pin { color: var(--veil-warning); flex-shrink: 0; display: inline-flex; }
  .veil-search-hit-text {
    min-width: 0;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .veil-panel-state {
    padding: var(--space-6) var(--space-3);
    text-align: center;
    color: var(--veil-text-muted);
    font-size: var(--text-sm);
  }

  .veil-dropzone { position: absolute; inset: 10px; z-index: 50; border: 2px dashed var(--veil-brand); border-radius: 14px; background: color-mix(in srgb, var(--veil-bg-void) 82%, transparent); display: flex; align-items: center; justify-content: center; pointer-events: none; }
  .veil-dropzone-card { display: flex; flex-direction: column; align-items: center; gap: 6px; color: var(--veil-text-primary); font-size: 14px; }
  .veil-dropzone-card span { font-size: 11px; color: var(--veil-text-secondary); }
</style>
