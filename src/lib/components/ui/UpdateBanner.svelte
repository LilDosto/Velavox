<script lang="ts">
  import { updaterStore } from '$lib/stores/updater';
  import Icon from '$lib/components/ui/Icon.svelte';

  const updater = $derived($updaterStore);
  const busy = $derived(
    updater.status === 'downloading' ||
      updater.status === 'installing' ||
      updater.status === 'ready'
  );
</script>

{#if updater.isBannerVisible && updater.updateInfo}
  <div class="ld-update-banner" role="region" aria-label="Güncelleme bildirimi">
    <button
      type="button"
      class="ld-update-banner-info"
      onclick={() => updaterStore.openModal()}
    >
      <span class="ld-update-banner-badge">
        <Icon name="sparkle" size={14} />
      </span>
      <span class="ld-update-banner-text">
        <span class="ld-update-banner-title">
          Yeni güncelleme hazır (v{updater.updateInfo.version})
        </span>
        <span class="ld-update-banner-sub">
          {#if updater.status === 'ready'}
            Kurulum hazır — yeniden başlatın
          {:else if updater.status === 'downloading' || updater.status === 'installing'}
            Güncelleme indiriliyor… %{updater.progress.percentage}
          {:else}
            Güncellemek için “Güncelle”ye basın
          {/if}
        </span>
      </span>
    </button>

    <div class="ld-update-banner-actions">
      {#if updater.status === 'available'}
        <button
          type="button"
          class="ld-update-banner-btn"
          onclick={() => updaterStore.startInstall()}
        >
          <span>Güncelle</span>
          <Icon name="download" size={13} />
        </button>
      {/if}
      {#if updater.status === 'ready'}
        <button
          type="button"
          class="ld-update-banner-btn"
          onclick={() => updaterStore.restartNow()}
        >
          <span>Yeniden Başlat</span>
          <Icon name="refresh-cw" size={13} />
        </button>
      {:else if busy}
        <span class="ld-update-banner-progress" aria-hidden="true">
          <span class="ld-update-banner-progress-fill" style:width="{updater.progress.percentage}%"></span>
        </span>
      {/if}

      {#if !busy}
        <button
          type="button"
          class="ld-update-banner-close"
          onclick={() => updaterStore.dismissBanner()}
          title="Bu oturum için gizle"
          aria-label="Güncelleme bildirimini 24 saat gizle"
        >
          <Icon name="x" size={14} />
        </button>
      {/if}
    </div>
  </div>
{/if}

<style>
  .ld-update-banner {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    padding: 7px 14px;
    background: #12161d;
    border-bottom: 1px solid #222732;
    z-index: var(--z-popover);
    flex-shrink: 0;
  }

  .ld-update-banner-info {
    display: flex;
    align-items: center;
    gap: 10px;
    min-width: 0;
    flex: 1;
    text-align: left;
    cursor: pointer;
  }

  .ld-update-banner-badge {
    width: 26px;
    height: 26px;
    border-radius: 6px;
    display: flex;
    align-items: center;
    justify-content: center;
    flex-shrink: 0;
    background: rgba(16, 185, 129, 0.12);
    border: 1px solid rgba(16, 185, 129, 0.3);
    color: #10b981;
  }

  .ld-update-banner-text {
    display: flex;
    flex-direction: column;
    min-width: 0;
  }

  .ld-update-banner-title {
    font-size: 12px;
    font-weight: 600;
    color: #e5e7eb;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .ld-update-banner-info:hover .ld-update-banner-title {
    color: #ffffff;
  }

  .ld-update-banner-sub {
    font-size: 11px;
    color: #9ca3af;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .ld-update-banner-actions {
    display: flex;
    align-items: center;
    gap: 8px;
    flex-shrink: 0;
  }

  .ld-update-banner-progress {
    display: block;
    width: 90px;
    height: 4px;
    border-radius: 999px;
    background: #1e2430;
    overflow: hidden;
  }

  .ld-update-banner-progress-fill {
    display: block;
    height: 100%;
    background: #10b981;
    transition: width 0.2s linear;
  }

  .ld-update-banner-btn {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    padding: 5px 11px;
    border-radius: 6px;
    background: #10b981;
    border: 1px solid #10b981;
    color: #050807;
    font-size: 12px;
    font-weight: 600;
    transition: background var(--t-fast), border-color var(--t-fast);
  }

  .ld-update-banner-btn:hover {
    background: #059669;
    border-color: #059669;
  }



  .ld-update-banner-close {
    width: 26px;
    height: 26px;
    border-radius: 6px;
    display: flex;
    align-items: center;
    justify-content: center;
    color: #9ca3af;
    transition: background var(--t-fast), color var(--t-fast);
  }

  .ld-update-banner-close:hover {
    background: #1a1f28;
    color: #e5e7eb;
  }
</style>
