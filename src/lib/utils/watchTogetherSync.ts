/**
 * Pure Watch Together synchronization logic (framework-free & unit-testable).
 *
 * Solves the 5 core Watch Together stability bugs:
 * 1. Echo feedback loops (remote play/pause/seek triggering local re-broadcasts)
 * 2. Aggressive drift seeking (< 1.5s seekTo thrash & back-to-back rebuffering)
 * 3. Buffering storms (YT BUFFERING / HTML5 waiting broadcast as PAUSED)
 * 4. Out-of-order / stale packets & Windows clock skew across peers
 * 5. Late joiner / reconnect overwriting room state with empty t=0 state
 */

export const DRIFT_IGNORE_SEC = 1.5;
export const DRIFT_SEEK_SEC = 2.0;
export const EXPLICIT_SEEK_THRESHOLD_SEC = 0.8;
export const SEEK_COOLDOWN_MS = 3500;
export const SOFT_RATE_NUDGE = 0.05;
export const ECHO_GUARD_MS = 1600;
export const SEEK_ECHO_GUARD_MS = 2600;
export const YOUTUBE_MANUAL_SEEK_DELTA_SEC = 2.2;

export const YT_STATE = {
  UNSTARTED: -1,
  ENDED: 0,
  PLAYING: 1,
  PAUSED: 2,
  BUFFERING: 3,
  CUED: 5,
} as const;

export type SyncEventKind = 'play' | 'pause' | 'seek' | 'rate' | 'open';

export interface SyncVersion {
  sessionId: string;
  seq: number;
  updatedAt: number;
  actorId: string;
}

export interface IncomingVersion extends SyncVersion {
  isHeartbeat?: boolean;
  url?: string;
}

export type VersionDecision = 'accept' | 'ignore' | 'heartbeat_drift_only';

/**
 * Monotonic version ordering + deterministic conflict tie-breaking.
 * - Closed sessions are always ignored.
 * - Same session, lower seq -> ignore.
 * - Same session, equal seq + heartbeat -> drift-only (never clobbers playing/rate/seq).
 * - Same session, equal seq + explicit action -> tie-break by (updatedAt, actorId).
 * - Higher seq (including late joiner at seq=0 receiving host heartbeat seq>0) -> accept.
 * - Different open session with non-empty URL -> accept.
 */
export function evaluateIncomingVersion(
  cur: SyncVersion,
  incoming: IncomingVersion,
  closedSessions: ReadonlySet<string>,
): VersionDecision {
  const incomingSid = incoming.sessionId.trim();
  if (incomingSid && closedSessions.has(incomingSid)) {
    return 'ignore';
  }

  if (incomingSid && cur.sessionId && incomingSid === cur.sessionId) {
    if (incoming.seq < cur.seq) {
      return 'ignore';
    }
    if (incoming.seq === cur.seq) {
      if (incoming.isHeartbeat) {
        return 'heartbeat_drift_only';
      }
      if (incoming.updatedAt > cur.updatedAt) {
        return 'accept';
      }
      if (incoming.updatedAt === cur.updatedAt && incoming.actorId > cur.actorId) {
        return 'accept';
      }
      return 'ignore';
    }
    return 'accept';
  }

  // Different session: require a non-empty URL so stray metadata cannot wipe an active session.
  if (!incoming.url || !incoming.url.trim()) {
    return cur.sessionId ? 'ignore' : 'heartbeat_drift_only';
  }
  return 'accept';
}

/**
 * Compute authoritative expected playback position using the receiver's local
 * arrival timestamp (`receivedAtMs`) so Windows clock skew between peers can
 * never push the video backward or forward.
 */
export function computeExpectedTime(input: {
  position: number;
  playing: boolean;
  playbackRate: number;
  receivedAtMs: number;
  nowMs: number;
}): number {
  const base = Number.isFinite(input.position) ? Math.max(0, input.position) : 0;
  if (!input.playing) {
    return base;
  }
  const rate = Number.isFinite(input.playbackRate) && input.playbackRate > 0 ? input.playbackRate : 1;
  const elapsedSec = Math.max(0, (input.nowMs - input.receivedAtMs) / 1000);
  return Math.max(0, base + elapsedSec * rate);
}

/**
 * Smooth out YouTube's 500ms tick quantization so drift checks do not oscillate.
 */
export function interpolateLocalTime(input: {
  reportedTime: number;
  reportedAtMs: number;
  playing: boolean;
  buffering: boolean;
  playbackRate: number;
  nowMs: number;
}): number {
  const base = Number.isFinite(input.reportedTime) ? Math.max(0, input.reportedTime) : 0;
  if (!input.playing || input.buffering || input.reportedAtMs <= 0) {
    return base;
  }
  const rate = Number.isFinite(input.playbackRate) && input.playbackRate > 0 ? input.playbackRate : 1;
  const elapsedSec = Math.min(2, Math.max(0, (input.nowMs - input.reportedAtMs) / 1000));
  return Math.max(0, base + elapsedSec * rate);
}

export interface DriftDecision {
  kind: 'none' | 'seek' | 'rate_nudge';
  targetTime: number;
  targetRate: number;
  drift: number;
}

/**
 * Smart drift correction:
 * - `< 1.5s`: never seek (restore nominal rate if nudged).
 * - `[1.5s, 2.0s)`: soft ±5% playbackRate nudge for HTML5 `<video>` while playing;
 *   no-op for YouTube iframe whose discrete rate list drops fractional nudges.
 * - `>= 2.0s`: seek subject to `3.5s` cooldown (bypassed for explicit seeks,
 *   initial join alignment, and one-shot post-buffer recovery).
 */
export function evaluateDriftAction(input: {
  localTime: number;
  targetTime: number;
  playing: boolean;
  baseRate: number;
  isYoutube: boolean;
  isExplicitSeek?: boolean;
  isInitialSync?: boolean;
  isPostBufferRealign?: boolean;
  lastAutoSeekAtMs: number;
  nowMs: number;
}): DriftDecision {
  const baseRate = Number.isFinite(input.baseRate) && input.baseRate > 0 ? input.baseRate : 1;
  const targetTime = Math.max(0, input.targetTime);
  const drift = Math.abs(input.localTime - targetTime);

  if (input.isExplicitSeek) {
    return {
      kind: drift >= EXPLICIT_SEEK_THRESHOLD_SEC ? 'seek' : 'none',
      targetTime,
      targetRate: baseRate,
      drift,
    };
  }

  if (input.isInitialSync) {
    const shouldSeek = targetTime > 0.5 && drift >= EXPLICIT_SEEK_THRESHOLD_SEC;
    return {
      kind: shouldSeek ? 'seek' : 'none',
      targetTime,
      targetRate: baseRate,
      drift,
    };
  }

  if (input.isPostBufferRealign) {
    return {
      kind: drift >= DRIFT_SEEK_SEC ? 'seek' : 'none',
      targetTime,
      targetRate: baseRate,
      drift,
    };
  }

  if (drift < DRIFT_IGNORE_SEC) {
    return { kind: 'none', targetTime, targetRate: baseRate, drift };
  }

  if (drift >= DRIFT_SEEK_SEC) {
    const cooldownElapsed = input.nowMs - input.lastAutoSeekAtMs >= SEEK_COOLDOWN_MS;
    if (cooldownElapsed) {
      return { kind: 'seek', targetTime, targetRate: baseRate, drift };
    }
    return { kind: 'none', targetTime, targetRate: baseRate, drift };
  }

  // Soft nudge band: 1.5s <= drift < 2.0s
  if (!input.isYoutube && input.playing) {
    const multiplier = input.localTime < targetTime ? 1 + SOFT_RATE_NUDGE : 1 - SOFT_RATE_NUDGE;
    const nudged = Math.round(baseRate * multiplier * 1000) / 1000;
    return { kind: 'rate_nudge', targetTime, targetRate: nudged, drift };
  }

  return { kind: 'none', targetTime, targetRate: baseRate, drift };
}

interface GuardWindow {
  untilMs: number;
  expectedPlaying?: boolean;
  expectedTime?: number;
  expectedRate?: number;
  kind: SyncEventKind;
}

/**
 * Echo suppression guard tracking programmatic remote/local commands and
 * blocking late-joiner broadcasts before initial state hydration completes.
 */
export function createRemoteSyncGuard() {
  let awaitingInitialSync = false;
  let windows: GuardWindow[] = [];

  function prune(nowMs: number): void {
    windows = windows.filter((w) => nowMs < w.untilMs);
  }

  return {
    get awaitingInitialSync(): boolean {
      return awaitingInitialSync;
    },

    setAwaitingInitialSync(value: boolean): void {
      awaitingInitialSync = value;
    },

    armProgrammatic(
      kind: SyncEventKind,
      expected: { playing?: boolean; time?: number; rate?: number },
      nowMs: number,
    ): void {
      prune(nowMs);
      const duration = kind === 'seek' || kind === 'open' ? SEEK_ECHO_GUARD_MS : ECHO_GUARD_MS;
      windows.push({
        untilMs: nowMs + duration,
        expectedPlaying: expected.playing,
        expectedTime: expected.time,
        expectedRate: expected.rate,
        kind,
      });
    },

    shouldSuppress(
      eventKind: 'play' | 'pause' | 'seek' | 'rate',
      observed: { playing?: boolean; time?: number; rate?: number; programmatic?: boolean },
      nowMs: number,
    ): boolean {
      if (awaitingInitialSync) {
        return true;
      }
      if (observed.programmatic) {
        return true;
      }
      prune(nowMs);
      for (const w of windows) {
        if (w.kind === 'open') {
          return true;
        }
        if (eventKind === 'play' || eventKind === 'pause') {
          // A seek in YouTube often briefly emits pause/play pairs.
          if (w.kind === 'seek') return true;
          if (w.expectedPlaying !== undefined && observed.playing === w.expectedPlaying) {
            return true;
          }
          if (w.kind === eventKind) return true;
        } else if (eventKind === 'seek') {
          if (w.kind === 'seek') {
            if (
              w.expectedTime === undefined ||
              observed.time === undefined ||
              Math.abs(observed.time - w.expectedTime) <= 2.5
            ) {
              return true;
            }
          }
        } else if (eventKind === 'rate') {
          if (w.kind === 'rate') {
            if (
              w.expectedRate === undefined ||
              observed.rate === undefined ||
              Math.abs(observed.rate - w.expectedRate) <= 0.02
            ) {
              return true;
            }
          }
        }
      }
      return false;
    },

    reset(): void {
      awaitingInitialSync = false;
      windows = [];
    },
  };
}

export type YoutubeBridgeAction =
  | { action: 'buffering' }
  | { action: 'buffer_recovered' }
  | { action: 'local_play' }
  | { action: 'local_pause' }
  | { action: 'local_seek'; time: number }
  | { action: 'ignore' };

/**
 * Classifies incoming `watch-player.html` postMessage events so buffering never
 * broadcasts PAUSED and programmatic echoes never re-broadcast to the room.
 */
export function classifyYoutubeBridgeEvent(input: {
  playerState?: number;
  buffering?: boolean;
  reason?: string;
  reportedTime: number;
  interpolatedLocalTime: number;
  wasPlaying: boolean;
  wasBuffering: boolean;
  suppressedPlay: boolean;
  suppressedPause: boolean;
  suppressedSeek: boolean;
}): YoutubeBridgeAction {
  const st = input.playerState;

  if (st === YT_STATE.BUFFERING || input.buffering === true) {
    return { action: 'buffering' };
  }

  if (st === YT_STATE.UNSTARTED || st === YT_STATE.CUED || st === YT_STATE.ENDED) {
    return { action: 'ignore' };
  }

  if (st === YT_STATE.PLAYING) {
    if (input.wasBuffering) {
      return { action: 'buffer_recovered' };
    }
    if (input.reason === 'stateChange' && !input.wasPlaying && !input.suppressedPlay) {
      return { action: 'local_play' };
    }
    if (
      !input.suppressedSeek &&
      input.interpolatedLocalTime >= 0 &&
      Math.abs(input.reportedTime - input.interpolatedLocalTime) >= YOUTUBE_MANUAL_SEEK_DELTA_SEC
    ) {
      return { action: 'local_seek', time: input.reportedTime };
    }
    return { action: 'ignore' };
  }

  if (st === YT_STATE.PAUSED) {
    if (
      input.reason === 'stateChange' &&
      input.wasPlaying &&
      !input.wasBuffering &&
      !input.suppressedPause
    ) {
      return { action: 'local_pause' };
    }
    if (
      !input.suppressedSeek &&
      input.interpolatedLocalTime >= 0 &&
      Math.abs(input.reportedTime - input.interpolatedLocalTime) >= YOUTUBE_MANUAL_SEEK_DELTA_SEC
    ) {
      return { action: 'local_seek', time: input.reportedTime };
    }
    return { action: 'ignore' };
  }

  // Legacy bridge compatibility (when `playerState` is absent): ignore passive ticks
  // and never immediately broadcast pause without concrete playerState === 2.
  if (input.reason === 'tick' || st === undefined) {
    return { action: 'ignore' };
  }
  return { action: 'ignore' };
}
