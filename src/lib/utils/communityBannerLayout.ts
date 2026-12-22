export const COMMUNITY_BANNER_HEIGHT_PX = 135;
export const COMMUNITY_BANNER_EXPORT_SCALE = 5;
export const DEFAULT_CHANNEL_SIDEBAR_WIDTH_PX = 250;

export interface CommunityBannerLayout {
  aspectRatio: number;
  exportWidth: number;
  exportHeight: number;
}

/**
 * Match both the crop preview and PNG export to the actual channel sidebar
 * banner, whose height is fixed while its width follows the resizable sidebar.
 */
export function communityBannerLayout(
  channelSidebarWidth: number,
  bannerHeight = COMMUNITY_BANNER_HEIGHT_PX,
): CommunityBannerLayout {
  const width = Number.isFinite(channelSidebarWidth) && channelSidebarWidth > 0
    ? Math.round(channelSidebarWidth)
    : DEFAULT_CHANNEL_SIDEBAR_WIDTH_PX;
  const height = Number.isFinite(bannerHeight) && bannerHeight > 0
    ? Math.round(bannerHeight)
    : COMMUNITY_BANNER_HEIGHT_PX;

  return {
    aspectRatio: width / height,
    exportWidth: width * COMMUNITY_BANNER_EXPORT_SCALE,
    exportHeight: height * COMMUNITY_BANNER_EXPORT_SCALE,
  };
}
