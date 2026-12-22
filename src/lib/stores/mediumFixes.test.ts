import { describe, expect, it } from 'vitest';
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { get } from 'svelte/store';
import { callStore, incomingCall } from './call';
import { getRegisteredSessionCleanupKeys, runSessionCleanup } from './sessionCleanup';

const root = resolve(process.cwd());

describe('Medium & Low regression guards (M9, M10b)', () => {
  it('M10b: callStore registers with sessionCleanup and clears incoming call state on sign-out', () => {
    void callStore;
    expect(getRegisteredSessionCleanupKeys()).toContain('call');
    incomingCall.set({
      channelId: 'dm-1',
      fromUserId: 'peer-1',
      fromUsername: 'peer',
      fromDisplayName: 'Peer',
      fromAvatarHash: null,
      video: false,
      sentAt: Date.now(),
      callId: 'call-1',
    });

    runSessionCleanup();

    expect(get(incomingCall)).toBeNull();
  });

  it('M9: MessageList handles velavox:scroll-to-message by expanding renderWindow before scrolling', () => {
    const listSrc = readFileSync(
      resolve(root, 'src/lib/components/chat/MessageList.svelte'),
      'utf8',
    );
    const itemSrc = readFileSync(
      resolve(root, 'src/lib/components/chat/MessageItem.svelte'),
      'utf8',
    );
    const chatSrc = readFileSync(
      resolve(root, 'src/lib/components/chat/ChatView.svelte'),
      'utf8',
    );

    expect(listSrc).toContain("window.addEventListener('velavox:scroll-to-message'");
    expect(listSrc).toContain('renderWindow = Math.max(renderWindow, messages.length - idx + 20)');
    expect(itemSrc).toContain("new CustomEvent('velavox:scroll-to-message'");
    expect(chatSrc).toContain("new CustomEvent('velavox:scroll-to-message'");
  });
});
