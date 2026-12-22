export const KNOWN_PLATFORM_HOSTS = [
  'youtube.com', 'youtu.be', 'instagram.com', 'x.com', 'twitter.com',
  'tiktok.com', 'vm.tiktok.com', 'kick.com', 'twitch.tv', 'reddit.com',
  'redd.it', 'store.steampowered.com', 'github.com', 'open.spotify.com', 'soundcloud.com',
];

export function isKnownPlatform(url: string): boolean {
  try {
    const host = new URL(url).hostname.toLowerCase();
    return KNOWN_PLATFORM_HOSTS.some((d) => host === d || host.endsWith(`.${d}`));
  } catch {
    return false;
  }
}

const KICK_RESERVED = new Set([
  'categories', 'browse', 'search', 'following', 'terms', 'privacy', 'about',
  'community-guidelines', 'dmca', 'help', 'login', 'register',
]);

/** Only a single, non-reserved path segment is a Kick channel. */
export function kickChannelSlug(url: string): string | null {
  try {
    const parsed = new URL(url);
    if (!parsed.hostname.toLowerCase().endsWith('kick.com')) return null;
    const segments = parsed.pathname.split('/').filter(Boolean);
    if (segments.length !== 1 || KICK_RESERVED.has(segments[0].toLowerCase())) return null;
    return segments[0];
  } catch {
    return null;
  }
}
