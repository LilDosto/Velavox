<script module lang="ts">
  import type { Participant } from 'livekit-client';

  export interface ScreenShareEntry {
    tileId: string;
    participant: Participant;
    isLocal: boolean;
    identity: string;
  }
</script>

<script lang="ts">
  import { onMount } from 'svelte';
  import type { Room } from 'livekit-client';
  import { authStore } from '$lib/stores/auth';
  import { mediaStore } from '$lib/stores/media';
  import { mediaSpeakingStore } from '$lib/stores/mediaLiveState';
  import { uiStore } from '$lib/stores/ui';
  import Icon from '../ui/Icon.svelte';
  import ParticipantTile from './ParticipantTile.svelte';
  import ScreenShare from './ScreenShare.svelte';

  type StageTile =
    | {
        kind: 'screen';
        tileId: string;
        participant: Participant;
        isLocal: boolean;
        identity: string;
      }
    | {
        kind: 'participant';
        tileId: string;
        participant: Participant;
        isLocal: boolean;
        identity: string;
      };

  let {
    participants = [] as Participant[],
    localParticipant = null as Participant | null,
    screenShares = [] as ScreenShareEntry[],
    room = null as Room | null,
    focusedTileId = null as string | null,
    hideOthers = false,
    isFullscreen = false,
    stripMode = false,
    onFocusTile,
    onExitFocus,
    onToggleHideOthers,
    onToggleFullscreen,
  }: {
    participants?: Participant[];
    localParticipant?: Participant | null;
    screenShares?: ScreenShareEntry[];
    room?: Room | null;
    focusedTileId?: string | null;
    hideOthers?: boolean;
    isFullscreen?: boolean;
    stripMode?: boolean;
    onFocusTile?: (tileId: string) => void;
    onExitFocus?: () => void;
    onToggleHideOthers?: () => void;
    onToggleFullscreen?: () => void;
  } = $props();

  const auth = $derived($authStore);
  const media = $derived($mediaStore);

  let mounted = $state(false);
  let containerWidth = $state(0);
  let containerHeight = $state(0);
  let filmstripEl = $state<HTMLDivElement | null>(null);

  onMount(() => {
    const t = setTimeout(() => {
      mounted = true;
    }, 120);
    return () => clearTimeout(t);
  });

  // Unified first-class stage tiles: active screen shares + local participant + remote participants.
  // Stable ordering (no speaking-induced tile jumping) so every tile is equal and predictable to click.
  const stageTiles = $derived.by((): StageTile[] => {
    const list: StageTile[] = [];

    for (const share of screenShares) {
      list.push({
        kind: 'screen',
        tileId: share.tileId,
        participant: share.participant,
        isLocal: share.isLocal,
        identity: share.identity,
      });
    }

    if (localParticipant) {
      list.push({
        kind: 'participant',
        tileId: 'p:local',
        participant: localParticipant,
        isLocal: true,
        identity: localParticipant.identity || 'local',
      });
    } else if (media.isInCall && auth.identity) {
      const syntheticLocal = {
        identity: auth.identity.id || 'local',
        sid: 'local',
        name: auth.identity.displayName || auth.identity.username || 'Sen',
        isMicrophoneEnabled: !media.isMuted,
        isCameraEnabled: media.isCameraOn,
        isScreenShareEnabled: media.isScreenSharing,
        isSpeaking: !media.isMuted && $mediaSpeakingStore.local,
        metadata: JSON.stringify({
          avatarHash: auth.identity.avatarHash,
          accentColor: 'var(--veil-brand)',
        }),
        getTrackPublication: () => undefined,
      };
      list.push({
        kind: 'participant',
        tileId: 'p:local',
        participant: syntheticLocal as unknown as Participant,
        isLocal: true,
        identity: auth.identity.id || 'local',
      });
    }

    for (const p of participants) {
      const identity = p.identity || p.sid;
      list.push({
        kind: 'participant',
        tileId: `p:${identity}`,
        participant: p,
        isLocal: false,
        identity,
      });
    }

    return list;
  });

  const totalCount = $derived(stageTiles.length);
  const soloTile = $derived(totalCount === 1 ? (stageTiles[0] ?? null) : null);

  const focusedTile = $derived(
    focusedTileId ? (stageTiles.find((t) => t.tileId === focusedTileId) ?? null) : null
  );

  const otherTiles = $derived(
    focusedTile ? stageTiles.filter((t) => t.tileId !== focusedTile.tileId) : []
  );

  const focusedParticipantLabel = $derived.by(() => {
    if (!focusedTile || focusedTile.kind !== 'participant') return '';
    if (focusedTile.isLocal) return auth.identity?.displayName || auth.identity?.username || 'Sen';
    return focusedTile.participant.name ?? focusedTile.participant.identity;
  });

  function handleFilmstripWheel(e: WheelEvent) {
    if (!filmstripEl) return;
    if (Math.abs(e.deltaY) > Math.abs(e.deltaX)) {
      filmstripEl.scrollLeft += e.deltaY;
      e.preventDefault();
    }
  }

  /**
   * Discord-style balanced equal-size grid layout:
   *   1 -> 1x1
   *   2 -> 2 cols (1x2 on very narrow portrait)
   *   3-4 -> 2x2 (last row centered)
   *   5-6 -> 3x2 (2x3 on portrait, last row centered)
   *   7-9 -> 3x3
   *   10-12 -> 4x3 (3x4 on portrait)
   *   13-16 -> 4x4
   *   17+ -> scrollable responsive equal cards
   */
  const equalGridLayout = $derived.by(() => {
    const n = totalCount;
    const w = Math.max(160, containerWidth || 800);
    const h = Math.max(120, containerHeight || 540);

    const gap = n > 16 ? 8 : n > 6 ? 10 : 12;

    if (n <= 0) {
      return { tileW: w, tileH: h, gap, scrollable: false };
    }

    const isPortrait = h > w * 1.1;
    const isNarrowPortrait = w < 460 && h > w * 1.15;
    const aspect = isPortrait ? 4 / 3 : 16 / 9;

    if (n > 16) {
      const minTileW = 190;
      const cols = Math.max(2, Math.floor((w - gap) / (minTileW + gap)));
      const tileW = Math.max(minTileW, Math.floor((w - (cols + 1) * gap) / cols));
      const tileH = Math.max(112, Math.floor(tileW / aspect));
      return { tileW, tileH, gap, scrollable: true };
    }

    let cols = 1;
    if (n === 1) cols = 1;
    else if (n === 2) cols = isNarrowPortrait ? 1 : 2;
    else if (n <= 4) cols = 2;
    else if (n <= 6) cols = isPortrait ? 2 : 3;
    else if (n <= 9) cols = 3;
    else if (n <= 12) cols = isPortrait ? 3 : 4;
    else cols = 4;

    const rows = Math.ceil(n / cols);
    const availW = (w - (cols + 1) * gap) / cols;
    const availH = (h - (rows + 1) * gap) / rows;

    // Bound 1-2 participant cards cleanly so a solo stage never inflates into a giant empty box.
    const capW = n === 1 ? Math.min(availW, 680) : n === 2 ? Math.min(availW, 560) : availW;
    const capH = n === 1 ? Math.min(availH, Math.round(h * 0.65)) : availH;

    let tileW = capW;
    let tileH = tileW / aspect;
    if (tileH > capH) {
      tileH = capH;
      tileW = tileH * aspect;
    }

    tileW = Math.min(capW, tileW);
    tileH = Math.min(capH, tileH);

    return {
      tileW: Math.max(96, Math.floor(tileW)),
      tileH: Math.max(72, Math.floor(tileH)),
      gap,
      scrollable: false,
    };
  });
</script>

<div
  class="veil-stage-root"
  class:is-focused={!!focusedTile}
  class:hide-others={!!focusedTile && hideOthers}
  class:is-fullscreen={isFullscreen}
  class:is-strip={stripMode && !focusedTile}
  class:scrollable={!focusedTile && !stripMode && equalGridLayout.scrollable}
  bind:clientWidth={containerWidth}
  bind:clientHeight={containerHeight}
  aria-label="Görüşme sahnesi"
>
  {#if focusedTile?.participant}
    <!-- Discord Focus Stage: Primary Focused Tile + Optional Compact Horizontal Filmstrip -->
    <div class="veil-focus-layout" class:no-strip={hideOthers || otherTiles.length === 0}>
      <div class="veil-focus-primary">
        {#if focusedTile.kind === 'screen'}
          <ScreenShare
            participant={focusedTile.participant}
            {room}
            isLocal={focusedTile?.isLocal ?? false}
            focused
            isStageFullscreen={isFullscreen}
            {hideOthers}
            otherCount={otherTiles.length}
            onExitFocus={onExitFocus}
            onDoubleClick={onToggleFullscreen}
            onToggleHideOthers={onToggleHideOthers}
            onToggleFullscreen={onToggleFullscreen}
          />
        {:else}
          <ParticipantTile
            participant={focusedTile.participant}
            isLocal={focusedTile?.isLocal ?? false}
            {room}
            focused
            onSelect={onExitFocus}
            onDoubleClick={onToggleFullscreen}
          />

          <!-- Hover overlay toolbar for focused participant tile -->
          <div class="veil-focus-overlay">
            <div class="veil-focus-label">
              <Icon name="pin" size={12} />
              <span class="veil-focus-label-text">{focusedParticipantLabel}</span>
            </div>

            <div class="veil-focus-actions">
              {#if onExitFocus}
                <button
                  type="button"
                  class="veil-stage-pill-btn"
                  onclick={(e) => { e.stopPropagation(); onExitFocus(); }}
                  title="Odaktan Çık (Eşit Görünüm)"
                  aria-label="Odaktan çık"
                >
                  <Icon name="grid" size={13} />
                  <span>Odaktan Çık</span>
                </button>
              {/if}

            </div>
          </div>
        {/if}

        {#if onToggleHideOthers && otherTiles.length > 0}
          <button
            type="button"
            class="veil-strip-chevron-btn"
            class:is-hidden-strip={hideOthers}
            onclick={(e) => { e.stopPropagation(); onToggleHideOthers(); }}
            title={hideOthers ? 'Katılımcıları Göster' : 'Katılımcıları Gizle'}
            aria-label={hideOthers ? 'Katılımcıları göster' : 'Katılımcıları gizle'}
            aria-pressed={hideOthers}
          >
            <Icon name={hideOthers ? 'chevron-up' : 'chevron-down'} size={15} />
          </button>
        {/if}
      </div>

      {#if !hideOthers && otherTiles.length > 0}
        <div
          class="veil-filmstrip-wrap"
          bind:this={filmstripEl}
          onwheel={handleFilmstripWheel}
          role="list"
          aria-label="Diğer katılımcılar ve yayınlar"
        >
          <div class="veil-filmstrip-track">
            {#each otherTiles as item (item.tileId)}
              <div class="veil-filmstrip-card" role="listitem">
                {#if item.kind === 'screen'}
                  <ScreenShare
                    participant={item.participant}
                    {room}
                    isLocal={item.isLocal}
                    compact
                    onSelect={() => onFocusTile?.(item.tileId)}
                  />
                {:else}
                  <ParticipantTile
                    participant={item.participant}
                    isLocal={item.isLocal}
                    {room}
                    compact
                    onSelect={() => onFocusTile?.(item.tileId)}
                  />
                {/if}
              </div>
            {/each}
          </div>
        </div>
      {/if}
    </div>
  {:else if stripMode}
    <!-- Compact single-row horizontal filmstrip under Activity stage -->
    <div class="veil-activity-strip" role="list" aria-label="Ses kanalı katılımcıları">
      {#each stageTiles as item (item.tileId)}
        <div class="veil-activity-strip-tile" role="listitem">
          {#if item.kind === 'screen'}
            <ScreenShare
              participant={item.participant}
              {room}
              isLocal={item.isLocal}
              compact
              onSelect={() => onFocusTile?.(item.tileId)}
            />
          {:else}
            <ParticipantTile
              participant={item.participant}
              isLocal={item.isLocal}
              {room}
              compact
              onSelect={() => onFocusTile?.(item.tileId)}
            />
          {/if}
        </div>
      {/each}
    </div>
  {:else if soloTile?.participant}
    <div class="veil-solo-stage">
      <div class="veil-solo-slot">
        <div class="veil-solo-card" class:animated={mounted}>
          {#if soloTile.kind === 'screen'}
            <ScreenShare
              participant={soloTile.participant}
              {room}
              isLocal={soloTile?.isLocal ?? false}
              onSelect={() => soloTile && onFocusTile?.(soloTile.tileId)}
            />
          {:else}
            <ParticipantTile
              participant={soloTile.participant}
              isLocal={soloTile?.isLocal ?? false}
              {room}
              onSelect={() => soloTile && onFocusTile?.(soloTile.tileId)}
            />
          {/if}
        </div>
      </div>
      <div class="veil-solo-actions">
        {#if $uiStore.activeSpaceId}
          <button
            type="button"
            class="veil-solo-action-btn"
            onclick={() => uiStore.openModal('invite', { spaceId: $uiStore.activeSpaceId, channelId: $mediaStore.channelId })}
          >
            <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
              <path d="M16 21v-2a4 4 0 0 0-4-4H5a4 4 0 0 0-4 4v2" />
              <circle cx="8.5" cy="7" r="4" />
              <line x1="20" y1="8" x2="20" y2="14" />
              <line x1="23" y1="11" x2="17" y2="11" />
            </svg>
            <span>Sesli Sohbete Davet Et</span>
          </button>
        {/if}
        <button
          type="button"
          class="veil-solo-action-btn"
          onclick={() => uiStore.toggleWatchTogether()}
        >
          <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
            <path d="M20.2 6 3 11l-.9-2.4c-.3-1.1.3-2.2 1.3-2.5l13.5-4c1.1-.3 2.2.3 2.5 1.3Z" />
            <path d="m6.2 5.3 3.1 3.9" />
            <path d="m12.4 3.4 3.1 4" />
            <path d="M3 11h18v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2Z" />
          </svg>
          <span>Birlikte İzle</span>
        </button>
      </div>
    </div>
  {:else}
    <!-- Default State: Equal-Size Balanced Grid (Participants + Streams Treated Equally) -->
    <div
      class="veil-equal-grid"
      class:scrollable={equalGridLayout.scrollable}
      style="
        --tile-w: {equalGridLayout.tileW}px;
        --tile-h: {equalGridLayout.tileH}px;
        --grid-gap: {equalGridLayout.gap}px;
      "
    >
      {#each stageTiles as item (item.tileId)}
        <div class="veil-equal-tile" class:animated={mounted}>
          {#if item.kind === 'screen'}
            <ScreenShare
              participant={item.participant}
              {room}
              isLocal={item.isLocal}
              onSelect={() => onFocusTile?.(item.tileId)}
            />
          {:else}
            <ParticipantTile
              participant={item.participant}
              isLocal={item.isLocal}
              {room}
              compact={totalCount > 6}
              onSelect={() => onFocusTile?.(item.tileId)}
            />
          {/if}
        </div>
      {/each}
    </div>
  {/if}
</div>

<style>
  .veil-stage-root {
    width: 100%;
    height: 100%;
    max-width: 100%;
    max-height: 100%;
    min-width: 0;
    min-height: 0;
    display: flex;
    align-items: center;
    justify-content: center;
    overflow: hidden;
    position: relative;
    padding: 10px 12px;
    box-sizing: border-box;
  }

  .veil-stage-root.is-fullscreen {
    padding: 0;
  }

  .veil-stage-root.is-strip {
    padding: 0 4px;
  }

  .veil-activity-strip {
    display: flex;
    align-items: center;
    justify-content: safe center;
    gap: 10px;
    width: 100%;
    height: 100%;
    overflow-x: auto;
    overflow-y: hidden;
    padding: 0 8px;
    box-sizing: border-box;
    scrollbar-width: thin;
  }

  .veil-activity-strip-tile {
    height: 100%;
    width: auto;
    min-height: 64px;
    aspect-ratio: 16 / 9;
    max-width: 196px;
    min-width: 114px;
    flex: 0 0 auto;
    display: flex;
    align-items: stretch;
    justify-content: stretch;
  }

  .veil-stage-root.scrollable {
    overflow-y: auto;
    align-items: flex-start;
  }

  .veil-solo-stage {
    width: 100%;
    height: 100%;
    min-width: 0;
    min-height: 0;
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: 10px;
    padding: 6px 14px;
    box-sizing: border-box;
  }

  .veil-solo-slot {
    flex: 1 1 0;
    width: 100%;
    min-width: 0;
    min-height: 88px;
    display: flex;
    align-items: center;
    justify-content: center;
    container-type: size;
  }

  .veil-solo-card {
    width: min(780px, 100cqw, calc(100cqh * 16 / 9));
    height: min(439px, 100cqh, calc(100cqw * 9 / 16));
    aspect-ratio: 16 / 9;
    min-width: 156px;
    min-height: 88px;
    max-width: 100%;
    max-height: 100%;
    flex: 0 0 auto;
    display: flex;
    align-items: stretch;
    justify-content: stretch;
  }

  .veil-solo-card.animated {
    transition: width 0.18s cubic-bezier(0.2, 0, 0, 1), height 0.18s cubic-bezier(0.2, 0, 0, 1);
  }

  .veil-solo-actions {
    display: flex;
    align-items: center;
    justify-content: center;
    gap: 12px;
    flex-wrap: wrap;
    flex-shrink: 0;
  }

  .veil-solo-action-btn {
    display: inline-flex;
    align-items: center;
    gap: 8px;
    height: 34px;
    padding: 0 14px;
    border-radius: 20px;
    border: 1px solid rgba(255, 255, 255, 0.14);
    background: rgba(22, 25, 32, 0.92);
    color: #e5e7eb;
    font-size: 13px;
    font-weight: 500;
    cursor: pointer;
    transition: background-color 0.14s ease, color 0.14s ease, border-color 0.14s ease;
  }

  .veil-solo-action-btn:hover {
    background: rgba(38, 43, 55, 0.96);
    color: #ffffff;
    border-color: rgba(255, 255, 255, 0.26);
  }

  /* Equal-size balanced grid with centered last row */
  .veil-equal-grid {
    display: flex;
    flex-wrap: wrap;
    align-content: center;
    justify-content: center;
    align-items: center;
    gap: var(--grid-gap, 12px);
    width: 100%;
    height: 100%;
    max-width: 100%;
    max-height: 100%;
    overflow: hidden;
    box-sizing: border-box;
  }

  .veil-equal-grid.scrollable {
    height: auto;
    max-height: none;
    overflow: visible;
    align-content: flex-start;
    padding-bottom: 16px;
  }

  .veil-equal-tile {
    width: var(--tile-w, 320px);
    height: var(--tile-h, 180px);
    max-width: 100%;
    max-height: 100%;
    min-width: 0;
    min-height: 0;
    flex: 0 0 auto;
    display: flex;
    align-items: stretch;
    justify-content: stretch;
    place-self: center;
  }

  .veil-equal-tile.animated {
    transition: width 0.18s cubic-bezier(0.2, 0, 0, 1), height 0.18s cubic-bezier(0.2, 0, 0, 1);
  }

  /* Discord Focus Layout */
  .veil-focus-layout {
    display: flex;
    flex-direction: column;
    width: 100%;
    height: 100%;
    min-width: 0;
    min-height: 0;
    gap: 10px;
    box-sizing: border-box;
  }

  .veil-focus-layout.no-strip,
  .veil-stage-root.is-fullscreen .veil-focus-layout {
    gap: 0;
  }

  .veil-focus-primary {
    position: relative;
    flex: 1;
    min-height: 0;
    min-width: 0;
    width: 100%;
    display: flex;
    align-items: stretch;
    justify-content: stretch;
    border-radius: var(--radius-xl, 14px);
    overflow: hidden;
  }

  .veil-stage-root.is-fullscreen .veil-focus-primary {
    border-radius: 0;
  }

  .veil-stage-root.is-fullscreen .veil-focus-primary :global(.veil-participant-tile),
  .veil-stage-root.is-fullscreen .veil-focus-primary :global(.veil-screen-share) {
    border-radius: 0;
    border-color: transparent;
  }

  /* Hover overlay toolbar for focused participant */
  .veil-focus-overlay {
    position: absolute;
    top: 0;
    left: 0;
    right: 0;
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    padding: 12px 14px;
    background: linear-gradient(to bottom, rgba(0, 0, 0, 0.76) 0%, rgba(0, 0, 0, 0.24) 68%, transparent 100%);
    pointer-events: none;
    z-index: var(--z-header);
    opacity: 0;
    transition: opacity 0.18s ease;
  }

  .veil-focus-primary:hover .veil-focus-overlay,
  .veil-focus-primary:focus-within .veil-focus-overlay {
    opacity: 1;
  }

  .veil-focus-label {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    padding: 5px 11px;
    background: rgba(10, 12, 20, 0.82);
    color: #fff;
    border: 1px solid rgba(255, 255, 255, 0.14);
    border-radius: var(--radius-full, 9999px);
    font-size: var(--text-xs, 12px);
    font-weight: 600;
    backdrop-filter: blur(10px);
    pointer-events: auto;
    min-width: 0;
  }

  .veil-focus-label-text {
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .veil-focus-actions {
    display: flex;
    align-items: center;
    gap: 6px;
    pointer-events: auto;
    flex-wrap: wrap;
    justify-content: flex-end;
  }

  .veil-stage-pill-btn {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    height: 32px;
    padding: 0 11px;
    background: rgba(10, 12, 20, 0.82);
    border: 1px solid rgba(255, 255, 255, 0.14);
    border-radius: var(--radius-md, 8px);
    color: #f1f5f9;
    font-size: 12px;
    font-weight: 600;
    cursor: pointer;
    backdrop-filter: blur(10px);
    transition: background 0.15s ease, border-color 0.15s ease;
    white-space: nowrap;
  }

  .veil-stage-pill-btn:hover {
    background: rgba(255, 255, 255, 0.16);
    border-color: rgba(255, 255, 255, 0.28);
  }

  /* Single Discord-style chevron toggle at bottom-center of focused stage */
  .veil-strip-chevron-btn {
    position: absolute;
    bottom: 10px;
    left: 50%;
    transform: translateX(-50%);
    z-index: var(--z-header);
    width: 36px;
    height: 26px;
    padding: 0;
    border-radius: 9999px;
    border: 1px solid rgba(255, 255, 255, 0.14);
    background: rgba(14, 17, 24, 0.82);
    color: #e5e7eb;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    cursor: pointer;
    backdrop-filter: blur(8px);
    opacity: 0.82;
    transition: opacity 0.18s ease, background-color 0.15s ease, border-color 0.15s ease, color 0.15s ease, bottom 0.18s ease;
  }

  .veil-focus-primary:hover .veil-strip-chevron-btn,
  .veil-focus-primary:focus-within .veil-strip-chevron-btn,
  .veil-strip-chevron-btn:focus-visible {
    opacity: 1;
  }

  .veil-strip-chevron-btn:hover {
    background: rgba(28, 33, 45, 0.94);
    border-color: rgba(255, 255, 255, 0.28);
    color: #ffffff;
  }

  .veil-stage-root.is-fullscreen.hide-others .veil-strip-chevron-btn {
    bottom: 76px;
  }

  .veil-stage-root.is-fullscreen:not(.hide-others) .veil-filmstrip-wrap {
    height: 168px;
    min-height: 158px;
    max-height: 184px;
    padding: 8px 12px 76px;
    background: #0b0c0e;
  }

  /* Compact Horizontal Bottom Filmstrip */
  .veil-filmstrip-wrap {
    height: clamp(72px, 22%, 118px);
    min-height: 68px;
    max-height: 124px;
    width: 100%;
    flex-shrink: 0;
    overflow-x: auto;
    overflow-y: hidden;
    display: flex;
    align-items: center;
    scrollbar-width: thin;
    scrollbar-color: rgba(255, 255, 255, 0.18) transparent;
    padding: 2px 0;
    box-sizing: border-box;
  }

  .veil-filmstrip-track {
    display: flex;
    align-items: stretch;
    gap: 8px;
    height: 100%;
    margin: 0 auto;
    padding: 0 4px;
    box-sizing: border-box;
  }

  .veil-filmstrip-card {
    height: 100%;
    width: auto;
    min-height: 64px;
    aspect-ratio: 16 / 9;
    min-width: 114px;
    max-width: 204px;
    flex: 0 0 auto;
    display: flex;
  }

  @media (max-width: 640px) {
    .veil-stage-root {
      padding: 6px 8px;
    }
    .veil-filmstrip-wrap {
      height: 82px;
      min-height: 74px;
    }
    .veil-filmstrip-card {
      min-width: 120px;
    }
  }
</style>
