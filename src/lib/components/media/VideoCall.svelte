<script lang="ts">
  import { onMount, onDestroy, untrack } from 'svelte';
  import type { Room, RemoteParticipant } from 'livekit-client';
  import { RoomEvent, Track } from 'livekit-client';
  import { mediaStore } from '$lib/stores/media';
  import { mediaSpeakingStore } from '$lib/stores/mediaLiveState';
  import { authStore } from '$lib/stores/auth';
  import { spaceStore } from '$lib/stores/spaces';
  import { friendsStore } from '$lib/stores/friends';
  import { uiStore } from '$lib/stores/ui';
  import { channelNameFor } from '$lib/utils/channel';
  import {
    findScreenSharePublications,
    isLiveScreenVideoPublication,
    isOwnScreenPublisher,
    isScreenPublisherIdentity,
    screenPublisherOwnerId,
  } from '$lib/utils/nativeScreenShare';
  import Avatar from '../ui/Avatar.svelte';
  import Icon from '../ui/Icon.svelte';
  import ParticipantGrid, { type ScreenShareEntry } from './ParticipantGrid.svelte';
  import DevicePopover from './DevicePopover.svelte';
  import AudioProcessingControls from './AudioProcessingControls.svelte';
  import ScreenShareQualityPopover from './ScreenShareQualityPopover.svelte';
  import SoundboardPopover from './SoundboardPopover.svelte';
  import ScreenShare from './ScreenShare.svelte';
  import { initSoundboard } from '$lib/stores/soundboard';

  let watchTogetherPromise: Promise<typeof import('./WatchTogether.svelte')> | null = null;
  function loadWatchTogether() {
    return (watchTogetherPromise ??= import('./WatchTogether.svelte'));
  }
  import { watchTogetherStore } from '$lib/stores/watchTogether';
  import {
    loadScreenShareQuality,
    SCREEN_SHARE_QUALITY_EVENT,
    type ScreenShareQuality,
  } from '$lib/utils/screenShareQuality';
  import { callStore } from '$lib/stores/call';
  import { settingsApi } from '$lib/api/tauri';

  let { hideTopbar = false }: { hideTopbar?: boolean } = $props();

  const media = $derived($mediaStore);
  const spaces = $derived($spaceStore);
  const ui = $derived($uiStore);
  const auth = $derived($authStore);
  const friendsState = $derived($friendsStore);
  const isDirectCall = $derived(media.callMode === 'direct_call');

  const directPeer = $derived.by(() => {
    const dm = media.channelId ? spaces.dmChannels.find((d) => d.id === media.channelId) : undefined;
    const peerId = media.directCallPeerId ?? dm?.peerId ?? null;
    const friend = peerId ? friendsState.friends.find((f) => f.userId === peerId) : undefined;
    const selfId = auth.identity?.id ?? null;
    const remoteParticipant = media.participants.find((p) => (p.userId ?? p.id) !== selfId);
    const dmName = dm?.name && !(dm.name.length === 36 && dm.name.includes('-')) ? dm.name : '';
    return {
      name: friend?.displayName || friend?.username || dmName || remoteParticipant?.name || '1:1 Arama',
      avatarHash: friend?.avatarHash ?? dm?.avatarHash ?? remoteParticipant?.avatarHash ?? null,
    };
  });

  const resolvedChannelName = $derived(
    (function() {
      if (isDirectCall) return directPeer.name;
      const name = channelNameFor(spaces.channelsBySpace, spaces.dmChannels, ui.activeSpaceId, media.channelId);
      if (name && name.length === 36 && name.includes('-')) return 'Ses Kanalı';
      return name || 'Ses Kanalı';
    })()
  );

  let containerEl = $state<HTMLDivElement | null>(null);
  let room = $state<Room | null>(null);
  let remotes = $state<RemoteParticipant[]>([]);
  let screenQuality = $state<ScreenShareQuality>(loadScreenShareQuality());
  let audioPopOpen = $state(false);
  let masterVolume = $state(Math.round(mediaStore.getMasterVolume() * 100));
  let deviceMenu = $state<'mic' | 'camera' | 'screen' | 'soundboard' | null>(null);
  let micAnchor = $state<HTMLButtonElement | null>(null);
  let cameraAnchor = $state<HTMLButtonElement | null>(null);
  let screenAnchor = $state<HTMLButtonElement | null>(null);
  const watchState = $derived($watchTogetherStore);
  const watchOpen = $derived(media.isInCall && (ui.watchTogetherOpen || watchState.isOpen));

  function closeWatchTogether(): void {
    const hasActiveSession = watchState.isOpen || Boolean(watchState.sessionId);
    watchTogetherStore.closeSession(hasActiveSession);
    uiStore.setWatchTogetherOpen(false);
  }
  let deviceIds = $state<{ input: string | null; output: string | null; video: string | null }>({
    input: null,
    output: null,
    video: null,
  });

  // Discord-style focus & fullscreen stage state
  let focusedTileId = $state<string | null>(null);
  let hideOthers = $state(false);
  let isNativeFullscreen = $state(false);
  let isCssFullscreen = $state(false);
  let fsChromeVisible = $state(true);
  let fsIdleTimer: ReturnType<typeof setTimeout> | null = null;

  // Watch Together + Screen Share co-viewing stage state
  let stageMode = $state<'watch' | 'screen' | 'split'>('watch');
  let activeScreenTileId = $state<string | null>(null);
  let prevScreenShareCount = 0;

  const isFullscreen = $derived(isNativeFullscreen || isCssFullscreen);

  // Track revision counter bumped on LiveKit room events so derived screenShares stays reactive.
  let trackRevCounter = 0;
  let trackRev = $state(0);
  let wiredRoom: Room | null = null;

  function syncParticipantsAndTracks() {
    const r = mediaStore.getRoom();
    if (r !== wiredRoom) {
      room = r;
    }
    if (!r) {
      remotes = [];
      trackRev = ++trackRevCounter;
      return;
    }
    // Exclude companion `screen:<userId>` publishers from human participant tiles
    // and participant counts; their tracks are merged into `activeScreenShares`.
    remotes = Array.from(r.remoteParticipants.values()).filter(
      (p) => !isScreenPublisherIdentity(p.identity)
    );
    trackRev = ++trackRevCounter;
  }

  $effect(() => {
    if (!media.isInCall || !media.channelId) {
      audioPopOpen = false;
      deviceMenu = null;
    }
  });

  $effect(() => {
    void media.connectionState;
    void media.participants;
    void media.isScreenSharing;
    void media.isCameraOn;

    const currentRoom = mediaStore.getRoom();
    if (currentRoom !== wiredRoom) {
      wiredRoom = currentRoom;
      room = currentRoom;
    }

    syncParticipantsAndTracks();
  });

  $effect(() => {
    const r = room;
    if (!r) return;

    const onRoomUpdate = () => {
      syncParticipantsAndTracks();
    };

    r.on(RoomEvent.ParticipantConnected, onRoomUpdate);
    r.on(RoomEvent.ParticipantDisconnected, onRoomUpdate);
    r.on(RoomEvent.ParticipantMetadataChanged, onRoomUpdate);
    r.on(RoomEvent.TrackPublished, onRoomUpdate);
    r.on(RoomEvent.TrackUnpublished, onRoomUpdate);
    r.on(RoomEvent.TrackSubscribed, onRoomUpdate);
    r.on(RoomEvent.TrackUnsubscribed, onRoomUpdate);
    r.on(RoomEvent.TrackMuted, onRoomUpdate);
    r.on(RoomEvent.TrackUnmuted, onRoomUpdate);
    r.on(RoomEvent.LocalTrackPublished, onRoomUpdate);
    r.on(RoomEvent.LocalTrackUnpublished, onRoomUpdate);
    r.on(RoomEvent.ConnectionStateChanged, onRoomUpdate);

    return () => {
      r.off(RoomEvent.ParticipantConnected, onRoomUpdate);
      r.off(RoomEvent.ParticipantDisconnected, onRoomUpdate);
      r.off(RoomEvent.ParticipantMetadataChanged, onRoomUpdate);
      r.off(RoomEvent.TrackPublished, onRoomUpdate);
      r.off(RoomEvent.TrackUnpublished, onRoomUpdate);
      r.off(RoomEvent.TrackSubscribed, onRoomUpdate);
      r.off(RoomEvent.TrackUnsubscribed, onRoomUpdate);
      r.off(RoomEvent.TrackMuted, onRoomUpdate);
      r.off(RoomEvent.TrackUnmuted, onRoomUpdate);
      r.off(RoomEvent.LocalTrackPublished, onRoomUpdate);
      r.off(RoomEvent.LocalTrackUnpublished, onRoomUpdate);
      r.off(RoomEvent.ConnectionStateChanged, onRoomUpdate);
    };
  });

  const activeScreenShares = $derived.by((): ScreenShareEntry[] => {
    void trackRev;
    void media.screenShareStopRev;
    const list: ScreenShareEntry[] = [];
    const seenOwners = new Set<string>();
    const localIdentity = room?.localParticipant?.identity ?? null;

    if (media.isScreenSharing && room?.localParticipant) {
      list.push({
        tileId: 's:local',
        participant: room.localParticipant,
        isLocal: true,
        identity: localIdentity || 'local',
      });
      if (localIdentity) seenOwners.add(localIdentity);
    }

    const allRemotes = room ? Array.from(room.remoteParticipants.values()) : [];
    for (const p of allRemotes) {
      // Never render our own Rust companion `screen:<ownUserId>` as a remote share.
      if (isOwnScreenPublisher(p.identity, localIdentity, p.metadata)) continue;
      const ownerId =
        screenPublisherOwnerId(p.identity, p.metadata) ?? p.identity ?? p.sid;
      const { primary, low } = findScreenSharePublications(p);
      // Only create a tile for a genuinely live, unmuted, non-suppressed video screen publication.
      // Audio-only or zombie `screen:<userId>` participants must never open a tile.
      const primaryLive =
        primary &&
        isLiveScreenVideoPublication(primary) &&
        !mediaStore.isScreenPublicationSuppressed(ownerId, primary.trackSid)
          ? primary
          : undefined;
      const lowLive =
        low &&
        isLiveScreenVideoPublication(low) &&
        !mediaStore.isScreenPublicationSuppressed(ownerId, low.trackSid)
          ? low
          : undefined;
      const activePub = primaryLive ?? lowLive;
      if (activePub) {
        if (seenOwners.has(ownerId)) continue;
        seenOwners.add(ownerId);
        list.push({
          tileId: `s:${ownerId}`,
          participant: p,
          isLocal: false,
          identity: ownerId,
        });
      }
    }

    return list;
  });

  const validTileIds = $derived.by(() => {
    const ids = new Set<string>();
    ids.add('p:local');
    for (const p of remotes) {
      ids.add(`p:${p.identity || p.sid}`);
    }
    for (const s of activeScreenShares) {
      ids.add(s.tileId);
    }
    return ids;
  });

  const isFocused = $derived(focusedTileId !== null && validTileIds.has(focusedTileId));
  const otherTileCount = $derived(isFocused ? Math.max(0, validTileIds.size - 1) : 0);

  const hasActiveScreenShare = $derived(activeScreenShares.length > 0);
  const activeScreenShare = $derived.by(() =>
    !hasActiveScreenShare
      ? null
      : (activeScreenShares.find((s) => s.tileId === activeScreenTileId) ?? activeScreenShares[0])
  );
  const coViewingActive = $derived(watchOpen && hasActiveScreenShare);
  const effectiveStageMode = $derived<'watch' | 'screen' | 'split'>(
    coViewingActive ? stageMode : 'watch'
  );
  const stripScreenShares = $derived(
    coViewingActive && effectiveStageMode !== 'watch' && activeScreenShare
      ? activeScreenShares.filter((s) => s.tileId !== activeScreenShare.tileId)
      : activeScreenShares
  );

  $effect(() => {
    const shares = activeScreenShares;
    const isWatch = watchOpen;
    if (!isWatch) {
      stageMode = 'watch';
      prevScreenShareCount = shares.length;
      return;
    }
    if (shares.length === 0) {
      activeScreenTileId = null;
      stageMode = 'watch';
      prevScreenShareCount = 0;
      return;
    }
    const curActiveTile = untrack(() => activeScreenTileId);
    const curStageMode = untrack(() => stageMode);
    if (!curActiveTile || !shares.some((s) => s.tileId === curActiveTile)) {
      activeScreenTileId = shares[0].tileId;
    }
    if (shares.length > prevScreenShareCount) {
      activeScreenTileId = shares[shares.length - 1].tileId;
      if (curStageMode === 'watch') {
        stageMode = 'split';
      }
    }
    prevScreenShareCount = shares.length;
  });

  $effect(() => {
    if (focusedTileId !== null && !validTileIds.has(focusedTileId)) {
      focusedTileId = null;
      hideOthers = false;
    }
  });

  function clearFsIdleTimer() {
    if (fsIdleTimer) {
      clearTimeout(fsIdleTimer);
      fsIdleTimer = null;
    }
  }

  function bumpFullscreenChrome() {
    if (!isFullscreen) {
      fsChromeVisible = true;
      clearFsIdleTimer();
      return;
    }
    fsChromeVisible = true;
    clearFsIdleTimer();
    fsIdleTimer = setTimeout(() => {
      // Keep the dock/chrome up while a device/menu popover is still open, no
      // matter which dock button it belongs to.
      if (isFullscreen && !audioPopOpen && !deviceMenu) {
        fsChromeVisible = false;
      }
    }, 1500);
  }

  $effect(() => {
    const popoverOpen = !!(deviceMenu || audioPopOpen);
    if (!isFullscreen) {
      clearFsIdleTimer();
      fsChromeVisible = true;
      return;
    }
    if (popoverOpen) {
      // Opening a popover cancels the idle countdown; closing it restarts it.
      clearFsIdleTimer();
      fsChromeVisible = true;
      return;
    }
    bumpFullscreenChrome();
  });

  function focusTile(tileId: string) {
    if (watchOpen && tileId.startsWith('s:')) {
      activeScreenTileId = tileId;
      stageMode = 'screen';
      focusedTileId = null;
      return;
    }
    focusedTileId = tileId;
  }

  function exitFocus() {
    focusedTileId = null;
    hideOthers = false;
  }

  function toggleHideOthers() {
    if (!isFocused) return;
    hideOthers = !hideOthers;
    if (isFullscreen) bumpFullscreenChrome();
  }

  export async function toggleFullscreen() {
    if (!containerEl) return;
    if (isNativeFullscreen || isCssFullscreen) {
      if (document.fullscreenElement) {
        await document.exitFullscreen().catch(() => {});
      }
      isCssFullscreen = false;
      return;
    }

    try {
      if (typeof containerEl.requestFullscreen === 'function') {
        await containerEl.requestFullscreen();
        if (document.fullscreenElement !== containerEl) {
          isCssFullscreen = true;
        }
      } else {
        isCssFullscreen = true;
      }
    } catch {
      isCssFullscreen = true;
    }
  }

  function applyMasterVolume(val: number) {
    masterVolume = val;
    mediaStore.setMasterVolume(val / 100);
  }

  onMount(() => {
    syncParticipantsAndTracks();
    void loadDeviceIds();
    // Receiving soundboard sounds must work even if the popover was never opened.
    initSoundboard();

    const onFullscreenChange = () => {
      isNativeFullscreen = !!containerEl && document.fullscreenElement === containerEl;
      if (isNativeFullscreen) {
        isCssFullscreen = false;
      } else if (!isCssFullscreen) {
        clearFsIdleTimer();
        fsChromeVisible = true;
      }
    };

    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'f' || e.key === 'F') {
        if (e.ctrlKey || e.metaKey || e.altKey || $uiStore.openModal) return;
        const el = e.target as HTMLElement | null;
        const tag = el?.tagName?.toLowerCase();
        if (el?.isContentEditable || (tag && ['input', 'textarea', 'select'].includes(tag))) return;
        e.preventDefault();
        void toggleFullscreen();
        return;
      }
      if (e.key === 'Escape') {
        if (audioPopOpen) { audioPopOpen = false; return; }
        if (deviceMenu) { deviceMenu = null; return; }
        if (watchOpen) { closeWatchTogether(); return; }
        if (document.fullscreenElement) { void document.exitFullscreen().catch(() => {}); return; }
        if (isCssFullscreen) {
          e.preventDefault();
          isCssFullscreen = false;
        }
      }
    };

    const onPointerDown = (e: MouseEvent) => {
      if (!deviceMenu) return;
      const target = e.target as Element | null;
      if (!target) return;
      if (target.closest('[data-popover-root]')) return;
      if (target.closest('.ld-dock-anchor')) return;
      deviceMenu = null;
    };

    const onSettingsUpdated = () => { void loadDeviceIds(); };
    const onScreenQualityChanged = () => { screenQuality = loadScreenShareQuality(); };
    document.addEventListener('fullscreenchange', onFullscreenChange);
    window.addEventListener('keydown', onKeyDown);
    window.addEventListener('veilanon:settings-updated', onSettingsUpdated);
    window.addEventListener(SCREEN_SHARE_QUALITY_EVENT, onScreenQualityChanged);
    document.addEventListener('mousedown', onPointerDown, true);

    return () => {
      clearFsIdleTimer();
      document.removeEventListener('fullscreenchange', onFullscreenChange);
      window.removeEventListener('keydown', onKeyDown);
      window.removeEventListener('veilanon:settings-updated', onSettingsUpdated);
      window.removeEventListener(SCREEN_SHARE_QUALITY_EVENT, onScreenQualityChanged);
      document.removeEventListener('mousedown', onPointerDown, true);
    };
  });

  async function loadDeviceIds() {
    try {
      const s = await settingsApi.get();
      deviceIds = {
        input: s.inputDeviceId ?? null,
        output: s.outputDeviceId ?? null,
        video: s.videoDeviceId ?? null,
      };
      const outVol = (s as { outputVolume?: number }).outputVolume;
      if (outVol !== undefined) {
        const clampedVol = Math.min(100, Math.max(0, Math.round(outVol)));
        masterVolume = clampedVol;
        mediaStore.setMasterVolume(clampedVol / 100);
      }
    } catch { /* defaults */ }
  }

  async function pickDevice(kind: 'audioinput' | 'audiooutput' | 'videoinput', deviceId: string) {
    const normalizedId = deviceId && deviceId !== 'default' ? deviceId : null;
    deviceIds = {
      input: kind === 'audioinput' ? normalizedId : deviceIds.input,
      output: kind === 'audiooutput' ? normalizedId : deviceIds.output,
      video: kind === 'videoinput' ? normalizedId : deviceIds.video,
    };
    // Persist FIRST: mediaStore.switchActiveDevice re-reads settings through
    // loadAudioOpts(), so switching before the save made it read the old device
    // and could unmute/enable fallback capture with the previous constraints.
    try {
      const s = await settingsApi.get();
      const patch =
        kind === 'audioinput'
          ? { inputDeviceId: normalizedId }
          : kind === 'audiooutput'
            ? { outputDeviceId: normalizedId }
            : { videoDeviceId: normalizedId };
      await settingsApi.update({ ...s, ...patch });
      window.dispatchEvent(new CustomEvent('veilanon:settings-updated'));
    } catch { /* persistence best effort */ }
    try {
      await mediaStore.switchActiveDevice(kind, normalizedId);
    } catch { /* best effort */ }
  }

  async function updateScreenQuality(next: ScreenShareQuality) {
    screenQuality = next;
    await mediaStore.applyScreenShareQuality(next);
  }

  async function toggleScreenShareDirect() {
    if (media.isScreenSharing) {
      await mediaStore.stopScreenShare();
    } else {
      uiStore.openModal('screen-share-picker');
    }
  }

  function toggleDeviceMenu(menu: 'mic' | 'camera' | 'screen' | 'soundboard') {
    deviceMenu = deviceMenu === menu ? null : menu;
  }

  onDestroy(() => {
    clearFsIdleTimer();
  });
</script>

<!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
<div
  class="veil-video-call"
  class:is-fullscreen={isFullscreen}
  class:css-fullscreen={isCssFullscreen}
  class:is-focused={isFocused}
  class:fs-chrome-hidden={isFullscreen && !fsChromeVisible}
  bind:this={containerEl}
  onmousemove={bumpFullscreenChrome}
  onpointermove={bumpFullscreenChrome}
  onmousedown={bumpFullscreenChrome}
  role="region"
  aria-label="Görüntülü görüşme"
>
  <!-- Top Bar (Shown in DM/floating stage or fullscreen; hidden inside voice channels where ChatView provides the single 48px header) -->
  {#if (!hideTopbar || isFullscreen) && !(isFullscreen && isFocused)}
    <header class="veil-vc-topbar">
      <div class="veil-vc-topbar-left">
        <span class="veil-vc-room">
          {#if isDirectCall}
            <Avatar name={directPeer.name} hash={directPeer.avatarHash} size="sm" />
            <span class="veil-vc-room-title">{resolvedChannelName}</span>
            <span class="veil-vc-direct-pill">
              {media.directCallPhase === 'ringing' ? 'Aranıyor…' : '1:1 Arama'}
            </span>
          {:else}
            <Icon name="volume" size={14} />
            <span class="veil-vc-room-title">{resolvedChannelName}</span>
          {/if}
        </span>
        <span
          class="veil-vc-e2ee-lock"
          title={media.isE2ee ? 'Uçtan Uca Şifreli (E2EE)' : 'E2EE Bekleniyor'}
          aria-label="Uçtan Uca Şifreli (E2EE)"
          role="status"
        >
          <Icon name="lock" size={13} />
        </span>
      </div>

      <div class="veil-vc-topbar-right">
        {#if isFocused}
          <button
            type="button"
            class="veil-topbar-pill-btn"
            onclick={exitFocus}
            title="Odaktan Çık (Eşit Görünüm)"
            aria-label="Odaktan çık"
          >
            <Icon name="grid" size={13} />
            <span>Odaktan Çık</span>
          </button>
        {/if}

      </div>
    </header>
  {/if}

  <!-- Main Unified Discord Call & Stream Stage -->
  <main class="veil-vc-content" class:watch-active={watchOpen}>
    {#if watchOpen && coViewingActive}
      <div class="veil-vc-stage-bar" role="toolbar" aria-label="Sahne görünüm modu">
        <div class="veil-vc-stage-modes">
          <button
            type="button"
            class="veil-stage-mode-btn"
            class:active={effectiveStageMode === 'watch'}
            onclick={() => (stageMode = 'watch')}
          >
            Birlikte İzle
          </button>
          <button
            type="button"
            class="veil-stage-mode-btn"
            class:active={effectiveStageMode === 'split'}
            onclick={() => (stageMode = 'split')}
          >
            Yan Yana
          </button>
          <button
            type="button"
            class="veil-stage-mode-btn"
            class:active={effectiveStageMode === 'screen'}
            onclick={() => (stageMode = 'screen')}
          >
            Ekran Paylaşımı
          </button>
        </div>

        <div class="veil-vc-stage-bar-right">
          {#if activeScreenShares.length > 1}
            <div class="veil-vc-stream-chips" role="group" aria-label="Aktif ekran paylaşımları">
              {#each activeScreenShares as share (share.tileId)}
                <button
                  type="button"
                  class="veil-stage-chip"
                  class:active={activeScreenShare?.tileId === share.tileId}
                  onclick={() => {
                    activeScreenTileId = share.tileId;
                    if (stageMode === 'watch') stageMode = 'split';
                  }}
                >
                  {share.isLocal ? 'Senin Yayının' : (share.participant.name ?? share.participant.identity)}
                </button>
              {/each}
            </div>
          {/if}

          <button
            type="button"
            class="veil-stage-split-toggle"
            class:active={effectiveStageMode === 'split'}
            onclick={() => (stageMode = effectiveStageMode === 'split' ? 'screen' : 'split')}
            title={effectiveStageMode === 'split' ? 'Tek Ekran Moduna Geç' : 'Yan Yana İzle'}
          >
            <Icon name={effectiveStageMode === 'split' ? 'maximize-2' : 'grid'} size={13} />
            <span>{effectiveStageMode === 'split' ? 'Tek Ekran' : 'Yan Yana'}</span>
          </button>
        </div>
      </div>
    {/if}

    <!-- Single persistent ParticipantGrid container (K6): prevents black flash when toggling Watch Together. -->
    <div
      class="veil-vc-stage-grid"
      class:watch-open={watchOpen}
      class:mode-watch={watchOpen && effectiveStageMode === 'watch'}
      class:mode-split={watchOpen && effectiveStageMode === 'split'}
      class:mode-screen={watchOpen && effectiveStageMode === 'screen'}
    >
      {#if watchOpen}
        <div
          class="veil-vc-watch-slot"
          class:is-minimized={effectiveStageMode === 'screen'}
        >
          {#await loadWatchTogether() then { default: WatchTogether }}
            <WatchTogether
              onclose={closeWatchTogether}
            />
          {/await}
          {#if effectiveStageMode === 'screen'}
            <button
              type="button"
              class="veil-vc-watch-mini-overlay"
              onclick={() => (stageMode = 'watch')}
              title="Birlikte İzle'yi ana sahneye getir"
              aria-label="Birlikte İzle'yi ana sahneye getir"
            >
              <span class="veil-vc-watch-mini-pill">
                <Icon name="maximize-2" size={12} />
                <span>Birlikte İzle</span>
              </span>
            </button>
          {/if}
        </div>

        {#if coViewingActive && effectiveStageMode !== 'watch' && activeScreenShare}
          <div class="veil-vc-screen-slot">
            <ScreenShare
              participant={activeScreenShare.participant}
              isLocal={activeScreenShare?.isLocal ?? false}
              {room}
              focused
              isStageFullscreen={isFullscreen}
              onExitFocus={() => (stageMode = 'watch')}
              onDoubleClick={toggleFullscreen}
              onToggleFullscreen={toggleFullscreen}
            />
          </div>
        {/if}
      {/if}

      <div class="veil-vc-grid" class:is-strip={watchOpen}>
        <ParticipantGrid
          participants={remotes}
          localParticipant={room?.localParticipant ?? null}
          screenShares={watchOpen ? stripScreenShares : activeScreenShares}
          {room}
          focusedTileId={watchOpen ? null : (isFocused ? focusedTileId : null)}
          {hideOthers}
          {isFullscreen}
          stripMode={watchOpen}
          onFocusTile={focusTile}
          onExitFocus={exitFocus}
          onToggleHideOthers={toggleHideOthers}
          onToggleFullscreen={toggleFullscreen}
        />
      </div>
    </div>
  </main>


  <!-- 3-Region Minimalist Discord Voice Footer -->
  <div class="veil-vc-dock-wrap">
    {#if ui.activeSpaceId}
      <button
        type="button"
        class="ld-dock-circle-btn"
        onclick={() => uiStore.openModal('invite', { spaceId: ui.activeSpaceId, channelId: media.channelId })}
        title="Sesli Sohbete Davet Et"
        aria-label="Sesli sohbete davet et"
      >
        <svg width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
          <path d="M16 21v-2a4 4 0 0 0-4-4H5a4 4 0 0 0-4 4v2" />
          <circle cx="8.5" cy="7" r="4" />
          <line x1="20" y1="8" x2="20" y2="14" />
          <line x1="23" y1="11" x2="17" y2="11" />
        </svg>
      </button>
    {:else}
      <div class="ld-dock-side-spacer" aria-hidden="true"></div>
    {/if}

    <div class="ld-voice-dock-center" role="toolbar" aria-label="Arama kontrolleri">
      <!-- Group 1: Mic + Camera -->
      <div class="ld-dock-group">
        <div class="ld-dock-split">
          <button
            type="button"
            class="ld-dock-btn"
            class:muted={media.isMuted}
            class:speaking={$mediaSpeakingStore.local && !media.isMuted}
            onclick={() => mediaStore.toggleMute()}
            title={media.isMuted ? 'Mikrofonu Aç' : 'Mikrofonu Kapat'}
            aria-label={media.isMuted ? 'Mikrofonu aç' : 'Mikrofonu kapat'}
            aria-pressed={!media.isMuted}
          >
            <Icon name={media.isMuted ? 'mic-off' : 'mic'} size={18} />
          </button>
          <div class="ld-dock-anchor">
            <button
              type="button"
              class="ld-dock-arrow"
              class:active={deviceMenu === 'mic'}
              title="Mikrofon cihazı seç"
              aria-label="Mikrofon cihazı seç"
              bind:this={micAnchor}
              onclick={(e) => { e.stopPropagation(); toggleDeviceMenu('mic'); }}
            >
              <Icon name={deviceMenu === 'mic' ? 'chevron-down' : 'chevron-up'} size={12} />
            </button>
            <DevicePopover
              open={deviceMenu === 'mic'}
              kind="audioinput"
              currentDeviceId={deviceIds.input}
              anchor={micAnchor}
              onselect={(id) => void pickDevice('audioinput', id)}
              onclose={() => (deviceMenu = null)}
            />
          </div>
        </div>

        <span class="ld-dock-group-sep" aria-hidden="true"></span>

        <div class="ld-dock-split">
          <button
            type="button"
            class="ld-dock-btn"
            class:feature-on={media.isCameraOn}
            disabled={media.isCameraBusy}
            aria-busy={media.isCameraBusy}
            onclick={() => mediaStore.toggleCamera()}
            title={media.isCameraOn ? 'Kamerayı Kapat' : 'Kamerayı Aç'}
            aria-label="Kamerayı aç/kapat"
            aria-pressed={media.isCameraOn}
          >
            <Icon name={media.isCameraOn ? 'camera' : 'camera-off'} size={18} />
          </button>
          <div class="ld-dock-anchor">
            <button
              type="button"
              class="ld-dock-arrow"
              class:active={deviceMenu === 'camera'}
              title="Kamera cihazı seç"
              aria-label="Kamera cihazı seç"
              bind:this={cameraAnchor}
              onclick={(e) => { e.stopPropagation(); toggleDeviceMenu('camera'); }}
            >
              <Icon name={deviceMenu === 'camera' ? 'chevron-down' : 'chevron-up'} size={12} />
            </button>
            <DevicePopover
              open={deviceMenu === 'camera'}
              kind="videoinput"
              currentDeviceId={deviceIds.video}
              anchor={cameraAnchor}
              onselect={(id) => void pickDevice('videoinput', id)}
              onclose={() => (deviceMenu = null)}
            />
          </div>
        </div>
      </div>

      <!-- Group 2: Screen Share | Watch Together | Soundboard | More -->
      <div class="ld-dock-group">
        <div class="ld-dock-split">
          <button
            type="button"
            class="ld-dock-btn"
            class:feature-on={media.isScreenSharing}
            onclick={() => void toggleScreenShareDirect()}
            title={media.isScreenSharing ? 'Ekran Paylaşımını Durdur' : 'Ekran Paylaş'}
            aria-label="Ekran paylaşımını aç/kapat"
            aria-pressed={media.isScreenSharing}
          >
            <Icon name="monitor" size={18} />
          </button>
          <div class="ld-dock-anchor">
            <button
              type="button"
              class="ld-dock-arrow"
              class:active={deviceMenu === 'screen'}
              title="Yayın kalitesi"
              aria-label="Yayın kalitesi seçenekleri"
              bind:this={screenAnchor}
              onclick={(e) => { e.stopPropagation(); toggleDeviceMenu('screen'); }}
            >
              <Icon name={deviceMenu === 'screen' ? 'chevron-down' : 'chevron-up'} size={12} />
            </button>
            <ScreenShareQualityPopover
              open={deviceMenu === 'screen'}
              quality={screenQuality}
              anchor={screenAnchor}
              sourceKind={media.selectedNativeSource?.kind ?? null}
              sourceResolutionHint={media.selectedNativeSource && media.selectedNativeSource.width > 0 && media.selectedNativeSource.height > 0 ? `${media.selectedNativeSource.width}×${media.selectedNativeSource.height}` : null}
              onchange={(q) => void updateScreenQuality(q)}
            />
          </div>
        </div>

        <button
          type="button"
          class="ld-dock-btn"
          class:feature-on={watchOpen}
          disabled={!media.isInCall}
          onclick={() => {
            if (watchOpen) {
              closeWatchTogether();
            } else {
              uiStore.setWatchTogetherOpen(true);
            }
          }}
          title="Birlikte İzle"
          aria-label="Birlikte izle"
          aria-pressed={watchOpen}
        >
          <svg width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
            <path d="M20.2 6 3 11l-.9-2.4c-.3-1.1.3-2.2 1.3-2.5l13.5-4c1.1-.3 2.2.3 2.5 1.3Z" />
            <path d="m6.2 5.3 3.1 3.9" />
            <path d="m12.4 3.4 3.1 4" />
            <path d="M3 11h18v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2Z" />
          </svg>
        </button>

        <div class="ld-dock-anchor ld-dock-anchor-bare">
          <button
            type="button"
            class="ld-dock-btn"
            data-soundboard-trigger
            class:feature-on={deviceMenu === 'soundboard'}
            disabled={!media.isInCall}
            onclick={() => toggleDeviceMenu('soundboard')}
            title={media.isInCall ? 'Ses Tahtası' : 'Ses tahtası için aramaya katıl'}
            aria-label="Ses tahtası"
            aria-expanded={deviceMenu === 'soundboard'}
          >
            <svg width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
              <path d="M9 18V5l12-2v13" />
              <circle cx="6" cy="18" r="3" />
              <circle cx="18" cy="16" r="3" />
            </svg>
          </button>
          <SoundboardPopover
            open={deviceMenu === 'soundboard'}
            align="center"
            onclose={() => (deviceMenu = null)}
          />
        </div>

        <div class="veil-vc-popover-wrap">
          <button
            type="button"
            class="ld-dock-btn"
            class:feature-on={audioPopOpen}
            onclick={() => (audioPopOpen = !audioPopOpen)}
            title="Ses Düzeyi & Gelişmiş Ayarlar"
            aria-label="Diğer ses ayarları"
          >
            <svg width="17" height="17" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true">
              <circle cx="5" cy="12" r="2" />
              <circle cx="12" cy="12" r="2" />
              <circle cx="19" cy="12" r="2" />
            </svg>
          </button>

          {#if audioPopOpen}
            <div class="veil-audio-pop-backdrop" onclick={() => (audioPopOpen = false)} aria-hidden="true"></div>
            <div class="veil-audio-pop" role="dialog" aria-label="Genel ses düzeyi">
              <div class="veil-audio-pop-header">
                <span class="veil-audio-pop-title">Genel Ses Düzeyi</span>
                <span class="veil-audio-pop-val">%{masterVolume}</span>
              </div>
              <div class="veil-audio-pop-row">
                <Icon name={masterVolume === 0 ? 'volume-x' : 'volume'} size={15} />
                <input
                  type="range"
                  min="0"
                  max="100"
                  value={masterVolume}
                  oninput={(e) => applyMasterVolume(Number((e.target as HTMLInputElement).value))}
                  class="veil-slider"
                  aria-label="Genel ses düzeyi"
                />
              </div>
              <div class="veil-audio-pop-processing">
                <AudioProcessingControls open={audioPopOpen} inline />
              </div>
              <button
                type="button"
                class="btn btn-secondary btn-sm"
                style="width:100%; font-size: var(--text-xs); margin-top:4px;"
                onclick={() => { audioPopOpen = false; uiStore.openModal('settings', { tab: 'audio-video' }); }}
              >
                <Icon name="settings" size={13} />
                Gelişmiş Ses Ayarları
              </button>
            </div>
          {/if}
        </div>

      </div>

      <!-- Disconnect Pill -->
      <button
        type="button"
        class="ld-dock-disconnect"
        onclick={() => {
          if (isDirectCall || media.directCallPeerId || mediaStore.getCallPeerId() || callStore.hasActiveDirectCall()) {
            callStore.end();
          } else {
            void mediaStore.leaveVoice();
          }
        }}
        title={isDirectCall ? 'Aramayı Sonlandır' : 'Bağlantıyı Kes'}
        aria-label={isDirectCall ? 'Aramayı sonlandır' : 'Sesli aramadan ayrıl'}
      >
        <Icon name="phone-off" size={19} />
      </button>
    </div>

    <button
      type="button"
      class="ld-dock-circle-btn"
      onclick={() => void toggleFullscreen()}
      title={isFullscreen ? 'Tam Ekrandan Çık (F)' : 'Tam Ekran (F)'}
      aria-label={isFullscreen ? 'Tam ekrandan çık' : 'Tam ekran'}
    >
      <Icon name={isFullscreen ? 'minimize-2' : 'maximize-2'} size={17} />
    </button>
  </div>

</div>

<style>
  .ld-dock-split {
    display: inline-flex;
    align-items: stretch;
    background: transparent;
    border: none;
    border-radius: 10px;
    overflow: visible;
  }
  .ld-dock-split .ld-dock-btn {
    border: 0;
    border-radius: 10px 0 0 10px;
    background: transparent;
  }
  .ld-dock-split .ld-dock-btn:hover {
    background: rgba(255, 255, 255, 0.08);
  }
  .ld-dock-anchor {
    position: relative;
    display: flex;
    align-items: stretch;
  }
  .ld-dock-anchor-bare {
    border-left: 0;
  }
  .ld-dock-arrow {
    width: 18px;
    min-height: 30px;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    border: 0;
    border-radius: 0 8px 8px 0;
    background: transparent;
    color: #949ba4;
    cursor: pointer;
    transition: background-color 0.15s ease, color 0.15s ease;
  }
  .ld-dock-arrow:hover,
  .ld-dock-arrow.active {
    background: rgba(255, 255, 255, 0.08);
    color: #ffffff;
  }

  .veil-vc-dock-wrap {
    z-index: var(--z-popover);
    flex-shrink: 0;
    width: 100%;
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 8px 16px;
    box-sizing: border-box;
    transition: opacity 0.2s ease, transform 0.2s ease;
  }
  .veil-audio-pop-processing {
    margin-top: 10px;
    padding-top: 10px;
    border-top: 1px solid rgba(255, 255, 255, 0.1);
  }

  .veil-video-call {
    display: flex;
    flex-direction: column;
    height: 100%;
    width: 100%;
    min-height: 0;
    min-width: 0;
    background: #000000;
    color: #f3f4f6;
    position: relative;
    overflow: hidden;
  }

  .veil-video-call.css-fullscreen,
  .veil-video-call:fullscreen {
    position: fixed;
    inset: 0;
    width: 100vw;
    height: 100vh;
    z-index: var(--z-modal);
    background: #000000;
  }

  .veil-vc-topbar {
    height: 48px;
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    padding: 0 16px;
    border-bottom: none;
    background: transparent;
    flex-shrink: 0;
    z-index: var(--z-dock);
    transition: opacity 0.2s ease, transform 0.2s ease;
  }

  .veil-video-call.is-fullscreen .veil-vc-topbar {
    position: absolute;
    top: 0;
    left: 0;
    right: 0;
    background: linear-gradient(to bottom, rgba(11, 12, 14, 0.85) 0%, rgba(11, 12, 14, 0.3) 75%, transparent 100%);
    border-bottom: none;
  }

  .veil-video-call.is-fullscreen.fs-chrome-hidden .veil-vc-topbar {
    opacity: 0;
    pointer-events: none;
    transform: translateY(-6px);
  }

  .veil-video-call.is-fullscreen:not(.fs-chrome-hidden) :global(.veil-focus-overlay),
  .veil-video-call.is-fullscreen:not(.fs-chrome-hidden) :global(.veil-screen-overlay),
  .veil-video-call.is-fullscreen:not(.fs-chrome-hidden) :global(.veil-strip-chevron-btn) {
    opacity: 1;
  }

  .veil-video-call.is-fullscreen.fs-chrome-hidden :global(.veil-focus-overlay),
  .veil-video-call.is-fullscreen.fs-chrome-hidden :global(.veil-screen-overlay),
  .veil-video-call.is-fullscreen.fs-chrome-hidden :global(.veil-strip-chevron-btn) {
    opacity: 0 !important;
    pointer-events: none !important;
  }

  .veil-video-call.is-fullscreen.fs-chrome-hidden .veil-vc-content {
    cursor: none;
  }

  .veil-vc-topbar-left {
    display: flex;
    align-items: center;
    gap: 8px;
    min-width: 0;
  }

  .veil-vc-topbar-right {
    display: flex;
    align-items: center;
    gap: 6px;
    flex-shrink: 0;
  }

  .veil-vc-room {
    display: inline-flex;
    align-items: center;
    gap: 7px;
    font-size: 13.5px;
    font-weight: 600;
    color: #f3f4f6;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .veil-vc-direct-pill {
    display: inline-flex;
    align-items: center;
    padding: 2px 7px;
    border-radius: 999px;
    background: rgba(16, 185, 129, 0.14);
    border: 1px solid rgba(16, 185, 129, 0.3);
    color: #6ee7b7;
    font-size: 11px;
    font-weight: 600;
    flex-shrink: 0;
  }

  .veil-vc-e2ee-lock {
    color: #9ca3af;
    display: inline-flex;
    align-items: center;
    flex-shrink: 0;
  }

  .veil-topbar-pill-btn {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    height: 30px;
    padding: 0 10px;
    border-radius: 6px;
    border: 1px solid rgba(255, 255, 255, 0.12);
    background: rgba(22, 25, 32, 0.9);
    color: #d1d5db;
    font-size: 12px;
    font-weight: 500;
    cursor: pointer;
    transition: background-color 0.15s ease, border-color 0.15s ease, color 0.15s ease;
    white-space: nowrap;
  }

  .veil-topbar-pill-btn:hover {
    color: #ffffff;
    border-color: rgba(255, 255, 255, 0.24);
    background: rgba(38, 43, 55, 0.95);
  }

  .veil-vc-content {
    flex: 1;
    min-height: 0;
    min-width: 0;
    display: flex;
    flex-direction: column;
    width: 100%;
    height: auto;
    position: relative;
    overflow: hidden;
  }

  .veil-vc-content.watch-active {
    padding: 8px 16px 4px;
    gap: 10px;
    box-sizing: border-box;
  }

  .veil-video-call.is-fullscreen .veil-vc-content.watch-active {
    padding-bottom: 76px;
  }

  .veil-vc-stage-grid {
    flex: 1;
    min-height: 0;
    min-width: 0;
    width: 100%;
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    grid-template-rows: minmax(0, 1fr) clamp(74px, 24%, 114px);
    gap: 10px;
    overflow: hidden;
  }

  .veil-vc-stage-grid:not(.watch-open) {
    grid-template-rows: minmax(0, 1fr);
    gap: 0;
  }

  .veil-vc-stage-grid:not(.watch-open) .veil-vc-grid {
    grid-column: 1;
    grid-row: 1;
  }

  .veil-vc-stage-grid.mode-watch .veil-vc-watch-slot {
    grid-column: 1;
    grid-row: 1;
  }

  .veil-vc-stage-grid.mode-watch .veil-vc-grid.is-strip {
    grid-column: 1;
    grid-row: 2;
  }

  .veil-vc-stage-grid.mode-split {
    grid-template-columns: minmax(0, 1fr) minmax(0, 1fr);
    grid-template-rows: minmax(0, 1fr) clamp(74px, 24%, 114px);
  }

  .veil-vc-stage-grid.mode-split .veil-vc-watch-slot {
    grid-column: 1;
    grid-row: 1;
  }

  .veil-vc-stage-grid.mode-split .veil-vc-screen-slot {
    grid-column: 2;
    grid-row: 1;
  }

  .veil-vc-stage-grid.mode-split .veil-vc-grid.is-strip {
    grid-column: 1 / -1;
    grid-row: 2;
  }

  .veil-vc-stage-grid.mode-screen {
    grid-template-columns: clamp(132px, 24%, 204px) minmax(0, 1fr);
    grid-template-rows: minmax(0, 1fr) clamp(74px, 24%, 114px);
  }

  .veil-vc-stage-grid.mode-screen .veil-vc-screen-slot {
    grid-column: 1 / -1;
    grid-row: 1;
  }

  .veil-vc-stage-grid.mode-screen .veil-vc-watch-slot {
    grid-column: 1;
    grid-row: 2;
    width: 100%;
    height: 100%;
    border-radius: 10px;
  }

  .veil-vc-stage-grid.mode-screen .veil-vc-grid.is-strip {
    grid-column: 2;
    grid-row: 2;
  }

  .veil-vc-watch-slot,
  .veil-vc-screen-slot {
    position: relative;
    min-width: 0;
    min-height: 0;
    width: 100%;
    height: 100%;
    display: flex;
    align-items: center;
    justify-content: center;
    overflow: hidden;
    background: #000000;
    border-radius: 12px;
  }

  .veil-vc-watch-slot.is-minimized {
    border: 1.5px solid rgba(255, 255, 255, 0.14);
    box-sizing: border-box;
    background: #0d0f14;
    transition: border-color 0.15s ease;
  }

  .veil-vc-watch-slot.is-minimized:hover {
    border-color: color-mix(in srgb, var(--veil-brand, #7c3aed) 75%, white);
  }

  .veil-vc-watch-slot.is-minimized :global(.wt) {
    pointer-events: none;
    border: none;
    border-radius: 0;
  }

  .veil-vc-watch-slot.is-minimized :global(.wt-controls),
  .veil-vc-watch-slot.is-minimized :global(.wt-player-topbar),
  .veil-vc-watch-slot.is-minimized :global(.wt-empty-top-right),
  .veil-vc-watch-slot.is-minimized :global(.wt-hero-input),
  .veil-vc-watch-slot.is-minimized :global(.wt-empty-hero p),
  .veil-vc-watch-slot.is-minimized :global(.wt-empty-badge) {
    display: none;
  }

  .veil-vc-watch-slot.is-minimized :global(.wt-empty-hero h3) {
    font-size: 12px;
  }

  .veil-vc-watch-mini-overlay {
    position: absolute;
    inset: 0;
    z-index: 4;
    border: none;
    background: linear-gradient(to top, rgba(0, 0, 0, 0.72) 0%, rgba(0, 0, 0, 0.08) 55%, transparent 100%);
    display: flex;
    align-items: flex-end;
    justify-content: flex-start;
    padding: 6px;
    cursor: pointer;
    color: #ffffff;
    transition: background-color 0.15s ease;
  }

  .veil-vc-watch-mini-overlay:hover {
    background: rgba(0, 0, 0, 0.28);
  }

  .veil-vc-watch-mini-pill {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    padding: 3px 8px;
    border-radius: 9999px;
    background: rgba(11, 13, 18, 0.86);
    border: 1px solid rgba(255, 255, 255, 0.16);
    font-size: 10.5px;
    font-weight: 600;
    color: #f3f4f6;
  }

  .veil-vc-stage-bar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    flex-shrink: 0;
    min-height: 32px;
    padding: 2px 4px;
    transition: opacity 0.2s ease;
  }

  .veil-video-call.is-fullscreen.fs-chrome-hidden .veil-vc-stage-bar {
    opacity: 0;
    pointer-events: none;
  }

  .veil-vc-stage-modes {
    display: inline-flex;
    align-items: center;
    gap: 2px;
    padding: 3px;
    border-radius: 9px;
    background: var(--veil-bg-surface);
    border: 1px solid var(--veil-border-subtle);
  }

  .veil-stage-mode-btn {
    height: 26px;
    padding: 0 11px;
    border: none;
    border-radius: 7px;
    background: transparent;
    color: var(--veil-text-secondary);
    font-size: 12px;
    font-weight: 600;
    cursor: pointer;
    white-space: nowrap;
    transition: background-color 0.14s ease, color 0.14s ease;
  }

  .veil-stage-mode-btn:hover {
    color: var(--veil-text-primary);
    background: var(--veil-bg-overlay);
  }

  .veil-stage-mode-btn.active {
    background: var(--veil-brand);
    color: var(--veil-brand-foreground);
  }

  .veil-vc-stage-bar-right {
    display: inline-flex;
    align-items: center;
    gap: 8px;
    min-width: 0;
  }

  .veil-vc-stream-chips {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    overflow-x: auto;
    max-width: 320px;
  }

  .veil-stage-chip {
    height: 26px;
    padding: 0 9px;
    border-radius: 9999px;
    border: 1px solid var(--veil-border-subtle);
    background: var(--veil-bg-surface);
    color: var(--veil-text-secondary);
    font-size: 11.5px;
    font-weight: 500;
    cursor: pointer;
    white-space: nowrap;
  }

  .veil-stage-chip.active {
    border-color: var(--veil-brand);
    background: var(--veil-brand-subtle);
    color: var(--veil-text-primary);
  }

  .veil-stage-split-toggle {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    height: 30px;
    padding: 0 11px;
    border-radius: 8px;
    border: 1px solid var(--veil-border-subtle);
    background: var(--veil-bg-surface);
    color: var(--veil-text-primary);
    font-size: 12px;
    font-weight: 600;
    cursor: pointer;
    white-space: nowrap;
    transition: background-color 0.14s ease, border-color 0.14s ease, color 0.14s ease;
  }

  .veil-stage-split-toggle:hover {
    background: var(--veil-bg-overlay);
    border-color: var(--veil-border);
    color: var(--veil-text-primary);
  }

  .veil-stage-split-toggle.active {
    background: var(--veil-brand-subtle);
    border-color: var(--veil-brand);
    color: var(--veil-text-primary);
  }

  .veil-vc-grid {
    flex: 1;
    min-height: 0;
    min-width: 0;
    display: flex;
    width: 100%;
  }

  .veil-vc-grid.is-strip {
    flex: 0 0 auto;
    height: 100%;
    min-height: 74px;
    max-height: 114px;
    width: 100%;
  }

  .veil-video-call.is-fullscreen .veil-vc-dock-wrap {
    position: absolute;
    bottom: 0;
    left: 0;
    right: 0;
    width: 100%;
    padding: 14px 20px;
    background: linear-gradient(to top, rgba(0, 0, 0, 0.78) 0%, rgba(0, 0, 0, 0.24) 68%, transparent 100%);
    z-index: var(--z-popover);
  }

  .veil-video-call.is-fullscreen.fs-chrome-hidden .veil-vc-dock-wrap {
    opacity: 0;
    pointer-events: none;
    transform: translateY(10px);
  }

  .ld-dock-side-spacer {
    width: 40px;
    height: 40px;
    flex-shrink: 0;
  }

  .ld-dock-circle-btn {
    width: 40px;
    height: 40px;
    border-radius: 50%;
    border: 1px solid rgba(255, 255, 255, 0.12);
    background: rgba(22, 25, 32, 0.92);
    color: #d1d5db;
    backdrop-filter: blur(10px);
    display: inline-flex;
    align-items: center;
    justify-content: center;
    cursor: pointer;
    flex-shrink: 0;
    transition: background-color 0.14s ease, color 0.14s ease, border-color 0.14s ease;
  }
  .ld-dock-circle-btn:hover {
    background: rgba(38, 43, 55, 0.96);
    border-color: rgba(255, 255, 255, 0.24);
    color: #ffffff;
  }

  .ld-voice-dock-center {
    display: flex;
    align-items: center;
    gap: 10px;
  }

  .ld-dock-group {
    display: inline-flex;
    align-items: center;
    gap: 2px;
    padding: 4px;
    background: rgba(22, 25, 32, 0.92);
    border: 1px solid rgba(255, 255, 255, 0.12);
    backdrop-filter: blur(10px);
    border-radius: 12px;
  }

  .ld-dock-group-sep {
    width: 1px;
    height: 22px;
    background: rgba(255, 255, 255, 0.12);
    margin: 0 2px;
  }

  .ld-dock-btn {
    width: 38px;
    height: 36px;
    border-radius: 9px;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    background: transparent;
    color: #d1d5db;
    border: none;
    cursor: pointer;
    transition: background-color 0.15s ease, color 0.15s ease;
  }

  .ld-dock-btn:hover {
    background: rgba(255, 255, 255, 0.12);
    color: #ffffff;
  }

  .ld-dock-btn:disabled {
    opacity: 0.55;
    cursor: wait;
  }

  .ld-dock-btn.speaking {
    box-shadow: inset 0 0 0 1.5px var(--veil-success);
  }

  .ld-dock-btn.feature-on {
    background: var(--veil-brand);
    color: var(--veil-brand-foreground);
  }

  .ld-dock-btn.feature-on:hover {
    background: var(--veil-brand-hover);
    color: var(--veil-brand-foreground);
  }

  .ld-dock-btn.muted {
    background: rgba(242, 63, 66, 0.16);
    color: #f23f42;
  }

  .ld-dock-btn.muted:hover {
    background: rgba(242, 63, 66, 0.25);
    color: #ff6b6e;
  }

  .ld-dock-disconnect {
    width: 52px;
    height: 44px;
    border-radius: 12px;
    border: none;
    background: #da373c;
    color: #ffffff;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    cursor: pointer;
    flex-shrink: 0;
    transition: background-color 0.14s ease;
  }
  .ld-dock-disconnect:hover {
    background: #b82b30;
  }

  .veil-vc-popover-wrap {
    position: relative;
    display: inline-flex;
  }

  .veil-audio-pop-backdrop {
    position: fixed;
    inset: 0;
    z-index: var(--z-modal);
  }

  .veil-audio-pop {
    position: absolute;
    bottom: 54px;
    left: 50%;
    transform: translateX(-50%);
    width: 240px;
    background: #161920;
    border: 1px solid rgba(255, 255, 255, 0.14);
    border-radius: 12px;
    padding: 12px 14px;
    box-shadow: 0 16px 36px rgba(0, 0, 0, 0.65);
    z-index: var(--z-modal);
    display: flex;
    flex-direction: column;
    gap: 10px;
    color: #f3f4f6;
  }

  .veil-audio-pop-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
  }

  .veil-audio-pop-title {
    font-size: 11px;
    font-weight: 700;
    text-transform: uppercase;
    letter-spacing: 0.05em;
    color: #9ca3af;
  }

  .veil-audio-pop-val {
    font-family: var(--font-mono);
    font-size: 11.5px;
    font-weight: 600;
    color: #f3f4f6;
    font-variant-numeric: tabular-nums;
  }

  .veil-audio-pop-row {
    display: flex;
    align-items: center;
    gap: 8px;
    font-size: 12px;
    color: #d1d5db;
  }

  .veil-audio-pop :global(.btn-secondary) {
    background: rgba(255, 255, 255, 0.08);
    border-color: rgba(255, 255, 255, 0.14);
    color: #f3f4f6;
  }
  .veil-audio-pop :global(.btn-secondary:hover) {
    background: rgba(255, 255, 255, 0.14);
    color: #ffffff;
  }

  .veil-audio-pop-row .veil-slider {
    flex: 1;
    height: 4px;
    accent-color: var(--veil-brand);
    border-radius: 9999px;
    cursor: pointer;
  }

  @media (max-width: 720px) {
    .veil-topbar-pill-btn span {
      display: none;
    }
    .ld-voice-dock-center {
      gap: 6px;
    }
    .ld-dock-btn {
      width: 34px;
      height: 34px;
    }
  }
</style>
