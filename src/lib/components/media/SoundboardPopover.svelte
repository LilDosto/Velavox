<script lang="ts">
  import { onMount, onDestroy } from 'svelte';
  import Icon from '../ui/Icon.svelte';
  import { toastStore } from '$lib/stores/notifications';
  import { humanizeError } from '$lib/utils/humanizeError';
  import { resolveFullscreenPortalTarget } from '$lib/utils/fullscreenPortal';
  import { mediaStore } from '$lib/stores/media';
  import {
    addCustomSound,
    initSoundboard,
    playExternal,
    removeCustomSound,
    setSoundboardVolume,
    soundboardState,
    soundboardFavorites,
    soundboardStats,
    stopAllSoundboardAudio,
    toggleSoundboardFavorite,
    triggerCustom,
    type ExternalSound,
  } from '$lib/stores/soundboard';
  import { fetchBest, fetchTrending, searchSounds, type MyInstantsSound } from '$lib/utils/myinstants';

  interface Props {
    open: boolean;
    onclose?: () => void;
    align?: 'start' | 'center' | 'end';
  }
  let { open, onclose, align = 'start' }: Props = $props();

  type Tab = 'top' | 'favorites' | 'trending' | 'custom';
  const board = $derived($soundboardState);
  const stats = $derived($soundboardStats);
  const favorites = $derived($soundboardFavorites);
  const inCall = $derived($mediaStore.isInCall);

  let tab = $state<Tab>('top');
  let query = $state('');
  let searching = $state(false);
  let loading = $state(false);
  let error = $state<string | null>(null);
  let trending: MyInstantsSound[] = $state([]);
  let best: MyInstantsSound[] = $state([]);
  let results: MyInstantsSound[] = $state([]);
  let fileInput = $state<HTMLInputElement | null>(null);
  let adding = $state(false);
  let searchTimer: ReturnType<typeof setTimeout> | null = null;
  let popStyle = $state('');
  let activeId = $state<string | null>(null);

  $effect(() => {
    if (!open) return;
    const place = () => {
      const btn = document.querySelector<HTMLElement>('[data-soundboard-trigger][aria-expanded="true"]')
        ?? document.querySelector<HTMLElement>('[data-soundboard-trigger]');
      if (!btn) return;
      const r = btn.getBoundingClientRect();
      const width = Math.min(460, window.innerWidth - 24);
      const left = Math.max(12, Math.min(r.left + r.width / 2 - width / 2, window.innerWidth - width - 12));
      const bottom = Math.max(12, Math.min(window.innerHeight - r.top + 10, window.innerHeight - 80));
      popStyle = `left:${Math.round(left)}px; bottom:${Math.round(bottom)}px; width:${Math.round(width)}px;`;
    };
    const onDocMouseDown = (e: MouseEvent) => {
      if (!onclose) return;
      const target = e.target as Element | null;
      if (target?.closest?.('[data-popover-root], [data-soundboard-trigger]')) return;
      onclose();
    };
    place();
    window.addEventListener('resize', place);
    document.addEventListener('fullscreenchange', place);
    document.addEventListener('mousedown', onDocMouseDown);
    return () => {
      window.removeEventListener('resize', place);
      document.removeEventListener('fullscreenchange', place);
      document.removeEventListener('mousedown', onDocMouseDown);
    };
  });

  onMount(() => {
    initSoundboard();
    void loadTab('top');
    void loadTab('trending');
  });
  onDestroy(() => { if (searchTimer) clearTimeout(searchTimer); });

  async function loadTab(next: Tab) {
    if (next === 'top' && best.length === 0) {
      loading = true;
      try { best = await fetchBest(); } catch (e) { error = humanizeError(e, 'Sesler yüklenemedi.'); } finally { loading = false; }
    }
    if (next === 'trending' && trending.length === 0) {
      loading = true;
      try { trending = await fetchTrending(); } catch (e) { error = humanizeError(e, 'Sesler yüklenemedi.'); } finally { loading = false; }
    }
  }

  function selectTab(next: Tab) {
    tab = next;
    error = null;
    if (next === 'top' || next === 'trending') void loadTab(next);
  }

  let activeClearTimer: ReturnType<typeof setTimeout> | null = null;
  function markPlaying(id: string) {
    activeId = id;
    if (activeClearTimer) clearTimeout(activeClearTimer);
    activeClearTimer = setTimeout(() => {
      if (activeId === id) activeId = null;
    }, 5200);
  }

  function onSearchInput(value: string) {
    query = value;
    if (searchTimer) clearTimeout(searchTimer);
    if (!value.trim()) { results = []; searching = false; return; }
    searching = true;
    searchTimer = setTimeout(async () => {
      try { results = await searchSounds(value.trim()); error = null; } catch (e) { error = humanizeError(e, 'Arama yapılamadı.'); } finally { searching = false; }
    }, 300);
  }

  function play(sound: ExternalSound) {
    if (!inCall) { toastStore.warning('Ses tahtası için önce sesli kanala katıl.'); return; }
    markPlaying(sound.id);
    void playExternal(sound);
  }

  function isFavorite(id: string): boolean {
    return favorites.some((f) => f.id === id);
  }

  function toggleFavorite(sound: ExternalSound) {
    toggleSoundboardFavorite(sound.id, sound.name, sound.url);
  }

  function openFilePicker() { fileInput?.click(); }

  async function onFilePicked(event: Event) {
    const input = event.currentTarget as HTMLInputElement;
    const file = input.files?.[0];
    input.value = '';
    if (!file) return;
    adding = true;
    try {
      const result = await addCustomSound(file);
      if (result.ok) toastStore.success(`"${result.sound.name}" eklendi.`);
      else toastStore.error(result.error);
    } finally { adding = false; }
  }

  function topList(): ExternalSound[] {
    const merged = new Map<string, ExternalSound>();
    for (const item of [...best, ...trending]) merged.set(item.id, item);
    return [...merged.values()].sort((a, b) => (stats[b.id]?.count ?? 0) - (stats[a.id]?.count ?? 0));
  }

  const activeList = $derived(
    query.trim()
      ? results
      : tab === 'top'
        ? topList()
        : tab === 'trending'
          ? trending
          : tab === 'favorites'
            ? favorites
            : []
  );
  function portalToOverlay(node: HTMLElement) {
    if (typeof document === 'undefined') return {};
    const mountToTarget = () => {
      const target = resolveFullscreenPortalTarget(document);
      if (target && node.parentNode !== target) {
        target.appendChild(node);
      }
    };
    mountToTarget();
    document.addEventListener('fullscreenchange', mountToTarget);
    return {
      destroy() {
        document.removeEventListener('fullscreenchange', mountToTarget);
        node.remove();
      },
    };
  }
</script>

{#if open}
  <div
    use:portalToOverlay
    class="sb"
    style={popStyle}
    class:center={align === 'center'}
    class:end={align === 'end'}
    role="dialog"
    aria-label="Ses Tahtası"
    tabindex="-1"
    data-popover-root
    onmousedown={(e) => e.stopPropagation()}
  >
    <div class="sb-top">
      <div class="sb-searchbox">
        <Icon name="search" size={15} />
        <input
          type="search"
          placeholder="Ses ara..."
          value={query}
          oninput={(e) => onSearchInput((e.currentTarget as HTMLInputElement).value)}
        />
        {#if searching}<span class="sb-spin"></span>{/if}
      </div>
      <button type="button" class="sb-iconbtn" class:on={activeId !== null} title="Çalan sesi durdur" aria-label="Durdur" onclick={() => { stopAllSoundboardAudio(); activeId = null; if (activeClearTimer) clearTimeout(activeClearTimer); }}>
        <Icon name="square" size={13} />
      </button>
      <button type="button" class="sb-iconbtn" title="Kapat" aria-label="Kapat" onclick={onclose}>
        <Icon name="x" size={15} />
      </button>
    </div>

    {#if !query.trim()}
      <div class="sb-tabs" role="tablist">
        <button class="sb-tab" class:active={tab === 'top'} onclick={() => selectTab('top')}>Popüler</button>
        <button class="sb-tab" class:active={tab === 'favorites'} onclick={() => selectTab('favorites')}>Favoriler</button>
        <button class="sb-tab" class:active={tab === 'trending'} onclick={() => selectTab('trending')}>Trendler</button>
        <button class="sb-tab" class:active={tab === 'custom'} onclick={() => selectTab('custom')}>Özel</button>
      </div>
    {/if}

    <div class="sb-body">
      {#if tab === 'custom' && !query.trim()}
        <button type="button" class="sb-add" onclick={openFilePicker} disabled={adding}>
          <Icon name="plus" size={14} /> {adding ? 'Ekleniyor...' : 'Özel Ses Ekle'}
        </button>
        <div class="sb-grid">
          {#each board.custom as sound (sound.id)}
            <div class="sb-card" class:playing={activeId === sound.id}>
              <button class="sb-card-btn" onclick={() => { if (!inCall) return; markPlaying(sound.id); void triggerCustom(sound.id); }} title={sound.name}>
                <span class="sb-label">{sound.name}</span>
              </button>
              <button class="sb-star" class:on={stats[sound.id]?.favorite} title="Favori" onclick={() => toggleSoundboardFavorite(sound.id, sound.name, '')}>★</button>
              <button class="sb-del" title="Kaldır" onclick={() => removeCustomSound(sound.id)}>×</button>
            </div>
          {/each}
        </div>
        {#if board.custom.length === 0}<div class="sb-empty">Henüz özel ses eklenmedi.</div>{/if}
      {:else if error && (query.trim() || tab === 'top' || tab === 'trending')}
        <div class="sb-empty">{error}</div>
      {:else if (loading || searching) && tab !== 'favorites'}
        <div class="sb-empty">Yükleniyor...</div>
      {:else if activeList.length === 0}
        <div class="sb-empty">{tab === 'favorites' && !query.trim() ? 'Henüz favori ses yok.' : 'Sonuç bulunamadı.'}</div>
      {:else}
        <div class="sb-grid">
          {#each activeList as sound (sound.id)}
            <div class="sb-card" class:playing={activeId === sound.id}>
              <button class="sb-card-btn" onclick={() => play(sound)} title={sound.name}>
                <span class="sb-label">{sound.name}</span>
              </button>
              <button class="sb-star" class:on={isFavorite(sound.id)} title="Favori" onclick={() => toggleFavorite(sound)}>★</button>
            </div>
          {/each}
        </div>
      {/if}
    </div>

    <div class="sb-footer">
      <button type="button" class="sb-volicon" onclick={() => setSoundboardVolume(board.volume > 0 ? 0 : 0.8)} aria-label="Sesi aç/kapat">
        <Icon name={board.volume === 0 ? 'volume-x' : 'volume'} size={14} />
      </button>
      <input type="range" min="0" max="100" value={Math.round(board.volume * 100)}
        aria-label="Ses seviyesi"
        oninput={(e) => setSoundboardVolume(Number((e.currentTarget as HTMLInputElement).value) / 100)} />
      <b>%{Math.round(board.volume * 100)}</b>
    </div>
    <input bind:this={fileInput} type="file" accept=".mp3,.wav,audio/mpeg,audio/wav" hidden onchange={onFilePicked} />
  </div>
{/if}

<style>
  .sb {
    position: fixed;
    z-index: var(--z-dropdown);
    width: min(490px, calc(100vw - 24px));
    max-height: min(560px, calc(100vh - 100px));
    display: flex;
    flex-direction: column;
    background: #14161c;
    border: 1px solid rgba(255,255,255,0.07);
    border-radius: 12px;
    box-shadow: 0 22px 55px rgba(0,0,0,0.55);
    overflow: hidden;
    color: #e2e8f0;
  }
  .sb.center, .sb.end { left: 0; transform: none; }
  .sb-top {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 12px 14px 8px;
  }
  .sb-searchbox {
    position: relative;
    flex: 1;
    display: flex;
    align-items: center;
    height: 38px;
    padding: 0 12px 0 36px;
    border-radius: 8px;
    background: #0c0e13;
    border: 1px solid rgba(255,255,255,0.08);
    color: #64748b;
  }
  .sb-searchbox :global(svg) { position: absolute; left: 12px; }
  .sb-searchbox input {
    width: 100%;
    height: 100%;
    border: 0;
    outline: 0;
    background: transparent;
    color: #f1f5f9;
    font-size: 13.5px;
  }
  .sb-spin {
    width: 13px; height: 13px; border-radius: 50%;
    border: 2px solid #2f3745; border-top-color: #10b981;
    animation: sbspin .8s linear infinite;
  }
  .sb-iconbtn {
    width: 38px; height: 38px; flex: 0 0 38px;
    display: inline-flex; align-items: center; justify-content: center;
    padding: 0; border: 0; border-radius: 8px;
    background: #0c0e13; color: #94a3b8; cursor: pointer;
  }
  .sb-iconbtn:hover { background: #1b1f28; color: #f8fafc; }
  .sb-iconbtn.on { color: #34d399; background: rgba(16,185,129,0.12); }
  .sb-tabs {
    display: flex; align-items: center; gap: 4px;
    padding: 2px 14px 8px;
  }
  .sb-tab {
    padding: 5px 10px; border: none; border-radius: 6px;
    background: transparent; color: #94a3b8;
    font-size: 12px; font-weight: 500; cursor: pointer;
  }
  .sb-tab:hover { color: #e2e8f0; }
  .sb-tab.active { background: rgba(255,255,255,0.1); color: #fff; }
  .sb-body { flex: 1; min-height: 0; display: flex; flex-direction: column; overflow-y: auto; }
  .sb-grid {
    display: grid; grid-template-columns: repeat(3, minmax(0, 1fr));
    gap: 8px; padding: 6px 14px 12px;
  }
  .sb-card {
    position: relative;
    min-height: 54px;
    border-radius: 8px;
    background: #1e212a;
    transition: background .12s, transform .08s;
  }
  .sb-card:hover { background: #282c38; }
  .sb-card:active { transform: scale(0.97); }
  .sb-card.playing {
    background: rgba(16,185,129,0.2);
    box-shadow: inset 0 0 0 1.5px rgba(16,185,129,0.75);
    color: #ecfdf5;
  }
  .sb-card-btn {
    width: 100%;
    min-height: 54px;
    display: flex; align-items: center; justify-content: center;
    padding: 8px 10px;
    border: 0; border-radius: 8px; background: transparent;
    color: inherit; font-size: 12.5px; font-weight: 500;
    line-height: 1.25; text-align: center; cursor: pointer;
  }
  .sb-label {
    display: -webkit-box;
    -webkit-line-clamp: 2;
    -webkit-box-orient: vertical;
    line-clamp: 2;
    overflow: hidden;
    word-break: break-word;
  }
  .sb-star {
    position: absolute; top: 4px; right: 5px;
    padding: 0; border: 0; background: none;
    font-size: 11px; line-height: 1; color: #fbbf24;
    opacity: 0; cursor: pointer; transition: opacity .12s;
  }
  .sb-card:hover .sb-star, .sb-star.on { opacity: 1; }
  .sb-star:not(.on) { color: #64748b; }
  .sb-del {
    position: absolute; bottom: 3px; right: 5px;
    padding: 0; border: 0; background: none;
    font-size: 12px; color: #64748b; opacity: 0; cursor: pointer;
  }
  .sb-card:hover .sb-del { opacity: 1; }
  .sb-del:hover { color: #ef4444; }
  .sb-add {
    display: flex; align-items: center; justify-content: center; gap: 6px;
    margin: 0 14px 8px; height: 36px;
    border: 1px dashed rgba(255,255,255,0.12); border-radius: 8px;
    background: transparent; color: #94a3b8;
    font-size: 12px; cursor: pointer;
  }
  .sb-add:hover { border-color: rgba(16,185,129,0.55); color: #34d399; }
  .sb-empty { padding: 28px 14px; text-align: center; font-size: 12px; color: #64748b; }
  .sb-footer {
    display: flex; align-items: center; gap: 10px;
    padding: 10px 14px;
    background: #111318;
    border-top: 1px solid rgba(255,255,255,0.06);
  }
  .sb-volicon {
    width: 24px; height: 24px; padding: 0; border: 0;
    background: transparent; color: #94a3b8; cursor: pointer;
    display: inline-flex; align-items: center; justify-content: center;
  }
  .sb-volicon:hover { color: #34d399; }
  .sb-footer input[type='range'] { flex: 1; accent-color: #10b981; height: 3px; }
  .sb-footer b { flex: 0 0 34px; font-family: ui-monospace, monospace; font-size: 11px; color: #cbd5e1; text-align: right; }
  @keyframes sbspin { to { transform: rotate(360deg); } }
</style>


