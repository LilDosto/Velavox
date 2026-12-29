import { describe, expect, it } from 'vitest';
import {
  SEEK_COOLDOWN_MS,
  YT_STATE,
  classifyYoutubeBridgeEvent,
  computeExpectedTime,
  createRemoteSyncGuard,
  evaluateDriftAction,
  evaluateIncomingVersion,
  interpolateLocalTime,
} from './watchTogetherSync';

describe('watchTogetherSync', () => {
  describe('echo suppression (createRemoteSyncGuard)', () => {
    it('suppresses programmatic play/pause/seek/open echoes inside guard window and allows later user input', () => {
      const guard = createRemoteSyncGuard();
      const t0 = 10_000;

      guard.armProgrammatic('play', { playing: true }, t0);
      expect(guard.shouldSuppress('play', { playing: true }, t0 + 400)).toBe(true);
      // Outside the guard window, user interaction broadcasts normally.
      expect(guard.shouldSuppress('play', { playing: true }, t0 + 2000)).toBe(false);

      // Remote seek suppresses transient pause/play pairs emitted by YouTube during seek.
      guard.armProgrammatic('seek', { time: 120 }, t0 + 3000);
      expect(guard.shouldSuppress('pause', { playing: false }, t0 + 3500)).toBe(true);
      expect(guard.shouldSuppress('play', { playing: true }, t0 + 3900)).toBe(true);
      expect(guard.shouldSuppress('seek', { time: 121 }, t0 + 4100)).toBe(true);
      // A far user seek (> 2.5s away from target) is still recognized.
      expect(guard.shouldSuppress('seek', { time: 300 }, t0 + 4100)).toBe(false);
      // Flagged programmatic events from iframe bridge are always suppressed.
      expect(guard.shouldSuppress('pause', { playing: false, programmatic: true }, t0 + 99_000)).toBe(true);
    });

    it('blocks all local broadcasts while awaiting initial sync for a late joiner', () => {
      const guard = createRemoteSyncGuard();
      guard.setAwaitingInitialSync(true);
      expect(guard.shouldSuppress('play', { playing: true }, 1000)).toBe(true);
      expect(guard.shouldSuppress('pause', { playing: false }, 1000)).toBe(true);
      expect(guard.shouldSuppress('seek', { time: 0 }, 1000)).toBe(true);
      guard.setAwaitingInitialSync(false);
      expect(guard.shouldSuppress('pause', { playing: false }, 1000)).toBe(false);
    });
  });

  describe('smart drift management & expectedTime math', () => {
    it('computes expectedTime with playbackRate and receiver-local arrival time (immune to clock skew)', () => {
      // Playing at 1.5x, 10s elapsed since local receipt -> advances 15s even past 5s clamp.
      expect(
        computeExpectedTime({
          position: 100,
          playing: true,
          playbackRate: 1.5,
          receivedAtMs: 50_000,
          nowMs: 60_000,
        }),
      ).toBeCloseTo(115, 5);

      // Paused keeps exact position regardless of elapsed time.
      expect(
        computeExpectedTime({
          position: 100,
          playing: false,
          playbackRate: 2,
          receivedAtMs: 50_000,
          nowMs: 90_000,
        }),
      ).toBe(100);

      // Local interpolation smoothes 500ms ticks while playing and freezes while buffering.
      expect(
        interpolateLocalTime({
          reportedTime: 40,
          reportedAtMs: 1000,
          playing: true,
          buffering: false,
          playbackRate: 1,
          nowMs: 1400,
        }),
      ).toBeCloseTo(40.4, 5);
      expect(
        interpolateLocalTime({
          reportedTime: 40,
          reportedAtMs: 1000,
          playing: true,
          buffering: true,
          playbackRate: 1,
          nowMs: 1400,
        }),
      ).toBe(40);
    });

    it('never seeks below 1.5s, nudges HTML5 in [1.5s, 2.0s), and enforces 3.5s cooldown on >= 2.0s seeks', () => {
      // < 1.5s drift -> no seek, keep base rate
      expect(
        evaluateDriftAction({
          localTime: 50.0,
          targetTime: 51.4,
          playing: true,
          baseRate: 1,
          isYoutube: true,
          lastAutoSeekAtMs: 0,
          nowMs: 10_000,
        }).kind,
      ).toBe('none');

      // 1.7s drift on YouTube -> no seek & no fractional rate nudge
      expect(
        evaluateDriftAction({
          localTime: 50.0,
          targetTime: 51.7,
          playing: true,
          baseRate: 1,
          isYoutube: true,
          lastAutoSeekAtMs: 0,
          nowMs: 10_000,
        }).kind,
      ).toBe('none');

      // 1.7s drift on HTML5 <video> -> gentle +5% catch-up nudge
      const htmlNudge = evaluateDriftAction({
        localTime: 50.0,
        targetTime: 51.7,
        playing: true,
        baseRate: 1,
        isYoutube: false,
        lastAutoSeekAtMs: 0,
        nowMs: 10_000,
      });
      expect(htmlNudge.kind).toBe('rate_nudge');
      expect(htmlNudge.targetRate).toBeCloseTo(1.05, 3);

      // >= 2.0s drift -> seek when cooldown elapsed, block during cooldown
      const firstSeek = evaluateDriftAction({
        localTime: 50.0,
        targetTime: 52.5,
        playing: true,
        baseRate: 1,
        isYoutube: true,
        lastAutoSeekAtMs: 10_000 - SEEK_COOLDOWN_MS,
        nowMs: 10_000,
      });
      expect(firstSeek.kind).toBe('seek');

      const blockedSeek = evaluateDriftAction({
        localTime: 50.0,
        targetTime: 53.0,
        playing: true,
        baseRate: 1,
        isYoutube: true,
        lastAutoSeekAtMs: 10_000,
        nowMs: 12_000,
      });
      expect(blockedSeek.kind).toBe('none');
    });
  });

  describe('buffering isolation (classifyYoutubeBridgeEvent)', () => {
    it('never emits local_pause on BUFFERING and re-aligns locally on recovery', () => {
      expect(
        classifyYoutubeBridgeEvent({
          playerState: YT_STATE.BUFFERING,
          buffering: true,
          reason: 'stateChange',
          reportedTime: 42,
          interpolatedLocalTime: 42,
          wasPlaying: true,
          wasBuffering: false,
          suppressedPlay: false,
          suppressedPause: false,
          suppressedSeek: false,
        }),
      ).toEqual({ action: 'buffering' });

      // Recovering from BUFFERING -> PLAYING must NOT broadcast local_play.
      expect(
        classifyYoutubeBridgeEvent({
          playerState: YT_STATE.PLAYING,
          buffering: false,
          reason: 'stateChange',
          reportedTime: 42,
          interpolatedLocalTime: 42,
          wasPlaying: true,
          wasBuffering: true,
          suppressedPlay: false,
          suppressedPause: false,
          suppressedSeek: false,
        }),
      ).toEqual({ action: 'buffer_recovered' });

      // Real user pause (concrete PAUSED, not buffering, not suppressed) broadcasts.
      expect(
        classifyYoutubeBridgeEvent({
          playerState: YT_STATE.PAUSED,
          buffering: false,
          reason: 'stateChange',
          reportedTime: 42,
          interpolatedLocalTime: 42,
          wasPlaying: true,
          wasBuffering: false,
          suppressedPlay: false,
          suppressedPause: false,
          suppressedSeek: false,
        }),
      ).toEqual({ action: 'local_pause' });
    });

    it('detects manual iframe seeks >= 2.2s and ignores legacy unstated ticks', () => {
      expect(
        classifyYoutubeBridgeEvent({
          playerState: YT_STATE.PLAYING,
          buffering: false,
          reason: 'tick',
          reportedTime: 90,
          interpolatedLocalTime: 60,
          wasPlaying: true,
          wasBuffering: false,
          suppressedPlay: false,
          suppressedPause: false,
          suppressedSeek: false,
        }),
      ).toEqual({ action: 'local_seek', time: 90 });

      expect(
        classifyYoutubeBridgeEvent({
          playerState: undefined,
          reason: 'stateChange',
          reportedTime: 60,
          interpolatedLocalTime: 60,
          wasPlaying: true,
          wasBuffering: false,
          suppressedPlay: false,
          suppressedPause: false,
          suppressedSeek: false,
        }),
      ).toEqual({ action: 'ignore' });
    });
  });

  describe('monotonic ordering & conflict resolution (evaluateIncomingVersion)', () => {
    it('rejects closed sessions and stale seq packets, treats same-seq heartbeat as drift-only', () => {
      const closed = new Set(['wt-old']);
      const cur = { sessionId: 'wt-1', seq: 5, updatedAt: 1000, actorId: 'user-b' };

      expect(
        evaluateIncomingVersion(
          cur,
          { sessionId: 'wt-old', seq: 99, updatedAt: 9999, actorId: 'user-z', url: 'https://youtu.be/x' },
          closed,
        ),
      ).toBe('ignore');

      expect(
        evaluateIncomingVersion(
          cur,
          { sessionId: 'wt-1', seq: 4, updatedAt: 9999, actorId: 'user-z' },
          closed,
        ),
      ).toBe('ignore');

      expect(
        evaluateIncomingVersion(
          cur,
          { sessionId: 'wt-1', seq: 5, updatedAt: 2000, actorId: 'user-a', isHeartbeat: true },
          closed,
        ),
      ).toBe('heartbeat_drift_only');

      // Concurrent explicit actions with equal seq tie-break deterministically on (updatedAt, actorId).
      expect(
        evaluateIncomingVersion(
          cur,
          { sessionId: 'wt-1', seq: 5, updatedAt: 1000, actorId: 'user-a' },
          closed,
        ),
      ).toBe('ignore');
      expect(
        evaluateIncomingVersion(
          cur,
          { sessionId: 'wt-1', seq: 5, updatedAt: 1000, actorId: 'user-c' },
          closed,
        ),
      ).toBe('accept');

      // Late joiner (seq=0) accepts host heartbeat (seq=5) to hydrate.
      expect(
        evaluateIncomingVersion(
          { sessionId: '', seq: 0, updatedAt: 0, actorId: '' },
          { sessionId: 'wt-1', seq: 5, updatedAt: 1000, actorId: 'user-a', isHeartbeat: true, url: 'https://youtu.be/abc' },
          closed,
        ),
      ).toBe('accept');
    });
  });
});
