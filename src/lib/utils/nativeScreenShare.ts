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
export const PRIMARY_SCREEN_TRACK_NAME = 'screen';
export const LOW_SCREEN_TRACK_NAME = 'screen-low';
export type LowLayerProfile = '720p30' | '480p30';

export interface SecondaryLayerTarget {
  enabled: boolean;
  maxHeight: 480 | 720 | null;
  fps: 30 | null;
}

export function isLiveScreenVideoPublication(
  pub:
    | {
        source?: string;
        kind?: string;
        isMuted?: boolean;
        track?: {
          kind?: string;
          mediaStreamTrack?: { readyState?: string } | null;
        } | null;
      }
    | null
    | undefined,
): boolean {
  if (!pub || pub.isMuted) return false;
  if (pub.source !== 'screen_share') return false;
  if (pub.kind !== undefined && pub.kind !== 'video') return false;
  if (pub.track) {
    if (pub.track.kind !== undefined && pub.track.kind !== 'video') return false;
    if (pub.track.mediaStreamTrack && pub.track.mediaStreamTrack.readyState === 'ended') {
      return false;
    }
  }
  return true;
}

export function isLowScreenTrackPublication(
  pub: { trackName?: string; name?: string } | null | undefined,
): boolean {
  if (!pub) return false;
  return pub.trackName === LOW_SCREEN_TRACK_NAME || pub.name === LOW_SCREEN_TRACK_NAME;
}

export function findScreenSharePublications<
  T extends { source?: string; trackName?: string; name?: string },
>(participant: {
  videoTrackPublications?: { values(): Iterable<T> };
  getTrackPublication?: (source: never) => T | undefined;
} | null | undefined): { primary: T | undefined; low: T | undefined } {
  if (!participant) return { primary: undefined, low: undefined };
  let primary: T | undefined;
  let low: T | undefined;
  if (participant.videoTrackPublications) {
    for (const pub of participant.videoTrackPublications.values()) {
      if (pub.source !== 'screen_share') continue;
      if (isLowScreenTrackPublication(pub)) {
        low = pub;
      } else {
        primary ??= pub;
      }
    }
  }
  if (!primary && typeof participant.getTrackPublication === 'function') {
    const fallback = participant.getTrackPublication('screen_share' as never);
    if (fallback && !isLowScreenTrackPublication(fallback)) {
      primary = fallback;
    } else if (fallback && !low) {
      low = fallback;
    }
  }
  return { primary, low };
}

/**
 * Sender-side registry tracking which viewers currently request the on-demand
 * secondary spatial layer (`screen-low`). Always selects the lowest requested
 * profile (`480p30` beats `720p30`) and expires stale entries after `ttlMs`.
 */
export class SecondaryLayerRequesterRegistry {
  private readonly entries = new Map<string, { profile: LowLayerProfile; updatedAt: number }>();

  upsert(viewerId: string, profile: LowLayerProfile, nowMs: number): void {
    if (!viewerId) return;
    this.entries.set(viewerId, { profile, updatedAt: nowMs });
  }

  remove(viewerId: string): boolean {
    return this.entries.delete(viewerId);
  }

  prune(nowMs: number, ttlMs = 45_000): boolean {
    let changed = false;
    for (const [id, entry] of this.entries.entries()) {
      if (nowMs - entry.updatedAt >= ttlMs) {
        this.entries.delete(id);
        changed = true;
      }
    }
    return changed;
  }

  clear(): void {
    this.entries.clear();
  }

  size(): number {
    return this.entries.size;
  }

  resolveTarget(): SecondaryLayerTarget {
    if (this.entries.size === 0) {
      return { enabled: false, maxHeight: null, fps: null };
    }
    let needs480 = false;
    for (const entry of this.entries.values()) {
      if (entry.profile === '480p30') {
        needs480 = true;
        break;
      }
    }
    return {
      enabled: true,
      maxHeight: needs480 ? 480 : 720,
      fps: 30,
    };
  }
}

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
