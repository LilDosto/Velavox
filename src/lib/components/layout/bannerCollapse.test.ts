import { describe, expect, it } from 'vitest';
import {
  BANNER_COLLAPSE_ENTER_PX,
  BANNER_COLLAPSE_EXIT_PX,
  BANNER_COLLAPSE_MIN_OVERFLOW,
  computeBannerCollapsed,
} from './bannerCollapse';

describe('computeBannerCollapsed', () => {
  it('stays expanded when there is no space banner', () => {
    expect(
      computeBannerCollapsed({
        hasSpaceBanner: false,
        currentlyCollapsed: true,
        scrollTop: 200,
        scrollHeight: 1000,
        clientHeight: 400,
      }),
    ).toBe(false);
  });

  it('never collapses when scrollable overflow is too small (prevents scroll-loop flicker)', () => {
    expect(
      computeBannerCollapsed({
        hasSpaceBanner: true,
        currentlyCollapsed: false,
        scrollTop: BANNER_COLLAPSE_ENTER_PX + 20,
        scrollHeight: 500 + BANNER_COLLAPSE_MIN_OVERFLOW,
        clientHeight: 500,
      }),
    ).toBe(false);
  });

  it('collapses only above enter threshold with sufficient overflow, and keeps hysteresis inside deadband', () => {
    expect(
      computeBannerCollapsed({
        hasSpaceBanner: true,
        currentlyCollapsed: false,
        scrollTop: BANNER_COLLAPSE_ENTER_PX,
        scrollHeight: 800,
        clientHeight: 500,
      }),
    ).toBe(false);

    expect(
      computeBannerCollapsed({
        hasSpaceBanner: true,
        currentlyCollapsed: false,
        scrollTop: BANNER_COLLAPSE_ENTER_PX + 1,
        scrollHeight: 800,
        clientHeight: 500,
      }),
    ).toBe(true);

    // Deadband between exit (12) and enter (56): remains collapsed even if
    // overflow clamped scrollTop down slightly.
    expect(
      computeBannerCollapsed({
        hasSpaceBanner: true,
        currentlyCollapsed: true,
        scrollTop: 28,
        scrollHeight: 540,
        clientHeight: 500,
      }),
    ).toBe(true);

    // Only expands once scrolled back near the top (< exit threshold).
    expect(
      computeBannerCollapsed({
        hasSpaceBanner: true,
        currentlyCollapsed: true,
        scrollTop: BANNER_COLLAPSE_EXIT_PX - 1,
        scrollHeight: 540,
        clientHeight: 500,
      }),
    ).toBe(false);
  });
});
