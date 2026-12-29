<script lang="ts">
  import { tick } from 'svelte';
  import Icon from '$lib/components/ui/Icon.svelte';
  import { portal } from '$lib/actions/portal';
  import {
    type ScreenShareQuality,
    type ScreenShareResolution,
    type ScreenShareFps,
  } from '$lib/utils/screenShareQuality';

  interface Props {
    open: boolean;
    quality: ScreenShareQuality;
    anchor?: HTMLElement | null;
    onchange: (quality: ScreenShareQuality) => void;
  }

  let { open, quality, anchor = null, onchange }: Props = $props();

  const RESOLUTIONS: Array<{ value: ScreenShareResolution; label: string }> = [
    { value: '480p', label: '480p' },
    { value: '720p', label: '720p' },
    { value: '1080p', label: '1080p' },
    { value: 'source', label: 'Kaynak' },
  ];
  const FPS: ScreenShareFps[] = [15, 30, 60];

  let popEl = $state<HTMLDivElement | null>(null);
  let popStyle = $state('');

  function placePopover() {
    const trigger = anchor ?? popEl?.parentElement;
    if (!trigger) return;
    const r = trigger.getBoundingClientRect();
    const w = popEl?.offsetWidth || 260;
    const left = Math.max(8, Math.min(r.left, window.innerWidth - w - 8));
    const bottom = Math.max(8, window.innerHeight - r.top + 8);
    popStyle = `left:${Math.round(left)}px; bottom:${Math.round(bottom)}px;`;
  }

  $effect(() => {
    if (!open) return;
    void tick().then(placePopover);
    window.addEventListener('resize', placePopover);
    return () => window.removeEventListener('resize', placePopover);
  });

  function patch(partial: Partial<ScreenShareQuality>) {
    onchange({ ...quality, ...partial });
  }
</script>

{#if open}
  <div
    bind:this={popEl}
    class="ssq-pop"
    use:portal
    style={popStyle}
    role="dialog"
    aria-label="Yayın Kalitesi"
    tabindex="-1"
    data-popover-root
    onmousedown={(e) => e.stopPropagation()}
  >
    <div class="ssq-title">
      <Icon name="monitor" size={14} />
      <span>Yayın Kalitesi</span>
    </div>

    <div class="ssq-label">Çözünürlük</div>
    <div class="ssq-seg">
      {#each RESOLUTIONS as opt (opt.value)}
        <button
          type="button"
          class="ssq-seg-btn"
          class:active={quality.resolution === opt.value}
          aria-pressed={quality.resolution === opt.value}
          onclick={() => patch({ resolution: opt.value })}
        >
          {opt.label}
        </button>
      {/each}
    </div>

    <div class="ssq-label">Kare Hızı</div>
    <div class="ssq-seg three">
      {#each FPS as fps (fps)}
        <button
          type="button"
          class="ssq-seg-btn"
          class:active={quality.fps === fps}
          aria-pressed={quality.fps === fps}
          onclick={() => patch({ fps })}
        >
          {fps} FPS
        </button>
      {/each}
    </div>

    <div class="ssq-label">İçerik Modu</div>
    <div class="ssq-seg two">
      <button
        type="button"
        class="ssq-seg-btn"
        class:active={(quality.contentHint ?? 'motion') === 'motion'}
        aria-pressed={(quality.contentHint ?? 'motion') === 'motion'}
        onclick={() => patch({ contentHint: 'motion' })}
      >
        Oyun / Akıcı
      </button>
      <button
        type="button"
        class="ssq-seg-btn"
        class:active={quality.contentHint === 'detail'}
        aria-pressed={quality.contentHint === 'detail'}
        onclick={() => patch({ contentHint: 'detail' })}
      >
        Masaüstü / Net Yazı
      </button>
    </div>

    <button
      type="button"
      class="ssq-audio"
      role="switch"
      aria-checked={quality.adaptive !== false}
      onclick={() => patch({ adaptive: !(quality.adaptive !== false) })}
    >
      <span class="ssq-audio-text">
        <span class="ssq-audio-label">Hatta Uyumlu (Otomatik)</span>
        <span class="ssq-audio-hint">Düşük hızda donmayı önler</span>
      </span>
      <span class="ssq-switch" class:on={quality.adaptive !== false}><span class="ssq-knob"></span></span>
    </button>

    <button
      type="button"
      class="ssq-audio"
      role="switch"
      aria-checked={quality.audio}
      onclick={() => patch({ audio: !quality.audio })}
    >
      <span class="ssq-audio-text">
        <span class="ssq-audio-label">Sistem Sesi</span>
        <span class="ssq-audio-hint">Stereo • 48 kHz</span>
      </span>
      <span class="ssq-switch" class:on={quality.audio}><span class="ssq-knob"></span></span>
    </button>
  </div>
{/if}

<style>
  .ssq-pop {
    position: fixed;
    width: 280px;
    padding: 14px;
    background: #14181f;
    border: 1px solid #252b36;
    border-radius: 12px;
    box-shadow: 0 18px 40px rgba(0, 0, 0, 0.55);
    z-index: var(--z-tooltip);
    display: flex;
    flex-direction: column;
    gap: 6px;
    box-sizing: border-box;
    overflow: hidden;
  }
  .ssq-title {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    font-size: 11px;
    font-weight: 600;
    letter-spacing: 0.05em;
    text-transform: uppercase;
    color: #9ca3af;
    padding: 2px 2px 4px;
  }
  .ssq-label {
    font-size: 11px;
    font-weight: 600;
    color: #9ca3af;
    padding: 0 2px;
    margin-top: 4px;
  }
  .ssq-seg {
    display: grid;
    grid-template-columns: repeat(4, minmax(0, 1fr));
    gap: 4px;
    padding: 4px;
    background: #0e1116;
    border: 1px solid #1e2430;
    border-radius: 8px;
    box-sizing: border-box;
    overflow: hidden;
  }
  .ssq-seg.three {
    grid-template-columns: repeat(3, minmax(0, 1fr));
  }
  .ssq-seg.two {
    grid-template-columns: repeat(2, minmax(0, 1fr));
  }
  .ssq-seg-btn {
    height: 2rem;
    width: 100%;
    min-width: 0;
    box-sizing: border-box;
    padding: 0 4px;
    border: 1px solid transparent;
    border-radius: 6px;
    background: transparent;
    color: #9ca3af;
    font-size: 13px;
    font-weight: 500;
    line-height: 1;
    display: flex;
    align-items: center;
    justify-content: center;
    text-align: center;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
    cursor: pointer;
    transition: background-color 0.12s ease, color 0.12s ease, border-color 0.12s ease;
  }
  .ssq-seg-btn:hover {
    background: #1c212b;
    color: #e5e7eb;
  }
  .ssq-seg-btn.active {
    background: rgba(16, 185, 129, 0.15);
    border-color: rgba(16, 185, 129, 0.6);
    color: #ffffff;
  }
  .ssq-audio {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    width: 100%;
    box-sizing: border-box;
    border: none;
    border-top: 1px solid #1e2430;
    border-radius: 0;
    background: transparent;
    color: #d1d5db;
    text-align: left;
    cursor: pointer;
    padding: 12px 2px 0;
    margin-top: 12px;
  }
  .ssq-audio-text {
    display: flex;
    flex-direction: column;
    gap: 2px;
    min-width: 0;
  }
  .ssq-audio-label {
    font-size: 13px;
    font-weight: 500;
    color: #e5e7eb;
  }
  .ssq-audio-hint {
    font-size: 10px;
    color: #9ca3af;
  }
  .ssq-switch {
    width: 32px;
    height: 17px;
    flex-shrink: 0;
    border-radius: 999px;
    background: #272e3b;
    display: inline-flex;
    align-items: center;
    padding: 2px;
    box-sizing: border-box;
    transition: background-color 0.15s ease;
  }
  .ssq-switch.on {
    background: #10b981;
  }
  .ssq-knob {
    width: 13px;
    height: 13px;
    border-radius: 50%;
    background: #ffffff;
    transition: transform 0.15s ease;
  }
  .ssq-switch.on .ssq-knob {
    transform: translateX(15px);
  }
</style>
