/**
 * Pure 2-column balanced masonry helper for GIF pickers (`GifPicker` & `EmojiGifPicker`).
 *
 * Places each GIF into the currently shortest column based on its true aspect ratio
 * (`height / width`) so portrait, square, and landscape GIFs render uncropped and
 * infinite-scroll pagination never reshuffles existing columns.
 */

export interface GifDimensionsLike {
  width?: number | null;
  height?: number | null;
}

/** Extreme aspect ratio clamps (width / height) to keep outlier GIFs from filling the whole picker. */
export const MIN_GIF_ASPECT_RATIO = 0.55;
export const MAX_GIF_ASPECT_RATIO = 2.4;

export function computeGifAspectRatio(item: GifDimensionsLike): number | null {
  const w = Number(item.width);
  const h = Number(item.height);
  if (!Number.isFinite(w) || !Number.isFinite(h) || w <= 0 || h <= 0) {
    return null;
  }
  const ratio = w / h;
  return Math.min(MAX_GIF_ASPECT_RATIO, Math.max(MIN_GIF_ASPECT_RATIO, ratio));
}

export function gifTileAspectStyle(item: GifDimensionsLike): string {
  const ratio = computeGifAspectRatio(item);
  if (ratio === null) return '';
  return `aspect-ratio: ${ratio.toFixed(4)};`;
}

export function distributeGifMasonry<T extends GifDimensionsLike>(
  items: readonly T[],
  columnCount = 2,
): T[][] {
  const count = Math.max(1, Math.floor(columnCount));
  const columns: T[][] = Array.from({ length: count }, () => []);
  const heights: number[] = Array.from({ length: count }, () => 0);

  for (const item of items) {
    let shortestIdx = 0;
    for (let i = 1; i < count; i++) {
      if (heights[i] < heights[shortestIdx]) {
        shortestIdx = i;
      }
    }
    columns[shortestIdx].push(item);
    const ratio = computeGifAspectRatio(item);
    const relHeight = ratio !== null ? 1 / ratio : 1;
    heights[shortestIdx] += relHeight;
  }

  return columns;
}
