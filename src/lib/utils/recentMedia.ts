const MAX_RECENT_MEDIA = 6;

function storageKey(userId: string, mode: 'avatar' | 'banner'): string {
  return `ldchat_recent_${mode}s_${userId}`;
}

export function getRecentMedia(userId: string, mode: 'avatar' | 'banner'): string[] {
  if (!userId || typeof window === 'undefined') return [];
  try {
    const raw = localStorage.getItem(storageKey(userId, mode));
    if (!raw) return [];
    const parsed: unknown = JSON.parse(raw);
    if (!Array.isArray(parsed)) return [];
    return parsed
      .filter((item): item is string => typeof item === 'string' && item.trim().length > 0)
      .slice(0, MAX_RECENT_MEDIA);
  } catch {
    return [];
  }
}

export function addRecentMedia(userId: string, mode: 'avatar' | 'banner', hash: string): string[] {
  const clean = hash.trim();
  if (!userId || !clean || typeof window === 'undefined') return [];
  const current = getRecentMedia(userId, mode).filter((item) => item !== clean);
  const next = [clean, ...current].slice(0, MAX_RECENT_MEDIA);
  try {
    localStorage.setItem(storageKey(userId, mode), JSON.stringify(next));
  } catch { /* ignored */ }
  return next;
}

export function clearAllRecentMedia(): void {
  if (typeof window === 'undefined') return;
  try {
    const keys: string[] = [];
    for (let i = 0; i < localStorage.length; i++) {
      const k = localStorage.key(i);
      if (k && (k.startsWith('ldchat_recent_avatars_') || k.startsWith('ldchat_recent_banners_'))) {
        keys.push(k);
      }
    }
    for (const k of keys) {
      localStorage.removeItem(k);
    }
  } catch { /* ignored */ }
}
