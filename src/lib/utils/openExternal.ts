import { invoke } from '@tauri-apps/api/core';
import { openUrl } from '@tauri-apps/plugin-opener';

/**
 * Single external-browser opener used by every link surface.
 *
 * 1. Try the Tauri opener plugin (respects the app capability).
 * 2. If the plugin rejects the scope, ask Rust to open it through the OS.
 *
 * `window.open` is intentionally never used: the WebView guard disables it, so
 * it would silently swallow the click.
 */
export async function openExternalUrl(url: string): Promise<boolean> {
  let href = url.trim();
  if (/^www\./i.test(href)) href = `https://${href}`;
  try {
    const parsed = new URL(href);
    if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') return false;
    href = parsed.toString();
  } catch {
    return false;
  }

  try {
    await openUrl(href);
    return true;
  } catch {
    try {
      await invoke('open_external_url', { url: href });
      return true;
    } catch {
      return false;
    }
  }
}
