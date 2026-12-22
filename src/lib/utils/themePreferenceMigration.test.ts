import { describe, expect, it } from 'vitest';
import { resolveThemePreference } from './themePreferenceMigration';

describe('theme preference default migration', () => {
  it('uses Royal Indigo for a new install with no stored choice', () => {
    expect(resolveThemePreference(null, false, false)).toBe('royal-indigo');
  });

  it('moves the legacy default when no manual-selection marker exists', () => {
    expect(resolveThemePreference('ld-obsidian', false, false)).toBe('royal-indigo');
  });

  it('keeps the legacy default when the user explicitly selected it', () => {
    expect(resolveThemePreference('ld-obsidian', true, false)).toBe('ld-obsidian');
  });

  it('preserves every other saved theme and does not repeat a completed migration', () => {
    expect(resolveThemePreference('obsidian-cyan', false, false)).toBe('obsidian-cyan');
    expect(resolveThemePreference('ld-obsidian', false, true)).toBe('ld-obsidian');
  });
});
