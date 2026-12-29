/**
 * Pure, DOM-free helpers for native Rust companion screen-share publishers
 * (`screen:<userId>`).
 *
 * The companion publisher connects directly from Rust (`livekit` 0.15.0) using
 * an identity of `screen:<ownerUserId>` and metadata `{ kind: "screen_publisher",
 * owner_user_id: "<ownerUserId>" }`. It carries only `screen_share` and
 * `screen_share_audio` tracks and must never appear as a separate participant,
 * play join/leave SFX, trigger speaking rings, or be subscribed to by its owner.
 */

export const SCREEN_PUBLISHER_PREFIX = 'screen:';

function parseMetaObject(metadata: string | null | undefined): Record<string, unknown> | null {
  if (!metadata || typeof metadata !== 'string') return null;
  try {
    const parsed = JSON.parse(metadata);
    return parsed && typeof parsed === 'object' && !Array.isArray(parsed)
      ? (parsed as Record<string, unknown>)
      : null;
  } catch {
    return null;
  }
}

export function isScreenPublisherIdentity(identity: string | null | undefined): boolean {
  return Boolean(identity && identity.startsWith(SCREEN_PUBLISHER_PREFIX));
}

export function screenPublisherOwnerId(
  identity: string | null | undefined,
  metadata?: string | null,
): string | null {
  if (identity && identity.startsWith(SCREEN_PUBLISHER_PREFIX)) {
    const owner = identity.slice(SCREEN_PUBLISHER_PREFIX.length);
    return owner.length > 0 ? owner : null;
  }
  const meta = parseMetaObject(metadata);
  if (meta && meta.kind === 'screen_publisher' && typeof meta.owner_user_id === 'string') {
    const owner = meta.owner_user_id.trim();
    return owner.length > 0 ? owner : null;
  }
  return null;
}

export function isOwnScreenPublisher(
  identity: string | null | undefined,
  ownIdentity: string | null | undefined,
  metadata?: string | null,
): boolean {
  if (!ownIdentity) return false;
  const owner = screenPublisherOwnerId(identity, metadata);
  return owner !== null && owner === ownIdentity;
}

export function normalizeVoiceParticipantId(
  identityOrSid: string | null | undefined,
  metadata?: string | null,
): string {
  const owner = screenPublisherOwnerId(identityOrSid, metadata);
  if (owner) return owner;
  return (identityOrSid ?? '').replace(/^bot-/, '');
}

export function resolveScreenPublisherDisplayName(
  sharer: { identity?: string; name?: string; metadata?: string | null },
  humanParticipants: Array<{ identity?: string; userId?: string; name?: string }>,
): string {
  const ownerId = screenPublisherOwnerId(sharer.identity, sharer.metadata);
  if (ownerId) {
    const owner = humanParticipants.find(
      (p) => p.identity === ownerId || p.userId === ownerId,
    );
    if (owner?.name && owner.name.trim().length > 0) {
      return owner.name;
    }
  }
  if (sharer.name && sharer.name.trim().length > 0) {
    return sharer.name.replace(/\s*\(Screen\)\s*$/i, '').trim() || sharer.name;
  }
  return ownerId ?? sharer.identity ?? 'Kullanıcı';
}
