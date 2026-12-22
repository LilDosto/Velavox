export interface MlsWelcomeEventPayload {
  channel_id?: string;
  user_id?: string;
  encoding?: string;
}

/**
 * Determines whether the local client should react to an incoming `mls:welcome`
 * event. Peer `welcome_request` broadcasts carry `user_id` of the *requester*,
 * so existing group members must accept them; targeted welcomes carry the
 * intended recipient's `user_id`.
 */
export function shouldHandleMlsWelcomeEvent(
  payload?: MlsWelcomeEventPayload | null,
  selfId?: string | null
): boolean {
  if (payload?.encoding === 'welcome_request') return true;
  if (!payload?.user_id || !selfId) return true;
  return payload.user_id === selfId;
}
