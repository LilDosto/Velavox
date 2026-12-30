import { describe, expect, it } from 'vitest';
import {
  findScreenSharePublications,
  isLiveScreenVideoPublication,
  isLowScreenTrackPublication,
  isOwnScreenPublisher,
  isScreenPublisherIdentity,
  normalizeVoiceParticipantId,
  resolveScreenPublisherDisplayName,
  screenPublisherOwnerId,
  SecondaryLayerRequesterRegistry,
} from './nativeScreenShare';

describe('nativeScreenShare helpers', () => {
  it('detects screen:<userId> companion identities strictly', () => {
    expect(isScreenPublisherIdentity('screen:user-1')).toBe(true);
    expect(isScreenPublisherIdentity('user-1')).toBe(false);
    expect(isScreenPublisherIdentity('bot-abc')).toBe(false);
    expect(isScreenPublisherIdentity(null)).toBe(false);
    expect(isScreenPublisherIdentity(undefined)).toBe(false);
  });

  it('extracts owner user id from identity or metadata', () => {
    expect(screenPublisherOwnerId('screen:user-42')).toBe('user-42');
    expect(screenPublisherOwnerId('screen:')).toBeNull();
    expect(
      screenPublisherOwnerId(
        'custom-id',
        JSON.stringify({ kind: 'screen_publisher', owner_user_id: 'user-99' }),
      ),
    ).toBe('user-99');
    expect(screenPublisherOwnerId('user-1', '{"kind":"other"}')).toBeNull();
    expect(screenPublisherOwnerId('user-1', 'not-json')).toBeNull();
  });

  it('identifies own companion publisher and never confuses other users', () => {
    expect(isOwnScreenPublisher('screen:me-1', 'me-1')).toBe(true);
    expect(isOwnScreenPublisher('screen:other-2', 'me-1')).toBe(false);
    expect(isOwnScreenPublisher('me-1', 'me-1')).toBe(false);
    expect(isOwnScreenPublisher('screen:me-1', null)).toBe(false);
    expect(
      isOwnScreenPublisher(
        'sidecar',
        'me-1',
        JSON.stringify({ kind: 'screen_publisher', owner_user_id: 'me-1' }),
      ),
    ).toBe(true);
  });

  it('normalizes companion and bot identities to owner voice participant key', () => {
    expect(normalizeVoiceParticipantId('screen:user-2')).toBe('user-2');
    expect(normalizeVoiceParticipantId('bot-123')).toBe('123');
    expect(normalizeVoiceParticipantId('user-7')).toBe('user-7');
    expect(normalizeVoiceParticipantId(null)).toBe('');
  });

  it('resolves owner display name from human participants list', () => {
    expect(
      resolveScreenPublisherDisplayName(
        { identity: 'screen:u-2', name: 'Ali (Screen)' },
        [{ userId: 'u-2', name: 'Ali Kaya' }],
      ),
    ).toBe('Ali Kaya');

    expect(
      resolveScreenPublisherDisplayName({ identity: 'screen:u-3', name: 'Veli (Screen)' }, []),
    ).toBe('Veli');

    expect(resolveScreenPublisherDisplayName({ identity: 'screen:u-4' }, [])).toBe('u-4');
  });

  it('distinguishes primary screen and on-demand screen-low publications', () => {
    const primary = { source: 'screen_share', trackName: 'screen' };
    const low = { source: 'screen_share', trackName: 'screen-low' };
    const cam = { source: 'camera', trackName: 'camera' };
    expect(isLowScreenTrackPublication(low)).toBe(true);
    expect(isLowScreenTrackPublication(primary)).toBe(false);
    expect(isLowScreenTrackPublication(null)).toBe(false);

    const found = findScreenSharePublications({
      videoTrackPublications: new Map([
        ['c', cam],
        ['l', low],
        ['p', primary],
      ]),
    });
    expect(found.primary).toBe(primary);
    expect(found.low).toBe(low);
  });

  it('aggregates secondary layer requests choosing lowest profile and expiring stale viewers', () => {
    const reg = new SecondaryLayerRequesterRegistry();
    expect(reg.resolveTarget()).toEqual({ enabled: false, maxHeight: null, fps: null });

    reg.upsert('viewer-a', '720p30', 1_000);
    expect(reg.resolveTarget()).toEqual({ enabled: true, maxHeight: 720, fps: 30 });

    reg.upsert('viewer-b', '480p30', 2_000);
    expect(reg.resolveTarget()).toEqual({ enabled: true, maxHeight: 480, fps: 30 });

    expect(reg.remove('viewer-b')).toBe(true);
    expect(reg.resolveTarget()).toEqual({ enabled: true, maxHeight: 720, fps: 30 });

    // Stale entry expires at 45 s TTL
    expect(reg.prune(47_000)).toBe(true);
    expect(reg.resolveTarget()).toEqual({ enabled: false, maxHeight: null, fps: null });
  });

  it('rejects audio-only, muted, and ended tracks in isLiveScreenVideoPublication', () => {
    expect(isLiveScreenVideoPublication(null)).toBe(false);
    expect(
      isLiveScreenVideoPublication({ source: 'screen_share_audio', kind: 'audio', isMuted: false }),
    ).toBe(false);
    expect(
      isLiveScreenVideoPublication({ source: 'screen_share', kind: 'audio', isMuted: false }),
    ).toBe(false);
    expect(
      isLiveScreenVideoPublication({ source: 'screen_share', kind: 'video', isMuted: true }),
    ).toBe(false);
    expect(
      isLiveScreenVideoPublication({
        source: 'screen_share',
        kind: 'video',
        isMuted: false,
        track: { kind: 'video', mediaStreamTrack: { readyState: 'ended' } },
      }),
    ).toBe(false);
    expect(
      isLiveScreenVideoPublication({
        source: 'screen_share',
        kind: 'video',
        isMuted: false,
        track: { kind: 'video', mediaStreamTrack: { readyState: 'live' } },
      }),
    ).toBe(true);
  });
});
