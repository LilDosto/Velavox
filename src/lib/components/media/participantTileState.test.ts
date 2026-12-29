import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { describe, expect, it } from 'vitest';

describe('DM call and profile background anti-flicker invariants', () => {
  it('ParticipantTile isolates gradient fetches from participant/speaking ticks and avoids CSS reflow/backdrop-filter flicker', () => {
    const src = readFileSync(
      resolve(process.cwd(), 'src/lib/components/media/ParticipantTile.svelte'),
      'utf8',
    );

    expect(src).toContain('const profileGradientCache = new Map<string, string | null>()');
    expect(src).toContain('const remoteUid = $derived(');
    expect(src).toContain('loadedGradientUid');

    // Listener effect must NOT re-wire all 18 LiveKit listeners on every media.participants speaking tick
    const listenerEffectMatch = src.match(/void media\.isCameraOn;[\s\S]*?ParticipantEvent\.TrackPublished/);
    expect(listenerEffectMatch).not.toBeNull();
    expect(listenerEffectMatch![0]).not.toContain('void media.participants');

    // Constant 2px border width (only border-color changes on .speaking -> zero reflow)
    expect(src).toContain('contain: paint;');
    expect(src).toContain('border: 2px solid rgba(255, 255, 255, 0.08);');
    expect(src).not.toMatch(/\.veil-participant-tile\.speaking\s*\{[^}]*border:\s*2px/);

    // No backdrop-filter on overlays inside gradient tiles
    const metaBlock = src.match(/\.veil-tile-meta\s*\{[\s\S]*?\}/);
    const moreBlock = src.match(/\.veil-tile-more-btn\s*\{[\s\S]*?\}/);
    expect(metaBlock?.[0]).not.toContain('backdrop-filter');
    expect(moreBlock?.[0]).not.toContain('backdrop-filter');
  });

  it('DmProfileSidebar preserves fullProfile across same-user refreshes so BannerImage never flashes', () => {
    const src = readFileSync(
      resolve(process.cwd(), 'src/lib/components/social/DmProfileSidebar.svelte'),
      'utf8',
    );
    expect(src).toContain('let loadedUserId');
    expect(src).toContain('const userChanged = uid !== loadedUserId');
    expect(src).toContain('if (userChanged) {');
    expect(src).toContain('untrack(() => {');
  });

  it('ParticipantTile handles camera restart re-attach, muted autoplay, opacity adaptiveStream, quality reset and live mirror updates (K5, O2, Y4)', () => {
    const src = readFileSync(
      resolve(process.cwd(), 'src/lib/components/media/ParticipantTile.svelte'),
      'utf8',
    );
    // K5: keyed on BOTH track.sid and mediaStreamTrack.id so LocalTrack.restart() re-attaches
    expect(src).toContain('let attachedKey: string | null = null;');
    expect(src).toContain('const trackKey = `${track.sid ?? \'\'}:${mediaTrackId}`;');
    // K5: live readyState check before marking video active
    expect(src).toContain("msTrack.readyState !== 'ended'");
    // K5: always muted for WebView2 autoplay reliability
    expect(src).toContain('node.muted = true;');
    expect(src).toMatch(/<video[\s\S]*?\bmuted\b[\s\S]*?>/);
    expect(src).not.toContain('muted={isLocal}');
    // K5: avoid display:none on .veil-tile-video so adaptiveStream keeps measuring
    const tileVideoCss = src.match(/\.veil-tile-video\s*\{[\s\S]*?\}/);
    expect(tileVideoCss?.[0]).toContain('opacity: 0;');
    expect(tileVideoCss?.[0]).not.toContain('display: none;');
    // O2: reset quality cache when trackSid changes
    expect(src).toContain('let qualityPubSid: string | null = null;');
    expect(src).toContain('if (pub.trackSid !== qualityPubSid)');
    // Y4: live mirror setting sync
    expect(src).toContain("window.addEventListener('veilanon:settings-updated', refreshMirror)");
  });
});
