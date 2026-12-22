<script lang="ts">
  import { onMount, onDestroy } from 'svelte';
  import { getVersion } from '@tauri-apps/api/app';
  import { getCurrentWindow } from '@tauri-apps/api/window';

  let appVersion = $state('0.1.0');
  let isMaximized = $state(false);
  let unlistenResize: (() => void) | undefined;

  const isTauri = typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;

  onMount(async () => {
    if (!isTauri) return;
    try {
      appVersion = await getVersion();
    } catch { /* fallback 0.1.0 */ }

    try {
      const win = getCurrentWindow();
      isMaximized = await win.isMaximized();
      unlistenResize = await win.onResized(async () => {
        try {
          isMaximized = await win.isMaximized();
        } catch { /* ignore */ }
      });
    } catch { /* ignore */ }
  });

  onDestroy(() => {
    unlistenResize?.();
  });

  async function minimizeWindow() {
    if (!isTauri) return;
    try {
      await getCurrentWindow().minimize();
    } catch { /* ignore */ }
  }

  async function toggleMaximize() {
    if (!isTauri) return;
    try {
      const win = getCurrentWindow();
      await win.toggleMaximize();
      isMaximized = await win.isMaximized();
    } catch { /* ignore */ }
  }

  async function closeWindow() {
    if (!isTauri) return;
    try {
      await getCurrentWindow().close();
    } catch { /* ignore */ }
  }
</script>

<header class="ld-titlebar">
  <!-- Left Brand & Status (Draggable) -->
  <!-- svelte-ignore a11y_no_static_element_interactions -->
  <div
    class="ld-titlebar-left"
    data-tauri-drag-region
    ondblclick={toggleMaximize}
  >
    <img
      src="/velavox-logo.png"
      alt="Velavox"
      class="ld-titlebar-logo"
      draggable="false"
    />
    <span class="ld-titlebar-brand" data-tauri-drag-region>
      <span class="ld-titlebar-brand-main">VELA</span><span class="ld-titlebar-brand-accent">VOX</span>
    </span>
    <span class="ld-titlebar-version" data-tauri-drag-region>v{appVersion}</span>
    <span class="ld-titlebar-e2ee" title="Uçtan uca şifreli iletişim aktif">
      <span class="ld-titlebar-e2ee-dot" aria-hidden="true"></span>
      E2EE
    </span>
  </div>

  <!-- Flexible Drag Spacer -->
  <!-- svelte-ignore a11y_no_static_element_interactions -->
  <div
    class="ld-titlebar-spacer"
    data-tauri-drag-region
    ondblclick={toggleMaximize}
  ></div>

  <!-- Window Controls -->
  <div class="ld-titlebar-controls">
    <button
      type="button"
      class="ld-win-btn"
      onclick={minimizeWindow}
      title="Küçült"
      aria-label="Pencereyi küçült"
    >
      <svg width="12" height="12" viewBox="0 0 12 12" fill="none" stroke="currentColor" stroke-width="1.3">
        <path d="M2 6h8" stroke-linecap="round" />
      </svg>
    </button>

    <button
      type="button"
      class="ld-win-btn"
      onclick={toggleMaximize}
      title={isMaximized ? 'Aşağı Geri Getir' : 'Ekranı Kapla'}
      aria-label={isMaximized ? 'Aşağı geri getir' : 'Ekranı kapla'}
    >
      {#if isMaximized}
        <svg width="12" height="12" viewBox="0 0 12 12" fill="none" stroke="currentColor" stroke-width="1.2">
          <rect x="2.2" y="3.8" width="6" height="6" rx="0.8" />
          <path d="M4 3.8V2.5a.5.5 0 0 1 .5-.5h5a.5.5 0 0 1 .5.5v5a.5.5 0 0 1-.5.5H8.2" />
        </svg>
      {:else}
        <svg width="11" height="11" viewBox="0 0 12 12" fill="none" stroke="currentColor" stroke-width="1.2">
          <rect x="2" y="2" width="8" height="8" rx="1" />
        </svg>
      {/if}
    </button>

    <button
      type="button"
      class="ld-win-btn ld-win-close"
      onclick={closeWindow}
      title="Kapat"
      aria-label="Uygulamayı kapat"
    >
      <svg width="12" height="12" viewBox="0 0 12 12" fill="none" stroke="currentColor" stroke-width="1.3">
        <path d="M2.5 2.5l7 7M9.5 2.5l-7 7" stroke-linecap="round" />
      </svg>
    </button>
  </div>
</header>

<style>
  .ld-titlebar {
    height: 36px;
    min-height: 36px;
    width: 100%;
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding-left: 14px;
    background: var(--veil-bg-void);
    border-bottom: 1px solid var(--veil-border-subtle);
    user-select: none;
    -webkit-user-select: none;
    position: relative;
    z-index: var(--z-toast);
    flex-shrink: 0;
  }

  .ld-titlebar-left {
    display: flex;
    align-items: center;
    gap: 8px;
    height: 100%;
  }

  .ld-titlebar-logo {
    width: 20px;
    height: 20px;
    border-radius: 0;
    object-fit: contain;
    pointer-events: none;
  }

  .ld-titlebar-brand {
    display: inline-flex;
    align-items: center;
    gap: 0;
    font-family: var(--font-sans);
    font-size: 12px;
    font-weight: 720;
    letter-spacing: 0.11em;
    line-height: 1;
    pointer-events: none;
    margin-right: 2px;
  }

  .ld-titlebar-brand-main {
    color: #eef2ff;
  }

  .ld-titlebar-brand-accent {
    color: #8fa6ff;
    background: linear-gradient(110deg, #aebcff 0%, #7b93ff 100%);
    background-clip: text;
    -webkit-background-clip: text;
    -webkit-text-fill-color: transparent;
  }

  .ld-titlebar-version {
    font-family: 'JetBrains Mono', 'Fira Code', var(--font-mono);
    font-size: 10px;
    font-weight: 500;
    letter-spacing: 0.03em;
    line-height: 1.4;
    padding: 1px 6px;
    border-radius: 4px;
    background: rgba(255, 255, 255, 0.03);
    border: 1px solid rgba(255, 255, 255, 0.07);
    color: rgba(156, 163, 175, 0.78);
    pointer-events: none;
  }

  .ld-titlebar-e2ee {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    font-family: 'JetBrains Mono', 'Fira Code', var(--font-mono);
    font-size: 10px;
    font-weight: 500;
    letter-spacing: 0.06em;
    line-height: 1.4;
    padding: 1px 7px;
    border-radius: 4px;
    background: rgba(16, 185, 129, 0.07);
    border: 1px solid rgba(16, 185, 129, 0.18);
    color: rgba(52, 211, 153, 0.85);
    pointer-events: none;
  }

  .ld-titlebar-e2ee-dot {
    width: 4.5px;
    height: 4.5px;
    border-radius: 50%;
    background: #10b981;
  }

  .ld-titlebar-spacer {
    flex: 1;
    height: 100%;
  }

  .ld-titlebar-controls {
    display: flex;
    align-items: stretch;
    height: 100%;
    flex-shrink: 0;
  }

  .ld-win-btn {
    width: 44px;
    height: 100%;
    display: flex;
    align-items: center;
    justify-content: center;
    color: rgba(156, 163, 175, 0.85);
    background: transparent;
    transition: background-color 150ms ease, color 150ms ease;
    cursor: pointer;
  }

  .ld-win-btn:hover {
    background: rgba(255, 255, 255, 0.07);
    color: #f9fafb;
  }

  .ld-win-btn:active {
    background: rgba(255, 255, 255, 0.11);
  }

  .ld-win-close:hover {
    background: #e11d48;
    color: #ffffff;
  }

  .ld-win-close:active {
    background: #be123c;
    color: #ffffff;
  }
</style>
