<script lang="ts">
  import { onDestroy } from 'svelte';
  import { ParticipantEvent, RoomEvent, Track } from 'livekit-client';
  import type { Participant, RemoteTrackPublication, Room, Track as TrackType, TrackPublication } from 'livekit-client';
  import { mediaStore } from '$lib/stores/media';
  import {
    applyVideoPlayoutDelayHint,
    createSubscriberHysteresisState,
    resolveSubscriberVideoQuality,
    stepSubscriberVideoQuality,
    VIDEO_PLAYOUT_DELAY_HINT_SEC,
  } from '$lib/utils/mediaAdaptation';
  import {
    findScreenSharePublications,
    isLiveScreenVideoPublication,
    isOwnScreenPublisher,
    isScreenPublisherIdentity,
    resolveScreenPublisherDisplayName,
    screenPublisherOwnerId,
    type LowLayerProfile,
  } from '$lib/utils/nativeScreenShare';
  import {
    loadHideLocalScreenPreview,
    saveHideLocalScreenPreview,
  } from '$lib/utils/screenShareQuality';
  import {
    completeTrackAttach,
    detachVideoElementImmediately,
    scheduleTrackDetach,
  } from '$lib/utils/videoTrackHandoff';
  import Icon from '../ui/Icon.svelte';

  let {
    participant = null as Participant | null,
    room = null as Room | null,
    isLocal = false,
    compact = false,
    focused = false,
    isStageFullscreen = false,
    hideOthers = false,
    otherCount = 0,
    onSelect,
    onDoubleClick,
    onExitFocus,
    onToggleHideOthers,
    onToggleFullscreen,
  }: {
    participant?: Participant | null;
    room?: Room | null;
    isLocal?: boolean;
    compact?: boolean;
    focused?: boolean;
    isStageFullscreen?: boolean;
    hideOthers?: boolean;
    otherCount?: number;
    onSelect?: () => void;
    onDoubleClick?: () => void;
    onExitFocus?: () => void;
    onToggleHideOthers?: () => void;
    onToggleFullscreen?: () => void;
  } = $props();

  const media = $derived($mediaStore);
  let containerEl = $state<HTMLDivElement | null>(null);
  let videoEl = $state<HTMLVideoElement | null>(null);
  // Track identity guard: attach only when the real track SID changes, so
  // speaking/volume/participant updates never detach→re-attach (black frame).
  let attachedSid: string | null = null;
  let attachedTrackRef: TrackType | null = null;
  let subscribeRequestedSid: string | null = null;
  let subscribeRetry: { sid: string; timer: ReturnType<typeof setTimeout> } | null = null;
  let isSharingActive = $state(false);
  let hasFirstFrame = $state(false);
  let streamPaused = $state(false);
  let hasScreenAudio = $state(false);
  let streamVolume = $state(100);
  let localNativeFullscreen = $state(false);
  let localCssFullscreen = $state(false);
  let objectFit = $state<'contain' | 'cover'>('contain');
  let ctxMenu = $state<{ x: number; y: number } | null>(null);
  let localPreviewHidden = $state(loadHideLocalScreenPreview());
  let hysteresisState = createSubscriberHysteresisState();
  let upgradeTimer: ReturnType<typeof setTimeout> | null = null;
  let lastAppliedQuality: number | null = null;
  let prevFocused = false;
  let prevCompact = false;
  let lastSharerKey = '';
  let keyframeRetryTimers: Array<ReturnType<typeof setTimeout>> = [];
  let firstFrameFailsafeTimer: ReturnType<typeof setTimeout> | null = null;
  // Make-before-break spatial layer state (`screen` vs on-demand `screen-low`).
  let activeLayer = $state<'primary' | 'low'>('primary');
  let requestedLowProfile: LowLayerProfile | null = null;
  let lowLayerKeepalive: ReturnType<typeof setInterval> | null = null;
  let pendingSwapTimer: ReturnType<typeof setTimeout> | null = null;

  function clearFirstFrameFailsafeTimer() {
    if (firstFrameFailsafeTimer) {
      clearTimeout(firstFrameFailsafeTimer);
      firstFrameFailsafeTimer = null;
    }
  }

  function armFirstFrameFailsafeTimer() {
    if (firstFrameFailsafeTimer || hasFirstFrame || isLocal) return;
    firstFrameFailsafeTimer = setTimeout(() => {
      firstFrameFailsafeTimer = null;
      hasFirstFrame = true;
    }, 2500);
  }

  function clearKeyframeRetryTimers() {
    for (const t of keyframeRetryTimers) {
      clearTimeout(t);
    }
    keyframeRetryTimers = [];
  }

  function scheduleKeyframeRetries(ownerId: string) {
    clearKeyframeRetryTimers();
    if (!ownerId) return;
    for (const delayMs of [400, 1000, 2000]) {
      const t = setTimeout(() => {
        if (hasFirstFrame || isLocal || !videoEl || videoEl.videoWidth > 0) {
          if (videoEl && videoEl.videoWidth > 0) hasFirstFrame = true;
          clearKeyframeRetryTimers();
          return;
        }
        void mediaStore.requestScreenKeyframe(ownerId);
      }, delayMs);
      keyframeRetryTimers.push(t);
    }
  }

  function clearLowLayerKeepalive() {
    if (lowLayerKeepalive) {
      clearInterval(lowLayerKeepalive);
      lowLayerKeepalive = null;
    }
  }

  function clearPendingSwapTimer() {
    if (pendingSwapTimer) {
      clearTimeout(pendingSwapTimer);
      pendingSwapTimer = null;
    }
  }

  function updateLowLayerDemand(profile: LowLayerProfile | null) {
    if (isLocal || !participant || !isScreenPublisherIdentity(participant.identity)) return;
    const ownerId = screenPublisherOwnerId(participant.identity, participant.metadata);
    if (!ownerId) return;
    if (profile === null) {
      if (requestedLowProfile !== null) {
        requestedLowProfile = null;
        clearLowLayerKeepalive();
        void mediaStore.releaseScreenLowLayer(ownerId);
      }
      return;
    }
    if (requestedLowProfile === profile && lowLayerKeepalive) return;
    requestedLowProfile = profile;
    void mediaStore.requestScreenLowLayer(ownerId, profile);
    clearLowLayerKeepalive();
    lowLayerKeepalive = setInterval(() => {
      if (requestedLowProfile) {
        void mediaStore.requestScreenLowLayer(ownerId, requestedLowProfile);
      }
    }, 20_000);
  }

  function clearUpgradeTimer() {
    if (upgradeTimer) {
      clearTimeout(upgradeTimer);
      upgradeTimer = null;
    }
  }

  function toggleLocalPreview() {
    localPreviewHidden = !localPreviewHidden;
    saveHideLocalScreenPreview(localPreviewHidden);
  }

  const isLocalNativeShare = $derived(
    Boolean(isLocal && media.isScreenSharing && media.nativeShareStatus?.active)
  );

  const isFullscreenActive = $derived(
    onToggleFullscreen ? isStageFullscreen : (localNativeFullscreen || localCssFullscreen)
  );

  const sharerName = $derived.by(() => {
    if (isLocal) return 'Sen';
    if (!participant) return 'Kullanıcı';
    return resolveScreenPublisherDisplayName(participant, media.participants);
  });

  const stageTitle = $derived(
    isLocal ? 'Ekranını paylaşıyorsun' : `${sharerName} ekranını paylaşıyor`
  );

  const nativeAudioLabel = $derived.by(() => {
    const mode = media.selectedNativeSource?.audioMode;
    if (mode === 'app') return 'Uygulama Sesi';
    if (mode === 'system') return 'Sistem Sesi';
    return 'Sessiz';
  });

  let clickTimer: ReturnType<typeof setTimeout> | null = null;
  function clearClickTimer() {
    if (clickTimer) {
      clearTimeout(clickTimer);
      clickTimer = null;
    }
  }

  function clearSubscribeRetry() {
    if (subscribeRetry) {
      clearTimeout(subscribeRetry.timer);
      subscribeRetry = null;
    }
  }

  function syncScreenSubscriberQuality(pub: TrackPublication | undefined) {
    if (!pub || isLocal || !pub.isSubscribed || pub.isMuted) return;
    if (isOwnScreenPublisher(participant?.identity, room?.localParticipant?.identity, participant?.metadata)) {
      return;
    }
    const remotePub = pub as RemoteTrackPublication;
    const desired = resolveSubscriberVideoQuality({
      focused,
      compact,
      isPiP: false,
      viewerDataSaver: media.viewerDataSaver,
      connectionQuality: media.connectionQuality,
      isScreenShare: true,
    });
    const layoutExpanded =
      (focused && !prevFocused) || (!compact && prevCompact);
    prevFocused = focused;
    prevCompact = compact;
    const stepped = stepSubscriberVideoQuality(
      hysteresisState,
      desired,
      media.connectionQuality,
      Date.now(),
      undefined,
      { bypassDwell: layoutExpanded },
    );
    hysteresisState = stepped.state;
    clearUpgradeTimer();
    if (stepped.pendingUpgradeMs !== null) {
      const targetPub = pub;
      upgradeTimer = setTimeout(() => {
        upgradeTimer = null;
        syncScreenSubscriberQuality(targetPub);
      }, stepped.pendingUpgradeMs + 50);
    }
    if (lastAppliedQuality !== stepped.quality && typeof remotePub.setVideoQuality === 'function') {
      lastAppliedQuality = stepped.quality;
      try {
        remotePub.setVideoQuality(stepped.quality);
      } catch { /* best effort */ }
    }
    // For native companion `screen:<ownerId>` publishers, signal on-demand
    // `screen-low` spatial layer when subscriber wants LOW/MEDIUM.
    if (participant && isScreenPublisherIdentity(participant.identity)) {
      if (stepped.quality === 0) {
        updateLowLayerDemand('480p30');
      } else if (stepped.quality === 1) {
        updateLowLayerDemand('720p30');
      } else if (activeLayer === 'primary') {
        updateLowLayerDemand(null);
      }
    }
  }

  onDestroy(() => {
    clearClickTimer();
    clearSubscribeRetry();
    clearUpgradeTimer();
    clearPendingSwapTimer();
    clearKeyframeRetryTimers();
    updateLowLayerDemand(null);
    clearLowLayerKeepalive();
  });

  const volumeTargetId = $derived(participant?.identity || participant?.sid || '');

  $effect(() => {
    if (!isLocal && volumeTargetId) {
      const saved = Math.round(mediaStore.getScreenShareVolume(volumeTargetId) * 100);
      streamVolume = Math.min(200, Math.max(0, saved));
    }
  });

  function onStreamVolumeChange(val: number) {
    const clamped = Math.min(200, Math.max(0, Math.round(val)));
    streamVolume = clamped;
    if (!isLocal && volumeTargetId) {
      mediaStore.setScreenShareVolume(volumeTargetId, clamped / 100);
    }
  }

  function toggleStreamAudioMute() {
    if (!isLocal && volumeTargetId) {
      mediaStore.toggleScreenShareMute(volumeTargetId);
      streamVolume = Math.min(200, Math.max(0, Math.round(mediaStore.getScreenShareVolume(volumeTargetId) * 100)));
      return;
    }
    streamVolume = streamVolume > 0 ? 0 : 100;
  }

  function handleContextMenu(e: MouseEvent) {
    if (!isSharingActive) return;
    e.preventDefault();
    e.stopPropagation();
    if (!isLocal && volumeTargetId) {
      streamVolume = Math.min(200, Math.max(0, Math.round(mediaStore.getScreenShareVolume(volumeTargetId) * 100)));
    }
    const menuW = 228;
    const menuH = !isLocal ? 200 : 104;
    const vw = typeof window !== 'undefined' ? window.innerWidth : 1280;
    const vh = typeof window !== 'undefined' ? window.innerHeight : 720;
    const x = Math.max(8, Math.min(e.clientX, vw - menuW - 8));
    const y = Math.max(8, Math.min(e.clientY, vh - menuH - 8));
    ctxMenu = { x, y };
  }

  $effect(() => {
    if (!ctxMenu) return;
    const closeMenu = () => {
      ctxMenu = null;
    };
    const onPointerDown = (e: MouseEvent) => {
      const target = e.target as HTMLElement | null;
      if (target?.closest('.veil-screen-ctx-menu')) return;
      ctxMenu = null;
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        e.stopPropagation();
        ctxMenu = null;
      }
    };
    document.addEventListener('mousedown', onPointerDown, true);
    window.addEventListener('keydown', onKeyDown, true);
    window.addEventListener('blur', closeMenu);
    window.addEventListener('resize', closeMenu);
    return () => {
      document.removeEventListener('mousedown', onPointerDown, true);
      window.removeEventListener('keydown', onKeyDown, true);
      window.removeEventListener('blur', closeMenu);
      window.removeEventListener('resize', closeMenu);
    };
  });

  $effect(() => {
    void isSharingActive;
    void focused;
    void compact;
    void media.viewerDataSaver;
    void media.connectionQuality;
    if (isLocal || !participant) return;
    const { primary, low } = findScreenSharePublications(participant);
    syncScreenSubscriberQuality(activeLayer === 'low' ? (low ?? primary) : (primary ?? low));
  });

  $effect(() => {
    const el = videoEl;
    const p = participant;
    const currentRoom = room;
    void media.screenShareStopRev;
    const previewHidden = isLocal && localPreviewHidden;
    const nativeLocal = isLocalNativeShare;
    if (nativeLocal) {
      if (attachedTrackRef && el) {
        detachVideoElementImmediately(attachedTrackRef, el);
        attachedTrackRef = null;
        attachedSid = null;
      }
      isSharingActive = true;
      streamPaused = false;
      hasScreenAudio = false;
      clearSubscribeRetry();
      return;
    }
    if (!el || !p) {
      if (attachedTrackRef || el) {
        detachVideoElementImmediately(attachedTrackRef, el);
        attachedTrackRef = null;
        attachedSid = null;
      }
      isSharingActive = false;
      streamPaused = false;
      hasScreenAudio = false;
      clearSubscribeRetry();
      return;
    }
    if (!isLocal && isOwnScreenPublisher(p.identity, currentRoom?.localParticipant?.identity, p.metadata)) {
      detachVideoElementImmediately(attachedTrackRef, el);
      attachedTrackRef = null;
      attachedSid = null;
      isSharingActive = false;
      streamPaused = false;
      hasScreenAudio = false;
      clearSubscribeRetry();
      return;
    }
    const tryAttach = () => {
      const ownerId = screenPublisherOwnerId(p.identity, p.metadata) ?? p.identity ?? p.sid;
      const { primary: rawPrimary, low: rawLow } = findScreenSharePublications(p);
      const primaryPub =
        rawPrimary &&
        isLiveScreenVideoPublication(rawPrimary) &&
        (isLocal || !mediaStore.isScreenPublicationSuppressed(ownerId, rawPrimary.trackSid))
          ? rawPrimary
          : undefined;
      const lowPub =
        rawLow &&
        isLiveScreenVideoPublication(rawLow) &&
        (isLocal || !mediaStore.isScreenPublicationSuppressed(ownerId, rawLow.trackSid))
          ? rawLow
          : undefined;
      const wantLow =
        !isLocal &&
        isScreenPublisherIdentity(p.identity) &&
        requestedLowProfile !== null &&
        Boolean(lowPub && !lowPub.isMuted);
      const targetLayer: 'primary' | 'low' = wantLow ? 'low' : 'primary';
      const targetPub = (wantLow ? lowPub : primaryPub) ?? primaryPub ?? lowPub;
      const otherPub = targetPub === lowPub ? primaryPub : lowPub;

      // Make-before-break: subscribe to the TARGET layer first while keeping the
      // currently attached layer live on screen until the target delivers a track.
      if (!targetPub) {
        subscribeRequestedSid = null;
        clearSubscribeRetry();
      } else if (!isLocal && !targetPub.isSubscribed && !targetPub.isMuted && targetPub.trackSid !== subscribeRequestedSid) {
        subscribeRequestedSid = targetPub.trackSid;
        (targetPub as unknown as { setSubscribed?: (v: boolean) => void }).setSubscribed?.(true);
        clearSubscribeRetry();
        const retryPub = targetPub;
        const delays = [1500, 3000, 5000];
        const scheduleRetry = (attempt: number) => {
          if (attempt >= delays.length) return;
          subscribeRetry = {
            sid: retryPub.trackSid,
            timer: setTimeout(() => {
              subscribeRetry = null;
              if (!retryPub.isSubscribed && !retryPub.isMuted) {
                (retryPub as unknown as { setSubscribed?: (v: boolean) => void }).setSubscribed?.(true);
                scheduleRetry(attempt + 1);
              }
            }, delays[attempt]),
          };
        };
        scheduleRetry(0);
      }

      const targetReady = Boolean(
        targetPub?.track &&
        (isLocal ? true : (targetPub.isSubscribed && !targetPub.isMuted)) &&
        targetPub.track.kind === Track.Kind.Video
      );
      const pub = targetReady
        ? targetPub
        : (otherPub?.track && !otherPub.isMuted && (isLocal || otherPub.isSubscribed) ? otherPub : targetPub);
      const track = pub?.track ?? null;
      const canAttach = Boolean(
        track &&
        (isLocal ? true : (pub?.isSubscribed && !pub?.isMuted)) &&
        track.kind === Track.Kind.Video
      );
      isSharingActive = canAttach;
      const sharerKey = p.identity || p.sid || '';
      if (!canAttach || sharerKey !== lastSharerKey) {
        // Reset first-frame gate ONLY when stream stops or sharer changes —
        // never during `screen-low <-> primary` make-before-break layer swaps (K7).
        if (!canAttach || lastSharerKey !== sharerKey) {
          hasFirstFrame = false;
          clearKeyframeRetryTimers();
          clearFirstFrameFailsafeTimer();
        }
        lastSharerKey = sharerKey;
      }
      streamPaused = Boolean(!isLocal && track && (track as { streamState?: string }).streamState === Track.StreamState.Paused);
      if (canAttach) syncScreenSubscriberQuality(pub);

      // Once the target layer is attached and live, unsubscribe the old layer (no gap).
      if (!isLocal && targetReady && otherPub && otherPub.isSubscribed && targetPub !== otherPub) {
        const oldPubToDrop = otherPub;
        clearPendingSwapTimer();
        pendingSwapTimer = setTimeout(() => {
          pendingSwapTimer = null;
          if (activeLayer === targetLayer && oldPubToDrop.isSubscribed) {
            try {
              (oldPubToDrop as unknown as { setSubscribed?: (v: boolean) => void }).setSubscribed?.(false);
            } catch { /* best effort */ }
          }
          if (targetLayer === 'primary' && requestedLowProfile === null) {
            updateLowLayerDemand(null);
          }
        }, 250);
        activeLayer = targetLayer;
      }

      // Track whether remote participant is publishing ScreenShareAudio
      // (audio playback is centrally attached in mediaStore — never double-attach here)
      const audioPub = p.getTrackPublication(Track.Source.ScreenShareAudio);
      hasScreenAudio = Boolean(!isLocal && audioPub?.track && audioPub.isSubscribed && !audioPub.isMuted);

      if (canAttach && track) {
        if (previewHidden) {
          if (attachedTrackRef) {
            try { attachedTrackRef.detach(el); } catch { /* best effort */ }
            attachedTrackRef = null;
            attachedSid = null;
          }
          try { el.pause(); } catch { /* best effort */ }
          el.srcObject = null;
          return;
        }
        const sid = track.sid ?? track.mediaStreamTrack?.id ?? null;
        const alreadyAttached = attachedSid !== null && attachedSid === sid && attachedTrackRef === track;
        if (!alreadyAttached) {
          if (attachedTrackRef) {
            try { attachedTrackRef.detach(el); } catch { /* best effort */ }
          }
          attachedSid = sid;
          attachedTrackRef = track;
          try {
            track.attach(el);
            completeTrackAttach(track, el);
          } catch {
            if (track.mediaStreamTrack) {
              el.srcObject = new MediaStream([track.mediaStreamTrack]);
            }
          }
          if (!isLocal) {
            applyVideoPlayoutDelayHint(track, VIDEO_PLAYOUT_DELAY_HINT_SEC);
            if (el.videoWidth > 0) {
              hasFirstFrame = true;
              clearKeyframeRetryTimers();
              clearFirstFrameFailsafeTimer();
            } else {
              armFirstFrameFailsafeTimer();
            }
            if (isScreenPublisherIdentity(p.identity)) {
              const ownerId = screenPublisherOwnerId(p.identity, p.metadata);
              if (ownerId) {
                void mediaStore.requestScreenKeyframe(ownerId);
                if (!hasFirstFrame) {
                  scheduleKeyframeRetries(ownerId);
                }
              }
            }
          }
        } else if (!isLocal && !hasFirstFrame) {
          if (el.videoWidth > 0) {
            hasFirstFrame = true;
            clearKeyframeRetryTimers();
            clearFirstFrameFailsafeTimer();
          } else {
            armFirstFrameFailsafeTimer();
          }
        }
        // Video-only element: keep muted unconditionally so autoplay never blocks;
        // Track.Source.ScreenShareAudio plays via the single <audio> element in mediaStore.
        el.muted = true;
        el.autoplay = true;
        el.playsInline = true;
        if (el.paused) {
          void el.play().catch(() => {});
        }
      } else if (attachedTrackRef) {
        clearFirstFrameFailsafeTimer();
        detachVideoElementImmediately(attachedTrackRef, el);
        attachedTrackRef = null;
        attachedSid = null;
      }
    };

    tryAttach();

    const pHasEvents = typeof p.on === 'function' && typeof p.off === 'function';
    if (pHasEvents) {
      p.on(ParticipantEvent.TrackPublished, tryAttach);
      p.on(ParticipantEvent.TrackUnpublished, tryAttach);
      p.on(ParticipantEvent.TrackSubscribed, tryAttach);
      p.on(ParticipantEvent.TrackUnsubscribed, tryAttach);
      p.on(ParticipantEvent.TrackMuted, tryAttach);
      p.on(ParticipantEvent.TrackUnmuted, tryAttach);
      p.on(ParticipantEvent.LocalTrackPublished, tryAttach);
      p.on(ParticipantEvent.LocalTrackUnpublished, tryAttach);
    }

    const rHasEvents = currentRoom && typeof currentRoom.on === 'function' && typeof currentRoom.off === 'function';
    if (rHasEvents) {
      currentRoom.on(RoomEvent.TrackPublished, tryAttach);
      currentRoom.on(RoomEvent.TrackUnpublished, tryAttach);
      currentRoom.on(RoomEvent.TrackSubscribed, tryAttach);
      currentRoom.on(RoomEvent.TrackUnsubscribed, tryAttach);
      currentRoom.on(RoomEvent.ParticipantDisconnected, tryAttach);
      currentRoom.on(RoomEvent.LocalTrackPublished, tryAttach);
      currentRoom.on(RoomEvent.LocalTrackUnpublished, tryAttach);
      currentRoom.on(RoomEvent.TrackStreamStateChanged, tryAttach);
    }

    const onFullscreenChange = () => {
      localNativeFullscreen = !!containerEl && document.fullscreenElement === containerEl;
    };
    if (!onToggleFullscreen) {
      document.addEventListener('fullscreenchange', onFullscreenChange);
    }

    return () => {
      if (pHasEvents) {
        p.off(ParticipantEvent.TrackPublished, tryAttach);
        p.off(ParticipantEvent.TrackUnpublished, tryAttach);
        p.off(ParticipantEvent.TrackSubscribed, tryAttach);
        p.off(ParticipantEvent.TrackUnsubscribed, tryAttach);
        p.off(ParticipantEvent.TrackMuted, tryAttach);
        p.off(ParticipantEvent.TrackUnmuted, tryAttach);
        p.off(ParticipantEvent.LocalTrackPublished, tryAttach);
        p.off(ParticipantEvent.LocalTrackUnpublished, tryAttach);
      }
      if (rHasEvents) {
        currentRoom.off(RoomEvent.TrackPublished, tryAttach);
        currentRoom.off(RoomEvent.TrackUnpublished, tryAttach);
        currentRoom.off(RoomEvent.TrackSubscribed, tryAttach);
        currentRoom.off(RoomEvent.TrackUnsubscribed, tryAttach);
        currentRoom.off(RoomEvent.ParticipantDisconnected, tryAttach);
        currentRoom.off(RoomEvent.LocalTrackPublished, tryAttach);
        currentRoom.off(RoomEvent.LocalTrackUnpublished, tryAttach);
        currentRoom.off(RoomEvent.TrackStreamStateChanged, tryAttach);
      }
      if (!onToggleFullscreen) {
        document.removeEventListener('fullscreenchange', onFullscreenChange);
      }
      // Do NOT detach here: this effect re-runs on UI state changes and
      // detaching would flash a black frame. Real teardown happens onDestroy.
    };
  });

  onDestroy(() => {
    clearKeyframeRetryTimers();
    clearFirstFrameFailsafeTimer();
    if (attachedTrackRef && videoEl) {
      const p = participant;
      const ownerId = p ? (screenPublisherOwnerId(p.identity, p.metadata) ?? p.identity ?? p.sid) : null;
      const { primary, low } = findScreenSharePublications(p);
      const stillPublishedLive = Boolean(
        !mediaStore.isScreenPublicationSuppressed(ownerId, attachedSid) &&
        ((primary && isLiveScreenVideoPublication(primary) && (isLocal || primary.isSubscribed)) ||
          (low && isLiveScreenVideoPublication(low) && (isLocal || low.isSubscribed))) &&
        (!attachedTrackRef.mediaStreamTrack || attachedTrackRef.mediaStreamTrack.readyState === 'live')
      );
      if (stillPublishedLive) {
        scheduleTrackDetach(attachedTrackRef, videoEl);
      } else {
        detachVideoElementImmediately(attachedTrackRef, videoEl);
      }
    } else if (videoEl) {
      detachVideoElementImmediately(null, videoEl);
    }
    attachedTrackRef = null;
    attachedSid = null;
  });

  async function handleToggleFullscreen() {
    if (onToggleFullscreen) {
      onToggleFullscreen();
      return;
    }
    if (!containerEl) return;
    if (localNativeFullscreen || localCssFullscreen) {
      if (document.fullscreenElement) {
        await document.exitFullscreen().catch(() => {});
      }
      localCssFullscreen = false;
      return;
    }
    try {
      if (typeof containerEl.requestFullscreen === 'function') {
        await containerEl.requestFullscreen();
        if (document.fullscreenElement !== containerEl) {
          localCssFullscreen = true;
        }
      } else {
        localCssFullscreen = true;
      }
    } catch {
      localCssFullscreen = true;
    }
  }

  function toggleFit() {
    objectFit = objectFit === 'contain' ? 'cover' : 'contain';
  }

  function isInteractiveTarget(target: EventTarget | null): boolean {
    const el = target as HTMLElement | null;
    if (!el) return false;
    return !!el.closest('button, input, a, .veil-screen-actions, .veil-screen-ctx-menu, .veil-screen-audio-badge');
  }

  function handleSurfaceClick(e: MouseEvent) {
    if (isInteractiveTarget(e.target)) return;
    const clickHandler = focused ? onExitFocus : onSelect;
    if (!clickHandler) return;

    if (focused && (onDoubleClick || onToggleFullscreen)) {
      clearClickTimer();
      clickTimer = setTimeout(() => {
        clickTimer = null;
        clickHandler();
      }, 210);
    } else {
      clickHandler();
    }
  }

  function handleSurfaceDblClick(e: MouseEvent) {
    if (isInteractiveTarget(e.target)) return;
    if (!focused) return;
    clearClickTimer();
    if (onDoubleClick) {
      onDoubleClick();
    } else {
      void handleToggleFullscreen();
    }
  }

  function handleSurfaceKeydown(e: KeyboardEvent) {
    if (isInteractiveTarget(e.target)) return;
    const handler = focused ? onExitFocus : onSelect;
    if (!handler) return;
    if (e.key === 'Enter' || e.key === ' ') {
      e.preventDefault();
      handler();
    }
  }
</script>

<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
<div
  class="veil-screen-share"
  class:compact
  class:focused
  class:clickable={Boolean(focused ? onExitFocus : onSelect)}
  class:css-fullscreen={!onToggleFullscreen && localCssFullscreen}
  bind:this={containerEl}
  onclick={handleSurfaceClick}
  ondblclick={handleSurfaceDblClick}
  oncontextmenu={handleContextMenu}
  onkeydown={handleSurfaceKeydown}
  role={(focused ? onExitFocus : onSelect) ? 'button' : 'region'}
  tabindex={(focused ? onExitFocus : onSelect) ? 0 : undefined}
  aria-label={focused ? `${stageTitle} (odakta — çıkmak için tıkla, tam ekran için çift tıkla)` : `${stageTitle} — odaklamak için tıkla`}
>
  <video
    class="veil-screen-video"
    class:hidden={!isSharingActive || isLocalNativeShare || (isLocal && localPreviewHidden) || (!isLocal && !hasFirstFrame)}
    style:object-fit={focused ? objectFit : 'contain'}
    bind:this={videoEl}
    aria-label="Paylaşılan ekran"
    muted
    autoplay
    playsinline
    onloadeddata={() => {
      if (videoEl && videoEl.videoWidth > 0) {
        hasFirstFrame = true;
        clearKeyframeRetryTimers();
        clearFirstFrameFailsafeTimer();
      }
    }}
    onplaying={() => {
      if (videoEl && videoEl.videoWidth > 0) {
        hasFirstFrame = true;
        clearKeyframeRetryTimers();
        clearFirstFrameFailsafeTimer();
      }
    }}
    onresize={() => {
      if (videoEl && videoEl.videoWidth > 0) {
        hasFirstFrame = true;
        clearKeyframeRetryTimers();
        clearFirstFrameFailsafeTimer();
      }
    }}
  ></video>

  {#if isSharingActive && !isLocal && !hasFirstFrame && !streamPaused}
    <div class="veil-screen-loading-overlay" role="status" aria-live="polite">
      <div class="veil-screen-loading-spinner" aria-hidden="true"></div>
      {#if !compact}
        <span>Yayın görüntüsü yükleniyor…</span>
      {/if}
    </div>
  {/if}

  {#if isSharingActive}
    {#if isLocalNativeShare}
      <div class="veil-native-share-card" class:compact>
        <div class="veil-native-share-icon" aria-hidden="true">
          <Icon name="monitor" size={compact ? 20 : 28} />
        </div>
        {#if !compact}
          <p class="veil-screen-preview-title">
            {media.selectedNativeSource?.title || 'Ekranını paylaşıyorsun'}
          </p>
          <div class="veil-native-chips">
            {#if media.nativeShareStatus?.codec}
              <span class="veil-native-chip accent">
                {media.nativeShareStatus.codec.toUpperCase()}
              </span>
            {/if}
            {#if media.nativeShareStatus?.width && media.nativeShareStatus?.height}
              <span class="veil-native-chip">
                {media.nativeShareStatus.width}×{media.nativeShareStatus.height} @ {media.nativeShareStatus.fps} FPS
              </span>
            {/if}
            {#if media.nativeShareStatus?.zeroCopyD3d11}
              <span class="veil-native-chip">D3D11 Sıfır Kopya</span>
            {/if}
            <span class="veil-native-chip">{nativeAudioLabel}</span>
          </div>
          {#if media.nativeShareStatus?.pausedMinimized}
            <span class="veil-native-chip warn" role="status">
              Paylaşılan pencere küçültüldü — açıldığında devam edecek
            </span>
          {/if}
          {#if media.nativeShareStatus?.encoderName}
            <span class="veil-screen-preview-sub">{media.nativeShareStatus.encoderName}</span>
          {/if}
          <button
            type="button"
            class="veil-native-stop-btn"
            onclick={(e) => { e.stopPropagation(); void mediaStore.stopScreenShare(); }}
          >
            <Icon name="square" size={12} />
            <span>Yayını Durdur</span>
          </button>
        {:else}
          <span class="veil-native-chip" class:accent={!media.nativeShareStatus?.pausedMinimized} class:warn={media.nativeShareStatus?.pausedMinimized}>
            {media.nativeShareStatus?.pausedMinimized ? 'DURAKLATILDI' : 'CANLI'}
          </span>
        {/if}
      </div>
    {:else if isLocal && localPreviewHidden}
      <div class="veil-screen-preview-paused">
        <div class="veil-screen-empty-icon" aria-hidden="true">
          <Icon name="eye-off" size={compact ? 20 : 28} />
        </div>
        {#if !compact}
          <p class="veil-screen-preview-title">Ekranın paylaşılıyor · Önizleme gizli</p>
          <span class="veil-screen-preview-sub">Oyun performansını korumak için yerel önizleme duraklatıldı.</span>
          <button
            type="button"
            class="veil-screen-pill-btn"
            onclick={(e) => { e.stopPropagation(); toggleLocalPreview(); }}
          >
            <Icon name="eye" size={13} />
            <span>Önizlemeyi Göster</span>
          </button>
        {/if}
      </div>
    {/if}
    {#if streamPaused && !isLocal}
      <div class="veil-screen-paused-pill" role="status">
        Bağlantı zayıf — yayın duraklatıldı
      </div>
    {/if}
    {#if focused}
      <!-- Focused primary stage overlay -->
      <div class="veil-screen-overlay">
        <div class="veil-screen-label">
          <span class="veil-live-pill">CANLI</span>
          <Icon name="monitor" size={13} />
          <span class="veil-screen-label-text">{stageTitle}</span>
        </div>

        <div class="veil-screen-actions">
          {#if !isLocal && hasScreenAudio}
            <div class="veil-screen-audio-ctrl" title="Yayın Sesi">
              <button
                type="button"
                class="veil-screen-btn"
                onclick={(e) => { e.stopPropagation(); toggleStreamAudioMute(); }}
                title={streamVolume === 0 ? 'Yayın Sesini Aç' : 'Yayın Sesini Kapat'}
                aria-label={streamVolume === 0 ? 'Yayın sesini aç' : 'Yayın sesini kapat'}
              >
                <Icon name={streamVolume === 0 ? 'volume-x' : 'volume'} size={14} />
              </button>
              <input
                type="range"
                min="0"
                max="200"
                value={streamVolume}
                onclick={(e) => e.stopPropagation()}
                oninput={(e) => onStreamVolumeChange(Number((e.target as HTMLInputElement).value))}
                class="veil-screen-vol-slider"
                aria-label="Yayın ses düzeyi"
              />
            </div>
          {/if}


          {#if isLocal && !isLocalNativeShare}
            <button
              type="button"
              class="veil-screen-pill-btn"
              onclick={(e) => { e.stopPropagation(); toggleLocalPreview(); }}
              title={localPreviewHidden ? 'Yerel önizlemeyi göster' : 'Oyun performansını artırmak için önizlemeyi gizle'}
              aria-label={localPreviewHidden ? 'Önizlemeyi göster' : 'Önizlemeyi gizle'}
            >
              <Icon name={localPreviewHidden ? 'eye' : 'eye-off'} size={13} />
              <span>{localPreviewHidden ? 'Önizlemeyi Göster' : 'Önizlemeyi Gizle'}</span>
            </button>
          {/if}

          {#if onExitFocus}
            <button
              type="button"
              class="veil-screen-pill-btn"
              onclick={(e) => { e.stopPropagation(); onExitFocus(); }}
              title="Odaktan Çık (Eşit Görünüm)"
              aria-label="Odaktan çık"
            >
              <Icon name="grid" size={13} />
              <span>Odaktan Çık</span>
            </button>
          {/if}

        </div>
      </div>
    {:else}
      <!-- Grid / Filmstrip stream tile badges & hover cue -->
      {#if !compact}
        <div class="veil-screen-grid-top">
          {#if isLocal && !isLocalNativeShare}
            <button
              type="button"
              class="veil-screen-mini-audio"
              onclick={(e) => { e.stopPropagation(); toggleLocalPreview(); }}
              title={localPreviewHidden ? 'Önizlemeyi Göster' : 'Önizlemeyi Gizle'}
              aria-label={localPreviewHidden ? 'Önizlemeyi göster' : 'Önizlemeyi gizle'}
            >
              <Icon name={localPreviewHidden ? 'eye' : 'eye-off'} size={13} />
            </button>
          {/if}
          {#if !isLocal && hasScreenAudio}
            <button
              type="button"
              class="veil-screen-mini-audio"
              onclick={(e) => { e.stopPropagation(); toggleStreamAudioMute(); }}
              title={streamVolume === 0 ? 'Yayın Sesini Aç' : 'Yayın Sesini Kapat'}
              aria-label={streamVolume === 0 ? 'Yayın sesini aç' : 'Yayın sesini kapat'}
            >
              <Icon name={streamVolume === 0 ? 'volume-x' : 'volume'} size={13} />
            </button>
          {/if}
          <div class="veil-screen-focus-hint" aria-hidden="true">
            <Icon name="maximize-2" size={12} />
            <span>İzle</span>
          </div>
        </div>
      {/if}

      <div class="veil-screen-tile-meta">
        <span class="veil-live-pill" class:compact>CANLI</span>
        <span class="veil-screen-tile-name">
          {isLocal ? 'Senin Yayının' : `${sharerName} · Yayın`}
        </span>
      </div>
    {/if}

    {#if !isLocal && (streamVolume === 0 || streamVolume !== 100)}
      <button
        type="button"
        class="veil-screen-audio-badge"
        class:muted={streamVolume === 0}
        class:compact
        onclick={(e) => { e.stopPropagation(); toggleStreamAudioMute(); }}
        ondblclick={(e) => e.stopPropagation()}
        title={streamVolume === 0 ? 'Yayın sesi kapalı (açmak için tıkla)' : `Yayın sesi: %${streamVolume}`}
        aria-label={streamVolume === 0 ? 'Yayın sesini aç' : `Yayın sesi %${streamVolume}`}
      >
        <Icon name={streamVolume === 0 ? 'volume-x' : 'volume'} size={12} />
        {#if !compact}
          <span>{streamVolume === 0 ? 'Sessiz' : `%${streamVolume}`}</span>
        {:else if streamVolume !== 0}
          <span>%{streamVolume}</span>
        {/if}
      </button>
    {/if}
  {:else}
    <div class="veil-screen-empty">
      <div class="veil-screen-empty-icon" aria-hidden="true">
        <Icon name="monitor" size={compact ? 22 : 34} />
      </div>
      {#if !compact}
        <p>Ekran paylaşımı başlatılıyor…</p>
      {/if}
    </div>
  {/if}

  {#if ctxMenu}
    <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
    <div
      class="veil-screen-ctx-menu"
      style="left: {ctxMenu.x}px; top: {ctxMenu.y}px;"
      role="menu"
      tabindex="-1"
      aria-label="Ekran paylaşımı menüsü"
      onclick={(e) => e.stopPropagation()}
      onmousedown={(e) => e.stopPropagation()}
      ondblclick={(e) => e.stopPropagation()}
      onkeydown={(e) => { if (e.key === 'Escape') { e.stopPropagation(); ctxMenu = null; } }}
    >
      {#if !isLocal}
        <div class="veil-ctx-vol-block">
          <div class="veil-ctx-vol-header">
            <span class="veil-ctx-vol-label">Yayın Sesi</span>
            <span class="veil-ctx-vol-val">%{streamVolume}</span>
          </div>
          <input
            type="range"
            min="0"
            max="200"
            step="1"
            value={streamVolume}
            oninput={(e) => onStreamVolumeChange(Number((e.target as HTMLInputElement).value))}
            class="veil-ctx-vol-slider"
            aria-label="Yayın ses düzeyi"
          />
        </div>

        <button
          type="button"
          class="veil-ctx-item"
          class:danger={streamVolume > 0}
          role="menuitem"
          onclick={() => { toggleStreamAudioMute(); ctxMenu = null; }}
        >
          <Icon name={streamVolume === 0 ? 'volume' : 'volume-x'} size={14} />
          <span>{streamVolume === 0 ? 'Yayın Sesini Aç' : 'Yayın Sesini Sustur'}</span>
        </button>

        <div class="veil-ctx-sep" role="separator"></div>
      {:else if isLocalNativeShare}
        <button
          type="button"
          class="veil-ctx-item danger"
          role="menuitem"
          onclick={() => { ctxMenu = null; void mediaStore.stopScreenShare(); }}
        >
          <Icon name="square" size={14} />
          <span>Yayını Durdur</span>
        </button>
        <div class="veil-ctx-sep" role="separator"></div>
      {:else}
        <button
          type="button"
          class="veil-ctx-item"
          role="menuitem"
          onclick={() => { toggleLocalPreview(); ctxMenu = null; }}
        >
          <Icon name={localPreviewHidden ? 'eye' : 'eye-off'} size={14} />
          <span>{localPreviewHidden ? 'Önizlemeyi Göster' : 'Önizlemeyi Gizle'}</span>
        </button>
        <div class="veil-ctx-sep" role="separator"></div>
      {/if}

      {#if focused && onExitFocus}
        <button
          type="button"
          class="veil-ctx-item"
          role="menuitem"
          onclick={() => { ctxMenu = null; onExitFocus(); }}
        >
          <Icon name="grid" size={14} />
          <span>Odaktan Çık</span>
        </button>
      {:else if !focused && onSelect}
        <button
          type="button"
          class="veil-ctx-item"
          role="menuitem"
          onclick={() => { ctxMenu = null; onSelect(); }}
        >
          <Icon name="maximize-2" size={14} />
          <span>Odakla</span>
        </button>
      {/if}

      <button
        type="button"
        class="veil-ctx-item"
        role="menuitem"
        onclick={() => { ctxMenu = null; void handleToggleFullscreen(); }}
      >
        <Icon name={isFullscreenActive ? 'minimize-2' : 'maximize-2'} size={14} />
        <span>{isFullscreenActive ? 'Tam Ekrandan Çık' : 'Tam Ekran'}</span>
      </button>
    </div>
  {/if}
</div>

<style>
  .veil-screen-share {
    position: relative;
    flex: 1;
    width: 100%;
    height: 100%;
    min-height: 0;
    min-width: 0;
    background: #07090f;
    border-radius: var(--radius-xl, 14px);
    border: 2px solid rgba(255, 255, 255, 0.08);
    overflow: hidden;
    display: flex;
    align-items: center;
    justify-content: center;
    box-sizing: border-box;
    user-select: none;
    transition: border-color 0.16s ease;
  }

  .veil-screen-share.compact {
    border-radius: var(--radius-lg, 10px);
  }

  .veil-screen-share.clickable {
    cursor: pointer;
  }

  .veil-screen-share.clickable:not(.focused):hover {
    border-color: color-mix(in srgb, var(--veil-brand, #7c3aed) 75%, white);
  }

  .veil-screen-share.clickable:focus-visible {
    outline: 2px solid var(--veil-brand, #7c3aed);
    outline-offset: 2px;
  }

  .veil-screen-share.css-fullscreen {
    position: fixed;
    inset: 0;
    width: 100vw;
    height: 100vh;
    z-index: var(--z-modal);
    border-radius: 0;
    border: none;
  }

  .veil-screen-video {
    width: 100%;
    height: 100%;
    background: #000;
    display: block;
    contain: layout paint;
    transform: translateZ(0);
  }

  .veil-screen-video.hidden {
    opacity: 0;
    pointer-events: none;
  }

  .veil-screen-loading-overlay {
    position: absolute;
    inset: 0;
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: 10px;
    background: radial-gradient(circle at 50% 45%, rgba(20, 26, 38, 0.94), #090c12 75%);
    color: #cbd5e1;
    font-size: 12.5px;
    font-weight: 500;
    z-index: 2;
    pointer-events: none;
  }

  .veil-screen-loading-spinner {
    width: 24px;
    height: 24px;
    border-radius: 999px;
    border: 2.5px solid rgba(255, 255, 255, 0.14);
    border-top-color: #10b981;
    animation: veil-spin 0.85s linear infinite;
  }

  @keyframes veil-spin {
    to { transform: rotate(360deg); }
  }

  .veil-native-share-card {
    position: absolute;
    inset: 0;
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: 10px;
    padding: 18px;
    text-align: center;
    background: radial-gradient(circle at 50% 35%, rgba(16, 185, 129, 0.14), rgba(11, 14, 20, 0.96) 70%);
  }

  .veil-native-share-card.compact {
    gap: 6px;
    padding: 8px;
  }

  .veil-native-share-icon {
    width: 48px;
    height: 48px;
    border-radius: 14px;
    display: flex;
    align-items: center;
    justify-content: center;
    background: rgba(16, 185, 129, 0.14);
    border: 1px solid rgba(16, 185, 129, 0.35);
    color: #34d399;
  }

  .veil-native-share-card.compact .veil-native-share-icon {
    width: 34px;
    height: 34px;
    border-radius: 10px;
  }

  .veil-native-chips {
    display: flex;
    flex-wrap: wrap;
    justify-content: center;
    gap: 6px;
  }

  .veil-native-chip {
    font-size: 11px;
    font-weight: 600;
    padding: 3px 8px;
    border-radius: 999px;
    background: rgba(255, 255, 255, 0.07);
    border: 1px solid rgba(255, 255, 255, 0.12);
    color: #e2e8f0;
  }

  .veil-native-chip.accent {
    background: rgba(16, 185, 129, 0.18);
    border-color: rgba(16, 185, 129, 0.42);
    color: #6ee7b7;
  }

  .veil-native-chip.warn {
    background: rgba(245, 158, 11, 0.16);
    border-color: rgba(245, 158, 11, 0.42);
    color: #fcd34d;
  }

  .veil-native-stop-btn {
    margin-top: 4px;
    display: inline-flex;
    align-items: center;
    gap: 6px;
    height: 32px;
    padding: 0 14px;
    border-radius: 8px;
    border: 1px solid rgba(239, 68, 68, 0.45);
    background: rgba(239, 68, 68, 0.2);
    color: #fecaca;
    font-size: 12px;
    font-weight: 600;
    cursor: pointer;
    transition: background-color 140ms ease, color 140ms ease;
  }

  .veil-native-stop-btn:hover {
    background: rgba(239, 68, 68, 0.34);
    color: #ffffff;
  }

  .veil-screen-preview-paused {
    flex: 1;
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: 8px;
    padding: 16px;
    text-align: center;
    background: #0b0e14;
    color: var(--veil-text-muted, #94a3b8);
  }

  .veil-screen-preview-title {
    margin: 0;
    font-size: 13px;
    font-weight: 600;
    color: #f1f5f9;
  }

  .veil-screen-preview-sub {
    font-size: 11.5px;
    color: var(--veil-text-muted, #94a3b8);
    margin-bottom: 4px;
  }

  .veil-screen-paused-pill {
    position: absolute;
    top: 50%;
    left: 50%;
    transform: translate(-50%, -50%);
    z-index: var(--z-base);
    padding: 6px 12px;
    border-radius: 9999px;
    background: rgba(10, 12, 20, 0.92);
    border: 1px solid rgba(245, 158, 11, 0.45);
    color: #fde68a;
    font-size: 12px;
    font-weight: 600;
    pointer-events: none;
  }

  .veil-screen-overlay {
    position: absolute;
    top: 0;
    left: 0;
    right: 0;
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    padding: 12px 14px;
    background: linear-gradient(to bottom, rgba(0, 0, 0, 0.78) 0%, rgba(0, 0, 0, 0.25) 68%, transparent 100%);
    pointer-events: none;
    z-index: var(--z-sidebar);
    opacity: 0;
    transition: opacity 0.18s ease;
  }

  .veil-screen-share:hover .veil-screen-overlay,
  .veil-screen-share:focus-within .veil-screen-overlay {
    opacity: 1;
  }

  .veil-screen-label {
    display: inline-flex;
    align-items: center;
    gap: 7px;
    padding: 5px 11px;
    background: rgba(10, 12, 20, 0.88);
    color: #fff;
    border: 1px solid rgba(255, 255, 255, 0.14);
    border-radius: var(--radius-full, 9999px);
    font-size: var(--text-xs, 12px);
    font-weight: 600;
    pointer-events: auto;
    min-width: 0;
  }

  .veil-screen-label-text {
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .veil-live-pill {
    display: inline-flex;
    align-items: center;
    padding: 2px 6px;
    border-radius: 4px;
    background: #ef4444;
    color: #fff;
    font-size: 9px;
    font-weight: 800;
    letter-spacing: 0.06em;
    line-height: 1.1;
    flex-shrink: 0;
  }

  .veil-live-pill.compact {
    font-size: 8px;
    padding: 1px 4px;
  }

  .veil-screen-actions {
    display: flex;
    align-items: center;
    gap: 6px;
    pointer-events: auto;
    flex-wrap: wrap;
    justify-content: flex-end;
  }

  .veil-screen-audio-ctrl {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    padding: 0 8px 0 0;
    background: rgba(10, 12, 20, 0.88);
    border: 1px solid rgba(255, 255, 255, 0.14);
    border-radius: var(--radius-md, 8px);
  }

  .veil-screen-audio-ctrl .veil-screen-btn {
    border: none;
    background: transparent;
  }

  .veil-screen-vol-slider {
    width: 72px;
    height: 4px;
    accent-color: var(--veil-brand, #7c3aed);
    cursor: pointer;
  }

  .veil-screen-btn {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 32px;
    height: 32px;
    background: rgba(10, 12, 20, 0.88);
    border: 1px solid rgba(255, 255, 255, 0.14);
    border-radius: var(--radius-md, 8px);
    color: #f1f5f9;
    cursor: pointer;
    transition: background 0.15s ease, border-color 0.15s ease, color 0.15s ease;
  }

  .veil-screen-btn:hover {
    background: var(--veil-brand, #7c3aed);
    color: #fff;
    border-color: var(--veil-brand, #7c3aed);
  }

  .veil-screen-pill-btn {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    height: 32px;
    padding: 0 11px;
    background: rgba(10, 12, 20, 0.88);
    border: 1px solid rgba(255, 255, 255, 0.14);
    border-radius: var(--radius-md, 8px);
    color: #f1f5f9;
    font-size: 12px;
    font-weight: 600;
    cursor: pointer;
    transition: background 0.15s ease, border-color 0.15s ease;
    white-space: nowrap;
  }

  .veil-screen-pill-btn:hover {
    background: rgba(255, 255, 255, 0.16);
    border-color: rgba(255, 255, 255, 0.28);
  }

  .veil-screen-grid-top {
    position: absolute;
    top: 8px;
    right: 8px;
    z-index: var(--z-base);
    display: flex;
    align-items: center;
    gap: 6px;
    opacity: 0;
    transition: opacity 0.15s ease;
  }

  .veil-screen-share:hover .veil-screen-grid-top,
  .veil-screen-share:focus-within .veil-screen-grid-top {
    opacity: 1;
  }

  .veil-screen-mini-audio {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 26px;
    height: 26px;
    border-radius: var(--radius-full, 9999px);
    background: rgba(8, 10, 16, 0.78);
    border: 1px solid rgba(255, 255, 255, 0.16);
    color: #fff;
    cursor: pointer;
  }

  .veil-screen-mini-audio:hover {
    background: var(--veil-brand, #7c3aed);
    border-color: var(--veil-brand, #7c3aed);
  }

  .veil-screen-focus-hint {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    padding: 4px 9px;
    border-radius: var(--radius-full, 9999px);
    background: rgba(8, 10, 16, 0.78);
    border: 1px solid rgba(255, 255, 255, 0.16);
    color: #fff;
    font-size: 11px;
    font-weight: 600;
    pointer-events: none;
  }

  .veil-screen-tile-meta {
    position: absolute;
    bottom: 0;
    left: 0;
    right: 0;
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 8px 10px 7px;
    background: linear-gradient(to top, rgba(0, 0, 0, 0.86) 0%, rgba(0, 0, 0, 0.35) 65%, transparent 100%);
    color: #fff;
    font-size: var(--text-xs, 12px);
    font-weight: 600;
    z-index: var(--z-base);
    pointer-events: none;
  }

  .veil-screen-share.compact .veil-screen-tile-meta {
    padding: 4px 6px;
    font-size: 10.5px;
    gap: 5px;
  }

  .veil-screen-tile-name {
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
    text-shadow: 0 1px 3px rgba(0, 0, 0, 0.85);
    min-width: 0;
  }

  .veil-screen-empty {
    flex: 1;
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: 8px;
    color: var(--veil-text-muted, #94a3b8);
    width: 100%;
    font-size: var(--text-xs, 12px);
  }

  .veil-screen-empty p {
    margin: 0;
  }

  .veil-screen-empty-icon {
    display: flex;
    align-items: center;
    justify-content: center;
    color: var(--veil-brand, #7c3aed);
  }

  .veil-screen-audio-badge {
    position: absolute;
    bottom: 8px;
    right: 8px;
    z-index: calc(var(--z-base) + 2);
    display: inline-flex;
    align-items: center;
    gap: 4px;
    height: 22px;
    padding: 0 7px;
    border-radius: 9999px;
    background: rgba(11, 13, 18, 0.84);
    border: 1px solid rgba(255, 255, 255, 0.14);
    color: #e2e8f0;
    font-size: 10.5px;
    font-weight: 600;
    font-variant-numeric: tabular-nums;
    cursor: pointer;
    backdrop-filter: blur(8px);
    transition: background-color 0.14s ease, border-color 0.14s ease, color 0.14s ease;
  }

  .veil-screen-audio-badge:hover {
    background: rgba(24, 28, 38, 0.96);
    border-color: rgba(255, 255, 255, 0.28);
  }

  .veil-screen-audio-badge.muted {
    background: rgba(242, 63, 66, 0.22);
    border-color: rgba(242, 63, 66, 0.45);
    color: #fca5a5;
  }

  .veil-screen-audio-badge.compact {
    bottom: 5px;
    right: 5px;
    height: 20px;
    padding: 0 5px;
    font-size: 10px;
  }

  .veil-screen-ctx-menu {
    position: fixed;
    width: 228px;
    padding: 8px;
    border-radius: 10px;
    background: #111318;
    border: 1px solid rgba(255, 255, 255, 0.1);
    box-shadow: 0 14px 36px rgba(0, 0, 0, 0.65);
    z-index: var(--z-popover);
    display: flex;
    flex-direction: column;
    gap: 4px;
    box-sizing: border-box;
    cursor: default;
  }

  .veil-ctx-vol-block {
    display: flex;
    flex-direction: column;
    gap: 6px;
    padding: 6px 8px 8px;
    border-radius: 6px;
    background: rgba(255, 255, 255, 0.04);
  }

  .veil-ctx-vol-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    font-size: 12px;
    font-weight: 600;
    color: #e2e8f0;
  }

  .veil-ctx-vol-val {
    font-family: var(--font-mono);
    font-size: 11px;
    color: #a5b4fc;
    font-variant-numeric: tabular-nums;
  }

  .veil-ctx-vol-slider {
    width: 100%;
    height: 4px;
    accent-color: var(--veil-brand, #7c3aed);
    cursor: pointer;
    margin: 0;
  }

  .veil-ctx-item {
    display: flex;
    align-items: center;
    gap: 8px;
    width: 100%;
    padding: 7px 9px;
    border: none;
    border-radius: 6px;
    background: transparent;
    color: #dbdee1;
    font-size: 12.5px;
    font-weight: 500;
    text-align: left;
    cursor: pointer;
    transition: background-color 0.12s ease, color 0.12s ease;
  }

  .veil-ctx-item:hover {
    background: rgba(124, 58, 237, 0.24);
    color: #ffffff;
  }

  .veil-ctx-item.danger:hover {
    background: rgba(242, 63, 66, 0.2);
    color: #fca5a5;
  }

  .veil-ctx-sep {
    height: 1px;
    margin: 2px 4px;
    background: rgba(255, 255, 255, 0.08);
  }
</style>
