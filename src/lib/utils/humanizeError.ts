/**
 * Centralized error sanitizer and Turkish humanizer for Velavox.
 * Never exposes raw JSON, HTTP status codes, URLs, stack traces,
 * or Rust/Supabase/MLS internal jargon to end users.
 */

const DEFAULT_FALLBACK = 'İşlem tamamlanamadı, lütfen tekrar dene.';

interface ErrorShape {
  code?: string;
  message?: string;
  details?: string;
}

function tryExtractJson(raw: string): ErrorShape | null {
  const start = raw.indexOf('{');
  const end = raw.lastIndexOf('}');
  if (start === -1 || end <= start) return null;
  const slice = raw.slice(start, end + 1);
  try {
    const parsed = JSON.parse(slice) as Record<string, unknown>;
    if (!parsed || typeof parsed !== 'object') return null;
    const code = typeof parsed.error === 'string'
      ? parsed.error
      : typeof parsed.code === 'string'
        ? parsed.code
        : undefined;
    const msg =
      (typeof parsed.message === 'string' && parsed.message) ||
      (typeof parsed.error_description === 'string' && parsed.error_description) ||
      (typeof parsed.details === 'string' && parsed.details) ||
      (typeof parsed.hint === 'string' && parsed.hint) ||
      (typeof parsed.msg === 'string' && parsed.msg) ||
      undefined;
    return { code, message: msg, details: typeof parsed.details === 'string' ? parsed.details : undefined };
  } catch {
    return null;
  }
}

function stripTechnicalPrefixes(text: string): string {
  return text
    .replace(/^(?:Error|TypeError|RangeError|SyntaxError|TauriError|PostgrestError)\s*:\s*/gi, '')
    .replace(/^LD API\s+\w+\s+\S+\s+failed with\s+\d+\s*:?\s*/i, '')
    .replace(/^HTTP\s+\d{3}(?:\s+\w+)?\s*:?\s*/i, '')
    .trim();
}

function mapKnownPatterns(haystack: string): string | null {
  const s = haystack.toLowerCase();

  if (s.includes('user_not_in_voice') || s.includes('not in voice')) {
    return 'Önce bir ses kanalına katılmalısın.';
  }
  if (
    s.includes('permissiondenied') ||
    s.includes('permission denied') ||
    s.includes('row-level security') ||
    /\brls\b/i.test(haystack) ||
    s.includes('insufficient_privilege') ||
    s.includes('forbidden') ||
    /\b403\b/.test(s)
  ) {
    return 'Bu işlem için yetkin bulunmuyor.';
  }
  if (
    /\b401\b/.test(s) ||
    s.includes('jwt expired') ||
    s.includes('invalid jwt') ||
    s.includes('auth session missing') ||
    s.includes('not authenticated') ||
    s.includes('unauthorized')
  ) {
    return 'Oturumun sona erdi, lütfen yeniden giriş yap.';
  }
  if (
    /\b404\b/.test(s) ||
    s.includes('pgrst116') ||
    s.includes('not found') ||
    s.includes('no rows returned')
  ) {
    return 'Aradığın kayıt veya kanal bulunamadı.';
  }
  if (/\b429\b/.test(s) || s.includes('rate limit') || s.includes('too many requests')) {
    return 'Çok hızlı işlem yapıyorsun, lütfen birkaç saniye bekle.';
  }
  if (
    s.includes('invalid_invite') ||
    s.includes('invite expired') ||
    s.includes('invite_expired') ||
    s.includes('invite not found') ||
    (s.includes('invite') && s.includes('invalid'))
  ) {
    return 'Davet kodu geçersiz veya süresi dolmuş.';
  }
  if (
    s.includes('networkerror') ||
    s.includes('failed to fetch') ||
    s.includes('network request failed') ||
    s.includes('timed out') ||
    s.includes('timeout') ||
    s.includes('econnrefused') ||
    s.includes('connection refused') ||
    s.includes('enotfound') ||
    s.includes('err_network') ||
    s.includes('offline') ||
    s.includes('dns')
  ) {
    return 'Sunucuya bağlanılamadı. İnternet bağlantını kontrol et.';
  }
  if (
    /\bmls\b/.test(s) ||
    /\be2ee\b/.test(s) ||
    s.includes('key_package') ||
    s.includes('key package') ||
    s.includes('decrypt') ||
    s.includes('cipher') ||
    /\bepoch\b/.test(s) ||
    s.includes('handshake')
  ) {
    return 'Şifreli oturum henüz hazır değil, lütfen tekrar dene.';
  }
  if (
    /\b(500|502|503|504)\b/.test(s) ||
    s.includes('internal server error') ||
    s.includes('bad gateway') ||
    s.includes('service unavailable')
  ) {
    return 'Sunucu şu anda yanıt veremiyor, lütfen biraz sonra tekrar dene.';
  }
  return null;
}

function looksTechnicalOrOpaque(text: string): boolean {
  if (!text) return true;
  if (/[{}]/.test(text)) return true;
  if (/https?:\/\/|\/rest\/v1\/|\/auth\/v1\/|\/bot\//i.test(text)) return true;
  if (/failed with\s+\d+|status(?: code)?\s*:?\s*\d{3}|\bpgrst\d*\b|\bsqlite\b/i.test(text)) return true;
  if (/\b(RLS|RPC|epoch|invoke|stack trace|TypeError|ReferenceError|SyntaxError)\b/i.test(text)) return true;
  if (/\bat\s+\S+\s*\([^)]+\)/.test(text)) return true;
  if (/^(cannot read|undefined is not|null is not|unexpected token)/i.test(text)) return true;
  // Purely English short technical phrase with no Turkish characters or spaces formatting
  if (/^[a-z0-9_.-]+$/.test(text)) return true;
  return false;
}

function extractRawText(err: unknown): string {
  if (err == null) return '';
  if (typeof err === 'string') return err;
  if (err instanceof Error) return err.message || '';
  if (typeof err === 'object') {
    const obj = err as Record<string, unknown>;
    for (const key of ['message', 'error_description', 'details', 'error', 'reason']) {
      const val = obj[key];
      if (typeof val === 'string' && val.trim()) return val;
    }
    try {
      return JSON.stringify(err);
    } catch {
      return '';
    }
  }
  return String(err);
}

/**
 * Sanitizes a string message that may already contain technical errors,
 * URLs, JSON payloads, or HTTP codes into a clean user-facing Turkish sentence.
 */
export function sanitizeTechnicalMessage(message: string, fallback = DEFAULT_FALLBACK): string {
  const raw = message.trim();
  if (!raw) return fallback;

  const parsed = tryExtractJson(raw);
  const combinedForMatch = [raw, parsed?.code, parsed?.message, parsed?.details].filter(Boolean).join(' ');

  const mapped = mapKnownPatterns(combinedForMatch);
  if (mapped) {
    if (looksTechnicalOrOpaque(raw)) {
      console.error('[Velavox]', raw);
    }
    return mapped;
  }

  const candidate = stripTechnicalPrefixes(parsed?.message || raw);
  if (!candidate || looksTechnicalOrOpaque(candidate)) {
    console.error('[Velavox]', raw);
    return fallback;
  }

  return candidate;
}

/**
 * Converts any caught error (`unknown`) into a clean, end-user Turkish string
 * and logs technical details strictly to `console.error`.
 */
export function humanizeError(err: unknown, fallback = DEFAULT_FALLBACK): string {
  const raw = extractRawText(err).trim();
  if (!raw) {
    console.error('[Velavox]', err);
    return fallback;
  }

  const parsed = tryExtractJson(raw);
  const combinedForMatch = [raw, parsed?.code, parsed?.message, parsed?.details].filter(Boolean).join(' ');

  const mapped = mapKnownPatterns(combinedForMatch);
  if (mapped) {
    console.error('[Velavox]', err);
    return mapped;
  }

  const candidate = stripTechnicalPrefixes(parsed?.message || raw);
  if (!candidate || looksTechnicalOrOpaque(candidate)) {
    console.error('[Velavox]', err);
    return fallback;
  }

  return candidate;
}
