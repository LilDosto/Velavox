const MEDIA_EXT = /\.(gif|gifv|webp|apng|png|jpe?g|mp4|webm)(?:[?#]|$)/i;
const GIF_HOSTS = ['giphy.com', 'tenor.com', 'klipy.com', 'klipy.co'];

/** Single source of truth: GIF/direct-media URLs must never reach link preview. */
export function isGifOrDirectMediaUrl(rawUrl: string): boolean {
  if (!rawUrl) return true;
  let parsed: URL;
  try {
    parsed = new URL(rawUrl);
  } catch {
    return true;
  }
  if (!/^https?:$/i.test(parsed.protocol)) return true;
  if (MEDIA_EXT.test(parsed.pathname)) return true;
  const host = parsed.hostname.toLowerCase();
  if (GIF_HOSTS.some((d) => host === d || host.endsWith(`.${d}`))) return true;
  if (host === 'i.imgur.com' && /\.(gif|gifv|webp|apng|png|jpe?g|mp4|webm)$/i.test(parsed.pathname)) return true;
  return false;
}
