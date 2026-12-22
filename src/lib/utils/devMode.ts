/**
 * Developer mode — gates the "copy ID" context-menu items and the
 * Settings → Geliştirici pane. Stored as the string 'true' / 'false' so the
 * check is a single localStorage read; anything but 'false' means on.
 */
export const DEV_MODE_KEY = 'ldchat_dev_mode';

export function isDevMode(): boolean {
  try {
    return localStorage.getItem(DEV_MODE_KEY) !== 'false';
  } catch {
    return true; // SSR / storage blocked — keep the default (on)
  }
}

export function setDevMode(enabled: boolean): void {
  try {
    localStorage.setItem(DEV_MODE_KEY, String(enabled));
  } catch {
    // Storage unavailable: the toggle still works for this session's state.
  }
}
