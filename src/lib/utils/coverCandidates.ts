import { localGameCover } from './gameCovers';

/**
 * Ordered, de-duplicated cover candidates for a profile card. The first URL
 * that loads wins; a stale/404 URL must never block the next candidate.
 * Local covers win, then the stored URL. No `library_600x900.jpg` guess is
 * re-derived here — verified cover URLs come from the backend.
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
  return out;
}
