<script lang="ts">
  import LinkGuardModal from '$lib/components/ui/LinkGuardModal.svelte';
  import { onMount } from 'svelte';
  import { uiStore } from '$lib/stores/ui';
  import { spaceStore } from '$lib/stores/spaces';
  import { authStore } from '$lib/stores/auth';
  import { mediaStore } from '$lib/stores/media';
  import { messageStore } from '$lib/stores/messages';
  import { friendsStore } from '$lib/stores/friends';
  import { mlsApi, messageApi, notificationApi } from '$lib/api/tauri';
  import { permissionsStore } from '$lib/stores/permissions';
  import { handleDeepLink } from '$lib/utils/deeplink';
  import { shouldHandleMlsWelcomeEvent, type MlsWelcomeEventPayload } from '$lib/utils/mlsEvents';
  import {
    isCallStageActiveInView,
    resolveCallSidebarVisibility,
  } from '$lib/utils/callSidebarVisibility';
  import { streamerMode } from '$lib/stores/streamerMode';
  import { COMMUNITY_BANNER_HEIGHT_PX } from '$lib/utils/communityBannerLayout';
  import { initNotificationListeners, syncNotificationUiStateToRust } from '$lib/stores/notifications';
  import Sidebar from './Sidebar.svelte';
  import StreamerBanner from './StreamerBanner.svelte';
  import ChannelList from './ChannelList.svelte';
  import MemberList from './MemberList.svelte';
  import DmProfileSidebar from '../social/DmProfileSidebar.svelte';
  import ChatView from '../chat/ChatView.svelte';
  const HomePromise = import('./Home.svelte');

  let settingsModalPromise: Promise<typeof import('../settings/SettingsModal.svelte')> | null = null;
  let createSpacePromise: Promise<typeof import('../spaces/CreateSpace.svelte')> | null = null;
  let createChannelPromise: Promise<typeof import('../spaces/CreateChannelModal.svelte')> | null = null;
  let createGroupDmPromise: Promise<typeof import('../social/CreateGroupDmModal.svelte')> | null = null;
  let inviteModalPromise: Promise<typeof import('../spaces/InviteModal.svelte')> | null = null;
  let spaceSettingsPromise: Promise<typeof import('../spaces/SpaceSettings.svelte')> | null = null;
  let channelSettingsPromise: Promise<typeof import('../spaces/ChannelSettingsModal.svelte')> | null = null;
  let roleEditorPromise: Promise<typeof import('../spaces/RoleEditor.svelte')> | null = null;
  let userProfilePromise: Promise<typeof import('../social/UserProfile.svelte')> | null = null;
  let quickSwitcherPromise: Promise<typeof import('../ui/QuickSwitcher.svelte')> | null = null;
  let screenSharePickerPromise: Promise<typeof import('../media/ScreenSharePickerModal.svelte')> | null = null;

  const loadSettingsModal = () => (settingsModalPromise ??= import('../settings/SettingsModal.svelte'));
  const loadCreateSpace = () => (createSpacePromise ??= import('../spaces/CreateSpace.svelte'));
  const loadCreateChannel = () => (createChannelPromise ??= import('../spaces/CreateChannelModal.svelte'));
  const loadCreateGroupDm = () => (createGroupDmPromise ??= import('../social/CreateGroupDmModal.svelte'));
  const loadInviteModal = () => (inviteModalPromise ??= import('../spaces/InviteModal.svelte'));
  const loadSpaceSettings = () => (spaceSettingsPromise ??= import('../spaces/SpaceSettings.svelte'));
  const loadChannelSettings = () => (channelSettingsPromise ??= import('../spaces/ChannelSettingsModal.svelte'));
  const loadRoleEditor = () => (roleEditorPromise ??= import('../spaces/RoleEditor.svelte'));
  const loadUserProfile = () => (userProfilePromise ??= import('../social/UserProfile.svelte'));
  const loadQuickSwitcher = () => (quickSwitcherPromise ??= import('../ui/QuickSwitcher.svelte'));
  const loadScreenSharePicker = () => (screenSharePickerPromise ??= import('../media/ScreenSharePickerModal.svelte'));

  import BottomUserBar from './BottomUserBar.svelte';

  let floatingPipPromise: Promise<typeof import('../media/FloatingVideoPiP.svelte')> | null = null;
  function loadFloatingVideoPiP() {
    return (floatingPipPromise ??= import('../media/FloatingVideoPiP.svelte'));
  }
  import Modal from '../ui/Modal.svelte';
  import ConfirmDialog from '../ui/ConfirmDialog.svelte';
  import InputDialog from '../ui/InputDialog.svelte';

  const ui = $derived($uiStore);
  const media = $derived($mediaStore);
  const spaces = $derived($spaceStore);
  const activeChatId = $derived(ui.activeChannelId ?? ui.activeDmId ?? null);
  const activeMlsPendingMessage = $derived(
    activeChatId ? ($messageStore.mlsPending[activeChatId] ?? null) : null
  );
  let retryingMls = $state(false);

  async function retryActiveMlsHandshake() {
    const cid = activeChatId;
    if (!cid || retryingMls) return;
    retryingMls = true;
    try {
      await messageStore.retryMlsHandshake(cid);
    } finally {
      retryingMls = false;
    }
  }

  const activeDmChannel = $derived(spaces.dmChannels.find(d => d.id === ui.activeDmId) ?? null);
  const isGroupDm = $derived(activeDmChannel?.channelType === 'group_dm');
  const activeSpaceChannel = $derived(
    ui.activeSpaceId && ui.activeChannelId
      ? (spaces.channelsBySpace[ui.activeSpaceId] ?? []).find(c => c.id === ui.activeChannelId) ?? null
      : null
  );
  const isVoiceChannel = $derived(activeSpaceChannel?.channelType === 'voice');
  const isCallStageActive = $derived(
    isCallStageActiveInView({
      isInCall: media.isInCall,
      callChannelId: media.channelId,
      activeViewChannelId: activeChatId,
    })
  );
  $effect(() => {
    uiStore.syncCallSidebarOverride(media.isInCall, media.channelId);
  });
  // MemberList yalnızca Sunucularda (metin ve ses kanalları dahil) veya Grup DM'lerde açılır.
  // Aktif VideoCall sahnesi görüntülenirken sağ panel kalıcı tercihi bozmadan otomatik gizlenir.
  const canShowMembers = $derived(Boolean(ui.activeChannelId) || (Boolean(ui.activeDmId) && isGroupDm));
  const shouldRenderMembers = $derived(
    canShowMembers &&
      resolveCallSidebarVisibility({
        persistedOpen: isVoiceChannel ? ui.showVoiceMemberList : ui.showMemberList,
        isCallStageActive,
        activeCallChannelId: media.channelId,
        override: ui.callSidebarOverride,
      })
  );
  const isOneToOneDm = $derived(Boolean(ui.activeDmId) && !ui.activeChannelId && !isGroupDm && Boolean(activeDmChannel));
  const shouldRenderDmProfile = $derived(
    isOneToOneDm &&
      resolveCallSidebarVisibility({
        persistedOpen: ui.showDmProfile,
        isCallStageActive,
        activeCallChannelId: media.channelId,
        override: ui.callSidebarOverride,
      })
  );

  const DEFAULT_SIDEBAR_W = 250;
  const CHANNEL_MIN_W = 232;
  const CHANNEL_MAX_W = 360;
  const MEMBER_MIN_W = 210;
  const MEMBER_MAX_W = 360;
  const CHANNEL_W_KEY = 'veil_channel_sidebar_w';
  const MEMBER_W_KEY = 'veil_member_sidebar_w';

  function saveSidebarWidth(key: string, val: number) {
    try {
      localStorage.setItem(key, String(val));
    } catch { /* quota */ }
  }

  function readSidebarWidth(key: string, min: number, max: number): number {
    if (typeof window === 'undefined') return DEFAULT_SIDEBAR_W;
    try {
      const raw = localStorage.getItem(key);
      if (!raw) return DEFAULT_SIDEBAR_W;
      const n = Number(raw);
      if (!Number.isFinite(n)) return DEFAULT_SIDEBAR_W;
      const clamped = Math.min(max, Math.max(min, Math.round(n)));
      if (clamped !== Math.round(n)) {
        saveSidebarWidth(key, clamped);
      }
      return clamped;
    } catch {
      return DEFAULT_SIDEBAR_W;
    }
  }

  let channelSidebarWidth = $state(readSidebarWidth(CHANNEL_W_KEY, CHANNEL_MIN_W, CHANNEL_MAX_W));
  let memberSidebarWidth = $state(readSidebarWidth(MEMBER_W_KEY, MEMBER_MIN_W, MEMBER_MAX_W));
  let activeDrag = $state<{ side: 'channel' | 'member'; startX: number; startW: number; pointerId: number } | null>(null);
  const resizingSide = $derived(activeDrag?.side ?? null);

  function onResizePointerDown(side: 'channel' | 'member', e: PointerEvent) {
    if (e.button !== 0) return;
    e.preventDefault();
    const el = e.currentTarget as HTMLElement;
    try {
      el.setPointerCapture(e.pointerId);
    } catch { /* fallback if unsupported */ }
    activeDrag = {
      side,
      startX: e.clientX,
      startW: side === 'channel' ? channelSidebarWidth : memberSidebarWidth,
      pointerId: e.pointerId,
    };
  }

  function onResizePointerMove(e: PointerEvent) {
    if (!activeDrag || e.pointerId !== activeDrag.pointerId) return;
    const dx = e.clientX - activeDrag.startX;
    if (activeDrag.side === 'channel') {
      channelSidebarWidth = Math.min(CHANNEL_MAX_W, Math.max(CHANNEL_MIN_W, Math.round(activeDrag.startW + dx)));
    } else {
      memberSidebarWidth = Math.min(MEMBER_MAX_W, Math.max(MEMBER_MIN_W, Math.round(activeDrag.startW - dx)));
    }
  }

  function onResizePointerEnd(e: PointerEvent) {
    if (!activeDrag || e.pointerId !== activeDrag.pointerId) return;
    const side = activeDrag.side;
    activeDrag = null;
    const el = e.currentTarget as HTMLElement;
    try {
      if (el.hasPointerCapture(e.pointerId)) {
        el.releasePointerCapture(e.pointerId);
      }
    } catch { /* ignore */ }
    if (side === 'channel') saveSidebarWidth(CHANNEL_W_KEY, channelSidebarWidth);
    else saveSidebarWidth(MEMBER_W_KEY, memberSidebarWidth);
  }

  function resetSidebarWidth(side: 'channel' | 'member') {
    activeDrag = null;
    if (side === 'channel') {
      channelSidebarWidth = DEFAULT_SIDEBAR_W;
      saveSidebarWidth(CHANNEL_W_KEY, DEFAULT_SIDEBAR_W);
    } else {
      memberSidebarWidth = DEFAULT_SIDEBAR_W;
      saveSidebarWidth(MEMBER_W_KEY, DEFAULT_SIDEBAR_W);
    }
  }

  const modalData = $derived(ui.modalData as { userId?: string; displayName?: string; username?: string; spaceId?: string; channelId?: string } | null);
  const profileTitle = $derived(modalData?.displayName ?? modalData?.username ?? 'Profil');
  const spaceModalTitle = $derived(
    modalData?.spaceId ? spaces.spaces.find(s => s.id === modalData.spaceId)?.name : null
  );

  let manualStreamerDisable = $state(false);
  let userExplicitlyDisabled = $state(false);
  let wasAutoEnabled = $state(false);

  let bgVideoEl: HTMLVideoElement | undefined = $state();

  /** Background media must NEVER emit audio. Enforced at bind, metadata load and src swaps. */
  function enforceBgVideoSilent(el: HTMLVideoElement | null | undefined) {
    if (!el) return;
    el.muted = true;
    el.volume = 0;
  }

  $effect(() => {
    enforceBgVideoSilent(bgVideoEl);
  });

  $effect(() => {
    if (media.isScreenSharing && $streamerMode.autoEnableOnScreenShare && !$streamerMode.enabled && !manualStreamerDisable && !userExplicitlyDisabled) {
      wasAutoEnabled = true;
      streamerMode.setEnabled(true);
    }
  });

  $effect(() => {
    if (!media.isScreenSharing && wasAutoEnabled && $streamerMode.autoDisableOnScreenShareEnd && $streamerMode.enabled) {
      streamerMode.setEnabled(false);
    }
    if (!media.isScreenSharing) {
      manualStreamerDisable = false;
      userExplicitlyDisabled = false;
      wasAutoEnabled = false;
    }
  });

  function toggleStreamerManual() {
    if ($streamerMode.enabled) {
      userExplicitlyDisabled = true;
    }
    streamerMode.toggle();
  }

  function closeModal() {
    uiStore.closeModal();
  }

  function openStreamerSettings() {
    uiStore.setSettingsTab('streamer');
    uiStore.openModal('settings');
  }

  import { listen } from '@tauri-apps/api/event';
  import { onDestroy } from 'svelte';

  const unlistens: Array<() => void> = [];
  let destroyed = false;

  /**
   * Per-resource debounced + in-flight coalescing scheduler.
   * Prevents rapid bursts of realtime events from triggering overlapping IPC storms.
   */
  function createCoalescedReloader(fn: () => Promise<unknown> | void, delayMs: number) {
    let timer: ReturnType<typeof setTimeout> | null = null;
    let inFlight = false;
    let pendingAfterFlight = false;

    const run = async () => {
      timer = null;
      if (destroyed) return;
      if (inFlight) {
        pendingAfterFlight = true;
        return;
      }
      inFlight = true;
      try {
        await fn();
      } catch { /* ignored */ } finally {
        inFlight = false;
        if (pendingAfterFlight && !destroyed) {
          pendingAfterFlight = false;
          schedule(delayMs);
        }
      }
    };

    const schedule = (customDelay = delayMs) => {
      if (destroyed) return;
      if (inFlight) {
        pendingAfterFlight = true;
        return;
      }
      if (timer !== null) clearTimeout(timer);
      timer = setTimeout(() => { void run(); }, customDelay);
    };

    const cancel = () => {
      pendingAfterFlight = false;
      if (timer !== null) {
        clearTimeout(timer);
        timer = null;
      }
    };

    return { schedule, cancel };
  }

  const spacesReloader = createCoalescedReloader(() => spaceStore.loadSpaces(), 180);
  const dmsReloader = createCoalescedReloader(() => spaceStore.loadDms(), 220);
  const channelsReloader = createCoalescedReloader(() => {
    const sid = $uiStore.activeSpaceId;
    if (sid) return spaceStore.loadChannels(sid);
  }, 180);
  const permissionsReloader = createCoalescedReloader(() => {
    const sid = $uiStore.activeSpaceId;
    const cid = $uiStore.activeChannelId;
    if (sid) return permissionsStore.refresh(sid, cid ?? undefined);
  }, 180);
  const selfProfileReloader = createCoalescedReloader(() => authStore.refreshRemoteProfile(), 200);
  const mlsAllSyncer = createCoalescedReloader(async () => {
    await mlsApi.publishKeyPackages().catch(() => {});
    const statuses = await mlsApi.syncAll().catch(() => []);
    for (const st of statuses) {
      messageStore.setMlsPending(st.channelId, st.pendingHandshake && !st.ready ? st.statusMessage : null);
    }
  }, 320);

  type UserUpdatedPayload = {
    id?: string;
    userId?: string;
    user_id?: string;
    revision?: string;
    username?: string | null;
    display_name?: string | null;
    avatar_hash?: string | null;
    banner_hash?: string | null;
    custom_status?: string | null;
    profile_gradient?: string | null;
    total_game_seconds?: number | null;
    total_music_seconds?: number | null;
    show_activity_badges?: boolean | null;
    unique_games_count?: number | null;
    unique_artists_count?: number | null;
  };

  /**
   * Canonical revision of the user-visible profile fields.
   * Mirrors `profile_revision` in `src-tauri/src/commands/social.rs` (same field
   * order): the backend supplies it on its own emits, and realtime `users` rows
   * are reduced to it here. Identical revision => nothing the user can see
   * changed, including the echo of our own `refresh_profile` call.
   */
  function profileRevision(p: UserUpdatedPayload): string | null {
    if (typeof p.revision === 'string' && p.revision.length > 0) return p.revision;
    const hasFields =
      p.username !== undefined ||
      p.display_name !== undefined ||
      p.avatar_hash !== undefined ||
      p.banner_hash !== undefined ||
      p.custom_status !== undefined ||
      p.profile_gradient !== undefined ||
      p.total_game_seconds !== undefined ||
      p.total_music_seconds !== undefined ||
      p.show_activity_badges !== undefined ||
      p.unique_games_count !== undefined ||
      p.unique_artists_count !== undefined;
    if (!hasFields) return null;
    return JSON.stringify([
      p.username ?? null,
      p.display_name ?? null,
      p.avatar_hash ?? null,
      p.banner_hash ?? null,
      p.custom_status ?? null,
      p.profile_gradient ?? null,
      p.total_game_seconds ?? null,
      p.total_music_seconds ?? null,
      p.show_activity_badges ?? null,
      p.unique_games_count ?? null,
      p.unique_artists_count ?? null,
    ]);
  }

  /** Last `user:updated` revision handled, keyed by user id (echo/no-op dedupe). */
  let lastUserRevisionKey: string | null = null;

  async function syncMlsChannelReactive(channelId?: string | null) {
    if (!channelId) {
      mlsAllSyncer.schedule(120);
      return;
    }
    try {
      const st = await mlsApi.syncChannel(channelId);
      messageStore.setMlsPending(st.channelId, st.pendingHandshake && !st.ready ? st.statusMessage : null);
      if (st.ready && (st.consumedWelcome || st.appliedCommits > 0 || st.addedMembers > 0)) {
        void mediaStore.refreshE2eeKey(channelId);
        if (($uiStore.activeChannelId ?? $uiStore.activeDmId) === channelId) {
          void messageStore.loadMessages(channelId);
        }
      }
    } catch {
      // Best-effort reactive sync
    }
  }

  function addRealtimeListener<T>(eventName: string, handler: (e: { payload: T }) => void) {
    listen<T>(eventName, handler)
      .then((u) => {
        if (destroyed) u();
        else unlistens.push(u);
      })
      .catch(() => {});
  }

  $effect(() => {
    void syncNotificationUiStateToRust({
      activeChannelId: ui.activeChannelId ?? ui.activeDmId ?? null,
    });
  });

  function navigateNotificationTarget(target: { spaceId?: string | null; channelId?: string | null } | null) {
    if (!target?.channelId) return;
    if (target.spaceId) {
      void uiStore.navigateSpace(target.spaceId).then(() => {
        uiStore.navigate(target.spaceId!, target.channelId!);
      });
    } else {
      spaceStore.unhideDm(target.channelId);
      if (!$spaceStore.dmChannels.some((c) => c.id === target.channelId)) {
        void spaceStore.loadDms();
      }
      uiStore.navigateDm(target.channelId);
    }
  }

  onMount(() => {
    void spaceStore.loadAllLocalChannels();
    void spaceStore.loadSpaces().then(() => {
      void spaceStore.loadAllLocalChannels();
      void messageApi.syncReadStates().catch(() => {});
      mlsAllSyncer.schedule(80);
    });
    spaceStore.loadDms();
    void friendsStore.load();
    unlistens.push(friendsStore.initRealtime(() => $authStore.identity?.id ?? null));
    unlistens.push(initNotificationListeners());
    void messageStore.initRealtime(() => ui.activeChannelId ?? ui.activeDmId);

    void notificationApi.consumeLastTarget().then((target) => {
      if (target) navigateNotificationTarget(target);
    }).catch(() => {});

    addRealtimeListener<{ spaceId?: string | null; channelId?: string }>('veilanon:navigate-notification', (e) => {
      navigateNotificationTarget(e.payload);
    });

    // Publish OpenMLS KeyPackages immediately on login / session restore.
    void mlsApi.publishKeyPackages().catch(() => {});

    addRealtimeListener('spaces:changed', () => {
      spacesReloader.schedule();
      mlsAllSyncer.schedule(350);
    });

    addRealtimeListener<{ spaceId: string }>('space:deleted', (e) => {
      if (ui.activeSpaceId === e.payload?.spaceId) {
        uiStore.navigate(null, null);
      }
      spacesReloader.schedule(60);
    });

    addRealtimeListener<{ id?: string; channel_id?: string }>('channels:changed', (e) => {
      if ($uiStore.activeSpaceId) {
        channelsReloader.schedule();
        permissionsReloader.schedule();
      }
      dmsReloader.schedule();
      const cid = e.payload?.id ?? e.payload?.channel_id;
      if (cid) {
        void syncMlsChannelReactive(cid);
      } else {
        mlsAllSyncer.schedule(350);
      }
    });

    addRealtimeListener<UserUpdatedPayload>('user:updated', (e) => {
      const payload = e.payload ?? {};
      const self = $authStore.identity;
      const eventUserId = payload.id ?? payload.userId ?? payload.user_id ?? null;
      const isSelf = self !== null && (!eventUserId || eventUserId === self.id);

      // Backend `refresh_profile` now emits only when the payload actually
      // changed, and always includes a `revision`. Realtime `users` rows are
      // reduced to the same revision here. An identical revision means the
      // visible profile did not change (this also catches the echo of our own
      // refresh), so bail out instead of scheduling another round trip.
      const revision = profileRevision(payload);
      if (revision) {
        const revisionKey = `${eventUserId ?? self?.id ?? 'self'}:${revision}`;
        if (revisionKey === lastUserRevisionKey) {
          return;
        }
        lastUserRevisionKey = revisionKey;
      }

      if (isSelf) {
        selfProfileReloader.schedule();
      }
      spacesReloader.schedule();
      dmsReloader.schedule();
    });

    addRealtimeListener('space:updated', () => {
      spacesReloader.schedule();
    });

    addRealtimeListener('roles:changed', () => {
      if ($uiStore.activeSpaceId) {
        channelsReloader.schedule();
        permissionsReloader.schedule();
      }
    });

    addRealtimeListener<{
      userId?: string;
      totalGameSeconds?: number;
      totalMusicSeconds?: number;
      showActivityBadges?: boolean;
      uniqueGamesCount?: number;
      uniqueArtistsCount?: number;
    }>('veilanon:activity-badges-updated', (e) => {
      const p = e.payload;
      const self = $authStore.identity;
      if (!p || !self) return;
      if (p.userId && p.userId !== self.id) return;
      authStore.updateIdentity({
        ...(p.totalGameSeconds !== undefined ? { totalGameSeconds: p.totalGameSeconds } : {}),
        ...(p.totalMusicSeconds !== undefined ? { totalMusicSeconds: p.totalMusicSeconds } : {}),
        ...(p.showActivityBadges !== undefined ? { showActivityBadges: p.showActivityBadges } : {}),
        ...(p.uniqueGamesCount !== undefined ? { uniqueGamesCount: p.uniqueGamesCount } : {}),
        ...(p.uniqueArtistsCount !== undefined ? { uniqueArtistsCount: p.uniqueArtistsCount } : {}),
      });
    });

    addRealtimeListener('members:changed', () => {
      if ($uiStore.activeSpaceId) {
        channelsReloader.schedule();
        permissionsReloader.schedule();
      }
      dmsReloader.schedule();
      // When a new member joins a space, online MLS members automatically welcome them.
      mlsAllSyncer.schedule(320);
    });

    addRealtimeListener<MlsWelcomeEventPayload>('mls:welcome', (e) => {
      if (!shouldHandleMlsWelcomeEvent(e.payload, $authStore.identity?.id)) return;
      void syncMlsChannelReactive(e.payload?.channel_id ?? null);
    });

    addRealtimeListener<{ channel_id?: string }>('mls:commit', (e) => {
      void syncMlsChannelReactive(e.payload?.channel_id ?? null);
    });

    addRealtimeListener<{ user_id?: string; consumed?: boolean }>('mls:key-package', (e) => {
      const selfId = $authStore.identity?.id;
      if (e.payload?.consumed) return;
      if (e.payload?.user_id && selfId && e.payload.user_id === selfId) return;
      mlsAllSyncer.schedule(350);
    });

    addRealtimeListener<{ channelId?: string; ready?: boolean }>('mls:session-updated', (e) => {
      const cid = e.payload?.channelId;
      if (cid && e.payload?.ready) {
        void mediaStore.refreshE2eeKey(cid);
      }
    });

    addRealtimeListener<{ connected?: boolean }>('veilanon:realtime-status', (e) => {
      if (e.payload?.connected) {
        mlsAllSyncer.schedule(450);
      }
    });

    addRealtimeListener('presence:changed', () => {
      dmsReloader.schedule();
    });

    addRealtimeListener('friends:changed', () => {
      dmsReloader.schedule();
    });

    const onGlobalKeydown = (e: KeyboardEvent) => {
      if ((e.ctrlKey || e.metaKey) && !e.shiftKey && !e.altKey && e.key.toLowerCase() === 'k') {
        e.preventDefault();
        uiStore.toggleQuickSwitcher();
      }
    };
    window.addEventListener('keydown', onGlobalKeydown);
    unlistens.push(() => window.removeEventListener('keydown', onGlobalKeydown));
  });

  onDestroy(() => {
    destroyed = true;
    spacesReloader.cancel();
    dmsReloader.cancel();
    channelsReloader.cancel();
    permissionsReloader.cancel();
    selfProfileReloader.cancel();
    mlsAllSyncer.cancel();
    for (const u of unlistens) {
      try { u(); } catch { /* ignored */ }
    }
    unlistens.length = 0;
  });
</script>

<StreamerBanner onOpenSettings={openStreamerSettings} onToggle={toggleStreamerManual} />

{#if ui.customBgVideo || ui.customBgImage}
  <div class="veil-media-bg" aria-hidden="true">
    {#if ui.customBgVideo}
      <!-- svelte-ignore a11y_media_has_caption -->
      <video
        class="veil-media-bg-content"
        src={ui.customBgVideo}
        autoplay
        muted
        loop
        playsinline
        preload="metadata"
        controlsList="nodownload noremoteplayback"
        disablePictureInPicture
        disableremoteplayback
        bind:this={bgVideoEl}
        onloadedmetadata={() => enforceBgVideoSilent(bgVideoEl)}
        style="opacity: {ui.customBgOpacity};"
        onerror={() => uiStore.clearMediaOnError()}
      ></video>
    {:else if ui.customBgImage}
      <img
        class="veil-media-bg-content"
        src={ui.customBgImage}
        alt=""
        style="opacity: {ui.customBgOpacity};"
        onerror={() => uiStore.clearMediaOnError()}
      />
    {/if}
    <div class="veil-media-scrim"></div>
  </div>
{/if}

<div
  class="veil-app"
  class:with-members={shouldRenderMembers}
  class:with-dm-profile={shouldRenderDmProfile}
  class:is-resizing={resizingSide !== null}
  class:veil-has-custom-bg={!!(ui.customBgVideo || ui.customBgImage)}
  data-has-custom-bg={!!(ui.customBgVideo || ui.customBgImage)}
  style="--channel-sidebar-width: {channelSidebarWidth}px; --member-sidebar-width: {memberSidebarWidth}px; --channel-list-width: {channelSidebarWidth}px; --member-list-width: {memberSidebarWidth}px; --community-banner-height: {COMMUNITY_BANNER_HEIGHT_PX}px;"
>
  <!-- Space sidebar -->
  <Sidebar />

  <!-- Channel list (conditionally visible on mobile) -->
  <ChannelList open={ui.showChannelList} />

  <!-- Bottom-left Unified User Bar (anchored to extreme bottom-left corner) -->
  <BottomUserBar />

  <div
    class="veil-resize-handle veil-resize-channel"
    class:active={resizingSide === 'channel'}
    role="separator"
    aria-orientation="vertical"
    aria-label="Kanal listesi genişliğini ayarla"
    title="Sürükleyerek genişliği ayarla (sıfırlamak için çift tıkla)"
    onpointerdown={(e) => onResizePointerDown('channel', e)}
    onpointermove={onResizePointerMove}
    onpointerup={onResizePointerEnd}
    onpointercancel={onResizePointerEnd}
    onlostpointercapture={onResizePointerEnd}
    ondblclick={() => resetSidebarWidth('channel')}
  ></div>

  <!-- Main content area -->
  <main class="veil-main">
    {#if activeChatId && activeMlsPendingMessage}
      <div class="veil-mls-pending-banner" role="status" aria-live="polite">
        <div class="veil-mls-pending-dot" aria-hidden="true"></div>
        <span class="veil-mls-pending-text">{activeMlsPendingMessage}</span>
        <button
          type="button"
          class="veil-mls-pending-retry"
          disabled={retryingMls}
          onclick={() => void retryActiveMlsHandshake()}
        >
          {retryingMls ? 'Kontrol ediliyor…' : 'Yenile'}
        </button>
      </div>
    {/if}
    {#if ui.activeChannelId || ui.activeDmId}
      <ChatView
        channelId={ui.activeChannelId ?? ui.activeDmId ?? ''}
        isDm={!ui.activeChannelId}
      />
    {:else if ui.activeSpaceId}
      <div class="veil-channel-loading-wrap" style="flex:1;display:flex;align-items:center;justify-content:center;height:100%;min-height:300px;">
        <div class="veil-spinner"></div>
      </div>
    {:else}
      {#await HomePromise then { default: Home }}
        <Home />
      {:catch}
        <div class="veil-home-loading"><div class="veil-spinner"></div></div>
      {/await}
    {/if}
  </main>

  <!-- Member list (rendered for spaces and group DMs) or DM profile panel (1:1 DMs) -->
  {#if shouldRenderMembers}
    <div
      class="veil-resize-handle veil-resize-members"
      class:active={resizingSide === 'member'}
      role="separator"
      aria-orientation="vertical"
      aria-label="Üye listesi genişliğini ayarla"
      title="Sürükleyerek genişliği ayarla (sıfırlamak için çift tıkla)"
      onpointerdown={(e) => onResizePointerDown('member', e)}
      onpointermove={onResizePointerMove}
      onpointerup={onResizePointerEnd}
      onpointercancel={onResizePointerEnd}
      onlostpointercapture={onResizePointerEnd}
      ondblclick={() => resetSidebarWidth('member')}
    ></div>
    <MemberList />
  {:else if shouldRenderDmProfile && activeDmChannel}
    <DmProfileSidebar dmChannel={activeDmChannel} />
  {/if}
</div>

{#if media.isInCall}
  {#await loadFloatingVideoPiP() then { default: FloatingVideoPiP }}
    <FloatingVideoPiP />
  {/await}
{/if}

<!-- Modals -->
{#if ui.openModal === 'settings'}
  {#await loadSettingsModal() then { default: SettingsModal }}
    <SettingsModal />
  {/await}
{:else if ui.openModal === 'create-space'}
  <Modal open title="Topluluk Oluştur" onClose={closeModal}>
    {#await loadCreateSpace() then { default: CreateSpace }}
      <CreateSpace />
    {/await}
  </Modal>
{:else if ui.openModal === 'create-channel'}
  <Modal open title="Kanal Oluştur" onClose={closeModal}>
    {#await loadCreateChannel() then { default: CreateChannelModal }}
      <CreateChannelModal />
    {/await}
  </Modal>
{:else if ui.openModal === 'create-group-dm'}
  <Modal open title="Yeni Grup Sohbeti" onClose={closeModal}>
    {#await loadCreateGroupDm() then { default: CreateGroupDmModal }}
      <CreateGroupDmModal />
    {/await}
  </Modal>
{:else if ui.openModal === 'invite'}
  <Modal open title="Davet" onClose={closeModal}>
    {#await loadInviteModal() then { default: InviteModal }}
      <InviteModal />
    {/await}
  </Modal>
{:else if ui.openModal === 'user-profile'}
  <Modal open hideHeader onClose={closeModal}>
    {#key modalData?.userId ?? 'self'}
      {#await loadUserProfile() then { default: UserProfile }}
        <UserProfile />
      {/await}
    {/key}
  </Modal>
{:else if ui.openModal === 'channel-edit'}
  <Modal open title="Kanal Ayarları & İzinler" size="xl" onClose={closeModal}>
    {#await loadChannelSettings() then { default: ChannelSettingsModal }}
      <ChannelSettingsModal />
    {/await}
  </Modal>
{:else if ui.openModal === 'channel-settings' || ui.openModal === 'space-settings'}
  {#if modalData?.channelId}
    <Modal open title="Kanal Ayarları & İzinler" size="xl" onClose={closeModal}>
      {#await loadChannelSettings() then { default: ChannelSettingsModal }}
        <ChannelSettingsModal />
      {/await}
    </Modal>
  {:else}
    <Modal open title={spaceModalTitle ?? 'Topluluk Ayarları'} size="xl" onClose={closeModal}>
      {#await loadSpaceSettings() then { default: SpaceSettings }}
        <SpaceSettings channelSidebarWidth={channelSidebarWidth} />
      {/await}
    </Modal>
  {/if}
{:else if ui.openModal === 'role-editor'}
  <Modal open title="Rol" onClose={closeModal}>
    {#await loadRoleEditor() then { default: RoleEditor }}
      <RoleEditor />
    {/await}
  </Modal>
{:else if ui.openModal === 'screen-share-picker'}
  {#await loadScreenSharePicker() then { default: ScreenSharePickerModal }}
    <ScreenSharePickerModal />
  {/await}
{/if}

<!-- Global Quick Switcher (Ctrl+K / Cmd+K) -->
{#if ui.quickSwitcherOpen}
  {#await loadQuickSwitcher() then { default: QuickSwitcher }}
    <QuickSwitcher open={ui.quickSwitcherOpen} onClose={() => uiStore.closeQuickSwitcher()} />
  {/await}
{/if}

<!-- Custom confirmation dialog — replaces browser/webview confirm() -->
<ConfirmDialog />
<!-- Custom input dialog — replaces browser/webview prompt() -->
<InputDialog />
<LinkGuardModal />

<style>
  .veil-main { position: relative; }
  .veil-resize-handle {
    position: absolute;
    top: 0;
    bottom: 0;
    width: 8px;
    cursor: col-resize;
    z-index: 30;
    background: transparent;
    touch-action: none;
  }
  .veil-resize-handle::after {
    content: '';
    position: absolute;
    top: 0;
    bottom: 0;
    left: 3px;
    width: 2px;
    background: transparent;
    transition: background-color 120ms ease;
    pointer-events: none;
  }
  .veil-resize-handle:hover::after,
  .veil-resize-handle.active::after {
    background: rgba(16, 185, 129, 0.7);
  }
  .veil-resize-channel {
    left: calc(var(--sidebar-width) + var(--channel-sidebar-width) - 4px);
  }
  .veil-resize-members {
    right: calc(var(--member-sidebar-width) - 4px);
  }
  @media (max-width: 768px) {
    .veil-resize-handle {
      display: none;
    }
  }
  .veil-mls-pending-banner {
    display: flex;
    align-items: center;
    gap: 10px;
    padding: 8px 14px;
    background: color-mix(in srgb, var(--veil-brand, #7c3aed) 14%, var(--veil-bg-elevated, #151822));
    border-bottom: 1px solid color-mix(in srgb, var(--veil-brand, #7c3aed) 32%, transparent);
    color: var(--veil-text-primary, #eef2ff);
    font-size: 12.5px;
    line-height: 1.35;
    z-index: var(--z-header);
  }
  .veil-mls-pending-dot {
    width: 8px;
    height: 8px;
    border-radius: 999px;
    background: var(--veil-brand, #8b5cf6);
    flex-shrink: 0;
    animation: veil-mls-pulse 1.6s ease-in-out infinite;
  }
  .veil-mls-pending-text {
    flex: 1;
    min-width: 0;
  }
  .veil-mls-pending-retry {
    border: 1px solid color-mix(in srgb, var(--veil-brand, #8b5cf6) 45%, transparent);
    background: color-mix(in srgb, var(--veil-brand, #8b5cf6) 20%, transparent);
    color: inherit;
    border-radius: 6px;
    padding: 4px 10px;
    font-size: 12px;
    font-weight: 600;
    cursor: pointer;
    flex-shrink: 0;
  }
  .veil-mls-pending-retry:hover:not(:disabled) {
    background: color-mix(in srgb, var(--veil-brand, #8b5cf6) 32%, transparent);
  }
  .veil-mls-pending-retry:disabled {
    opacity: 0.6;
    cursor: default;
  }
  @keyframes veil-mls-pulse {
    0%, 100% { opacity: 0.45; transform: scale(0.92); }
    50% { opacity: 1; transform: scale(1.15); }
  }
</style>

