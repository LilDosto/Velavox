import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  cancelPendingTrackDetach,
  completeTrackAttach,
  flushAllPendingTrackDetaches,
  getPendingTrackDetachCount,
  scheduleTrackDetach,
} from './videoTrackHandoff';

function fakeTrack() {
  return {
    detach: vi.fn(),
    stop: vi.fn(),
  };
}

function fakeVideoEl() {
  return { srcObject: { mock: true } } as unknown as HTMLVideoElement;
}

describe('videoTrackHandoff (K6)', () => {
  afterEach(() => {
    flushAllPendingTrackDetaches();
    vi.useRealTimers();
  });

  it('defers detach across Voice <-> PiP handoff and flushes old element immediately on new attach without stop()', () => {
    vi.useFakeTimers();
    const track = fakeTrack();
    const oldEl = fakeVideoEl();
    const newEl = fakeVideoEl();

    scheduleTrackDetach(track, oldEl, 150);
    expect(track.detach).not.toHaveBeenCalled();
    expect(getPendingTrackDetachCount()).toBe(1);

    // New PiP element attaches 30 ms later: old element flushes immediately so zero orphans remain.
    vi.advanceTimersByTime(30);
    completeTrackAttach(track, newEl);
    expect(track.detach).toHaveBeenCalledTimes(1);
    expect(track.detach).toHaveBeenCalledWith(oldEl);
    expect(oldEl.srcObject).toBeNull();
    expect(track.stop).not.toHaveBeenCalled();
    expect(getPendingTrackDetachCount()).toBe(0);
  });

  it('cancels pending detach if same element re-attaches quickly', () => {
    vi.useFakeTimers();
    const track = fakeTrack();
    const el = fakeVideoEl();

    scheduleTrackDetach(track, el, 150);
    cancelPendingTrackDetach(track, el);
    vi.advanceTimersByTime(300);

    expect(track.detach).not.toHaveBeenCalled();
    expect(track.stop).not.toHaveBeenCalled();
    expect(getPendingTrackDetachCount()).toBe(0);
  });
});
