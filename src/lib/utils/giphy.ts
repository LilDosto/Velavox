/**
 * GIPHY API v1 istemcisi.
 * İstekler doğrudan webview'dan yapılır (CSP connect-src https'e izin veriyor).
 */

export const GIPHY_API_KEY = '8iyGVGpuJ9bTnoDI8Sx0oEXFRqnUzA96';

export interface GiphyGif {
  id: string;
  title: string;
  previewUrl: string;
  fullUrl: string;
  width: number;
  height: number;
  /** Profil avatarı için tercih edilen webp varyantları. */
  fixedWidthUrl?: string;
  fixedWidthSmallUrl?: string;
  /** Profil bannerı için tercih edilen webp / orijinal varyantlar. */
  originalUrl?: string;
  downsizedMediumUrl?: string;
}

const API_BASE = 'https://api.giphy.com/v1/gifs';
const PAGE_LIMIT = 24;

interface GiphyImageVariant {
  url?: string;
  webp?: string;
  width?: string;
  height?: string;
}

interface GiphyRaw {
  id?: string;
  title?: string;
  images?: Record<string, GiphyImageVariant | undefined>;
}

interface GiphyListResponse {
  data?: GiphyRaw[];
}

export function isGiphyConfigured(): boolean {
  return GIPHY_API_KEY.trim().length > 0;
}

function firstUrl(...candidates: Array<string | undefined>): string {
  for (const candidate of candidates) {
    if (typeof candidate === 'string' && candidate.length > 0) return candidate;
  }
  return '';
}

function toNumber(value: string | undefined): number {
  const n = Number(value);
  return Number.isFinite(n) ? n : 0;
}

function normalize(raw: GiphyRaw): GiphyGif {
  const images = raw.images ?? {};
  const small = images.fixed_width_small;
  const fixed = images.fixed_width;
  const downsized = images.downsized_medium;
  const original = images.original;

  return {
    id: raw.id ?? '',
    title: raw.title ?? '',
    previewUrl: firstUrl(small?.webp, small?.url),
    fullUrl: firstUrl(fixed?.webp, downsized?.url, original?.url, fixed?.url, small?.url),
    width: toNumber(fixed?.width ?? downsized?.width ?? small?.width ?? original?.width),
    height: toNumber(fixed?.height ?? downsized?.height ?? small?.height ?? original?.height),
    fixedWidthUrl: fixed?.webp,
    fixedWidthSmallUrl: small?.webp,
    originalUrl: original?.webp,
    downsizedMediumUrl: downsized?.url,
  };
}

async function request(url: string): Promise<GiphyGif[]> {
  if (!isGiphyConfigured()) {
    throw new Error('GIPHY anahtarı yapılandırılmamış.');
  }

  let response: Response;
  try {
    response = await fetch(url);
  } catch {
    throw new Error('GIPHY bağlantısı kurulamadı. İnternet bağlantınızı kontrol edin.');
  }

  if (!response.ok) {
    if (response.status === 429) {
      throw new Error('GIPHY istek sınırı aşıldı. Lütfen biraz sonra tekrar deneyin.');
    }
    throw new Error(`GIPHY isteği başarısız oldu (${response.status}).`);
  }

  let payload: GiphyListResponse;
  try {
    payload = (await response.json()) as GiphyListResponse;
  } catch {
    throw new Error('GIPHY yanıtı okunamadı.');
  }

  const data = Array.isArray(payload?.data) ? payload.data : [];
  return data
    .map(normalize)
    .filter((gif) => gif.id.length > 0 && gif.previewUrl.length > 0 && gif.fullUrl.length > 0);
}

export async function fetchTrending(offset = 0): Promise<GiphyGif[]> {
  const params = new URLSearchParams({
    api_key: GIPHY_API_KEY,
    limit: String(PAGE_LIMIT),
    rating: 'g',
    offset: String(Math.max(0, offset)),
  });
  return request(`${API_BASE}/trending?${params.toString()}`);
}

export async function searchGifs(q: string, offset = 0): Promise<GiphyGif[]> {
  const query = q.trim();
  if (!query) return [];

  const params = new URLSearchParams({
    api_key: GIPHY_API_KEY,
    q: query,
    limit: String(PAGE_LIMIT),
    lang: 'tr',
    rating: 'g',
    offset: String(Math.max(0, offset)),
  });
  return request(`${API_BASE}/search?${params.toString()}`);
}

/** Seçilen GIF'in kaliteye göre kaydedilecek tam URL'i. */
export function giphyUrlForQuality(
  gif: GiphyGif,
  quality: 'avatar' | 'banner' | 'chat'
): string {
  if (quality === 'avatar') {
    return gif.fixedWidthUrl || gif.fixedWidthSmallUrl || gif.fullUrl;
  }
  if (quality === 'banner') {
    return gif.originalUrl || gif.downsizedMediumUrl || gif.fullUrl;
  }
  return gif.fullUrl;
}

function isGiphyUrl(url: string): boolean {
  try {
    const host = new URL(url).hostname.toLowerCase();
    return host === 'giphy.com' || host.endsWith('.giphy.com');
  } catch {
    return false;
  }
}

function splitUrl(url: string): { base: string; suffix: string } {
  const cut = url.search(/[?#]/);
  return cut === -1
    ? { base: url, suffix: '' }
    : { base: url.slice(0, cut), suffix: url.slice(cut) };
}

/** GIPHY animasyonlu GIF/WebP mi? */
export function isAnimatedGifUrl(url: string): boolean {
  if (!url) return false;
  const { base } = splitUrl(url);
  const clean = base.toLowerCase();
  if (clean.endsWith('.gif')) return true;
  if (!isGiphyUrl(base)) return false;
  return clean.endsWith('.webp') || /\/(media|gifs)\//.test(clean);
}

/** Aynı GIF'in durağan (still) karesi; GIPHY dışı URL'ler değişmez. */
export function getGiphyStillUrl(url: string): string {
  if (!url || !isGiphyUrl(url) || !isAnimatedGifUrl(url)) return url;

  const { base, suffix } = splitUrl(url);
  const slash = base.lastIndexOf('/');
  const file = base.slice(slash + 1).toLowerCase();
  if (!file || /_s\.(gif|webp)$/.test(file)) return url;

  const replace = (next: string) => `${base.slice(0, slash + 1)}${next}${suffix}`;

  if (file === '200w.webp' || file === '200w.gif') return replace('200w_s.gif');
  if (file === 'giphy.webp' || file === 'giphy.gif') return replace('giphy_s.gif');
  if (file === 'downsized_medium.gif' || file === 'downsized.gif') return replace('giphy_s.gif');

  const dot = file.lastIndexOf('.');
  if (dot <= 0) return url;
  return replace(`${file.slice(0, dot)}_s${file.slice(dot)}`);
}

/** Eski çağrılar için kısa alias. */
export const isGifUrl = isAnimatedGifUrl;
