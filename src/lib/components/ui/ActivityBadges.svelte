<script lang="ts" module>
  let badgeUidSeq = 0;
</script>

<script lang="ts">
  import { onDestroy } from 'svelte';
  import {
    formatDurationHoursMinutes,
    getCategoryTooltipStats,
    getVisibleActivityBadges,
    type ActivityBadgeKind,
    type ActivityBadgeProgress,
    type ActivityBadgeTier,
  } from '$lib/utils/activityBadges';

  const uid = `ab-${++badgeUidSeq}`;

  let {
    totalGameSeconds = 0,
    totalMusicSeconds = 0,
    uniqueGamesCount = 0,
    uniqueArtistsCount = 0,
    showActivityBadges = true,
    isBot = false,
    size = 16,
    ignoreVisibility = false,
  }: {
    totalGameSeconds?: number | null;
    totalMusicSeconds?: number | null;
    uniqueGamesCount?: number | null;
    uniqueArtistsCount?: number | null;
    showActivityBadges?: boolean | null;
    isBot?: boolean | null;
    size?: number;
    ignoreVisibility?: boolean;
  } = $props();

  const resolved = $derived(
    getVisibleActivityBadges({
      totalGameSeconds,
      totalMusicSeconds,
      showActivityBadges,
      isBot,
      ignoreVisibility,
    })
  );

  const unlockedList = $derived.by(() => {
    const items: ActivityBadgeProgress[] = [];
    if (resolved.game?.current) items.push(resolved.game);
    if (resolved.music?.current) items.push(resolved.music);
    return items;
  });

  let hovered = $state<ActivityBadgeProgress | null>(null);
  let tooltipPos = $state({ x: 0, y: 0, below: false });

  function showTooltip(item: ActivityBadgeProgress, target: HTMLElement) {
    const rect = target.getBoundingClientRect();
    const width = 224;
    const x = Math.max(10, Math.min(rect.left + rect.width / 2 - width / 2, window.innerWidth - width - 10));
    const preferBottom = rect.top < 140;
    const y = preferBottom ? rect.bottom + 8 : rect.top - 8;
    hovered = item;
    tooltipPos = { x, y, below: preferBottom };
  }

  function hideTooltip() {
    hovered = null;
  }

  /**
   * Moves the hover tooltip under `document.body` so ancestors with
   * `backdrop-filter`, `transform`, or `overflow: hidden` never clip it or
   * shift its `position: fixed` coordinate box.
   */
  function portal(node: HTMLElement) {
    if (typeof document !== 'undefined' && document.body) {
      document.body.appendChild(node);
    }
    return {
      destroy() {
        node.remove();
      },
    };
  }

  onDestroy(() => {
    hovered = null;
  });
</script>

{#snippet badgeIcon(kind: ActivityBadgeKind, tier: ActivityBadgeTier, slot: string, px: number)}
  {@const gradId = `${uid}-g-${slot}-${kind}-${tier.level}`}
  {@const maskId = `${uid}-m-${slot}-${kind}-${tier.level}`}
  {@const paint = tier.level === 6 ? `url(#${gradId})` : tier.accent}
  <svg
    viewBox="0 0 24 24"
    width={px}
    height={px}
    class="ld-act-svg"
    aria-hidden="true"
  >
    {#if tier.level === 6}
      <defs>
        <linearGradient id={gradId} x1="2" y1="2" x2="22" y2="22" gradientUnits="userSpaceOnUse">
          <stop offset="0%" stop-color="#F26D7D" />
          <stop offset="100%" stop-color="#B888F8" />
        </linearGradient>
      </defs>
    {/if}

    {#if kind === 'game'}
      {#if tier.level === 1}
        <!-- 5h Game: 4-piece rounded D-pad cross -->
        <path
          fill={paint}
          d="M10.1 2.5C10.1 2.2 10.6 2 12 2C13.4 2 13.9 2.2 13.9 2.5V7.7L12 9.6L10.1 7.7V2.5Z
             M10.1 21.5C10.1 21.8 10.6 22 12 22C13.4 22 13.9 21.8 13.9 21.5V16.3L12 14.4L10.1 16.3V21.5Z
             M2.5 10.1C2.2 10.1 2 10.6 2 12C2 13.4 2.2 13.9 2.5 13.9H7.7L9.6 12L7.7 10.1H2.5Z
             M21.5 10.1C21.8 10.1 22 10.6 22 12C22 13.4 21.8 13.9 21.5 13.9H16.3L14.4 12L16.3 10.1H21.5Z"
        />
      {:else if tier.level === 2}
        <!-- 10h Game: solid gamepad silhouette with negative-space D-pad & action dots -->
        <mask id={maskId}>
          <path
            fill="white"
            d="M7.4 6.5H16.6C19.3 6.5 21.3 8.9 21.8 13.1L22.1 15.6C22.3 17.5 20.8 18.8 19.1 18.1C18.1 17.7 17.2 16.4 16.4 15.2C16 14.7 15.4 14.4 14.7 14.4H9.3C8.6 14.4 8 14.7 7.6 15.2C6.8 16.4 5.9 17.7 4.9 18.1C3.2 18.8 1.7 17.5 1.9 15.6L2.2 13.1C2.7 8.9 4.7 6.5 7.4 6.5Z"
          />
          <rect x="7.1" y="8.6" width="1.6" height="4.2" rx="0.6" fill="black" />
          <rect x="5.8" y="9.9" width="4.2" height="1.6" rx="0.6" fill="black" />
          <circle cx="16.1" cy="9.2" r="0.85" fill="black" />
          <circle cx="16.1" cy="12.2" r="0.85" fill="black" />
          <circle cx="14.6" cy="10.7" r="0.85" fill="black" />
          <circle cx="17.6" cy="10.7" r="0.85" fill="black" />
        </mask>
        <rect x="0" y="0" width="24" height="24" fill={paint} mask={`url(#${maskId})`} />
      {:else if tier.level === 3}
        <!-- 20h Game: emerald squircle with negative-space gamepad + inner micro detail -->
        <mask id={maskId}>
          <rect x="2" y="2" width="20" height="20" rx="5.5" fill="white" />
          <path
            fill="black"
            d="M8.7 8.2H15.3C17.2 8.2 18.6 9.9 19 12.9L19.2 14.6C19.3 16 18.2 16.9 17 16.4C16.3 16.1 15.7 15.2 15.1 14.4C14.8 14 14.4 13.8 13.9 13.8H10.1C9.6 13.8 9.2 14 8.9 14.4C8.3 15.2 7.7 16.1 7 16.4C5.8 16.9 4.7 16 4.8 14.6L5 12.9C5.4 9.9 6.8 8.2 8.7 8.2Z"
          />
          <rect x="8.3" y="9.8" width="1.1" height="2.8" rx="0.4" fill="white" />
          <rect x="7.45" y="10.65" width="2.8" height="1.1" rx="0.4" fill="white" />
          <circle cx="14.5" cy="10.5" r="0.65" fill="white" />
          <circle cx="15.8" cy="11.7" r="0.65" fill="white" />
        </mask>
        <rect x="0" y="0" width="24" height="24" fill={paint} mask={`url(#${maskId})`} />
      {:else if tier.level === 4}
        <!-- 50h Game: 4-pointed star/diamond facet with negative-space gamepad -->
        <mask id={maskId}>
          <path
            fill="white"
            d="M12 1.8C13.2 1.8 14.4 6.1 16 7.8C17.7 9.5 22.2 10.7 22.2 12C22.2 13.3 17.7 14.5 16 16.2C14.4 17.9 13.2 22.2 12 22.2C10.8 22.2 9.6 17.9 8 16.2C6.3 14.5 1.8 13.3 1.8 12C1.8 10.7 6.3 9.5 8 7.8C9.6 6.1 10.8 1.8 12 1.8Z"
          />
          <path
            fill="black"
            d="M9.1 9.1H14.9C16.5 9.1 17.7 10.5 18 13.1L18.2 14.5C18.3 15.7 17.3 16.5 16.3 16C15.7 15.8 15.2 15 14.7 14.3C14.4 14 14.1 13.8 13.6 13.8H10.4C9.9 13.8 9.6 14 9.3 14.3C8.8 15 8.3 15.8 7.7 16C6.7 16.5 5.7 15.7 5.8 14.5L6 13.1C6.3 10.5 7.5 9.1 9.1 9.1Z"
          />
          <circle cx="9.8" cy="11.9" r="0.8" fill="white" />
          <circle cx="14.2" cy="11.9" r="0.8" fill="white" />
        </mask>
        <rect x="0" y="0" width="24" height="24" fill={paint} mask={`url(#${maskId})`} />
      {:else if tier.level === 5}
        <!-- 75h Game: faceted hexagon prism with radial seams + negative-space gamepad -->
        <mask id={maskId}>
          <polygon fill="white" points="12,1.8 20.8,6.9 20.8,17.1 12,22.2 3.2,17.1 3.2,6.9" />
          <line x1="12" y1="1.8" x2="12" y2="22.2" stroke="black" stroke-width="1.25" />
          <line x1="3.2" y1="6.9" x2="20.8" y2="17.1" stroke="black" stroke-width="1.25" />
          <line x1="20.8" y1="6.9" x2="3.2" y2="17.1" stroke="black" stroke-width="1.25" />
          <path
            fill="black"
            d="M8.7 8.4H15.3C17.2 8.4 18.6 10 19 12.9L19.2 14.6C19.3 16 18.2 16.9 17 16.4C16.3 16.1 15.7 15.2 15.1 14.4C14.8 14 14.4 13.8 13.9 13.8H10.1C9.6 13.8 9.2 14 8.9 14.4C8.3 15.2 7.7 16.1 7 16.4C5.8 16.9 4.7 16 4.8 14.6L5 12.9C5.4 10 6.8 8.4 8.7 8.4Z"
          />
          <circle cx="9.2" cy="11.4" r="0.9" fill="white" />
          <polygon fill="white" points="14.3,10.5 16.1,11.4 14.3,12.3" />
        </mask>
        <rect x="0" y="0" width="24" height="24" fill={paint} mask={`url(#${maskId})`} />
      {:else}
        <!-- 100h Game: faceted crystal hexagon frame + negative-space gamepad -->
        <mask id={maskId}>
          <polygon fill="white" points="12,1.8 20.8,6.9 20.8,17.1 12,22.2 3.2,17.1 3.2,6.9" />
          <polygon
            fill="none"
            stroke="black"
            stroke-width="1.25"
            points="12,4.4 18.55,8.2 18.55,15.8 12,19.6 5.45,15.8 5.45,8.2"
          />
          <line x1="12" y1="1.8" x2="12" y2="4.4" stroke="black" stroke-width="1.15" />
          <line x1="12" y1="19.6" x2="12" y2="22.2" stroke="black" stroke-width="1.15" />
          <line x1="3.2" y1="6.9" x2="5.45" y2="8.2" stroke="black" stroke-width="1.15" />
          <line x1="20.8" y1="6.9" x2="18.55" y2="8.2" stroke="black" stroke-width="1.15" />
          <line x1="3.2" y1="17.1" x2="5.45" y2="15.8" stroke="black" stroke-width="1.15" />
          <line x1="20.8" y1="17.1" x2="18.55" y2="15.8" stroke="black" stroke-width="1.15" />
          <path
            fill="black"
            d="M9.1 8.8H14.9C16.5 8.8 17.7 10.2 18 12.8L18.2 14.3C18.3 15.5 17.3 16.3 16.3 15.8C15.7 15.5 15.2 14.8 14.7 14.1C14.4 13.8 14.1 13.6 13.6 13.6H10.4C9.9 13.6 9.6 13.8 9.3 14.1C8.8 14.8 8.3 15.5 7.7 15.8C6.7 16.3 5.7 15.5 5.8 14.3L6 12.8C6.3 10.2 7.5 8.8 9.1 8.8Z"
          />
          <rect x="8.7" y="10.2" width="1" height="2.4" rx="0.35" fill="white" />
          <rect x="8" y="10.9" width="2.4" height="1" rx="0.35" fill="white" />
          <circle cx="14.6" cy="10.8" r="0.55" fill="white" />
          <circle cx="15.7" cy="11.8" r="0.55" fill="white" />
        </mask>
        <rect x="0" y="0" width="24" height="24" fill={paint} mask={`url(#${maskId})`} />
      {/if}
    {:else}
      {#if tier.level === 1}
        <!-- 5h Music: clean single eighth note -->
        <path
          fill={paint}
          d="M12.2 3.3C12.2 2.9 12.6 2.6 13 2.7C15.8 3.4 18.2 5.4 18.2 8.7C18.2 9.2 17.6 9.4 17.2 9.1C16 8 14.9 7.5 13.8 7.3V16.6C13.8 19 11.7 20.8 9 20.8C6.8 20.8 5.2 19.3 5.2 17.4C5.2 15.3 7.1 13.7 9.6 13.7C10.6 13.7 11.5 14 12.2 14.5V3.3Z"
        />
      {:else if tier.level === 2}
        <!-- 10h Music: 5-bar symmetric equalizer wave -->
        <rect x="3" y="9.6" width="2.3" height="4.8" rx="1.15" fill={paint} />
        <rect x="6.9" y="6.8" width="2.3" height="10.4" rx="1.15" fill={paint} />
        <rect x="10.85" y="3.2" width="2.3" height="17.6" rx="1.15" fill={paint} />
        <rect x="14.8" y="6.8" width="2.3" height="10.4" rx="1.15" fill={paint} />
        <rect x="18.7" y="9.6" width="2.3" height="4.8" rx="1.15" fill={paint} />
      {:else if tier.level === 3}
        <!-- 20h Music: vinyl record disc with groove arcs & center hole -->
        <mask id={maskId}>
          <circle cx="12" cy="12" r="9.6" fill="white" />
          <circle cx="12" cy="12" r="3.4" fill="black" />
          <circle cx="12" cy="12" r="1.4" fill="white" />
          <path d="M6.4 8.8A6.5 6.5 0 0 1 10.8 5.7" fill="none" stroke="black" stroke-width="1.15" stroke-linecap="round" />
          <path d="M17.6 15.2A6.5 6.5 0 0 1 13.2 18.3" fill="none" stroke="black" stroke-width="1.15" stroke-linecap="round" />
        </mask>
        <rect x="0" y="0" width="24" height="24" fill={paint} mask={`url(#${maskId})`} />
      {:else if tier.level === 4}
        <!-- 50h Music: headphones silhouette with audio pulse wave -->
        <path
          d="M5 13.6V12A7 7 0 0 1 19 12V13.6"
          fill="none"
          stroke={paint}
          stroke-width="2.4"
          stroke-linecap="round"
        />
        <rect x="2.8" y="11.8" width="3.7" height="7" rx="1.85" fill={paint} />
        <rect x="17.5" y="11.8" width="3.7" height="7" rx="1.85" fill={paint} />
        <path
          d="M8.1 14.8H9.5L10.8 11.2L12.3 18.4L13.7 12.9L14.7 14.8H16"
          fill="none"
          stroke={paint}
          stroke-width="1.6"
          stroke-linecap="round"
          stroke-linejoin="round"
        />
      {:else if tier.level === 5}
        <!-- 75h Music: geometric nested hexagonal acoustic resonance prism -->
        <mask id={maskId}>
          <polygon fill="white" points="12,1.8 20.8,6.9 20.8,17.1 12,22.2 3.2,17.1 3.2,6.9" />
          <polygon
            fill="none"
            stroke="black"
            stroke-width="1.3"
            points="12,5.3 17.8,8.65 17.8,15.35 12,18.7 6.2,15.35 6.2,8.65"
          />
          <polygon
            fill="none"
            stroke="black"
            stroke-width="1.3"
            points="12,8.6 14.95,10.3 14.95,13.7 12,15.4 9.05,13.7 9.05,10.3"
          />
          <line x1="12" y1="1.8" x2="12" y2="8.6" stroke="black" stroke-width="1.15" />
          <line x1="12" y1="15.4" x2="12" y2="22.2" stroke="black" stroke-width="1.15" />
          <line x1="3.2" y1="6.9" x2="9.05" y2="10.3" stroke="black" stroke-width="1.15" />
          <line x1="20.8" y1="6.9" x2="14.95" y2="10.3" stroke="black" stroke-width="1.15" />
          <line x1="3.2" y1="17.1" x2="9.05" y2="13.7" stroke="black" stroke-width="1.15" />
          <line x1="20.8" y1="17.1" x2="14.95" y2="13.7" stroke="black" stroke-width="1.15" />
        </mask>
        <rect x="0" y="0" width="24" height="24" fill={paint} mask={`url(#${maskId})`} />
      {:else}
        <!-- 100h Music: crystal hexagon frame enclosing concentric acoustic arcs & dot -->
        <mask id={maskId}>
          <polygon fill="white" points="12,1.8 20.8,6.9 20.8,17.1 12,22.2 3.2,17.1 3.2,6.9" />
          <polygon
            fill="none"
            stroke="black"
            stroke-width="1.3"
            points="12,4.4 18.55,8.2 18.55,15.8 12,19.6 5.45,15.8 5.45,8.2"
          />
          <line x1="12" y1="1.8" x2="12" y2="4.4" stroke="black" stroke-width="1.15" />
          <line x1="12" y1="19.6" x2="12" y2="22.2" stroke="black" stroke-width="1.15" />
          <line x1="3.2" y1="6.9" x2="5.45" y2="8.2" stroke="black" stroke-width="1.15" />
          <line x1="20.8" y1="6.9" x2="18.55" y2="8.2" stroke="black" stroke-width="1.15" />
          <line x1="3.2" y1="17.1" x2="5.45" y2="15.8" stroke="black" stroke-width="1.15" />
          <line x1="20.8" y1="17.1" x2="18.55" y2="15.8" stroke="black" stroke-width="1.15" />
          <circle cx="12" cy="12" r="5.6" fill="none" stroke="black" stroke-width="1.15" />
          <circle cx="12" cy="12" r="3.45" fill="none" stroke="black" stroke-width="1.15" />
          <circle cx="12" cy="12" r="1.4" fill="black" />
        </mask>
        <rect x="0" y="0" width="24" height="24" fill={paint} mask={`url(#${maskId})`} />
      {/if}
    {/if}
  </svg>
{/snippet}

{#if resolved.visible && resolved.hasAny}
  <span class="ld-act-badges" onclick={(e) => e.stopPropagation()} role="presentation">
    {#each unlockedList as item (item.kind)}
      {@const tier = item.current!}
      <span
        class="ld-act-icon"
        role="img"
        tabindex="-1"
        aria-label={`${tier.hours}+ Saat • ${tier.title}`}
        onmouseenter={(e) => showTooltip(item, e.currentTarget as HTMLElement)}
        onmouseleave={hideTooltip}
      >
        {@render badgeIcon(item.kind, tier, 'inline', size)}
      </span>
    {/each}
  </span>
{/if}

{#if hovered?.current}
  {@const tier = hovered.current}
  {@const stats = getCategoryTooltipStats({
    kind: hovered.kind,
    totalGameSeconds: resolved.totalGameSeconds,
    totalMusicSeconds: resolved.totalMusicSeconds,
    uniqueGamesCount,
    uniqueArtistsCount,
  })}
  <div
    class="ld-act-tooltip"
    class:below={tooltipPos.below}
    style="left: {tooltipPos.x}px; top: {tooltipPos.y}px; --tt-accent: {tier.accent};"
    role="tooltip"
    use:portal
  >
    <div class="ld-tt-header">
      <span class="ld-tt-icon-wrap">
        {@render badgeIcon(hovered.kind, tier, 'tt', 20)}
      </span>
      <span class="ld-tt-title">{tier.title} · {tier.hours}+ sa</span>
    </div>
    <div class="ld-tt-stats">
      <div class="ld-tt-stat-row">
        <span>{stats.durationLabel}</span>
        <strong>{stats.durationValue}</strong>
      </div>
      <div class="ld-tt-stat-row">
        <span>{stats.discoveryLabel}</span>
        <strong>{stats.discoveryValue}</strong>
      </div>
    </div>
    {#if hovered.next}
      <div class="ld-tt-next">
        <div class="ld-tt-next-label">
          <span>Sonraki ({hovered.next.hours} sa)</span>
          <span>{formatDurationHoursMinutes(hovered.remainingSeconds)} kaldı</span>
        </div>
        <div class="ld-tt-progress">
          <div class="ld-tt-progress-fill" style="width: {hovered.progressPct}%;"></div>
        </div>
      </div>
    {:else}
      <div class="ld-tt-next is-max">Maksimum 100 sa kademesi</div>
    {/if}
  </div>
{/if}

<style>
  .ld-act-badges {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    flex-shrink: 0;
    vertical-align: middle;
    line-height: 0;
  }

  .ld-act-icon {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    cursor: default;
    transition: transform 0.14s ease, opacity 0.14s ease;
  }

  .ld-act-icon:hover {
    transform: scale(1.1);
  }

  .ld-act-svg {
    display: block;
    flex-shrink: 0;
  }

  .ld-act-tooltip {
    position: fixed;
    width: 224px;
    padding: 10px 12px;
    border-radius: 10px;
    background: #111216;
    border: 1px solid rgba(255, 255, 255, 0.08);
    box-shadow: 0 12px 30px rgba(0, 0, 0, 0.5);
    z-index: 9999;
    pointer-events: none;
    transform: translateY(-100%);
    color: #f8fafc;
    display: flex;
    flex-direction: column;
    gap: 8px;
  }

  .ld-act-tooltip.below {
    transform: none;
  }

  .ld-tt-header {
    display: flex;
    align-items: center;
    gap: 7px;
  }

  .ld-tt-icon-wrap {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    flex-shrink: 0;
  }

  .ld-tt-title {
    font-size: 12.5px;
    font-weight: 600;
    color: #f8fafc;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .ld-tt-stats {
    display: flex;
    flex-direction: column;
    gap: 4px;
    font-size: 11.5px;
  }

  .ld-tt-stat-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    color: #94a3b8;
  }

  .ld-tt-stat-row strong {
    color: #f1f5f9;
    font-weight: 600;
  }

  .ld-tt-next {
    display: flex;
    flex-direction: column;
    gap: 4px;
    font-size: 10.5px;
    color: #94a3b8;
  }

  .ld-tt-next-label {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 6px;
  }

  .ld-tt-next.is-max {
    color: var(--tt-accent, #F26D7D);
    font-weight: 600;
  }

  .ld-tt-progress {
    height: 3px;
    border-radius: 999px;
    background: rgba(255, 255, 255, 0.1);
    overflow: hidden;
  }

  .ld-tt-progress-fill {
    height: 100%;
    border-radius: 999px;
    background: var(--tt-accent, #9BA8B8);
  }
</style>
