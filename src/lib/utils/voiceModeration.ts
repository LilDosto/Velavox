/**
 * Pure server voice moderation scope check extracted from `media.ts` so
 * `+layout.svelte` never pulls `livekit-client` into the cold-start bundle.
 */
export interface VoiceModerationSnapshot {
  isInCall: boolean;
  callMode: 'idle' | 'voice_channel' | 'direct_call';
  channelId: string | null;
}

export function shouldApplyServerVoiceModeration(
  voiceState: VoiceModerationSnapshot,
  channelsBySpace: Record<string, Array<{ id: string }>>,
  spaceId: string | null | undefined,
): boolean {
  const sid = typeof spaceId === 'string' ? spaceId.trim() : '';
  if (!voiceState.isInCall || voiceState.callMode !== 'voice_channel' || !voiceState.channelId || !sid) {
    return false;
  }
  const spaceChannels = channelsBySpace[sid] ?? [];
  return spaceChannels.some((c) => c.id === voiceState.channelId);
}
