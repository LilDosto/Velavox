<script lang="ts">
  import Icon from '$lib/components/ui/Icon.svelte';
  import { APP_THEMES, applyAppTheme, getAppTheme } from '$lib/constants/appThemes';
  import { settingsPrefs } from '$lib/stores/settingsPrefs';
  import { toastStore } from '$lib/stores/notifications';
  import { uiStore } from '$lib/stores/ui';

  const activeThemeId = $derived($settingsPrefs.appThemeId || 'royal-indigo');
  const activeTheme = $derived(getAppTheme(activeThemeId));

  function selectTheme(id: string) {
    const theme = applyAppTheme(id);
    settingsPrefs.update({ appThemeId: theme.id });
    toastStore.success(`Tema uygulandı: ${theme.name}`);
  }
</script>

<section aria-labelledby="gorunum-title">
  <h2 class="veil-settings-title" id="gorunum-title">Görünüm</h2>

  <!-- ── UYGULAMA TEMALARI (10 TAM TEMA) ─────────────────────────────── -->
  <div class="veil-settings-group" id="appearance-themes">
    <div class="veil-app-head">
      <div class="veil-settings-group-label" style="margin:0;">Uygulama Temaları</div>
      <span class="veil-app-active-pill">
        <span class="veil-app-active-dot" style="background: {activeTheme.preview.brand};"></span>
        <span>{activeTheme.name}</span>
      </span>
    </div>
    <p class="veil-settings-row-desc veil-app-intro">
      Seçtiğin tema tüm uygulama yüzeylerini tek tıkla günceller.
    </p>

    <div class="veil-theme-grid" role="radiogroup" aria-label="Uygulama teması seçimi">
      {#each APP_THEMES as theme (theme.id)}
        {@const selected = activeThemeId === theme.id}
        <button
          type="button"
          class="veil-theme-card"
          class:selected={selected}
          role="radio"
          aria-checked={selected}
          onclick={() => selectTheme(theme.id)}
        >
          <!-- Mini App Shell Mockup -->
          <div class="veil-theme-mockup" style="background: {theme.preview.void};">
            <div class="veil-mock-rail" style="background: {theme.preview.void};">
              <span class="veil-mock-pill" style="background: {theme.preview.brand};"></span>
              <span class="veil-mock-circle" style="background: {theme.preview.surface};"></span>
              <span class="veil-mock-circle" style="background: {theme.preview.surface};"></span>
            </div>
            <div class="veil-mock-channels" style="background: {theme.preview.elevated};">
              <span class="veil-mock-line short" style="background: {theme.preview.text}; opacity: 0.72;"></span>
              <span class="veil-mock-line" style="background: {theme.preview.surface};"></span>
              <span class="veil-mock-line" style="background: {theme.preview.surface};"></span>
              <span class="veil-mock-line accent" style="background: {theme.preview.brand}; opacity: 0.35;"></span>
            </div>
            <div class="veil-mock-chat" style="background: {theme.preview.base};">
              <div class="veil-mock-msg" style="background: {theme.preview.surface};">
                <span class="veil-mock-avatar" style="background: {theme.preview.brand};"></span>
                <div class="veil-mock-lines">
                  <span class="veil-mock-line short" style="background: {theme.preview.text}; opacity: 0.8;"></span>
                  <span class="veil-mock-line" style="background: {theme.preview.text}; opacity: 0.35;"></span>
                </div>
              </div>
              <div class="veil-mock-input" style="background: {theme.preview.surface};">
                <span class="veil-mock-line" style="background: {theme.preview.text}; opacity: 0.28;"></span>
              </div>
            </div>
          </div>

          <div class="veil-theme-meta">
            <div class="veil-theme-title-row">
              <span class="veil-theme-name">{theme.name}</span>
              <span class="veil-theme-tone-badge" class:light={theme.tone === 'light'}>
                {theme.tone === 'light' ? 'Açık' : 'Koyu'}
              </span>
              {#if selected}
                <span class="veil-theme-check" aria-hidden="true">
                  <Icon name="check" size={13} />
                </span>
              {/if}
            </div>
            <p class="veil-theme-desc">{theme.description}</p>
          </div>
        </button>
      {/each}
    </div>
  </div>

  <!-- ── PROFİL ARKA PLANI YÖNLENDİRMESİ ──────────────────────────────── -->
  <div class="veil-settings-row" id="appearance-profile-bg">
    <div class="veil-settings-row-info">
      <div class="veil-settings-row-label">Profil Arka Planı</div>
      <div class="veil-settings-row-desc">
        Profil gradyanlarını ve kart görünümünü Hesabım sekmesinden değiştirebilirsin.
      </div>
    </div>
    <button
      type="button"
      class="btn btn-secondary btn-sm"
      onclick={() => uiStore.setSettingsTab('account')}
    >
      <Icon name="user" size={14} />
      <span>Hesabım'a Git</span>
    </button>
  </div>
</section>

<style>
  .veil-app-head {
    padding-right: 44px;
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-3);
    margin-bottom: var(--space-2);
    flex-wrap: wrap;
  }
  .veil-app-active-pill {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    padding: 4px 10px;
    border-radius: var(--radius-full);
    background: var(--veil-bg-elevated);
    border: 1px solid var(--veil-border-subtle);
    font-size: var(--text-xs);
    font-weight: 600;
    color: var(--veil-text-primary);
  }
  .veil-app-active-dot {
    width: 8px;
    height: 8px;
    border-radius: 50%;
    flex-shrink: 0;
  }
  .veil-app-intro {
    margin: 0 0 var(--space-4);
    line-height: 1.5;
  }

  .veil-theme-grid {
    display: grid;
    margin-top: 10px;
    padding-top: 4px;
    grid-template-columns: repeat(2, minmax(0, 1fr));
    gap: var(--space-3);
  }
  @media (min-width: 760px) {
    .veil-theme-grid { grid-template-columns: repeat(4, minmax(0, 1fr)); }
  }
  @media (max-width: 420px) {
    .veil-theme-grid { grid-template-columns: 1fr; }
  }

  .veil-theme-card {
    display: flex;
    flex-direction: column;
    gap: var(--space-3);
    padding: 10px;
    background: var(--veil-bg-elevated);
    border: 1px solid var(--veil-border-subtle);
    border-radius: var(--radius-xl);
    text-align: left;
    cursor: pointer;
    transition: border-color var(--t-fast), transform var(--t-fast), box-shadow var(--t-fast);
  }
  .veil-theme-card:hover {
    border-color: var(--veil-border);
    transform: translateY(-1px);
  }
  .veil-theme-card.selected {
    border-color: var(--veil-brand);
    box-shadow: 0 0 0 1px var(--veil-brand);
    background: color-mix(in srgb, var(--veil-brand) 6%, var(--veil-bg-elevated));
  }

  .veil-theme-mockup {
    display: flex;
    height: 74px;
    width: 100%;
    border-radius: var(--radius-lg);
    overflow: hidden;
    border: 1px solid var(--veil-border-subtle);
  }
  .veil-mock-rail {
    width: 22px;
    padding: 6px 4px;
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: 5px;
    flex-shrink: 0;
  }
  .veil-mock-pill {
    width: 12px;
    height: 12px;
    border-radius: 4px;
  }
  .veil-mock-circle {
    width: 12px;
    height: 12px;
    border-radius: 50%;
  }
  .veil-mock-channels {
    width: 58px;
    padding: 7px 6px;
    display: flex;
    flex-direction: column;
    gap: 5px;
    flex-shrink: 0;
  }
  .veil-mock-chat {
    flex: 1;
    min-width: 0;
    padding: 6px;
    display: flex;
    flex-direction: column;
    justify-content: space-between;
    gap: 6px;
  }
  .veil-mock-msg {
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 6px;
    border-radius: 6px;
  }
  .veil-mock-avatar {
    width: 14px;
    height: 14px;
    border-radius: 50%;
    flex-shrink: 0;
  }
  .veil-mock-lines {
    flex: 1;
    display: flex;
    flex-direction: column;
    gap: 3px;
  }
  .veil-mock-input {
    height: 14px;
    border-radius: 5px;
    padding: 4px 6px;
    display: flex;
    align-items: center;
  }
  .veil-mock-line {
    display: block;
    height: 4px;
    width: 100%;
    border-radius: 2px;
  }
  .veil-mock-line.short {
    width: 55%;
  }
  .veil-mock-line.accent {
    width: 78%;
  }

  .veil-theme-meta {
    display: flex;
    flex-direction: column;
    gap: 4px;
    padding: 0 2px;
  }
  .veil-theme-title-row {
    display: flex;
    align-items: center;
    gap: 6px;
  }
  .veil-theme-name {
    font-size: var(--text-sm);
    font-weight: 700;
    color: var(--veil-text-primary);
    flex: 1;
    min-width: 0;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .veil-theme-tone-badge {
    font-size: 10px;
    font-weight: 700;
    padding: 1px 6px;
    border-radius: var(--radius-full);
    background: var(--veil-bg-surface);
    border: 1px solid var(--veil-border-subtle);
    color: var(--veil-text-secondary);
    flex-shrink: 0;
  }
  .veil-theme-tone-badge.light {
    color: var(--veil-brand);
    border-color: var(--veil-brand-border);
    background: var(--veil-brand-subtle);
  }
  .veil-theme-check {
    width: 20px;
    height: 20px;
    border-radius: 50%;
    background: var(--veil-brand);
    color: var(--veil-brand-foreground);
    display: inline-flex;
    align-items: center;
    justify-content: center;
    flex-shrink: 0;
  }
  .veil-theme-desc {
    margin: 0;
    font-size: 11px;
    color: var(--veil-text-muted);
    line-height: 1.4;
  }
</style>
