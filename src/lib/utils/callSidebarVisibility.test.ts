import { describe, expect, it } from 'vitest';
import {
  isCallStageActiveInView,
  nextCallSidebarOverride,
  reconcileCallSidebarOverride,
  resolveCallSidebarVisibility,
  type CallSidebarOverride,
} from './callSidebarVisibility';

describe('callSidebarVisibility', () => {
  it('auto-hides right sidebar during an active call stage without altering persisted preference', () => {
    const persistedOpen = true;
    const isCallStageActive = isCallStageActiveInView({
      isInCall: true,
      callChannelId: 'dm-1',
      activeViewChannelId: 'dm-1',
    });

    expect(isCallStageActive).toBe(true);
    expect(
      resolveCallSidebarVisibility({
        persistedOpen,
        isCallStageActive,
        activeCallChannelId: 'dm-1',
        override: null,
      })
    ).toBe(false);
    // Persisted preference remains untouched
    expect(persistedOpen).toBe(true);
  });

  it('restores persisted preference when call ends or when viewing another DM/channel', () => {
    // Switching to another DM while call stays active in dm-1
    const otherDmActive = isCallStageActiveInView({
      isInCall: true,
      callChannelId: 'dm-1',
      activeViewChannelId: 'dm-2',
    });
    expect(otherDmActive).toBe(false);
    expect(
      resolveCallSidebarVisibility({
        persistedOpen: true,
        isCallStageActive: otherDmActive,
        activeCallChannelId: 'dm-1',
        override: { channelId: 'dm-1', open: false },
      })
    ).toBe(true);

    // Call ends in dm-1
    const endedActive = isCallStageActiveInView({
      isInCall: false,
      callChannelId: null,
      activeViewChannelId: 'dm-1',
    });
    expect(endedActive).toBe(false);
    expect(
      resolveCallSidebarVisibility({
        persistedOpen: true,
        isCallStageActive: endedActive,
        activeCallChannelId: null,
        override: null,
      })
    ).toBe(true);

    // If user had sidebar closed before call, ending call keeps it closed
    expect(
      resolveCallSidebarVisibility({
        persistedOpen: false,
        isCallStageActive: endedActive,
        activeCallChannelId: null,
        override: null,
      })
    ).toBe(false);
  });

  it('allows manual reopen/hide override during the active call and resets override on call end or new call', () => {
    let override: CallSidebarOverride | null = null;

    // 1. User clicks toggle during active call in dm-1 -> temporarily reopens
    override = nextCallSidebarOverride({
      currentOverride: override,
      activeCallChannelId: 'dm-1',
    });
    expect(override).toEqual({ channelId: 'dm-1', open: true });
    expect(
      resolveCallSidebarVisibility({
        persistedOpen: true,
        isCallStageActive: true,
        activeCallChannelId: 'dm-1',
        override,
      })
    ).toBe(true);

    // 2. Clicking toggle again during same call -> hides again
    override = nextCallSidebarOverride({
      currentOverride: override,
      activeCallChannelId: 'dm-1',
    });
    expect(override).toEqual({ channelId: 'dm-1', open: false });
    expect(
      resolveCallSidebarVisibility({
        persistedOpen: true,
        isCallStageActive: true,
        activeCallChannelId: 'dm-1',
        override,
      })
    ).toBe(false);

    // 3. Reopen once more, then end call -> override resets to null
    override = nextCallSidebarOverride({
      currentOverride: override,
      activeCallChannelId: 'dm-1',
    });
    expect(override?.open).toBe(true);

    override = reconcileCallSidebarOverride({
      currentOverride: override,
      isInCall: false,
      callChannelId: null,
    });
    expect(override).toBeNull();

    // 4. Starting a new call in the same DM starts auto-hidden again
    expect(
      resolveCallSidebarVisibility({
        persistedOpen: true,
        isCallStageActive: true,
        activeCallChannelId: 'dm-1',
        override,
      })
    ).toBe(false);
  });

  it('resets temporary override when switching directly to a different voice/call channel', () => {
    const voiceOverride: CallSidebarOverride = { channelId: 'voice-1', open: true };

    const reconciled = reconcileCallSidebarOverride({
      currentOverride: voiceOverride,
      isInCall: true,
      callChannelId: 'voice-2',
    });
    expect(reconciled).toBeNull();

    // Even before reconcile runs, mismatched channelId override is ignored
    expect(
      resolveCallSidebarVisibility({
        persistedOpen: true,
        isCallStageActive: true,
        activeCallChannelId: 'voice-2',
        override: voiceOverride,
      })
    ).toBe(false);
  });
});
