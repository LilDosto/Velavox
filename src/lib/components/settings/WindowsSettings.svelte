<script lang="ts">
  import { onMount } from 'svelte';
  import Toggle from '../ui/Toggle.svelte';
  import { settingsApi } from '$lib/api/tauri';
  import { toastStore } from '$lib/stores/notifications';

  let loading = $state(true);
  let saving = $state(false);
  let startOnLogin = $state(false);
  let minimizeToTray = $state(true);

  onMount(async () => {
    try {
      const info = await settingsApi.getStartupBehavior();
      startOnLogin = info.startOnLogin;
      minimizeToTray = info.minimizeToTray;
    } catch {
      try {
        const s = await settingsApi.get();
        startOnLogin = !!s.startOnLogin;
        minimizeToTray = s.minimizeToTray !== false;
      } catch { /* ignored outside Tauri */ }
    } finally {
      loading = false;
    }
  });

  async function applyStartup(nextStart: boolean, nextTray: boolean, changedStart: boolean) {
    if (saving) return;
    const prevStart = startOnLogin;
    const prevTray = minimizeToTray;
    startOnLogin = nextStart;
    minimizeToTray = nextTray;
    saving = true;
    try {
      await settingsApi.setStartupBehavior(nextStart, nextTray);
      if (changedStart) {
        if (nextStart) {
          toastStore.success('Windows ile otomatik başlatma açıldı.');
        } else {
          toastStore.info('Windows ile otomatik başlatma kapatıldı.');
        }
      } else {
        toastStore.success('Sistem tepsisi davranışı güncellendi.');
      }
    } catch {
      startOnLogin = prevStart;
      minimizeToTray = prevTray;
      toastStore.error('Windows başlangıç ayarı kaydedilemedi.');
    } finally {
      saving = false;
    }
  }
</script>

<section aria-labelledby="windows-settings-title">
  <h2 class="veil-settings-title" id="windows-settings-title">Sistem ve Geliştirici</h2>

  {#if loading}
    <div class="veil-spinner" style="margin:2rem auto;"></div>
  {:else}
    <div class="veil-settings-group">
      <div class="veil-settings-group-label">Sistem Başlangıcı</div>

      <div class="veil-settings-row">
        <div class="veil-settings-row-info">
          <div class="veil-settings-row-label">Windows ile Otomatik Başlat</div>
          <div class="veil-settings-row-desc">
            Bilgisayar açıldığında Velavox otomatik başlar.
          </div>
        </div>
        <Toggle
          checked={startOnLogin}
          onChange={(v) => void applyStartup(v, minimizeToTray, true)}
          label="Windows ile Otomatik Başlat"
        />
      </div>

      <div class="veil-settings-row">
        <div class="veil-settings-row-info">
          <div class="veil-settings-row-label">Sistem Tepsisine Küçült</div>
          <div class="veil-settings-row-desc">
            Pencere kapatıldığında uygulama arka planda çalışmayı sürdürür.
          </div>
        </div>
        <Toggle
          checked={minimizeToTray}
          onChange={(v) => void applyStartup(startOnLogin, v, false)}
          label="Sistem Tepsisine Küçült"
        />
      </div>
    </div>
  {/if}
</section>
