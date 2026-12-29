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

export type MediaErrorContext = 'camera' | 'screen' | 'audio' | 'picker';

function mediaFallbackForContext(context: MediaErrorContext): string {
  switch (context) {
    case 'camera':
      return 'Kamera başlatılamadı. Kameranın bağlı ve başka bir uygulamada açık olmadığından emin ol.';
    case 'audio':
      return 'Mikrofon veya ses cihazı başlatılamadı. Cihaz bağlantısını kontrol et.';
    case 'picker':
      return 'Ekran ve pencereler listelenemedi. Lütfen tekrar dene.';
    case 'screen':
    default:
      return 'Ekran paylaşımı başlatılamadı. Lütfen tekrar dene.';
  }
}

function hasMediaTechnicalLeak(text: string): boolean {
  return (
    looksTechnicalOrOpaque(text) ||
    /0x[0-9a-f]{6,}/i.test(text) ||
    /\b(hresult|winrt|com\s+error|d3d11|dxgi|wasapi|mft|icodecapi|domexception|video\s+track|audio\s+track|processinput|processoutput|createforwindow|createformonitor|createfreethreaded|startcapture|mfcreate|mftenumex|livekit|publish_track|getusermedia)\b/i.test(text)
  );
}

/**
 * Context-aware sanitizer for camera, screen-share, picker, and audio errors.
 * Prevents COM/WinRT/MFT/WASAPI/DOMException jargon from leaking to end users
 * and stops hardware `'not found'` / `'permission denied'` from misrouting to
 * server/channel RBAC messages. Always logs the raw error to `console.warn`.
 */
export function humanizeMediaError(err: unknown, context: MediaErrorContext): string {
  console.warn(`[Velavox:${context}]`, err);

  const errName =
    err && typeof err === 'object' && typeof (err as { name?: unknown }).name === 'string'
      ? (err as { name: string }).name
      : '';
  const raw = extractRawText(err).trim();
  const combined = `${errName} ${raw}`.trim();
  const s = combined.toLowerCase();

  // GPU TDR / device removed
  if (
    s.includes('0x887a0005') ||
    s.includes('0x887a0006') ||
    s.includes('0x887a0007') ||
    s.includes('dxgi_error_device_removed') ||
    s.includes('dxgi_error_device_reset') ||
    s.includes('dxgi_error_device_hung')
  ) {
    return 'Ekran kartı sürücüsü sıfırlandı. Ekran paylaşımını yeniden başlat.';
  }

  // UAC / elevated window
  if (
    s.includes('0x80070005') ||
    s.includes('e_accessdenied') ||
    s.includes('yönetici haklarıyla') ||
    s.includes('elevated')
  ) {
    if (context === 'screen' || context === 'picker') {
      return 'Bu pencere yönetici haklarıyla çalışıyor ve doğrudan yakalanamıyor. "Ekranlar" sekmesinden tüm ekranı paylaşabilirsin.';
    }
    return 'Cihaza erişim izni reddedildi. Gizlilik ayarlarını kontrol et.';
  }

  // Hardware permission errors
  if (
    errName === 'NotAllowedError' ||
    errName === 'PermissionDeniedError' ||
    errName === 'SecurityError' ||
    s.includes('notallowederror') ||
    s.includes('permissiondeniederror') ||
    s.includes('securityerror') ||
    s.includes('permission denied')
  ) {
    if (context === 'camera') {
      return 'Kamera izni verilmedi. Windows gizlilik ayarlarından kamera erişimini aç.';
    }
    if (context === 'audio') {
      return 'Mikrofon izni verilmedi. Windows gizlilik ayarlarından mikrofon erişimini aç.';
    }
    return 'Ekran paylaşımı izni verilmedi.';
  }

  // Device / window not found
  if (
    errName === 'NotFoundError' ||
    errName === 'DevicesNotFoundError' ||
    s.includes('notfounderror') ||
    s.includes('devicesnotfounderror') ||
    s.includes('device not found') ||
    s.includes('requested device not found')
  ) {
    if (context === 'camera') {
      return 'Kamera bulunamadı. Kameranın bağlı olduğundan emin ol.';
    }
    if (context === 'audio') {
      return 'Mikrofon veya ses cihazı bulunamadı.';
    }
    return 'Seçilen pencere veya ekran bulunamadı.';
  }

  // Device busy / unreadable / driver start failure
  if (
    errName === 'NotReadableError' ||
    errName === 'TrackStartError' ||
    errName === 'AbortError' ||
    s.includes('notreadableerror') ||
    s.includes('trackstarterror') ||
    s.includes('aborterror') ||
    s.includes('sourceunavailable') ||
    s.includes('could not start video source') ||
    s.includes('could not start audio source')
  ) {
    if (context === 'audio') {
      return 'Mikrofon başka bir uygulama tarafından kullanılıyor veya başlatılamadı.';
    }
    return 'Kamera başka bir uygulama tarafından kullanılıyor veya başlatılamadı.';
  }

  // Constraints
  if (errName === 'OverconstrainedError' || s.includes('overconstrainederror')) {
    return 'Kamera istenen çözünürlüğü desteklemiyor.';
  }

  // Hardware/software MFT encoder failures
  if (
    s.includes('mftenumex') ||
    s.includes('mfcreate') ||
    s.includes('processinput') ||
    s.includes('processoutput') ||
    s.includes('hardware mft') ||
    s.includes('icodecapi') ||
    s.includes('mfstartup') ||
    s.includes('encoder') ||
    /\bmft\b/.test(s)
  ) {
    return 'Donanım video kodlayıcısı başlatılamadı. Grafik sürücünün güncel olduğundan emin ol.';
  }

  // WASAPI / audio loopback
  if (
    s.includes('wasapi') ||
    s.includes('iaudioclient') ||
    s.includes('activateaudiointerfaceasync') ||
    s.includes('0x8889') ||
    s.includes('process loopback')
  ) {
    return 'Uygulama veya sistem sesi yakalanamadı.';
  }

  // WGC / D3D11 capture
  if (
    s.includes('createforwindow') ||
    s.includes('createformonitor') ||
    s.includes('startcapture') ||
    s.includes('createfreethreaded') ||
    s.includes('graphicscapture') ||
    s.includes('d3d11') ||
    /\bwgc\b/.test(s)
  ) {
    return 'Seçilen ekran veya pencere yakalanamadı. Başka bir kaynak seçip tekrar dene.';
  }

  // LiveKit / connection timeout
  if (
    s.includes('livekit') ||
    s.includes('publish_track') ||
    s.includes('timed out') ||
    s.includes('timeout') ||
    s.includes('zaman aşımı')
  ) {
    return 'Yayın sunucusuna bağlanılamadı. İnternet bağlantını kontrol et.';
  }

  // Keep already-clean Turkish sentences; sanitize any technical/English leaks.
  const candidate = stripTechnicalPrefixes(raw);
  if (candidate && !hasMediaTechnicalLeak(candidate) && /[çğıöşüÇĞİÖŞÜ]/.test(candidate)) {
    return candidate;
  }

  return mediaFallbackForContext(context);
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
