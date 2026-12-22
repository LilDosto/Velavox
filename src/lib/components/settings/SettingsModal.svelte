<script lang="ts">
  import { tick } from 'svelte';
  import { uiStore } from '$lib/stores/ui';
  import { createFocusTrap, handleEscape } from '$lib/utils/accessibility';
  import Icon, { type IconName } from '$lib/components/ui/Icon.svelte';
  import AccountSettings from './AccountSettings.svelte';
  import AppearanceSettings from './AppearanceSettings.svelte';
  import PrivacySettings from './PrivacySettings.svelte';
  import AudioVideoSettings from './AudioVideoSettings.svelte';
  import KeybindsSettings from './KeybindsSettings.svelte';
  import NotificationSettings from './NotificationSettings.svelte';
  import WindowsSettings from './WindowsSettings.svelte';
  import StreamerSettings from './StreamerSettings.svelte';
  import DeveloperSettings from './DeveloperSettings.svelte';
  import AboutSettings from './AboutSettings.svelte';

  const ui = $derived($uiStore);

  const tabs: Array<{ id: string; label: string; icon: IconName }> = [
    { id: 'account', label: 'Hesabım', icon: 'user' },
    { id: 'privacy', label: 'Gizlilik ve Güvenlik', icon: 'globe-lock' },
    { id: 'appearance', label: 'Görünüm', icon: 'palette' },
    { id: 'audio-video', label: 'Ses ve Görüntü', icon: 'mic' },
    { id: 'notifications', label: 'Bildirimler', icon: 'bell' },
    { id: 'keybinds', label: 'Tuş Atamaları', icon: 'key' },
    { id: 'streamer', label: 'Yayıncı Modu', icon: 'broadcast' },
    { id: 'system', label: 'Sistem ve Geliştirici', icon: 'terminal' },
    { id: 'about', label: 'Hakkında', icon: 'info' },
  ];

  interface DeepSettingOption {
    tabId: string;
    tabLabel: string;
    tabIcon: IconName;
    sectionId?: string;
    title: string;
    description: string;
    keywords: string[];
  }

  const ALL_SUB_SETTINGS: DeepSettingOption[] = [
    // Hesabım
    { tabId: 'account', tabLabel: 'Hesabım', tabIcon: 'user', sectionId: 'account-info', title: 'Profil Kartı & Bilgiler', description: 'Görünen ad, kullanıcı adı, biyografi, avatar, banner ve profil bağlantısı.', keywords: ['hesabım', 'profil', 'avatar', 'banner', 'görünen ad', 'kullanıcı adı', 'hakkımda', 'bağlantı'] },
    { tabId: 'account', tabLabel: 'Hesabım', tabIcon: 'user', sectionId: 'account-info', title: 'Profil Arka Planı (27 Gradyan)', description: '27 hazır açık ve koyu gradyan ile profil kartı arka planını özelleştirin.', keywords: ['profil arka planı', 'gradyan', 'gradient', 'renk'] },
    { tabId: 'account', tabLabel: 'Hesabım', tabIcon: 'user', sectionId: 'account-device', title: 'Cihaz & Kimlik Bilgileri', description: 'Cihaz adı, platform, cihaz kimliği ve kimlik parmak izi doğrulama.', keywords: ['cihaz', 'platform', 'cihaz kimliği', 'parmak izi', '5 sn göster'] },
    { tabId: 'account', tabLabel: 'Hesabım', tabIcon: 'user', sectionId: 'account-status', title: 'Oturumu Kapat', description: 'Hesap verilerini cihazda koruyarak mevcut oturumdan çıkış yapın.', keywords: ['oturumu kapat', 'çıkış'] },

    // Gizlilik ve Güvenlik
    { tabId: 'privacy', tabLabel: 'Gizlilik ve Güvenlik', tabIcon: 'globe-lock', sectionId: 'privacy-messages', title: 'Mesaj ve Etkileşim', description: 'Direkt mesaj gizliliği, arkadaşlık istekleri, çevrimiçi durum, okundu ve yazıyor bilgisi.', keywords: ['direkt mesaj', 'dm', 'arkadaşlık istekleri', 'çevrimiçi durum', 'okundu', 'yazıyor', 'aktivite', 'profil görünürlüğü'] },
    { tabId: 'privacy', tabLabel: 'Gizlilik ve Güvenlik', tabIcon: 'globe-lock', sectionId: 'privacy-filters', title: 'Filtre ve Engellenenler', description: 'Hassas medya filtresi, spam filtresi ve engellenen/yoksayılan kişiler.', keywords: ['hassas medya', 'spam', 'engellenenler', 'yoksayılanlar', 'engel'] },
    { tabId: 'privacy', tabLabel: 'Gizlilik ve Güvenlik', tabIcon: 'globe-lock', sectionId: 'privacy-security', title: 'Hesap Güvenliği & Bağlı Cihazlar', description: 'Beni hatırla, parola doğrulama, kurtarma kodu, bağlı cihazlar ve güvenilir bağlantılar.', keywords: ['beni hatırla', 'parola', 'kurtarma kodu', 'cihazlar', 'oturum', 'güvenilir bağlantılar', 'sızıntı'] },
    { tabId: 'privacy', tabLabel: 'Gizlilik ve Güvenlik', tabIcon: 'globe-lock', sectionId: 'privacy-data', title: 'Veri ve Yedekleme', description: 'Şifreli yedek dışa/içe aktarma ve yerel verileri temizleme.', keywords: ['yedek', 'dışa aktar', 'içe aktar', 'verileri temizle'] },

    // Görünüm
    { tabId: 'appearance', tabLabel: 'Görünüm', tabIcon: 'palette', sectionId: 'appearance-themes', title: 'Uygulama Temaları (20 Tema)', description: 'Koyu ve açık 20 tam uygulama teması arasında anında geçiş yapın.', keywords: ['görünüm', 'tema', 'oled', 'nordik', 'okyanus', 'zümrüt', 'ametist', 'kehribar', 'sakura', 'gündüz', 'pastel'] },

    // Ses ve Görüntü
    { tabId: 'audio-video', tabLabel: 'Ses ve Görüntü', tabIcon: 'mic', sectionId: 'av-voice', title: 'Mikrofon, Hoparlör & Ses İşleme', description: 'Cihaz seçimi, giriş profili, gürültü engelleme, yankı iptali ve mikrofon testi.', keywords: ['mikrofon', 'hoparlör', 'gürültü', 'yankı', 'agc', 'bas konuş', 'mikrofon testi'] },
    { tabId: 'audio-video', tabLabel: 'Ses ve Görüntü', tabIcon: 'mic', sectionId: 'av-camera', title: 'Kamera & Yayın Kalitesi', description: 'Kamera seçimi, aynalama, canlı önizleme ve varsayılan ekran paylaşımı kalitesi.', keywords: ['kamera', 'yayın kalitesi', 'önizleme', '1080p', '60 fps'] },
    { tabId: 'audio-video', tabLabel: 'Ses ve Görüntü', tabIcon: 'mic', sectionId: 'av-sounds', title: 'Ses Efektleri', description: 'Ses kanalı ve mesaj efektlerini açıp kapatın ve test edin.', keywords: ['ses efektleri', 'efekt test'] },
    { tabId: 'audio-video', tabLabel: 'Ses ve Görüntü', tabIcon: 'mic', sectionId: 'av-advanced', title: 'Gelişmiş Ses & Görüntü Ayarları', description: 'Ses paneli, zayıflatma, donanım hızlandırma, alt sistem ve sıfırlama.', keywords: ['ses paneli', 'zayıflatma', 'donanım hızlandırma', 'alt sistem', 'sıfırla'] },

    // Bildirimler
    { tabId: 'notifications', tabLabel: 'Bildirimler', tabIcon: 'bell', sectionId: 'notif-overview', title: 'Bildirim Tercihleri & Önizleme', description: 'Masaüstü bildirimleri, @bahsetme filtresi, Rahatsız Etmeyin, önizleme ve rozet.', keywords: ['bildirim', 'önizleme', 'masaüstü', 'bahsetme', 'dnd', 'görev çubuğu', 'rozet', 'tepki'] },
    { tabId: 'notifications', tabLabel: 'Bildirimler', tabIcon: 'bell', sectionId: 'notif-sounds', title: 'Bildirim Sesleri & Test', description: 'Ses seviyesi, kanal/mesaj/arama sesleri, Dinle butonları ve örnek bildirim.', keywords: ['sesler', 'dinle', 'örnek bildirim', 'çaldırma'] },

    // Tuş Atamaları
    { tabId: 'keybinds', tabLabel: 'Tuş Atamaları', tabIcon: 'key', sectionId: 'kb-global', title: 'Global Ses Kısayolları', description: 'Mikrofonu susturma, sağırlaştırma ve bas-konuş global kısayolları.', keywords: ['kısayol', 'sustur', 'sağırlaştır', 'bas konuş', 'ptt'] },
    { tabId: 'keybinds', tabLabel: 'Tuş Atamaları', tabIcon: 'key', sectionId: 'kb-custom', title: 'Özel Tuş Atamaları (+ Kısayol Ekle)', description: 'Kendi kısayol kombinasyonlarınızı oluşturun veya düzenleyin.', keywords: ['özel tuş', 'kısayol ekle', 'tuş atama'] },
    { tabId: 'keybinds', tabLabel: 'Tuş Atamaları', tabIcon: 'key', sectionId: 'kb-defaults', title: 'Varsayılan Klavye Kısayolları', description: 'Uygulama genelindeki yerleşik klavye kısayolları listesi.', keywords: ['varsayılan kısayollar', 'klavye'] },

    // Yayıncı Modu
    { tabId: 'streamer', tabLabel: 'Yayıncı Modu', tabIcon: 'broadcast', sectionId: 'yayinci-title', title: 'Yayıncı Modu & Ekran Paylaşımı Kalkanı', description: 'Ekran paylaşımı otomasyonu, koruma profili, sansür stili ve gizlenecek öğeler.', keywords: ['yayıncı', 'ekran paylaşımı', 'kalkan', 'sansür', 'bulanıklaştır'] },

    // Sistem ve Geliştirici
    { tabId: 'system', tabLabel: 'Sistem ve Geliştirici', tabIcon: 'terminal', sectionId: 'windows-settings-title', title: 'Windows Başlangıç & Tepsi', description: 'Bilgisayar açılışında başlatma ve sistem tepsisine küçültme.', keywords: ['windows', 'otomatik başlat', 'sistem tepsisi', 'tray'] },
    { tabId: 'system', tabLabel: 'Sistem ve Geliştirici', tabIcon: 'terminal', sectionId: 'system-developer', title: 'Geliştirici Modu & Bot Yönetimi', description: 'Geliştirici modu, ID kopyalama ve bot oluşturma/token/.env yönetimi.', keywords: ['geliştirici', 'bot', 'token', '.env', 'id kopyala'] },

    // Hakkında
    { tabId: 'about', tabLabel: 'Hakkında', tabIcon: 'info', sectionId: 'hakkinda-title', title: 'Sürüm, Güncelleme & Bağlantı Durumu', description: 'Uygulama sürümü, güncelleme denetimi, bağlantı durumu ve teknik bilgiler.', keywords: ['hakkında', 'sürüm', 'güncelleme', 'bağlantı durumu', 'teknik bilgiler', 'lisans'] },
  ];

  let searchQuery = $state('');
  let contentEl = $state<HTMLDivElement | null>(null);

  const deepSearchResults = $derived(
    searchQuery.trim()
      ? (() => {
          const q = searchQuery.toLowerCase().trim();
          const qWords = q.split(/\s+/).filter(w => w.length > 0);
          return ALL_SUB_SETTINGS.filter(item => {
            const text = `${item.title} ${item.description} ${item.keywords.join(' ')} ${item.tabLabel}`.toLowerCase();
            return qWords.every(w => text.includes(w));
          });
        })()
      : []
  );

  const GROUPS: Array<{ label: string; ids: string[] }> = [
    { label: 'KULLANICI', ids: ['account', 'privacy'] },
    { label: 'UYGULAMA', ids: ['appearance', 'audio-video', 'notifications', 'keybinds', 'streamer'] },
    { label: 'SİSTEM', ids: ['system', 'about'] },
  ];

  let overlayEl = $state<HTMLDivElement | null>(null);
  let overlayMouseDown = false;
  let cleanupTrap: (() => void) | null = null;
  let cleanupEsc: (() => void) | null = null;

  $effect(() => {
    if (!ui.openModal) return;
    cleanupTrap?.();
    cleanupTrap = null;
    cleanupEsc?.();
    cleanupEsc = null;
    const overlay = overlayEl;
    if (!overlay) return;
    tick().then(() => {
      cleanupTrap?.();
      cleanupTrap = createFocusTrap(overlay);
    });
    cleanupEsc = handleEscape(() => uiStore.closeModal());
    return () => {
      cleanupTrap?.();
      cleanupTrap = null;
      cleanupEsc?.();
      cleanupEsc = null;
    };
  });

  function onOverlayMouseDown(e: MouseEvent) {
    overlayMouseDown = e.target === overlayEl;
  }

  function onOverlayClick(e: MouseEvent) {
    if (e.target === overlayEl && overlayMouseDown) uiStore.closeModal();
    overlayMouseDown = false;
  }

  async function scrollToSection(sectionId: string) {
    await tick();
    const target = contentEl?.querySelector(`#${CSS.escape(sectionId)}`) as HTMLElement | null;
    if (target instanceof HTMLDetailsElement) {
      target.open = true;
    }
    target?.scrollIntoView({ behavior: 'smooth', block: 'start' });
  }

  function selectTab(tabId: string) {
    searchQuery = '';
    uiStore.setSettingsTab(tabId);
    if (contentEl) contentEl.scrollTop = 0;
  }

  async function jumpToSetting(tabId: string, sectionId?: string) {
    uiStore.setSettingsTab(tabId);
    searchQuery = '';
    if (sectionId) {
      await tick();
      await scrollToSection(sectionId);
    } else if (contentEl) {
      contentEl.scrollTop = 0;
    }
  }
</script>

<div
  class="veil-overlay"
  bind:this={overlayEl}
  role="presentation"
  onmousedown={onOverlayMouseDown}
  onclick={onOverlayClick}
>
  <div
    class="veil-modal veil-modal-lg veil-settings-modal"
    role="dialog"
    aria-modal="true"
    aria-label="Ayarlar"
  >
    <div class="veil-settings">
      <nav class="veil-settings-nav" aria-label="Ayarlar sekmeleri">
        <div class="veil-settings-search">
          <Icon name="search" size={14} />
          <input
            type="text"
            class="veil-settings-search-input"
            placeholder="Seçenek veya ayar ara…"
            aria-label="Ayarlarda ara"
            bind:value={searchQuery}
          />
          {#if searchQuery}
            <button
              type="button"
              class="btn-icon"
              style="width: 20px; height: 20px;"
              title="Aramayı temizle"
              onclick={() => (searchQuery = '')}
            >
              <Icon name="x" size={12} />
            </button>
          {/if}
        </div>

        {#each GROUPS as group (group.label)}
          <div class="veil-settings-section-label">{group.label}</div>
          {#each tabs.filter(t => group.ids.includes(t.id)) as tab (tab.id)}
            {@const matchCount = deepSearchResults.filter(r => r.tabId === tab.id).length}
            {@const hasMatches = !searchQuery.trim() || matchCount > 0}
            {@const isActiveTab = !searchQuery && ui.settingsTab === tab.id}
            <button
              type="button"
              class="veil-settings-nav-item"
              class:active={isActiveTab}
              class:dimmed={searchQuery.trim() && !hasMatches}
              aria-current={isActiveTab ? 'page' : undefined}
              onclick={() => selectTab(tab.id)}
            >
              <span class="veil-settings-nav-icon" aria-hidden="true"><Icon name={tab.icon} size={17} /></span>
              <span class="veil-settings-nav-label">{tab.label}</span>
              {#if searchQuery.trim() && matchCount > 0}
                <span class="veil-nav-match-pill">{matchCount}</span>
              {/if}
            </button>
          {/each}
        {/each}
      </nav>

      <div class="veil-settings-content" bind:this={contentEl} tabindex="-1">
        <button
          type="button"
          class="btn-icon veil-settings-close-btn"
          aria-label="Ayarları kapat"
          title="Kapat (ESC)"
          onclick={() => uiStore.closeModal()}
        >
          <Icon name="x" size={16} />
        </button>
        {#if searchQuery.trim()}
          <div class="veil-settings-search-results">
            <div class="veil-search-res-header">
              <h3>"{searchQuery}" için Arama Sonuçları</h3>
              <span class="badge">{deepSearchResults.length} seçenek bulundu</span>
            </div>

            {#if deepSearchResults.length === 0}
              <div class="veil-search-empty">
                <Icon name="search" size={32} class="text-muted" />
                <p>Aradığınız kelimeye uygun bir ayar veya seçenek bulunamadı.</p>
              </div>
            {:else}
              <div class="veil-search-results-list">
                {#each deepSearchResults as res (res.tabId + res.title)}
                  <div class="veil-search-result-card">
                    <div class="veil-search-card-meta">
                      <span class="veil-search-tab-pill">
                        <Icon name={res.tabIcon} size={12} />
                        {res.tabLabel}
                      </span>
                      <h4 class="veil-search-card-title">{res.title}</h4>
                      <p class="veil-search-card-desc">{res.description}</p>
                    </div>
                    <button
                      type="button"
                      class="btn btn-secondary btn-sm"
                      onclick={() => void jumpToSetting(res.tabId, res.sectionId)}
                    >
                      <span>Ayara Git</span>
                      <Icon name="arrow-right" size={14} />
                    </button>
                  </div>
                {/each}
              </div>
            {/if}
          </div>
        {:else if ui.settingsTab === 'account'}
          <AccountSettings />
        {:else if ui.settingsTab === 'privacy'}
          <PrivacySettings />
        {:else if ui.settingsTab === 'appearance'}
          <AppearanceSettings />
        {:else if ui.settingsTab === 'audio-video'}
          <AudioVideoSettings />
        {:else if ui.settingsTab === 'notifications'}
          <NotificationSettings />
        {:else if ui.settingsTab === 'keybinds'}
          <KeybindsSettings />
        {:else if ui.settingsTab === 'streamer'}
          <StreamerSettings />
        {:else if ui.settingsTab === 'system'}
          <WindowsSettings />
          <div id="system-developer" style="margin-top: var(--space-5);">
            <DeveloperSettings />
          </div>
        {:else if ui.settingsTab === 'about'}
          <AboutSettings />
        {:else}
          <AccountSettings />
        {/if}
      </div>
    </div>
  </div>
</div>

<style>
  .veil-settings-modal {
    max-width: 1020px;
    height: min(760px, 88dvh);
  }
  .veil-settings-modal :global(.veil-modal-body) { display: none; }
  .veil-settings-content {
    position: relative;
  }
  .veil-settings-close-btn {
    position: sticky;
    top: 0;
    float: right;
    z-index: 4;
    width: 32px;
    height: 32px;
    border-radius: var(--radius-full);
    border: 1px solid var(--veil-border-subtle);
    background: var(--veil-bg-elevated);
    color: var(--veil-text-secondary);
  }
  .veil-settings-close-btn:hover {
    color: var(--veil-text-primary);
    border-color: var(--veil-border-default);
  }
  .veil-settings-nav-item {
    height: 36px;
    padding: 0 var(--space-3);
    display: flex;
    align-items: center;
    gap: var(--space-2);
    width: 100%;
    border: none;
    background: transparent;
    border-radius: var(--radius-md);
    cursor: pointer;
    font-size: var(--text-sm);
    font-weight: 500;
    font-family: var(--font-sans);
    color: var(--veil-text-secondary);
    transition: background var(--t-fast), color var(--t-fast);
    margin-bottom: 2px;
    position: relative;
    text-align: left;
  }
  .veil-settings-nav-item:hover {
    background: var(--veil-bg-elevated);
    color: var(--veil-text-primary);
  }
  .veil-settings-nav-item.active {
    background: var(--veil-brand-subtle);
    color: var(--veil-text-primary);
    font-weight: 600;
  }
  .veil-settings-nav-item.dimmed {
    opacity: 0.45;
  }
  .veil-nav-match-pill {
    font-size: 10px;
    font-weight: 700;
    padding: 1px 6px;
    border-radius: var(--radius-full);
    background: var(--veil-brand);
    color: #fff;
  }
  .veil-settings-nav-icon {
    width: 24px;
    height: 24px;
    display: flex;
    align-items: center;
    justify-content: center;
    flex-shrink: 0;
    border-radius: var(--radius-sm);
    background: transparent;
    transition: background var(--t-fast), color var(--t-fast);
  }
  .veil-settings-nav-item.active .veil-settings-nav-icon {
    background: var(--veil-brand);
    color: #fff;
  }
  .veil-settings-nav-label {
    flex: 1;
    min-width: 0;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .veil-settings-section-label {
    padding-top: var(--space-3);
    padding-bottom: var(--space-1);
    font-size: 10.5px;
    letter-spacing: 0.08em;
  }
  .veil-settings-section-label:first-child { padding-top: 0; }

  .veil-settings-search {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    padding: 0 var(--space-3);
    margin-bottom: var(--space-2);
    background: var(--veil-bg-elevated);
    border: 1px solid var(--veil-border-subtle);
    border-radius: var(--radius-md);
    color: var(--veil-text-muted);
    transition: border-color var(--t-fast);
  }
  .veil-settings-search:focus-within {
    border-color: var(--veil-brand);
  }
  .veil-settings-search-input {
    flex: 1;
    min-width: 0;
    border: none;
    background: transparent;
    color: var(--veil-text-primary);
    font-size: var(--text-sm);
    font-family: var(--font-sans);
    padding: 7px 0;
    outline: none;
  }
  .veil-settings-search-input::placeholder {
    color: var(--veil-text-disabled);
  }

  .veil-settings-search-results {
    display: flex;
    flex-direction: column;
    gap: var(--space-4);
  }

  .veil-search-res-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding-bottom: var(--space-3);
    border-bottom: 1px solid var(--veil-border-subtle);
  }

  .veil-search-res-header h3 {
    font-size: 1.1rem;
    font-weight: 700;
    color: var(--veil-text-primary);
    margin: 0;
  }

  .veil-search-results-list {
    display: flex;
    flex-direction: column;
    gap: var(--space-3);
  }

  .veil-search-result-card {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-4);
    padding: var(--space-4);
    background: var(--veil-bg-elevated);
    border: 1px solid var(--veil-border-subtle);
    border-radius: var(--radius-lg);
    transition: all 0.15s ease;
  }

  .veil-search-result-card:hover {
    border-color: var(--veil-brand);
    background: var(--veil-bg-surface);
  }

  .veil-search-card-meta {
    display: flex;
    flex-direction: column;
    gap: 4px;
  }

  .veil-search-tab-pill {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    font-size: 11px;
    font-weight: 700;
    color: var(--veil-brand);
    text-transform: uppercase;
    letter-spacing: 0.05em;
  }

  .veil-search-card-title {
    font-size: 14px;
    font-weight: 700;
    color: var(--veil-text-primary);
    margin: 0;
  }

  .veil-search-card-desc {
    font-size: 12px;
    color: var(--veil-text-secondary);
    line-height: 1.4;
    margin: 0;
  }

  .veil-search-empty {
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    padding: var(--space-8);
    text-align: center;
    gap: var(--space-3);
    color: var(--veil-text-muted);
  }
</style>
