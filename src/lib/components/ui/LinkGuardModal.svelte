<script lang="ts">
  import Icon from '$lib/components/ui/Icon.svelte';
  import { linkGuardStore } from '$lib/stores/linkGuard';

  const guard = $derived($linkGuardStore);
  const dangerous = $derived(guard.verdict?.level === 'dangerous');
  const scanPending = $derived(guard.loading || !guard.verdict);
  const domain = $derived(guard.verdict?.displayDomain || '');

  function overlayClick(e: MouseEvent) {
    if (e.target === e.currentTarget) linkGuardStore.close();
  }

  function keydown(e: KeyboardEvent) {
    if (e.key === 'Escape' && guard.open) linkGuardStore.close();
  }
</script>

<svelte:window onkeydown={keydown} />

{#if guard.open}
  <div class="lg-overlay" role="presentation" onclick={overlayClick}>
    <div class="lg-card" class:danger={dangerous} role="dialog" aria-modal="true" aria-labelledby="lg-title">
      <div class="lg-head">
        <div class="lg-icon" class:danger={dangerous}>
          <Icon name={dangerous ? 'shield-alert' : 'shield'} size={20} />
        </div>
        <div class="lg-head-text">
          <h3 id="lg-title">{dangerous ? 'Zararlı Bağlantı Engellendi' : 'Harici Bağlantı'}</h3>
          <p>{dangerous ? 'Bu bağlantı güvenlik kurallarından geçemedi.' : 'Velavox dışındaki bir siteye yönlendiriliyorsunuz.'}</p>
        </div>
        <button type="button" class="lg-close" aria-label="Kapat" onclick={() => linkGuardStore.close()}>
          <Icon name="x" size={16} />
        </button>
      </div>

      <div class="lg-url-box">
        <span class="lg-domain">{domain || 'Bilinmeyen site'}</span>
        <p class="lg-url" title={guard.url}>{guard.url}</p>
      </div>

      {#if guard.online}
        <div class="lg-online" class:ok={guard.online.status === 'clean'} class:warn={guard.online.status === 'suspicious'} class:danger={guard.online.status === 'malicious'}>
          <div class="lg-online-head">
            <Icon name={guard.online.status === 'clean' ? 'shield-check' : guard.online.status === 'malicious' ? 'shield-alert' : 'shield'} size={14} />
            <strong>
              {guard.online.status === 'clean' ? 'Temiz' : guard.online.status === 'malicious' ? 'Zararlı' : 'Şüpheli'}
            </strong>
            {#if guard.online.matches.length}
              <span class="lg-online-matches">{guard.online.matches.join(' · ')}</span>
            {/if}
          </div>
          {#if guard.online.finalUrl && guard.online.finalUrl !== guard.url}
            <div class="lg-final-target">
              <span>Gerçek Hedef</span>
              <p>{guard.online.finalUrl}</p>
            </div>
          {/if}
          {#if guard.online.warnings.length}
            <ul class="lg-online-warnings">
              {#each guard.online.warnings as warning (warning)}
                <li>{warning}</li>
              {/each}
            </ul>
          {/if}
          {#if guard.online.redirects > 0}
            <div class="lg-redirect-count">{guard.online.redirects} yönlendirme</div>
          {/if}
        </div>
      {/if}

      {#if guard.loading}
        <div class="lg-status"><span class="veil-spinner veil-spinner-sm"></span> Yerel güvenlik taraması yapılıyor…</div>
      {:else if guard.verdict?.reasons?.length}
        <div class="lg-reasons" class:danger={dangerous}>
          <strong>{dangerous ? 'Tespit edilen riskler' : 'Uyarılar'}</strong>
          <ul>
            {#each guard.verdict.reasons as reason (reason)}
              <li>{reason}</li>
            {/each}
          </ul>
        </div>
      {/if}

      {#if guard.scanning}
        <div class="lg-status"><span class="veil-spinner veil-spinner-sm"></span> Bağlantı kontrol ediliyor…</div>
      {:else if guard.scanClean}
        <div class="lg-status ok"><Icon name="check" size={14} /> Çevrimiçi taramada bilinen bir tehdit bulunamadı.</div>
      {:else if guard.scanError}
        <div class="lg-status warn">{guard.scanError}</div>
      {/if}

      <div class="lg-actions">
        {#if dangerous}
          <button type="button" class="lg-btn" onclick={() => linkGuardStore.close()}>Kapat</button>
        {:else}
          <button type="button" class="lg-btn" onclick={() => linkGuardStore.close()}>İptal</button>
          <button type="button" class="lg-btn primary" disabled={scanPending} onclick={() => void linkGuardStore.openAnyway()}>
            <Icon name="external-link" size={14} /> Bağlantıyı Aç
          </button>
          <button type="button" class="lg-btn secondary" disabled={scanPending} onclick={() => void linkGuardStore.trustAndOpen()}>
            Bu siteye hep güven ve aç
          </button>
        {/if}
      </div>
    </div>
  </div>
{/if}

<style>
  .lg-overlay {
    position: fixed;
    inset: 0;
    z-index: var(--z-toast);
    display: flex;
    align-items: center;
    justify-content: center;
    padding: 18px;
    background: rgba(0, 0, 0, 0.62);
    backdrop-filter: blur(3px);
  }
  .lg-card {
    width: min(480px, 100%);
    max-height: calc(100vh - 36px);
    overflow-y: auto;
    padding: 18px;
    border-radius: 14px;
    border: 1px solid var(--veil-border);
    background: var(--veil-bg-elevated);
    box-shadow: 0 24px 70px rgba(0, 0, 0, 0.6);
    color: var(--veil-text-primary);
  }
  .lg-card.danger { border-color: color-mix(in srgb, var(--veil-danger) 55%, var(--veil-border)); }
  .lg-head { display: flex; align-items: flex-start; gap: 11px; }
  .lg-icon {
    width: 36px; height: 36px; flex-shrink: 0;
    display: inline-flex; align-items: center; justify-content: center;
    border-radius: 10px;
    background: color-mix(in srgb, var(--veil-brand) 12%, transparent);
    color: var(--veil-brand);
  }
  .lg-icon.danger {
    background: color-mix(in srgb, var(--veil-danger) 14%, transparent);
    color: var(--veil-danger);
  }
  .lg-head-text { flex: 1; min-width: 0; }
  .lg-head-text h3 { margin: 1px 0 3px; font-size: 15px; font-weight: 700; }
  .lg-head-text p { margin: 0; font-size: 11.5px; line-height: 1.4; color: var(--veil-text-muted); }
  .lg-close {
    width: 26px; height: 26px; border: 0; border-radius: 7px;
    display: inline-flex; align-items: center; justify-content: center;
    background: transparent; color: var(--veil-text-muted); cursor: pointer;
  }
  .lg-close:hover { background: var(--veil-bg-overlay); color: var(--veil-text-primary); }
  .lg-url-box {
    margin-top: 13px; padding: 9px 11px;
    border-radius: 9px; border: 1px solid var(--veil-border-subtle);
    background: var(--veil-bg-surface);
  }
  .lg-domain { font-size: 11px; font-weight: 700; color: var(--veil-brand); }
  .lg-url {
    margin: 3px 0 0; font-size: 10.5px; line-height: 1.35;
    color: var(--veil-text-muted); overflow-wrap: anywhere;
  }
  .lg-online {
    margin-top: 10px; padding: 9px 11px; border-radius: 9px;
    border: 1px solid var(--veil-border-subtle); background: var(--veil-bg-surface);
    font-size: 11.5px;
  }
  .lg-online.ok { border-color: color-mix(in srgb, var(--veil-success) 30%, transparent); }
  .lg-online.warn { border-color: color-mix(in srgb, var(--veil-warning) 35%, transparent); }
  .lg-online.danger { border-color: color-mix(in srgb, var(--veil-danger) 40%, transparent); }
  .lg-online-head { display: flex; align-items: center; gap: 6px; font-weight: 700; }
  .lg-online.ok .lg-online-head { color: var(--veil-success); }
  .lg-online.warn .lg-online-head { color: var(--veil-warning); }
  .lg-online.danger .lg-online-head { color: var(--veil-danger); }
  .lg-online-matches { margin-left: auto; font-size: 10px; font-weight: 600; color: var(--veil-text-muted); }
  .lg-final-target { margin-top: 7px; padding-top: 7px; border-top: 1px solid var(--veil-border-subtle); }
  .lg-final-target span { font-size: 10px; font-weight: 700; color: var(--veil-text-muted); }
  .lg-final-target p { margin: 2px 0 0; font-size: 10.5px; color: var(--veil-text-secondary); overflow-wrap: anywhere; }
  .lg-online-warnings { margin: 7px 0 0; padding-left: 16px; color: var(--veil-text-secondary); }
  .lg-online-warnings li { margin: 2px 0; line-height: 1.35; }
  .lg-redirect-count { margin-top: 5px; font-size: 10px; color: var(--veil-text-muted); }
  .lg-reasons {
    margin-top: 10px; padding: 9px 11px; border-radius: 9px;
    border: 1px solid color-mix(in srgb, var(--veil-danger) 24%, transparent);
    background: color-mix(in srgb, var(--veil-danger) 7%, transparent);
    font-size: 11.5px;
  }
  .lg-reasons strong { display: block; margin-bottom: 4px; color: var(--veil-danger); }
  .lg-reasons ul { margin: 0; padding-left: 16px; color: var(--veil-text-secondary); }
  .lg-reasons li { margin: 2px 0; line-height: 1.35; }
  .lg-status {
    margin-top: 10px; display: flex; align-items: center; gap: 7px;
    font-size: 11.5px; color: var(--veil-text-muted);
  }
  .lg-status.ok { color: var(--veil-success); }
  .lg-status.warn { color: var(--veil-warning); }
  .lg-actions {
    margin-top: 15px; display: flex; flex-wrap: wrap; gap: 7px; justify-content: flex-end;
  }
  .lg-btn {
    min-height: 31px; padding: 0 11px; border-radius: 8px;
    border: 1px solid var(--veil-border); background: var(--veil-bg-surface);
    color: var(--veil-text-secondary); font-size: 11.5px; font-weight: 600;
    display: inline-flex; align-items: center; gap: 5px; cursor: pointer;
  }
  .lg-btn:hover { color: var(--veil-text-primary); border-color: var(--veil-border-strong); }
  .lg-btn.primary {
    background: var(--veil-brand); border-color: var(--veil-brand); color: #06110c;
  }
  .lg-btn.primary:hover { background: var(--veil-brand-hover); border-color: var(--veil-brand-hover); }
  .lg-btn:disabled { opacity: .55; cursor: default; }
</style>
