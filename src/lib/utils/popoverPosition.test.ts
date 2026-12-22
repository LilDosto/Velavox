import { describe, expect, it } from 'vitest';
import { computePopoverPosition } from './popoverPosition';

describe('computePopoverPosition', () => {
  it('places popover above right-aligned trigger when viewport has ample room', () => {
    const pos = computePopoverPosition({
      anchor: { left: 820, right: 860, top: 680, bottom: 708 },
      viewportWidth: 1280,
      viewportHeight: 740,
      preferredWidth: 380,
      preferredMaxHeight: 420,
    });

    expect(pos.width).toBe(380);
    expect(pos.left).toBe(480); // 860 - 380
    expect(pos.bottom).toBe(68); // 740 - (680 - 8)
    expect(pos.maxHeight).toBe(420);
  });

  it('clamps maxHeight to anchorTop - 16 when vertical space above anchor is tight', () => {
    // Simulates a short window or tall split VideoCall panel where composer sits high enough
    // that less than 420px exists above anchorTop.
    const pos = computePopoverPosition({
      anchor: { left: 700, right: 740, top: 300, bottom: 328 },
      viewportWidth: 1280,
      viewportHeight: 420,
      preferredWidth: 380,
      preferredMaxHeight: 420,
      gap: 8,
      topMargin: 8,
    });

    expect(pos.maxHeight).toBe(284); // 300 - 8 - 8
    expect(pos.bottom).toBe(128); // 420 - (300 - 8)
    // Popover top edge stays at or below topMargin (8px): viewportHeight - (bottom + maxHeight) >= 8
    expect(420 - (pos.bottom + pos.maxHeight)).toBeGreaterThanOrEqual(8);
  });

  it('clamps horizontally inside left and right viewport margins', () => {
    // Near left edge
    const leftClamped = computePopoverPosition({
      anchor: { left: 60, right: 100, top: 600, bottom: 628 },
      viewportWidth: 1000,
      viewportHeight: 700,
      preferredWidth: 380,
      edgeMargin: 12,
    });
    expect(leftClamped.left).toBe(12);

    // Near right edge (e.g. voice chat drawer at far right)
    const rightClamped = computePopoverPosition({
      anchor: { left: 1160, right: 1196, top: 600, bottom: 628 },
      viewportWidth: 1200,
      viewportHeight: 700,
      preferredWidth: 380,
      edgeMargin: 12,
    });
    expect(rightClamped.left).toBe(808); // 1200 - 380 - 12
    expect(rightClamped.left + rightClamped.width).toBeLessThanOrEqual(1200 - 12);
  });

  it('shrinks width gracefully on very narrow viewports without horizontal overflow', () => {
    const pos = computePopoverPosition({
      anchor: { left: 260, right: 300, top: 500, bottom: 528 },
      viewportWidth: 320,
      viewportHeight: 600,
      preferredWidth: 380,
      edgeMargin: 12,
    });

    expect(pos.width).toBe(296); // 320 - 24
    expect(pos.left).toBe(12);
    expect(pos.left + pos.width).toBe(308);
  });

  it('never clips top search header even in extremely compressed viewports', () => {
    const pos = computePopoverPosition({
      anchor: { left: 400, right: 440, top: 100, bottom: 128 },
      viewportWidth: 900,
      viewportHeight: 360,
      preferredWidth: 372,
      preferredMaxHeight: 420,
      gap: 8,
      topMargin: 8,
    });

    expect(pos.maxHeight).toBeGreaterThanOrEqual(120);
    expect(360 - (pos.bottom + pos.maxHeight)).toBeGreaterThanOrEqual(8);
  });
});
