<script lang="ts">
  import { onDestroy, onMount } from 'svelte';
  import { ParticipantEvent, RoomEvent, Track } from 'livekit-client';
  import type { Participant, RemoteTrackPublication, Room, Track as TrackType, TrackPublication } from 'livekit-client';
  import { mediaStore } from '$lib/stores/media';
  import { mediaSpeakingStore, isRemoteSpeaking } from '$lib/stores/mediaLiveState';
  import { callStore } from '$lib/stores/call';
  import {
    applyVideoPlayoutDelayHint,
    resolveSubscriberVideoQuality,
    VIDEO_PLAYOUT_DELAY_HINT_SEC,
  } from '$lib/utils/mediaAdaptation';
  import {
    completeTrackAttach,
    detachVideoElementImmediately,
    scheduleTrackDetach,
  } from '$lib/utils/videoTrackHandoff';
  import {
    findScreenSharePublications,
    isLiveScreenVideoPublication,
    isOwnScreenPublisher,
    isScreenPublisherIdentity,
    resolveScreenPublisherDisplayName,
    screenPublisherOwnerId,
  } from '$lib/utils/nativeScreenShare';
  import { uiStore } from '$lib/stores/ui';
  import { spaceStore } from '$lib/stores/spaces';
  import { authStore } from '$lib/stores/auth';
  import Icon from '$lib/components/ui/Icon.svelte';

  interface PiPStream {
    id: string;
    label: string;
    kind: 'screen' | 'camera';
    isLocal: boolean;
    isCompanionScreen: boolean;
    ownerId: string | null;
    isSpeaking: boolean;
    priority: number;
    track: TrackType;
    publication?: TrackPublication;
  }

  type Corner = 'tl' | 'tr' | 'bl' | 'br';

  const PIP_W = 304;
  const PIP_H = 171;
  const EDGE_PAD = 16;
  const TOP_PAD = 48;

  const media = $derived($mediaStore);
  const ui = $derived($uiStore);
  const spaces = $derived($spaceStore);
  const auth = $derived($authStore);

  let trackRevCounter = 0;
  let trackRev = $state(0);
  let selectedStreamId = $state<string | null>(null);
  let dismissedChannelId = $state<string | null>(null);
  let videoEl = $state<HTMLVideoElement | null>(null);

  let corner = $state<Corner>('br');
  let dragging = $state(false);
  let pos = $state<{ left: number; top: number }>({ left: 0, top: 0 });
  let posReady = $state(false);

  let attachedTrack: TrackType | null = null;
  let attachedNode: HTMLVideoElement | null = null;
  let attachedStreamId: string | null = null;

  let dragStart: { x: number; y: number; left: number; top: number } | null = null;
  let dragCleanup: (() => void) | null = null;
  let justDragged = false;

  const isViewingVoiceChannel = $derived(
    Boolean(
      media.channelId &&
      (ui.activeChannelId === media.channelId || ui.activeDmId === media.channelId),
    ),
  );

  // Kullanıcı ses kanalına geri döndüğünde veya çağrıdan çıktığında gizleme durumunu sıfırla
  $effect(() => {
    if (!media.isInCall || isViewingVoiceChannel) {
      dismissedChannelId = null;
    }
  });

  // Keep `$derived` completely side-effect free: ensure remote video publications
  // are subscribed from a dedicated `$effect` whenever PiP can be shown.
  $effect(() => {
    void trackRev;
    void media.participants;
    if (!media.isInCall || isViewingVoiceChannel) return;
    const room = mediaStore.getRoom();
    if (!room) return;
    const localIdentity = room.localParticipant?.identity ?? null;
    for (const remote of room.remoteParticipants.values()) {
      // Never subscribe to our own Rust companion `screen:<ownUserId>` publisher.
      if (isOwnScreenPublisher(remote.identity, localIdentity, remote.metadata)) {
        continue;
      }
      for (const source of [Track.Source.ScreenShare, Track.Source.Camera]) {
        if (source === Track.Source.ScreenShare) {
          const { primary, low } = findScreenSharePublications(remote);
          // Prefer primary; if already subscribed to `screen-low`, keep it active.
          const pub = (low?.isSubscribed && !low.isMuted ? low : primary) as
            | (TrackPublication & { setSubscribed?: (v: boolean) => void })
            | undefined;
          if (pub && !pub.isMuted && !pub.isSubscribed) {
            pub.setSubscribed?.(true);
          }
          continue;
        }
        const pub = remote.getTrackPublication?.(source) as
          | (TrackPublication & { setSubscribed?: (v: boolean) => void })
          | undefined;
        if (pub && !pub.isMuted && !pub.isSubscribed) {
          pub.setSubscribed?.(true);
        }
      }
    }
  });

  function resolveLiveTrack(pub: TrackPublication | undefined): TrackType | null {
    if (!pub || pub.isMuted) return null;
    const tr = (pub.track ?? (pub as unknown as { videoTrack?: TrackType })?.videoTrack) as TrackType | undefined;
    if (!tr || tr.kind !== Track.Kind.Video) return null;
    if (tr.mediaStreamTrack && tr.mediaStreamTrack.readyState === 'ended') return null;
    return tr;
  }

  function participantDisplayName(p: Participant, isLocal: boolean): string {
    if (isLocal) return auth.identity?.displayName || auth.identity?.username || 'Sen';
    return p.name ?? p.identity;
  }

  // Canlı oda akışlarını keşfet ve Discord öncelik sırasına göre diz
  const streams = $derived.by<PiPStream[]>(() => {
    void trackRev;
    void media.screenShareStopRev;
    void media.participants;
    void media.isCameraOn;
    void media.isScreenSharing;
    const speakingState = $mediaSpeakingStore;
    if (!media.isInCall) return [];

    const room = mediaStore.getRoom();
    if (!room) return [];

    const localIdentity = room.localParticipant?.identity ?? null;
    const found: PiPStream[] = [];
    const addFromParticipant = (p: Participant, isLocal: boolean) => {
      if (!isLocal && isOwnScreenPublisher(p.identity, localIdentity, p.metadata)) {
        return;
      }
      const isCompanion = !isLocal && isScreenPublisherIdentity(p.identity);
      const name = isCompanion
        ? resolveScreenPublisherDisplayName(p, media.participants)
        : participantDisplayName(p, isLocal);
      const speaking = isCompanion
        ? false
        : isLocal
          ? (!media.isMuted && speakingState.local)
          : (p.isSpeaking || isRemoteSpeaking(speakingState, p.sid, p.identity, p.name));
      const getPub = (source: Track.Source) =>
        (p as Participant & { getTrackPublication?: (s: Track.Source) => TrackPublication | undefined })
          .getTrackPublication?.(source);

      const { primary: screenPrimary, low: screenLow } = findScreenSharePublications(
        p as Participant & {
          videoTrackPublications?: { values(): Iterable<TrackPublication> };
          getTrackPublication?: (s: Track.Source) => TrackPublication | undefined;
        },
      );
      const screenPub =
        (screenLow?.isSubscribed && resolveLiveTrack(screenLow) ? screenLow : screenPrimary) ??
        screenLow;
      const screenTrack = resolveLiveTrack(screenPub);
      if (screenTrack && isLiveScreenVideoPublication(screenPub)) {
        const ownerId = isCompanion
          ? (screenPublisherOwnerId(p.identity, p.metadata) ?? p.identity ?? p.sid)
          : (p.identity || p.sid);
        if (!isLocal && mediaStore.isScreenPublicationSuppressed(ownerId, screenPub?.trackSid)) {
          // Suppressed by `screen_stopped` data-channel signal; do not render in PiP.
        } else {
          found.push({
            id: `s:${ownerId}`,
            label: name,
            kind: 'screen',
            isLocal,
            isCompanionScreen: isCompanion,
            ownerId: isCompanion ? ownerId : null,
            isSpeaking: speaking,
            // Ekran paylaşımı en yüksek öncelik (uzak > yerel)
            priority: isLocal ? 2 : 1,
            track: screenTrack,
            publication: screenPub,
          });
        }
      }

      if (isCompanion) return;

      const camPub = getPub(Track.Source.Camera);
      const camTrack = resolveLiveTrack(camPub);
      if (camTrack) {
        found.push({
          id: `c:${p.identity || p.sid}`,
          label: name,
          kind: 'camera',
          isLocal,
          isCompanionScreen: false,
          ownerId: null,
          isSpeaking: speaking,
          // Konuşan kamera > diğer uzak kameralar > yerel kamera
          priority: speaking && !isLocal ? 3 : !isLocal ? 4 : 5,
          track: camTrack,
          publication: camPub,
        });
      }
    };

    for (const remote of room.remoteParticipants.values()) {
      addFromParticipant(remote, false);
    }
    if (room.localParticipant) {
      addFromParticipant(room.localParticipant, true);
    }

    found.sort((a, b) => a.priority - b.priority);
    return found;
  });

  const activeStream = $derived.by<PiPStream | null>(() => {
    if (streams.length === 0) return null;
    if (selectedStreamId) {
      const kept = streams.find((s) => s.id === selectedStreamId);
      if (kept) return kept;
    }
    return streams[0];
  });

  const visible = $derived(
    Boolean(
      media.isInCall &&
      media.channelId &&
      !isViewingVoiceChannel &&
      streams.length > 0 &&
      dismissedChannelId !== media.channelId,
    ),
  );

  // LiveKit oda olaylarını dinle ki kamera/yayın açılıp kapandığında PiP anında tepki versin
  $effect(() => {
    void media.connectionState;
    void media.channelId;
    const room: Room | null = media.isInCall ? mediaStore.getRoom() : null;
    if (!room) return;

    const bump = () => {
      trackRev = ++trackRevCounter;
    };
    bump();

    room.on(RoomEvent.TrackPublished, bump);
    room.on(RoomEvent.TrackUnpublished, bump);
    room.on(RoomEvent.TrackSubscribed, bump);
    room.on(RoomEvent.TrackUnsubscribed, bump);
    room.on(RoomEvent.TrackMuted, bump);
    room.on(RoomEvent.TrackUnmuted, bump);
    room.on(RoomEvent.LocalTrackPublished, bump);
    room.on(RoomEvent.LocalTrackUnpublished, bump);
    room.on(RoomEvent.ParticipantConnected, bump);
    room.on(RoomEvent.ParticipantDisconnected, bump);
    room.on(RoomEvent.ActiveSpeakersChanged, bump);
    room.localParticipant?.on(ParticipantEvent.LocalTrackPublished, bump);
    room.localParticipant?.on(ParticipantEvent.LocalTrackUnpublished, bump);

    return () => {
      room.off(RoomEvent.TrackPublished, bump);
      room.off(RoomEvent.TrackUnpublished, bump);
      room.off(RoomEvent.TrackSubscribed, bump);
      room.off(RoomEvent.TrackUnsubscribed, bump);
      room.off(RoomEvent.TrackMuted, bump);
      room.off(RoomEvent.TrackUnmuted, bump);
      room.off(RoomEvent.LocalTrackPublished, bump);
      room.off(RoomEvent.LocalTrackUnpublished, bump);
      room.off(RoomEvent.ParticipantConnected, bump);
      room.off(RoomEvent.ParticipantDisconnected, bump);
      room.off(RoomEvent.ActiveSpeakersChanged, bump);
      room.localParticipant?.off(ParticipantEvent.LocalTrackPublished, bump);
      room.localParticipant?.off(ParticipantEvent.LocalTrackUnpublished, bump);
    };
  });

  function detachVideo() {
    if (attachedTrack && attachedNode) {
      try {
        attachedTrack.detach(attachedNode);
      } catch { /* best effort */ }
    }
    if (attachedNode) {
      attachedNode.srcObject = null;
    }
    attachedTrack = null;
    attachedNode = null;
    attachedStreamId = null;
  }

  // Video track'ini DOM elementine bağla; ayrılırken yalnızca <video> elementinden ayır (yayını kesme!)
  $effect(() => {
    const node = videoEl;
    const stream = visible ? activeStream : null;
    if (!node || !stream) {
      detachVideo();
      return;
    }

    if (attachedTrack !== stream.track || attachedNode !== node || attachedStreamId !== stream.id) {
      detachVideo();
      attachedTrack = stream.track;
      attachedNode = node;
      attachedStreamId = stream.id;
      try {
        stream.track.attach(node);
        completeTrackAttach(stream.track, node);
      } catch {
        if (stream.track.mediaStreamTrack) {
          node.srcObject = new MediaStream([stream.track.mediaStreamTrack]);
        }
      }
      if (!stream.isLocal) {
        applyVideoPlayoutDelayHint(stream.track, VIDEO_PLAYOUT_DELAY_HINT_SEC);
        if (stream.kind === 'screen' && stream.isCompanionScreen && stream.ownerId) {
          void mediaStore.requestScreenKeyframe(stream.ownerId);
        }
      }
    }

    if (!stream.isLocal && stream.publication) {
      const remotePub = stream.publication as RemoteTrackPublication;
      if (typeof remotePub.setVideoQuality === 'function') {
        try {
          remotePub.setVideoQuality(
            resolveSubscriberVideoQuality({
              focused: false,
              compact: true,
              isPiP: true,
              viewerDataSaver: media.viewerDataSaver,
              connectionQuality: media.connectionQuality,
              isScreenShare: stream.kind === 'screen',
            }),
          );
        } catch { /* best effort */ }
      }
    }

    node.muted = true;
    node.autoplay = true;
    node.playsInline = true;
    if (node.paused) {
      void node.play().catch(() => {});
    }
  });

  function cornerCoords(target: Corner): { left: number; top: number } {
    if (typeof window === 'undefined') return { left: 0, top: 0 };
    const maxLeft = Math.max(EDGE_PAD, window.innerWidth - PIP_W - EDGE_PAD);
    const maxTop = Math.max(TOP_PAD, window.innerHeight - PIP_H - EDGE_PAD);
    switch (target) {
      case 'tl':
        return { left: EDGE_PAD, top: TOP_PAD };
      case 'tr':
        return { left: maxLeft, top: TOP_PAD };
      case 'bl':
        return { left: EDGE_PAD, top: maxTop };
      case 'br':
      default:
        return { left: maxLeft, top: maxTop };
    }
  }

  function clampCoords(left: number, top: number): { left: number; top: number } {
    if (typeof window === 'undefined') return { left, top };
    const maxLeft = Math.max(EDGE_PAD, window.innerWidth - PIP_W - EDGE_PAD);
    const maxTop = Math.max(TOP_PAD, window.innerHeight - PIP_H - EDGE_PAD);
    return {
      left: Math.min(maxLeft, Math.max(EDGE_PAD, left)),
      top: Math.min(maxTop, Math.max(TOP_PAD, top)),
    };
  }

  function nearestCorner(left: number, top: number): Corner {
    const cx = left + PIP_W / 2;
    const cy = top + PIP_H / 2;
    const midX = typeof window !== 'undefined' ? window.innerWidth / 2 : 0;
    const midY = typeof window !== 'undefined' ? window.innerHeight / 2 : 0;
    if (cy < midY) return cx < midX ? 'tl' : 'tr';
    return cx < midX ? 'bl' : 'br';
  }

  onMount(() => {
    pos = cornerCoords(corner);
    posReady = true;
    const onResize = () => {
      if (!dragging) pos = cornerCoords(corner);
    };
    window.addEventListener('resize', onResize);
    return () => window.removeEventListener('resize', onResize);
  });

  $effect(() => {
    if (visible && !posReady) {
      pos = cornerCoords(corner);
      posReady = true;
    }
  });

  function cleanupDrag() {
    dragCleanup?.();
    dragCleanup = null;
    if (typeof document !== 'undefined') document.body.style.userSelect = '';
  }

  function onPointerDown(e: PointerEvent) {
    if (e.button !== 0) return;
    if ((e.target as Element | null)?.closest('button')) return;

    cleanupDrag();
    dragStart = { x: e.clientX, y: e.clientY, left: pos.left, top: pos.top };

    const onMove = (ev: PointerEvent) => {
      if (!dragStart) return;
      const dx = ev.clientX - dragStart.x;
      const dy = ev.clientY - dragStart.y;
      if (!dragging && Math.abs(dx) < 4 && Math.abs(dy) < 4) return;
      if (!dragging) {
        dragging = true;
        if (typeof document !== 'undefined') document.body.style.userSelect = 'none';
      }
      pos = clampCoords(dragStart.left + dx, dragStart.top + dy);
    };

    const onUp = () => {
      const wasDragging = dragging;
      cleanupDrag();
      dragStart = null;
      dragging = false;
      if (wasDragging) {
        corner = nearestCorner(pos.left, pos.top);
        pos = cornerCoords(corner);
        justDragged = true;
        window.setTimeout(() => { justDragged = false; }, 200);
      }
    };

    dragCleanup = () => {
      window.removeEventListener('pointermove', onMove);
      window.removeEventListener('pointerup', onUp);
      window.removeEventListener('pointercancel', onUp);
      window.removeEventListener('blur', onUp);
    };
    window.addEventListener('pointermove', onMove);
    window.addEventListener('pointerup', onUp, { once: true });
    window.addEventListener('pointercancel', onUp, { once: true });
    window.addEventListener('blur', onUp, { once: true });
  }

  function returnToVoiceChannel() {
    if (justDragged) return;
    const cid = media.channelId;
    if (!cid) return;
    if (media.callMode === 'direct_call') {
      uiStore.navigateDm(cid);
      return;
    }
    const dm = spaces.dmChannels.find((c) => c.id === cid);
    if (dm) {
      uiStore.navigateDm(cid);
      return;
    }
    for (const [sid, list] of Object.entries(spaces.channelsBySpace)) {
      if (list.some((c) => c.id === cid)) {
        uiStore.navigate(sid, cid);
        return;
      }
    }
    uiStore.navigate(ui.activeSpaceId, cid);
  }

  function cycleStream(delta: number) {
    if (streams.length <= 1 || !activeStream) return;
    const idx = streams.findIndex((s) => s.id === activeStream.id);
    const nextIdx = ((idx < 0 ? 0 : idx) + delta + streams.length) % streams.length;
    selectedStreamId = streams[nextIdx].id;
  }

  function hidePiP() {
    if (media.channelId) {
      dismissedChannelId = media.channelId;
    }
  }

  // Request on-demand `480p30` screen-low layer when PiP renders a remote native share (O4).
  let pipLowOwnerId: string | null = null;
  let pipLowKeepalive: ReturnType<typeof setInterval> | null = null;

  function releasePipLowLayer() {
    if (pipLowKeepalive) {
      clearInterval(pipLowKeepalive);
      pipLowKeepalive = null;
    }
    if (pipLowOwnerId) {
      const id = pipLowOwnerId;
      pipLowOwnerId = null;
      void mediaStore.releaseScreenLowLayer(id);
    }
  }

  $effect(() => {
    const stream = visible ? activeStream : null;
    const wantedOwner =
      stream && stream.kind === 'screen' && !stream.isLocal && stream.isCompanionScreen && stream.ownerId
        ? stream.ownerId
        : null;
    if (wantedOwner === pipLowOwnerId) return;
    releasePipLowLayer();
    if (wantedOwner) {
      pipLowOwnerId = wantedOwner;
      void mediaStore.requestScreenLowLayer(wantedOwner, '480p30');
      pipLowKeepalive = setInterval(() => {
        if (pipLowOwnerId === wantedOwner) {
          void mediaStore.requestScreenLowLayer(wantedOwner, '480p30');
        }
      }, 20_000);
    }
  });

  let pipVideoPortrait = $state(false);

  onDestroy(() => {
    releasePipLowLayer();
    cleanupDrag();
    if (attachedTrack && attachedNode) {
      const stillLive = Boolean(
        activeStream &&
        activeStream.track === attachedTrack &&
        (!attachedTrack.mediaStreamTrack || attachedTrack.mediaStreamTrack.readyState === 'live') &&
        (activeStream.isLocal ||
          activeStream.kind !== 'screen' ||
          !mediaStore.isScreenPublicationSuppressed(activeStream.ownerId ?? activeStream.id.replace(/^s:/, ''), activeStream.publication?.trackSid))
      );
      if (stillLive) {
        scheduleTrackDetach(attachedTrack, attachedNode);
      } else {
        detachVideoElementImmediately(attachedTrack, attachedNode);
      }
    } else if (attachedNode) {
      detachVideoElementImmediately(null, attachedNode);
    }
    attachedTrack = null;
    attachedNode = null;
    attachedStreamId = null;
  });
</script>

{#if visible && activeStream}
  <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
  <div
    class="veil-pip-card"
    class:dragging
    class:mirror={activeStream?.kind === 'camera' && Boolean(activeStream?.isLocal)}
    style="left:{pos.left}px; top:{pos.top}px; width:{PIP_W}px; height:{PIP_H}px;"
    role="region"
    aria-label="Yüzen Video Penceresi"
    onpointerdown={onPointerDown}
    ondblclick={returnToVoiceChannel}
  >
    <video
      bind:this={videoEl}
      class="veil-pip-video"
      class:contain={activeStream.kind === 'screen' || pipVideoPortrait}
      autoplay
      playsinline
      muted
      onloadedmetadata={() => {
        if (videoEl) {
          pipVideoPortrait = videoEl.videoWidth > 0 && videoEl.videoHeight > videoEl.videoWidth;
        }
      }}
      onresize={() => {
        if (videoEl) {
          pipVideoPortrait = videoEl.videoWidth > 0 && videoEl.videoHeight > videoEl.videoWidth;
        }
      }}
    ></video>

    <div class="veil-pip-overlay">
      <div class="veil-pip-top">
        <div class="veil-pip-meta">
          <span class="veil-pip-kind" class:screen={activeStream.kind === 'screen'}>
            <Icon name={activeStream.kind === 'screen' ? 'monitor' : 'camera'} size={11} />
            <span>{activeStream.kind === 'screen' ? 'Yayın' : 'Kamera'}</span>
          </span>
          <span class="veil-pip-name">{activeStream.label}</span>
        </div>

        <div class="veil-pip-top-actions">
          {#if streams.length > 1}
            <button
              type="button"
              class="veil-pip-icon-btn"
              title="Önceki video"
              aria-label="Önceki video"
              onclick={() => cycleStream(-1)}
            >
              <Icon name="arrow-left" size={12} />
            </button>
            <button
              type="button"
              class="veil-pip-icon-btn"
              title="Sonraki video"
              aria-label="Sonraki video"
              onclick={() => cycleStream(1)}
            >
              <Icon name="arrow-right" size={12} />
            </button>
          {/if}
          <button
            type="button"
            class="veil-pip-icon-btn"
            title="Yüzen pencereyi gizle"
            aria-label="Yüzen pencereyi gizle"
            onclick={hidePiP}
          >
            <Icon name="x" size={12} />
          </button>
        </div>
      </div>

      <div class="veil-pip-bottom">
        <button
          type="button"
          class="veil-pip-return-btn"
          title={media.callMode === 'direct_call' ? 'Aramaya dön' : 'Ses kanalına dön'}
          onclick={returnToVoiceChannel}
        >
          <Icon name="maximize-2" size={12} />
          <span>{media.callMode === 'direct_call' ? 'Aramaya Dön' : 'Ses Kanalına Dön'}</span>
        </button>

        <div class="veil-pip-call-actions">
          <button
            type="button"
            class="veil-pip-icon-btn"
            class:danger={media.isMuted}
            title={media.isMuted ? 'Mikrofonu aç' : 'Mikrofonu sustur'}
            aria-label={media.isMuted ? 'Mikrofonu aç' : 'Mikrofonu sustur'}
            onclick={() => void mediaStore.toggleMute()}
          >
            <Icon name={media.isMuted ? 'mic-off' : 'mic'} size={13} />
          </button>
          <button
            type="button"
            class="veil-pip-icon-btn leave"
            title={media.callMode === 'direct_call' ? 'Aramayı sonlandır' : 'Ses kanalından ayrıl'}
            aria-label={media.callMode === 'direct_call' ? 'Aramayı sonlandır' : 'Ses kanalından ayrıl'}
            onclick={() => {
              if (media.callMode === 'direct_call' || media.directCallPeerId || mediaStore.getCallPeerId() || callStore.hasActiveDirectCall()) {
                callStore.end();
              } else {
                void mediaStore.leaveVoice();
              }
            }}
          >
            <Icon name="phone-off" size={13} />
          </button>
        </div>
      </div>
    </div>
  </div>
{/if}

<style>
  .veil-pip-card {
    position: fixed;
    z-index: 80;
    border-radius: 12px;
    overflow: hidden;
    background: #0b0d12;
    border: 1px solid rgba(255, 255, 255, 0.14);
    box-shadow: 0 18px 42px rgba(0, 0, 0, 0.65);
    cursor: grab;
    touch-action: none;
    user-select: none;
    transition: left 240ms cubic-bezier(0.22, 1, 0.36, 1), top 240ms cubic-bezier(0.22, 1, 0.36, 1), border-color 140ms ease;
  }

  .veil-pip-card.dragging {
    cursor: grabbing;
    transition: none;
    border-color: var(--veil-brand, #10b981);
  }

  .veil-pip-video {
    width: 100%;
    height: 100%;
    object-fit: cover;
    display: block;
    background: #090b0f;
  }

  .veil-pip-video.contain {
    object-fit: contain;
    background: #000000;
  }

  .veil-pip-card.mirror .veil-pip-video {
    transform: scaleX(-1);
  }

  .veil-pip-overlay {
    position: absolute;
    inset: 0;
    display: flex;
    flex-direction: column;
    justify-content: space-between;
    padding: 8px;
    background: linear-gradient(180deg, rgba(8, 10, 14, 0.78) 0%, rgba(8, 10, 14, 0) 38%, rgba(8, 10, 14, 0) 58%, rgba(8, 10, 14, 0.85) 100%);
    opacity: 0;
    transition: opacity 160ms ease;
  }

  .veil-pip-card:hover .veil-pip-overlay,
  .veil-pip-card:focus-within .veil-pip-overlay {
    opacity: 1;
  }

  .veil-pip-top,
  .veil-pip-bottom {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 6px;
  }

  .veil-pip-meta {
    display: flex;
    align-items: center;
    gap: 6px;
    min-width: 0;
    flex: 1;
  }

  .veil-pip-kind {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    padding: 2px 6px;
    border-radius: 999px;
    background: rgba(16, 185, 129, 0.22);
    color: #34d399;
    font-size: 10px;
    font-weight: 700;
    flex-shrink: 0;
  }

  .veil-pip-kind.screen {
    background: rgba(239, 68, 68, 0.24);
    color: #fca5a5;
  }

  .veil-pip-name {
    color: #f8fafc;
    font-size: 11.5px;
    font-weight: 600;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .veil-pip-top-actions,
  .veil-pip-call-actions {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    flex-shrink: 0;
  }

  .veil-pip-icon-btn {
    width: 24px;
    height: 24px;
    border-radius: 7px;
    border: 1px solid rgba(255, 255, 255, 0.14);
    background: rgba(17, 20, 27, 0.85);
    color: #e2e8f0;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    cursor: pointer;
    padding: 0;
  }

  .veil-pip-icon-btn:hover {
    background: rgba(32, 38, 50, 0.96);
    color: #ffffff;
  }

  .veil-pip-icon-btn.danger {
    background: rgba(239, 68, 68, 0.24);
    border-color: rgba(239, 68, 68, 0.45);
    color: #fca5a5;
  }

  .veil-pip-icon-btn.leave {
    background: #ef4444;
    border-color: #ef4444;
    color: #ffffff;
  }

  .veil-pip-icon-btn.leave:hover {
    background: #dc2626;
  }

  .veil-pip-return-btn {
    height: 24px;
    padding: 0 8px;
    border-radius: 7px;
    border: 1px solid rgba(255, 255, 255, 0.14);
    background: rgba(17, 20, 27, 0.85);
    color: #f8fafc;
    font-size: 11px;
    font-weight: 600;
    display: inline-flex;
    align-items: center;
    gap: 5px;
    cursor: pointer;
  }

  .veil-pip-return-btn:hover {
    background: var(--veil-brand, #10b981);
    border-color: var(--veil-brand, #10b981);
    color: #07130d;
  }
</style>
