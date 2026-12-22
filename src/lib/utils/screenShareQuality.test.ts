import { describe, it, expect } from 'vitest';
import {
  DEFAULT_SCREEN_SHARE_QUALITY,
  effectiveContentHint,
  effectiveDegradationPreference,
  resolutionToCapture,
  screenShareMaxBitrate,
  qualityLabel,
} from './screenShareQuality';

describe('screenShareQuality', () => {
  it('uses sensible adaptive 1080p30 defaults without choking low links', () => {
    expect(DEFAULT_SCREEN_SHARE_QUALITY).toEqual({
      resolution: '1080p',
      fps: 30,
      contentHint: 'detail',
      audio: true,
      adaptive: true,
    });
  });

  it('pairs detail content with maintain-resolution and motion content with balanced degradation', () => {
    expect(effectiveContentHint({ fps: 15 })).toBe('detail');
    expect(effectiveContentHint({ fps: 30 })).toBe('detail');
    expect(effectiveContentHint({ fps: 60 })).toBe('motion');

    expect(effectiveDegradationPreference({ fps: 15 })).toBe('maintain-resolution');
    expect(effectiveDegradationPreference({ fps: 30 })).toBe('balanced');
    expect(effectiveDegradationPreference({ fps: 60 })).toBe('balanced');
  });

  it('supports 480p, 720p, 1080p, and source capture resolutions and bitrates', () => {
    expect(resolutionToCapture('480p')).toEqual({ width: 854, height: 480 });
    expect(resolutionToCapture('720p')).toEqual({ width: 1280, height: 720 });
    expect(resolutionToCapture('1080p')).toEqual({ width: 1920, height: 1080 });
    expect(resolutionToCapture('source')).toBeUndefined();

    expect(screenShareMaxBitrate('480p', 15)).toBe(700_000);
    expect(screenShareMaxBitrate('720p', 30)).toBe(2_500_000);
    expect(screenShareMaxBitrate('720p', 60)).toBe(4_000_000);
    expect(screenShareMaxBitrate('1080p', 30)).toBe(4_500_000);
    expect(screenShareMaxBitrate('1080p', 60)).toBe(7_000_000);
    expect(screenShareMaxBitrate('source', 60)).toBe(8_500_000);
    expect(qualityLabel({ ...DEFAULT_SCREEN_SHARE_QUALITY, resolution: 'source', fps: 15 })).toBe('Kaynak • 15 FPS');
  });
});
