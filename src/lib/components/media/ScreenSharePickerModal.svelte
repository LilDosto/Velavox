<script lang="ts">
  import { onDestroy, onMount } from 'svelte';
  import Icon from '$lib/components/ui/Icon.svelte';
  import { nativeMediaApi } from '$lib/api/tauri';
  import { uiStore } from '$lib/stores/ui';
  import { mediaStore } from '$lib/stores/media';
  import {
    loadScreenShareQuality,
    saveScreenShareQuality,
    resolveAudioModeForSource,
    resolutionToCapture,
    type CaptureSourceKind,
    type NativeCaptureSelection,
    type NativeCaptureSource,
    type NativeMediaCapabilities,
    type ScreenShareAudioMode,
    type ScreenShareCodecPref,
    type ScreenShareFps,
    type ScreenShareQuality,
    type ScreenShareResolution,
  } from '$lib/utils/screenShareQuality';

  const RESOLUTIONS: Array<{ value: ScreenShareResolution; label: string }> = [
    { value: '480p', label: '480p' },
    { value: '720p', label: '720p' },
    { value: '1080p', label: '1080p' },
    { value: 'source', label: 'Kaynak' },
  ];
  const FPS_OPTIONS: ScreenShareFps[] = [15, 30, 60];
  const CODEC_OPTIONS: Array<{ value: ScreenShareCodecPref; label: string }> = [
    { value: 'auto', label: 'Otomatik' },
    { value: 'av1', label: 'AV1' },
    { value: 'vp9', label: 'VP9' },
    { value: 'h264', label: 'H.264' },
  ];

  let overlayEl = $state<HTMLDivElement | null>(null);
  let overlayMouseDown = false;
  let activeTab = $state<CaptureSourceKind>('window');
  let loading = $state(true);
  let loadError = $state<string | null>(null);
  let monitors = $state<NativeCaptureSource[]>([]);
  let windows = $state<NativeCaptureSource[]>([]);
  let caps = $state<NativeMediaCapabilities | null>(null);
  let wgcSupported = $state(false);
  let processLoopbackSupported = $state(true);
  let selectedId = $state<string | null>(null);
  let quality = $state<ScreenShareQuality>(loadScreenShareQuality());
  let starting = $state(false);
  let cleanedUp = false;
  let fetchGen = 0;

  const currentList = $derived(activeTab === 'window' ? windows : monitors);
  const selectedSource = $derived(
    [...windows, ...monitors].find((s) => s.id === selectedId) ?? null
  );
  const effectiveAudioMode = $derived<ScreenShareAudioMode>(
    resolveAudioModeForSource(selectedSource?.kind ?? activeTab, quality)
  );
  const hwCapBadge = $derived.by(() => {
    const parts: string[] = [];
    if (caps?.hw_encoders?.av1?.length) parts.push('AV1 HW');
    else if (caps?.hw_encoders?.vp9?.length) parts.push('VP9 HW');
    else if (caps?.hw_encoders?.h264?.length) parts.push('H.264 HW');
    if (wgcSupported || caps?.wgc_supported) parts.push('WGC');
    return parts.join(' · ');
  });

  function hasHwCodec(codec: ScreenShareCodecPref): boolean {
    if (!caps?.hw_encoders) return false;
    if (codec === 'av1') return caps.hw_encoders.av1.length > 0;
    if (codec === 'vp9') return caps.hw_encoders.vp9.length > 0;
    if (codec === 'h264') return caps.hw_encoders.h264.length > 0;
    return false;
  }

  function releasePreviews() {
    if (cleanedUp) return;
    cleanedUp = true;
    fetchGen++;
    monitors = [];
    windows = [];
    void nativeMediaApi.releasePreviewResources().catch(() => {});
  }

  function closeModal() {
    releasePreviews();
    uiStore.closeModal();
  }

  function patchQuality(partial: Partial<ScreenShareQuality>) {
    const next: ScreenShareQuality = { ...quality, ...partial };
    quality = next;
    saveScreenShareQuality(next);
  }

  function selectAudioMode(mode: ScreenShareAudioMode) {
    const targetKind = selectedSource?.kind ?? activeTab;
    if (targetKind === 'window') {
      patchQuality({ windowAudioMode: mode, audio: mode !== 'none' });
    } else {
      const m = mode === 'none' ? 'none' : 'system';
      patchQuality({ monitorAudioMode: m, audio: m !== 'none' });
    }
  }

  function selectTab(tab: CaptureSourceKind) {
    activeTab = tab;
    const list = tab === 'window' ? windows : monitors;
    if (!list.some((s) => s.id === selectedId)) {
      selectedId = list[0]?.id ?? null;
    }
  }

  function selectSource(src: NativeCaptureSource) {
    selectedId = src.id;
    activeTab = src.kind;
  }

  async function refreshSources(autoPickTab = false) {
    const myGen = ++fetchGen;
    loading = true;
    loadError = null;
    try {
      const [sourceList, probedCaps] = await Promise.all([
        nativeMediaApi.listSources(true),
        caps ? Promise.resolve(caps) : nativeMediaApi.probeCapabilities().catch(() => null),
      ]);
      if (cleanedUp || myGen !== fetchGen) return;

      monitors = sourceList.monitors;
      windows = sourceList.windows;
      wgcSupported = sourceList.wgc_supported;
      processLoopbackSupported = sourceList.process_loopback_supported;
      if (probedCaps) caps = probedCaps;

      if (autoPickTab) {
        activeTab = windows.length > 0 ? 'window' : 'monitor';
      }
      const preferred = activeTab === 'window' ? windows : monitors;
      const all = [...windows, ...monitors];
      if (!all.some((s) => s.id === selectedId)) {
        selectedId = preferred[0]?.id ?? all[0]?.id ?? null;
        if (selectedId && monitors.some((m) => m.id === selectedId)) activeTab = 'monitor';
      }
    } catch (err) {
      if (cleanedUp || myGen !== fetchGen) return;
      loadError = err instanceof Error ? err.message : 'Ekran ve pencereler listelenemedi.';
    } finally {
      if (!cleanedUp && myGen === fetchGen) loading = false;
    }
  }

  async function startSelectedShare() {
    const src = selectedSource;
    if (!src || starting) return;
    starting = true;

    const audioMode = resolveAudioModeForSource(src.kind, quality);
    const savedQuality: ScreenShareQuality = {
      ...quality,
      audio: audioMode !== 'none',
    };
    saveScreenShareQuality(savedQuality);

    const selection: NativeCaptureSelection = {
      id: src.id,
      kind: src.kind,
      title: src.title,
      processName: src.process_name,
      pid: src.pid,
      width: src.width,
      height: src.height,
      audioMode,
    };

    releasePreviews();
    uiStore.closeModal();

    try {
      await mediaStore.startScreenShare({
        resolution: resolutionToCapture(savedQuality.resolution),
        frameRate: savedQuality.fps,
        audio: audioMode !== 'none',
        nativeSource: selection,
      });
    } catch {
      /* mediaStore already displays a toast error */
    }
  }

  function mountToPortalTarget() {
    if (!overlayEl || typeof document === 'undefined') return;
    const target = (document.fullscreenElement as HTMLElement | null) ?? document.body;
    if (overlayEl.parentElement !== target) {
      target.appendChild(overlayEl);
    }
  }

  function onKeyDown(e: KeyboardEvent) {
    if (e.key === 'Escape') {
      e.preventDefault();
      e.stopPropagation();
      closeModal();
    }
  }

  onMount(() => {
    mountToPortalTarget();
    document.addEventListener('fullscreenchange', mountToPortalTarget);
    window.addEventListener('keydown', onKeyDown, true);
    void refreshSources(true);
  });

  onDestroy(() => {
    document.removeEventListener('fullscreenchange', mountToPortalTarget);
    window.removeEventListener('keydown', onKeyDown, true);
    overlayEl?.remove();
    releasePreviews();
  });
</script>

<div
  bind:this={overlayEl}
  class="ssp-overlay"
  role="presentation"
  onmousedown={(e) => {
    overlayMouseDown = e.target === overlayEl;
  }}
  onclick={(e) => {
    if (e.target === overlayEl && overlayMouseDown) closeModal();
    overlayMouseDown = false;
  }}
>
  <div class="ssp-dialog" role="dialog" aria-modal="true" aria-label="Ekran Paylaşımı">
    <header class="ssp-header">
      <div class="ssp-title-wrap">
        <div class="ssp-title-icon">
          <Icon name="monitor" size={18} />
        </div>
        <div>
          <h2 class="ssp-title">Ekran Paylaşımı</h2>
          <p class="ssp-subtitle">Paylaşacağın pencereyi veya ekranı seç</p>
        </div>
        {#if hwCapBadge}
          <span class="ssp-hw-badge">{hwCapBadge}</span>
        {/if}
      </div>
      <div class="ssp-header-actions">
        <button
          type="button"
          class="ssp-icon-btn"
          title="Önizlemeleri yenile"
          aria-label="Önizlemeleri yenile"
          disabled={loading}
          onclick={() => void refreshSources(false)}
        >
          <svg
            width="16"
            height="16"
            viewBox="0 0 24 24"
            fill="none"
            stroke="currentColor"
            stroke-width="2"
            stroke-linecap="round"
            stroke-linejoin="round"
            class:ssp-spin={loading}
            aria-hidden="true"
          >
            <path d="M21 12a9 9 0 1 1-2.64-6.36" />
            <polyline points="21 3 21 9 15 9" />
          </svg>
        </button>
        <button
          type="button"
          class="ssp-icon-btn"
          title="Kapat"
          aria-label="Kapat"
          onclick={closeModal}
        >
          <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" aria-hidden="true">
            <path d="M6 6l12 12M18 6 6 18" />
          </svg>
        </button>
      </div>
    </header>

    <div class="ssp-tabs" role="tablist" aria-label="Paylaşım kaynağı türü">
      <button
        type="button"
        role="tab"
        class="ssp-tab"
        class:active={activeTab === 'window'}
        aria-selected={activeTab === 'window'}
        onclick={() => selectTab('window')}
      >
        Uygulamalar
        <span class="ssp-tab-count">{windows.length}</span>
      </button>
      <button
        type="button"
        role="tab"
        class="ssp-tab"
        class:active={activeTab === 'monitor'}
        aria-selected={activeTab === 'monitor'}
        onclick={() => selectTab('monitor')}
      >
        Ekranlar
        <span class="ssp-tab-count">{monitors.length}</span>
      </button>
    </div>

    <div class="ssp-grid-area">
      {#if loading && currentList.length === 0}
        <div class="ssp-grid">
          {#each [1, 2, 3, 4, 5, 6] as i (i)}
            <div class="ssp-card ssp-skeleton">
              <div class="ssp-thumb ssp-shimmer"></div>
              <div class="ssp-skel-line ssp-shimmer"></div>
              <div class="ssp-skel-line short ssp-shimmer"></div>
            </div>
          {/each}
        </div>
      {:else if loadError}
        <div class="ssp-empty">
          <p>{loadError}</p>
          <button type="button" class="ssp-btn-secondary" onclick={() => void refreshSources(false)}>
            Tekrar Dene
          </button>
        </div>
      {:else if currentList.length === 0}
        <div class="ssp-empty">
          <p>
            {activeTab === 'window'
              ? 'Paylaşılabilir açık uygulama veya oyun penceresi bulunamadı.'
              : 'Paylaşılabilir ekran bulunamadı.'}
          </p>
        </div>
      {:else}
        <div class="ssp-grid">
          {#each currentList as src (src.id)}
            <button
              type="button"
              class="ssp-card"
              class:selected={selectedId === src.id}
              onclick={() => selectSource(src)}
              ondblclick={() => {
                selectSource(src);
                void startSelectedShare();
              }}
            >
              <div class="ssp-thumb">
                {#if src.thumbnail_data_url}
                  <img src={src.thumbnail_data_url} alt={src.title} draggable="false" />
                {:else}
                  <div class="ssp-thumb-fallback">
                    <Icon name="monitor" size={24} />
                    <span>{src.is_minimized ? 'Küçültülmüş' : 'Önizleme yok'}</span>
                  </div>
                {/if}
                <span class="ssp-res-pill">{src.width}×{src.height}</span>
                {#if selectedId === src.id}
                  <span class="ssp-check" aria-hidden="true">
                    <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="3" stroke-linecap="round" stroke-linejoin="round">
                      <polyline points="20 6 9 17 4 12" />
                    </svg>
                  </span>
                {/if}
              </div>
              <div class="ssp-card-meta">
                <span class="ssp-card-title" title={src.title}>{src.title}</span>
                <span class="ssp-card-sub">
                  {#if src.kind === 'monitor'}
                    {src.is_primary ? 'Ana Ekran' : 'Harici Ekran'}
                  {:else}
                    {src.process_name ?? 'Uygulama'}
                  {/if}
                </span>
              </div>
            </button>
          {/each}
        </div>
      {/if}
    </div>

    <section class="ssp-settings" aria-label="Yayın ayarları">
      <div class="ssp-setting-row">
        <div class="ssp-setting-group">
          <span class="ssp-label">Çözünürlük</span>
          <div class="ssp-seg four">
            {#each RESOLUTIONS as opt (opt.value)}
              <button
                type="button"
                class="ssp-seg-btn"
                class:active={quality.resolution === opt.value}
                aria-pressed={quality.resolution === opt.value}
                onclick={() => patchQuality({ resolution: opt.value })}
              >
                {opt.label}
              </button>
            {/each}
          </div>
        </div>

        <div class="ssp-setting-group">
          <span class="ssp-label">Kare Hızı</span>
          <div class="ssp-seg three">
            {#each FPS_OPTIONS as fps (fps)}
              <button
                type="button"
                class="ssp-seg-btn"
                class:active={quality.fps === fps}
                aria-pressed={quality.fps === fps}
                onclick={() => patchQuality({ fps })}
              >
                {fps} FPS
              </button>
            {/each}
          </div>
        </div>
      </div>

      <div class="ssp-setting-row">
        <div class="ssp-setting-group">
          <span class="ssp-label">İçerik Modu</span>
          <div class="ssp-seg two">
            <button
              type="button"
              class="ssp-seg-btn"
              class:active={(quality.contentHint ?? 'motion') === 'motion'}
              aria-pressed={(quality.contentHint ?? 'motion') === 'motion'}
              onclick={() => patchQuality({ contentHint: 'motion' })}
            >
              Oyun / Akıcı
            </button>
            <button
              type="button"
              class="ssp-seg-btn"
              class:active={quality.contentHint === 'detail'}
              aria-pressed={quality.contentHint === 'detail'}
              onclick={() => patchQuality({ contentHint: 'detail' })}
            >
              Masaüstü / Net Yazı
            </button>
          </div>
        </div>

        <div class="ssp-setting-group">
          <span class="ssp-label">Codec</span>
          <div class="ssp-seg four">
            {#each CODEC_OPTIONS as opt (opt.value)}
              <button
                type="button"
                class="ssp-seg-btn"
                class:active={(quality.codec ?? 'auto') === opt.value}
                aria-pressed={(quality.codec ?? 'auto') === opt.value}
                onclick={() => patchQuality({ codec: opt.value })}
              >
                <span>{opt.label}</span>
                {#if opt.value !== 'auto' && hasHwCodec(opt.value)}
                  <span class="ssp-hw-dot" title="Donanım hızlandırmalı">HW</span>
                {/if}
              </button>
            {/each}
          </div>
        </div>
      </div>

      <div class="ssp-setting-group">
        <span class="ssp-label">
          Ses Kaynağı
          {#if (selectedSource?.kind ?? activeTab) === 'window' && !processLoopbackSupported}
            <span class="ssp-label-note">(Bu Windows sürümünde uygulama izolasyonu yok)</span>
          {/if}
        </span>
        {#if (selectedSource?.kind ?? activeTab) === 'window'}
          <div class="ssp-seg three">
            <button
              type="button"
              class="ssp-seg-btn"
              class:active={effectiveAudioMode === 'app'}
              aria-pressed={effectiveAudioMode === 'app'}
              onclick={() => selectAudioMode('app')}
            >
              Yalnızca bu uygulamanın sesi
            </button>
            <button
              type="button"
              class="ssp-seg-btn"
              class:active={effectiveAudioMode === 'system'}
              aria-pressed={effectiveAudioMode === 'system'}
              onclick={() => selectAudioMode('system')}
            >
              Sistem sesi
            </button>
            <button
              type="button"
              class="ssp-seg-btn"
              class:active={effectiveAudioMode === 'none'}
              aria-pressed={effectiveAudioMode === 'none'}
              onclick={() => selectAudioMode('none')}
            >
              Sessiz
            </button>
          </div>
        {:else}
          <div class="ssp-seg two">
            <button
              type="button"
              class="ssp-seg-btn"
              class:active={effectiveAudioMode === 'system'}
              aria-pressed={effectiveAudioMode === 'system'}
              onclick={() => selectAudioMode('system')}
            >
              Sistem sesi
            </button>
            <button
              type="button"
              class="ssp-seg-btn"
              class:active={effectiveAudioMode === 'none'}
              aria-pressed={effectiveAudioMode === 'none'}
              onclick={() => selectAudioMode('none')}
            >
              Sessiz
            </button>
          </div>
        {/if}
      </div>
    </section>

    <footer class="ssp-footer">
      <div class="ssp-footer-summary">
        {#if selectedSource}
          <span class="ssp-summary-title" title={selectedSource.title}>{selectedSource.title}</span>
          <span class="ssp-summary-meta">
            {quality.resolution === 'source' ? 'Kaynak' : quality.resolution} · {quality.fps} FPS · {quality.contentHint === 'detail' ? 'Net Yazı' : 'Akıcı'}
          </span>
        {:else}
          <span class="ssp-summary-meta">Bir pencere veya ekran seç</span>
        {/if}
      </div>
      <div class="ssp-footer-actions">
        <button type="button" class="ssp-btn-secondary" onclick={closeModal}>
          İptal
        </button>
        <button
          type="button"
          class="ssp-btn-primary"
          disabled={!selectedSource || starting}
          onclick={() => void startSelectedShare()}
        >
          {starting ? 'Başlatılıyor…' : 'Yayını Başlat'}
        </button>
      </div>
    </footer>
  </div>
</div>

<style>
  .ssp-overlay {
    position: fixed;
    inset: 0;
    z-index: calc(var(--z-modal, 1000) + 20);
    background: rgba(5, 8, 13, 0.72);
    backdrop-filter: blur(8px);
    display: flex;
    align-items: center;
    justify-content: center;
    padding: 20px;
    box-sizing: border-box;
  }

  .ssp-dialog {
    width: min(820px, 100%);
    max-height: min(90vh, 780px);
    display: flex;
    flex-direction: column;
    background: #12161f;
    border: 1px solid #262e3d;
    border-radius: 16px;
    box-shadow: 0 28px 64px rgba(0, 0, 0, 0.65);
    overflow: hidden;
    color: #e5e7eb;
  }

  .ssp-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    padding: 16px 20px 12px;
    border-bottom: 1px solid #1f2633;
  }

  .ssp-title-wrap {
    display: flex;
    align-items: center;
    gap: 12px;
    min-width: 0;
  }

  .ssp-title-icon {
    width: 36px;
    height: 36px;
    border-radius: 10px;
    background: rgba(16, 185, 129, 0.14);
    border: 1px solid rgba(16, 185, 129, 0.35);
    color: #34d399;
    display: flex;
    align-items: center;
    justify-content: center;
    flex-shrink: 0;
  }

  .ssp-title {
    margin: 0;
    font-size: 16px;
    font-weight: 700;
    line-height: 1.25;
    color: #f9fafb;
  }

  .ssp-subtitle {
    margin: 2px 0 0;
    font-size: 12px;
    color: #9ca3af;
  }

  .ssp-hw-badge {
    font-size: 11px;
    font-weight: 600;
    letter-spacing: 0.03em;
    padding: 4px 8px;
    border-radius: 999px;
    background: rgba(16, 185, 129, 0.12);
    border: 1px solid rgba(16, 185, 129, 0.35);
    color: #6ee7b7;
    white-space: nowrap;
  }

  .ssp-header-actions {
    display: flex;
    align-items: center;
    gap: 6px;
  }

  .ssp-icon-btn {
    width: 32px;
    height: 32px;
    border-radius: 8px;
    border: 1px solid #262e3d;
    background: #181d28;
    color: #cbd5e1;
    display: flex;
    align-items: center;
    justify-content: center;
    cursor: pointer;
    transition: background-color 0.12s ease, color 0.12s ease, border-color 0.12s ease;
  }

  .ssp-icon-btn:hover:not(:disabled) {
    background: #232a3a;
    color: #ffffff;
  }

  .ssp-icon-btn:disabled {
    opacity: 0.5;
    cursor: default;
  }

  .ssp-spin {
    animation: ssp-rotate 0.8s linear infinite;
  }

  @keyframes ssp-rotate {
    to { transform: rotate(360deg); }
  }

  .ssp-tabs {
    display: flex;
    gap: 8px;
    padding: 12px 20px 0;
  }

  .ssp-tab {
    height: 34px;
    padding: 0 14px;
    border-radius: 9px;
    border: 1px solid transparent;
    background: transparent;
    color: #9ca3af;
    font-size: 13px;
    font-weight: 600;
    display: inline-flex;
    align-items: center;
    gap: 8px;
    cursor: pointer;
    transition: background-color 0.12s ease, color 0.12s ease, border-color 0.12s ease;
  }

  .ssp-tab:hover {
    background: #1a202c;
    color: #e5e7eb;
  }

  .ssp-tab.active {
    background: rgba(16, 185, 129, 0.14);
    border-color: rgba(16, 185, 129, 0.45);
    color: #ffffff;
  }

  .ssp-tab-count {
    font-size: 11px;
    padding: 1px 6px;
    border-radius: 999px;
    background: rgba(255, 255, 255, 0.08);
    color: inherit;
  }

  .ssp-grid-area {
    flex: 1 1 auto;
    min-height: 190px;
    max-height: 340px;
    overflow-y: auto;
    padding: 14px 20px;
  }

  .ssp-grid {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(210px, 1fr));
    gap: 12px;
  }

  .ssp-card {
    appearance: none;
    text-align: left;
    padding: 8px;
    border-radius: 12px;
    border: 1.5px solid #222a38;
    background: #171c26;
    color: inherit;
    cursor: pointer;
    display: flex;
    flex-direction: column;
    gap: 8px;
    transition: border-color 0.14s ease, background-color 0.14s ease, transform 0.12s ease;
  }

  .ssp-card:hover {
    border-color: #3a465c;
    background: #1c2230;
  }

  .ssp-card.selected {
    border-color: #10b981;
    background: rgba(16, 185, 129, 0.1);
    box-shadow: 0 0 0 1px rgba(16, 185, 129, 0.35);
  }

  .ssp-thumb {
    position: relative;
    width: 100%;
    aspect-ratio: 16 / 9;
    border-radius: 8px;
    overflow: hidden;
    background: #0b0e14;
    display: flex;
    align-items: center;
    justify-content: center;
  }

  .ssp-thumb img {
    width: 100%;
    height: 100%;
    object-fit: contain;
    display: block;
  }

  .ssp-thumb-fallback {
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: 6px;
    color: #6b7280;
    font-size: 11px;
  }

  .ssp-res-pill {
    position: absolute;
    left: 6px;
    bottom: 6px;
    font-size: 10px;
    font-weight: 600;
    padding: 2px 6px;
    border-radius: 6px;
    background: rgba(9, 12, 18, 0.78);
    color: #d1d5db;
    border: 1px solid rgba(255, 255, 255, 0.08);
  }

  .ssp-check {
    position: absolute;
    right: 6px;
    top: 6px;
    width: 22px;
    height: 22px;
    border-radius: 999px;
    background: #10b981;
    color: #052e16;
    display: flex;
    align-items: center;
    justify-content: center;
    box-shadow: 0 4px 10px rgba(0, 0, 0, 0.35);
  }

  .ssp-card-meta {
    display: flex;
    flex-direction: column;
    gap: 2px;
    min-width: 0;
    padding: 0 2px;
  }

  .ssp-card-title {
    font-size: 12.5px;
    font-weight: 600;
    color: #f3f4f6;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .ssp-card-sub {
    font-size: 11px;
    color: #9ca3af;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .ssp-empty {
    min-height: 180px;
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: 12px;
    color: #9ca3af;
    font-size: 13px;
    text-align: center;
  }

  .ssp-skeleton {
    cursor: default;
    pointer-events: none;
  }

  .ssp-skel-line {
    height: 10px;
    border-radius: 6px;
    width: 78%;
  }

  .ssp-skel-line.short {
    width: 45%;
    height: 8px;
  }

  .ssp-shimmer {
    background: linear-gradient(90deg, #171c26 25%, #222938 50%, #171c26 75%);
    background-size: 200% 100%;
    animation: ssp-shimmer 1.2s ease-in-out infinite;
  }

  @keyframes ssp-shimmer {
    from { background-position: 200% 0; }
    to { background-position: -200% 0; }
  }

  .ssp-settings {
    border-top: 1px solid #1f2633;
    background: #0f131b;
    padding: 14px 20px;
    display: flex;
    flex-direction: column;
    gap: 10px;
  }

  .ssp-setting-row {
    display: grid;
    grid-template-columns: repeat(2, minmax(0, 1fr));
    gap: 14px;
  }

  .ssp-setting-group {
    display: flex;
    flex-direction: column;
    gap: 5px;
    min-width: 0;
  }

  .ssp-label {
    font-size: 11px;
    font-weight: 600;
    color: #9ca3af;
    display: flex;
    align-items: center;
    gap: 6px;
  }

  .ssp-label-note {
    font-weight: 500;
    color: #f59e0b;
  }

  .ssp-seg {
    display: grid;
    gap: 4px;
    padding: 3px;
    border-radius: 8px;
    background: #0a0d13;
    border: 1px solid #1e2532;
  }

  .ssp-seg.two { grid-template-columns: repeat(2, minmax(0, 1fr)); }
  .ssp-seg.three { grid-template-columns: repeat(3, minmax(0, 1fr)); }
  .ssp-seg.four { grid-template-columns: repeat(4, minmax(0, 1fr)); }

  .ssp-seg-btn {
    height: 30px;
    padding: 0 6px;
    border-radius: 6px;
    border: 1px solid transparent;
    background: transparent;
    color: #9ca3af;
    font-size: 12px;
    font-weight: 500;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    gap: 4px;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
    cursor: pointer;
    transition: background-color 0.12s ease, color 0.12s ease, border-color 0.12s ease;
  }

  .ssp-seg-btn:hover {
    background: #1b2230;
    color: #e5e7eb;
  }

  .ssp-seg-btn.active {
    background: rgba(16, 185, 129, 0.16);
    border-color: rgba(16, 185, 129, 0.55);
    color: #ffffff;
  }

  .ssp-hw-dot {
    font-size: 9px;
    font-weight: 700;
    padding: 1px 4px;
    border-radius: 4px;
    background: rgba(16, 185, 129, 0.22);
    color: #6ee7b7;
  }

  .ssp-footer {
    border-top: 1px solid #1f2633;
    padding: 12px 20px;
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    background: #12161f;
  }

  .ssp-footer-summary {
    display: flex;
    flex-direction: column;
    gap: 2px;
    min-width: 0;
  }

  .ssp-summary-title {
    font-size: 12.5px;
    font-weight: 600;
    color: #f3f4f6;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .ssp-summary-meta {
    font-size: 11px;
    color: #9ca3af;
  }

  .ssp-footer-actions {
    display: flex;
    align-items: center;
    gap: 8px;
    flex-shrink: 0;
  }

  .ssp-btn-secondary,
  .ssp-btn-primary {
    height: 36px;
    padding: 0 16px;
    border-radius: 9px;
    font-size: 13px;
    font-weight: 600;
    cursor: pointer;
    transition: background-color 0.12s ease, opacity 0.12s ease;
  }

  .ssp-btn-secondary {
    background: #1a202c;
    border: 1px solid #2d3748;
    color: #e5e7eb;
  }

  .ssp-btn-secondary:hover {
    background: #252d3d;
  }

  .ssp-btn-primary {
    background: #10b981;
    border: 1px solid #10b981;
    color: #052e16;
  }

  .ssp-btn-primary:hover:not(:disabled) {
    background: #34d399;
  }

  .ssp-btn-primary:disabled {
    opacity: 0.45;
    cursor: default;
  }

  @media (max-width: 640px) {
    .ssp-setting-row {
      grid-template-columns: 1fr;
    }
  }
</style>
