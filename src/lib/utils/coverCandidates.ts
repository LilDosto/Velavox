import { localGameCover } from './gameCovers';

const STEAM_APPS_PATH_RE = /\/apps\/(\d+)\/([^?#]+)/i;

/**
 * Derive a Steam Store `header.jpg` fallback when the primary URL is a vertical
 * Steam capsule (`library_600x900*` / `library_capsule*`) that may return 404.
 * Never guesses `library_600x900.jpg` from `header.jpg`.
 */
function steamHeaderFallbackFor(url: string): string | null {
  const m = STEAM_APPS_PATH_RE.exec(url);
  if (!m) return null;
  const appId = m[1];
  const file = m[2].toLowerCase();
  if (file.endsWith('header.jpg')) return null;
  if (file.includes('library_600x900') || file.includes('library_capsule')) {
    return `https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/${appId}/header.jpg`;
  }
  return null;
}

/**
 * Ordered, de-duplicated cover candidates for a profile card. The first URL
 * that loads wins; a stale/404 URL must never block the next candidate.
 * Local covers win, then the stored URL, then a verified `header.jpg` fallback
 * if a Steam vertical capsule (`library_600x900*` / `library_capsule*`) 404s.
 */
export function coverCandidates(
  url: string | null | undefined,
  name: string | null | undefined,
  kind: 'game' | 'music' = 'game',
): string[] {
  const local = localGameCover(name, kind);
  const out: string[] = [];
  const push = (candidate: string | null | undefined) => {
    if (candidate && candidate.trim() && !out.includes(candidate)) {
      out.push(candidate);
    }
  };
  push(local);
  push(url);
  if (kind === 'game' && url) {
    push(steamHeaderFallbackFor(url));
  }
  return out;
}
