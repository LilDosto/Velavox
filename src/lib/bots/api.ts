/**
 * veilanon — Bot platform REST wrapper.
 *
 * Transport: every call goes through one Tauri IPC command, `bot_api_request`,
 * which forwards to `POST {VEILANON_SUPABASE_URL}/functions/v1/bot-api{path}`
 * with the current user's Bearer JWT — the same server-side path
 * `EdgeClient::invoke_function` already uses for `livekit-token`
 * (`src-tauri/src/network/api.rs`). The JWT and the Supabase URL never reach
 * the webview.
 *
 * Every function rejects with `BotApiError`. When the transport itself is not
 * deployed (`unavailable === true`) or the endpoint returns an error, callers
 * surface a toast/inline message — never a crash.
 */
import { invoke } from '@tauri-apps/api/core';

const EDGE_FUNCTION = 'bot-api';

// ── Errors ──────────────────────────────────────────────────────────────────

export class BotApiError extends Error {
  readonly status: number | null;
  /** True when the IPC command that proxies to the Edge Function is missing. */
  readonly unavailable: boolean;

  constructor(message: string, options: { status?: number | null; unavailable?: boolean } = {}) {
    super(message);
    this.name = 'BotApiError';
    this.status = options.status ?? null;
    this.unavailable = options.unavailable ?? false;
  }
}

/** Human-readable one-liner for toasts. */
export function botErrorMessage(err: unknown): string {
  if (!(err instanceof BotApiError)) return 'Bot işlemi başarısız oldu.';
  if (err.unavailable) return 'Bot servisi kullanılamıyor.';
  if (err.status === 403 || /permission denied|not_server_admin|not_a_member/i.test(err.message)) {
    return 'Bu işlem için yetkin yok.';
  }
  if (err.status === 404) return 'Bot bulunamadı.';
  if (err.status === 401 || /not authenticated/i.test(err.message)) return 'Oturum doğrulanamadı.';
  if (err.status === 429 || /rate limit/i.test(err.message)) return 'Çok fazla istek — biraz bekle.';
  return 'Bot işlemi başarısız oldu.';
}

// ── Permission bitmask ──────────────────────────────────────────────────────

/**
 * Wire bitmask, mirroring `BOT_PERMISSIONS` in
 * `supabase/functions/bot-api/index.ts` and the SQL comment in
 * `20260901000000_bots_platform.sql`. Order is the order every panel renders.
 */
export const BOT_PERMISSIONS = [
  { key: 'READ_MESSAGES', bit: 1 << 0, label: 'Mesajları Oku' },
  { key: 'SEND_MESSAGES', bit: 1 << 1, label: 'Mesaj Gönder' },
  { key: 'MANAGE_MESSAGES', bit: 1 << 2, label: 'Mesajları Yönet/Sil' },
  { key: 'USE_SLASH_COMMANDS', bit: 1 << 9, label: 'Slash Komutları' },
  { key: 'KICK_MEMBERS', bit: 1 << 3, label: 'Üye At' },
  { key: 'BAN_MEMBERS', bit: 1 << 4, label: 'Üye Yasakla' },
  { key: 'TIMEOUT_MEMBERS', bit: 1 << 5, label: 'Süreli Sustur' },
  { key: 'MANAGE_ROLES', bit: 1 << 6, label: 'Rolleri Yönet' },
  { key: 'CONNECT_VOICE', bit: 1 << 7, label: 'Ses Kanalına Bağlan' },
  { key: 'SPEAK_VOICE', bit: 1 << 8, label: 'Ses Kanalında Konuş/Çal' },
] as const;

/** Every bit at once (1023) — the largest mask the edge function accepts. */
export const ALL_BOT_PERMISSIONS = 1023;

export type BotPermissionKey = (typeof BOT_PERMISSIONS)[number]['key'];

export const PERMISSION_BITS: Record<BotPermissionKey, number> = BOT_PERMISSIONS.reduce(
  (acc, p) => ({ ...acc, [p.key]: p.bit }),
  {} as Record<BotPermissionKey, number>,
);

/** Accepts bit keys (`['SEND_MESSAGES']`) or an already-built mask. */
export function permissionsToMask(permissions: readonly BotPermissionKey[] | number): number {
  if (typeof permissions === 'number') return permissions >>> 0;
  return permissions.reduce((mask, key) => mask | (PERMISSION_BITS[key] ?? 0), 0) >>> 0;
}

export function maskToPermissions(mask: number | null | undefined): BotPermissionKey[] {
  const value = typeof mask === 'number' ? mask : 0;
  return BOT_PERMISSIONS.filter((p) => (value & p.bit) !== 0).map((p) => p.key);
}

export function permissionLabels(mask: number | null | undefined): string[] {
  const value = typeof mask === 'number' ? mask : 0;
  return BOT_PERMISSIONS.filter((p) => (value & p.bit) !== 0).map((p) => p.label);
}

// ── Domain types ────────────────────────────────────────────────────────────

export interface MyBot {
  id: string;
  username: string;
  displayName: string;
  description: string | null;
  createdAt: string | null;
  /** Absolute URL or data URL rendered by `Avatar.svelte`; null = initials. */
  avatarHash: string | null;
  /** Absolute URL or data URL rendered by `BannerImage.svelte`; null = no banner. */
  bannerHash: string | null;
  /** Last time one of this bot's tokens authenticated; null = never connected. */
  lastUsedAt: string | null;
  /** Where `GET /bots/mine` reports this bot installed (with its bitmask). */
  servers?: Array<{ serverId: string; permissions: number }>;
}

/** Body for `PATCH /bots/:botId/profile` — omitted fields stay untouched. */
export interface BotProfilePatch {
  displayName?: string;
  description?: string;
  avatarUrl?: string | null;
  bannerUrl?: string | null;
}

/** A bot installed on one server. `permissions` is null when unknown. */
export interface InstalledBot {
  id: string;
  name: string;
  description: string | null;
  permissions: number | null;
  /** Known from an invite made in this session (the server has no list endpoint). */
  isLocal: boolean;
  /** Last authenticated API call; null when unknown or the bot never connected. */
  lastUsedAt?: string | null;
}

export interface BotCommandOption {
  name: string;
  description?: string;
  required?: boolean;
  /** Declared wire type (`integer`, `string`, `user`, …) when the bot sends one. */
  type?: string;
}

export interface BotCommand {
  id: string;
  botUserId: string;
  botName: string;
  name: string;
  description: string;
  optionsHint: string;
  /** Declared options, in order — used to turn `/clear 20` into `{ adet: 20 }`. */
  options: BotCommandOption[];
}

export interface BotEmbedField {
  name: string;
  value: string;
  inline: boolean;
}

export interface BotEmbed {
  title: string | null;
  description: string | null;
  color: string;
  authorName: string | null;
  authorIcon: string | null;
  authorUrl: string | null;
  thumbnail: string | null;
  image: string | null;
  fields: BotEmbedField[];
  footer: string | null;
}

export interface BotButton {
  customId: string;
  label: string;
  style: 'primary' | 'secondary' | 'danger';
  disabled: boolean;
}

export interface BotActionRow {
  buttons: BotButton[];
}

// ── Transport ───────────────────────────────────────────────────────────────

type HttpMethod = 'GET' | 'POST' | 'PATCH' | 'DELETE';

async function request<T>(method: HttpMethod, path: string, body?: unknown): Promise<T> {
  try {
    return await invoke<T>('bot_api_request', {
      functionName: EDGE_FUNCTION,
      method,
      path,
      body: body ?? null,
    });
  } catch (err) {
    const raw = String(err instanceof Error ? err.message : err).replace(/^Error:\s*/, '');
    const status = raw.match(/\b(?:HTTP\s*)?([45]\d\d)\b/);
    const unavailable = /not found|not registered|bulunamad[ıi]|bilinmeyen komut/i.test(raw);
    throw new BotApiError(raw || 'Bot isteği başarısız.', {
      status: status ? Number(status[1]) : null,
      unavailable,
    });
  }
}

function text(value: unknown): string {
  return typeof value === 'string' ? value : '';
}

function nullableText(value: unknown): string | null {
  const out = text(value).trim();
  return out ? out : null;
}

function listFrom(value: unknown, key: string): unknown[] {
  if (Array.isArray(value)) return value;
  if (value && typeof value === 'object') {
    const inner = (value as Record<string, unknown>)[key];
    if (Array.isArray(inner)) return inner;
  }
  return [];
}

function record(value: unknown): Record<string, unknown> {
  return value && typeof value === 'object' ? (value as Record<string, unknown>) : {};
}

function nullableImage(value: unknown): string | null {
  const out = text(value).trim();
  return out ? out : null;
}

export function normalizeMyBot(raw: unknown): MyBot {
  const bot = record(raw);
  const servers = Array.isArray(bot.servers)
    ? bot.servers
        .map((entry) => {
          const install = record(entry);
          return {
            serverId: text(install.server_id ?? install.serverId),
            permissions: typeof install.permissions === 'number' ? install.permissions >>> 0 : 0,
          };
        })
        .filter((install) => install.serverId)
    : [];
  return {
    id: text(bot.id),
    username: text(bot.username),
    displayName: text(bot.displayName ?? bot.display_name) || text(bot.username),
    description: nullableText(bot.description ?? bot.botDescription ?? bot.bot_description),
    createdAt: nullableText(bot.createdAt ?? bot.created_at),
    avatarHash: nullableImage(bot.avatarHash ?? bot.avatar_hash),
    bannerHash: nullableImage(bot.bannerHash ?? bot.banner_hash),
    lastUsedAt: nullableText(bot.lastUsedAt ?? bot.last_used_at),
    servers,
  };
}

// ── Endpoints ───────────────────────────────────────────────────────────────

export async function createBot(input: { name: string; description: string }): Promise<{ bot: MyBot; token: string }> {
  const raw = await request<{ bot?: unknown; token?: unknown }>('POST', '/bots', {
    name: input.name.trim(),
    description: input.description.trim(),
  });
  return {
    bot: normalizeMyBot(raw?.bot ?? raw),
    token: text(raw?.token),
  };
}

export async function listMyBots(): Promise<MyBot[]> {
  const raw = await request<unknown>('GET', '/bots/mine');
  return listFrom(raw, 'bots').map(normalizeMyBot).filter((bot) => bot.id);
}

/**
 * Owner-only: writes the bot's public profile (display name, description,
 * avatar/banner URL). Omitted fields are left untouched; `avatarUrl` /
 * `bannerUrl` accept an absolute http(s) or `data:image/...` URL, or `null`
 * to clear. Resolves with the updated bot so callers can patch their list
 * state without re-fetching.
 */
export async function updateBotProfile(botId: string, patch: BotProfilePatch): Promise<MyBot> {
  if (!botId) throw new BotApiError('Bot kimliği eksik.', { status: 400 });

  const body: Record<string, unknown> = {};
  if (patch.displayName !== undefined) body.displayName = patch.displayName;
  if (patch.description !== undefined) body.description = patch.description;
  if (patch.avatarUrl !== undefined) body.avatarUrl = patch.avatarUrl;
  if (patch.bannerUrl !== undefined) body.bannerUrl = patch.bannerUrl;

  const raw = await request<{ bot?: unknown }>(
    'PATCH',
    `/bots/${encodeURIComponent(botId)}/profile`,
    body,
  );
  const bot = normalizeMyBot(raw?.bot ?? raw);

  // Keep this session's install cache in sync so a member list opened from the
  // settings panel already shows the new name/description.
  for (const perServer of BOT_LOCAL_INSTALLS.values()) {
    const known = perServer.get(botId);
    if (!known) continue;
    known.name = bot.displayName || bot.username || known.name;
    known.description = bot.description;
  }

  return bot;
}

export async function resetBotToken(botId: string): Promise<{ token: string }> {
  const raw = await request<{ token?: unknown }>('POST', `/bots/${encodeURIComponent(botId)}/reset-token`);
  return { token: text(raw?.token) };
}

export async function inviteBot(
  serverId: string,
  botId: string,
  permissions: number,
  info: { name?: string; description?: string | null } = {},
): Promise<void> {
  await request<unknown>('POST', `/servers/${encodeURIComponent(serverId)}/bots/invite`, {
    botId,
    permissions: permissions >>> 0,
  });
  localInstall(serverId, botId, permissions, info);
}

export async function removeBot(serverId: string, botId: string): Promise<void> {
  await request<unknown>('DELETE', `/servers/${encodeURIComponent(serverId)}/bots/${encodeURIComponent(botId)}`);
  BOT_LOCAL_INSTALLS.get(serverId)?.delete(botId);
}

/** Owner-only: destroys the bot, its tokens, installs and commands (204). */
export async function deleteBot(botId: string): Promise<void> {
  await request<unknown>('DELETE', `/bots/${encodeURIComponent(botId)}`);
  for (const perServer of BOT_LOCAL_INSTALLS.values()) perServer.delete(botId);
}

/**
 * Rewrites an existing install's bitmask. Unlike `inviteBot` this never creates
 * a row, so an unknown bot id fails with 404 instead of installing it.
 */
export async function updateBotPermissions(
  serverId: string,
  botId: string,
  mask: number,
): Promise<{ serverId: string; botId: string; permissions: number }> {
  const raw = await request<{ server_bot?: unknown }>(
    'PATCH',
    `/servers/${encodeURIComponent(serverId)}/bots/${encodeURIComponent(botId)}/permissions`,
    { permissions: mask >>> 0 },
  );
  const install = record(raw?.server_bot);
  const permissions = typeof install.permissions === 'number' ? install.permissions >>> 0 : mask >>> 0;
  const known = BOT_LOCAL_INSTALLS.get(serverId)?.get(botId);
  if (known) known.permissions = permissions;
  return { serverId, botId, permissions };
}

/**
 * Installed bots for a server. The contract has no list endpoint, so this is
 * derived from `GET /bots/mine` installs plus registered commands, and never
 * throws: an unreachable bot service reads as "no bots" for the caller.
 */
export function listInstalledBots(serverId: string): Promise<InstalledBot[]> {
  return listServerBots(serverId).catch(() => []);
}

// ── Session-local installed-bot cache ───────────────────────────────────────
// The contract has no "list server bots" endpoint; commands only carry the bot
// id/name, so a bot invited before it registers any command would vanish.
// Invite responses are remembered per server for this session.

const BOT_LOCAL_INSTALLS = new Map<string, Map<string, InstalledBot>>();

function localInstall(
  serverId: string,
  botId: string,
  permissions: number,
  info: { name?: string; description?: string | null } = {},
): void {
  const perServer = BOT_LOCAL_INSTALLS.get(serverId) ?? new Map<string, InstalledBot>();
  const previous = perServer.get(botId);
  perServer.set(botId, {
    id: botId,
    name: info.name || previous?.name || 'Bot',
    description: info.description ?? previous?.description ?? null,
    permissions,
    isLocal: true,
  });
  BOT_LOCAL_INSTALLS.set(serverId, perServer);
}

/**
 * Installed bots, derived from the server's registered commands and merged with
 * this session's invite responses. Throws only when nothing local exists and the
 * commands endpoint fails, so callers can show a single inline error.
 */
export async function listServerBots(serverId: string): Promise<InstalledBot[]> {
  const merged = new Map<string, InstalledBot>(BOT_LOCAL_INSTALLS.get(serverId) ?? []);
  let reachedAnyEndpoint = false;

  // `GET /bots/mine` reports the servers (and bitmasks) of the bots the caller
  // owns — the only authoritative source for installations/permissions.
  try {
    for (const bot of await listMyBots()) {
      const install = bot.servers?.find((entry) => entry.serverId === serverId);
      if (!install) continue;
      merged.set(bot.id, {
        id: bot.id,
        name: bot.displayName || bot.username || 'Bot',
        description: bot.description,
        permissions: install.permissions,
        isLocal: false,
        lastUsedAt: bot.lastUsedAt,
      });
    }
    reachedAnyEndpoint = true;
  } catch {
    // Commands and the session cache can still describe this server.
  }

  try {
    for (const command of await listCommands(serverId, { force: true })) {
      if (!command.botUserId) continue;
      const existing = merged.get(command.botUserId);
      if (existing) {
        // The command knows the display name; keep the known permissions.
        if (existing.name === 'Bot' && command.botName) {
          merged.set(existing.id, { ...existing, name: command.botName });
        }
        continue;
      }
      merged.set(command.botUserId, {
        id: command.botUserId,
        name: command.botName || 'Bot',
        description: null,
        permissions: null,
        isLocal: false,
      });
    }
    reachedAnyEndpoint = true;
  } catch (err) {
    if (!reachedAnyEndpoint && merged.size === 0) throw err;
  }

  return [...merged.values()];
}

// ── Commands (cached per server for the session) ────────────────────────────

const commandCache = new Map<string, Promise<BotCommand[]>>();

/**
 * Option type from the wire. Bots send either a name (`integer`) or a numeric
 * code (Discord-style `4` = integer); both map to the same name so argument
 * coercion works with either sender.
 */
function normalizeOptionType(value: unknown): string | undefined {
  if (typeof value === 'number') {
    switch (value) {
      case 3: return 'string';
      case 4: return 'integer';
      case 5: return 'boolean';
      case 6: return 'user';
      case 7: return 'channel';
      case 8: return 'role';
      case 10: return 'number';
      default: return undefined;
    }
  }
  const out = text(value).trim().toLowerCase();
  return out || undefined;
}

export function parseCommandOptions(optionsJson: unknown): BotCommandOption[] {
  let value: unknown = optionsJson;
  if (typeof optionsJson === 'string') {
    try {
      value = JSON.parse(optionsJson);
    } catch {
      return [];
    }
  }
  return listFrom(value, 'options')
    .map((entry) => {
      const option = record(entry);
      return {
        name: text(option.name),
        description: nullableText(option.description) ?? undefined,
        required: option.required === true,
        type: normalizeOptionType(option.type),
      };
    })
    .filter((option) => option.name);
}

function optionsHint(options: BotCommandOption[]): string {
  return options
    .map((option) => (option.required ? `<${option.name}>` : `[${option.name}]`))
    .join(' ');
}

export function normalizeCommand(raw: unknown): BotCommand | null {
  const command = record(raw);
  const name = text(command.name).replace(/^\//, '');
  if (!name) return null;
  const options = parseCommandOptions(command.optionsJson ?? command.options_json);
  return {
    id: text(command.id) || `${text(command.botUserId ?? command.bot_user_id)}:${name}`,
    botUserId: text(command.botUserId ?? command.bot_user_id),
    botName: text(command.botName ?? command.bot_name) || 'Bot',
    name,
    description: text(command.description),
    optionsHint: optionsHint(options),
    options,
  };
}

export function listCommands(serverId: string, options: { force?: boolean } = {}): Promise<BotCommand[]> {
  if (!serverId) return Promise.resolve([]);
  const cached = commandCache.get(serverId);
  if (cached && !options.force) return cached;
  const promise = request<unknown>('GET', `/servers/${encodeURIComponent(serverId)}/commands`)
    .then((raw) => listFrom(raw, 'commands').map(normalizeCommand).filter((c): c is BotCommand => c !== null))
    .catch((err) => {
      // Don't cache a failed fetch — reopening the menu retries.
      commandCache.delete(serverId);
      throw err;
    });
  commandCache.set(serverId, promise);
  return promise;
}

// ── Slash command dispatch ──────────────────────────────────────────────────
//
// Server channels are MLS/E2EE: the server (and therefore the bot) can never
// read the message the user typed. The client still sends `/clear 20` as a
// normal message, then calls `POST /bot-command` with the parsed command so the
// edge function can fan it out as a `SLASH_COMMAND` bot event. Both halves are
// independent — a bot failure must never fail or delay the send.

export interface SlashCommandCall {
  /** Lower-case command name, without the leading `/`. */
  command: string;
  /** Named options from the registered schema (`adet: 20`), else `{ input }`. */
  args: Record<string, unknown>;
  /** Everything after the command name, unparsed. */
  rest: string;
}

/**
 * Parse a chat message as a slash command.
 *
 * Returns null for normal messages. When a command list is available and the
 * name is not registered, this is a plain message that happens to start with
 * `/`, so it returns null. With an empty list (bot service unreachable or no
 * bots installed) any `/word` is accepted and the server decides.
 */
export function parseSlashCommand(
  content: string,
  commands: readonly BotCommand[] = [],
): SlashCommandCall | null {
  const trimmed = content.trim();
  const match = /^\/([a-z0-9][a-z0-9_-]{0,31})(?:\s+([\s\S]*))?$/i.exec(trimmed);
  if (!match) return null;

  const command = match[1].toLowerCase();
  const rest = (match[2] ?? '').trim();

  if (commands.length === 0) {
    return { command, args: rest ? { input: rest } : {}, rest };
  }

  const registered = commands.find((entry) => entry.name.toLowerCase() === command);
  if (!registered) return null;

  const tokens = rest ? rest.split(/\s+/) : [];
  const args: Record<string, unknown> = {};
  let cursor = 0;

  registered.options.forEach((option, index) => {
    const isLast = index === registered.options.length - 1;
    const type = (option.type ?? '').toUpperCase();
    const isString = type === 'STRING' || type === 'TEXT' || type === '';

    // Free-text commands such as `/play never gonna give you up` must receive
    // the whole remainder in `sorgu`, not just the first word.
    if (isLast && isString) {
      const value = tokens.slice(cursor).join(' ');
      if (value) args[option.name] = value;
      cursor = tokens.length;
      return;
    }

    const token = tokens[cursor];
    if (token === undefined) return;
    cursor += 1;
    const numeric = type === 'INTEGER' || type === 'NUMBER';
    args[option.name] = numeric && Number.isFinite(Number(token)) ? Number(token) : token;
  });

  const freeText = tokens.slice(cursor).join(' ');
  if (freeText) args.input = freeText;
  else if (registered.options.length === 0 && rest) args.input = rest;

  return { command, args, rest };
}

export interface BotCommandDelivery {
  /** Installed bots that received a `SLASH_COMMAND` event (0 when unknown). */
  delivered: number;
}

/**
 * `POST /bot-command` — tell the edge function that `command` was typed in
 * `channelId`. JWT-authenticated (no Bot token); the server re-checks membership
 * and, for destructive commands like `clear`, admin/`manage_messages`.
 */
export async function dispatchBotCommand(input: {
  serverId: string;
  channelId: string;
  command: string;
  args?: Record<string, unknown> | readonly unknown[];
  messageId?: string | null;
}): Promise<BotCommandDelivery> {
  const command = input.command.trim().replace(/^\//, '').toLowerCase();
  if (!input.serverId || !input.channelId || !command) {
    throw new BotApiError('Bot komutu eksik.', { status: 400 });
  }
  const raw = await request<{ delivered?: unknown }>('POST', '/bot-command', {
    serverId: input.serverId,
    channelId: input.channelId,
    command,
    args: input.args ?? {},
    messageId: input.messageId ?? null,
  });
  return { delivered: typeof raw?.delivered === 'number' ? raw.delivered : 0 };
}

// ── Message interactions ────────────────────────────────────────────────────

export async function clickInteraction(input: {
  messageId: string;
  channelId: string;
  customId: string;
}): Promise<{ id: string }> {
  const raw = await request<{ id?: unknown }>('POST', '/interactions', {
    messageId: input.messageId,
    channelId: input.channelId,
    customId: input.customId,
  });
  return { id: text(raw?.id) };
}

// ── Message payload normalizers ─────────────────────────────────────────────

function safeHttpUrl(value: unknown): string | null {
  const raw = nullableText(value);
  if (!raw) return null;
  try {
    const parsed = new URL(raw);
    if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') return null;
    return parsed.toString();
  } catch {
    return null;
  }
}

/** `undefined`/garbage → null, so `MessageItem` can guard on one value. */
export function asEmbed(value: unknown): BotEmbed | null {
  const embed = record(value);
  if (!value || typeof value !== 'object' || Object.keys(embed).length === 0) return null;

  const fields = listFrom(embed.fields, 'fields')
    .map((entry) => {
      const field = record(entry);
      return {
        name: text(field.name),
        value: text(field.value),
        inline: field.inline === true,
      };
    })
    .filter((field) => field.name || field.value);

  const author = record(embed.author);
  const authorName =
    typeof embed.author === 'string'
      ? nullableText(embed.author)
      : nullableText(author.name);
  const authorIcon = safeHttpUrl(author.icon_url ?? author.iconUrl ?? author.iconURL);
  const authorUrl = safeHttpUrl(author.url);

  return {
    title: nullableText(embed.title),
    description: nullableText(embed.description),
    color: embedColor(embed.color),
    authorName,
    authorIcon,
    authorUrl,
    thumbnail: safeHttpUrl(embed.thumbnail),
    image: safeHttpUrl(embed.image),
    fields,
    footer: nullableText(embed.footer),
  };
}

function embedColor(value: unknown): string {
  if (typeof value === 'number' && Number.isFinite(value)) {
    return `#${(value & 0xffffff).toString(16).padStart(6, '0')}`;
  }
  if (typeof value === 'string') {
    const trimmed = value.trim();
    if (/^#[0-9a-f]{3,8}$/i.test(trimmed)) return trimmed;
    if (/^[0-9a-f]{6}$/i.test(trimmed)) return `#${trimmed}`;
  }
  return '#10B981';
}

export function asActionRows(value: unknown): BotActionRow[] {
  if (!Array.isArray(value)) return [];
  const rows: BotActionRow[] = [];
  for (const rawRow of value) {
    const row = record(rawRow);
    const buttons = (Array.isArray(row.buttons) ? row.buttons : [])
      .map((entry) => {
        const button = record(entry);
        const label = text(button.label);
        // `custom_id` is the wire name; `customId` tolerates camelCase senders.
        const customId = text(button.custom_id ?? button.customId);
        if (!label || !customId) return null;
        const style = button.style;
        const buttonStyle: BotButton['style'] =
          style === 'primary' || style === 'danger' ? style : 'secondary';
        return { customId, label, style: buttonStyle, disabled: button.disabled === true };
      })
      .filter((button): button is BotButton => button !== null);
    if (buttons.length > 0) rows.push({ buttons });
  }
  return rows;
}
