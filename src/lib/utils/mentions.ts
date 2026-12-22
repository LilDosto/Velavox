/** Mention parsing shared by the composer, message rows and notifications. */
export interface MentionInfo {
  users: string[];
  everyone: boolean;
  here: boolean;
}

const MENTION_RE = /(^|[\s(])@([A-Za-z0-9_.-]{1,64})/g;

export function parseMentions(text: string): MentionInfo {
  const out: MentionInfo = { users: [], everyone: false, here: false };
  if (!text) return out;
  for (const match of text.matchAll(MENTION_RE)) {
    const name = match[2];
    if (!name) continue;
    const lower = name.toLowerCase();
    if (lower === 'everyone') out.everyone = true;
    else if (lower === 'here') out.here = true;
    else out.users.push(lower);
  }
  return out;
}

export function mentionsUser(text: string, username: string | null | undefined): boolean {
  if (!username) return false;
  const target = username.toLowerCase();
  return parseMentions(text).users.includes(target);
}

export interface MentionContext {
  username: string | null | undefined;
  online: boolean;
  canMentionEveryone: boolean;
  replyToOwnMessage?: boolean;
}

export function isMentionForMe(text: string, ctx: MentionContext): boolean {
  if (ctx.replyToOwnMessage) return true;
  const info = parseMentions(text);
  if (ctx.username && info.users.includes(ctx.username.toLowerCase())) return true;
  if (info.everyone && ctx.canMentionEveryone) return true;
  if (info.here && ctx.canMentionEveryone && ctx.online) return true;
  return false;
}
