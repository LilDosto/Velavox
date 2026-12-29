<script module lang="ts">
  const profileGradientCache = new Map<string, string | null>();
</script>

<script lang="ts">
  import { onMount, onDestroy, untrack } from 'svelte';
  import { listen } from '@tauri-apps/api/event';
  import { ParticipantEvent, RoomEvent, Track } from 'livekit-client';
  import type {
    Participant,
    RemoteTrackPublication,
    Room,
    Track as TrackType,
    TrackPublication,
  } from 'livekit-client';
  import { mediaStore } from '$lib/stores/media';
  import { mediaSpeakingStore, isRemoteSpeaking } from '$lib/stores/mediaLiveState';
  import { getCachedMembers, setCachedMembers, memberCacheVersion } from '$lib/stores/memberListCache';
  import {
    applyVideoPlayoutDelayHint,
    createSubscriberHysteresisState,
    resolveSubscriberVideoQuality,
    stepSubscriberVideoQuality,
    VIDEO_PLAYOUT_DELAY_HINT_SEC,
  } from '$lib/utils/mediaAdaptation';
  import { completeTrackAttach, scheduleTrackDetach } from '$lib/utils/videoTrackHandoff';
  import { authStore } from '$lib/stores/auth';
  import { uiStore } from '$lib/stores/ui';
  import { toastStore } from '$lib/stores/notifications';
  import { settingsApi, memberApi, socialApi } from '$lib/api/tauri';
  import Avatar from '../ui/Avatar.svelte';
  import Icon from '../ui/Icon.svelte';
  import ContextMenu, { type ContextMenuItem } from '../ui/ContextMenu.svelte';
  import { copyText } from '$lib/utils/clipboard';
  import { getProfileGradient } from '$lib/constants/profileGradients';

  let {
    participant,
    isLocal = false,
    room = null,
    compact = false,
    focused = false,
    onSelect,
    onDoubleClick,
  }: {
    participant: Participant;
    isLocal?: boolean;
    room?: Room | null;
    compact?: boolean;
    focused?: boolean;
    onSelect?: () => void;
    onDoubleClick?: () => void;
  } = $props();

  const auth = $derived($authStore);
  const media = $derived($mediaStore);

  let videoEl = $state<HTMLVideoElement | null>(null);
  let menuOpen = $state(false);
  let menuX = $state(0);
  let menuY = $state(0);
  let menuItems = $state<ContextMenuItem[]>([]);
  let memberAvatars = $state<Record<string, string | null>>({});
  let memberAvatarsByName = $state<Record<string, string | null>>({});
  let memberGradients = $state<Record<string, string | null>>({});
  let memberGradientsByName = $state<Record<string, string | null>>({});
  let remoteProfileGradient = $state<string | null>(null);
  const remoteUid = $derived(isLocal ? '' : (participant?.identity ?? '').replace(/^bot-/, ''));
  let loadedGradientUid = '';
  let volumePopOpen = $state(false);
  let userVolume = $state(100);
  let isMirrored = $state(true);
  let remoteVideoActive = $state(false);
  let remoteMicActive = $state(true);
  let remoteSpeaking = $state(false);

  // Track currently attached to `videoEl` (non-reactive refs: mutating them must
  // never re-trigger the sync effect and cause attach/detach churn).
  let attachedTrack: TrackType | null = null;
  let attachedNode: HTMLVideoElement | null = null;
  let attachedKey: string | null = null;
  let loggedPubSid: string | null = null;
  let subscribeRequestedSid: string | null = null;
  let subscribeRetry: { sid: string; timer: ReturnType<typeof setTimeout> } | null = null;
  let camHysteresisState = createSubscriberHysteresisState();
  let camUpgradeTimer: ReturnType<typeof setTimeout> | null = null;
  let lastCamAppliedQuality: number | null = null;
  let qualityPubSid: string | null = null;
  let prevFocused = false;
  let prevCompact = false;
  let isPortraitVideo = $state(false);

  function clearCamUpgradeTimer() {
    if (camUpgradeTimer) {
      clearTimeout(camUpgradeTimer);
      camUpgradeTimer = null;
    }
  }

  function clearSubscribeRetry() {
    if (subscribeRetry) {
      clearTimeout(subscribeRetry.timer);
      subscribeRetry = null;
    }
  }

  let clickTimer: ReturnType<typeof setTimeout> | null = null;

  function clearClickTimer() {
    if (clickTimer) {
      clearTimeout(clickTimer);
      clickTimer = null;
    }
  }

  $effect(() => {
    if (!isLocal && participant?.sid) {
      const savedVol = mediaStore.getParticipantVolume(participant.sid);
      userVolume = Math.round(savedVol * 100);
    }
  });

  onMount(() => {
    const refreshMirror = () => {
      settingsApi.get().then((s) => {
        if (s.mirrorCamera !== undefined) {
          isMirrored = s.mirrorCamera;
        }
      }).catch(() => {});
    };
    refreshMirror();
    window.addEventListener('veilanon:settings-updated', refreshMirror);
    return () => {
      window.removeEventListener('veilanon:settings-updated', refreshMirror);
    };
  });

  onDestroy(() => {
    clearClickTimer();
    clearSubscribeRetry();
    clearCamUpgradeTimer();
    if (attachedTrack && attachedNode) {
      scheduleTrackDetach(attachedTrack, attachedNode);
    }
    attachedTrack = null;
    attachedNode = null;
  });

  // Driven by the real camera publication (see syncVideoAttachment), never by the
  // store flag alone: a failed publish must not paint an empty black box.
  const isVideoOn = $derived(isLocal ? (media.isCameraOn && remoteVideoActive) : remoteVideoActive);
  const isMicOn = $derived(isLocal ? !media.isMuted : remoteMicActive);
  const isSpeaking = $derived(
    isLocal
      ? (!media.isMuted && $mediaSpeakingStore.local)
      : ((remoteSpeaking || isRemoteSpeaking($mediaSpeakingStore, participant.sid, participant.identity, participant.name)) && remoteMicActive)
  );

  const participantName = $derived(
    isLocal
      ? (auth.identity?.displayName || auth.identity?.username || 'Sen')
      : (participant.name ?? participant.identity)
  );

  $effect(() => {
    void $memberCacheVersion;
    if (isLocal) return;
    const spaceId = $uiStore.activeSpaceId;
    if (!spaceId) {
      memberAvatars = {};
      memberAvatarsByName = {};
      memberGradients = {};
      memberGradientsByName = {};
      return;
    }
    const applyRows = (rows: Awaited<ReturnType<typeof memberApi.list>>) => {
      const map: Record<string, string | null> = {};
      const byName: Record<string, string | null> = {};
      const gradMap: Record<string, string | null> = {};
      const gradByName: Record<string, string | null> = {};
      for (const m of rows) {
        map[m.userId] = m.avatarHash ?? null;
        gradMap[m.userId] = m.profileGradient ?? null;
        if (m.username) {
          const k = m.username.toLowerCase();
          byName[k] = m.avatarHash ?? null;
          gradByName[k] = m.profileGradient ?? null;
        }
        if (m.displayName) {
          const k = m.displayName.toLowerCase();
          byName[k] = m.avatarHash ?? null;
          gradByName[k] = m.profileGradient ?? null;
        }
      }
      memberAvatars = map;
      memberAvatarsByName = byName;
      memberGradients = gradMap;
      memberGradientsByName = gradByName;
    };
    const cached = getCachedMembers(spaceId);
    if (cached) {
      applyRows(cached);
      return;
    }
    let cancelled = false;
    untrack(() => {
      void memberApi.list(spaceId).then((rows) => {
        if (cancelled) return;
        setCachedMembers(spaceId, rows);
        applyRows(rows);
      }).catch(() => {});
    });
    return () => { cancelled = true; };
  });

  $effect(() => {
    const uid = remoteUid;
    if (isLocal || !uid) {
      untrack(() => {
        loadedGradientUid = '';
        if (remoteProfileGradient !== null) remoteProfileGradient = null;
      });
      return;
    }

    let cancelled = false;
    let unlistenUser: (() => void) | null = null;

    untrack(() => {
      const uidChanged = uid !== loadedGradientUid;
      loadedGradientUid = uid;

      if (profileGradientCache.has(uid)) {
        const cached = profileGradientCache.get(uid) ?? null;
        if (remoteProfileGradient !== cached) remoteProfileGradient = cached;
      } else {
        if (uidChanged) {
          remoteProfileGradient = null;
        }
        void socialApi.getUserProfile(uid).then((prof) => {
          if (!cancelled && prof) {
            const grad = prof.profileGradient ?? null;
            profileGradientCache.set(uid, grad);
            remoteProfileGradient = grad;
          }
        }).catch(() => {});
      }

      void listen<{ id?: string; userId?: string; user_id?: string; profile_gradient?: string | null }>('user:updated', (e) => {
        const evId = e.payload?.id ?? e.payload?.userId ?? e.payload?.user_id;
        if (cancelled || evId !== uid) return;
        if (e.payload?.profile_gradient !== undefined) {
          const grad = e.payload.profile_gradient ?? null;
          profileGradientCache.set(uid, grad);
          remoteProfileGradient = grad;
        } else {
          void socialApi.getUserProfile(uid).then((prof) => {
            if (!cancelled && prof) {
              const grad = prof.profileGradient ?? null;
              profileGradientCache.set(uid, grad);
              remoteProfileGradient = grad;
            }
          }).catch(() => {});
        }
      }).then((fn) => {
        if (cancelled) fn();
        else unlistenUser = fn;
      }).catch(() => {});
    });

    return () => {
      cancelled = true;
      unlistenUser?.();
    };
  });

  const avatarHash = $derived.by(() => {
    if (isLocal) return auth.identity?.avatarHash ?? null;
    try {
      if (participant.metadata) {
        const meta = JSON.parse(participant.metadata);
        return meta.avatarHash || meta.avatar_hash || null;
      }
    } catch { /* ignored */ }
    return memberAvatars[participant.identity]
      ?? memberAvatars[participant.identity.replace(/^bot-/, '')]
      ?? memberAvatarsByName[(participant.name ?? '').toLowerCase()]
      ?? null;
  });

  const avatarSize = $derived(compact ? 'md' : '2xl');

  const tileProfileGradient = $derived.by(() => {
    if (isLocal) {
      return getProfileGradient(auth.identity?.profileGradient ?? null);
    }
    let gradId: string | null | undefined =
      remoteProfileGradient
      ?? memberGradients[participant.identity]
      ?? memberGradients[participant.identity.replace(/^bot-/, '')]
      ?? memberGradientsByName[(participant.name ?? '').toLowerCase()]
      ?? null;
    if (!gradId && participant?.metadata) {
      try {
        const meta = JSON.parse(participant.metadata) as Record<string, unknown>;
        const raw = meta.profileGradient ?? meta.profile_gradient ?? meta.profileGradientId ?? meta.gradientId;
        if (typeof raw === 'string') gradId = raw;
      } catch { /* ignored */ }
    }
    return getProfileGradient(gradId);
  });

  const tileBackgroundStyle = $derived.by(() => {
    if (isVideoOn) return undefined;
    if (tileProfileGradient) return `background: ${tileProfileGradient.gradient};`;
    return 'background: #131720;';
  });

  function cameraPublication(p: Participant, currentRoom: Room | null): TrackPublication | undefined {
    const target = (isLocal ? (currentRoom?.localParticipant ?? p) : p) as
      | (Participant & { getTrackPublication?: (s: Track.Source) => unknown })
      | null;
    if (!target || typeof target.getTrackPublication !== 'function') return undefined;
    return target.getTrackPublication(Track.Source.Camera) as TrackPublication | undefined;
  }

  function detachCurrent(node: HTMLVideoElement | null) {
    if (attachedTrack && node) {
      try { attachedTrack.detach(node); } catch { /* best effort */ }
    }
    if (node) {
      node.srcObject = null;
    }
    attachedTrack = null;
    attachedNode = null;
    attachedKey = null;
  }

  function syncVideoAttachment(node: HTMLVideoElement | null, currentRoom: Room | null, p: Participant) {
    if (!node || !p) return;

    // Audio state is independent of the camera publication. Compute it BEFORE the
    // camera lookup so a participant without a camera publication still gets the
    // mute icon and speaking ring (they used to be skipped by the early return).
    remoteMicActive = p.isMicrophoneEnabled;
    remoteSpeaking = p.isSpeaking;

    const pub = cameraPublication(p, currentRoom);
    if (!pub) {
      remoteVideoActive = false;
      subscribeRequestedSid = null;
      qualityPubSid = null;
      lastCamAppliedQuality = null;
      camHysteresisState = createSubscriberHysteresisState();
      clearCamUpgradeTimer();
      clearSubscribeRetry();
      if (attachedTrack) detachCurrent(node);
      return;
    }

    syncSubscriberQuality(pub);

    // A tile mounted before the publisher's camera appeared never gets a
    // TrackSubscribed event for it: request the subscription ourselves, once per
    // SID, and retry with bounded backoff in case E2EE / ICE negotiation is still running.
    if (!isLocal && !pub.isSubscribed && !pub.isMuted && pub.trackSid !== subscribeRequestedSid) {
      subscribeRequestedSid = pub.trackSid;
      (pub as unknown as { setSubscribed?: (v: boolean) => void }).setSubscribed?.(true);
      console.debug('[camera] remote publication', pub.trackSid, p.identity, 'subscription requested');
      clearSubscribeRetry();
      const retryPub = pub;
      const retryDelays = [1500, 3000, 5000];
      const scheduleRetry = (attempt: number) => {
        if (attempt >= retryDelays.length) return;
        subscribeRetry = {
          sid: retryPub.trackSid,
          timer: setTimeout(() => {
            subscribeRetry = null;
            if (!retryPub.isSubscribed && !retryPub.isMuted) {
              (retryPub as unknown as { setSubscribed?: (v: boolean) => void }).setSubscribed?.(true);
              console.debug('[camera] remote publication', retryPub.trackSid, `subscription retry #${attempt + 1}`);
              scheduleRetry(attempt + 1);
            }
          }, retryDelays[attempt]),
        };
      };
      scheduleRetry(0);
    }

    const track = (pub.track ?? (pub as unknown as { videoTrack?: TrackType })?.videoTrack) as
      | TrackType
      | undefined;

    if (loggedPubSid !== pub.trackSid) {
      loggedPubSid = pub.trackSid;
      console.debug(
        '[camera] remote publication',
        pub.trackSid,
        isLocal ? 'local' : p.identity,
        'track:', Boolean(track),
        'subscribed:', pub.isSubscribed,
        'muted:', pub.isMuted,
      );
    }

    const msTrack = track?.mediaStreamTrack;
    const isTrackLive = Boolean(
      track && track.kind === Track.Kind.Video && (!msTrack || msTrack.readyState !== 'ended'),
    );

    // Show the video layer only when the publication is unmuted AND backed by a live track.
    // The <video> element uses opacity (not display:none) so adaptiveStream keeps measuring it.
    remoteVideoActive = Boolean(!pub.isMuted && isTrackLive);

    if (!isTrackLive || !track || pub.isMuted) {
      if (pub.isMuted) {
        subscribeRequestedSid = null;
        clearSubscribeRetry();
      }
      if (attachedTrack) detachCurrent(node);
      return;
    }

    // Key attachment on BOTH publication track SID and underlying mediaStreamTrack.id
    // so LocalTrack.restart() / device switches always re-attach and call play().
    const sid = track.sid ?? msTrack?.id ?? null;
    const mediaTrackId = msTrack?.id ?? '';
    const trackKey = `${track.sid ?? ''}:${mediaTrackId}`;
    if (attachedTrack !== track || attachedNode !== node || attachedKey !== trackKey) {
      if (attachedTrack && attachedNode) {
        try { attachedTrack.detach(attachedNode); } catch { /* best effort */ }
      }
      attachedTrack = track;
      attachedNode = node;
      attachedKey = trackKey;
      try {
        track.attach(node);
        completeTrackAttach(track, node);
      } catch {
        if (msTrack) {
          node.srcObject = new MediaStream([msTrack]);
        }
      }
      if (!isLocal) {
        applyVideoPlayoutDelayHint(track, VIDEO_PLAYOUT_DELAY_HINT_SEC);
      }
      console.debug('[camera] attach', sid, isLocal ? 'local' : p.identity);
    }

    // Camera <video> carries no audio (remote audio plays via dedicated <audio> elements).
    // Always keep it muted so WebView2 autoplay never rejects or stalls the first frame.
    node.muted = true;
    node.autoplay = true;
    node.playsInline = true;
    if (node.paused) {
      void node.play().catch(() => {});
    }
  }

  function syncSubscriberQuality(pub: TrackPublication | undefined) {
    if (!pub) {
      qualityPubSid = null;
      lastCamAppliedQuality = null;
      camHysteresisState = createSubscriberHysteresisState();
      clearCamUpgradeTimer();
      return;
    }
    if (isLocal) return;
    if (pub.trackSid !== qualityPubSid) {
      qualityPubSid = pub.trackSid;
      lastCamAppliedQuality = null;
      camHysteresisState = createSubscriberHysteresisState();
      clearCamUpgradeTimer();
    }
    if (!pub.isSubscribed || pub.isMuted) return;
    const remotePub = pub as RemoteTrackPublication;
    const desired = resolveSubscriberVideoQuality({
      focused,
      compact,
      isPiP: false,
      viewerDataSaver: media.viewerDataSaver,
      connectionQuality: media.connectionQuality,
      isScreenShare: false,
    });
    const layoutExpanded =
      (focused && !prevFocused) || (!compact && prevCompact);
    prevFocused = focused;
    prevCompact = compact;
    const stepped = stepSubscriberVideoQuality(
      camHysteresisState,
      desired,
      media.connectionQuality,
      Date.now(),
      undefined,
      { bypassDwell: layoutExpanded },
    );
    camHysteresisState = stepped.state;
    clearCamUpgradeTimer();
    if (stepped.pendingUpgradeMs !== null) {
      const targetPub = pub;
      camUpgradeTimer = setTimeout(() => {
        camUpgradeTimer = null;
        syncSubscriberQuality(targetPub);
      }, stepped.pendingUpgradeMs + 50);
    }
    if (lastCamAppliedQuality !== stepped.quality && typeof remotePub.setVideoQuality === 'function') {
      lastCamAppliedQuality = stepped.quality;
      try {
        remotePub.setVideoQuality(stepped.quality);
      } catch { /* best effort */ }
    }
  }

  $effect(() => {
    void remoteVideoActive;
    void focused;
    void compact;
    void media.viewerDataSaver;
    void media.connectionQuality;
    if (isLocal) return;
    syncSubscriberQuality(cameraPublication(participant, room));
  });

  // Event-driven reactive sync — zero setInterval polling!
  $effect(() => {
    const node = videoEl;
    const currentRoom = room;
    const p = participant;
    // React to the store's camera flag (local preview); participant track/speaking
    // updates arrive directly via ParticipantEvent/RoomEvent listeners below.
    void media.isCameraOn;

    if (!node) return;

    const runSync = () => syncVideoAttachment(node, currentRoom, p);
    runSync();

    const pHasEvents = p && typeof p.on === 'function' && typeof p.off === 'function';
    if (pHasEvents) {
      p.on(ParticipantEvent.TrackPublished, runSync);
      p.on(ParticipantEvent.TrackUnpublished, runSync);
      p.on(ParticipantEvent.TrackSubscribed, runSync);
      p.on(ParticipantEvent.TrackUnsubscribed, runSync);
      p.on(ParticipantEvent.TrackMuted, runSync);
      p.on(ParticipantEvent.TrackUnmuted, runSync);
      p.on(ParticipantEvent.LocalTrackPublished, runSync);
      p.on(ParticipantEvent.LocalTrackUnpublished, runSync);
      p.on(ParticipantEvent.IsSpeakingChanged, runSync);
    }

    const rHasEvents = currentRoom && typeof currentRoom.on === 'function' && typeof currentRoom.off === 'function';
    if (rHasEvents) {
      currentRoom.on(RoomEvent.TrackPublished, runSync);
      currentRoom.on(RoomEvent.TrackUnpublished, runSync);
      currentRoom.on(RoomEvent.LocalTrackPublished, runSync);
      currentRoom.on(RoomEvent.LocalTrackUnpublished, runSync);
      currentRoom.on(RoomEvent.TrackSubscribed, runSync);
      currentRoom.on(RoomEvent.TrackUnsubscribed, runSync);
      currentRoom.on(RoomEvent.TrackMuted, runSync);
      currentRoom.on(RoomEvent.TrackUnmuted, runSync);
      currentRoom.on(RoomEvent.TrackStreamStateChanged, runSync);
    }

    return () => {
      if (pHasEvents) {
        p.off(ParticipantEvent.TrackPublished, runSync);
        p.off(ParticipantEvent.TrackUnpublished, runSync);
        p.off(ParticipantEvent.TrackSubscribed, runSync);
        p.off(ParticipantEvent.TrackUnsubscribed, runSync);
        p.off(ParticipantEvent.TrackMuted, runSync);
        p.off(ParticipantEvent.TrackUnmuted, runSync);
        p.off(ParticipantEvent.LocalTrackPublished, runSync);
        p.off(ParticipantEvent.LocalTrackUnpublished, runSync);
        p.off(ParticipantEvent.IsSpeakingChanged, runSync);
      }
      if (rHasEvents) {
        currentRoom.off(RoomEvent.TrackPublished, runSync);
        currentRoom.off(RoomEvent.TrackUnpublished, runSync);
        currentRoom.off(RoomEvent.LocalTrackPublished, runSync);
        currentRoom.off(RoomEvent.LocalTrackUnpublished, runSync);
        currentRoom.off(RoomEvent.TrackSubscribed, runSync);
        currentRoom.off(RoomEvent.TrackUnsubscribed, runSync);
        currentRoom.off(RoomEvent.TrackMuted, runSync);
        currentRoom.off(RoomEvent.TrackUnmuted, runSync);
        currentRoom.off(RoomEvent.TrackStreamStateChanged, runSync);
      }
    };
  });

  function isInteractiveTarget(target: EventTarget | null): boolean {
    const el = target as HTMLElement | null;
    if (!el) return false;
    return !!el.closest('button, input, a, .veil-tile-label, .veil-vol-pop, .veil-vol-pop-backdrop');
  }

  function openParticipantProfile(event: MouseEvent): void {
    event.stopPropagation();
    const rawId = participant.identity ?? '';
    const isBotUser = rawId.startsWith('bot-');
    uiStore.openModal('user-profile', {
      userId: rawId.replace(/^bot-/, ''),
      username: participant.name ?? rawId,
      displayName: participant.name ?? rawId,
      avatarHash,
      profileGradient: remoteProfileGradient,
      onlineStatus: 'online',
      isBot: isBotUser,
    });
  }

  function handleTileClick(e: MouseEvent) {
    if (!onSelect || isInteractiveTarget(e.target)) return;
    if (onDoubleClick) {
      clearClickTimer();
      clickTimer = setTimeout(() => {
        clickTimer = null;
        onSelect();
      }, 210);
    } else {
      onSelect();
    }
  }

  function handleTileDblClick(e: MouseEvent) {
    if (!onDoubleClick || isInteractiveTarget(e.target)) return;
    clearClickTimer();
    onDoubleClick();
  }

  function handleTileKeydown(e: KeyboardEvent) {
    if (!onSelect || isInteractiveTarget(e.target)) return;
    if (e.key === 'Enter' || e.key === ' ') {
      e.preventDefault();
      onSelect();
    }
  }

  async function toggleMirror() {
    const next = !isMirrored;
    isMirrored = next;
    try {
      await settingsApi.update({ mirrorCamera: next });
    } catch { /* best effort */ }
  }

  function applyVolume(vol: number) {
    userVolume = vol;
    if (!isLocal) {
      mediaStore.setParticipantVolume(participant.sid, vol / 100);
    }
  }

  function openContextMenu(e: MouseEvent) {
    e.preventDefault();
    e.stopPropagation();

    const focusMenuItems: ContextMenuItem[] = onSelect
      ? [
          {
            label: focused ? 'Odaktan Çık' : 'Odağa Al',
            icon: focused ? 'minimize-2' : 'maximize-2',
            onClick: () => onSelect(),
          },
          { label: '', separator: true },
        ]
      : [];

    if (isLocal) {
      menuItems = [
        ...focusMenuItems,
        {
          label: media.isMuted ? 'Mikrofonu Aç' : 'Mikrofonu Kapat',
          icon: media.isMuted ? 'mic-off' : 'mic',
          onClick: () => void mediaStore.toggleMute(),
        },
        {
          label: media.isCameraOn ? 'Kamerayı Kapat' : 'Kamerayı Aç',
          icon: media.isCameraOn ? 'camera' : 'video-off',
          onClick: () => void mediaStore.toggleCamera(),
        },
        {
          label: isMirrored ? 'Kamera Aynalamayı Kapat' : 'Kamerayı Aynala',
          icon: 'camera',
          onClick: () => void toggleMirror(),
        },
        {
          label: media.isDeafened ? 'Kulaklığı Aç' : 'Kulaklığı Kapat',
          icon: 'volume',
          onClick: () => void mediaStore.toggleDeafen(),
        },
        { label: '', separator: true },
        {
          label: 'Kullanıcı Adını Kopyala',
          icon: 'copy',
          onClick: async () => {
            await copyText(`@${auth.identity?.username || participantName}`);
            toastStore.success('Kullanıcı adı kopyalandı.');
          },
        },
        {
          label: 'Ses & Görüntü Ayarları',
          icon: 'settings',
          onClick: () => uiStore.openModal('settings'),
        },
      ];
    } else {
      menuItems = [
        ...focusMenuItems,
        {
          label: 'Kullanıcı Sesi',
          icon: 'volume',
          isSlider: true,
          sliderValue: userVolume,
          sliderMin: 0,
          sliderMax: 200,
          onSliderChange: (val: number) => {
            applyVolume(val);
          },
        },
        {
          label: userVolume === 0 ? 'Sesi Aç' : 'Kullanıcıyı Sustur',
          icon: userVolume === 0 ? 'volume' : 'volume-x',
          onClick: () => applyVolume(userVolume === 0 ? 100 : 0),
        },
        { label: '', separator: true },
        {
          label: 'Profili Gör',
          icon: 'user',
          onClick: () => {
            uiStore.openModal('user-profile', {
              userId: participant.identity,
              username: participant.name ?? participant.identity,
              displayName: participant.name ?? participant.identity,
              avatarHash,
            });
          },
        },
        {
          label: 'Kullanıcı Adını Kopyala',
          icon: 'copy',
          onClick: async () => {
            await copyText(`@${participant.name ?? participant.identity}`);
            toastStore.success('Kullanıcı adı kopyalandı.');
          },
        },
        {
          label: 'Kullanıcı ID\'sini Kopyala',
          icon: 'copy',
          onClick: async () => {
            await copyText(participant.identity);
            toastStore.success('Kullanıcı ID\'si kopyalandı.');
          },
        },
      ];
    }
    menuX = e.clientX;
    menuY = e.clientY;
    menuOpen = true;
  }
</script>

<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
<div
  class="veil-participant-tile"
  class:speaking={isSpeaking}
  class:video-on={isVideoOn}
  class:compact
  class:focused
  class:light-bg={!isVideoOn && tileProfileGradient?.tone === 'light'}
  class:clickable={!!onSelect}
  style={tileBackgroundStyle}
  onclick={handleTileClick}
  ondblclick={handleTileDblClick}
  onkeydown={handleTileKeydown}
  oncontextmenu={openContextMenu}
  role={onSelect ? 'button' : 'region'}
  tabindex={onSelect ? 0 : undefined}
  aria-label={focused ? `${participantName} (odakta — çıkmak için tıkla, tam ekran için çift tıkla)` : `${participantName}${onSelect ? ' — odaklamak için tıkla' : ''}`}
>
  <video
    class="veil-tile-video"
    class:mirrored={isLocal && isMirrored}
    class:contain={focused || isPortraitVideo}
    bind:this={videoEl}
    muted
    autoplay
    playsinline
    aria-hidden="true"
    onloadedmetadata={() => {
      if (videoEl) {
        isPortraitVideo = videoEl.videoWidth > 0 && videoEl.videoHeight > videoEl.videoWidth;
        if (videoEl.paused && isVideoOn) void videoEl.play().catch(() => {});
      }
    }}
    onresize={() => {
      if (videoEl) {
        isPortraitVideo = videoEl.videoWidth > 0 && videoEl.videoHeight > videoEl.videoWidth;
      }
    }}
    oncanplay={() => {
      if (videoEl?.paused && isVideoOn) void videoEl.play().catch(() => {});
    }}
  ></video>

  <div class="veil-tile-fallback" aria-hidden="true">
    <div class="veil-tile-avatar-wrap" class:speaking={isSpeaking} class:focused-avatar={focused}>
      <button type="button" class="veil-tile-avatar-hit" onclick={openParticipantProfile} title="Profili gör">
        <Avatar
          name={participantName}
          size={avatarSize}
          hash={avatarHash}
        />
      </button>
    </div>
  </div>

  <div class="veil-tile-meta">
    <span class="veil-tile-name">
      {#if isSpeaking}
        <span class="veil-tile-speaking-dot" title="Konuşuyor" aria-label="Konuşuyor"></span>
      {/if}
      <span class="veil-tile-label" role="button" tabindex="0" onclick={openParticipantProfile} onkeydown={(e) => { if (e.key === 'Enter') openParticipantProfile(e as any); }}>{participantName}</span>
      {#if !isMicOn}
        <span class="veil-tile-muted" title="Sesi kapalı" aria-label="Sesi kapalı">
          <Icon name="mic-off" size={12} />
        </span>
      {/if}
      {#if isLocal && media.isDeafened}
        <span class="veil-tile-muted" title="Kulaklık kapalı" aria-label="Kulaklık kapalı">
          <Icon name="volume-x" size={12} />
        </span>
      {/if}
      {#if !isLocal && userVolume !== 100}
        <span class="veil-tile-vol-badge">%{userVolume}</span>
      {/if}
    </span>
  </div>

  <button
    type="button"
    class="veil-tile-more-btn"
    title="Katılımcı seçenekleri"
    aria-label="{participantName} seçenekleri"
    onclick={(e) => {
      e.stopPropagation();
      openContextMenu(e);
    }}
  >
    <svg width="15" height="15" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true">
      <circle cx="5" cy="12" r="2" />
      <circle cx="12" cy="12" r="2" />
      <circle cx="19" cy="12" r="2" />
    </svg>
  </button>

  {#if volumePopOpen}
    <div class="veil-vol-pop-backdrop" onclick={() => (volumePopOpen = false)} aria-hidden="true"></div>
    <div class="veil-vol-pop" role="dialog" aria-label="Ses seviyesi ayarı">
      <div class="veil-vol-pop-title">{participantName} Ses Seviyesi</div>
      <div class="veil-vol-pop-row">
        <input
          type="range"
          min="0"
          max="200"
          value={userVolume}
          oninput={(e) => applyVolume(Number((e.target as HTMLInputElement).value))}
          class="veil-slider"
        />
        <span class="veil-vol-pop-val">%{userVolume}</span>
      </div>
      <button type="button" class="btn btn-primary btn-sm" onclick={() => (volumePopOpen = false)}>Tamam</button>
    </div>
  {/if}
</div>

<ContextMenu open={menuOpen} x={menuX} y={menuY} items={menuItems} onClose={() => (menuOpen = false)} />

<style>
  .veil-participant-tile {
    position: relative;
    border-radius: 12px;
    background: #131720;
    overflow: hidden;
    contain: paint;
    border: 2px solid rgba(255, 255, 255, 0.08);
    transition: border-color 0.15s ease;
    width: 100%;
    height: 100%;
    max-width: 100%;
    max-height: 100%;
    min-width: 0;
    min-height: 0;
    display: flex;
    align-items: center;
    justify-content: center;
    box-shadow: none;
    box-sizing: border-box;
    user-select: none;
  }

  .veil-participant-tile.light-bg {
    border-color: rgba(15, 23, 42, 0.16);
  }

  .veil-participant-tile.clickable {
    cursor: pointer;
  }

  .veil-participant-tile.clickable:not(.focused):hover {
    border-color: #343d4e;
  }

  .veil-participant-tile.clickable:focus-visible {
    outline: 2px solid #10b981;
    outline-offset: 2px;
  }

  .veil-participant-tile.speaking {
    border-color: #10b981;
    box-shadow: inset 0 0 0 1px rgba(16, 185, 129, 0.45);
  }

  .veil-participant-tile.video-on {
    background: #000000;
  }

  .veil-tile-video {
    position: absolute;
    inset: 0;
    width: 100%;
    height: 100%;
    object-fit: cover;
    opacity: 0;
    pointer-events: none;
    background: #000;
    z-index: 0;
  }

  .veil-tile-video.contain {
    object-fit: contain;
  }

  .veil-tile-video.mirrored {
    transform: scaleX(-1);
  }

  .veil-participant-tile.video-on .veil-tile-video {
    opacity: 1;
    pointer-events: auto;
  }
  .veil-participant-tile.video-on .veil-tile-fallback { display: none; }

  .veil-tile-fallback {
    position: relative;
    z-index: 1;
    display: flex;
    align-items: center;
    justify-content: center;
    width: 100%;
    height: 100%;
    background: transparent;
  }

  .veil-tile-avatar-wrap {
    display: flex;
    align-items: center;
    justify-content: center;
    border-radius: 50%;
    border: 2px solid transparent;
    transition: border-color 0.15s ease, box-shadow 0.15s ease;
  }

  .veil-tile-avatar-wrap.speaking {
    border-color: #10b981;
    box-shadow: 0 0 0 2px rgba(16, 185, 129, 0.35);
  }

  .veil-tile-avatar-wrap.focused-avatar {
    transform: scale(1.2);
  }

  .veil-tile-avatar-wrap :global(.veil-avatar-fallback) {
    background: #1e2430;
    color: #e5e7eb;
    border: 1px solid #2a3242;
    font-weight: 600;
  }

  .veil-tile-meta {
    position: absolute;
    bottom: 10px;
    left: 10px;
    right: auto;
    max-width: calc(100% - 56px);
    padding: 3px 9px;
    background: rgba(9, 11, 14, 0.88);
    border: 1px solid rgba(255, 255, 255, 0.14);
    border-radius: 6px;
    font-size: 12px;
    color: #f8fafc;
    z-index: var(--z-sidebar);
    pointer-events: none;
  }

  .veil-tile-more-btn {
    position: absolute;
    bottom: 10px;
    right: 10px;
    width: 28px;
    height: 28px;
    border: 1px solid rgba(255, 255, 255, 0.12);
    border-radius: 6px;
    background: rgba(9, 11, 14, 0.84);
    color: #e5e7eb;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    cursor: pointer;
    opacity: 0;
    z-index: var(--z-sidebar);
    transition: opacity 0.14s ease, background-color 0.14s ease;
  }
  .veil-participant-tile:hover .veil-tile-more-btn,
  .veil-participant-tile:focus-within .veil-tile-more-btn {
    opacity: 1;
  }
  .veil-tile-more-btn:hover {
    background: rgba(0, 0, 0, 0.8);
    color: #ffffff;
  }

  .veil-tile-avatar-hit {
    display: inline-flex; padding: 0; border: 0; background: transparent; cursor: pointer;
  }
  .veil-tile-label { cursor: pointer; pointer-events: auto; }
  .veil-tile-name {
    display: flex;
    align-items: center;
    gap: 6px;
    font-weight: 500;
    min-width: 0;
  }

  .veil-tile-label {
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
    min-width: 0;
  }

  .veil-tile-speaking-dot {
    width: 6px;
    height: 6px;
    border-radius: 50%;
    background: #10b981;
    flex-shrink: 0;
  }

  .veil-tile-muted {
    color: #f87171;
    display: inline-flex;
    align-items: center;
    flex-shrink: 0;
  }

  .veil-tile-vol-badge {
    font-size: 10px;
    background: #1a1f28;
    border: 1px solid #2a313e;
    padding: 1px 5px;
    border-radius: 4px;
    color: #9ca3af;
    font-weight: 600;
    flex-shrink: 0;
  }

  .veil-vol-pop {
    position: absolute;
    top: 50%;
    left: 50%;
    transform: translate(-50%, -50%);
    z-index: var(--z-popover);
    background: var(--veil-bg-surface, #1e2230);
    border: 1px solid var(--veil-border, rgba(255, 255, 255, 0.12));
    border-radius: var(--radius-lg, 10px);
    padding: var(--space-3, 12px);
    box-shadow: var(--shadow-2xl, 0 20px 40px rgba(0, 0, 0, 0.6));
    display: flex;
    flex-direction: column;
    gap: var(--space-2, 8px);
    width: 200px;
  }

  .veil-vol-pop-title {
    font-size: var(--text-xs, 12px);
    font-weight: 700;
    color: var(--veil-text-primary, #f1f5f9);
  }

  .veil-vol-pop-row {
    display: flex;
    align-items: center;
    gap: var(--space-2, 8px);
    font-size: var(--text-xs, 12px);
    color: var(--veil-text-secondary, #94a3b8);
  }

  .veil-vol-pop-backdrop {
    position: fixed;
    inset: 0;
    z-index: var(--z-popover);
  }

  .veil-vol-pop-val {
    font-variant-numeric: tabular-nums;
    font-weight: 600;
  }

  .veil-participant-tile.compact {
    border-radius: 10px;
  }

  .veil-participant-tile.compact .veil-tile-meta {
    bottom: 6px;
    left: 6px;
    max-width: calc(100% - 12px);
    padding: 3px 7px;
    font-size: 11px;
  }
</style>

