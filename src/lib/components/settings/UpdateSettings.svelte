<script lang="ts">
  import { onMount } from 'svelte';
  import { settingsApi, type AppSettings } from '$lib/api/tauri';
  import { updaterStore } from '$lib/stores/updater';
  import { toastStore } from '$lib/stores/notifications';
  import Icon from '$lib/components/ui/Icon.svelte';
  import Toggle from '$lib/components/ui/Toggle.svelte';

  let settings = $state<AppSettings | null>(null);
  const updater = $derived($updaterStore);
  const checking = $derived(updater.status === 'checking');
  const installing = $derived(
    updater.status === 'downloading' ||
    updater.status === 'installing' ||
    updater.status === 'ready'
  );

  onMount(async () => {
    await updaterStore.initVersion();
    try {
      settings = await settingsApi.get();
    } catch { /* ignored in browser preview */ }
    if (updater.status === 'idle') {
      await updaterStore.checkForUpdates(true);
    }
  });

  async function check() {
    const info = await updaterStore.checkForUpdates(false);
    if (!info && $updaterStore.status === 'uptodate') {
      toastStore.success('Velavox güncel.');
    }
  }

  async function toggleAutoCheck(enabled: boolean) {
    updaterStore.setAutoCheck(enabled);
    if (!settings) return;
    try {
      settings = await settingsApi.update({ ...settings, autoUpdateCheck: enabled });
      toastStore.success(enabled ? 'Otomatik güncelleme denetimi açık.' : 'Otomatik güncelleme denetimi kapalı.');
    } catch {
      toastStore.error('Tercih kaydedilemedi.');
    }
  }

  const lastCheckedLabel = $derived(
    updater.lastCheckedAt
      ? new Date(updater.lastCheckedAt).toLocaleTimeString('tr-TR', { hour: '2-digit', minute: '2-digit' })
      : null
  );

  function formatBytes(bytes?: number | null): string {
    if (!bytes || bytes <= 0) return '0 B';
    if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
    return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  }
</script>

<div class="veil-updater-card">
  <div class="veil-updater-header">
    <div class="veil-updater-info">
      <div class="veil-updater-version-tag">
        Mevcut Sürüm: <strong>v{updater.currentVersion}</strong>
      </div>
      <div class="veil-updater-plat-tag">
        OTA Kanalı: ttmadethat.shop · İmzalı güncelleme{lastCheckedLabel ? ` · Son denetim ${lastCheckedLabel}` : ''}
      </div>
    </div>

    <button class="btn btn-secondary btn-sm" onclick={check} disabled={checking || installing}>
      <Icon name="sparkle" size={14} />
      <span>{checking ? 'Denetleniyor…' : 'Güncellemeleri Denetle'}</span>
    </button>
  </div>

  {#if checking}
    <div class="veil-updater-loading">
      <div class="veil-spinner veil-spinner-sm"></div>
      <span>Güncelleme sunucusundan en son sürüm denetleniyor…</span>
    </div>
  {:else if updater.status === 'error'}
    <div class="veil-updater-error">
      <Icon name="warning" size={16} />
      <span>{updater.errorMessage || 'Güncelleme sunucusuna ulaşılamadı.'}</span>
      <button class="btn btn-secondary btn-sm" onclick={check} disabled={checking}>
        Tekrar Dene
      </button>
    </div>
  {:else if updater.status === 'ready'}
    <div class="veil-updater-banner uptodate">
      <Icon name="download" size={20} />
      <div class="veil-updater-uptodate-body">
        <strong>Güncelleme kuruldu</strong>
        <p>Yeni sürümü kullanmak için Velavox'u yeniden başlat.</p>
        <button class="btn btn-primary btn-sm" onclick={() => updaterStore.restartNow()}>
          Yeniden Başlat
        </button>
      </div>
    </div>
  {:else if updater.updateInfo}
    <div class="veil-updater-banner available">
      <div class="veil-updater-badge">YENİ SÜRÜM MEVCUT</div>
      <h4 class="veil-updater-rel-title">
        Velavox v{updater.updateInfo.version}
      </h4>
      <div class="veil-updater-meta-row">
        <span>
          Yayınlanma: {updater.updateInfo.date
            ? new Date(updater.updateInfo.date).toLocaleDateString('tr-TR', { day: 'numeric', month: 'long', year: 'numeric' })
            : 'Son Sürüm'}
        </span>
        <span>·</span>
        <span class="veil-method-tag">minisign doğrulamalı</span>
      </div>

      {#if updater.updateInfo.body}
        <div class="veil-updater-notes">
          <div class="veil-notes-label">Sürüm Notları:</div>
          <div class="veil-notes-content">{updater.updateInfo.body}</div>
        </div>
      {/if}

      {#if updater.status === 'downloading'}
        <div class="veil-updater-progress">
          <div class="veil-updater-progress-meta">
            <span>İndiriliyor…</span>
            <span>{formatBytes(updater.progress.downloadedBytes)} / {formatBytes(updater.progress.totalBytes)} ({updater.progress.percentage}%)</span>
          </div>
          <div class="veil-updater-progress-track">
            <div class="veil-updater-progress-fill" style:width="{updater.progress.percentage}%"></div>
          </div>
        </div>
      {:else if updater.status === 'installing'}
        <div class="veil-updater-loading">
          <div class="veil-spinner veil-spinner-sm"></div>
          <span>Güncelleme uygulanıyor…</span>
        </div>
      {/if}

      <div class="veil-updater-actions">
        <button
          class="btn btn-primary"
          onclick={() => updaterStore.startInstall()}
          disabled={installing}
        >
          <Icon name="download" size={15} />
          <span>{installing ? 'İndiriliyor ve Kuruluyor…' : 'Güncelle ve Kur'}</span>
        </button>

        <button
          class="btn btn-secondary"
          onclick={() => updaterStore.openModal()}
          disabled={installing}
        >
          <span>Detaylar</span>
        </button>

        {#if updater.skippedVersion === updater.updateInfo.version}
          <button class="btn btn-ghost btn-sm" onclick={() => updaterStore.clearSkip()}>
            Atlamayı geri al
          </button>
        {:else}
          <button class="btn btn-ghost btn-sm" onclick={() => updaterStore.skipVersion()}>
            Bu sürümü atla
          </button>
        {/if}
      </div>
    </div>
  {:else if updater.status === 'uptodate'}
    <div class="veil-updater-banner uptodate">
      <Icon name="check" size={20} />
      <div class="veil-updater-uptodate-body">
        <strong>Velavox güncel!</strong>
        <p>Kullandığınız sürüm (v{updater.currentVersion}) en güncel sürümle eşleşiyor.</p>
      </div>
    </div>
  {/if}

  {#if settings}
    <div class="veil-updater-auto-check">
      <div class="veil-settings-row-info">
        <div class="veil-settings-row-label">Açılışta otomatik güncelleme denetimi</div>
        <div class="veil-settings-row-desc">
          Uygulama açıldığında ve 6 saatte bir arka planda kontrol eder; yeni sürüm varsa <strong>sessizce indirip kurar</strong> (hiçbir kurulum penceresi açılmaz). Sesli görüşmedeysen yeniden başlatmayı görüşme bitene kadar bekletir.
        </div>
      </div>
      <Toggle
        checked={settings.autoUpdateCheck ?? true}
        onChange={toggleAutoCheck}
        label="Otomatik güncelleme denetimi"
      />
    </div>
  {/if}
</div>

<style>
  .veil-updater-card {
    display: flex;
    flex-direction: column;
    gap: var(--space-3);
    width: 100%;
    max-width: 520px;
    margin: var(--space-2) 0;
    text-align: left;
  }
  .veil-updater-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: var(--space-3) var(--space-4);
    background: var(--veil-bg-elevated);
    border: 1px solid var(--veil-border-subtle);
    border-radius: var(--radius-xl);
  }
  .veil-updater-info {
    display: flex;
    flex-direction: column;
    gap: 2px;
  }
  .veil-updater-version-tag {
    font-size: var(--text-sm);
    color: var(--veil-text-primary);
  }
  .veil-updater-plat-tag {
    font-size: var(--text-xs);
    color: var(--veil-text-muted);
    font-family: var(--font-mono);
  }
  .veil-updater-loading {
    display: flex;
    align-items: center;
    gap: var(--space-3);
    padding: var(--space-3) var(--space-4);
    background: var(--veil-bg-surface);
    border-radius: var(--radius-lg);
    font-size: var(--text-sm);
    color: var(--veil-text-secondary);
  }
  .veil-updater-error {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    padding: var(--space-3) var(--space-4);
    background: color-mix(in srgb, var(--veil-danger) 12%, transparent);
    border: 1px solid color-mix(in srgb, var(--veil-danger) 30%, transparent);
    border-radius: var(--radius-lg);
    color: var(--veil-danger);
    font-size: var(--text-sm);
  }
  .veil-updater-banner {
    display: flex;
    flex-direction: column;
    gap: var(--space-3);
    padding: var(--space-4);
    border-radius: var(--radius-xl);
  }
  .veil-updater-banner.uptodate {
    flex-direction: row;
    align-items: center;
    background: color-mix(in srgb, var(--veil-success) 10%, var(--veil-bg-elevated));
    border: 1px solid color-mix(in srgb, var(--veil-success) 30%, transparent);
    color: var(--veil-success);
    font-size: var(--text-sm);
  }
  .veil-updater-banner.uptodate p {
    color: var(--veil-text-secondary);
    font-size: var(--text-xs);
    margin-top: 2px;
  }
  .veil-updater-banner.available {
    background:
      radial-gradient(120% 160% at 0% 0%, var(--veil-brand-subtle), transparent 70%),
      var(--veil-bg-elevated);
    border: 1px solid var(--veil-brand-border);
  }
  .veil-updater-badge {
    display: inline-block;
    align-self: flex-start;
    padding: 2px 8px;
    background: var(--veil-brand);
    color: var(--veil-brand-foreground);
    border-radius: var(--radius-full);
    font-size: 10px;
    font-weight: 800;
    letter-spacing: 0.08em;
  }
  .veil-updater-rel-title {
    font-size: var(--text-lg);
    font-weight: 700;
    color: var(--veil-text-primary);
    margin: 0;
  }
  .veil-updater-meta-row {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    font-size: var(--text-xs);
    color: var(--veil-text-muted);
  }
  .veil-updater-notes {
    background: var(--veil-bg-void);
    border: 1px solid var(--veil-border-subtle);
    border-radius: var(--radius-md);
    padding: var(--space-3);
    max-height: 180px;
    overflow-y: auto;
  }
  .veil-notes-label {
    font-size: var(--text-xs);
    font-weight: 700;
    color: var(--veil-text-muted);
    text-transform: uppercase;
    letter-spacing: 0.05em;
    margin-bottom: var(--space-1);
  }
  .veil-notes-content {
    font-size: var(--text-xs);
    font-family: var(--font-sans);
    line-height: var(--leading-relaxed);
    color: var(--veil-text-secondary);
    white-space: pre-wrap;
    word-break: break-word;
    margin: 0;
  }
  .veil-method-tag {
    display: inline-flex;
    align-items: center;
    padding: 1px 8px;
    background: var(--veil-brand-subtle);
    color: #8fe3f5;
    border-radius: var(--radius-full);
    font-size: 10px;
    font-weight: 700;
    white-space: nowrap;
  }
  .veil-updater-progress {
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  .veil-updater-progress-meta {
    display: flex;
    justify-content: space-between;
    font-size: var(--text-xs);
    color: var(--veil-text-secondary);
    font-family: var(--font-mono);
  }
  .veil-updater-progress-track {
    height: 7px;
    width: 100%;
    border-radius: var(--radius-full);
    background: var(--veil-bg-void);
    border: 1px solid var(--veil-border-subtle);
    overflow: hidden;
  }
  .veil-updater-progress-fill {
    height: 100%;
    background: linear-gradient(90deg, var(--veil-brand), #67c7e8);
    border-radius: var(--radius-full);
    transition: width 0.15s ease-out;
  }
  .veil-updater-actions {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    flex-wrap: wrap;
    margin-top: var(--space-1);
  }
  .veil-updater-auto-check {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: var(--space-3) var(--space-4);
    background: var(--veil-bg-elevated);
    border: 1px solid var(--veil-border-subtle);
    border-radius: var(--radius-lg);
    gap: var(--space-3);
  }
  .veil-updater-uptodate-body {
    display: flex;
    flex-direction: column;
    gap: 4px;
    flex: 1;
  }
</style>
