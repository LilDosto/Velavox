import { describe, expect, it } from 'vitest';
import {
  computeGifAspectRatio,
  distributeGifMasonry,
  gifTileAspectStyle,
  MAX_GIF_ASPECT_RATIO,
  MIN_GIF_ASPECT_RATIO,
} from './gifMasonry';

describe('gifMasonry', () => {
  it('balances mixed portrait, square, and landscape GIFs across 2 columns without reshuffling on append', () => {
    const items = [
      { id: 'tall', width: 200, height: 360 },      // relHeight = 1.8 -> col 0 (1.8)
      { id: 'wide', width: 320, height: 180 },      // relHeight = 0.5625 -> col 1 (0.5625)
      { id: 'square', width: 200, height: 200 },    // relHeight = 1.0 -> col 1 (1.5625)
      { id: 'landscape', width: 400, height: 200 }, // relHeight = 0.5 -> col 1 (2.0625)
      { id: 'portrait', width: 200, height: 300 },  // relHeight = 1.5 -> col 0 (3.3)
    ];

    const [col0, col1] = distributeGifMasonry(items, 2);
    expect(col0.map((x) => x.id)).toEqual(['tall', 'portrait']);
    expect(col1.map((x) => x.id)).toEqual(['wide', 'square', 'landscape']);

    // Appending next page preserves exact placement of all earlier items
    const withPage2 = [...items, { id: 'next', width: 240, height: 240 }];
    const [nextCol0, nextCol1] = distributeGifMasonry(withPage2, 2);
    expect(nextCol0.slice(0, col0.length).map((x) => x.id)).toEqual(col0.map((x) => x.id));
    expect(nextCol1.slice(0, col1.length).map((x) => x.id)).toEqual(col1.map((x) => x.id));
    expect(nextCol1.at(-1)?.id).toBe('next');
  });

  it('handles missing or invalid width/height gracefully with fallback weight and empty aspect style', () => {
    expect(computeGifAspectRatio({ width: 0, height: 0 })).toBeNull();
    expect(computeGifAspectRatio({ width: undefined, height: undefined })).toBeNull();
    expect(gifTileAspectStyle({ width: 0, height: 200 })).toBe('');

    const [col0, col1] = distributeGifMasonry(
      [
        { id: 'legacy-1', width: 0, height: 0 },
        { id: 'legacy-2' },
        { id: 'known', width: 200, height: 200 },
      ],
      2,
    );
    expect(col0.map((x) => x.id)).toEqual(['legacy-1', 'known']);
    expect(col1.map((x) => x.id)).toEqual(['legacy-2']);
  });

  it('clamps extreme aspect ratios while preserving normal portrait/square/landscape GIFs uncropped', () => {
    expect(computeGifAspectRatio({ width: 200, height: 200 })).toBeCloseTo(1, 4);
    expect(computeGifAspectRatio({ width: 200, height: 320 })).toBeCloseTo(0.625, 4);
    expect(computeGifAspectRatio({ width: 320, height: 180 })).toBeCloseTo(1.7778, 4);

    // Extreme ultra-tall / ultra-wide clamped to [0.55, 2.4]
    expect(computeGifAspectRatio({ width: 100, height: 500 })).toBe(MIN_GIF_ASPECT_RATIO);
    expect(computeGifAspectRatio({ width: 800, height: 100 })).toBe(MAX_GIF_ASPECT_RATIO);
    expect(gifTileAspectStyle({ width: 100, height: 500 })).toBe('aspect-ratio: 0.5500;');
    expect(gifTileAspectStyle({ width: 800, height: 100 })).toBe('aspect-ratio: 2.4000;');
  });
});
