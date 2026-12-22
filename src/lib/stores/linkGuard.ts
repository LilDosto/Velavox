import { get, writable } from 'svelte/store';
import { openExternalUrl } from '$lib/utils/openExternal';
import { privacyToolsApi, type LinkVerdict, type LinkThreatLevel, type OnlineScanResult } from '$lib/api/tauri';
import { trustedDomainsStore, extractDomain } from '$lib/stores/trustedDomains';
import { toastStore } from '$lib/stores/notifications';

export interface LinkGuardState {
  open: boolean;
  url: string;
  verdict: LinkVerdict | null;
  loading: boolean;
  scanning: boolean;
  scanError: string | null;
  scanClean: boolean;
  online: OnlineScanResult | null;
}

const initial: LinkGuardState = {
  open: false,
  url: '',
  verdict: null,
  loading: false,
  scanning: false,
  scanError: null,
  scanClean: false,
  online: null,
};

const state = writable<LinkGuardState>(initial);
const ONLINE_CACHE_TTL = 10 * 60 * 1000;
const onlineCache = new Map<string, { at: number; result: OnlineScanResult }>();

function applyOnlineResult(url: string, result: OnlineScanResult) {
  state.update((v) => {
    if (result.status === 'malicious') {
      return {
        ...v,
        scanning: false,
        online: result,
        verdict: {
          ...(v.verdict ?? {
            normalizedUrl: url,
            displayDomain: extractDomain(url),
            registrableDomain: null,
            isPunycode: false,
            isHttp: url.startsWith('http://'),
          }),
          level: 'dangerous',
          reasons: [
            ...(v.verdict?.reasons ?? []),
            ...(result.matches.length ? [`Tehdit listesi: ${result.matches.join(', ')}`] : []),
            ...result.warnings,
          ],
        },
      };
    }
    return {
      ...v,
      scanning: false,
      online: result,
      scanClean: result.status === 'clean',
    };
  });
}

const DANGEROUS_EXT = new Set([
  'exe', 'msi', 'scr', 'bat', 'cmd', 'ps1', 'lnk', 'jar', 'vbs', 'vbe', 'hta', 'com',
  'pif', 'reg', 'dll', 'apk', 'dmg', 'iso', 'img',
]);
const GRABBERS = [
  'grabify.link', 'grabify.org', 'iplogger.org', 'iplogger.com', 'iplogger.ru',
  '2no.co', 'yip.su', 'iplis.ru', '02ip.ru', 'iplogger.co', 'ipgrabber.ru',
  'blasze.com', 'blasze.tk', 'whatstheirip.com', 'ps3cfw.com', 'trackip.net',
];
const BRANDS = [
  'discord', 'steam', 'steamcommunity', 'google', 'youtube', 'github', 'paypal',
  'instagram', 'facebook', 'twitter', 'netflix', 'spotify', 'whatsapp', 'telegram',
  'microsoft', 'apple', 'amazon', 'twitch', 'tiktok', 'binance', 'coinbase',
  'playstation', 'roblox', 'epicgames', 'riotgames', 'battlenet',
];
const BRAND_INFRA = new Set([
  'githubusercontent', 'githubassets', 'googleapis', 'googleusercontent',
  'discordapp', 'discordassets', 'steamstatic', 'twitchassets',
]);

function distance(a: string, b: string): number {
  let prev = Array.from({ length: b.length + 1 }, (_, i) => i);
  for (let i = 1; i <= a.length; i++) {
    const row = [i];
    for (let j = 1; j <= b.length; j++) {
      row[j] = Math.min(prev[j] + 1, row[j - 1] + 1, prev[j - 1] + (a[i - 1] === b[j - 1] ? 0 : 1));
    }
    prev = row;
  }
  return prev[b.length];
}

function looksLikeBrandTyposquat(host: string): boolean {
  const labels = host.split('.').filter(Boolean);
  if (labels.length < 2) return false;
  const base = labels[labels.length - 2];
  if (BRAND_INFRA.has(base)) return false;
  return BRANDS.some((brand) => {
    if (base === brand) return false;
    return distance(base, brand) <= 1 || (base.startsWith(brand) && base.length <= brand.length + 6);
  });
}

const SHORTENERS = [
  'bit.ly', 't.co', 'tinyurl.com', 'goo.gl', 'is.gd', 'buff.ly', 'ow.ly', 'cutt.ly',
  'shorturl.at', 'rebrand.ly', 'rb.gy', 's.id',
];

export function normalizeLink(raw: string): string | null {
  let value = raw.trim();
  while (/[.,!?;:)\]}]+$/.test(value)) value = value.slice(0, -1);
  if (/^www\./i.test(value)) value = `https://${value}`;
  try {
    const parsed = new URL(value);
    if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') return null;
    return parsed.toString();
  } catch {
    return null;
  }
}

/**
 * Fast inline classifier used for badges. The Rust engine is authoritative
 * when the link is activated; this only needs to be conservative enough to
 * never mark a dangerous link as green.
 */
export function quickClassify(raw: string): LinkThreatLevel {
  if (trustedDomainsStore.isTrusted(raw)) return 'safe';
  const href = normalizeLink(raw);
  if (!href) return 'dangerous';
  let host = '';
  let parsed: URL;
  try {
    parsed = new URL(href);
    host = parsed.hostname.toLowerCase();
  } catch {
    return 'dangerous';
  }
  const dangerous = (): LinkThreatLevel => 'dangerous';
  const unknown = (): LinkThreatLevel => 'unknown';
  if (parsed.username || parsed.password) return dangerous();
  if (host.startsWith('xn--') || host.includes('.xn--')) return dangerous();
  if (/^\d{1,3}(\.\d{1,3}){3}$/.test(host) || host.includes(':')) return dangerous();
  if (GRABBERS.some((g) => host === g || host.endsWith(`.${g}`))) return dangerous();
  if (looksLikeBrandTyposquat(host)) return dangerous();
  const path = parsed.pathname.toLowerCase().replace(/\/$/, '');
  const ext = path.split('.').pop() ?? '';
  if (DANGEROUS_EXT.has(ext)) return dangerous();
  if (SHORTENERS.some((s) => host === s || host.endsWith(`.${s}`))) return unknown();
  if (parsed.protocol === 'http:') return unknown();
  if (parsed.port && parsed.port !== '80' && parsed.port !== '443') return unknown();
  return 'unknown';
}

async function openExternal(url: string) {
  if (!(await openExternalUrl(url))) {
    toastStore.error('Bağlantı sistem tarayıcısında açılamadı.');
  }
}

export const linkGuardStore = {
  subscribe: state.subscribe,

  /** Inline quick result, used by LinkifiedText/Markdown badges. */
  level(raw: string): LinkThreatLevel {
    return quickClassify(raw);
  },

  async request(raw: string): Promise<void> {
    const url = normalizeLink(raw);
    if (!url) {
      toastStore.warning('Geçersiz bağlantı.');
      return;
    }
    if (trustedDomainsStore.isTrusted(url)) {
      await openExternal(url);
      return;
    }

    state.set({ ...initial, open: true, url, loading: true });
    try {
      const verdict = await privacyToolsApi.scanLinkStatic(url);
      state.update((s) => ({ ...s, verdict, loading: false }));
      void linkGuardStore.scan();
    } catch {
      state.update((s) => ({
        ...s,
        loading: false,
        verdict: {
          level: quickClassify(url),
          reasons: ['Yerel tarama tamamlanamadı.'],
          normalizedUrl: url,
          displayDomain: extractDomain(url),
          registrableDomain: null,
          isPunycode: false,
          isHttp: url.startsWith('http://'),
        },
      }));
      void linkGuardStore.scan();
    }
  },

  close() {
    state.set(initial);
  },

  async openAnyway() {
    const s = get(state);
    if (!s.open || !s.url || s.loading || !s.verdict || s.verdict.level === 'dangerous') return;
    await openExternal(s.url);
    state.set(initial);
  },

  async trustAndOpen() {
    const s = get(state);
    if (!s.open || !s.url || s.loading || !s.verdict || s.verdict.level === 'dangerous') return;
    const domain = extractDomain(s.url);
    if (domain) trustedDomainsStore.addTrustedDomain(domain);
    await openExternal(s.url);
    state.set(initial);
  },

  async scan() {
    const s = get(state);
    if (!s.open || !s.url || s.scanning) return;
    const cached = onlineCache.get(s.url);
    if (cached && Date.now() - cached.at < ONLINE_CACHE_TTL) {
      applyOnlineResult(s.url, cached.result);
      return;
    }
    state.update((v) => ({ ...v, scanning: true, scanError: null, scanClean: false }));
    try {
      const result = await privacyToolsApi.scanLinkOnline(s.url);
      onlineCache.set(s.url, { at: Date.now(), result });
      applyOnlineResult(s.url, result);
    } catch {
      const dangerous = s.verdict?.level === 'dangerous';
      state.update((v) => ({
        ...v,
        scanning: false,
        scanError: dangerous
          ? 'Çevrimiçi tarama servisine şu an ulaşılamadı.'
          : 'Çevrimiçi tarama servisine şu an ulaşılamadı. Dikkatli devam edebilirsiniz.',
      }));
    }
  },
};
