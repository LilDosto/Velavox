/**
 * Pure right-sidebar visibility policy during an active VideoCall stage.
 *
 * When a call stage (`VideoCall`) is actively rendered in the currently viewed
 * DM or voice channel, the right sidebar (`DmProfileSidebar` or `MemberList`)
 * automatically collapses so the call and split chat take 100% width — without
 * mutating the user's persisted sidebar preference.
 *
 * Users can still manually toggle the sidebar during an active call via a
 * temporary per-call override that resets automatically when the call ends or
 * switches to a different call channel.
 */

export interface CallSidebarOverride {
  channelId: string;
  open: boolean;
}

export function isCallStageActiveInView(params: {
  isInCall: boolean;
  callChannelId: string | null;
  activeViewChannelId: string | null;
}): boolean {
  return (
    params.isInCall &&
    Boolean(params.callChannelId) &&
    Boolean(params.activeViewChannelId) &&
    params.callChannelId === params.activeViewChannelId
  );
}

export function resolveCallSidebarVisibility(params: {
  persistedOpen: boolean;
  isCallStageActive: boolean;
  activeCallChannelId: string | null;
  override: CallSidebarOverride | null;
}): boolean {
  if (!params.isCallStageActive) {
    return params.persistedOpen;
  }

  if (
    params.override &&
    params.activeCallChannelId &&
    params.override.channelId === params.activeCallChannelId
  ) {
    return params.override.open;
  }

  return false;
}

export function nextCallSidebarOverride(params: {
  currentOverride: CallSidebarOverride | null;
  activeCallChannelId: string | null;
}): CallSidebarOverride | null {
  if (!params.activeCallChannelId) return null;
  const currentOpen =
    params.currentOverride && params.currentOverride.channelId === params.activeCallChannelId
      ? params.currentOverride.open
      : false;

  return {
    channelId: params.activeCallChannelId,
    open: !currentOpen,
  };
}

export function reconcileCallSidebarOverride(params: {
  currentOverride: CallSidebarOverride | null;
  isInCall: boolean;
  callChannelId: string | null;
}): CallSidebarOverride | null {
  if (!params.currentOverride) return null;
  if (!params.isInCall || !params.callChannelId) return null;
  if (params.currentOverride.channelId !== params.callChannelId) return null;
  return params.currentOverride;
}
