/**
 * Lightweight teardown registry used by `auth.ts` on sign-out / session reset.
 *
 * Heavy modules (`media.ts`, `soundboard.ts`) register their own cleanup
 * callbacks when loaded, so `auth.ts` never has to statically pull `livekit-client`
 * into the cold-start bundle while still guaranteeing active calls and audio
 * stop immediately on sign-out or `auth:unauthenticated`.
 */

const cleanupHooks = new Map<string, () => void>();

export function registerSessionCleanup(key: string, fn: () => void): () => void {
  cleanupHooks.set(key, fn);
  return () => {
    if (cleanupHooks.get(key) === fn) {
      cleanupHooks.delete(key);
    }
  };
}

export function runSessionCleanup(): void {
  for (const [key, fn] of Array.from(cleanupHooks.entries())) {
    try {
      fn();
    } catch (err) {
      console.warn(`[sessionCleanup] hook "${key}" failed:`, err);
    }
  }
}

export function getRegisteredSessionCleanupKeys(): string[] {
  return Array.from(cleanupHooks.keys());
}
