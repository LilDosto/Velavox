/**
 * Message store — manages channel message state
 */
import { writable, derived } from 'svelte/store';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { get } from 'svelte/store';
import { toastStore, syncNotificationUiStateToRust } from './notifications';
import { humanizeError } from '$lib/utils/humanizeError';
import { spaceStore } from './spaces';
import { uiStore } from './ui';
import { authStore } from './auth';

/** Whether a newly arrived message should raise unread/notification state. */
export function shouldSurfaceIncomingMessage(
  isActiveChannel: boolean,
  windowFocused: boolean,
  atBottom: boolean,
): boolean {
  return !(isActiveChannel && windowFocused && atBottom);
}

/** Bottom-of-scroll state of the active message list, used by notification gating. */
export const chatAtBottom = writable(true);
chatAtBottom.subscribe((atBottom) => {
  void syncNotificationUiStateToRust({ chatAtBottom: atBottom });
});
import { mlsApi } from '$lib/api/tauri';
import {
  BotApiError,
  botErrorMessage,
  dispatchBotCommand,
  listCommands,
  parseSlashCommand,
  type BotCommand,
} from '$lib/bots/api';

export interface Message {
  id: string;
  /** Stable DOM key across optimistic temp id -> server id replacement. */
  localKey?: string;
  channelId: string;
  senderId: string;
  content: string | null;
  messageType: string;
  status: 'sending' | 'sent' | 'delivered' | 'read' | 'failed' | 'queued' | 'waiting_key' | 'locked';
  replyToId: string | null;
  pinned: boolean;
  reactions: Array<{ emoji: string; userIds: string[]; count: number }>;
  attachments: unknown[];
  editedAt: number | null;
  createdAt: number;
  deletedAt?: number | null;
  disappearsAt: number | null;
  // Local ephemeral state
  isOwn?: boolean;
  /** Real rejection reason for a failed send, shown in the retry tooltip. */
  sendError?: string | null;
  /** Local wall-clock when this client confirmed the send (plaintext pin window). */
  clientSentAt?: number;
  senderName?: string;
  senderAvatarHash?: string | null;
  senderRoleColor?: string | null;
  senderTotalGameSeconds?: number;
  senderTotalMusicSeconds?: number;
  senderShowActivityBadges?: boolean;
  senderUniqueGamesCount?: number;
  senderUniqueArtistsCount?: number;
  // Bot platform payloads (optional; opaque, normalized in `$lib/bots/api`)
  embed?: unknown;
  components?: unknown;
  authorIsBot?: boolean;
  isBot?: boolean;
}

export interface TypingUser {
  userId: string;
  name: string;
}

export interface MessageState {
  byChannel: Record<string, Message[]>;
  loading: Record<string, boolean>;
  hasMore: Record<string, boolean>;
  typingUsers: Record<string, TypingUser[]>;
  mlsPending: Record<string, string | null>;
}

/** `veilanon:realtime-resync` — the socket (re)connected and every change
 *  emitted while it was down was lost (postgres_changes has no replay). */
interface RealtimeResyncPayload {
  reason?: string;
}

/** `veilanon:realtime-message-update` — one row changed (edit/pin/reaction).
 *  Already persisted by Rust; `content` is null for metadata-only changes. */
interface RealtimeMessageUpdatePayload {
  change?: string;
  channelId?: string;
  message?: Partial<Message> & { id?: string; channelId?: string };
}

/** `veilanon:realtime-message-delete` — the row was tombstoned (soft delete on
 *  the server or a hard DELETE seen through `old_record`). */
interface RealtimeMessageDeletePayload {
  change?: string;
  channelId?: string;
  messageId?: string;
  deletedAt?: number | null;
}

const CACHE_KEY_PREFIX = 'veilanon_msg_cache_';
const MAX_CACHED_MESSAGES_PER_CHANNEL = 100;
export const MAX_RESIDENT_CHANNELS = 8;

/**
 * Evict oldest idle channels beyond `maxResident`, preserving the active
 * channel and any channel with local unconfirmed (`sending`/`failed`/`queued`/
 * `waiting_key`) bubbles.
 */
export function evictOverflowChannels(
  state: MessageState,
  lruOrder: string[],
  activeChannelId: string | null,
  unconfirmedStatuses: ReadonlySet<Message['status']>,
  maxResident = MAX_RESIDENT_CHANNELS,
  onEvict?: (channelId: string, msgs: Message[]) => void,
): { state: MessageState; lruOrder: string[]; evicted: string[] } {
  const keys = Object.keys(state.byChannel);
  if (keys.length <= maxResident) {
    return { state, lruOrder, evicted: [] };
  }
  const ordered = [
    ...lruOrder.filter((id) => id in state.byChannel),
    ...keys.filter((id) => !lruOrder.includes(id)),
  ];
  const nextByChannel = { ...state.byChannel };
  const nextHasMore = { ...state.hasMore };
  const nextLoading = { ...state.loading };
  const evicted: string[] = [];

  for (const cid of ordered) {
    if (Object.keys(nextByChannel).length <= maxResident) break;
    if (cid === activeChannelId) continue;
    const msgs = nextByChannel[cid];
    if (Array.isArray(msgs) && msgs.some((m) => unconfirmedStatuses.has(m.status))) {
      continue;
    }
    if (Array.isArray(msgs) && msgs.length > 0) {
      onEvict?.(cid, msgs);
    }
    delete nextByChannel[cid];
    delete nextHasMore[cid];
    delete nextLoading[cid];
    evicted.push(cid);
  }

  if (evicted.length === 0) {
    return { state, lruOrder: ordered, evicted };
  }
  const evictedSet = new Set(evicted);
  return {
    state: {
      ...state,
      byChannel: nextByChannel,
      hasMore: nextHasMore,
      loading: nextLoading,
    },
    lruOrder: ordered.filter((id) => !evictedSet.has(id)),
    evicted,
  };
}

function stripAttachmentKeys(attachments: unknown): unknown[] {
  if (!Array.isArray(attachments)) return [];
  return attachments.map((att) => {
    if (!att || typeof att !== 'object') return att;
    const { contentKeyCiphertext: _dropped, ...rest } = att as Record<string, unknown>;
    return rest;
  });
}

function sanitizeCachedMessages(msgs: Message[]): Message[] {
  return msgs.map((m) =>
    Array.isArray(m.attachments) && m.attachments.length > 0
      ? { ...m, attachments: stripAttachmentKeys(m.attachments) }
      : m
  );
}

/** Purge any plaintext file keys left behind in localStorage by older builds. */
export function scrubLegacyAttachmentKeysFromStorage(): void {
  if (typeof window === 'undefined' || !window.localStorage) return;
  try {
    for (let i = 0; i < localStorage.length; i++) {
      const key = localStorage.key(i);
      if (!key || !key.startsWith(CACHE_KEY_PREFIX)) continue;
      const raw = localStorage.getItem(key);
      if (!raw || !raw.includes('contentKeyCiphertext')) continue;
      const parsed = JSON.parse(raw);
      if (!Array.isArray(parsed)) continue;
      const sanitized = sanitizeCachedMessages(parsed as Message[]);
      localStorage.setItem(key, JSON.stringify(sanitized));
    }
  } catch { /* ignore storage restrictions */ }
}

const CACHE_SAVE_DEBOUNCE_MS = 500;
const pendingCachePayloads = new Map<string, Message[]>();
const cacheSaveTimers = new Map<string, ReturnType<typeof setTimeout>>();

export function saveChannelCache(channelId: string, msgs: Message[]) {
  if (typeof window === 'undefined' || !channelId) return;
  try {
    const toSave = sanitizeCachedMessages(msgs.slice(-MAX_CACHED_MESSAGES_PER_CHANNEL));
    localStorage.setItem(`${CACHE_KEY_PREFIX}${channelId}`, JSON.stringify(toSave));
  } catch { /* quota full or private mode */ }
}

function scheduleChannelCacheSave(channelId: string, msgs: Message[]) {
  if (typeof window === 'undefined' || !channelId) return;
  pendingCachePayloads.set(channelId, msgs);
  if (cacheSaveTimers.has(channelId)) return;
  const timer = setTimeout(() => {
    cacheSaveTimers.delete(channelId);
    const payload = pendingCachePayloads.get(channelId);
    pendingCachePayloads.delete(channelId);
    if (payload) saveChannelCache(channelId, payload);
  }, CACHE_SAVE_DEBOUNCE_MS);
  cacheSaveTimers.set(channelId, timer);
}

function flushAllChannelCaches() {
  for (const timer of cacheSaveTimers.values()) clearTimeout(timer);
  cacheSaveTimers.clear();
  for (const [cid, msgs] of pendingCachePayloads.entries()) {
    saveChannelCache(cid, msgs);
  }
  pendingCachePayloads.clear();
}

function clearPendingCacheSaves() {
  for (const timer of cacheSaveTimers.values()) clearTimeout(timer);
  cacheSaveTimers.clear();
  pendingCachePayloads.clear();
}

if (typeof window !== 'undefined') {
  window.addEventListener('beforeunload', flushAllChannelCaches);
}

/** One-line, length-capped reason from a send failure for the retry tooltip. */
function shortSendError(err: unknown): string {
  const raw = err instanceof Error ? err.message : String(err);
  return raw
    .replace(/^Error:\s*/, '')
    .replace(/\s+/g, ' ')
    .trim()
    .slice(0, 200);
}

/** How long a send may take before the bubble is marked "slow". The backend
 *  caps its stages at ~20–30 s (8–12 s MLS + 12 s HTTP + repair), so this is a
 *  HINT only: it must never finalize the send as failed and must never make the
 *  composer restore a stale draft. The real outcome arrives over IPC or via
 *  `veilanon:message-status`. */
const SLOW_SEND_HINT_MS = 15_000;

/** Statuses that exist only locally and must never be dropped by a server merge. */
const LOCAL_UNCONFIRMED_STATUSES: ReadonlySet<Message['status']> = new Set([
  'sending',
  'failed',
  'queued',
  'waiting_key',
]);

/** Only truly in-flight optimistic bubbles without a confirmed server id may match by content. */
const CONTENT_FALLBACK_STATUSES: ReadonlySet<Message['status']> = new Set([
  'sending',
  'queued',
]);

export function isAmbiguousSendTimeout(err: unknown): boolean {
  return /zaman aşımı|timed?\s*out|SEND_TIMEOUT/i.test(String(err ?? ''));
}

/** A sent bubble keeps its local plaintext for this window even if a slower
 *  server sync later returns a locked/waiting_key placeholder for the id. */
const RECENT_SENT_PIN_SECONDS = 30;
function isRecentLocallySent(message: Message, now = Date.now() / 1000): boolean {
  return (
    !!message.localKey &&
    !message.deletedAt &&
    (message.status === 'sent' || message.status === 'delivered' || message.status === 'read') &&
    now - (message.clientSentAt ?? message.createdAt ?? 0) <= RECENT_SENT_PIN_SECONDS
  );
}

/** Commands whose server side must purge messages (mirrors bot-api). */

function withTimeout<T>(promise: Promise<T>, ms: number, message: string): Promise<T> {
  return new Promise<T>((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error(message)), ms);
    promise.then(
      (value) => { clearTimeout(timer); resolve(value); },
      (err) => { clearTimeout(timer); reject(err); }
    );
  });
}

function isMlsPendingError(err: unknown): boolean {
  const text = String(err instanceof Error ? err.message : err);
  return text.includes('el sıkışması bekleniyor') || text.includes('MLS_PENDING');
}

/**
 * Merge server rows into a local list without ever dropping local-only rows
 * (`sending` / `failed` / `queued` / `waiting_key`).
 *
 * - Rows are matched by id first (the optimistic temp id is now sent to Rust,
 *   so the server row comes back with the same id).
 * - Legacy/foreign rows fall back to a sender+content+time heuristic, limited
 *   to unconfirmed local rows and a 60 s window.
 * - With `keepAllLocal` (sync / older-page loads) every local row survives;
 *   without it (first page) only still-unconfirmed local rows are kept.
 */
export function mergeMessages(
  local: Message[],
  incoming: Message[],
  opts: { keepAllLocal?: boolean; currentUserId?: string | null; reconcileWindowSeconds?: number } = {}
): Message[] {
  const { keepAllLocal = false, currentUserId = null, reconcileWindowSeconds = 60 } = opts;
  const usedLocalIds = new Set<string>();
  const incomingIds = new Set<string>();
  const localById = new Map<string, Message>(local.map((m) => [m.id, m]));
  const merged: Message[] = [];

  const isSameAuthor = (candidate: Message): boolean =>
    candidate.isOwn === true ||
    candidate.senderId === 'self' ||
    (!!currentUserId && candidate.senderId === currentUserId);

  for (const remote of incoming) {
    incomingIds.add(remote.id);
    let base = localById.get(remote.id);
    if (base) {
      usedLocalIds.add(base.id);
    } else {
      // Legacy fallback: reconcile an optimistic row that has no shared id yet.
      let best: Message | undefined;
      let bestDelta = Number.POSITIVE_INFINITY;
      for (const candidate of local) {
        if (usedLocalIds.has(candidate.id)) continue;
        if (!CONTENT_FALLBACK_STATUSES.has(candidate.status)) continue;
        if (!isSameAuthor(candidate)) continue;
        // Do not "confirm" a bubble with a row the server could not decrypt.
        if (remote.status === 'locked') continue;
        if ((candidate.content ?? '') !== (remote.content ?? '')) continue;
        const delta = Math.abs((candidate.createdAt || 0) - (remote.createdAt || 0));
        if (delta <= reconcileWindowSeconds && delta < bestDelta) {
          best = candidate;
          bestDelta = delta;
        }
      }
      if (best) {
        base = best;
        usedLocalIds.add(best.id);
      }
    }

    // A failed local send must stay failed and retryable. A locked/waiting_key
    // server placeholder for the same id (the "ghost" bug) must not replace it.
    const keepLocalFailure =
      base?.status === 'failed' &&
      (remote.status === 'locked' || remote.status === 'waiting_key');
    // Bots are plaintext by design: a bot row must never be downgraded to
    // locked/waiting_key, and its text lives in `content` (never ciphertext).
    const botRow =
      remote.authorIsBot === true ||
      remote.isBot === true ||
      base?.authorIsBot === true ||
      base?.isBot === true;
    const keepBotPlaintext =
      botRow && (remote.status === 'locked' || remote.status === 'waiting_key');
    // A server placeholder (locked/waiting_key or empty content) must never
    // replace a bubble that is still in the local send pipeline. This was the
    // first-message flicker: sync/load returned the MLS placeholder with the
    // same temp id and the optimistic bubble vanished until send completed.
    const keepLocalPending =
      !!base &&
      !remote.deletedAt &&
      (base.status === 'sending' || base.status === 'queued' || base.status === 'waiting_key') &&
      (remote.status === 'locked' || remote.status === 'waiting_key' || !remote.content);
    // Plaintext pinning: a locally confirmed message keeps its content, id and
    // status for 30 s even if a slower sync returns an encrypted placeholder
    // or an empty row for the same id. This closes the send -> vanish -> resend
    // flicker that remained after the sending-only guard.
    const keepRecentSent =
      !!base &&
      !remote.deletedAt &&
      isRecentLocallySent(base) &&
      (remote.status === 'locked' || remote.status === 'waiting_key' || !remote.content);
    if ((keepLocalPending || keepRecentSent) && base) {
      merged.push({
        ...base,
        ...remote,
        id: base.id,
        localKey: base.localKey ?? base.id,
        content: base.content,
        status: base.status,
        sendError: base.sendError ?? null,
      });
      continue;
    }
    merged.push({
      ...(base ?? {}),
      ...remote,
      content: keepLocalFailure
        ? (base?.content ?? remote.content ?? null)
        : (remote.content ?? base?.content ?? null),
      attachments: remote.attachments && remote.attachments.length > 0
        ? remote.attachments
        : (base?.attachments ?? []),
      isOwn: base?.isOwn ?? (remote.senderId === 'self' || (!!currentUserId && remote.senderId === currentUserId)),
      sendError: keepLocalFailure ? (base?.sendError ?? null) : null,
      status: keepLocalFailure ? 'failed' : (keepBotPlaintext ? 'sent' : remote.status),
      authorIsBot: botRow,
      localKey: base?.localKey ?? base?.id,
      clientSentAt: base?.clientSentAt,
      createdAt: remote.createdAt || base?.createdAt || 0,
    });
  }

  for (const candidate of local) {
    if (incomingIds.has(candidate.id) || usedLocalIds.has(candidate.id)) continue;
    if (!keepAllLocal && !LOCAL_UNCONFIRMED_STATUSES.has(candidate.status) && !isRecentLocallySent(candidate)) continue;
    merged.push(candidate);
  }

  merged.sort((a, b) => (a.createdAt || 0) - (b.createdAt || 0));
  // Deduplicate by id, keeping the later (merged) entry.
  const byId = new Map<string, Message>();
  for (const m of merged) byId.set(m.id, m);
  return [...byId.values()].sort((a, b) => (a.createdAt || 0) - (b.createdAt || 0));
}

function loadChannelCache(channelId: string): Message[] {
  if (typeof window === 'undefined' || !channelId) return [];
  try {
    const raw = localStorage.getItem(`${CACHE_KEY_PREFIX}${channelId}`);
    if (raw) {
      const parsed = JSON.parse(raw);
      if (Array.isArray(parsed)) return parsed;
    }
  } catch { /* ignore */ }
  return [];
}

/**
 * Server (space) that owns a channel, from the in-memory stores. DM and group-DM
 * channels have no server, so they never dispatch slash commands.
 */
function serverIdForChannel(channelId: string): string | null {
  const spaces = get(spaceStore);
  for (const spaceId of Object.keys(spaces.channelsBySpace)) {
    if (spaces.channelsBySpace[spaceId].some((channel) => channel.id === channelId)) {
      return spaceId;
    }
  }
  const ui = get(uiStore);
  if (ui.activeChannelId === channelId && ui.activeSpaceId) return ui.activeSpaceId;
  return null;
}

/**
 * A `/command` is E2EE, so the server never sees it. This parses the command
 * before sending and calls `POST /bot-command`; a recognized command is never
 * stored as a raw chat message. Returns true when the slash command belongs to
 * an installed bot (whether delivery succeeded or not), false for normal text.
 */
async function dispatchSlashCommand(channelId: string, content: string): Promise<boolean> {
  if (!content.trim().startsWith('/')) return false;
  const serverId = serverIdForChannel(channelId);
  if (!serverId) return false;

  let commands: BotCommand[] = [];
  try {
    commands = await listCommands(serverId);
  } catch {
    // Bot service unreachable: keep the text as ordinary chat and let the
    // user retry when the service is back.
    return false;
  }

  let parsed = parseSlashCommand(content, commands);
  if (!parsed && commands.length > 0) {
    // The session cache can predate a bot install / command registration.
    try {
      commands = await listCommands(serverId, { force: true });
      parsed = parseSlashCommand(content, commands);
    } catch { /* keep parsed === null */ }
  }
  if (!parsed) return false;

  const notice = (text: string, ttlMs = 6000) =>
    messageStore.addLocalNotice(channelId, text, ttlMs);

  try {
    const delivery = await dispatchBotCommand({
      serverId,
      channelId,
      command: parsed.command,
      args: parsed.args,
    });
    if (delivery.delivered === 0) {
      const detail = `/${parsed.command} komutunu işleyen bir bot yok.`;
      toastStore.info(detail);
      notice(`Komut iletilemedi: ${detail}`, 10_000);
    } else {
      notice(`/${parsed.command} LD Bot'a iletildi. Yanıt bekleniyor…`, 5000);
      toastStore.success(`/${parsed.command} LD Bot'a iletildi.`);
    }
  } catch (err) {
    const detail =
      err instanceof BotApiError
        ? botErrorMessage(err)
        : humanizeError(err, 'Komut iletilemedi.');
    toastStore.error(detail);
    notice(detail, 10_000);
    console.warn('[messages] bot komutu gönderilemedi:', err);
  }
  return true;
}

function createMessageStore() {
  const { subscribe, update } = writable<MessageState>({
    byChannel: {},
    loading: {},
    hasMore: {},
    typingUsers: {},
    mlsPending: {},
  });

  let realtimeUnlisten: (() => void) | null = null;
  let broadcastUnlisten: (() => void) | null = null;
  let resyncUnlisten: (() => void) | null = null;
  let messageUpdateUnlisten: (() => void) | null = null;
  let messageDeleteUnlisten: (() => void) | null = null;
  let mlsSessionUnlisten: (() => void) | null = null;
  let mlsPendingUnlisten: (() => void) | null = null;
  let dmKeyReadyUnlisten: (() => void) | null = null;
  let dmPeerKeyChangedUnlisten: (() => void) | null = null;
  let keyWaitingUnlisten: (() => void) | null = null;
  let messageFailedUnlisten: (() => void) | null = null;
  let messageStatusUnlisten: (() => void) | null = null;
  let realtimeStatusUnlisten: (() => void) | null = null;
  let messagesSyncedUnlisten: (() => void) | null = null;
  let unreadUpdatedUnlisten: (() => void) | null = null;
  let channelRefreshUnlisten: (() => void) | null = null;
  let pollTimer: ReturnType<typeof setInterval> | null = null;
  let dmSyncTimer: ReturnType<typeof setInterval> | null = null;
  let realtimeConnected = false;
  let lastPollSyncAt = 0;
  let lastDmSyncAt = 0;
  const typingTimers: Record<string, ReturnType<typeof setTimeout>> = {};
  const mlsSyncInFlight = new Map<string, Promise<void>>();
  /** One in-flight `syncChannel` per channel (poll + realtime + loadMessages). */
  const syncInFlight = new Map<string, Promise<void>>();
  /** One in-flight `loadMessages` per channel+page: ChatView can call it twice
   *  (mount effect + onMount), and racing two IPC loads merged stale pages. */
  const loadInFlight = new Map<string, Promise<void>>();
  /** Channels whose first SQLite transcript page has been loaded into memory. */
  const loadedChannels = new Set<string>();
  let channelLruOrder: string[] = [];
  let activeChannelGetter: (() => string | null) | undefined;

  function touchAndEvictChannels(s: MessageState, channelId: string): MessageState {
    channelLruOrder = channelLruOrder.filter((id) => id !== channelId);
    channelLruOrder.push(channelId);
    let activeId: string | null = null;
    try {
      activeId = activeChannelGetter?.() ?? null;
    } catch { /* ignore */ }
    const res = evictOverflowChannels(
      s,
      channelLruOrder,
      activeId,
      LOCAL_UNCONFIRMED_STATUSES,
      MAX_RESIDENT_CHANNELS,
      (evictedId, msgs) => {
        saveChannelCache(evictedId, msgs);
        loadedChannels.delete(evictedId);
      },
    );
    channelLruOrder = res.lruOrder;
    return res.state;
  }

  // ── Admin /clear ────────────────────────────────────────────────────────
  // Runs through the permission-gated Rust purge command: no bot dependency and
  // no normal chat message is posted for the command itself.
  function parseClearCommand(text: string): { count: number } | null {
    const match = text.trim().match(/^\/clear(?:\s+(all|hepsi|tümü|tumu|\*|\d{1,7}))?$/i);
    if (!match) return null;
    const arg = (match[1] ?? '').toLowerCase();
    if (!arg) return { count: 100 };
    if (arg === 'all' || arg === 'hepsi' || arg === 'tümü' || arg === 'tumu' || arg === '*') {
      return { count: 0 };
    }
    return { count: Math.max(1, Math.min(1_000_000, Number(arg))) };
  }

  function isGroupMlsChannel(channelId: string): boolean {
    try {
      const spaces = get(spaceStore);
      const dm = spaces.dmChannels.find(d => d.id === channelId);
      if (dm) return dm.channelType === 'group_dm';
      for (const list of Object.values(spaces.channelsBySpace)) {
        const ch = list.find(c => c.id === channelId);
        if (ch) return ch.channelType !== 'category';
      }
    } catch { /* ignore */ }
    return true;
  }

  function applySyncedRowsToChannel(channelId: string, fresh: Message[]) {
    if (!fresh.length) return;
    const state = get({ subscribe });
    const memoryList = state.byChannel[channelId];
    const hasMemoryList = Array.isArray(memoryList) && memoryList.length > 0;
    const isLoaded = loadedChannels.has(channelId);
    const baseList = hasMemoryList
      ? memoryList
      : !isLoaded
        ? loadChannelCache(channelId)
        : [];

    let currentUserId: string | null = null;
    try {
      currentUserId = get(authStore).identity?.id ?? null;
    } catch { /* ignored */ }

    const freshLive = fresh.filter((m) => !m.deletedAt);
    const merged = mergeMessages(baseList, freshLive, {
      keepAllLocal: true,
      currentUserId,
    });

    for (const row of fresh) {
      if (!row.deletedAt) continue;
      const idx = merged.findIndex((m) => m.id === row.id);
      if (idx >= 0) {
        merged[idx] = {
          ...merged[idx],
          deletedAt: row.deletedAt,
          authorIsBot: merged[idx].authorIsBot ?? row.authorIsBot,
        };
      }
    }

    const existingForCompare = hasMemoryList ? memoryList : baseList;
    const changed =
      merged.length !== existingForCompare.length ||
      merged.some((m, i) => {
        const prev = existingForCompare[i];
        return (
          !prev ||
          prev.id !== m.id ||
          prev.status !== m.status ||
          prev.content !== m.content ||
          prev.pinned !== m.pinned ||
          prev.editedAt !== m.editedAt ||
          prev.deletedAt !== m.deletedAt ||
          JSON.stringify(prev.reactions ?? []) !== JSON.stringify(m.reactions ?? []) ||
          JSON.stringify(prev.attachments ?? []) !== JSON.stringify(m.attachments ?? []) ||
          JSON.stringify(prev.embed ?? null) !== JSON.stringify(m.embed ?? null) ||
          JSON.stringify(prev.components ?? null) !== JSON.stringify(m.components ?? null)
        );
      });
    const liveCount = merged.filter((m) => !m.deletedAt).length;
    const nextHasMore = Boolean(state.hasMore[channelId]) || liveCount >= 50;
    if (!changed && hasMemoryList && nextHasMore === Boolean(state.hasMore[channelId])) {
      return;
    }

    if (isLoaded || hasMemoryList || baseList.length > 0) {
      scheduleChannelCacheSave(channelId, merged);
    }
    if (!hasMemoryList && !isLoaded) {
      return;
    }
    update(s => touchAndEvictChannels({
      ...s,
      byChannel: {
        ...s.byChannel,
        [channelId]: merged,
      },
      hasMore: {
        ...s.hasMore,
        [channelId]: Boolean(s.hasMore[channelId]) || liveCount >= 50,
      },
    }, channelId));
  }

  function setMlsPendingState(channelId: string, message: string | null) {
    update(s => {
      if ((s.mlsPending[channelId] ?? null) === message) return s;
      return {
        ...s,
        mlsPending: { ...s.mlsPending, [channelId]: message },
      };
    });
  }

  async function ensureChannelMlsSynced(channelId: string): Promise<void> {
    if (!channelId || !isGroupMlsChannel(channelId)) return;
    const existing = mlsSyncInFlight.get(channelId);
    if (existing) return existing;
    const promise = mlsApi
      .syncChannel(channelId)
      .then((status) => {
        if (status.pendingHandshake && !status.ready) {
          setMlsPendingState(
            channelId,
            status.statusMessage ||
              'Şifreli anahtar el sıkışması bekleniyor — sunucu sahibi veya mevcut bir üye çevrimiçi olduğunda kanal otomatik olarak açılacak.'
          );
        } else {
          setMlsPendingState(channelId, null);
        }
      })
      .catch(() => {
        // Offline or transient error — keep previous UI state cleanly.
      })
      .finally(() => {
        mlsSyncInFlight.delete(channelId);
      });
    mlsSyncInFlight.set(channelId, promise);
    return promise;
  }

  function handleBroadcast(payload: Record<string, unknown>) {
    const actual = ((payload?.payload || payload) as Record<string, unknown>) || {};
    if (actual.type !== 'typing') return;
    const channelId = actual.channel_id as string;
    const userId = actual.user_id as string;
    const isTyping = actual.is_typing as boolean;
    let name = (actual.display_name as string) || (actual.username as string) || '';
    if (!channelId || !userId) return;

    // Filter out own typing signal
    try {
      const auth = get(authStore);
      if (auth.identity?.id === userId) return;
    } catch { /* ignored */ }

    if (!name || (name.length === 36 && name.includes('-'))) {
      try {
        const spaces = get(spaceStore);
        const foundDm = spaces.dmChannels.find((d) => d.peerId === userId || d.id === channelId);
        if (foundDm?.name && !foundDm.name.includes('-')) {
          name = foundDm.name;
        }
      } catch { /* ignored */ }
    }
    if (!name) name = 'Kullanıcı';

    const timerKey = `${channelId}:${userId}`;
    const state = get({ subscribe });
    const current = state.typingUsers[channelId] ?? [];
    const without = current.filter((u: TypingUser) => u.userId !== userId);
    const next = isTyping ? [...without, { userId, name }] : without;
    update(s => ({
      ...s,
      typingUsers: { ...s.typingUsers, [channelId]: next },
    }));

    clearTimeout(typingTimers[timerKey]);
    if (isTyping) {
      typingTimers[timerKey] = setTimeout(() => {
        update(s => ({
          ...s,
          typingUsers: {
            ...s.typingUsers,
            [channelId]: (s.typingUsers[channelId] ?? []).filter((u: TypingUser) => u.userId !== userId),
          },
        }));
        delete typingTimers[timerKey];
      }, 4000);
    } else {
      delete typingTimers[timerKey];
    }
  }

  return {
    subscribe,

    /** Wire the Supabase realtime bridge + polling fallback (Tauri only).
     *  `activeChannel` returns the currently open channel (if any). */
    async initRealtime(activeChannel: () => string | null) {
      activeChannelGetter = activeChannel;
      scrubLegacyAttachmentKeysFromStorage();
      if (!('__TAURI_INTERNALS__' in window)) return;
      // Every listener is installed independently: a partial/failed first init
      // (or a socket that connected late) must not permanently leave the
      // delete/update listeners unbound, because those are the only fast path
      // that removes a `/clear`-ed bubble.
      // AppLayout schedules `mlsAllSyncer` on mount; avoid firing a duplicate unconditional syncAll() here.
      if (!realtimeUnlisten) {
        try {
          realtimeUnlisten = await listen<{ channel_id?: string; id?: string }>(
            'veilanon:realtime-message',
            (event) => {
              const channelId = event.payload?.channel_id;
              if (!channelId) return;
              // Realtime INSERT is the only path allowed to notify.
              void this.syncChannel(channelId, { allowNotify: true });
            }
          );
        } catch {
          // Realtime unavailable (browser preview / no backend) — degrade to polling.
        }
      }
      if (!resyncUnlisten) {
        try {
          // The socket reconnected (or a channel was re-joined): nothing emitted
          // while it was down is replayed, so reload current data and drop any
          // sync/load marker left over from the dead connection before re-running
          // the cursor sync.
          resyncUnlisten = await listen<RealtimeResyncPayload>(
            'veilanon:realtime-resync',
            (event) => {
              this.handleRealtimeResync(activeChannel, event.payload?.reason);
            }
          );
        } catch { /* ignored */ }
      }
      if (!messageUpdateUnlisten) {
        try {
          // A row changed that the polling cursor will never re-read (edits,
          // pins, reactions on older messages): Rust already merged it locally,
          // patch the in-memory bubble so it updates without waiting for a poll.
          messageUpdateUnlisten = await listen<RealtimeMessageUpdatePayload>(
            'veilanon:realtime-message-update',
            (event) => {
              const payload = event.payload;
              const row = payload?.message;
              const channelId = payload?.channelId ?? row?.channelId;
              const messageId = row?.id;
              if (!channelId || !messageId || !row) return;
              const applied = this.applyRealtimeMessageRow(channelId, messageId, row);
              // The row landed in the local DB but was not in this list (message
              // older than the loaded page, or an insert we never synced): pull
              // the channel through the cursor sync so it materialises.
              if (!applied) void this.syncChannel(channelId);
            }
          );
        } catch { /* ignored */ }
      }
      if (!messageDeleteUnlisten) {
        try {
          // A message was deleted (or soft-deleted) on another client: hide the
          // bubble immediately instead of waiting for the reconcile window.
          messageDeleteUnlisten = await listen<RealtimeMessageDeletePayload>(
            'veilanon:realtime-message-delete',
            (event) => {
              const { channelId, messageId, deletedAt } = event.payload ?? {};
              if (!channelId || !messageId) return;
              this.applyRealtimeDeleted(
                channelId,
                messageId,
                deletedAt ?? Math.floor(Date.now() / 1000)
              );
              // If the bubble was not loaded yet, the periodic sync (which now
              // always reconciles tombstones) materialises the removal.
            }
          );
        } catch { /* ignored */ }
      }
      if (!broadcastUnlisten) {
        try {
          broadcastUnlisten = await listen<Record<string, unknown>>(
            'veilanon:broadcast',
            (event) => handleBroadcast(event.payload)
          );
        } catch {
          // Broadcasts are ephemeral; skipping them is safe.
        }
      }
      if (!mlsSessionUnlisten) {
        try {
          mlsSessionUnlisten = await listen<{ channelId?: string; ready?: boolean; consumedWelcome?: boolean }>(
            'mls:session-updated',
            (event) => {
              const channelId = event.payload?.channelId;
              if (!channelId) return;
              const wasPending = Boolean(get({ subscribe }).mlsPending[channelId]);
              setMlsPendingState(channelId, null);
              if (wasPending || activeChannel() === channelId) {
                if (wasPending && event.payload?.consumedWelcome) {
                  toastStore.success('Şifreli kanal oturumu hazır.');
                }
                void this.loadMessages(channelId);
              }
            }
          );
        } catch { /* ignored */ }
      }
      if (!mlsPendingUnlisten) {
        try {
          mlsPendingUnlisten = await listen<{ channelId?: string; message?: string }>(
            'mls:handshake-pending',
            (event) => {
              const channelId = event.payload?.channelId;
              if (!channelId) return;
              setMlsPendingState(
                channelId,
                event.payload?.message ||
                  'Şifreli anahtar el sıkışması bekleniyor — sunucu sahibi veya mevcut bir üye çevrimiçi olduğunda kanal otomatik olarak açılacak.'
              );
            }
          );
        } catch { /* ignored */ }
      }
      if (!dmKeyReadyUnlisten) {
        try {
          // The backend just established a DM ratchet session (peer key arrived):
          // pending messages flush on their own, and "locked"/waiting rows here can
          // be retried immediately.
          dmKeyReadyUnlisten = await listen<{ channelId?: string }>(
            'veilanon:dm-key-ready',
            (event) => {
              const channelId = event.payload?.channelId;
              if (!channelId) return;
              const ui = get(uiStore);
              const isActive = ui.activeChannelId === channelId || ui.activeDmId === channelId;
              void this.syncChannel(channelId);
              if (isActive) void this.loadMessages(channelId);
            }
          );
        } catch { /* ignored */ }
      }
      if (!dmPeerKeyChangedUnlisten) {
        try {
          // Visible security alert when a DM peer's device encryption key rotates.
          dmPeerKeyChangedUnlisten = await listen<{
            channelId?: string;
            peerId?: string;
            oldKeyFingerprint?: string;
            newKeyFingerprint?: string;
          }>(
            'veilanon:dm-peer-key-changed',
            (event) => {
              const newFp = event.payload?.newKeyFingerprint;
              const suffix = newFp ? ` (Yeni parmak izi: ${newFp})` : '';
              toastStore.warning(
                `Güvenlik uyarısı: Karşı tarafın cihaz şifreleme anahtarı değişti. Yeni bir cihaz kurulumu değilse bu kişiyi doğrulayın.${suffix}`,
                9000
              );
            }
          );
        } catch { /* ignored */ }
      }
      if (!keyWaitingUnlisten) {
        try {
          keyWaitingUnlisten = await listen<{ channelId?: string; messageId?: string }>(
            'veilanon:message-key-waiting',
            (event) => {
              const { channelId, messageId } = event.payload ?? {};
              if (channelId && messageId) {
                this.patchMessage(channelId, messageId, { status: 'waiting_key' });
              }
            }
          );
        } catch { /* ignored */ }
      }
      if (!messageFailedUnlisten) {
        try {
          messageFailedUnlisten = await listen<{ channelId?: string; messageId?: string; error?: string }>(
            'veilanon:message-failed',
            (event) => {
              const { channelId, messageId, error } = event.payload ?? {};
              if (channelId && messageId) {
                const sendError = error ? shortSendError(error) : null;
                this.patchMessage(channelId, messageId, { status: 'failed', sendError });
              }
            }
          );
        } catch { /* ignored */ }
      }
      if (!messageStatusUnlisten) {
        try {
          // Backend confirmed a send after the UI watchdog already gave up:
          // reconcile the same bubble by id instead of leaving it failed.
          messageStatusUnlisten = await listen<{
            channelId?: string;
            messageId?: string;
            status?: Message['status'];
            content?: string | null;
          }>(
            'veilanon:message-status',
            (event) => {
              const { channelId, messageId, status, content } = event.payload ?? {};
              if (channelId && messageId && status) {
                const existing = get({ subscribe }).byChannel[channelId]?.find((m) => m.id === messageId);
                const patch: Partial<Message> = { status, sendError: null };
                if (typeof content === 'string' && content.length > 0 && !existing?.content) {
                  patch.content = content;
                }
                this.patchMessage(channelId, messageId, patch);
              }
            }
          );
        } catch { /* ignored */ }
      }
      if (!realtimeStatusUnlisten) {
        try {
          realtimeStatusUnlisten = await listen<{ connected?: boolean }>(
            'veilanon:realtime-status',
            (event) => {
              realtimeConnected = Boolean(event.payload?.connected);
            }
          );
        } catch { /* ignored */ }
      }
      if (!messagesSyncedUnlisten) {
        try {
          messagesSyncedUnlisten = await listen<{ channelId?: string; messages?: Message[] }>(
            'veilanon:messages-synced',
            (event) => {
              const cid = event.payload?.channelId;
              const synced = event.payload?.messages;
              if (cid && Array.isArray(synced)) {
                applySyncedRowsToChannel(cid, synced);
              }
            }
          );
        } catch { /* ignored */ }
      }
      if (!unreadUpdatedUnlisten) {
        try {
          unreadUpdatedUnlisten = await listen<{
            channelId?: string;
            unreadCount?: number;
            mentionCount?: number;
            mentioned?: boolean;
            lastMessageId?: string | null;
          }>('veilanon:channel-unread-updated', (event) => {
            const p = event.payload;
            if (!p?.channelId) return;
            spaceStore.applyChannelUnreadSnapshot(
              p.channelId,
              p.unreadCount ?? 0,
              p.mentionCount ?? 0,
              p.mentioned,
              p.lastMessageId
            );
          });
        } catch { /* ignored */ }
      }
      if (!channelRefreshUnlisten) {
        try {
          channelRefreshUnlisten = await listen<{ channel_id?: string }>(
            'veilanon:realtime-channel-refresh',
            (event) => {
              const cid = event.payload?.channel_id;
              if (cid) void this.syncChannel(cid);
            }
          );
        } catch { /* ignored */ }
      }
      if (!pollTimer) {
        pollTimer = setInterval(() => {
          try {
            if (typeof document !== 'undefined' && document.visibilityState === 'hidden' && realtimeConnected) return;
            const now = Date.now();
            const minGap = realtimeConnected ? 30_000 : 5_000;
            if (now - lastPollSyncAt < minGap - 250) return;
            lastPollSyncAt = now;
            const channelId = activeChannel();
            if (channelId) void this.syncChannel(channelId);
          } catch {
            // activeChannel() threw — safe to ignore, next tick retries.
          }
        }, 5000);
      }
      if (!dmSyncTimer) {
        dmSyncTimer = setInterval(() => {
          try {
            if (typeof document !== 'undefined' && document.visibilityState === 'hidden' && realtimeConnected) return;
            const now = Date.now();
            const minGap = realtimeConnected ? 45_000 : 8_000;
            if (now - lastDmSyncAt < minGap - 250) return;
            lastDmSyncAt = now;
            spaceStore.refreshDms();
          } catch {
            // DM refresh failed — next tick retries.
          }
        }, 8000);
      }
    },

    /** Merge remote rows for a channel into the local store.
     *  Coalesced per channel: the 5 s poll, realtime events and loadMessages can
     *  all race into here, and overlapping IPC bursts were a major source of UI
     *  stalls. One in-flight sync per channel is enough. */
    async syncChannel(channelId: string, options: { allowNotify?: boolean } = {}): Promise<void> {
      const allowNotify = options.allowNotify === true;
      const existing = syncInFlight.get(channelId);
      if (existing) {
        if (allowNotify) {
          // A realtime INSERT arrived while a silent sync was in flight; run one
          // follow-up pass that is allowed to notify instead of dropping it.
          return existing.then(async () => { await this.syncChannel(channelId, { allowNotify: true }); });
        }
        return existing;
      }
      const run = this.syncChannelOnce(channelId, allowNotify).finally(() => {
        // Only drop our own marker: a realtime resync may have cleared the map
        // and a newer sync may already own this channel.
        if (syncInFlight.get(channelId) === run) syncInFlight.delete(channelId);
      });
      syncInFlight.set(channelId, run);
      return run;
    },

    async syncChannelOnce(channelId: string, _allowNotify = false) {
      try {
        const fresh = await invoke<Message[]>('sync_messages', { channelId });
        if (!fresh.length) return;
        applySyncedRowsToChannel(channelId, fresh);
      } catch (err) {
        // Sync failed (offline, key not ready, server error). Never silent: the
        // poll retries, but the failure must be visible in devtools/logs.
        console.warn('[messages] sync failed for channel', channelId, err);
      }
    },

    /**
     * Realtime (re)connected — postgres_changes never replays what was missed
     * while the socket was down. Drop stale in-flight sync/load markers (their
     * promises may belong to a dead connection and never settle) and re-run the
     * cursor sync for the active channel plus every channel already rendered.
     * Channel/DM/space lists are re-pulled too, because their events were lost
     * the same way.
     */
    resyncActive(reason = 'manual') {
      this.handleRealtimeResync(activeChannelGetter, reason);
    },

    handleRealtimeResync(activeChannel?: () => string | null, reason?: string) {
      syncInFlight.clear();
      loadInFlight.clear();
      let activeId: string | null = null;
      try {
        activeId = activeChannel?.() ?? null;
      } catch { /* activeChannel() may throw during teardown */ }

      const targetSet = new Set<string>();
      const cachedOthers: string[] = [];
      for (const channelId of Object.keys(get({ subscribe }).byChannel)) {
        if (!channelId || channelId === activeId || targetSet.has(channelId)) continue;
        targetSet.add(channelId);
        cachedOthers.push(channelId);
      }

      const prioritizedRemote: string[] = [];
      const secondaryRemote: string[] = [];
      try {
        const spaces = get(spaceStore);
        for (const dm of spaces.dmChannels) {
          if (!dm?.id || dm.id === activeId || targetSet.has(dm.id)) continue;
          targetSet.add(dm.id);
          prioritizedRemote.push(dm.id);
        }
        for (const list of Object.values(spaces.channelsBySpace)) {
          for (const ch of list) {
            if (!ch?.id || ch.channelType === 'category' || ch.id === activeId || targetSet.has(ch.id)) {
              continue;
            }
            targetSet.add(ch.id);
            if ((ch.unreadCount || 0) > 0 || (ch.mentionCount || 0) > 0 || ch.mentioned) {
              prioritizedRemote.push(ch.id);
            } else {
              secondaryRemote.push(ch.id);
            }
          }
        }
      } catch { /* ignored */ }

      const others = [...cachedOthers, ...prioritizedRemote, ...secondaryRemote].slice(0, 12);

      if (activeId) {
        void this.syncChannel(activeId);
      }
      if (others.length > 0) {
        // Stagger remaining channels with max 2 paced workers to prevent HTTP/IPC burst.
        const queue = [...others];
        const workerCount = Math.min(2, queue.length);
        for (let i = 0; i < workerCount; i++) {
          void (async () => {
            while (queue.length > 0) {
              const cid = queue.shift();
              if (cid) await this.syncChannel(cid);
              if (queue.length > 0) {
                await new Promise((resolve) => setTimeout(resolve, 50));
              }
            }
          })();
        }
      }
      // Membership/list changes (new DM, removed channel, space rename) are
      // not replayed either; refresh them from the backend (all coalesced in spaces.ts).
      try { spaceStore.refreshDms(); } catch { /* ignored */ }
      try { void spaceStore.loadSpaces(); } catch { /* ignored */ }
      try {
        for (const spaceId of Object.keys(get(spaceStore).channelsBySpace)) {
          void spaceStore.loadChannels(spaceId);
        }
      } catch { /* ignored */ }
      // `AppLayout` schedules `mlsAllSyncer` on `veilanon:realtime-status` connect.
      console.info(
        '[messages] realtime resync',
        reason ?? 'connected',
        `(${(activeId ? 1 : 0) + others.length} channel(s))`
      );
    },

    /**
     * Patch one bubble from a realtime row (edit/pin/reaction/attachment).
     * Never drops optimistic rows: rows that are absent stay absent and the
     * caller re-syncs their channel, while unconfirmed local statuses are never
     * overwritten by a server echo. `content: null` means metadata-only (the
     * plaintext in memory is still valid). Returns whether a bubble matched.
     */
    applyRealtimeMessageRow(channelId: string, messageId: string, row: Partial<Message>): boolean {
      let found = false;
      const pendingReactionNotifs: Array<{
        emoji: string;
        reactorName: string;
        reactorAvatarHash: string | null;
        isOwnMessage: boolean;
      }> = [];
      let selfId: string | null = null;
      try {
        selfId = get(authStore).identity?.id ?? null;
      } catch { /* ignored */ }
      update(s => {
        const list = s.byChannel[channelId];
        if (!list || list.length === 0) return s;
        let changed = false;
        const nextList = list.map((m: Message) => {
          if (m.id !== messageId) return m;
          found = true;
          const botRow =
            m.authorIsBot === true ||
            m.isBot === true ||
            row.authorIsBot === true ||
            row.isBot === true;
          const isLocalOnly = !botRow && LOCAL_UNCONFIRMED_STATUSES.has(m.status);
          const contentIncluded = row.content !== null && row.content !== undefined;
          if (Array.isArray(row.reactions)) {
            const isOwnMessage = Boolean(
              m.isOwn || m.senderId === 'self' || (selfId && m.senderId === selfId)
            );
            for (const nextReaction of row.reactions) {
              const prevReaction = m.reactions.find(r => r.emoji === nextReaction.emoji);
              const prevUsers = new Set(prevReaction?.userIds ?? []);
              const newReactors = (nextReaction.userIds ?? []).filter(
                uid => uid && uid !== selfId && uid !== 'self' && !prevUsers.has(uid)
              );
              if (newReactors.length > 0) {
                pendingReactionNotifs.push({
                  emoji: nextReaction.emoji,
                  reactorName: row.senderName || m.senderName || 'Bir kullanıcı',
                  reactorAvatarHash: row.senderAvatarHash ?? m.senderAvatarHash ?? null,
                  isOwnMessage,
                });
              }
            }
          }
          const patched: Message = {
            ...m,
            pinned: typeof row.pinned === 'boolean' ? row.pinned : m.pinned,
            reactions: Array.isArray(row.reactions) ? row.reactions : m.reactions,
            editedAt: row.editedAt ?? m.editedAt,
            deletedAt: row.deletedAt ?? m.deletedAt,
            authorIsBot: botRow,
            senderTotalGameSeconds: row.senderTotalGameSeconds ?? m.senderTotalGameSeconds,
            senderTotalMusicSeconds: row.senderTotalMusicSeconds ?? m.senderTotalMusicSeconds,
            senderShowActivityBadges: row.senderShowActivityBadges ?? m.senderShowActivityBadges,
            senderUniqueGamesCount: row.senderUniqueGamesCount ?? m.senderUniqueGamesCount,
            senderUniqueArtistsCount: row.senderUniqueArtistsCount ?? m.senderUniqueArtistsCount,
          };
          if (contentIncluded && !isLocalOnly) {
            patched.content = row.content ?? null;
          }
          if (Array.isArray(row.attachments)) {
            patched.attachments = row.attachments;
          }
          if (row.embed !== undefined) patched.embed = row.embed;
          if (row.components !== undefined) patched.components = row.components;
          if (botRow) {
            patched.status = 'sent';
          } else if (contentIncluded && m.status === 'locked' && row.status) {
            patched.status = row.status;
          }
          changed = true;
          return patched;
        });
        if (!changed) return s;
        scheduleChannelCacheSave(channelId, nextList);
        return {
          ...s,
          byChannel: { ...s.byChannel, [channelId]: nextList },
        };
      });
      if (pendingReactionNotifs.length > 0) {
        const spState = get(spaceStore);
        let channelName = '';
        let spaceId: string | null = null;
        let spaceName: string | null = null;
        const foundDm = spState.dmChannels.find(d => d.id === channelId);
        if (foundDm) {
          channelName = foundDm.name;
        } else {
          for (const sid of Object.keys(spState.channelsBySpace)) {
            const ch = spState.channelsBySpace[sid]?.find(c => c.id === channelId);
            if (ch) {
              channelName = ch.name;
              spaceId = sid;
              spaceName = spState.spaces.find(sp => sp.id === sid)?.name ?? null;
              break;
            }
          }
        }
        for (const item of pendingReactionNotifs) {
          void toastStore.notifyReaction({
            channelId,
            spaceId,
            spaceName,
            channelName,
            messageId,
            emoji: item.emoji,
            reactorName: item.reactorName,
            reactorAvatarHash: item.reactorAvatarHash,
            isOwnMessage: item.isOwnMessage,
          });
        }
      }
      return found;
    },

    /**
     * Hide a bubble deleted on another client. Kept in the list with
     * `deletedAt` (MessageList filters those) so a stale cache/page cannot
     * resurrect it, matching what `sync_messages` returns for a tombstone.
     */
    applyRealtimeDeleted(channelId: string, messageId: string, deletedAt: number) {
      update(s => {
        const list = s.byChannel[channelId];
        if (!list || list.length === 0) return s;
        let changed = false;
        const nextList = list.map((m: Message) => {
          if (m.id !== messageId || m.deletedAt) return m;
          changed = true;
          return { ...m, deletedAt };
        });
        if (!changed) return s;
        scheduleChannelCacheSave(channelId, nextList);
        return {
          ...s,
          byChannel: { ...s.byChannel, [channelId]: nextList },
        };
      });
    },

    /**
     * Local-only system notice (command delivery feedback). It is never written
     * to the server or the channel cache and disappears after `ttlMs`.
     */
    addLocalNotice(channelId: string, content: string, ttlMs = 6000) {
      const id = `local-notice-${crypto.randomUUID()}`;
      const notice: Message = {
        id,
        channelId,
        senderId: 'system',
        senderName: 'LD Bot',
        senderAvatarHash: null,
        content,
        messageType: 'system',
        status: 'sent',
        replyToId: null,
        pinned: false,
        reactions: [],
        attachments: [],
        editedAt: null,
        createdAt: Date.now() / 1000,
        disappearsAt: null,
        isOwn: false,
      };

      update((s) => {
        const list = s.byChannel[channelId] ?? [];
        return {
          ...s,
          byChannel: {
            ...s.byChannel,
            [channelId]: [...list, notice],
          },
        };
      });

      if (ttlMs > 0) {
        setTimeout(() => {
          update((s) => {
            const list = s.byChannel[channelId];
            if (!list?.some((message) => message.id === id)) return s;
            return {
              ...s,
              byChannel: {
                ...s.byChannel,
                [channelId]: list.filter((message) => message.id !== id),
              },
            };
          });
        }, ttlMs);
      }
    },

    /**
     * Send a message. `existing` lets "Tekrar dene" reuse the same bubble id
     * instead of deleting the row and creating a duplicate.
     */
    async sendMessage(
      channelId: string,
      content: string,
      replyToId?: string,
      attachments: Message['attachments'] = [],
      existing?: Message,
    ) {
      const clearCommand = parseClearCommand(content);
      if (clearCommand) {
        await this.purgeChannel(channelId, clearCommand.count);
        return;
      }

      // Recognized bot commands are dispatched as commands, not chat messages:
      // `/play <query>` must never create a visible raw message bubble.
      if (content.trim().startsWith('/') && (await dispatchSlashCommand(channelId, content))) {
        return;
      }

      // Optimistic update
      let currentUser: {
        id: string;
        displayName: string;
        username: string;
        avatarHash: string | null;
        totalGameSeconds: number;
        totalMusicSeconds: number;
        showActivityBadges: boolean;
        uniqueGamesCount: number;
        uniqueArtistsCount: number;
      } | null = null;
      try {
        const { authStore } = await import('$lib/stores/auth');
        const auth = get(authStore);
        if (auth.identity) {
          currentUser = {
            id: auth.identity.id,
            displayName: auth.identity.displayName,
            username: auth.identity.username,
            avatarHash: auth.identity.avatarHash ?? null,
            totalGameSeconds: auth.identity.totalGameSeconds ?? 0,
            totalMusicSeconds: auth.identity.totalMusicSeconds ?? 0,
            showActivityBadges: auth.identity.showActivityBadges !== false,
            uniqueGamesCount: auth.identity.uniqueGamesCount ?? 0,
            uniqueArtistsCount: auth.identity.uniqueArtistsCount ?? 0,
          };
        }
      } catch { /* ignored */ }

      const tempId = existing?.id ?? crypto.randomUUID();
      const tempMsg: Message = existing
        ? {
            ...existing,
            channelId,
            content,
            attachments,
            replyToId: replyToId ?? null,
            status: 'sending',
            sendError: null,
            isOwn: true,
          }
        : {
            id: tempId,
            localKey: tempId,
            channelId,
            senderId: currentUser?.id ?? 'self',
            senderName: currentUser?.displayName || currentUser?.username || 'Sen',
            senderAvatarHash: currentUser?.avatarHash ?? null,
            senderTotalGameSeconds: currentUser?.totalGameSeconds ?? 0,
            senderTotalMusicSeconds: currentUser?.totalMusicSeconds ?? 0,
            senderShowActivityBadges: currentUser?.showActivityBadges !== false,
            senderUniqueGamesCount: currentUser?.uniqueGamesCount ?? 0,
            senderUniqueArtistsCount: currentUser?.uniqueArtistsCount ?? 0,
            content,
            messageType: 'text',
            status: 'sending',
            replyToId: replyToId ?? null,
            pinned: false,
            reactions: [],
            attachments,
            editedAt: null,
            createdAt: Date.now() / 1000,
            disappearsAt: null,
            isOwn: true,
          };

      update(s => {
        const list = (s.byChannel[channelId] ?? []).filter((m: Message) => m.id !== tempId);
        const nextList = [...list, tempMsg].sort((a, b) => (a.createdAt || 0) - (b.createdAt || 0));
        scheduleChannelCacheSave(channelId, nextList);
        return {
          ...s,
          byChannel: {
            ...s.byChannel,
            [channelId]: nextList,
          },
        };
      });

      try {
        // No pre-send MLS gate: `send_message` performs its own bounded (8 s)
        // MLS sync. Awaiting a serialized, unbounded sync here was what showed
        // a ~60 s spinner before the send even started. A `waiting_key` result
        // is a valid, retryable outcome — the bubble stays.
        //
        // The slow-send hint below is NOT a timeout: the backend's own budget is
        // 20–30 s, so rejecting at 15 s made a healthy send look failed and made
        // MessageInput restore the old draft over text typed in the meantime.
        // The promise keeps running; a real outcome still arrives here or via
        // `veilanon:message-status`.
        const sendPromise = invoke<Message>('send_message', {
          input: { channelId, content, replyToId, attachments, messageId: tempId }
        });
        let slowTimer: ReturnType<typeof setTimeout> | null = setTimeout(() => {
          update(s => {
            const nextList = (s.byChannel[channelId] ?? []).map((m: Message) =>
              m.id === tempId && m.status === 'sending'
                ? { ...m, sendError: 'Sunucu yanıtı gecikiyor — mesaj hâlâ gönderiliyor…' }
                : m
            );
            return {
              ...s,
              byChannel: { ...s.byChannel, [channelId]: nextList },
            };
          });
          toastStore.info('Mesaj gönderimi gecikiyor — sunucu yanıtı bekleniyor…');
        }, SLOW_SEND_HINT_MS);

        let sent: Message;
        try {
          sent = await sendPromise;
        } finally {
          if (slowTimer) {
            clearTimeout(slowTimer);
            slowTimer = null;
          }
        }

        // Replace the optimistic bubble with the confirmed server row. The row
        // id is shared now, so this is a direct id match; keep a fallback append
        // in case a background sync already dropped/re-added the row.
        update(s => {
          const list = s.byChannel[channelId] ?? [];
          let replaced = false;
          let nextList: Message[] = list.map((m: Message) => {
            if (m.id !== tempId && m.id !== sent.id) return m;
            replaced = true;
            return {
              ...m,
              ...sent,
              attachments: (sent.attachments && sent.attachments.length > 0) ? sent.attachments : (m.attachments ?? attachments),
              isOwn: true,
              localKey: m.localKey ?? tempId,
              clientSentAt: Date.now() / 1000,
              sendError: null,
            };
          });
          if (!replaced) {
            nextList = [...nextList, {
              ...sent,
              attachments: (sent.attachments && sent.attachments.length > 0) ? sent.attachments : attachments,
              isOwn: true,
              localKey: tempId,
              clientSentAt: Date.now() / 1000,
              sendError: null,
            }];
          }
          const byId = new Map<string, Message>(nextList.map((m) => [m.id, m]));
          nextList = [...byId.values()].sort((a, b) => (a.createdAt || 0) - (b.createdAt || 0));
          scheduleChannelCacheSave(channelId, nextList);
          return {
            ...s,
            byChannel: {
              ...s.byChannel,
              [channelId]: nextList,
            },
          };
        });

      } catch (err) {
        const errMsg = shortSendError(err);
        const pending = isMlsPendingError(err);
        // Backend timeouts already carry a precise typed reason
        // ("… sunucu yanıt vermedi (zaman aşımı)."); show it verbatim.
        const sendError = pending
          ? 'Şifreli anahtar el sıkışması bekleniyor — mesaj sırada.'
          : errMsg;
        if (pending) {
          setMlsPendingState(channelId, errMsg);
        }
        // NEVER remove the bubble. It becomes `waiting_key` or `failed` in
        // place and keeps the real reason for the retry tooltip. Only the user
        // can delete it.
        update(s => {
          const nextList: Message[] = (s.byChannel[channelId] ?? []).map((m: Message) => {
            if (m.id !== tempId) return m;
            // A late sync already confirmed it — never downgrade a sent bubble.
            if (m.status === 'sent' || m.status === 'delivered' || m.status === 'read') return m;
            return {
              ...m,
              status: pending ? ('waiting_key' as const) : ('failed' as const),
              sendError,
            };
          });
          scheduleChannelCacheSave(channelId, nextList);
          return {
            ...s,
            byChannel: {
              ...s.byChannel,
              [channelId]: nextList,
            },
          };
        });
        if (pending) {
          toastStore.info('Şifreli anahtar el sıkışması bekleniyor — mesaj sırada, hazır olunca otomatik gönderilecek.');
          return;
        }
        throw err;
      }
    },

    /** Retry a failed/waiting send in place. The bubble and its id are kept
     *  (no filtering, no local-row delete): a failed message must stay visible. */
    async retrySend(channelId: string, message: Message) {
      const content = message.content ?? '';
      if (!content.trim() && (!message.attachments || message.attachments.length === 0)) return;
      const replyToId = message.replyToId ?? undefined;
      const attachments = message.attachments ?? [];
      await this.sendMessage(channelId, content, replyToId, attachments, message);
    },

    /** Load a channel page, coalesced per channel+page.
     *
     *  ChatView calls this from both its mount `$effect` and `onMount`, so two
     *  identical IPC loads used to race and merge each other's pages. Callers
     *  that arrive while a load is in flight now await that same load. */
    async loadMessages(channelId: string, beforeId?: string) {
      const key = `${channelId}:${beforeId ?? 'first'}`;
      const existing = loadInFlight.get(key);
      if (existing) return existing;
      const run = this.loadMessagesOnce(channelId, beforeId).finally(() => {
        if (loadInFlight.get(key) === run) loadInFlight.delete(key);
      });
      loadInFlight.set(key, run);
      return run;
    },

    async loadMessagesOnce(channelId: string, beforeId?: string) {
      // Optimistic cache load: if channel is empty in memory, immediately load from local cache
      const curr = get({ subscribe });
      if (!beforeId && (!curr.byChannel[channelId] || curr.byChannel[channelId].length === 0)) {
        const cached = loadChannelCache(channelId);
        if (cached.length > 0) {
          update(s => ({
            ...s,
            byChannel: {
              ...s.byChannel,
              [channelId]: cached,
            },
          }));
        }
      }

      update(s => ({ ...s, loading: { ...s.loading, [channelId]: true } }));
      try {
        if (!beforeId) {
          // Run MLS handshake in background so opening a channel immediately loads
          // encrypted/decrypted local SQLite messages without blocking on network RTT.
          void ensureChannelMlsSynced(channelId);
        }
        const messages = await invoke<Message[]>('load_messages', {
          channelId,
          beforeId,
          limit: 50,
        });

        let currentUserId: string | null = null;
        try {
          currentUserId = get(authStore).identity?.id ?? null;
        } catch { /* ignored */ }

        update(s => {
          const currentList = s.byChannel[channelId] ?? [];
          // Never drop local `sending`/`failed`/`queued`/`waiting_key` bubbles.
          // Older-page loads keep every local row; first page keeps the
          // unconfirmed ones that the server page does not know about yet.
          const finalMessages = mergeMessages(currentList, messages, {
            keepAllLocal: Boolean(beforeId),
            currentUserId,
          });

          if (finalMessages.length > 0) {
            scheduleChannelCacheSave(channelId, finalMessages);
          }

          if (!beforeId) {
            loadedChannels.add(channelId);
          }

          return touchAndEvictChannels({
            ...s,
            byChannel: {
              ...s.byChannel,
              [channelId]: finalMessages,
            },
            hasMore: {
              ...s.hasMore,
              [channelId]: beforeId
                ? messages.length === 50
                : Boolean(s.hasMore[channelId]) ||
                  messages.length === 50 ||
                  finalMessages.filter((m) => !m.deletedAt).length >= 50,
            },
            loading: { ...s.loading, [channelId]: false },
          }, channelId);
        });

        // Await bounded remote sync so ChatView's markRead and `hasMore` see fresh
        // Supabase rows on initial channel open without stalling offline.
        if (!beforeId) {
          await withTimeout(this.syncChannel(channelId), 4000, 'sync_timeout').catch(() => {});
        }
      } catch {
        update(s => ({ ...s, loading: { ...s.loading, [channelId]: false } }));
      }
    },

    appendMessage(channelId: string, message: Message) {
      update(s => {
        const nextList = [...(s.byChannel[channelId] ?? []), message];
        scheduleChannelCacheSave(channelId, nextList);
        return {
          ...s,
          byChannel: {
            ...s.byChannel,
            [channelId]: nextList,
          },
        };
      });
    },

    setTyping(channelId: string, users: Array<TypingUser | string>) {
      const typingList: TypingUser[] = users.map((u) =>
        typeof u === 'string' ? { userId: u, name: u } : u
      );
      update((s) => ({
        ...s,
        typingUsers: { ...s.typingUsers, [channelId]: typingList },
      }));
    },

    /** Permission-gated bulk tombstone used by `/clear [n|all]`. The backend is
     *  the authority; partial clears remove only the returned ids. */
    async purgeChannel(channelId: string, count: number) {
      try {
        const deletedIds = await invoke<string[]>('purge_channel_messages', {
          channelId,
          count: count > 0 ? count : 0,
        });
        const removed = new Set(deletedIds ?? []);
        update(s => {
          const current = s.byChannel[channelId] ?? [];
          const nextList = count === 0
            ? []
            : current.filter((m: Message) => !removed.has(m.id));
          scheduleChannelCacheSave(channelId, nextList);
          return { ...s, byChannel: { ...s.byChannel, [channelId]: nextList } };
        });
        spaceStore.markRead(channelId);
        toastStore.success(
          count > 0
            ? `${removed.size} mesaj temizlendi.`
            : `Kanal temizlendi (${removed.size} mesaj).`
        );
        if (count > 0) void this.syncChannel(channelId);
      } catch (err) {
        toastStore.error(humanizeError(err, 'Kanal temizlenemedi.'));
      }
    },

    async deleteMessage(channelId: string, messageId: string) {
      await invoke('delete_message', { messageId });
      update(s => {
        const nextList = (s.byChannel[channelId] ?? []).filter((m: Message) => m.id !== messageId);
        scheduleChannelCacheSave(channelId, nextList);
        return {
          ...s,
          byChannel: {
            ...s.byChannel,
            [channelId]: nextList,
          },
        };
      });
    },

    async clearChannel(channelId: string) {
      await invoke('clear_channel_messages', { channelId });
      scheduleChannelCacheSave(channelId, []);
      update(s => ({
        ...s,
        byChannel: {
          ...s.byChannel,
          [channelId]: [],
        },
      }));
    },

    /** Local patch after edit/pin — server state already updated via API. */
    patchMessage(channelId: string, messageId: string, patch: Partial<Message>) {
      update(s => {
        const nextList = (s.byChannel[channelId] ?? []).map((m: Message) =>
          m.id === messageId ? { ...m, ...patch } : m
        );
        scheduleChannelCacheSave(channelId, nextList);
        return {
          ...s,
          byChannel: {
            ...s.byChannel,
            [channelId]: nextList,
          },
        };
      });
    },

    /** Local reaction update (server round-trip already done). */
    patchReaction(channelId: string, messageId: string, emoji: string, add: boolean) {
      const myId = get(authStore).identity?.id || 'self';
      update(s => {
        const nextList = (s.byChannel[channelId] ?? []).map((m: Message) => {
          if (m.id !== messageId) return m;
          const reactions = m.reactions.map(r => ({ ...r, userIds: [...r.userIds] }));
          const idx = reactions.findIndex(r => r.emoji === emoji);
          if (add) {
            if (idx >= 0) {
              const r = reactions[idx];
              if (!r.userIds.includes(myId)) r.userIds.push(myId);
              r.count = r.userIds.length;
            } else {
              reactions.push({ emoji, userIds: [myId], count: 1 });
            }
          } else if (idx >= 0) {
            const r = reactions[idx];
            r.userIds = r.userIds.filter((u: string) => u !== myId && u !== 'self');
            r.count = r.userIds.length;
            if (r.userIds.length === 0) reactions.splice(idx, 1);
          }
          return { ...m, reactions };
        });
        scheduleChannelCacheSave(channelId, nextList);
        return {
          ...s,
          byChannel: {
            ...s.byChannel,
            [channelId]: nextList,
          },
        };
      });
    },

    setMlsPending(channelId: string, message: string | null) {
      setMlsPendingState(channelId, message);
    },

    async retryMlsHandshake(channelId: string) {
      await withTimeout(
        ensureChannelMlsSynced(channelId),
        10_000,
        'MLS sync timeout'
      ).catch(() => { /* keep the pending banner; poll retries */ });
      if (!get({ subscribe }).mlsPending[channelId]) {
        await this.loadMessages(channelId);
      }
    },

    getForChannel: (channelId: string) =>
      derived({ subscribe }, s => s.byChannel[channelId] ?? []),

    reset() {
      if (pollTimer) {
        clearInterval(pollTimer);
        pollTimer = null;
      }
      if (dmSyncTimer) {
        clearInterval(dmSyncTimer);
        dmSyncTimer = null;
      }
      // Realtime + broadcast listeners must be released too, otherwise
      // `initRealtime` early-returns on the next login (the old listener remains
      // bound to a dead window/session) and no realtime message ever arrives.
      if (realtimeUnlisten) {
        try { realtimeUnlisten(); } catch { /* ignore */ }
        realtimeUnlisten = null;
      }
      if (broadcastUnlisten) {
        try { broadcastUnlisten(); } catch { /* ignore */ }
        broadcastUnlisten = null;
      }
      for (const unlisten of [resyncUnlisten, messageUpdateUnlisten, messageDeleteUnlisten]) {
        try { unlisten?.(); } catch { /* ignore */ }
      }
      resyncUnlisten = null;
      messageUpdateUnlisten = null;
      messageDeleteUnlisten = null;
      if (mlsSessionUnlisten) {
        try { mlsSessionUnlisten(); } catch { /* ignore */ }
        mlsSessionUnlisten = null;
      }
      if (mlsPendingUnlisten) {
        try { mlsPendingUnlisten(); } catch { /* ignore */ }
        mlsPendingUnlisten = null;
      }
      for (const unlisten of [
        dmKeyReadyUnlisten,
        dmPeerKeyChangedUnlisten,
        keyWaitingUnlisten,
        messageFailedUnlisten,
        messageStatusUnlisten,
        realtimeStatusUnlisten,
        messagesSyncedUnlisten,
        unreadUpdatedUnlisten,
        channelRefreshUnlisten,
      ]) {
        try { unlisten?.(); } catch { /* ignore */ }
      }
      dmKeyReadyUnlisten = null;
      dmPeerKeyChangedUnlisten = null;
      keyWaitingUnlisten = null;
      messageFailedUnlisten = null;
      messageStatusUnlisten = null;
      realtimeStatusUnlisten = null;
      messagesSyncedUnlisten = null;
      unreadUpdatedUnlisten = null;
      channelRefreshUnlisten = null;
      realtimeConnected = false;
      clearPendingCacheSaves();
      // Drop every in-flight marker so a stale promise cannot merge into the
      // next identity's state, and clear pending typing timers.
      for (const key of Object.keys(typingTimers)) {
        clearTimeout(typingTimers[key]);
        delete typingTimers[key];
      }
      syncInFlight.clear();
      loadInFlight.clear();
      mlsSyncInFlight.clear();
      loadedChannels.clear();
      channelLruOrder = [];
      activeChannelGetter = undefined;
      if (typeof window !== 'undefined') {
        try {
          const keysToRemove: string[] = [];
          for (let i = 0; i < localStorage.length; i++) {
            const k = localStorage.key(i);
            if (k && k.startsWith(CACHE_KEY_PREFIX)) {
              keysToRemove.push(k);
            }
          }
          for (const k of keysToRemove) {
            localStorage.removeItem(k);
          }
        } catch { /* ignore */ }
      }
      update(() => ({
        byChannel: {},
        loading: {},
        hasMore: {},
        typingUsers: {},
        mlsPending: {},
      }));
    },
  };
}

export const messageStore = createMessageStore();
