import { describe, expect, it } from 'vitest';
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';

describe('Pre-release Blocker regressions (B4, B5, B6)', () => {
  it('B4: +layout.svelte gates data-streamer-blur-media on sm.enabled so default users never see blurred media', () => {
    const src = readFileSync(resolve('src/routes/+layout.svelte'), 'utf8');
    expect(src).toContain('(sm.enabled && sm.blurMediaAttachments) || (screenSharing && shield.blurMediaOnShare)');
    expect(src).not.toContain('sm.blurMediaAttachments || (screenSharing && shield.blurMediaOnShare)');
  });

  it('B5: VideoEmbedCard and AudioEmbedCard use strict-origin-when-cross-origin for Twitch/YouTube embeds', () => {
    const videoSrc = readFileSync(resolve('src/lib/components/chat/embeds/VideoEmbedCard.svelte'), 'utf8');
    const audioSrc = readFileSync(resolve('src/lib/components/chat/embeds/AudioEmbedCard.svelte'), 'utf8');

    expect(videoSrc).not.toContain('referrerpolicy="no-referrer"');
    expect(videoSrc).toContain('referrerpolicy="strict-origin-when-cross-origin"');
    expect(audioSrc).not.toContain('referrerpolicy="no-referrer"');
    expect(audioSrc).toContain('referrerpolicy="strict-origin-when-cross-origin"');
  });

  it('B6: MessageInput onDestroy cancels recording silently and only toasts when an active recording is cancelled by user', () => {
    const src = readFileSync(resolve('src/lib/components/chat/MessageInput.svelte'), 'utf8');
    expect(src).toContain('cancelVoiceRecording(true)');
    expect(src).toContain('function cancelVoiceRecording(silent = false)');
    expect(src).toContain('if (!silent && wasActive)');
  });
});
