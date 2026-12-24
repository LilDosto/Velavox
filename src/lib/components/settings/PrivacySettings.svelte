<script lang="ts">
  import { onMount } from 'svelte';
  import { save, open } from '@tauri-apps/plugin-dialog';
  import Toggle from '../ui/Toggle.svelte';
  import VeilSelect from '../ui/VeilSelect.svelte';
  import Icon from '../ui/Icon.svelte';
  import {
    settingsApi,
    identityApi,
    dataApi,
    privacyToolsApi,
    type AppSettings,
    type PresenceVisibility,
    type SessionInfo,
  } from '$lib/api/tauri';
  import { privacySettingsStore } from '$lib/stores/privacySettings';
  import {
    settingsPrefs,
    type ContentFilterLevel,
    type ProfileDiscoverability,
    type SpamFilterMode,
  } from '$lib/stores/settingsPrefs';
  import { trustedDomainsStore } from '$lib/stores/trustedDomains';
  import { richEmbedsEnabled } from '$lib/stores/richEmbeds';
  import { friendsStore } from '$lib/stores/friends';
  import { toastStore } from '$lib/stores/notifications';
  import { authStore } from '$lib/stores/auth';
  import { resetActivityStore } from '$lib/stores/activity';
  import { uiStore } from '$lib/stores/ui';
  import { formatRelativeTime } from '$lib/utils/format';
  import { copyText } from '$lib/utils/clipboard';

  type ActivityAwareSettings = AppSettings & { showActivity?: boolean };

  const CONTENT_FILTER_OPTIONS: Array<{ value: ContentFilterLevel; label: string }> = [
    { value: 'show', label: 'Göster' },
    { value: 'blur', label: 'Bulanıklaştır' },
    { value: 'block', label: 'Engelle' },
  ];

  const SPAM_OPTIONS: Array<{ value: SpamFilterMode; label: string }> = [
    { value: 'all', label: 'Tüm spamları filtrele' },
    { value: 'non_friends', label: 'Arkadaş olmayanlar (Önerilen)' },
    { value: 'none', label: 'Filtreleme' },
  ];

  let clearingActivity = $state(false);

  async function handleClearAllActivity() {
    if (clearingActivity) return;
    const confirmed = await uiStore.confirm(
      'Yerel oynama/dinleme geçmişin, aktivite rozetlerin ve profilindeki aktivite özeti kalıcı olarak silinecek. Mesajların, arkadaşların ve sunucuların etkilenmez. Devam etmek istiyor musun?',
      {
        title: 'Tüm Oyun ve Müzik Aktivitemi Sil',
        confirmLabel: 'Kalıcı Olarak Sil',
        danger: true,
      },
    );
    if (!confirmed) return;

    clearingActivity = true;
    try {
      const res = await privacyToolsApi.clearAllActivityHistory();
      authStore.updateIdentity({
        totalGameSeconds: 0,
        totalMusicSeconds: 0,
        uniqueGamesCount: 0,
        uniqueArtistsCount: 0,
      });
      resetActivityStore();
      if (res.remoteCleared) {
        toastStore.success('Tüm oyun ve müzik aktivite geçmişin kalıcı olarak silindi.');
      } else {
        toastStore.warning(
          res.remoteError
            ? `Yerel geçmiş silindi, ancak uzak temizlik tamamlanamadı: ${res.remoteError}`
            : 'Yerel aktivite geçmişi silindi; uzak profil temizliği ağ bağlantısı kurulduğunda yenilenecek.',
        );
      }
    } catch (e) {
      toastStore.error('Aktivite geçmişi silinemedi: ' + String(e));
    } finally {
      clearingActivity = false;
    }
  }

  let settings = $state<AppSettings | null>(null);
  let loading = $state(true);

  // Account security & sessions state
  let autoUnlock = $state(false);
  let autoUnlockBusy = $state(false);
  let sessions = $state<SessionInfo[]>([]);
  let loadingSessions = $state(true);
  let recoveryCode = $state<string | null>(null);
  let recoveryError = $state<string | null>(null);
  let busy = $state(false);

  // Blocked & ignored users
  const blockedUsers = $derived($friendsStore.friends.filter((f) => f.status === 'blocked'));
  const ignoredUsers = $derived($settingsPrefs.ignoredUsers);
  let unblockingId = $state<string | null>(null);

  // Trusted domains
  const trustedConfig = $derived($trustedDomainsStore);
  let newDomainInput = $state('');
  let newDomainError = $state<string | null>(null);

  onMount(async () => {
    void friendsStore.load().catch(() => {});
    try {
      settings = await settingsApi.get();
      privacySettingsStore.sync(settings);
    } catch {
      toastStore.error('Gizlilik ayarları yüklenemedi.');
    } finally {
      loading = false;
    }

    try {
      autoUnlock = await identityApi.hasAutoUnlock();
    } catch { /* ignored */ }

    await loadSessions();
  });

  async function saveSetting(patch: Partial<AppSettings>) {
    if (!settings) return;
    const previous = settings;
    const next = { ...settings, ...patch };
    settings = next;
    try {
      settings = await settingsApi.update(next);
      privacySettingsStore.sync(settings);
      window.dispatchEvent(new CustomEvent('veilanon:settings-updated'));
      toastStore.success('Ayarlar kaydedildi.');
    } catch {
      settings = previous;
      toastStore.error('Ayarlar kaydedilemedi.');
    }
  }

  async function toggleAutoUnlock(enabled: boolean) {
    if (autoUnlockBusy) return;
    autoUnlockBusy = true;
    if (enabled) {
      const pass = await uiStore.promptInput('Açılışta oturumu hatırlamak için parolanı gir:', {
        title: 'Bu Cihazda Beni Hatırla',
        secret: true,
        confirmLabel: 'Kaydet',
      });
      if (!pass) {
        autoUnlockBusy = false;
        return;
      }
      try {
        await identityApi.setAutoUnlock(true, pass);
        autoUnlock = true;
        toastStore.success('Otomatik kilit açma açıldı.');
      } catch {
        autoUnlock = false;
        toastStore.error('Parola doğrulanamadı.');
      } finally {
        autoUnlockBusy = false;
      }
    } else {
      try {
        await identityApi.setAutoUnlock(false);
        autoUnlock = false;
        toastStore.success('Otomatik kilit açma kapatıldı.');
      } catch {
        toastStore.error('İşlem başarısız.');
      } finally {
        autoUnlockBusy = false;
      }
    }
  }

  async function loadSessions() {
    loadingSessions = true;
    const timeout = new Promise<never>((_, reject) =>
      setTimeout(() => reject(new Error('timeout')), 8000)
    );
    try {
      sessions = await Promise.race([identityApi.listSessions(), timeout]);
    } catch {
      sessions = [];
    } finally {
      loadingSessions = false;
    }
  }

  async function revokeSession(deviceId: string) {
    const ok = await uiStore.confirm(
      'Bu cihazdaki oturumu sonlandırmak istediğine emin misin?',
      { title: 'Oturumu Sonlandır', confirmLabel: 'Sonlandır', danger: true }
    );
    if (!ok) return;
    try {
      await identityApi.revokeSession(deviceId);
      toastStore.success('Oturum sonlandırıldı.');
      await loadSessions();
    } catch {
      toastStore.error('Oturum sonlandırılamadı.');
    }
  }

  async function verifyPassphrase() {
    const pass = await uiStore.promptInput('Mevcut parolanı gir:', {
      title: 'Parolayı Doğrula',
      secret: true,
      confirmLabel: 'Doğrula',
    });
    if (!pass) return;
    try {
      const ok = await identityApi.verifyPassphrase(pass);
      toastStore[ok ? 'success' : 'error'](ok ? 'Parola doğru.' : 'Parola yanlış.');
    } catch {
      toastStore.error('Doğrulama yapılamadı.');
    }
  }

  async function showRecoveryCode() {
    if (recoveryCode) {
      recoveryCode = null;
      return;
    }
    recoveryError = null;
    const pass = await uiStore.promptInput('Kurtarma kodunu görmek için parolanı gir:', {
      title: 'Kurtarma Kodu',
      secret: true,
      confirmLabel: 'Göster',
    });
    if (!pass) return;
    try {
      recoveryCode = await identityApi.getRecoveryCode(pass);
      toastStore.warning('Kurtarma kodunu güvenli bir yerde sakla.');
    } catch {
      recoveryError = 'Parola yanlış veya kod alınamadı.';
    }
  }

  async function checkPasswordLeak() {
    const pass = await uiStore.promptInput('Denetlemek istediğin parolayı gir (parolan cihazdan dışarı gönderilmez):', {
      title: 'Parola Güvenlik Kontrolü',
      secret: true,
      confirmLabel: 'Kontrol Et',
    });
    if (!pass) return;
    try {
      const res = await privacyToolsApi.checkPasswordPwned(pass);
      if (res.isPwned) {
        toastStore.error(`Bu parola bilinen ${res.breachCount.toLocaleString('tr-TR')} sızıntıda yer alıyor; değiştirmeni öneririz.`);
      } else {
        toastStore.success('Bu parola bilinen veri sızıntılarında bulunamadı.');
      }
    } catch {
      toastStore.error('Kontrol servisine ulaşılamadı.');
    }
  }

  async function unblockUser(userId: string, name: string) {
    if (unblockingId) return;
    unblockingId = userId;
    try {
      await friendsStore.unblock(userId);
      toastStore.success(`${name} engeli kaldırıldı.`);
    } catch {
      toastStore.error('Engel kaldırılamadı.');
    } finally {
      unblockingId = null;
    }
  }

  function handleAddDomain() {
    newDomainError = null;
    const clean = newDomainInput.trim().toLowerCase();
    if (!clean) return;
    if (!clean.includes('.') || clean.length < 3) {
      newDomainError = 'Geçerli bir alan adı gir (örn. ornek.com).';
      return;
    }
    trustedDomainsStore.addTrustedDomain(clean);
    newDomainInput = '';
    toastStore.success(`${clean} güvenilir sitelere eklendi.`);
  }

  async function exportData() {
    const path = await save({
      title: 'Velavox yedek dosyası',
      defaultPath: 'velavox-backup.ldchat',
      filters: [{ name: 'Velavox arşivi', extensions: ['ldchat', 'veil', 'zip'] }],
    });
    if (!path) return;
    busy = true;
    try {
      await dataApi.exportData(path);
      toastStore.success('Yedek dışa aktarıldı.');
    } catch {
      toastStore.error('Dışa aktarma başarısız.');
    } finally {
      busy = false;
    }
  }

  async function importData() {
    const path = await open({
      title: 'Velavox yedeği seç',
      multiple: false,
      filters: [{ name: 'Velavox arşivi', extensions: ['ldchat', 'veil', 'zip'] }],
    });
    if (!path || typeof path !== 'string') return;
    const pass = await uiStore.promptInput('Yedeği açmak için parolanı gir:', {
      title: 'Verileri İçe Aktar',
      secret: true,
      confirmLabel: 'Aç',
    });
    if (!pass) return;
    busy = true;
    try {
      await dataApi.importData({ archivePath: path, passphrase: pass });
      toastStore.success('Veriler içe aktarıldı.');
    } catch {
      toastStore.error('İçe aktarma başarısız.');
    } finally {
      busy = false;
    }
  }

  async function clearLocalData() {
    const confirmed = await uiStore.confirm(
      'Bu cihazdaki tüm yerel veriler kalıcı olarak silinecek. Devam edilsin mi?',
      { title: 'Yerel Verileri Temizle', confirmLabel: 'Temizle', danger: true }
    );
    if (!confirmed) return;
    const pass = await uiStore.promptInput('Onaylamak için parolanı gir:', {
      title: 'Yerel Verileri Temizle',
      secret: true,
      confirmLabel: 'Sil',
    });
    if (!pass) return;
    busy = true;
    try {
      await dataApi.clearLocalData(pass);
      toastStore.success('Yerel veriler temizlendi.');
    } catch {
      toastStore.error('Temizleme başarısız.');
    } finally {
      busy = false;
    }
  }
</script>

<section aria-labelledby="gizlilik-title">
  <h2 class="veil-settings-title" id="gizlilik-title">Gizlilik ve Güvenlik</h2>

  {#if loading}
    <div class="veil-spinner" style="margin:3rem auto;"></div>
  {:else if settings}
    <!-- ── MESAJ VE ETKİLEŞİM ─────────────────────────────────────────── -->
    <div class="veil-settings-group" id="privacy-messages">
      <div class="veil-settings-group-label">Mesaj ve Etkileşim</div>

      <div class="veil-settings-row">
        <div class="veil-settings-row-info">
          <div class="veil-settings-row-label">Direkt Mesaj Gizliliği</div>
          <div class="veil-settings-row-desc">Kimlerin sana direkt mesaj gönderebileceğini seç.</div>
        </div>
        <VeilSelect
          options={[
            { value: 'everyone', label: 'Herkes' },
            { value: 'friends', label: 'Yalnızca Arkadaşlar' },
            { value: 'same_server', label: 'Aynı Sunucudakiler' },
            { value: 'nobody', label: 'Kimse' },
          ]}
          value={$authStore.dmPrivacy || 'everyone'}
          label="Direkt mesaj gizliliği"
          onChange={(v) => authStore.setDmPrivacy(v as any)}
        />
      </div>

      <div class="veil-settings-row">
        <div class="veil-settings-row-info">
          <div class="veil-settings-row-label">Çevrimiçi Durum</div>
          <div class="veil-settings-row-desc">Çevrimiçi olup olmadığını kimlerin görebileceğini belirle.</div>
        </div>
        <VeilSelect
          options={[
            { value: 'everyone', label: 'Herkes' },
            { value: 'contacts_only', label: 'Yalnızca arkadaşlar' },
            { value: 'nobody', label: 'Kimse' },
          ]}
          value={settings.presenceVisibility}
          label="Çevrimiçi durum görünürlüğü"
          onChange={(v) => void saveSetting({ presenceVisibility: v as PresenceVisibility })}
        />
      </div>

      <div class="veil-settings-row">
        <div class="veil-settings-row-info">
          <div class="veil-settings-row-label">Profil Görünürlüğü</div>
          <div class="veil-settings-row-desc">Profil kartın ve biyografinin kimlere açılacağını seç.</div>
        </div>
        <VeilSelect
          options={[
            { value: 'everyone', label: 'Herkes' },
            { value: 'friends', label: 'Yalnızca Arkadaşlar' },
            { value: 'nobody', label: 'Kimse' },
          ]}
          value={$settingsPrefs.profileDiscoverability}
          label="Profil görünürlüğü"
          onChange={(v) => {
            settingsPrefs.update({ profileDiscoverability: v as ProfileDiscoverability });
            toastStore.success('Profil görünürlüğü güncellendi.');
          }}
        />
      </div>

      <div class="veil-settings-row">
        <div class="veil-settings-row-info">
          <div class="veil-settings-row-label">Arkadaşlık İstekleri</div>
          <div class="veil-settings-row-desc">Kimlerden arkadaşlık isteği alacağını seç.</div>
        </div>
        <div class="veil-inline-toggles">
          <label class="veil-chip-toggle">
            <input
              type="checkbox"
              checked={$settingsPrefs.friendReqEveryone}
              onchange={(e) => settingsPrefs.update({ friendReqEveryone: e.currentTarget.checked })}
            />
            <span>Herkes</span>
          </label>
          <label class="veil-chip-toggle">
            <input
              type="checkbox"
              checked={$settingsPrefs.friendReqMutualFriends}
              onchange={(e) => settingsPrefs.update({ friendReqMutualFriends: e.currentTarget.checked })}
            />
            <span>Ortak arkadaşlar</span>
          </label>
          <label class="veil-chip-toggle">
            <input
              type="checkbox"
              checked={$settingsPrefs.friendReqServerMembers}
              onchange={(e) => settingsPrefs.update({ friendReqServerMembers: e.currentTarget.checked })}
            />
            <span>Sunucu üyeleri</span>
          </label>
        </div>
      </div>

      <div class="veil-settings-row">
        <div class="veil-settings-row-info">
          <div class="veil-settings-row-label">Okundu Bildirimleri</div>
          <div class="veil-settings-row-desc">Mesajları okuduğunda karşı tarafa okundu bilgisi iletir.</div>
        </div>
        <Toggle
          checked={settings.showReadReceipts}
          onChange={(v) => void saveSetting({ showReadReceipts: v })}
          label="Okundu bildirimleri"
        />
      </div>

      <div class="veil-settings-row">
        <div class="veil-settings-row-info">
          <div class="veil-settings-row-label">Yazıyor Göstergesi</div>
          <div class="veil-settings-row-desc">Mesaj yazarken karşı tarafa yazıyor bilgisi gösterir.</div>
        </div>
        <Toggle
          checked={settings.showTypingIndicator}
          onChange={(v) => void saveSetting({ showTypingIndicator: v })}
          label="Yazıyor göstergesi"
        />
      </div>

      <div class="veil-settings-row">
        <div class="veil-settings-row-info">
          <div class="veil-settings-row-label">Oyun &amp; Müzik Aktivitesi</div>
          <div class="veil-settings-row-desc">Oynadığın oyun veya dinlediğin şarkı profilinde görünür.</div>
        </div>
        <Toggle
          checked={(settings as ActivityAwareSettings).showActivity !== false}
          onChange={(v) => void saveSetting({ showActivity: v } as unknown as Partial<AppSettings>)}
          label="Oyun ve müzik aktivitesi"
        />
      </div>

      <div class="veil-settings-row">
        <div class="veil-settings-row-info">
          <div class="veil-settings-row-label">Tüm Oyun ve Müzik Aktivitemi Sil</div>
          <div class="veil-settings-row-desc">
            Aktiviteyi gizlemek geçmişini silmez. Bu işlem ise yerel oynama/dinleme geçmişini, rozetlerini ve profilindeki aktivite özetini kalıcı olarak siler.
          </div>
        </div>
        <button
          type="button"
          class="btn btn-danger btn-sm"
          disabled={clearingActivity}
          onclick={() => void handleClearAllActivity()}
        >
          {clearingActivity ? 'Siliniyor...' : 'Tüm Oyun ve Müzik Aktivitemi Sil'}
        </button>
      </div>

      <div class="veil-settings-row">
        <div class="veil-settings-row-info">
          <div class="veil-settings-row-label">Medyayı Otomatik İndir</div>
          <div class="veil-settings-row-desc">Sohbet açıldığında görsel ve dosya eklerini otomatik yükler.</div>
        </div>
        <Toggle
          checked={settings.autoDownloadMedia}
          onChange={(v) => void saveSetting({ autoDownloadMedia: v })}
          label="Medyayı otomatik indir"
        />
      </div>

      <div class="veil-settings-row">
        <div class="veil-settings-row-info">
          <div class="veil-settings-row-label">Bağlantı Önizlemeleri</div>
          <div class="veil-settings-row-desc">Mesajlardaki web bağlantıları için özet kartları gösterir.</div>
        </div>
        <Toggle
          checked={settings.linkPreviews}
          onChange={(v) => void saveSetting({ linkPreviews: v })}
          label="Bağlantı önizlemeleri"
        />
      </div>
    </div>

    <!-- ── FİLTRE VE ENGELLENENLER ──────────────────────────────────────── -->
    <div class="veil-settings-group" id="privacy-filters">
      <div class="veil-settings-group-label">Filtre ve Engellenenler</div>

      <div class="veil-settings-row">
        <div class="veil-settings-row-info">
          <div class="veil-settings-row-label">Hassas Medya (Diğer DM'ler)</div>
          <div class="veil-settings-row-desc">Arkadaşın olmayan kişilerden gelen hassas medyaları denetler.</div>
        </div>
        <VeilSelect
          options={CONTENT_FILTER_OPTIONS}
          value={$settingsPrefs.dmFilterOthers}
          label="Diğer DM hassas medya filtresi"
          onChange={(v) => settingsPrefs.update({ dmFilterOthers: v as ContentFilterLevel })}
        />
      </div>

      <div class="veil-settings-row">
        <div class="veil-settings-row-info">
          <div class="veil-settings-row-label">Hassas Medya (Sunucular)</div>
          <div class="veil-settings-row-desc">Sunucu kanallarındaki hassas medya eklerini denetler.</div>
        </div>
        <VeilSelect
          options={CONTENT_FILTER_OPTIONS}
          value={$settingsPrefs.serverChannelFilter}
          label="Sunucu kanalları hassas medya filtresi"
          onChange={(v) => settingsPrefs.update({ serverChannelFilter: v as ContentFilterLevel })}
        />
      </div>

      <div class="veil-settings-row">
        <div class="veil-settings-row-info">
          <div class="veil-settings-row-label">Spam Filtresi</div>
          <div class="veil-settings-row-desc">Şüpheli veya istenmeyen mesajların nasıl filtreleneceğini seç.</div>
        </div>
        <VeilSelect
          options={SPAM_OPTIONS}
          value={$settingsPrefs.spamFilterMode}
          label="Spam filtresi"
          onChange={(v) => settingsPrefs.update({ spamFilterMode: v as SpamFilterMode })}
        />
      </div>

      {#if blockedUsers.length === 0 && ignoredUsers.length === 0}
        <div class="veil-empty-list-card">
          <Icon name="shield" size={16} />
          <span>Engellenen veya yoksayılan kullanıcı yok.</span>
        </div>
      {:else}
        {#each blockedUsers as user (user.userId)}
          <div class="veil-settings-row">
            <div class="veil-settings-row-info">
              <div class="veil-settings-row-label">{user.displayName || user.username}</div>
              <div class="veil-settings-row-desc">@{user.username} · Engellendi</div>
            </div>
            <button
              type="button"
              class="btn btn-secondary btn-sm"
              disabled={unblockingId === user.userId}
              onclick={() => void unblockUser(user.userId, user.displayName || user.username)}
            >
              Engeli Kaldır
            </button>
          </div>
        {/each}

        {#each ignoredUsers as user (user.userId)}
          <div class="veil-settings-row">
            <div class="veil-settings-row-info">
              <div class="veil-settings-row-label">{user.displayName || user.username}</div>
              <div class="veil-settings-row-desc">@{user.username} · Yoksayıldı</div>
            </div>
            <button
              type="button"
              class="btn btn-secondary btn-sm"
              onclick={() => {
                settingsPrefs.removeIgnoredUser(user.userId);
                toastStore.info(`${user.displayName || user.username} listeden çıkarıldı.`);
              }}
            >
              Kaldır
            </button>
          </div>
        {/each}
      {/if}
    </div>

    <!-- ── HESAP GÜVENLİĞİ ──────────────────────────────────────────────── -->
    <div class="veil-settings-group" id="privacy-security">
      <div class="veil-settings-group-label">Hesap Güvenliği</div>

      <div class="veil-settings-row">
        <div class="veil-settings-row-info">
          <div class="veil-settings-row-label">Bu Cihazda Beni Hatırla</div>
          <div class="veil-settings-row-desc">Açılışta parola sormadan oturumu doğrudan açar.</div>
        </div>
        <Toggle
          checked={autoUnlock}
          disabled={autoUnlockBusy}
          onChange={toggleAutoUnlock}
          label="Bu cihazda beni hatırla"
        />
      </div>

      <div class="veil-security-actions">
        <button class="veil-security-btn" type="button" onclick={verifyPassphrase}>
          <span class="veil-security-btn-icon"><Icon name="lock" size={17} /></span>
          <span class="veil-security-btn-info">
            <span class="veil-security-btn-label">Parolayı Doğrula</span>
            <span class="veil-security-btn-desc">Mevcut hesap parolanı test et.</span>
          </span>
          <Icon name="arrow-right" size={14} class="veil-security-btn-arrow" />
        </button>

        <button class="veil-security-btn" type="button" onclick={showRecoveryCode}>
          <span class="veil-security-btn-icon"><Icon name="key" size={17} /></span>
          <span class="veil-security-btn-info">
            <span class="veil-security-btn-label">{recoveryCode ? 'Kurtarma Kodunu Gizle' : 'Kurtarma Kodunu Göster'}</span>
            <span class="veil-security-btn-desc">Parolanı unutursan hesabına erişmeni sağlar.</span>
          </span>
          <Icon name="arrow-right" size={14} class="veil-security-btn-arrow" />
        </button>

        <button class="veil-security-btn" type="button" onclick={checkPasswordLeak}>
          <span class="veil-security-btn-icon"><Icon name="shield" size={17} /></span>
          <span class="veil-security-btn-info">
            <span class="veil-security-btn-label">Parola Güvenlik Kontrolü</span>
            <span class="veil-security-btn-desc">Parolanın bilinen sızıntılarda yer alıp almadığını kontrol et.</span>
          </span>
          <Icon name="arrow-right" size={14} class="veil-security-btn-arrow" />
        </button>
      </div>

      {#if recoveryCode}
        <div class="veil-recovery-box">
          <div class="veil-recovery-head">
            <span class="veil-recovery-label">
              <Icon name="key" size={14} />
              <span>Kurtarma Kodun</span>
            </span>
            <button
              type="button"
              class="btn btn-secondary btn-sm"
              onclick={async () => { await copyText(recoveryCode!); toastStore.success('Kurtarma kodu kopyalandı.'); }}
            >
              <Icon name="copy" size={14} />
              <span>Kopyala</span>
            </button>
          </div>
          <pre class="veil-recovery" aria-label="Kurtarma kodu">{recoveryCode}</pre>
        </div>
      {/if}
      {#if recoveryError}
        <p class="veil-form-error">{recoveryError}</p>
      {/if}

      <!-- Bağlı Cihazlar -->
      <div class="veil-settings-subgroup-title">Bağlı Cihazlar</div>
      {#if loadingSessions}
        <div class="veil-spinner" style="margin:0.75rem 0;"></div>
      {:else if sessions.length === 0}
        <p class="veil-settings-row-desc">Başka aktif cihaz bulunamadı.</p>
      {:else}
        {#each sessions as s (s.deviceId)}
          <div class="veil-settings-row">
            <div class="veil-settings-row-info">
              <div class="veil-settings-row-label">{s.name}{s.isCurrent ? ' (Bu cihaz)' : ''}</div>
              <div class="veil-settings-row-desc">
                {s.platform ? `${s.platform} · ` : ''}Son etkinlik: {formatRelativeTime(s.lastActiveAt)}
              </div>
            </div>
            {#if !s.isCurrent}
              <button class="btn btn-danger btn-sm" type="button" onclick={() => revokeSession(s.deviceId)}>
                Oturumu Sonlandır
              </button>
            {/if}
          </div>
        {/each}
      {/if}

      <!-- Güvenilir Bağlantılar -->
      <div class="veil-settings-subgroup-title">Güvenilir Bağlantılar</div>
      <div class="veil-settings-row">
        <div class="veil-settings-row-info">
          <div class="veil-settings-row-label">Güvenilir Sitelere Direkt Git</div>
          <div class="veil-settings-row-desc">Listendeki alan adlarına uyarı göstermeden doğrudan geçer.</div>
        </div>
        <Toggle
          checked={trustedConfig.directRedirectForTrusted}
          onChange={(v) => trustedDomainsStore.setDirectRedirectForTrusted(v)}
          label="Güvenilir sitelere direkt git"
        />
      </div>

      <div class="veil-settings-row">
        <div class="veil-settings-row-info">
          <div class="veil-settings-row-label">Bağlantı Güvenlik Taraması</div>
          <div class="veil-settings-row-desc">Tüm harici bağlantılar yerel olarak taranır; bilinmeyen siteler onay ister, riskli bağlantılar engellenir.</div>
        </div>
        <span class="veil-settings-badge">Aktif</span>
      </div>

      <div class="veil-settings-row">
        <div class="veil-settings-row-info">
          <div class="veil-settings-row-label">Sohbette Zengin Link ve Medya Önizlemeleri</div>
          <div class="veil-settings-row-desc">YouTube, Steam, GitHub ve diğer platformlar için önizleme kartlarını gösterir. Bilinmeyen siteler yalnızca siz tıklayınca yüklenir.</div>
        </div>
        <Toggle
          checked={$richEmbedsEnabled}
          onChange={(v) => richEmbedsEnabled.set(v)}
          label="Zengin medya önizlemelerini göster"
        />
      </div>

      <div class="veil-domains-manager">
        <div class="veil-domains-form">
          <input
            type="text"
            class="veil-input"
            placeholder="ornek-site.com"
            bind:value={newDomainInput}
            onkeydown={(e) => { if (e.key === 'Enter') handleAddDomain(); }}
          />
          <button class="btn btn-secondary btn-sm" type="button" onclick={handleAddDomain} disabled={!newDomainInput.trim()}>
            <Icon name="plus" size={14} />
            <span>Ekle</span>
          </button>
          <button class="btn btn-ghost btn-sm" type="button" onclick={() => trustedDomainsStore.resetToDefaults()}>
            Sıfırla
          </button>
        </div>
        {#if newDomainError}
          <p class="veil-form-error">{newDomainError}</p>
        {/if}

        <div class="veil-domains-list" aria-label="Güvenilir alan adları">
          {#each trustedConfig.trustedDomains as domain (domain)}
            <span class="veil-domain-chip">
              <span class="veil-domain-text">{domain}</span>
              <button
                type="button"
                class="veil-domain-remove btn-icon"
                onclick={() => trustedDomainsStore.removeTrustedDomain(domain)}
                title="{domain} kaldır"
                aria-label="{domain} kaldır"
              >
                <Icon name="x" size={12} />
              </button>
            </span>
          {/each}
        </div>
      </div>

      <!-- Veri ve Yedekleme (Kapalı Akordeon) -->
      <details class="veil-accordion" id="privacy-data">
        <summary class="veil-accordion-summary">
          <span>Veri ve Yedekleme</span>
          <span class="veil-accordion-chevron" aria-hidden="true">
            <Icon name="chevron-down" size={16} />
          </span>
        </summary>
        <div class="veil-accordion-body">
          <div class="veil-data-actions-grid">
            <button class="veil-data-action-card" type="button" onclick={exportData} disabled={busy}>
              <span class="veil-data-action-icon"><Icon name="download" size={18} /></span>
              <span class="veil-data-action-info">
                <span class="veil-data-action-title">Dışa Aktar</span>
                <span class="veil-data-action-desc">Şifreli yedek dosyası oluştur</span>
              </span>
            </button>
            <button class="veil-data-action-card" type="button" onclick={importData} disabled={busy}>
              <span class="veil-data-action-icon"><Icon name="upload" size={18} /></span>
              <span class="veil-data-action-info">
                <span class="veil-data-action-title">İçe Aktar</span>
                <span class="veil-data-action-desc">Yedek dosyasından geri yükle</span>
              </span>
            </button>
            <button class="veil-data-action-card danger" type="button" onclick={clearLocalData} disabled={busy}>
              <span class="veil-data-action-icon danger"><Icon name="trash" size={18} /></span>
              <span class="veil-data-action-info">
                <span class="veil-data-action-title">Yerel Verileri Temizle</span>
                <span class="veil-data-action-desc">Bu cihazdaki verileri kalıcı sil</span>
              </span>
            </button>
          </div>
        </div>
      </details>
    </div>
  {/if}
</section>

<style>
  .veil-inline-toggles {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
    justify-content: flex-end;
  }
  .veil-chip-toggle {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    padding: 4px 10px;
    border-radius: var(--radius-full);
    background: var(--veil-bg-surface);
    border: 1px solid var(--veil-border-subtle);
    font-size: var(--text-xs);
    font-weight: 500;
    color: var(--veil-text-secondary);
    cursor: pointer;
    user-select: none;
  }
  .veil-chip-toggle input {
    accent-color: var(--veil-brand);
    cursor: pointer;
  }
  .veil-settings-subgroup-title {
    font-size: var(--text-xs);
    font-weight: 700;
    text-transform: uppercase;
    letter-spacing: var(--tracking-wider);
    color: var(--veil-text-muted);
    margin: var(--space-4) 0 var(--space-2);
  }
  .veil-empty-list-card {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    padding: var(--space-3) var(--space-4);
    border-radius: var(--radius-lg);
    border: 1px dashed var(--veil-border-subtle);
    background: var(--veil-bg-elevated);
    color: var(--veil-text-muted);
    font-size: var(--text-sm);
  }
  .veil-security-actions {
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
    margin: var(--space-2) 0;
  }
  .veil-security-btn {
    display: flex;
    align-items: center;
    gap: var(--space-3);
    width: 100%;
    padding: var(--space-3) var(--space-4);
    background: var(--veil-bg-elevated);
    border: 1px solid var(--veil-border-subtle);
    border-radius: var(--radius-lg);
    cursor: pointer;
    text-align: left;
    transition: border-color var(--t-fast), background var(--t-fast);
    color: var(--veil-text-primary);
  }
  .veil-security-btn:hover {
    border-color: var(--veil-border);
    background: var(--veil-bg-surface);
  }
  .veil-security-btn-icon {
    display: flex;
    align-items: center;
    justify-content: center;
    width: 34px;
    height: 34px;
    border-radius: var(--radius-md);
    background: var(--veil-brand-subtle);
    color: var(--veil-brand);
    flex-shrink: 0;
  }
  .veil-security-btn-info {
    display: flex;
    flex-direction: column;
    gap: 2px;
    flex: 1;
    min-width: 0;
  }
  .veil-security-btn-label {
    font-size: var(--text-base);
    font-weight: 500;
    color: var(--veil-text-primary);
  }
  .veil-security-btn-desc {
    font-size: var(--text-xs);
    color: var(--veil-text-muted);
  }
  :global(.veil-security-btn-arrow) {
    color: var(--veil-text-muted);
    flex-shrink: 0;
  }
  .veil-recovery-box {
    margin-top: var(--space-2);
    padding: var(--space-3) var(--space-4);
    background: var(--veil-bg-void);
    border: 1px solid var(--veil-border-focus);
    border-radius: var(--radius-lg);
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
  }
  .veil-recovery-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
  }
  .veil-recovery-label {
    display: inline-flex;
    align-items: center;
    gap: var(--space-2);
    font-size: var(--text-xs);
    font-weight: 700;
    color: var(--veil-brand);
  }
  .veil-recovery {
    margin: 0;
    padding: var(--space-3);
    background: var(--veil-bg-surface);
    border: 1px solid var(--veil-border-subtle);
    border-radius: var(--radius-md);
    font-family: var(--font-mono);
    font-size: var(--text-sm);
    user-select: text;
    white-space: pre-wrap;
    word-break: break-all;
    color: var(--veil-text-primary);
  }
  .veil-domains-manager {
    margin-top: var(--space-2);
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
  }
  .veil-domains-form {
    display: flex;
    gap: var(--space-2);
    align-items: center;
  }
  .veil-domains-form .veil-input {
    flex: 1;
    max-width: 300px;
  }
  .veil-domains-list {
    display: flex;
    flex-wrap: wrap;
    gap: var(--space-2);
  }
  .veil-domain-chip {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    padding: 4px 10px;
    background: var(--veil-bg-elevated);
    border: 1px solid var(--veil-border-subtle);
    border-radius: var(--radius-full);
    font-size: var(--text-xs);
    color: var(--veil-text-primary);
  }
  .veil-domain-text {
    font-family: var(--font-mono);
  }
  .veil-domain-remove {
    background: transparent;
    border: none;
    cursor: pointer;
    color: var(--veil-text-muted);
    padding: 2px;
    display: inline-flex;
    align-items: center;
  }
  .veil-domain-remove:hover {
    color: var(--veil-danger);
  }
  .veil-data-actions-grid {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(190px, 1fr));
    gap: var(--space-3);
  }
  .veil-data-action-card {
    display: flex;
    align-items: center;
    gap: var(--space-3);
    padding: var(--space-3);
    background: var(--veil-bg-surface);
    border: 1px solid var(--veil-border-subtle);
    border-radius: var(--radius-lg);
    cursor: pointer;
    text-align: left;
    transition: border-color var(--t-fast), background var(--t-fast);
    color: var(--veil-text-primary);
  }
  .veil-data-action-card:hover:not(:disabled) {
    border-color: var(--veil-border);
    background: var(--veil-bg-overlay);
  }
  .veil-data-action-card.danger:hover:not(:disabled) {
    border-color: var(--veil-danger);
  }
  .veil-data-action-card:disabled {
    opacity: 0.5;
    cursor: not-allowed;
  }
  .veil-data-action-icon {
    display: flex;
    align-items: center;
    justify-content: center;
    width: 34px;
    height: 34px;
    border-radius: var(--radius-md);
    background: var(--veil-brand-subtle);
    color: var(--veil-brand);
    flex-shrink: 0;
  }
  .veil-data-action-icon.danger {
    background: color-mix(in srgb, var(--veil-danger) 15%, transparent);
    color: var(--veil-danger);
  }
  .veil-data-action-info {
    display: flex;
    flex-direction: column;
    gap: 2px;
    min-width: 0;
  }
  .veil-data-action-title {
    font-size: var(--text-sm);
    font-weight: 600;
  }
  .veil-data-action-card.danger .veil-data-action-title {
    color: var(--veil-danger);
  }
  .veil-data-action-desc {
    font-size: var(--text-xs);
    color: var(--veil-text-muted);
  }
  .veil-settings-badge {
    display: inline-flex; align-items: center; gap: 4px;
    height: 22px; padding: 0 9px; border-radius: 999px;
    background: color-mix(in srgb, var(--veil-success) 12%, transparent);
    border: 1px solid color-mix(in srgb, var(--veil-success) 28%, transparent);
    color: var(--veil-success); font-size: 10.5px; font-weight: 700;
  }
</style>
