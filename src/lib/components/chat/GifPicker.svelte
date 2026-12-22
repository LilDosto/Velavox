<script lang="ts">
  /**
   * GifPicker — GIPHY (v1) tabanlı GIF seçici.
   * Üst bileşenin `position: relative` kapsayıcısı içinde popover olarak çizilir.
   */
  import { onDestroy, onMount } from 'svelte';
  import { portal } from '$lib/actions/portal';
  import { computePopoverPosition, type ComputedPopoverPosition } from '$lib/utils/popoverPosition';
  import { distributeGifMasonry, gifTileAspectStyle } from '$lib/utils/gifMasonry';
  import {
    fetchTrending,
    giphyUrlForQuality,
    isGiphyConfigured,
    searchGifs,
    type GiphyGif,
  } from '$lib/utils/giphy';
  import {
    ensureGifFavoritesLoaded,
    gifFavorites,
    toggleGifFavorite,
  } from '$lib/stores/gifFavorites';

  type GifPickerQuality = 'avatar' | 'banner' | 'chat';

  let {
    onSelect,
    onClose,
    quality = 'chat',
    onPick,
    anchorEl = null,
  }: {
    onSelect?: (gif: GiphyGif) => void;
    onClose?: () => void;
    quality?: GifPickerQuality;
    /** @deprecated `onSelect` kullanın. */
    onPick?: (gif: GiphyGif) => void;
    /** Sağlandığında seçici document.body altına portal edilip fixed konumlanır. */
    anchorEl?: HTMLElement | null;
  } = $props();

  const isPortaled = $derived(Boolean(anchorEl));
  let popoverPos = $state<ComputedPopoverPosition | null>(null);
  const portalStyle = $derived(
    popoverPos
      ? `left:${popoverPos.left}px;bottom:${popoverPos.bottom}px;width:${popoverPos.width}px;height:${popoverPos.maxHeight}px;max-height:${popoverPos.maxHeight}px;`
      : ''
  );

  $effect(() => {
    const anchor = anchorEl;
    if (!anchor || typeof window === 'undefined') {
      popoverPos = null;
      return;
    }

    const updatePosition = () => {
      if (!anchor.isConnected) return;
      popoverPos = computePopoverPosition({
        anchor: anchor.getBoundingClientRect(),
        viewportWidth: window.innerWidth,
        viewportHeight: window.innerHeight,
        preferredWidth: 380,
        preferredMaxHeight: 420,
        gap: 8,
        topMargin: 8,
        edgeMargin: 12,
        align: 'right',
      });
    };

    updatePosition();
    const rafId = requestAnimationFrame(updatePosition);
    window.addEventListener('resize', updatePosition);
    window.addEventListener('scroll', updatePosition, true);

    let ro: ResizeObserver | null = null;
    if (typeof ResizeObserver !== 'undefined') {
      ro = new ResizeObserver(updatePosition);
      const targets = new Set<Element>([anchor, document.documentElement]);
      const layoutSelectors = [
        '.veil-dm-chat-pane',
        '.veil-dm-split-container',
        '.veil-voice-stage-full',
        '.veil-chat',
        '.veil-main',
        '.veil-app',
      ];
      for (const selector of layoutSelectors) {
        const el = anchor.closest(selector);
        if (el) targets.add(el);
      }
      for (const el of targets) ro.observe(el);
    }

    return () => {
      cancelAnimationFrame(rafId);
      window.removeEventListener('resize', updatePosition);
      window.removeEventListener('scroll', updatePosition, true);
      ro?.disconnect();
    };
  });

  type Tab = 'trending' | 'favorites';

  const PAGE_SIZE = 24;
  const configured = isGiphyConfigured();

  let tab = $state<Tab>('trending');
  let query = $state('');
  let appliedQuery = $state('');
  let gifs = $state<GiphyGif[]>([]);
  let offset = $state(0);
  let hasMore = $state(true);
  let loading = $state(false);
  let loadingMore = $state(false);
  let error = $state<string | null>(null);

  const favorites = $derived($gifFavorites);
  const visibleGifs = $derived(tab === 'favorites' ? favorites : gifs);
  const masonryColumns = $derived(distributeGifMasonry(visibleGifs, 2));

  let requestSeq = 0;
  let searchDebounce: ReturnType<typeof setTimeout> | null = null;

  async function loadPage(reset: boolean) {
    if (!configured) return;
    if (!reset && (!hasMore || loading || loadingMore)) return;

    const seq = ++requestSeq;
    const nextOffset = reset ? 0 : offset;
    if (reset) {
      loading = true;
      error = null;
    } else {
      loadingMore = true;
    }

    try {
      const page = appliedQuery
        ? await searchGifs(appliedQuery, nextOffset)
        : await fetchTrending(nextOffset);
      if (seq !== requestSeq) return;
      gifs = reset ? page : [...gifs, ...page];
      offset = nextOffset + PAGE_SIZE;
      hasMore = page.length >= PAGE_SIZE;
      error = null;
    } catch (err) {
      if (seq !== requestSeq) return;
      error = err instanceof Error ? err.message : 'GIFler yüklenemedi.';
      if (reset) {
        gifs = [];
        hasMore = false;
      }
    } finally {
      if (seq === requestSeq) {
        loading = false;
        loadingMore = false;
      }
    }
  }

  function onSearchInput() {
    if (searchDebounce) clearTimeout(searchDebounce);
    searchDebounce = setTimeout(() => {
      appliedQuery = query.trim();
      tab = 'trending';
      void loadPage(true);
    }, 350);
  }

  function switchTab(next: Tab) {
    tab = next;
    if (next === 'trending' && gifs.length === 0 && !loading) {
      void loadPage(true);
    }
  }

  function onGridScroll(e: Event) {
    if (tab !== 'trending') return;
    const el = e.currentTarget as HTMLElement;
    if (el.scrollTop + el.clientHeight >= el.scrollHeight - 160) {
      void loadPage(false);
    }
  }

  function isFavorite(id: string): boolean {
    return favorites.some((gif) => gif.id === id);
  }

  function close() {
    onClose?.();
  }

  function pick(gif: GiphyGif) {
    const chosen = { ...gif, fullUrl: giphyUrlForQuality(gif, quality) };
    if (onSelect) {
      onSelect(chosen);
    } else if (onPick) {
      onPick(chosen);
    }
  }

  function toggleFavorite(gif: GiphyGif, e: MouseEvent) {
    e.stopPropagation();
    toggleGifFavorite(gif);
  }

  function onDocumentPointerDown(e: PointerEvent) {
    const target = e.target;
    if (!(target instanceof Element)) return;
    if (target.closest('.gif-picker-root')) return;
    // Açma/kapama düğmesi kendi tıklamasıyla yönetilir.
    if (target.closest('[data-gif-toggle]')) return;
    close();
  }

  function onDocumentKeyDown(e: KeyboardEvent) {
    if (e.key !== 'Escape') return;
    e.preventDefault();
    close();
  }

  onMount(() => {
    ensureGifFavoritesLoaded();
    document.addEventListener('pointerdown', onDocumentPointerDown, true);
    document.addEventListener('keydown', onDocumentKeyDown);
    void loadPage(true);
  });

  onDestroy(() => {
    document.removeEventListener('pointerdown', onDocumentPointerDown, true);
    document.removeEventListener('keydown', onDocumentKeyDown);
    if (searchDebounce) {
      clearTimeout(searchDebounce);
      searchDebounce = null;
    }
  });
</script>

<div
  class="gif-picker-root"
  class:is-portaled={isPortaled}
  style={portalStyle}
  use:portal={isPortaled}
  role="dialog"
  aria-label="GIF seçici"
>
  <div class="gif-picker-header">
    <input
      class="gif-picker-search"
      type="search"
      placeholder="GIF ara..."
      aria-label="GIF ara"
      autocomplete="off"
      bind:value={query}
      oninput={onSearchInput}
    />
  </div>

  <div class="gif-picker-tabs" role="tablist" aria-label="GIF sekmeleri">
    <button
      type="button"
      role="tab"
      aria-selected={tab === 'trending'}
      class:active={tab === 'trending'}
      onclick={() => switchTab('trending')}
    >Trendler</button>
    <button
      type="button"
      role="tab"
      aria-selected={tab === 'favorites'}
      class:active={tab === 'favorites'}
      onclick={() => switchTab('favorites')}
    >Favoriler</button>
  </div>

  {#if !configured}
    <div class="gif-picker-empty">GIPHY anahtarı yapılandırılmamış</div>
  {:else if tab === 'favorites' && favorites.length === 0}
    <div class="gif-picker-empty">Henüz favori GIF yok</div>
  {:else}
    <div
      class="gif-picker-scroll"
      onscroll={onGridScroll}
      role="group"
      aria-label={tab === 'favorites' ? 'Favori GIFler' : 'GIF sonuçları'}
    >
      <div class="gif-picker-masonry">
        {#each masonryColumns as col, colIdx (colIdx)}
          <div class="gif-picker-col">
            {#each col as gif (gif.id)}
              {@const aspectStyle = gifTileAspectStyle(gif)}
              <div
                class="gif-tile"
                class:natural-height={!aspectStyle}
                style={aspectStyle}
                role="button"
                tabindex="0"
                aria-label={gif.title || 'GIF'}
                onclick={() => pick(gif)}
                onkeydown={(e) => {
                  if (e.key === 'Enter' || e.key === ' ') {
                    e.preventDefault();
                    pick(gif);
                  }
                }}
              >
                <img src={gif.previewUrl} alt={gif.title || 'GIF'} loading="lazy" decoding="async" />
                <button
                  type="button"
                  class="gif-star"
                  class:on={isFavorite(gif.id)}
                  aria-pressed={isFavorite(gif.id)}
                  title={isFavorite(gif.id) ? 'Favorilerden çıkar' : 'Favorilere ekle'}
                  aria-label={isFavorite(gif.id) ? 'Favorilerden çıkar' : 'Favorilere ekle'}
                  onclick={(e) => toggleFavorite(gif, e)}
                >★</button>
              </div>
            {/each}
          </div>
        {/each}
      </div>

      {#if tab === 'trending'}
        {#if loading}
          <div class="gif-picker-status">
            <span class="gif-spinner" aria-hidden="true"></span>
          </div>
        {:else if error}
          <div class="gif-picker-status error">
            <span>{error}</span>
            <button type="button" class="gif-more" onclick={() => loadPage(true)}>Tekrar dene</button>
          </div>
        {:else if visibleGifs.length === 0}
          <div class="gif-picker-status">Sonuç bulunamadı</div>
        {:else if loadingMore}
          <div class="gif-picker-status">
            <span class="gif-spinner" aria-hidden="true"></span>
          </div>
        {:else if hasMore}
          <button type="button" class="gif-more gif-more-block" onclick={() => loadPage(false)}>
            Daha Fazla Yükle
          </button>
        {/if}
      {/if}
    </div>
  {/if}

  <div class="gif-picker-footer">Powered by GIPHY</div>
</div>

<style>
  .gif-picker-root {
    position: absolute;
    bottom: calc(100% + 8px);
    right: 0;
    width: 380px;
    height: 420px;
    display: flex;
    flex-direction: column;
    z-index: var(--z-popover);
    background: #14181f;
    border: 1px solid #252b36;
    border-radius: 12px;
    box-shadow: 0 16px 40px rgba(0, 0, 0, 0.55);
    overflow: hidden;
  }

  .gif-picker-root.is-portaled {
    position: fixed;
    right: auto;
    z-index: var(--z-tooltip);
  }

  .gif-picker-header {
    padding: 10px;
    border-bottom: 1px solid #1e2430;
    flex-shrink: 0;
  }

  .gif-picker-search {
    width: 100%;
    box-sizing: border-box;
    padding: 7px 10px;
    background: #0e1116;
    border: 1px solid #1e2430;
    border-radius: 8px;
    color: #e5e7eb;
    font-size: 12px;
    font-family: inherit;
    outline: none;
    transition: border-color 0.15s ease;
  }

  .gif-picker-search::placeholder {
    color: #6b7280;
  }

  .gif-picker-search:focus {
    border-color: #10b981;
  }

  .gif-picker-tabs {
    display: flex;
    gap: 4px;
    padding: 0 10px;
    border-bottom: 1px solid #1e2430;
    flex-shrink: 0;
  }

  .gif-picker-tabs button {
    background: none;
    border: none;
    border-bottom: 2px solid transparent;
    padding: 8px 10px;
    font-size: 12px;
    font-weight: 600;
    font-family: inherit;
    color: #9ca3af;
    cursor: pointer;
    transition: color 0.15s ease, border-color 0.15s ease;
  }

  .gif-picker-tabs button:hover {
    color: #e5e7eb;
  }

  .gif-picker-tabs button.active {
    color: #10b981;
    border-bottom-color: #10b981;
  }

  .gif-picker-scroll {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    padding: 10px;
    box-sizing: border-box;
  }

  .gif-picker-masonry {
    display: flex;
    align-items: flex-start;
    gap: 8px;
  }

  .gif-picker-col {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 8px;
  }

  .gif-tile {
    position: relative;
    width: 100%;
    border-radius: 8px;
    overflow: hidden;
    background: #0e1116;
    flex-shrink: 0;
    cursor: pointer;
    outline: none;
  }

  .gif-tile img {
    width: 100%;
    height: 100%;
    object-fit: cover;
    display: block;
  }

  .gif-tile.natural-height img {
    height: auto;
    object-fit: contain;
  }

  .gif-tile:focus-visible {
    box-shadow: 0 0 0 2px #10b981;
  }

  .gif-star {
    position: absolute;
    top: 4px;
    right: 4px;
    width: 22px;
    height: 22px;
    display: flex;
    align-items: center;
    justify-content: center;
    padding: 0;
    font-size: 12px;
    line-height: 1;
    color: #9ca3af;
    background: rgba(14, 17, 22, 0.82);
    border: 1px solid #252b36;
    border-radius: 6px;
    cursor: pointer;
    opacity: 0;
    transition: opacity 0.15s ease, color 0.15s ease, border-color 0.15s ease;
  }

  .gif-tile:hover .gif-star,
  .gif-tile:focus-within .gif-star,
  .gif-star.on {
    opacity: 1;
  }

  .gif-star.on {
    color: #10b981;
    border-color: #10b981;
  }

  .gif-star:hover {
    color: #10b981;
    border-color: #10b981;
  }

  .gif-picker-status {
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: 8px;
    padding: 12px;
    font-size: 11px;
    color: #9ca3af;
    text-align: center;
  }

  .gif-picker-status.error {
    color: #f87171;
  }

  .gif-spinner {
    width: 16px;
    height: 16px;
    border: 2px solid #252b36;
    border-top-color: #10b981;
    border-radius: 50%;
    animation: gif-spin 0.7s linear infinite;
  }

  .gif-more {
    padding: 4px 10px;
    font-size: 11px;
    font-weight: 600;
    font-family: inherit;
    color: #9ca3af;
    background: transparent;
    border: 1px solid #252b36;
    border-radius: 6px;
    cursor: pointer;
    transition: color 0.15s ease, border-color 0.15s ease;
  }

  .gif-more:hover {
    color: #10b981;
    border-color: #10b981;
  }

  .gif-more-block {
    display: block;
    margin-top: 8px;
    width: 100%;
    box-sizing: border-box;
    padding: 7px 10px;
  }

  .gif-picker-empty {
    flex: 1;
    display: flex;
    align-items: center;
    justify-content: center;
    padding: 20px;
    font-size: 12px;
    color: #9ca3af;
    text-align: center;
  }

  .gif-picker-footer {
    flex-shrink: 0;
    padding: 6px 10px;
    border-top: 1px solid #1e2430;
    font-size: 10px;
    color: #6b7280;
    text-align: right;
  }

  @keyframes gif-spin {
    to { transform: rotate(360deg); }
  }
</style>
