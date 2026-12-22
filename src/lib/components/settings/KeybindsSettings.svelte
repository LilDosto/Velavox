<script lang="ts">
  import { onDestroy } from 'svelte';
  import Icon, { type IconName } from '../ui/Icon.svelte';
  import Toggle from '../ui/Toggle.svelte';
  import VeilSelect from '../ui/VeilSelect.svelte';
  import {
    keybindsStore,
    keyboardEventToAccelerator,
    type KeybindAction,
  } from '$lib/stores/keybinds';
  import { settingsPrefs } from '$lib/stores/settingsPrefs';
  import { toastStore } from '$lib/stores/notifications';

  const keybinds = $derived($keybindsStore);
  const customKeybinds = $derived($settingsPrefs.customKeybinds);

  let capturingAction = $state<KeybindAction | null>(null);
  let savingAction = $state<KeybindAction | null>(null);
  let capturingCustomId = $state<string | null>(null);

  const ACTIONS: Array<{
    id: KeybindAction;
    title: string;
    description: string;
    icon: IconName;
  }> = [
    {
      id: 'toggleMute',
      title: 'Mikrofonu Sustur / Aç',
      description: 'Aktif ses kanalında mikrofonunuzu tek tuşla susturur veya açar.',
      icon: 'mic-off',
    },
    {
      id: 'toggleDeafen',
      title: 'Sağırlaştır / Aç',
      description: 'Gelen sesleri ve mikrofonunuzu aynı anda susturur veya geri açar.',
      icon: 'volume-x',
    },
    {
      id: 'pushToTalk',
      title: 'Bas-Konuş (Push-to-Talk)',
      description: 'Tuşa basılı tuttuğunuz sürece mikrofonu açar, bıraktığınızda kapatır.',
      icon: 'mic',
    },
  ];

  const CUSTOM_ACTION_OPTIONS = [
    { value: 'Mikrofonu Sustur / Aç', label: 'Mikrofonu Sustur / Aç' },
    { value: 'Sağırlaştır / Aç', label: 'Sağırlaştır / Aç' },
    { value: 'Bas-Konuş', label: 'Bas-Konuş' },
    { value: 'Kamerayı Aç / Kapat', label: 'Kamerayı Aç / Kapat' },
    { value: 'Ekran Paylaşımını Başlat / Durdur', label: 'Ekran Paylaşımını Başlat / Durdur' },
    { value: 'Hızlı Geçişi Aç', label: 'Hızlı Geçişi Aç' },
    { value: 'Ses Kanalından Ayrıl', label: 'Ses Kanalından Ayrıl' },
  ];

  const DEFAULT_SHORTCUT_GROUPS: Array<{
    category: string;
    items: Array<{ label: string; keys: string[] }>;
  }> = [
    {
      category: 'Genel',
      items: [
        { label: 'Hızlı Geçişi Aç', keys: ['Ctrl', 'K'] },
        { label: 'Ayarları Kapat / Modal Çıkışı', keys: ['Esc'] },
        { label: 'Tam Ekran Sahne Aç / Kapat', keys: ['F'] },
      ],
    },
    {
      category: 'Mesajlar',
      items: [
        { label: 'Mesaj Gönder', keys: ['Enter'] },
        { label: 'Yeni Satır Ekle', keys: ['Shift', 'Enter'] },
        { label: 'Son Mesajı Düzenle', keys: ['↑'] },
      ],
    },
    {
      category: 'Gezinme',
      items: [
        { label: 'Önceki / Sonraki Kanal', keys: ['Alt', '↑ / ↓'] },
        { label: 'Sunucular Arası Geçiş', keys: ['Ctrl', 'Alt', '↑ / ↓'] },
        { label: 'Okunmamış İlk Kanala Git', keys: ['Shift', 'Alt', '↓'] },
      ],
    },
    {
      category: 'Sohbet',
      items: [
        { label: 'Kanalda Mesaj Ara', keys: ['Ctrl', 'F'] },
        { label: 'Sabitlenmiş Mesajları Aç', keys: ['Ctrl', 'P'] },
        { label: 'Dosya Yükle', keys: ['Ctrl', 'Shift', 'U'] },
      ],
    },
    {
      category: 'Ses ve Görüntü',
      items: [
        { label: 'Mikrofonu Sustur / Aç (Varsayılan Global)', keys: ['Ctrl', 'Shift', 'M'] },
        { label: 'Sağırlaştır / Aç (Varsayılan Global)', keys: ['Ctrl', 'Shift', 'D'] },
        { label: 'Ses Odasından Ayrıl', keys: ['Ctrl', 'Alt', 'E'] },
      ],
    },
  ];

  function stopCapture() {
    capturingAction = null;
    capturingCustomId = null;
    keybindsStore.setCapturing(false);
    if (typeof window !== 'undefined') {
      window.removeEventListener('keydown', onCaptureKeyDown, true);
      window.removeEventListener('blur', stopCapture);
    }
  }

  async function onCaptureKeyDown(e: KeyboardEvent) {
    if (!capturingAction && !capturingCustomId) return;
    e.preventDefault();
    e.stopPropagation();

    if (e.key === 'Escape' && !e.ctrlKey && !e.altKey && !e.shiftKey && !e.metaKey) {
      stopCapture();
      return;
    }

    const accelerator = keyboardEventToAccelerator(e);
    if (!accelerator) return;

    if (capturingCustomId) {
      const id = capturingCustomId;
      stopCapture();
      settingsPrefs.updateCustomKeybind(id, { shortcut: accelerator });
      toastStore.success(`Özel tuş ataması kaydedildi: ${accelerator}`);
      return;
    }

    const target = capturingAction;
    if (!target) return;
    stopCapture();
    savingAction = target;
    try {
      await keybindsStore.setBinding(target, accelerator);
    } finally {
      savingAction = null;
    }
  }

  function startCapture(action: KeybindAction) {
    if (capturingAction === action) {
      stopCapture();
      return;
    }
    stopCapture();
    capturingAction = action;
    keybindsStore.setCapturing(true);
    window.addEventListener('keydown', onCaptureKeyDown, true);
    window.addEventListener('blur', stopCapture);
  }

  function startCustomCapture(id: string) {
    if (capturingCustomId === id) {
      stopCapture();
      return;
    }
    stopCapture();
    capturingCustomId = id;
    keybindsStore.setCapturing(true);
    window.addEventListener('keydown', onCaptureKeyDown, true);
    window.addEventListener('blur', stopCapture);
  }

  function addCustomKeybind() {
    const id = `kb-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 6)}`;
    settingsPrefs.addCustomKeybind({
      id,
      action: CUSTOM_ACTION_OPTIONS[0].value,
      shortcut: '',
      enabled: true,
    });
    startCustomCapture(id);
  }

  async function clearShortcut(action: KeybindAction) {
    if (capturingAction === action) stopCapture();
    savingAction = action;
    try {
      await keybindsStore.clearBinding(action);
    } finally {
      savingAction = null;
    }
  }

  onDestroy(() => {
    stopCapture();
  });
</script>

<section aria-labelledby="keybinds-title">
  <h2 class="veil-settings-title" id="keybinds-title">Tuş Atamaları</h2>
  <p class="veil-keybinds-intro">
    Global kısayollar uygulama arka plandayken de çalışır.
  </p>

  <!-- ── GLOBAL SES KISAYOLLARI ──────────────────────────────────────── -->
  <div class="veil-settings-group" id="kb-global">
    <div class="veil-settings-group-label">Global Ses Kısayolları</div>

    {#each ACTIONS as item (item.id)}
      {@const current = keybinds[item.id]}
      {@const isCapturing = capturingAction === item.id}
      {@const isBusy = savingAction === item.id}

      <div class="veil-keybind-card" class:capturing={isCapturing}>
        <div class="veil-keybind-info">
          <div class="veil-keybind-title-row">
            <span class="veil-keybind-icon"><Icon name={item.icon} size={16} /></span>
            <span class="veil-settings-row-label">{item.title}</span>
          </div>
          <div class="veil-settings-row-desc">{item.description}</div>
        </div>

        <div class="veil-keybind-controls">
          <span class="veil-keybind-pill" class:empty={!current && !isCapturing} class:recording={isCapturing}>
            {#if isCapturing}
              Tuşa basın… (ESC)
            {:else if current}
              {current}
            {:else}
              Atanmadı
            {/if}
          </span>

          <button
            type="button"
            class="btn btn-sm"
            class:btn-primary={isCapturing}
            class:btn-secondary={!isCapturing}
            disabled={isBusy}
            onclick={() => startCapture(item.id)}
          >
            <Icon name="key" size={13} />
            <span>{isCapturing ? 'İptal' : 'Tuş Ata'}</span>
          </button>

          {#if current}
            <button
              type="button"
              class="btn-icon veil-keybind-clear"
              title="Kısayolu temizle"
              aria-label="{item.title} kısayolunu temizle"
              disabled={isBusy}
              onclick={() => void clearShortcut(item.id)}
            >
              <Icon name="x" size={14} />
            </button>
          {/if}
        </div>
      </div>
    {/each}
  </div>

  <!-- ── ÖZEL TUŞ ATAMALARI ───────────────────────────────────────────── -->
  <div class="veil-settings-group" id="kb-custom">
    <div class="veil-kb-header-row">
      <div class="veil-settings-group-label" style="margin:0;">Özel Tuş Atamaları</div>
      <button type="button" class="btn btn-primary btn-sm" onclick={addCustomKeybind}>
        <Icon name="plus" size={14} />
        <span>+ Kısayol Ekle</span>
      </button>
    </div>

    {#if customKeybinds.length === 0}
      <div class="veil-kb-empty">
        Henüz özel tuş ataması yok.
      </div>
    {:else}
      {#each customKeybinds as entry (entry.id)}
        {@const isCapturing = capturingCustomId === entry.id}
        <div class="veil-keybind-card" class:capturing={isCapturing} class:disabled={!entry.enabled}>
          <div class="veil-kb-action-select">
            <VeilSelect
              options={CUSTOM_ACTION_OPTIONS}
              value={entry.action}
              label="Eylem"
              onChange={(val) => settingsPrefs.updateCustomKeybind(entry.id, { action: val })}
            />
          </div>

          <div class="veil-keybind-controls">
            <span class="veil-keybind-pill" class:empty={!entry.shortcut && !isCapturing} class:recording={isCapturing}>
              {#if isCapturing}
                Tuşa basın… (ESC)
              {:else if entry.shortcut}
                {entry.shortcut}
              {:else}
                Tuş Seçilmedi
              {/if}
            </span>

            <button
              type="button"
              class="btn btn-sm"
              class:btn-primary={isCapturing}
              class:btn-secondary={!isCapturing}
              onclick={() => startCustomCapture(entry.id)}
            >
              <Icon name="key" size={13} />
              <span>{isCapturing ? 'İptal' : 'Düzenle'}</span>
            </button>

            <Toggle
              checked={entry.enabled}
              label="Kısayolu etkinleştir"
              onChange={(v) => settingsPrefs.updateCustomKeybind(entry.id, { enabled: v })}
            />

            <button
              type="button"
              class="btn-icon veil-keybind-clear"
              title="Tuş atamasını sil"
              aria-label="Tuş atamasını sil"
              onclick={() => {
                if (capturingCustomId === entry.id) stopCapture();
                settingsPrefs.removeCustomKeybind(entry.id);
                toastStore.info('Özel tuş ataması silindi.');
              }}
            >
              <Icon name="trash" size={14} />
            </button>
          </div>
        </div>
      {/each}
    {/if}
  </div>

  <!-- ── VARSAYILAN KLAVYE KISAYOLLARI (KAPALI AKORDEON) ─────────────── -->
  <details class="veil-accordion" id="kb-defaults">
    <summary class="veil-accordion-summary">
      <span>Varsayılan Klavye Kısayolları</span>
      <span class="veil-accordion-chevron" aria-hidden="true">
        <Icon name="chevron-down" size={16} />
      </span>
    </summary>
    <div class="veil-accordion-body">
      <div class="veil-kb-guide-grid">
        {#each DEFAULT_SHORTCUT_GROUPS as group (group.category)}
          <div class="veil-kb-guide-card">
            <div class="veil-kb-guide-title">{group.category}</div>
            <div class="veil-kb-guide-list">
              {#each group.items as item (item.label)}
                <div class="veil-kb-guide-row">
                  <span class="veil-kb-guide-label">{item.label}</span>
                  <span class="veil-kb-keys">
                    {#each item.keys as k, i (k + i)}
                      {#if i > 0}<span class="veil-kb-plus">+</span>{/if}
                      <kbd class="veil-kbd">{k}</kbd>
                    {/each}
                  </span>
                </div>
              {/each}
            </div>
          </div>
        {/each}
      </div>
    </div>
  </details>
</section>

<style>
  .veil-keybinds-intro {
    font-size: var(--text-sm);
    color: var(--veil-text-secondary);
    line-height: 1.5;
    margin: 0 0 var(--space-4);
  }

  .veil-kb-header-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-3);
    margin-bottom: var(--space-3);
  }

  .veil-kb-empty {
    padding: var(--space-4);
    border-radius: var(--radius-lg);
    border: 1px dashed var(--veil-border-subtle);
    background: var(--veil-bg-elevated);
    font-size: var(--text-sm);
    color: var(--veil-text-muted);
  }

  .veil-kb-action-select {
    flex: 1;
    min-width: 180px;
  }

  .veil-keybind-card {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-4);
    padding: var(--space-3) var(--space-4);
    border-radius: var(--radius-lg);
    border: 1px solid var(--veil-border-subtle);
    background: var(--veil-bg-elevated);
    margin-bottom: var(--space-2);
    transition: border-color var(--t-fast), background var(--t-fast), opacity var(--t-fast);
  }

  .veil-keybind-card.disabled {
    opacity: 0.6;
  }

  .veil-keybind-card.capturing {
    border-color: var(--veil-brand);
    background: color-mix(in srgb, var(--veil-brand) 8%, var(--veil-bg-elevated));
  }

  .veil-keybind-info {
    min-width: 0;
    flex: 1;
  }

  .veil-keybind-title-row {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    margin-bottom: 2px;
  }

  .veil-keybind-icon {
    color: var(--veil-brand);
    display: inline-flex;
    align-items: center;
  }

  .veil-keybind-controls {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    flex-shrink: 0;
  }

  .veil-keybind-pill {
    font-family: var(--font-mono);
    font-size: var(--text-xs);
    font-weight: 600;
    padding: 5px 10px;
    border-radius: var(--radius-md);
    background: var(--veil-bg-surface);
    border: 1px solid var(--veil-border-default);
    color: var(--veil-text-primary);
    min-width: 96px;
    text-align: center;
    user-select: none;
  }

  .veil-keybind-pill.empty {
    color: var(--veil-text-muted);
    font-family: var(--font-sans);
    font-weight: 500;
  }

  .veil-keybind-pill.recording {
    color: var(--veil-brand);
    border-color: var(--veil-brand);
    font-family: var(--font-sans);
  }

  .veil-keybind-clear {
    width: 28px;
    height: 28px;
    border-radius: var(--radius-md);
    border: 1px solid var(--veil-border-subtle);
    background: transparent;
    color: var(--veil-text-muted);
  }

  .veil-keybind-clear:hover {
    color: var(--veil-danger);
    border-color: color-mix(in srgb, var(--veil-danger) 40%, transparent);
  }

  .veil-kb-guide-grid {
    display: flex;
    flex-direction: column;
    gap: var(--space-3);
  }

  .veil-kb-guide-card {
    background: var(--veil-bg-elevated);
    border: 1px solid var(--veil-border-subtle);
    border-radius: var(--radius-lg);
    padding: var(--space-3) var(--space-4);
  }

  .veil-kb-guide-title {
    font-size: 11px;
    font-weight: 700;
    text-transform: uppercase;
    letter-spacing: 0.06em;
    color: var(--veil-text-muted);
    margin-bottom: var(--space-2);
  }

  .veil-kb-guide-list {
    display: flex;
    flex-direction: column;
    gap: 6px;
  }

  .veil-kb-guide-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-3);
    padding: 4px 0;
    border-top: 1px solid rgba(255, 255, 255, 0.04);
  }

  .veil-kb-guide-row:first-child {
    border-top: none;
  }

  .veil-kb-guide-label {
    font-size: var(--text-sm);
    color: var(--veil-text-secondary);
  }

  .veil-kb-keys {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    flex-shrink: 0;
  }

  .veil-kb-plus {
    font-size: 11px;
    color: var(--veil-text-muted);
  }

  .veil-kbd {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    padding: 2px 7px;
    border-radius: 5px;
    background: var(--veil-bg-surface);
    border: 1px solid var(--veil-border-default);
    box-shadow: inset 0 -1px 0 rgba(0, 0, 0, 0.45);
    font-family: var(--font-mono);
    font-size: 11px;
    font-weight: 600;
    color: var(--veil-text-primary);
  }

  @media (max-width: 680px) {
    .veil-keybind-card {
      flex-direction: column;
      align-items: stretch;
    }
    .veil-keybind-controls {
      justify-content: flex-end;
    }
  }
</style>
