export interface FriendStatusEntry {
  userId: string;
  status: string;
}

/**
 * Resolves the displayed friendship status with a `$friendsStore` fallback so
 * temporary refreshes of `full` never flash the button back to `'none'`.
 */
export function resolveProfileFriendStatus(
  fullStatus: string | null | undefined,
  friends: ReadonlyArray<FriendStatusEntry>,
  targetUserId: string | null | undefined,
): string {
  if (fullStatus && fullStatus !== 'none') return fullStatus;
  if (targetUserId) {
    const match = friends.find((f) => f.userId === targetUserId);
    if (match?.status) return match.status;
  }
  return 'none';
}

/**
 * Profile state should only be cleared when switching to a different user, not
 * when refreshing data for the already-open user.
 */
export function shouldResetProfileState(previousUserId: string, nextUserId: string): boolean {
  return previousUserId !== nextUserId;
}
