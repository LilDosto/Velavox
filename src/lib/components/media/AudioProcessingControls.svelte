<script lang="ts">
  import { tick } from 'svelte';
  import { settingsApi, type AppSettings, type NoiseSuppressionMode } from '$lib/api/tauri';
  import { mediaStore } from '$lib/stores/media';
  import { toastStore } from '$lib/stores/notifications';

  interface Props {
    open: boolean;
    /** Render inline inside an existing popover instead of a floating panel. */
    inline?: boolean;
  }

  let { open, inline = false }: Props = $props();

  let settings = $state<AppSettings | null>(null);
  let busy = $state(false);
  let popEl = $state<HTMLDivElement | null>(null);
  let popStyle = $state('');

  const MODE_OPTIONS: Array<{ value: NoiseSuppressionMode; label: string; hint: string }> = [
    { value: 'rnnoise', label: 'RNNoise AI', hint: 'Dengeli · düşük CPU' },
    { value: 'deepfilternet3', label: 'DeepFilterNet3 AI', hint: 'En yüksek kalite' },
    { value: 'webrtc', label: 'Standart', hint: 'WebRTC dahili filtre' },
    { value: 'off', label: 'Kapalı', hint: 'Ham mikrofon' },
  ];

  const mode = $derived<NoiseSuppressionMode>(settings?.noiseSuppressionMode ?? 'rnnoise');

  function placePopover() {
    if (inline) return;
    const anchor = popEl?.parentElement;
    if (!anchor) return;
    const r = anchor.getBoundingClientRect();
    const w = popEl?.offsetWidth || 270;
    const left = Math.max(8, Math.min(r.left, window.innerWidth - w - 8));
    const bottom = Math.max(8, window.innerHeight - r.top + 8);
    popStyle = `left:${Math.round(left)}px; bottom:${Math.round(bottom)}px;`;
  }

  $effect(() => {
    if (!open) return;
    void load();
    if (!inline) {
      void tick().then(placePopover);
      window.addEventListener('resize', placePopover);
      return () => window.removeEventListener('resize', placePopover);
    }
  });

  async function load() {
    try {
      settings = await settingsApi.get();
    } catch { /* keep previous */ }
  }

  async function save(patch: Partial<AppSettings>, toast?: string) {
    if (!settings || busy) return;
    const previous = settings;
    const next = { ...settings, ...patch } as AppSettings;
    settings = next;
    busy = true;
    try {
      settings = await settingsApi.update(next);
      // Keep every other surface (Settings tab, dock, floating bar) in sync.
      window.dispatchEvent(new CustomEvent('veilanon:settings-updated'));
      await mediaStore.applyAudioProcessingSettings();
      if (toast) toastStore.success(toast);
    } catch {
      settings = previous;
      toastStore.error('Ses işleme ayarı uygulanamadı.');
    } finally {
      busy = false;
    }
  }

  function pickMode(value: NoiseSuppressionMode) {
    const label = MODE_OPTIONS.find((o) => o.value === value)?.label ?? value;
    void save({ noiseSuppressionMode: value, noiseSuppression: value !== 'off' }, `Gürültü bastırma: ${label}`);
  }
</script>

{#if open}
  <div
    bind:this={popEl}
    class="proc-pop"
    class:inline
    style={inline ? undefined : popStyle}
    role="dialog"
    aria-label="Ses işleme"
    data-popover-root
  >
    <div class="proc-title">SES İŞLEME</div>

    <div class="proc-section-label">Gürültü bastırma</div>
    <div class="proc-list" role="radiogroup" aria-label="Gürültü bastırma motoru">
      {#each MODE_OPTIONS as opt (opt.value)}
        <button
          type="button"
          class="proc-option"
          class:active={mode === opt.value}
          aria-checked={mode === opt.value}
          role="radio"
          disabled={busy}
          onclick={() => pickMode(opt.value)}
        >
          <span class="proc-option-text">
            <span class="proc-option-label">{opt.label}</span>
            <span class="proc-option-hint">{opt.hint}</span>
          </span>
          {#if mode === opt.value}
            <span class="proc-option-check">
              <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round"><path d="m4.5 12.5 5 5 10-11" /></svg>
            </span>
          {/if}
        </button>
      {/each}
    </div>

    <div class="proc-divider"></div>

    <button
      type="button"
      class="proc-toggle-row"
      role="switch"
      aria-checked={settings?.echoCancellation ?? true}
      aria-label="Yankı iptali"
      disabled={busy || !settings}
      onclick={() => void save({ echoCancellation: !(settings?.echoCancellation ?? true) })}
    >
      <span>Yankı iptali (AEC)</span>
      <span class="proc-switch" class:on={settings?.echoCancellation ?? true}>
        <span class="proc-knob"></span>
      </span>
    </button>

    <button
      type="button"
      class="proc-toggle-row"
      role="switch"
      aria-checked={settings?.autoGainControl ?? true}
      aria-label="Otomatik ses seviyesi"
      disabled={busy || !settings}
      onclick={() => void save({ autoGainControl: !(settings?.autoGainControl ?? true) })}
    >
      <span>Otomatik ses seviyesi (AGC)</span>
      <span class="proc-switch" class:on={settings?.autoGainControl ?? true}>
        <span class="proc-knob"></span>
      </span>
    </button>
  </div>
{/if}

<style>
  .proc-pop {
    position: fixed;
    width: 270px;
    padding: 10px;
    background: #14181f;
    border: 1px solid #252b36;
    border-radius: 12px;
    box-shadow: 0 18px 40px rgba(0, 0, 0, 0.55);
    z-index: var(--z-popover);
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  .proc-pop.inline {
    position: static;
    width: 100%;
    padding: 0;
    background: transparent;
    border: 0;
    border-radius: 0;
    box-shadow: none;
  }
  .proc-title {
    font-size: 11px;
    font-weight: 600;
    letter-spacing: 0.06em;
    color: #9ca3af;
    padding: 2px 4px;
  }
  .proc-section-label {
    font-size: 11px;
    font-weight: 600;
    color: #9ca3af;
    padding: 0 4px;
  }
  .proc-list {
    display: flex;
    flex-direction: column;
    gap: 1px;
  }
  .proc-option {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    width: 100%;
    padding: 7px 8px;
    border: 1px solid transparent;
    border-radius: 8px;
    background: transparent;
    color: #d1d5db;
    text-align: left;
    cursor: pointer;
    transition: background-color 0.12s ease, color 0.12s ease, border-color 0.12s ease;
  }
  .proc-option:hover {
    background: #1c212b;
    color: #ffffff;
  }
  .proc-option.active {
    background: rgba(16, 185, 129, 0.1);
    border-color: rgba(16, 185, 129, 0.45);
    color: #ffffff;
  }
  .proc-option-text {
    display: flex;
    flex-direction: column;
    gap: 1px;
    min-width: 0;
  }
  .proc-option-label {
    font-size: 13px;
    font-weight: 600;
    white-space: nowrap;
  }
  .proc-option-hint {
    font-size: 11px;
    color: #9ca3af;
  }
  .proc-option-check {
    color: #10b981;
    display: inline-flex;
    flex-shrink: 0;
  }
  .proc-divider {
    height: 1px;
    margin: 4px 2px;
    background: #1e232d;
  }
  .proc-toggle-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    padding: 6px 4px;
    border: 0;
    border-radius: 8px;
    background: transparent;
    color: #e5e7eb;
    font-size: 13px;
    cursor: pointer;
  }
  .proc-toggle-row:hover {
    background: #1c212b;
  }
  .proc-switch {
    width: 34px;
    height: 18px;
    border-radius: 999px;
    background: #272e3b;
    display: inline-flex;
    align-items: center;
    padding: 2px;
    transition: background-color 0.15s ease;
  }
  .proc-switch.on {
    background: #10b981;
  }
  .proc-knob {
    width: 14px;
    height: 14px;
    border-radius: 50%;
    background: #ffffff;
    transition: transform 0.15s ease;
  }
  .proc-switch.on .proc-knob {
    transform: translateX(16px);
  }
</style>
