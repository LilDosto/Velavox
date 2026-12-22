export interface YouTubeLinkInfo {
  videoId: string;
  start: number;
}

const YT_RE =
  /(?:youtube\.com\/(?:watch\?(?:[^#\s]*&)?v=|shorts\/|embed\/|live\/)|youtu\.be\/)([A-Za-z0-9_-]{11})/i;

function parseStart(raw: string | null): number {
  if (!raw) return 0;
  const value = decodeURIComponent(raw).trim().toLowerCase();
  if (/^\d+$/.test(value)) return Number(value);
  const match = value.match(/(?:(\d+)h)?(?:(\d+)m)?(?:(\d+)s)?/);
  if (!match) return 0;
  return Number(match[1] ?? 0) * 3600 + Number(match[2] ?? 0) * 60 + Number(match[3] ?? 0);
}

export function parseYouTubeUrl(raw: string): YouTubeLinkInfo | null {
  const match = raw.match(YT_RE);
  if (!match) return null;
  try {
    const url = new URL(/^https?:\/\//i.test(raw) ? raw : `https://${raw}`);
    const start = parseStart(url.searchParams.get('t') ?? url.searchParams.get('start'));
    return { videoId: match[1], start };
  } catch {
    return { videoId: match[1], start: 0 };
  }
}
