export const DEFAULT_THEME_ID = 'royal-indigo';
export const LEGACY_DEFAULT_THEME_ID = 'ld-obsidian';

/** Resolve the one-time upgrade from the old default without replacing a manual choice. */
export function resolveThemePreference(
  storedThemeId: unknown,
  userSelected: boolean,
  migrationComplete: boolean,
): string {
  const stored = typeof storedThemeId === 'string' && storedThemeId.trim()
    ? storedThemeId.trim()
    : null;

  if (migrationComplete) return stored ?? DEFAULT_THEME_ID;
  if (!stored || (stored === LEGACY_DEFAULT_THEME_ID && !userSelected)) {
    return DEFAULT_THEME_ID;
  }
  return stored;
}
