<script lang="ts">
  import { updaterStore } from '$lib/stores/updater';
  import Icon from '$lib/components/ui/Icon.svelte';

  const updater = $derived($updaterStore);
  const isBusy = $derived(
    updater.status === 'downloading' ||
    updater.status === 'installing' ||
    updater.status === 'ready'
  );

  function formatBytes(bytes: number): string {
    if (!bytes || bytes <= 0) return '0 B';
    const units = ['B', 'KB', 'MB', 'GB'];
    const i = Math.min(units.length - 1, Math.floor(Math.log(bytes) / Math.log(1024)));
    return `${(bytes / Math.pow(1024, i)).toFixed(1)} ${units[i]}`;
  }
</script>

{#if updater.isModalOpen && updater.updateInfo}
  <div class="ld-update-overlay" role="dialog" aria-modal="true" aria-labelledby="ld-update-title">
    <div class="ld-update-modal">
      <div class="ld-update-top-bar"></div>

      <div class="ld-update-header">
        <div class="ld-update-title-wrap">
          <div class="ld-update-icon">
            {#if updater.status === 'ready'}
              <Icon name="check" size={20} />
            {:else if updater.status === 'error'}
              <Icon name="warning" size={20} />
            {:else}
              <Icon name="sparkle" size={20} />
            {/if}
          </div>
          <div>
            <h3 id="ld-update-title" class="ld-update-title">Yeni Güncelleme Mevcut</h3>
            <div class="ld-update-versions">
              <span class="ld-ver-old">v{updater.updateInfo.currentVersion}</span>
              <span class="ld-ver-arrow">→</span>
              <span class="ld-ver-new">v{updater.updateInfo.version}</span>
            </div>
          </div>
        </div>

        {#if !isBusy}
          <button
            type="button"
            class="ld-update-close"
            onclick={() => updaterStore.dismissModal()}
            title="Kapat"
            aria-label="Güncelleme penceresini kapat"
          >
            <Icon name="x" size={18} />
          </button>
        {/if}
      </div>

      <div class="ld-update-notes-wrap">
        <div class="ld-update-notes-label">Sürüm Notları</div>
        <div class="ld-update-notes-box">
          {updater.updateInfo.body || 'Bu sürüm için detaylı sürüm notu eklenmedi.'}
        </div>
      </div>

      <div class="ld-update-status-area">
        {#if updater.status === 'downloading'}
          <div class="ld-progress-wrap">
            <div class="ld-progress-meta">
              <span>Güncelleme İndiriliyor…</span>
              <span class="ld-progress-bytes">
                {formatBytes(updater.progress.downloadedBytes)} / {formatBytes(updater.progress.totalBytes)} ({updater.progress.percentage}%)
              </span>
            </div>
            <div class="ld-progress-track">
              <div class="ld-progress-fill" style:width="{updater.progress.percentage}%"></div>
            </div>
            {#if updater.progress.speedBps}
              <div class="ld-progress-secondary">
                <span>{formatBytes(updater.progress.speedBps)}/sn</span>
                {#if updater.progress.etaSeconds}
                  <span>· yaklaşık {updater.progress.etaSeconds} sn</span>
                {/if}
              </div>
            {/if}
          </div>
        {:else if updater.status === 'installing'}
          <div class="ld-status-box info">
            <div class="veil-spinner veil-spinner-sm"></div>
            <span>Güncelleme paketi sisteme uygulanıyor, lütfen bekleyin…</span>
          </div>
        {:else if updater.status === 'ready'}
          <div class="ld-status-box success">
            <Icon name="check" size={16} />
            <span>Güncelleme kuruldu. Aktif olması için uygulamayı yeniden başlat.</span>
          </div>
        {:else if updater.status === 'error'}
          <div class="ld-status-box error">
            <Icon name="warning" size={16} />
            <span>{updater.errorMessage || 'Güncelleme sırasında beklenmedik bir hata oluştu.'}</span>
          </div>
        {/if}
      </div>

      <div class="ld-update-footer">
        {#if updater.status === 'ready'}
          <button
            type="button"
            class="btn btn-primary"
            onclick={() => updaterStore.restartNow()}
          >
            <Icon name="refresh-cw" size={15} />
            <span>Yeniden Başlat</span>
          </button>
        {:else if updater.status === 'downloading' || updater.status === 'installing'}
          <button type="button" class="btn btn-secondary" disabled>
            <div class="veil-spinner veil-spinner-sm"></div>
            <span>{updater.status === 'downloading' ? 'İndiriliyor…' : 'Kuruluyor…'}</span>
          </button>
        {:else}
          <div class="ld-update-footer-left">
            <button
              type="button"
              class="btn btn-ghost btn-sm"
              onclick={() => updaterStore.skipVersion()}
              title="Bu sürüm için bir daha hatırlatma"
            >
              Bu sürümü atla
            </button>
            <button
              type="button"
              class="btn btn-secondary"
              onclick={() => updaterStore.dismissModal()}
            >
              Daha Sonra
            </button>
          </div>

          {#if updater.status === 'error'}
            <button
              type="button"
              class="btn btn-danger"
              onclick={() => updaterStore.startInstall()}
            >
              Tekrar Dene
            </button>
          {:else}
            <button
              type="button"
              class="btn btn-primary"
              onclick={() => updaterStore.startInstall()}
            >
              <Icon name="download" size={15} />
              <span>Güncelle ve Kur</span>
            </button>
          {/if}
        {/if}
      </div>
    </div>
  </div>
{/if}

<style>
  .ld-update-overlay {
    position: fixed;
    inset: 0;
    z-index: var(--z-modal);
    display: flex;
    align-items: center;
    justify-content: center;
    padding: 16px;
    background: rgba(5, 8, 13, 0.78);
    backdrop-filter: blur(6px);
  }

  .ld-update-modal {
    width: 100%;
    max-width: 480px;
    border-radius: var(--radius-2xl);
    background: var(--veil-bg-elevated);
    border: 1px solid var(--veil-border);
    box-shadow: 0 24px 60px rgba(0, 0, 0, 0.55), inset 0 1px 0 rgba(255, 255, 255, 0.04);
    overflow: hidden;
  }

  .ld-update-top-bar {
    height: 3px;
    width: 100%;
    background: #10b981;
  }

  .ld-update-header {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    padding: 20px 22px 12px;
  }

  .ld-update-title-wrap {
    display: flex;
    align-items: center;
    gap: 12px;
  }

  .ld-update-icon {
    width: 40px;
    height: 40px;
    border-radius: 10px;
    display: flex;
    align-items: center;
    justify-content: center;
    background: var(--veil-bg-surface);
    border: 1px solid var(--veil-border);
    color: #67c7e8;
    flex-shrink: 0;
  }

  .ld-update-title {
    font-size: 16px;
    font-weight: 700;
    color: var(--veil-text-primary);
    margin: 0;
  }

  .ld-update-versions {
    display: flex;
    align-items: center;
    gap: 8px;
    margin-top: 4px;
    font-family: var(--font-mono);
    font-size: 11px;
  }

  .ld-ver-old {
    color: var(--veil-text-muted);
  }

  .ld-ver-arrow {
    color: var(--veil-text-disabled);
  }

  .ld-ver-new {
    padding: 1px 8px;
    border-radius: 999px;
    background: rgba(56, 189, 248, 0.14);
    border: 1px solid rgba(143, 227, 245, 0.28);
    color: #8fe3f5;
    font-weight: 700;
  }

  .ld-update-close {
    padding: 6px;
    border-radius: 8px;
    color: var(--veil-text-muted);
    transition: background var(--t-fast), color var(--t-fast);
  }

  .ld-update-close:hover {
    background: var(--veil-bg-surface);
    color: var(--veil-text-primary);
  }

  .ld-update-notes-wrap {
    padding: 8px 22px;
  }

  .ld-update-notes-label {
    font-size: 11px;
    font-weight: 700;
    text-transform: uppercase;
    letter-spacing: 0.06em;
    color: var(--veil-text-muted);
    margin-bottom: 6px;
  }

  .ld-update-notes-box {
    max-height: 170px;
    overflow-y: auto;
    padding: 12px 14px;
    border-radius: var(--radius-lg);
    background: var(--veil-bg-void);
    border: 1px solid var(--veil-border-subtle);
    font-size: 12px;
    line-height: 1.55;
    color: var(--veil-text-secondary);
    white-space: pre-wrap;
  }

  .ld-update-status-area {
    padding: 10px 22px;
  }

  .ld-progress-wrap {
    display: flex;
    flex-direction: column;
    gap: 8px;
  }

  .ld-progress-meta {
    display: flex;
    justify-content: space-between;
    font-size: 12px;
    color: var(--veil-text-secondary);
  }

  .ld-progress-bytes {
    font-family: var(--font-mono);
    color: var(--veil-text-muted);
  }

  .ld-progress-track {
    height: 8px;
    width: 100%;
    border-radius: 999px;
    background: var(--veil-bg-void);
    border: 1px solid var(--veil-border-subtle);
    overflow: hidden;
  }

  .ld-progress-fill {
    height: 100%;
    background: linear-gradient(90deg, #2589c8, #67c7e8);
    border-radius: 999px;
    transition: width 0.15s ease-out;
  }

  .ld-status-box {
    display: flex;
    align-items: center;
    gap: 10px;
    padding: 10px 12px;
    border-radius: var(--radius-lg);
    font-size: 12px;
  }

  .ld-status-box.info {
    background: var(--veil-bg-void);
    border: 1px solid var(--veil-border);
    color: var(--veil-text-secondary);
  }

  .ld-status-box.success {
    background: color-mix(in srgb, var(--veil-success) 12%, var(--veil-bg-void));
    border: 1px solid color-mix(in srgb, var(--veil-success) 35%, transparent);
    color: var(--veil-success);
  }

  .ld-status-box.error {
    background: color-mix(in srgb, var(--veil-danger) 12%, var(--veil-bg-void));
    border: 1px solid color-mix(in srgb, var(--veil-danger) 35%, transparent);
    color: var(--veil-danger);
  }

  .ld-update-footer {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    padding: 14px 22px;
    border-top: 1px solid var(--veil-border-subtle);
    background: var(--veil-bg-base);
  }

  .ld-update-footer-left {
    display: flex;
    align-items: center;
    gap: 8px;
  }

  .ld-progress-secondary {
    display: flex;
    align-items: center;
    gap: 6px;
    margin-top: 6px;
    font-size: 11px;
    color: #9ca3af;
  }
</style>
