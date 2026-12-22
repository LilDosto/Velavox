import { describe, expect, it } from 'vitest';
import { communityBannerLayout } from './communityBannerLayout';

describe('communityBannerLayout', () => {
  it('uses the live 250×135 sidebar banner ratio and exports that exact ratio', () => {
    const layout = communityBannerLayout(250);

    expect(layout.aspectRatio).toBe(250 / 135);
    expect(layout.exportWidth).toBe(1250);
    expect(layout.exportHeight).toBe(675);
    expect(layout.exportWidth / layout.exportHeight).toBe(layout.aspectRatio);
  });

  it('tracks resizable sidebar widths without changing the banner height', () => {
    for (const width of [232, 360]) {
      const layout = communityBannerLayout(width);
      expect(layout.aspectRatio).toBe(width / 135);
      expect(layout.exportWidth / layout.exportHeight).toBe(layout.aspectRatio);
    }
  });

  it('uses safe dimensions for invalid measurements', () => {
    const layout = communityBannerLayout(Number.NaN, 0);
    expect(layout.aspectRatio).toBe(250 / 135);
    expect(layout.exportWidth / layout.exportHeight).toBe(layout.aspectRatio);
  });
});
