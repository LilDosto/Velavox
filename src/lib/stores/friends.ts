import { writable, get } from 'svelte/store';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import { friendApi, type FriendInfo, type FriendStatus } from '$lib/api/tauri';
import { toastStore } from './notifications';
import { humanizeError } from '$lib/utils/humanizeError';

interface FriendsState {
  friends: FriendInfo[];
  loading: boolean;
  error: string | null;
}

/**
 * Normalizes a user-entered handle, `@username`, or profile/friend share URL
 * (`https://ttmadethat.shop/u/alice`, `veilanon://friend/alice`, etc.) into a clean handle.
 */
export function normalizeFriendInput(input: string): string {
  let clean = input.trim();
  const lower = clean.replace(/[A-Z]/g, (c) => c.toLowerCase());
  for (const marker of ['/u/', '/user/', '/profile/', '/friend-request/', '/add-friend/', '/friend/']) {
    const idx = lower.indexOf(marker);
    if (idx !== -1) {
      clean = clean.slice(idx + marker.length);
      break;
    }
  }
  return clean.split('?')[0].split('#')[0].split('/')[0].trim().replace(/^@+/, '').trim();
}

function createFriendsStore() {
  const { subscribe, update, set } = writable<FriendsState>({
    friends: [],
    loading: false,
    error: null,
  });

  const knownIncomingIds = new Set<string>();
  let hasInitialized = false;
  /** True once the list has been fetched at least once for the current session. */
  let loadedOnce = false;
  let loadTimer: ReturnType<typeof setTimeout> | null = null;
  let inFlightLoad: Promise<FriendInfo[]> | null = null;
  let pendingReload = false;
  let pollInterval: ReturnType<typeof setInterval> | null = null;
  let realtimeActive = false;
  let realtimeGeneration = 0;
  let realtimeUnlistens: UnlistenFn[] = [];
  let windowFocusHandler: (() => void) | null = null;
  let windowOnlineHandler: (() => void) | null = null;
  let currentUserIdGetter: () => string | null = () => null;

  function removeFriendLocally(userId: string) {
    update(s => ({ ...s, friends: s.friends.filter(f => f.userId !== userId) }));
    knownIncomingIds.delete(userId);
  }

  function scheduleLoad(delayMs = 150) {
    if (loadTimer !== null) {
      clearTimeout(loadTimer);
    }
    loadTimer = setTimeout(() => {
      loadTimer = null;
      void doLoad();
    }, delayMs);
  }

  function sameFriends(a: FriendInfo[], b: FriendInfo[]): boolean {
    if (a === b) return true;
    if (a.length !== b.length) return false;
    for (let i = 0; i < a.length; i += 1) {
      const x = a[i];
      const y = b[i];
      if (
        x.userId !== y.userId ||
        x.status !== y.status ||
        x.onlineStatus !== y.onlineStatus ||
        x.username !== y.username ||
        x.displayName !== y.displayName ||
        (x.avatarHash ?? null) !== (y.avatarHash ?? null) ||
        (x.profileGradient ?? null) !== (y.profileGradient ?? null)
      ) {
        return false;
      }
    }
    return true;
  }

  async function doLoad(): Promise<FriendInfo[]> {
    if (inFlightLoad) {
      pendingReload = true;
      return inFlightLoad;
    }

    // Stale-while-revalidate: a spinner only for the very first, empty load.
    const currentState = get({ subscribe });
    const isFirstLoad = !loadedOnce && currentState.friends.length === 0;
    if (isFirstLoad) {
      update(s => ({ ...s, loading: true, error: null }));
    }

    const task = (async (): Promise<FriendInfo[]> => {
      try {
        const friends = await friendApi.list();
        const currentIncoming = new Set<string>();

        for (const f of friends) {
          if (f.status === 'pending_incoming') {
            currentIncoming.add(f.userId);
          }
        }

        if (hasInitialized) {
          for (const f of friends) {
            if (f.status === 'pending_incoming' && !knownIncomingIds.has(f.userId)) {
              knownIncomingIds.add(f.userId);
              void toastStore.notifyFriendRequest({
                username: f.username,
                displayName: f.displayName,
                avatarHash: f.avatarHash,
                userId: f.userId,
              });
            }
          }
        } else {
          for (const id of currentIncoming) {
            knownIncomingIds.add(id);
          }
          hasInitialized = true;
        }

        // Prune IDs that are no longer pending_incoming so future re-requests notify again
        for (const knownId of Array.from(knownIncomingIds)) {
          if (!currentIncoming.has(knownId)) {
            knownIncomingIds.delete(knownId);
          }
        }

        loadedOnce = true;
        const previous = get({ subscribe }).friends;
        if (!sameFriends(previous, friends)) {
          set({ friends, loading: false, error: null });
        } else if (get({ subscribe }).loading || get({ subscribe }).error) {
          update(s => ({ ...s, loading: false, error: null }));
        }
        return friends;
      } catch (err) {
        // Keep the list we already have; only surface the error, never blank the UI.
        update(s => ({ ...s, loading: false, error: humanizeError(err, 'Arkadaş listesi yüklenemedi.') }));
        return get({ subscribe }).friends;
      } finally {
        inFlightLoad = null;
        if (pendingReload) {
          pendingReload = false;
          scheduleLoad(80);
        }
      }
    })();

    inFlightLoad = task;
    return task;
  }

  function startFallbackPoll() {
    if (pollInterval || typeof window === 'undefined') return;
    pollInterval = setInterval(() => {
      if (typeof document !== 'undefined' && document.visibilityState === 'hidden') return;
      void doLoad();
    }, 12000);
  }

  function stopFallbackPoll() {
    if (pollInterval) {
      clearInterval(pollInterval);
      pollInterval = null;
    }
  }

  function stopRealtime() {
    realtimeActive = false;
    realtimeGeneration += 1;
    stopFallbackPoll();
    if (loadTimer !== null) {
      clearTimeout(loadTimer);
      loadTimer = null;
    }
    for (const unlisten of realtimeUnlistens) {
      try { unlisten(); } catch { /* ignore */ }
    }
    realtimeUnlistens = [];
    if (typeof window !== 'undefined') {
      if (windowFocusHandler) {
        window.removeEventListener('focus', windowFocusHandler);
        windowFocusHandler = null;
      }
      if (windowOnlineHandler) {
        window.removeEventListener('online', windowOnlineHandler);
        windowOnlineHandler = null;
      }
    }
  }

  function initRealtime(getCurrentUserId: () => string | null): () => void {
    currentUserIdGetter = getCurrentUserId;
    if (typeof window === 'undefined') return () => {};
    if (realtimeActive) {
      return () => stopRealtime();
    }

    realtimeActive = true;
    const gen = ++realtimeGeneration;

    const register = (promise: Promise<UnlistenFn>) => {
      promise
        .then(fn => {
          if (!realtimeActive || gen !== realtimeGeneration) {
            fn();
          } else {
            realtimeUnlistens.push(fn);
          }
        })
        .catch(() => {});
    };

    register(
      listen('friends:changed', () => {
        scheduleLoad(120);
      })
    );

    register(
      listen('presence:changed', () => {
        scheduleLoad(450);
      })
    );

    register(
      listen('user:updated', () => {
        scheduleLoad(400);
      })
    );

    register(
      listen<{ connected?: boolean }>('veilanon:realtime-status', (e) => {
        if (e.payload?.connected) {
          scheduleLoad(200);
        }
      })
    );

    register(
      listen<{
        type?: string;
        action?: string;
        sender_id?: string;
        sender_username?: string;
        sender_display_name?: string;
        sender_avatar_hash?: string | null;
        target_id?: string;
      }>('veilanon:broadcast', (e) => {
        const p = e.payload;
        if (!p || p.type !== 'friend_request') return;

        const myId = currentUserIdGetter();
        const isTarget = Boolean(myId) && Boolean(p.target_id) && p.target_id === myId;
        const isSender = Boolean(myId) && p.sender_id === myId;
        if (!isTarget && !isSender) return;

        const isBlockedSender = Boolean(
          p.sender_id &&
            get({ subscribe }).friends.some(
              (f) => f.userId === p.sender_id && f.status === 'blocked'
            )
        );

        if (isTarget && p.action === 'incoming' && p.sender_username && !isBlockedSender) {
          const senderId = p.sender_id;
          if (!senderId || !knownIncomingIds.has(senderId)) {
            if (senderId) knownIncomingIds.add(senderId);
            void toastStore.notifyFriendRequest({
              username: p.sender_username,
              displayName: p.sender_display_name || p.sender_username,
              avatarHash: p.sender_avatar_hash ?? null,
              userId: senderId,
            });
          }
        } else if (isTarget && p.action === 'accepted' && p.sender_username && !isBlockedSender) {
          toastStore.success(`@${p.sender_username} arkadaşlık isteğini kabul etti! 🎉`);
        }

        scheduleLoad(100);
      })
    );

    windowFocusHandler = () => scheduleLoad(250);
    windowOnlineHandler = () => scheduleLoad(250);
    window.addEventListener('focus', windowFocusHandler);
    window.addEventListener('online', windowOnlineHandler);

    startFallbackPoll();

    return () => stopRealtime();
  }

  return {
    subscribe,
    initRealtime,
    stopRealtime,

    async load(forceFresh = false): Promise<FriendInfo[]> {
      if (loadTimer !== null) {
        clearTimeout(loadTimer);
        loadTimer = null;
      }
      if (forceFresh && inFlightLoad) {
        await inFlightLoad;
      }
      const list = await doLoad();
      if (realtimeActive) {
        startFallbackPoll();
      }
      return list;
    },

    async add(username: string): Promise<FriendInfo | null> {
      const clean = normalizeFriendInput(username);
      if (!clean) throw new Error('Geçerli bir kullanıcı adı girin');
      await friendApi.add({ username: clean });
      const list = await this.load(true);
      const lower = clean.toLowerCase();
      return (
        list.find(
          f =>
            f.username.toLowerCase() === lower ||
            f.userId === clean ||
            (f.displayName && f.displayName.toLowerCase() === lower)
        ) ?? null
      );
    },

    async accept(userId: string): Promise<void> {
      await friendApi.accept(userId);
      knownIncomingIds.delete(userId);
      await this.load(true);
    },

    async reject(userId: string): Promise<void> {
      await friendApi.reject(userId);
      removeFriendLocally(userId);
      await this.load(true);
    },

    async cancel(userId: string): Promise<void> {
      await friendApi.cancel(userId);
      removeFriendLocally(userId);
      await this.load(true);
    },

    async remove(userId: string): Promise<void> {
      await friendApi.remove(userId);
      removeFriendLocally(userId);
      await this.load(true);
    },

    async block(userId: string): Promise<void> {
      await friendApi.block(userId);
      knownIncomingIds.delete(userId);
      await this.load(true);
    },

    async unblock(userId: string): Promise<void> {
      await friendApi.unblock(userId);
      await this.load(true);
    },

    setStatus(userId: string, status: FriendStatus) {
      update(s => ({
        ...s,
        friends: s.friends.map(f => (f.userId === userId ? { ...f, status } : f)),
      }));
    },

    reset() {
      stopRealtime();
      pendingReload = false;
      inFlightLoad = null;
      knownIncomingIds.clear();
      hasInitialized = false;
      loadedOnce = false;
      set({ friends: [], loading: false, error: null });
    },
  };
}

export const friendsStore = createFriendsStore();
