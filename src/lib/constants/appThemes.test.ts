import { describe, expect, it } from 'vitest';
import { APP_THEMES } from './appThemes';

const REQUIRED = [
  '--veil-brand', '--veil-bg-void', '--veil-bg-base', '--veil-bg-elevated',
  '--veil-bg-surface', '--veil-bg-overlay', '--veil-text-primary',
  '--veil-text-secondary', '--veil-text-muted', '--veil-border',
  '--veil-border-subtle', '--veil-sidebar-bg', '--veil-channel-bg',
  '--veil-channel-hover', '--veil-channel-active',
];

describe('app themes', () => {
  it('has exactly 20 unique themes', () => {
    expect(APP_THEMES).toHaveLength(20);
    expect(new Set(APP_THEMES.map((t) => t.id)).size).toBe(20);
  });

  it('all six light themes have genuinely light preview surfaces', () => {
    const light = APP_THEMES.filter((t) => t.tone === 'light');
    expect(light).toHaveLength(6);
    const rgb = (hex: string) => {
      const value = hex.replace('#', '');
      return [0, 2, 4].map((i) => parseInt(value.slice(i, i + 2), 16));
    };
    const luminance = (hex: string) => {
      const [r, g, b] = rgb(hex).map((v) => {
        const c = v / 255;
        return c <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
      });
      return 0.2126 * r + 0.7152 * g + 0.0722 * b;
    };
    for (const theme of light) {
      expect(luminance(theme.preview.void), theme.id).toBeGreaterThan(0.5);
      expect(luminance(theme.preview.surface), theme.id).toBeGreaterThan(0.5);
    }
  });

  it('new catalog themes define complete tokens', () => {
    const added = APP_THEMES.filter((t) => t.tokens);
    expect(added).toHaveLength(10);
    for (const theme of added) {
      for (const token of REQUIRED) expect(theme.tokens, theme.id).toHaveProperty(token);
    }
  });
});
