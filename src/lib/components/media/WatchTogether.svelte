<script lang="ts">
  import { onMount, onDestroy, tick } from 'svelte';
  import { invoke } from '@tauri-apps/api/core';
  import Icon from '$lib/components/ui/Icon.svelte';
  import { mediaStore } from '$lib/stores/media';
  import { authStore } from '$lib/stores/auth';
  import { get } from 'svelte/store';
  import { toastStore } from '$lib/stores/notifications';
  import { humanizeError } from '$lib/utils/humanizeError';
  import { copyText } from '$lib/utils/clipboard';
  import {
    watchTogetherStore,
    type WatchAction,
    type WatchTogetherPacket,
  } from '$lib/stores/watchTogether';
  import {
    YT_STATE,
    classifyYoutubeBridgeEvent,
    computeExpectedTime,
    createRemoteSyncGuard,
    evaluateDriftAction,
    interpolateLocalTime,
  } from '$lib/utils/watchTogetherSync';

  interface Props {
    onclose?: () => void;
  }
  let { onclose }: Props = $props();

  interface WatchMedia { streamUrl: string; audioUrl?: string | null; title: string; isLive: boolean; duration?: number; webpageUrl: string }
  interface WatchSync {
    type: 'WATCH_START' | 'WATCH_PLAY' | 'WATCH_PAUSE' | 'WATCH_SEEK' | 'WATCH_RATE' | 'WATCH_STOP' | 'WATCH_SYNC_STATE' | 'WATCH_SYNC_REQUEST' | 'yt_sync';
    sessionId?: string;
    url?: string;
    title?: string;
    isPlaying?: boolean;
    playing?: boolean;
    positionSec?: number;
    currentTime?: number;
    playbackRate?: number;
    updatedAtMs?: number;
    sentAt?: number;
    hostUserId?: string;
    senderUserId?: string;
    senderName?: string;
    videoId?: string;
  }

  const media = $derived($mediaStore);
  const auth = $derived($authStore);
  const watchState = $derived($watchTogetherStore);
  const inCall = $derived(media.isInCall);

  let urlInput = $state('');
  let sourceUrl = $state('');
  let streamUrl = $state('');
  let title = $state('');
  let isLive = $state(false);
  let loading = $state(false);
  let error = $state('');
  let videoEl = $state<HTMLVideoElement | null>(null);
  let audioEl: HTMLAudioElement | null = null;
  let dualAudioUrl: string | null = null;
  let youtubeId = $state<string | null>(null);
  let playerModeYoutube = $state(false);
  let ytFrame = $state<HTMLIFrameElement | null>(null);
  let ytPlaying = $state(false);
  let ytTime = $state(0);
  let ytReady = false;
  let ytAutoplayOnMount = $state(false);
  let ytBuffering = false;
  let videoBuffering = false;
  let ytReportedTime = 0;
  let ytReportedAtMs = 0;
  let ytCmdSeq = 0;
  let lastAutoSeekAtMs = 0;
  let forceNextAlign = false;
  let pendingYtSync: { packet: WatchSync | WatchTogetherPacket; mode: 'accept' | 'heartbeat_drift_only' } | null = null;
  const syncGuard = createRemoteSyncGuard();
  const YT_RE = /(?:youtube\.com\/(?:watch\?v=|shorts\/|embed\/|live\/)|youtu\.be\/)([A-Za-z0-9_-]{11})/;
  let volume = $state(Number(localStorage.getItem('ldchat_watch_volume') ?? '0.8'));
  let rate = $state(1);
  let hostUserId = $state<string | null>(null);
  let sessionId = $state('');
  let actionNotice = $state('');
  let changeUrlOpen = $state(false);
  let openPopover = $state<'speed' | 'quality' | null>(null);
  let videoPlaying = $state(false);
  const isPlayingNow = $derived(playerModeYoutube ? ytPlaying : videoPlaying);

  type QualityPreset = 'auto' | '1080p' | '720p' | '480p' | '360p';
  const QUALITY_PRESETS: Array<{ value: QualityPreset; label: string; height: number | null; yt: string }> = [
    { value: 'auto', label: 'Otomatik', height: null, yt: 'default' },
    { value: '1080p', label: '1080p', height: 1080, yt: 'hd1080' },
    { value: '720p', label: '720p', height: 720, yt: 'hd720' },
    { value: '480p', label: '480p', height: 480, yt: 'large' },
    { value: '360p', label: '360p', height: 360, yt: 'medium' },
  ];
  const SPEED_OPTIONS = [0.5, 0.75, 1, 1.25, 1.5, 2] as const;

  function loadQualityPref(): QualityPreset {
    try {
      const saved = localStorage.getItem('ldchat_watch_quality');
      if (saved === '1080p' || saved === '720p' || saved === '480p' || saved === '360p' || saved === 'auto') {
        return saved;
      }
    } catch { /* */ }
    return 'auto';
  }

  let selectedQuality = $state<QualityPreset>(loadQualityPref());
  let hlsLevels = $state<Array<{ index: number; height: number; label: string }>>([]);
  let hlsLevelIndex = $state<number>(-1);
  let actionNoticeTimer: ReturnType<typeof setTimeout> | null = null;
  let hls: {
    destroy(): void;
    currentLevel: number;
    levels?: Array<{ height?: number }>;
  } | null = null;
  let lastPublishAt = 0;
  let lastLocalControlAt = 0;
  let activeOpenToken = 0;
  let watchDestroyed = false;
  let lastHandledPacketRef: WatchTogetherPacket | null = null;
  const hasActiveMedia = $derived(Boolean(streamUrl || (playerModeYoutube && youtubeId)));

  const activeQualityLabel = $derived.by(() => {
    if (hlsLevels.length > 0) {
      if (hlsLevelIndex === -1) return 'Oto';
      return hlsLevels.find((l) => l.index === hlsLevelIndex)?.label ?? 'Oto';
    }
    return selectedQuality === 'auto' ? 'Oto' : selectedQuality;
  });

  function qualityHeightFor(preset: QualityPreset): number | undefined {
    const found = QUALITY_PRESETS.find((q) => q.value === preset);
    return found?.height ?? undefined;
  }

  const syncStatus = $derived.by(() => {
    if (!media.isInCall) {
      return { kind: 'offline' as const, label: 'Ses kanalına katıl' };
    }
    if (media.connectionState === 'connecting' || media.connectionState === 'reconnecting') {
      return { kind: 'connecting' as const, label: 'Bağlanıyor...' };
    }
    return {
      kind: 'ready' as const,
      label: hasActiveMedia ? 'Senkronize' : 'Senkron Hazır',
    };
  });

  function formatWatchTime(sec: number): string {
    const s = Math.max(0, Math.floor(sec));
    const h = Math.floor(s / 3600);
    const m = Math.floor((s % 3600) / 60);
    const r = s % 60;
    const mm = String(m).padStart(2, '0');
    const ss = String(r).padStart(2, '0');
    return h > 0 ? `${h}:${mm}:${ss}` : `${mm}:${ss}`;
  }

  function showActionNotice(text: string): void {
    actionNotice = text;
    if (actionNoticeTimer) clearTimeout(actionNoticeTimer);
    actionNoticeTimer = setTimeout(() => {
      actionNotice = '';
      actionNoticeTimer = null;
    }, 3500);
  }

  function newSession(): string {
    return `watch-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 7)}`;
  }

  function youtubeIdFrom(value: string): string | null {
    const m = value.match(YT_RE);
    return m ? m[1] : (value.length === 11 && /^[A-Za-z0-9_-]{11}$/.test(value) ? value : null);
  }

  function postYt(message: Record<string, unknown>, includeCmdSeq = false): void {
    const extra = includeCmdSeq ? { cmdSeq: ++ytCmdSeq } : {};
    ytFrame?.contentWindow?.postMessage({ source: 'ld-chat', ...message, ...extra }, 'https://ttmadethat.shop');
  }

  function currentYtInterpolatedTime(nowMs = Date.now()): number {
    return interpolateLocalTime({
      reportedTime: ytReportedTime,
      reportedAtMs: ytReportedAtMs,
      playing: ytPlaying,
      buffering: ytBuffering,
      playbackRate: rate,
      nowMs,
    });
  }

  function alignToAuthoritativeStoreOnce(): void {
    const wt = get(watchTogetherStore);
    if (!wt.isOpen || !hasActiveMedia) return;
    const nowMs = Date.now();
    const target = computeExpectedTime({
      position: wt.currentTime,
      playing: wt.playing,
      playbackRate: wt.playbackRate,
      receivedAtMs: wt.receivedAt || nowMs,
      nowMs,
    });
    const localTime = playerModeYoutube ? currentYtInterpolatedTime(nowMs) : (videoEl?.currentTime ?? 0);
    const decision = evaluateDriftAction({
      localTime,
      targetTime: target,
      playing: wt.playing,
      baseRate: wt.playbackRate,
      isYoutube: playerModeYoutube,
      isPostBufferRealign: true,
      lastAutoSeekAtMs,
      nowMs,
    });
    if (decision.kind !== 'seek') return;
    lastAutoSeekAtMs = nowMs;
    if (playerModeYoutube) {
      syncGuard.armProgrammatic('seek', { time: decision.targetTime, playing: wt.playing }, nowMs);
      ytTime = decision.targetTime;
      ytReportedTime = decision.targetTime;
      ytReportedAtMs = nowMs;
      postYt({ type: 'seek', time: decision.targetTime }, true);
    } else if (videoEl) {
      syncGuard.armProgrammatic('seek', { time: decision.targetTime, playing: wt.playing }, nowMs);
      videoEl.currentTime = decision.targetTime;
      if (audioEl) audioEl.currentTime = decision.targetTime;
    }
  }

  function isAllowedWatchUrl(raw: string): boolean {
    try {
      const u = new URL(raw.trim());
      if (u.protocol !== 'http:' && u.protocol !== 'https:') return false;
      const host = u.hostname.replace(/^\[|\]$/g, '').toLowerCase();
      if (
        host === 'localhost' ||
        host.endsWith('.localhost') ||
        host.endsWith('.local') ||
        host.endsWith('.internal') ||
        host === '::1' ||
        host === '0.0.0.0'
      ) {
        return false;
      }
      if (/^(127\.|10\.|192\.168\.|169\.254\.|172\.(1[6-9]|2\d|3[01])\.)/.test(host)) {
        return false;
      }
      return true;
    } catch {
      return false;
    }
  }

  async function openUrl(raw: string, announce = true, forcedSessionId?: string): Promise<void> {
    const value = raw.trim();
    if (!value) return;
    if (!isAllowedWatchUrl(value)) {
      error = 'Yerel veya geçersiz ağ bağlantıları engellendi.';
      return;
    }
    const openToken = ++activeOpenToken;
    loading = true;
    error = '';
    changeUrlOpen = false;
    openPopover = null;
    videoPlaying = false;
    hlsLevels = [];
    hlsLevelIndex = -1;
    const id = youtubeIdFrom(value);
    const myId = get(authStore).identity?.id ?? null;

    if (announce) {
      syncGuard.setAwaitingInitialSync(false);
      syncGuard.armProgrammatic('open', { playing: true, time: 0, rate }, Date.now());
      const sid = watchTogetherStore.openSession({
        sessionId: forcedSessionId || undefined,
        url: value,
        title: id ? 'YouTube' : value,
        playing: true,
        currentTime: 0,
        playbackRate: rate,
        hostUserId: myId,
      });
      sessionId = sid;
      hostUserId = myId;
      sourceUrl = value;
      lastLocalControlAt = Date.now();
      lastPublishAt = Date.now();
    } else {
      // Late joiner / remote viewer MUST NOT broadcast t=0 before applying authoritative state.
      syncGuard.setAwaitingInitialSync(true);
      syncGuard.armProgrammatic('open', {}, Date.now());
      const storeCur = get(watchTogetherStore);
      sessionId = forcedSessionId || storeCur.sessionId || sessionId || newSession();
      if (storeCur.hostUserId) hostUserId = storeCur.hostUserId;
    }

    try {
      if (id) {
        cleanupMediaElements();
        const reuseFrame = playerModeYoutube && ytReady && Boolean(ytFrame?.contentWindow);
        youtubeId = id;
        playerModeYoutube = true;
        ytBuffering = false;
        ytReportedTime = 0;
        ytReportedAtMs = Date.now();
        ytTime = 0;
        ytAutoplayOnMount = announce;
        pendingYtSync = null;
        streamUrl = '';
        dualAudioUrl = null;
        sourceUrl = value;
        title = 'YouTube';
        isLive = false;
        ytPlaying = announce;
        if (reuseFrame) {
          syncGuard.armProgrammatic('open', { playing: announce, time: 0 }, Date.now());
          postYt({ type: 'loadVideo', videoId: id, startSeconds: 0, autoplay: announce }, true);
        } else {
          ytReady = false;
        }
        await tick();
        return;
      }
      const maxHeight = qualityHeightFor(selectedQuality);
      const resolved = await invoke<WatchMedia>('resolve_watch_media', {
        url: value,
        ...(maxHeight ? { maxHeight } : {}),
      });
      if (
        watchDestroyed ||
        openToken !== activeOpenToken ||
        (announce && (!get(watchTogetherStore).isOpen || get(watchTogetherStore).sessionId !== sessionId))
      ) {
        return;
      }
      youtubeId = null;
      playerModeYoutube = false;
      sourceUrl = value;
      streamUrl = resolved.streamUrl;
      dualAudioUrl = resolved.audioUrl ?? null;
      title = resolved.title;
      isLive = resolved.isLive;
      await tick();
      setupVideo();
      if (announce && get(watchTogetherStore).isOpen && get(watchTogetherStore).sessionId === sessionId) {
        lastLocalControlAt = Date.now();
        lastPublishAt = Date.now();
        watchTogetherStore.syncSession({
          action: 'sync',
          url: sourceUrl,
          title: resolved.title,
          playing: videoEl ? !videoEl.paused : true,
          currentTime: currentPosition(),
          playbackRate: rate,
          hostUserId,
        });
      }
    } catch (err) {
      if (watchDestroyed || openToken !== activeOpenToken) return;
      error = humanizeError(err, 'Video açılamadı, bağlantıyı kontrol edip tekrar dene.');
    } finally {
      if (!watchDestroyed && openToken === activeOpenToken) {
        loading = false;
      }
    }
  }

  function cleanupMediaElements(): void {
    hls?.destroy();
    hls = null;
    hlsLevels = [];
    if (audioEl) {
      try { audioEl.pause(); audioEl.removeAttribute('src'); audioEl.load(); } catch { /* */ }
      audioEl = null;
    }
  }

  function setupVideo(): void {
    const el = videoEl;
    if (!el) return;
    cleanupMediaElements();
    const deafened = get(mediaStore).isDeafened;
    el.volume = volume;
    el.playbackRate = rate;
    if (dualAudioUrl) {
      el.muted = true;
      audioEl = new Audio(dualAudioUrl);
      audioEl.volume = volume;
      audioEl.muted = deafened;
      audioEl.playbackRate = rate;
    } else {
      el.muted = deafened;
    }
    if (streamUrl.includes('.m3u8')) {
      const setupToken = activeOpenToken;
      const targetStreamUrl = streamUrl;
      void import('hls.js').then(({ default: Hls }) => {
        if (watchDestroyed || setupToken !== activeOpenToken || !Hls.isSupported() || !videoEl || streamUrl !== targetStreamUrl) return;
        hls?.destroy();
        const instance = new Hls({ lowLatencyMode: true });
        instance.on(Hls.Events.MANIFEST_PARSED, () => {
          if (watchDestroyed || setupToken !== activeOpenToken || hls !== instance) return;
          const seen = new Set<number>();
          const levels = (instance.levels ?? [])
            .map((lvl, idx) => ({ index: idx, height: Number(lvl?.height ?? 0) }))
            .filter((lvl) => lvl.height > 0)
            .sort((a, b) => b.height - a.height)
            .filter((lvl) => {
              if (seen.has(lvl.height)) return false;
              seen.add(lvl.height);
              return true;
            })
            .map((lvl) => ({ index: lvl.index, height: lvl.height, label: `${lvl.height}p` }));
          hlsLevels = levels;
          if (selectedQuality !== 'auto') {
            const want = qualityHeightFor(selectedQuality);
            const match = want ? levels.find((l) => l.height <= want) : undefined;
            if (match) {
              hlsLevelIndex = match.index;
              instance.currentLevel = match.index;
            }
          }
        });
        instance.loadSource(streamUrl);
        instance.attachMedia(videoEl);
        hls = instance;
      }).catch(() => { /* native HLS may still work */ });
    } else {
      el.src = streamUrl;
    }
  }

  function currentPosition(): number {
    return playerModeYoutube ? ytTime : (videoEl ? videoEl.currentTime : 0);
  }

  function publish(type: WatchSync['type'], isHeartbeat = false): void {
    if (type === 'WATCH_STOP') {
      watchTogetherStore.closeSession(true);
      return;
    }
    if (syncGuard.awaitingInitialSync && type !== 'WATCH_START') {
      return;
    }
    if (!sourceUrl && !streamUrl && !(playerModeYoutube && youtubeId)) return;
    const sentAt = Date.now();
    lastPublishAt = sentAt;
    const playingNow = playerModeYoutube ? ytPlaying : (videoEl ? !videoEl.paused : false);
    const pos = playerModeYoutube ? currentYtInterpolatedTime(sentAt) : currentPosition();
    const curStore = get(watchTogetherStore);

    if (!curStore.isOpen || !curStore.sessionId) {
      if (type === 'WATCH_START') {
        sessionId = watchTogetherStore.openSession({
          url: sourceUrl,
          title: title || sourceUrl,
          playing: playingNow,
          currentTime: pos,
          playbackRate: rate,
          hostUserId,
        });
      }
      return;
    }

    const actionMap: Record<string, WatchAction> = {
      WATCH_START: 'open',
      WATCH_PLAY: 'play',
      WATCH_PAUSE: 'pause',
      WATCH_SEEK: 'seek',
      WATCH_RATE: 'rate',
      WATCH_SYNC_STATE: 'sync',
    };
    watchTogetherStore.syncSession({
      action: actionMap[type] ?? 'sync',
      url: sourceUrl,
      title: title || undefined,
      playing: playingNow,
      currentTime: pos,
      playbackRate: rate,
      hostUserId,
      isHeartbeat,
    });
  }

  function applySync(
    data: WatchSync | WatchTogetherPacket,
    mode: 'accept' | 'heartbeat_drift_only' = 'accept',
  ): void {
    const nowMs = Date.now();
    const action = 'action' in data ? data.action : undefined;
    const isHeartbeat =
      mode === 'heartbeat_drift_only' ||
      ('isHeartbeat' in data && data.isHeartbeat === true) ||
      ((action === 'sync' || data.type === 'WATCH_SYNC_STATE') &&
        data.type !== 'wt:open' &&
        data.type !== 'WATCH_START');
    if (isHeartbeat && !forceNextAlign && nowMs - lastLocalControlAt < 1800) {
      return;
    }

    const pos = data.currentTime ?? data.positionSec ?? 0;
    const receivedAtMs =
      ('receivedAt' in data && typeof data.receivedAt === 'number' && data.receivedAt > 0
        ? data.receivedAt
        : nowMs);
    const shouldPlay = data.playing ?? data.isPlaying ?? (playerModeYoutube ? ytPlaying : videoPlaying);
    const targetRate =
      typeof data.playbackRate === 'number' && data.playbackRate > 0 ? data.playbackRate : rate;
    const target = computeExpectedTime({
      position: pos,
      playing: shouldPlay,
      playbackRate: targetRate,
      receivedAtMs,
      nowMs,
    });
    const currentPos = playerModeYoutube ? currentYtInterpolatedTime(nowMs) : (videoEl?.currentTime ?? 0);
    const isExplicitSeek = action === 'seek' || data.type === 'WATCH_SEEK' || forceNextAlign;
    const isInitialSync = syncGuard.awaitingInitialSync || action === 'open' || data.type === 'wt:open' || data.type === 'WATCH_START';
    const driftDecision = evaluateDriftAction({
      localTime: currentPos,
      targetTime: target,
      playing: shouldPlay,
      baseRate: targetRate,
      isYoutube: playerModeYoutube,
      isExplicitSeek,
      isInitialSync,
      lastAutoSeekAtMs,
      nowMs,
    });
    if (forceNextAlign) forceNextAlign = false;

    if (playerModeYoutube) {
      if (!ytReady) {
        pendingYtSync = { packet: data, mode };
        return;
      }
      syncGuard.setAwaitingInitialSync(false);
      if (mode !== 'heartbeat_drift_only' && typeof data.playbackRate === 'number' && Math.abs(rate - data.playbackRate) > 0.01) {
        rate = data.playbackRate;
        syncGuard.armProgrammatic('rate', { rate }, nowMs);
        postYt({ type: 'rate', rate }, true);
      }
      if (driftDecision.kind === 'seek') {
        lastAutoSeekAtMs = nowMs;
        syncGuard.armProgrammatic('seek', { time: driftDecision.targetTime, playing: shouldPlay }, nowMs);
        ytTime = driftDecision.targetTime;
        ytReportedTime = driftDecision.targetTime;
        ytReportedAtMs = nowMs;
        postYt({ type: 'seek', time: driftDecision.targetTime }, true);
      }
      if (mode !== 'heartbeat_drift_only' && (ytPlaying !== shouldPlay || isInitialSync)) {
        syncGuard.armProgrammatic(shouldPlay ? 'play' : 'pause', { playing: shouldPlay }, nowMs);
        ytPlaying = shouldPlay;
        postYt({ type: shouldPlay ? 'play' : 'pause' }, true);
      }
      return;
    }

    const el = videoEl;
    if (!el) return;
    syncGuard.setAwaitingInitialSync(false);
    if (mode !== 'heartbeat_drift_only' && typeof data.playbackRate === 'number' && Math.abs(rate - data.playbackRate) > 0.01) {
      rate = data.playbackRate;
      syncGuard.armProgrammatic('rate', { rate }, nowMs);
      el.playbackRate = rate;
      if (audioEl) audioEl.playbackRate = rate;
    }
    if (driftDecision.kind === 'seek') {
      lastAutoSeekAtMs = nowMs;
      syncGuard.armProgrammatic('seek', { time: driftDecision.targetTime, playing: shouldPlay }, nowMs);
      el.currentTime = driftDecision.targetTime;
      if (audioEl) audioEl.currentTime = driftDecision.targetTime;
      if (Math.abs(el.playbackRate - rate) > 0.01) {
        el.playbackRate = rate;
        if (audioEl) audioEl.playbackRate = rate;
      }
    } else if (driftDecision.kind === 'rate_nudge') {
      if (Math.abs(el.playbackRate - driftDecision.targetRate) > 0.005) {
        syncGuard.armProgrammatic('rate', { rate: driftDecision.targetRate }, nowMs);
        el.playbackRate = driftDecision.targetRate;
        if (audioEl) audioEl.playbackRate = driftDecision.targetRate;
      }
    } else if (Math.abs(el.playbackRate - rate) > 0.005) {
      syncGuard.armProgrammatic('rate', { rate }, nowMs);
      el.playbackRate = rate;
      if (audioEl) audioEl.playbackRate = rate;
    }
    if (mode !== 'heartbeat_drift_only') {
      if (shouldPlay && el.paused) {
        syncGuard.armProgrammatic('play', { playing: true }, nowMs);
        void el.play().catch(() => {});
        void audioEl?.play().catch(() => {});
      }
      if (!shouldPlay && !el.paused) {
        syncGuard.armProgrammatic('pause', { playing: false }, nowMs);
        el.pause();
        audioEl?.pause();
      }
    }
  }

  function applyStateFromStore(): void {
    const wt = get(watchTogetherStore);
    if (!wt.isOpen) return;
    applySync({
      type: 'wt:sync',
      action: 'open',
      sessionId: wt.sessionId,
      seq: wt.seq,
      revision: wt.seq,
      url: wt.url,
      title: wt.title,
      playing: wt.playing,
      currentTime: wt.currentTime,
      playbackRate: wt.playbackRate,
      receivedAt: wt.receivedAt || Date.now(),
      sentAt: wt.updatedAt || Date.now(),
      hostUserId: wt.hostUserId ?? undefined,
    }, 'accept');
  }

  function announceRemoteAction(data: WatchSync | WatchTogetherPacket): void {
    const actor = data.senderName?.trim() || 'Bir katılımcı';
    const pos = data.currentTime ?? data.positionSec ?? 0;
    const action = 'action' in data ? data.action : undefined;
    if (data.type === 'wt:open' || action === 'open' || data.type === 'WATCH_START') {
      showActionNotice(`${actor} videoyu açtı`);
    } else if (action === 'play' || data.type === 'WATCH_PLAY') {
      showActionNotice(`${actor} oynattı`);
    } else if (action === 'pause' || data.type === 'WATCH_PAUSE') {
      showActionNotice(`${actor} duraklattı`);
    } else if (action === 'seek' || data.type === 'WATCH_SEEK') {
      showActionNotice(`${actor} ${formatWatchTime(pos)} konumuna sardı`);
    } else if (action === 'rate' || data.type === 'WATCH_RATE') {
      showActionNotice(`${actor} hızı ${data.playbackRate ?? 1}× yaptı`);
    }
  }

  function isUserInRoom(userId: string | null): boolean {
    if (!userId) return false;
    const myId = get(authStore).identity?.id ?? null;
    if (myId && userId === myId) return true;
    const r = mediaStore.getRoom();
    if (!r) return false;
    for (const p of r.remoteParticipants.values()) {
      if (p.identity === userId || p.sid === userId) return true;
    }
    return false;
  }

  function resolveEffectiveHost(): string | null {
    if (hostUserId && isUserInRoom(hostUserId)) {
      return hostUserId;
    }
    const candidates: string[] = [];
    const myId = get(authStore).identity?.id ?? null;
    if (myId) candidates.push(myId);
    const r = mediaStore.getRoom();
    if (r) {
      for (const p of r.remoteParticipants.values()) {
        const id = p.identity || p.sid;
        if (id && !id.startsWith('bot:') && !id.startsWith('bot-')) {
          candidates.push(id);
        }
      }
    }
    if (candidates.length === 0) return hostUserId;
    candidates.sort();
    hostUserId = candidates[0];
    return hostUserId;
  }

  $effect(() => {
    if (!watchState.isOpen && (hasActiveMedia || loading || sessionId)) {
      closePlayer(false);
    }
  });

  $effect(() => {
    const wt = watchState;
    if (wt.isOpen && wt.url && wt.url !== sourceUrl && !loading && isAllowedWatchUrl(wt.url)) {
      const targetSid = wt.sessionId;
      void openUrl(wt.url, false, targetSid).then(() => {
        const latest = get(watchTogetherStore);
        if (latest.isOpen && latest.sessionId === targetSid) {
          applyStateFromStore();
        }
      });
    }
  });

  $effect(() => {
    const pkt = watchState.lastRemotePacket;
    if (!pkt || pkt === lastHandledPacketRef) return;
    lastHandledPacketRef = pkt;

    const myId = auth.identity?.id ?? get(authStore).identity?.id;
    if (pkt.type === 'wt:request_state' || pkt.type === 'WATCH_SYNC_REQUEST') {
      if (hasActiveMedia) {
        const effectiveHost = resolveEffectiveHost();
        if (effectiveHost && myId && effectiveHost === myId) {
          publish('WATCH_SYNC_STATE');
        }
      }
      return;
    }

    if (!watchState.isOpen) return;
    if (pkt.hostUserId) hostUserId = pkt.hostUserId;
    if (pkt.sessionId) sessionId = pkt.sessionId;
    const mode = watchState.lastPacketMode ?? 'accept';
    if (mode !== 'heartbeat_drift_only') {
      announceRemoteAction(pkt);
    }

    if (hasActiveMedia && (!pkt.url || pkt.url === sourceUrl)) {
      applySync(pkt, mode);
    }
  });

  // Only the active (or elected failover) host broadcasts periodic state so viewers never pull the host backward.
  const heartbeat = setInterval(() => {
    const myId = get(authStore).identity?.id;
    if ((!streamUrl && !(playerModeYoutube && youtubeId)) || !inCall) return;
    if (ytBuffering || videoBuffering) return;
    if (audioEl && videoEl) {
      audioEl.muted = get(mediaStore).isDeafened;
      if (Math.abs(audioEl.currentTime - videoEl.currentTime) > 0.35) audioEl.currentTime = videoEl.currentTime;
    } else if (videoEl) {
      videoEl.muted = get(mediaStore).isDeafened;
    }
    const effectiveHost = resolveEffectiveHost();
    if (!effectiveHost || effectiveHost !== myId) return;
    if (Date.now() - lastPublishAt > 4500) publish('WATCH_SYNC_STATE', true);
  }, 5000);

  onMount(() => {
    const onWindowMessage = (event: MessageEvent) => {
      if (event.origin !== 'https://ttmadethat.shop') return;
      if (ytFrame?.contentWindow && event.source !== ytFrame.contentWindow) return;
      const data = event.data;
      if (!data || data.source !== 'ld-watch') return;
      if (data.type === 'error') {
        error = typeof data.message === 'string' ? data.message : 'YouTube oynatıcı hatası oluştu.';
        return;
      }
      const nowMs = Date.now();
      if (data.type === 'ready') {
        ytReady = true;
        postYt({ type: 'volume', volume: get(mediaStore).isDeafened ? 0 : volume });
        if (selectedQuality !== 'auto') {
          const ytQ = QUALITY_PRESETS.find((q) => q.value === selectedQuality)?.yt ?? 'default';
          postYt({ type: 'quality', quality: ytQ });
        }
        if (pendingYtSync) {
          const queued = pendingYtSync;
          pendingYtSync = null;
          applySync(queued.packet, queued.mode);
        } else if (!syncGuard.awaitingInitialSync && ytPlaying) {
          syncGuard.armProgrammatic('play', { playing: true }, nowMs);
          postYt({ type: 'play' }, true);
        } else if (syncGuard.awaitingInitialSync) {
          applyStateFromStore();
        }
        return;
      }
      if (data.type !== 'state') return;

      const reportedTime = typeof data.time === 'number' && Number.isFinite(data.time) ? data.time : ytTime;
      const playerState = typeof data.playerState === 'number' ? data.playerState : undefined;
      const isBufferingEvt = data.buffering === true || playerState === YT_STATE.BUFFERING;
      const interpolated = currentYtInterpolatedTime(nowMs);
      const programmaticFlag = data.programmatic === true;
      const suppressedPlay = syncGuard.shouldSuppress('play', { playing: true, programmatic: programmaticFlag }, nowMs);
      const suppressedPause = syncGuard.shouldSuppress('pause', { playing: false, programmatic: programmaticFlag }, nowMs);
      const suppressedSeek = syncGuard.shouldSuppress('seek', { time: reportedTime, programmatic: programmaticFlag }, nowMs);

      const decision = classifyYoutubeBridgeEvent({
        playerState,
        buffering: isBufferingEvt,
        reason: typeof data.reason === 'string' ? data.reason : undefined,
        reportedTime,
        interpolatedLocalTime: interpolated,
        wasPlaying: ytPlaying,
        wasBuffering: ytBuffering,
        suppressedPlay,
        suppressedPause,
        suppressedSeek,
      });

      ytTime = reportedTime;
      ytReportedTime = reportedTime;
      ytReportedAtMs = nowMs;

      if (decision.action === 'buffering') {
        ytBuffering = true;
        // NEVER flip ytPlaying to false or broadcast WATCH_PAUSE during buffering!
        return;
      }
      if (decision.action === 'buffer_recovered') {
        ytBuffering = false;
        ytPlaying = true;
        // Re-align locally once after buffering finishes; never broadcast play.
        alignToAuthoritativeStoreOnce();
        return;
      }
      if (playerState === YT_STATE.PLAYING) {
        ytBuffering = false;
        ytPlaying = true;
      } else if (playerState === YT_STATE.PAUSED || playerState === YT_STATE.ENDED) {
        ytBuffering = false;
        ytPlaying = false;
      }

      if (decision.action === 'local_play') {
        lastLocalControlAt = nowMs;
        publish('WATCH_PLAY');
      } else if (decision.action === 'local_pause') {
        lastLocalControlAt = nowMs;
        publish('WATCH_PAUSE');
      } else if (decision.action === 'local_seek') {
        lastLocalControlAt = nowMs;
        syncGuard.armProgrammatic('seek', { time: decision.time, playing: ytPlaying }, nowMs);
        publish('WATCH_SEEK');
      }
    };
    const onDocPointerDown = (e: MouseEvent) => {
      if (!openPopover) return;
      const target = e.target as Element | null;
      if (target && target.closest('[data-wt-popover]')) return;
      openPopover = null;
    };
    const onWindowKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape' && openPopover) {
        e.stopPropagation();
        openPopover = null;
      }
    };
    window.addEventListener('message', onWindowMessage);
    window.addEventListener('keydown', onWindowKeyDown);
    document.addEventListener('mousedown', onDocPointerDown, true);
    const initialWt = get(watchTogetherStore);
    if (!initialWt.isOpen && inCall && !hasActiveMedia) {
      watchTogetherStore.requestState();
    }
    return () => {
      clearInterval(heartbeat);
      if (actionNoticeTimer) clearTimeout(actionNoticeTimer);
      cleanupMediaElements();
      window.removeEventListener('message', onWindowMessage);
      window.removeEventListener('keydown', onWindowKeyDown);
      document.removeEventListener('mousedown', onDocPointerDown, true);
    };
  });
  onDestroy(() => {
    watchDestroyed = true;
    activeOpenToken++;
    clearInterval(heartbeat);
    if (actionNoticeTimer) clearTimeout(actionNoticeTimer);
    cleanupMediaElements();
  });

  function togglePlay(): void {
    const nowMs = Date.now();
    lastLocalControlAt = nowMs;
    if (playerModeYoutube) {
      const nextPlaying = !ytPlaying;
      ytPlaying = nextPlaying;
      syncGuard.setAwaitingInitialSync(false);
      syncGuard.armProgrammatic(nextPlaying ? 'play' : 'pause', { playing: nextPlaying }, nowMs);
      postYt({ type: nextPlaying ? 'play' : 'pause' }, true);
      publish(nextPlaying ? 'WATCH_PLAY' : 'WATCH_PAUSE');
      return;
    }
    const el = videoEl;
    if (!el) return;
    syncGuard.setAwaitingInitialSync(false);
    if (el.paused) void el.play().catch(() => {}); else el.pause();
  }

  function seek(delta: number): void {
    const nowMs = Date.now();
    lastLocalControlAt = nowMs;
    if (playerModeYoutube) {
      const nextTime = Math.max(0, currentYtInterpolatedTime(nowMs) + delta);
      ytTime = nextTime;
      ytReportedTime = nextTime;
      ytReportedAtMs = nowMs;
      syncGuard.setAwaitingInitialSync(false);
      syncGuard.armProgrammatic('seek', { time: nextTime, playing: ytPlaying }, nowMs);
      postYt({ type: 'seek', time: nextTime }, true);
      publish('WATCH_SEEK');
      return;
    }
    const el = videoEl;
    if (!el) return;
    syncGuard.setAwaitingInitialSync(false);
    el.currentTime = Math.max(0, el.currentTime + delta);
    if (audioEl) audioEl.currentTime = el.currentTime;
  }

  function setRate(next: number): void {
    const nowMs = Date.now();
    lastLocalControlAt = nowMs;
    rate = next;
    openPopover = null;
    syncGuard.setAwaitingInitialSync(false);
    syncGuard.armProgrammatic('rate', { rate: next }, nowMs);
    if (playerModeYoutube) postYt({ type: 'rate', rate: next }, true);
    if (videoEl) videoEl.playbackRate = next;
    if (audioEl) audioEl.playbackRate = next;
    publish('WATCH_RATE');
  }

  async function selectQuality(opt: { hlsIndex?: number; preset?: QualityPreset }): Promise<void> {
    openPopover = null;

    if (hlsLevels.length > 0 && opt.hlsIndex !== undefined) {
      hlsLevelIndex = opt.hlsIndex;
      if (hls) {
        hls.currentLevel = hlsLevelIndex;
      }
      return;
    }

    const preset = opt.preset ?? 'auto';
    selectedQuality = preset;
    try { localStorage.setItem('ldchat_watch_quality', preset); } catch { /* */ }

    if (playerModeYoutube) {
      const ytQ = QUALITY_PRESETS.find((q) => q.value === preset)?.yt ?? 'default';
      postYt({ type: 'quality', quality: ytQ });
      return;
    }

    if (!sourceUrl || streamUrl.includes('.m3u8')) return;

    const el = videoEl;
    const prevTime = el ? el.currentTime : 0;
    const wasPlaying = el ? !el.paused : false;
    loading = true;
    error = '';
    try {
      const maxHeight = qualityHeightFor(preset);
      const resolved = await invoke<WatchMedia>('resolve_watch_media', {
        url: sourceUrl,
        ...(maxHeight ? { maxHeight } : {}),
      });
      streamUrl = resolved.streamUrl;
      dualAudioUrl = resolved.audioUrl ?? null;
      await tick();
      setupVideo();
      const refreshedEl = videoEl;
      if (refreshedEl) {
        const restorePlayback = () => {
          refreshedEl.removeEventListener('loadedmetadata', restorePlayback);
          syncGuard.armProgrammatic('seek', { time: prevTime, playing: wasPlaying }, Date.now());
          if (prevTime > 0 && Number.isFinite(prevTime)) {
            refreshedEl.currentTime = prevTime;
            if (audioEl) audioEl.currentTime = prevTime;
          }
          if (wasPlaying) {
            void refreshedEl.play().catch(() => {});
            void audioEl?.play().catch(() => {});
          }
        };
        refreshedEl.addEventListener('loadedmetadata', restorePlayback);
      }
    } catch (err) {
      error = humanizeError(err, 'Video kalitesi değiştirilemedi.');
    } finally {
      loading = false;
    }
  }

  function setVolume(next: number): void {
    volume = Math.min(1, Math.max(0, next));
    if (playerModeYoutube) postYt({ type: 'volume', volume });
    if (videoEl) videoEl.volume = volume;
    if (audioEl) audioEl.volume = volume;
    try { localStorage.setItem('ldchat_watch_volume', String(volume)); } catch { /* */ }
  }

  function resync(): void {
    const myId = get(authStore).identity?.id;
    const effectiveHost = resolveEffectiveHost();
    if (effectiveHost && myId && effectiveHost === myId) {
      publish('WATCH_SEEK');
      toastStore.info('Oda mevcut zamanınıza hizalandı.');
    } else {
      forceNextAlign = true;
      watchTogetherStore.requestState();
      toastStore.info('Senkronizasyon isteği gönderildi.');
    }
  }

  function closePlayer(announce = true): void {
    activeOpenToken++;
    if (announce && (get(watchTogetherStore).isOpen || get(watchTogetherStore).sessionId)) {
      watchTogetherStore.closeSession(true);
    }
    cleanupMediaElements();
    loading = false;
    dualAudioUrl = null;
    streamUrl = '';
    sourceUrl = '';
    youtubeId = null;
    playerModeYoutube = false;
    ytReady = false;
    ytAutoplayOnMount = false;
    ytBuffering = false;
    videoBuffering = false;
    ytReportedTime = 0;
    ytReportedAtMs = 0;
    forceNextAlign = false;
    syncGuard.reset();
    pendingYtSync = null;
    ytPlaying = false;
    ytTime = 0;
    title = '';
    sessionId = '';
    hostUserId = null;
    actionNotice = '';
    changeUrlOpen = false;
    openPopover = null;
    videoPlaying = false;
    hlsLevels = [];
    hlsLevelIndex = -1;
    if (videoEl) { videoEl.pause(); videoEl.removeAttribute('src'); videoEl.load(); }
    if (announce) onclose?.();
  }

  async function copyLink(): Promise<void> {
    if (!sourceUrl) return;
    await copyText(sourceUrl);
    toastStore.success('Bağlantı kopyalandı.');
  }

  function onVideoEvent(type: 'play' | 'pause' | 'seeked' | 'ratechange' | 'waiting' | 'playing'): void {
    const nowMs = Date.now();
    if (type === 'waiting') {
      videoBuffering = true;
      return;
    }
    if (type === 'playing') {
      if (videoBuffering) {
        videoBuffering = false;
        videoPlaying = true;
        alignToAuthoritativeStoreOnce();
        return;
      }
      videoPlaying = true;
      return;
    }
    if (type === 'play') {
      videoPlaying = true;
      videoBuffering = false;
    } else if (type === 'pause') {
      if (videoBuffering) return;
      videoPlaying = false;
    }
    if (!hasActiveMedia) return;
    if (type === 'play' || type === 'pause') {
      if (syncGuard.shouldSuppress(type, { playing: type === 'play' }, nowMs)) return;
    } else if (type === 'seeked') {
      if (syncGuard.shouldSuppress('seek', { time: videoEl?.currentTime ?? 0 }, nowMs)) return;
    } else if (type === 'ratechange') {
      if (syncGuard.shouldSuppress('rate', { rate: videoEl?.playbackRate ?? rate }, nowMs)) return;
    }
    lastLocalControlAt = nowMs;
    if (type === 'play') { void audioEl?.play().catch(() => {}); publish('WATCH_PLAY'); }
    else if (type === 'pause') { audioEl?.pause(); publish('WATCH_PAUSE'); }
    else if (type === 'seeked') { if (audioEl && videoEl) audioEl.currentTime = videoEl.currentTime; publish('WATCH_SEEK'); }
    else { if (audioEl && videoEl) audioEl.playbackRate = videoEl.playbackRate; publish('WATCH_RATE'); }
  }
</script>

<div class="wt" class:is-active={hasActiveMedia} class:show-chrome={changeUrlOpen || Boolean(actionNotice)}>
  {#if !hasActiveMedia}
    <div class="wt-empty-stage">
      <div class="wt-empty-top-right">
        <span class="wt-sync {syncStatus.kind}">● {syncStatus.label}</span>
        <button type="button" class="wt-close-circle" onclick={() => closePlayer()} title="Kapat" aria-label="Birlikte İzle'yi kapat">
          <Icon name="x" size={15} />
        </button>
      </div>

      <div class="wt-empty-hero">
        <div class="wt-empty-badge" aria-hidden="true">
          <svg width="26" height="26" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">
            <path d="M20.2 6 3 11l-.9-2.4c-.3-1.1.3-2.2 1.3-2.5l13.5-4c1.1-.3 2.2.3 2.5 1.3Z" />
            <path d="m6.2 5.3 3.1 3.9" />
            <path d="m12.4 3.4 3.1 4" />
            <path d="M3 11h18v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2Z" />
          </svg>
        </div>
        <h3>Birlikte İzle</h3>
        <p>Odadaki herkesle eşzamanlı video izle</p>

        <form
          class="wt-hero-input"
          onsubmit={(e) => {
            e.preventDefault();
            const val = urlInput.trim();
            if (!val) return;
            urlInput = '';
            void openUrl(val);
          }}
        >
          <input
            type="url"
            placeholder="YouTube, Twitch veya .mp4/.m3u8 bağlantısı yapıştır..."
            bind:value={urlInput}
            aria-label="Video bağlantısı"
          />
          <button type="submit" disabled={loading || !inCall || !urlInput.trim()}>
            {loading ? 'Açılıyor…' : 'Başlat'}
          </button>
        </form>

        {#if error}
          <div class="wt-error">{error}</div>
        {/if}
      </div>
    </div>
  {:else}
    <div class="wt-stage">
      <div class="wt-player-topbar">
        <div class="wt-info">
          <strong>{title || 'Birlikte İzle'}</strong>
          <span class="wt-sync {syncStatus.kind}">● {syncStatus.label}</span>
          {#if actionNotice}
            <span class="wt-action-notice">{actionNotice}</span>
          {/if}
        </div>
        <div class="wt-actions">
          <button
            type="button"
            class="wt-pill-btn"
            class:active={changeUrlOpen}
            onclick={() => (changeUrlOpen = !changeUrlOpen)}
            title="Video bağlantısını değiştir"
          >
            <Icon name="link" size={12} />
            <span>Link Değiştir</span>
          </button>
          <button type="button" class="wt-btn" onclick={resync} title="Yeniden Senkronize Et" aria-label="Yeniden senkronize et">
            <Icon name="refresh-cw" size={13} />
          </button>
          <button type="button" class="wt-btn" onclick={copyLink} title="Bağlantıyı kopyala" aria-label="Bağlantıyı kopyala">
            <Icon name="copy" size={13} />
          </button>
          <button type="button" class="wt-btn danger" onclick={() => closePlayer()} title="Kapat" aria-label="Kapat">
            <Icon name="x" size={14} />
          </button>
        </div>
      </div>

      {#if changeUrlOpen}
        <form
          class="wt-change-url-popover"
          onsubmit={(e) => {
            e.preventDefault();
            const val = urlInput.trim();
            if (!val) return;
            urlInput = '';
            void openUrl(val);
          }}
        >
          <input
            type="url"
            placeholder="Yeni YouTube / Twitch / video bağlantısı..."
            bind:value={urlInput}
            aria-label="Yeni video bağlantısı"
          />
          <button type="submit" disabled={loading || !urlInput.trim()}>
            {loading ? 'Açılıyor…' : 'Başlat'}
          </button>
        </form>
      {/if}

      {#if error}
        <div class="wt-error wt-error-floating">{error}</div>
      {/if}

      <div class="wt-media-box">
        {#if playerModeYoutube}
          <iframe
            bind:this={ytFrame}
            class="wt-frame"
            src={`https://ttmadethat.shop/watch-player.html?v=${youtubeId ?? ''}&autoplay=${ytAutoplayOnMount ? 1 : 0}&cb=3`}
            title="YouTube"
            allow="autoplay; encrypted-media; fullscreen; picture-in-picture"
            referrerpolicy="strict-origin-when-cross-origin"
            allowfullscreen
          ></iframe>
        {:else if streamUrl}
          <video
            bind:this={videoEl}
            class="wt-video"
            controls
            playsinline
            onplay={() => onVideoEvent('play')}
            onpause={() => onVideoEvent('pause')}
            onwaiting={() => onVideoEvent('waiting')}
            onplaying={() => onVideoEvent('playing')}
            onseeked={() => onVideoEvent('seeked')}
            onratechange={() => onVideoEvent('ratechange')}
          ></video>
        {/if}
      </div>
    </div>

    <div class="wt-controls">
      <div class="wt-ctrl-left">
        <button
          type="button"
          class="wt-ctrl-icon primary"
          onclick={togglePlay}
          title={isPlayingNow ? 'Duraklat' : 'Oynat'}
          aria-label={isPlayingNow ? 'Duraklat' : 'Oynat'}
        >
          {#if isPlayingNow}
            <svg width="17" height="17" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true">
              <rect x="6" y="4" width="4" height="16" rx="1" />
              <rect x="14" y="4" width="4" height="16" rx="1" />
            </svg>
          {:else}
            <svg width="17" height="17" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true">
              <polygon points="6,4 20,12 6,20" />
            </svg>
          {/if}
        </button>

        <button
          type="button"
          class="wt-ctrl-icon"
          onclick={() => seek(-10)}
          title="10 saniye geri sar"
          aria-label="10 saniye geri sar"
        >
          <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
            <path d="M3 12a9 9 0 1 0 9-9 9.75 9.75 0 0 0-6.74 2.74L3 8" />
            <path d="M3 3v5h5" />
          </svg>
        </button>

        <button
          type="button"
          class="wt-ctrl-icon"
          onclick={() => seek(10)}
          title="10 saniye ileri sar"
          aria-label="10 saniye ileri sar"
        >
          <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
            <path d="M21 12a9 9 0 1 1-9-9c2.52 0 4.93 1 6.74 2.74L21 8" />
            <path d="M21 3v5h-5" />
          </svg>
        </button>
      </div>

      <div class="wt-ctrl-right">
        <div class="wt-pop-anchor" data-wt-popover>
          <button
            type="button"
            class="wt-ctrl-pill"
            class:open={openPopover === 'speed'}
            onclick={() => (openPopover = openPopover === 'speed' ? null : 'speed')}
            title="Oynatma hızı"
            aria-label="Oynatma hızı"
            aria-expanded={openPopover === 'speed'}
          >
            <span>{rate}×</span>
          </button>

          {#if openPopover === 'speed'}
            <div class="wt-menu-pop" role="menu" aria-label="Oynatma hızı">
              {#each SPEED_OPTIONS as r (r)}
                <button
                  type="button"
                  role="menuitemradio"
                  aria-checked={rate === r}
                  class="wt-menu-item"
                  class:selected={rate === r}
                  onclick={() => setRate(r)}
                >
                  <span>{r}×</span>
                  {#if rate === r}
                    <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                      <polyline points="20 6 9 17 4 12" />
                    </svg>
                  {/if}
                </button>
              {/each}
            </div>
          {/if}
        </div>

        <div class="wt-pop-anchor" data-wt-popover>
          <button
            type="button"
            class="wt-ctrl-pill"
            class:open={openPopover === 'quality'}
            onclick={() => (openPopover = openPopover === 'quality' ? null : 'quality')}
            title="Video kalitesi"
            aria-label="Video kalitesi"
            aria-expanded={openPopover === 'quality'}
          >
            <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
              <path d="M12.22 2h-.44a2 2 0 0 0-2 2v.18a2 2 0 0 1-1 1.73l-.43.25a2 2 0 0 1-2 0l-.15-.08a2 2 0 0 0-2.73.73l-.22.38a2 2 0 0 0 .73 2.73l.15.1a2 2 0 0 1 1 1.72v.51a2 2 0 0 1-1 1.74l-.15.09a2 2 0 0 0-.73 2.73l.22.38a2 2 0 0 0 2.73.73l.15-.08a2 2 0 0 1 2 0l.43.25a2 2 0 0 1 1 1.73V20a2 2 0 0 0 2 2h.44a2 2 0 0 0 2-2v-.18a2 2 0 0 1 1-1.73l.43-.25a2 2 0 0 1 2 0l.15.08a2 2 0 0 0 2.73-.73l.22-.39a2 2 0 0 0-.73-2.73l-.15-.08a2 2 0 0 1-1-1.74v-.5a2 2 0 0 1 1-1.74l.15-.09a2 2 0 0 0 .73-2.73l-.22-.38a2 2 0 0 0-2.73-.73l-.15.08a2 2 0 0 1-2 0l-.43-.25a2 2 0 0 1-1-1.73V4a2 2 0 0 0-2-2z" />
              <circle cx="12" cy="12" r="3" />
            </svg>
            <span>{activeQualityLabel}</span>
          </button>

          {#if openPopover === 'quality'}
            <div class="wt-menu-pop wt-quality-pop" role="menu" aria-label="Video kalitesi">
              {#if hlsLevels.length > 0}
                <button
                  type="button"
                  role="menuitemradio"
                  aria-checked={hlsLevelIndex === -1}
                  class="wt-menu-item"
                  class:selected={hlsLevelIndex === -1}
                  onclick={() => void selectQuality({ hlsIndex: -1 })}
                >
                  <span>Otomatik</span>
                  {#if hlsLevelIndex === -1}
                    <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                      <polyline points="20 6 9 17 4 12" />
                    </svg>
                  {/if}
                </button>
                {#each hlsLevels as lvl (lvl.index)}
                  <button
                    type="button"
                    role="menuitemradio"
                    aria-checked={hlsLevelIndex === lvl.index}
                    class="wt-menu-item"
                    class:selected={hlsLevelIndex === lvl.index}
                    onclick={() => void selectQuality({ hlsIndex: lvl.index })}
                  >
                    <span>{lvl.label}</span>
                    {#if hlsLevelIndex === lvl.index}
                      <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                        <polyline points="20 6 9 17 4 12" />
                      </svg>
                    {/if}
                  </button>
                {/each}
              {:else}
                {#each QUALITY_PRESETS as q (q.value)}
                  <button
                    type="button"
                    role="menuitemradio"
                    aria-checked={selectedQuality === q.value}
                    class="wt-menu-item"
                    class:selected={selectedQuality === q.value}
                    onclick={() => void selectQuality({ preset: q.value })}
                  >
                    <span>{q.label}</span>
                    {#if selectedQuality === q.value}
                      <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                        <polyline points="20 6 9 17 4 12" />
                      </svg>
                    {/if}
                  </button>
                {/each}
                {#if playerModeYoutube}
                  <div class="wt-menu-note">YouTube kaliteyi otomatik yönetebilir</div>
                {/if}
              {/if}
            </div>
          {/if}
        </div>

        <label class="wt-vol">
          <Icon name="volume" size={14} />
          <input type="range" min="0" max="100" value={Math.round(volume * 100)}
            oninput={(e) => setVolume(Number((e.currentTarget as HTMLInputElement).value) / 100)} />
          <b>%{Math.round(volume * 100)}</b>
        </label>
      </div>
    </div>
  {/if}
</div>

<style>
  .wt {
    width: 100%;
    height: 100%;
    min-height: 0;
    min-width: 0;
    position: relative;
    display: flex;
    flex-direction: column;
    background: #000000;
    border: 1px solid rgba(255, 255, 255, 0.08);
    border-radius: 12px;
    overflow: hidden;
    isolation: isolate;
    color: #d1d5db;
  }

  /* Empty Activity State */
  .wt-empty-stage {
    position: relative;
    flex: 1;
    min-height: 0;
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    overflow-y: auto;
    background: radial-gradient(circle at 50% 35%, rgba(16, 185, 129, 0.09) 0%, rgba(13, 15, 20, 0) 62%), #0d0f14;
  }

  .wt-empty-top-right {
    position: absolute;
    top: 14px;
    right: 16px;
    z-index: 3;
    display: flex;
    align-items: center;
    gap: 10px;
  }

  .wt-close-circle {
    width: 30px;
    height: 30px;
    border-radius: 50%;
    border: 1px solid rgba(255, 255, 255, 0.08);
    background: rgba(255, 255, 255, 0.05);
    color: #b5bac1;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    cursor: pointer;
    transition: background-color 140ms ease, color 140ms ease;
  }
  .wt-close-circle:hover {
    background: rgba(255, 255, 255, 0.12);
    color: #ffffff;
  }

  .wt-empty-hero {
    width: 100%;
    max-width: 700px;
    margin: auto;
    box-sizing: border-box;
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: 10px;
    padding: 20px 24px;
    text-align: center;
  }

  .wt-empty-badge {
    width: 56px;
    height: 56px;
    border-radius: 50%;
    background: rgba(16, 185, 129, 0.12);
    color: #10b981;
    display: flex;
    align-items: center;
    justify-content: center;
    margin-bottom: 4px;
  }

  .wt-empty-hero h3 {
    margin: 0;
    font-size: 20px;
    font-weight: 700;
    color: #f3f4f6;
    letter-spacing: -0.01em;
  }

  .wt-empty-hero p {
    margin: 0 0 8px;
    font-size: 13.5px;
    color: #949ba4;
  }

  .wt-hero-input {
    width: 100%;
    max-width: 520px;
    height: 44px;
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 4px 4px 4px 14px;
    border-radius: 12px;
    background: #181b22;
    border: 1px solid rgba(255, 255, 255, 0.08);
    box-sizing: border-box;
    transition: border-color 150ms ease;
  }
  .wt-hero-input:focus-within {
    border-color: rgba(16, 185, 129, 0.55);
  }
  .wt-hero-input input {
    flex: 1;
    min-width: 0;
    border: none;
    background: transparent;
    color: #f3f4f6;
    font-size: 13px;
    outline: none;
  }
  .wt-hero-input button {
    height: 36px;
    padding: 0 18px;
    border-radius: 9px;
    border: none;
    background: #10b981;
    color: #090b0e;
    font-size: 13px;
    font-weight: 600;
    cursor: pointer;
    flex-shrink: 0;
    transition: filter 140ms ease, opacity 140ms ease;
  }
  .wt-hero-input button:hover:not(:disabled) {
    filter: brightness(1.08);
  }
  .wt-hero-input button:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  /* Active Video Stage */
  .wt-stage {
    position: relative;
    flex: 1;
    min-height: 0;
    min-width: 0;
    width: 100%;
    height: 100%;
    container-type: size;
    background: #000000;
    display: flex;
    align-items: center;
    justify-content: center;
    overflow: hidden;
  }

  .wt-media-box {
    width: min(100cqw, calc(100cqh * 16 / 9));
    height: min(100cqh, calc(100cqw * 9 / 16));
    max-width: 100%;
    max-height: 100%;
    background: #000000;
    display: flex;
    align-items: center;
    justify-content: center;
    flex: 0 0 auto;
  }

  .wt-player-topbar {
    position: absolute;
    top: 0;
    left: 0;
    right: 0;
    height: 46px;
    padding: 0 14px;
    z-index: 5;
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    background: linear-gradient(180deg, rgba(0, 0, 0, 0.8) 0%, rgba(0, 0, 0, 0) 100%);
    opacity: 0;
    transition: opacity 160ms ease;
    pointer-events: none;
  }
  .wt:hover .wt-player-topbar,
  .wt:focus-within .wt-player-topbar,
  .wt.show-chrome .wt-player-topbar {
    opacity: 1;
    pointer-events: auto;
  }

  .wt-info { display: flex; align-items: center; gap: 8px; min-width: 0; }
  .wt-info strong { font-size: 13px; color: #f3f4f6; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; max-width: 300px; }
  .wt-sync { font-size: 11px; font-weight: 500; color: #9ca3af; white-space: nowrap; }
  .wt-sync.connecting { color: #f59e0b; }
  .wt-sync.ready { color: #10b981; }
  .wt-action-notice {
    font-size: 10.5px;
    color: #e5e7eb;
    background: rgba(255, 255, 255, 0.12);
    padding: 2px 8px;
    border-radius: 999px;
    white-space: nowrap;
  }

  .wt-actions { display: flex; align-items: center; gap: 6px; flex-shrink: 0; }
  .wt-pill-btn {
    height: 28px;
    padding: 0 10px;
    border-radius: 7px;
    border: 1px solid rgba(255, 255, 255, 0.14);
    background: rgba(17, 19, 24, 0.82);
    color: #e5e7eb;
    font-size: 11.5px;
    font-weight: 500;
    display: inline-flex;
    align-items: center;
    gap: 5px;
    cursor: pointer;
    backdrop-filter: blur(8px);
  }
  .wt-pill-btn:hover,
  .wt-pill-btn.active {
    border-color: #10b981;
    color: #ffffff;
  }

  .wt-btn {
    width: 28px;
    height: 28px;
    border: 1px solid rgba(255, 255, 255, 0.14);
    border-radius: 7px;
    background: rgba(17, 19, 24, 0.82);
    color: #d1d5db;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    cursor: pointer;
    backdrop-filter: blur(8px);
  }
  .wt-btn:hover { color: #10b981; border-color: #10b981; }
  .wt-btn.danger:hover { color: #f87171; border-color: rgba(248, 113, 113, 0.65); }

  .wt-change-url-popover {
    position: absolute;
    top: 48px;
    right: 14px;
    width: min(460px, calc(100% - 28px));
    z-index: 6;
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 6px;
    border-radius: 10px;
    background: rgba(17, 19, 24, 0.94);
    border: 1px solid rgba(255, 255, 255, 0.12);
    box-shadow: 0 12px 28px rgba(0, 0, 0, 0.55);
    backdrop-filter: blur(12px);
  }
  .wt-change-url-popover input {
    flex: 1;
    min-width: 0;
    height: 32px;
    border-radius: 7px;
    border: 1px solid rgba(255, 255, 255, 0.08);
    background: #0e1116;
    color: #f3f4f6;
    padding: 0 10px;
    font-size: 12.5px;
    outline: none;
  }
  .wt-change-url-popover button {
    height: 32px;
    padding: 0 14px;
    border-radius: 7px;
    border: none;
    background: #10b981;
    color: #090b0e;
    font-size: 12px;
    font-weight: 600;
    cursor: pointer;
  }
  .wt-change-url-popover button:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .wt-error {
    width: 100%;
    max-width: 520px;
    font-size: 12px;
    color: #fbbf24;
    background: rgba(245, 158, 11, 0.12);
    border: 1px solid rgba(245, 158, 11, 0.3);
    border-radius: 8px;
    padding: 8px 12px;
    box-sizing: border-box;
  }
  .wt-error-floating {
    position: absolute;
    bottom: 12px;
    left: 50%;
    transform: translateX(-50%);
    z-index: 6;
  }

  .wt-video,
  .wt-frame {
    width: 100%;
    height: 100%;
    display: block;
    border: 0;
    background: #000000;
    object-fit: contain;
  }

  .wt-controls {
    position: relative;
    z-index: 20;
    width: 100%;
    box-sizing: border-box;
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    height: 44px;
    padding: 0 12px;
    background: rgba(18, 20, 24, 0.92);
    border-top: 1px solid rgba(255, 255, 255, 0.06);
    flex-shrink: 0;
    overflow: visible;
  }

  .wt-ctrl-left,
  .wt-ctrl-right {
    display: flex;
    align-items: center;
    gap: 4px;
  }

  .wt-ctrl-icon {
    width: 32px;
    height: 32px;
    border: none;
    border-radius: 8px;
    background: transparent;
    color: #dbdee1;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    cursor: pointer;
    transition: background-color 130ms ease, color 130ms ease;
  }
  .wt-ctrl-icon.primary {
    width: 34px;
    height: 34px;
    color: #ffffff;
  }
  .wt-ctrl-icon:hover {
    background: rgba(255, 255, 255, 0.1);
    color: #ffffff;
  }

  .wt-pop-anchor {
    position: relative;
    display: inline-flex;
    align-items: center;
  }

  .wt-ctrl-pill {
    height: 32px;
    padding: 0 9px;
    border: none;
    border-radius: 8px;
    background: transparent;
    color: #dbdee1;
    font-size: 12.5px;
    font-weight: 600;
    display: inline-flex;
    align-items: center;
    gap: 5px;
    cursor: pointer;
    transition: background-color 130ms ease, color 130ms ease;
  }
  .wt-ctrl-pill:hover,
  .wt-ctrl-pill.open {
    background: rgba(255, 255, 255, 0.1);
    color: #ffffff;
  }

  .wt-menu-pop {
    position: absolute;
    bottom: calc(100% + 8px);
    right: 0;
    min-width: 112px;
    padding: 6px;
    border-radius: 10px;
    background: #181b22;
    border: 1px solid rgba(255, 255, 255, 0.1);
    box-shadow: 0 12px 30px rgba(0, 0, 0, 0.55);
    z-index: 25;
    display: flex;
    flex-direction: column;
    gap: 2px;
  }

  .wt-quality-pop {
    min-width: 170px;
  }

  .wt-menu-item {
    width: 100%;
    height: 30px;
    padding: 0 9px;
    border: none;
    border-radius: 6px;
    background: transparent;
    color: #d1d5db;
    font-size: 12.5px;
    font-weight: 500;
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    cursor: pointer;
    text-align: left;
  }
  .wt-menu-item:hover {
    background: rgba(255, 255, 255, 0.08);
    color: #ffffff;
  }
  .wt-menu-item.selected {
    color: #10b981;
    font-weight: 600;
  }

  .wt-menu-note {
    margin-top: 4px;
    padding: 6px 8px 3px;
    border-top: 1px solid rgba(255, 255, 255, 0.06);
    font-size: 10.5px;
    line-height: 1.3;
    color: #9ca3af;
  }

  .wt-vol { display: flex; align-items: center; gap: 6px; margin-left: 6px; color: #dbdee1; }
  .wt-vol input { width: 82px; accent-color: #10b981; cursor: pointer; }
  .wt-vol b { font-size: 11px; color: #e5e7eb; min-width: 32px; font-weight: 600; }
</style>



