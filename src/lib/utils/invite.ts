const CODE = /^[A-Za-z0-9_-]{4,64}$/;

export function parseInviteInput(raw: string): string | null {
  const value = raw.trim();
  if (!value) return null;
  if (CODE.test(value)) return value;
  try {
    const url = new URL(value);
    const parts = url.pathname.split('/').filter(Boolean);
    if (url.protocol === 'ldchat:' && url.hostname === 'invite' && parts[0] && CODE.test(parts[0])) return parts[0];
    if (url.protocol === 'https:' || url.protocol === 'http:') {
      const idx = parts.indexOf('invite');
      if (idx >= 0 && parts[idx + 1] && CODE.test(parts[idx + 1])) return parts[idx + 1];
    }
  } catch { /* raw code already checked */ }
  return null;
}
