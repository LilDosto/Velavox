export const BANNER_COLLAPSE_MIN_OVERFLOW = 140;
export const BANNER_COLLAPSE_ENTER_PX = 56;
export const BANNER_COLLAPSE_EXIT_PX = 12;

export interface BannerCollapseInput {
  hasSpaceBanner: boolean;
  currentlyCollapsed: boolean;
  scrollTop: number;
  scrollHeight: number;
  clientHeight: number;
}

/**
 * Compute whether the space banner hero should be collapsed using scroll
 * hysteresis and a minimum overflow guard so collapsing the banner does not
 * shrink the viewport overflow below the collapse threshold and oscillate.
 */
export function computeBannerCollapsed(input: BannerCollapseInput): boolean {
  if (!input.hasSpaceBanner) return false;
  if (input.currentlyCollapsed) {
    return input.scrollTop >= BANNER_COLLAPSE_EXIT_PX;
  }
  const overflow = input.scrollHeight - input.clientHeight;
  if (overflow <= BANNER_COLLAPSE_MIN_OVERFLOW) {
    return false;
  }
  return input.scrollTop > BANNER_COLLAPSE_ENTER_PX;
}
