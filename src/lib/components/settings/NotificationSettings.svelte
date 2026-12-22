<script lang="ts">
  import { onMount } from 'svelte';
  import Toggle from '../ui/Toggle.svelte';
  import VeilSelect from '../ui/VeilSelect.svelte';
  import Icon from '../ui/Icon.svelte';
  import { settingsApi, notificationApi, type AppSettings, type NotificationPreview } from '$lib/api/tauri';
  import { toastStore, invalidateNotificationSettingsCache } from '$lib/stores/notifications';
  import { settingsPrefs, type ReactionNotifyMode } from '$lib/stores/settingsPrefs';
  import {
    playMessageSound,
    playMentionSound,
    playFriendRequestSound,
    playCallJoinSound,
  } from '$lib/utils/sound';

  let settings = $state<AppSettings | null>(null);
  let loading = $state(true);

  const previewOptions: Array<{ value: NotificationPreview; label: string }> = [
    { value: 'full', label: 'Tam içerik (Önerilen)' },
    { value: 'sender', label: 'Yalnızca gönderen' },
    { value: 'none', label: 'Gizli (içerik yok)' },
  ];

  const reactionOptions: Array<{ value: ReactionNotifyMode; label: string }> = [
    { value: 'all', label: 'Tüm mesajlar' },
    { value: 'own_messages', label: 'Yalnızca kendi mesajlarım' },
    { value: 'off', label: 'Kapalı' },
  ];

  onMount(async () => {
    try {
      settings = await settingsApi.get();
    } catch {
      toastStore.error('Bildirim ayarları yüklenemedi.');
    } finally {
      loading = false;
    }
  });

  async function save(patch: Partial<AppSettings>) {
    if (!settings) return;
    const previous = settings;
    const next = { ...settings, ...patch };
    settings = next;
    try {
      settings = await settingsApi.update(next);
      invalidateNotificationSettingsCache();
      return true;
    } catch {
      settings = previous;
      toastStore.error('Ayarlar kaydedilemedi.');
      return false;
    }
  }

  function getVolumeMultiplier(): number {
    const vol = settings?.notificationVolume ?? 80;
    return Math.max(0, Math.min(100, vol)) / 100;
  }
</script>

<section aria-labelledby="bildirim-title">
  <h2 class="veil-settings-title" id="bildirim-title">Bildirimler</h2>

  {#if loading}
    <div class="veil-spinner" style="margin:2rem auto;"></div>
  {:else if settings}
    <!-- ── GENEL GÖRÜNÜM ──────────────────────────────────────────────── -->
    <div class="veil-settings-group" id="notif-overview">
      <div class="veil-settings-group-label">Genel Görünüm</div>

      <div class="veil-settings-row">
        <div class="veil-settings-row-info">
          <div class="veil-settings-row-label">Bildirim Önizlemesi</div>
          <div class="veil-settings-row-desc">
            Sistem bildirimlerinde ve kilit ekranında mesaj içeriği nasıl görünsün?
          </div>
        </div>
        <div class="veil-select-wrap">
          <VeilSelect
            options={previewOptions}
            value={settings.notificationPreview}
            label="Bildirim önizlemesi"
            onChange={(val) => void save({ notificationPreview: val as NotificationPreview })}
          />
        </div>
      </div>

      <div class="veil-settings-row">
        <div class="veil-settings-row-info">
          <div class="veil-settings-row-label">Masaüstü Bildirimlerini Göster</div>
          <div class="veil-settings-row-desc">
            Yeni mesajlar ve aktiviteler geldiğinde işletim sistemi bildirimi göster.
          </div>
        </div>
        <Toggle
          checked={settings.desktopNotifications ?? true}
          label="Masaüstü bildirimleri"
          onChange={(v) => void save({ desktopNotifications: v })}
        />
      </div>

      <div class="veil-settings-row">
        <div class="veil-settings-row-info">
          <div class="veil-settings-row-label">Yalnızca Bahsedilme (@mention)</div>
          <div class="veil-settings-row-desc">
            Yalnızca adın doğrudan geçtiğinde veya direkt mesaj geldiğinde bildirim göster.
          </div>
        </div>
        <Toggle
          checked={settings.mentionOnly ?? false}
          label="Yalnızca bahsedilme"
          onChange={(v) => void save({ mentionOnly: v })}
        />
      </div>

      <div class="veil-settings-row">
        <div class="veil-settings-row-info">
          <div class="veil-settings-row-label">Rahatsız Etmeyin (DND) Susturması</div>
          <div class="veil-settings-row-desc">
            Durumun "Rahatsız Etme" veya "Görünmez" iken sesleri ve masaüstü bildirimlerini otomatik bastır.
          </div>
        </div>
        <Toggle
          checked={settings.dndSuppressNotifications ?? true}
          label="DND susturma"
          onChange={(v) => void save({ dndSuppressNotifications: v })}
        />
      </div>

      <div class="veil-settings-row">
        <div class="veil-settings-row-info">
          <div class="veil-settings-row-label">Görev çubuğu simgesini yanıp söndür</div>
          <div class="veil-settings-row-desc">Okunmamış bildirim geldiğinde Windows görev çubuğu simgesini vurgula.</div>
        </div>
        <Toggle
          checked={$settingsPrefs.taskbarFlash}
          label="Görev çubuğu yanıp sönme"
          onChange={(v) => settingsPrefs.update({ taskbarFlash: v })}
        />
      </div>

      <div class="veil-settings-row">
        <div class="veil-settings-row-info">
          <div class="veil-settings-row-label">Mesaj tepkisi bildirimleri</div>
          <div class="veil-settings-row-desc">Mesajlarına emoji tepkisi bırakıldığında bildirim al.</div>
        </div>
        <div class="veil-select-wrap">
          <VeilSelect
            options={reactionOptions}
            value={$settingsPrefs.reactionNotifyMode}
            label="Mesaj tepkisi bildirimleri"
            onChange={(val) => settingsPrefs.update({ reactionNotifyMode: val as ReactionNotifyMode })}
          />
        </div>
      </div>

      <div class="veil-settings-row">
        <div class="veil-settings-row-info">
          <div class="veil-settings-row-label">Okunmamış mesaj rozeti</div>
          <div class="veil-settings-row-desc">Sunucu, kanal ve uygulama simgesinde okunmamış sayacı göster.</div>
        </div>
        <Toggle
          checked={$settingsPrefs.unreadBadgeEnabled}
          label="Okunmamış mesaj rozeti"
          onChange={(v) => settingsPrefs.update({ unreadBadgeEnabled: v })}
        />
      </div>
    </div>

    <!-- ── SESLER ─────────────────────────────────────────────────────── -->
    <div class="veil-settings-group" id="notif-sounds">
      <div class="veil-settings-group-label">Sesler</div>

      <div class="veil-settings-row">
        <div class="veil-settings-row-info">
          <div class="veil-settings-row-label">Tüm bildirim seslerini kapat</div>
          <div class="veil-settings-row-desc">Tek dokunuşla tüm mesaj, bahsetme ve arama uyarı seslerini sustur.</div>
        </div>
        <Toggle
          checked={!(settings.notificationSound ?? true)}
          label="Tüm bildirim seslerini kapat"
          onChange={(v) => void save({ notificationSound: !v })}
        />
      </div>

      <div class="veil-settings-row">
        <div class="veil-settings-row-info">
          <div class="veil-settings-row-label">Ana Bildirim Sesi</div>
          <div class="veil-settings-row-desc">Tüm uygulama bildirim seslerini etkinleştir/kapat.</div>
        </div>
        <Toggle
          checked={settings.notificationSound ?? true}
          label="Ana bildirim sesi"
          onChange={(v) => void save({ notificationSound: v })}
        />
      </div>

      {#if settings.notificationSound}
        <div class="veil-settings-row">
          <div class="veil-settings-row-info">
            <div class="veil-settings-row-label">Bildirim Ses Seviyesi</div>
            <div class="veil-settings-row-desc">Tüm ses efektlerinin genel şiddet düzeyi (%{settings.notificationVolume ?? 80}).</div>
          </div>
          <div class="veil-volume-slider-wrap">
            <Icon name={(settings.notificationVolume ?? 80) === 0 ? 'volume-x' : 'volume'} size={16} />
            <input
              type="range"
              min="0"
              max="100"
              value={settings.notificationVolume ?? 80}
              class="veil-slider"
              aria-label="Bildirim ses seviyesi"
              oninput={(e) => {
                const val = Number((e.target as HTMLInputElement).value);
                if (settings) settings.notificationVolume = val;
              }}
              onchange={(e) => {
                const val = Number((e.target as HTMLInputElement).value);
                void save({ notificationVolume: val });
              }}
            />
            <span class="veil-volume-val">%{settings.notificationVolume ?? 80}</span>
          </div>
        </div>

        <div class="veil-settings-subgroup">
          <div class="veil-settings-row">
            <div class="veil-settings-row-info">
              <div class="veil-settings-row-label">Okunan kanalda yeni mesaj sesi</div>
              <div class="veil-settings-row-desc">Aktif olarak görüntülediğin kanalda yeni mesaj geldiğinde hafif ses çal.</div>
            </div>
            <Toggle
              checked={$settingsPrefs.soundCurrentChannelMessage}
              label="Okunan kanalda yeni mesaj sesi"
              onChange={(v) => settingsPrefs.update({ soundCurrentChannelMessage: v })}
            />
          </div>

          <div class="veil-settings-row">
            <div class="veil-settings-row-info">
              <div class="veil-settings-row-label">Gelen çaldırma sesi</div>
              <div class="veil-settings-row-desc">Sesli veya görüntülü DM çağrısı geldiğinde zil sesi çal.</div>
            </div>
            <Toggle
              checked={$settingsPrefs.soundIncomingRing}
              label="Gelen çaldırma sesi"
              onChange={(v) => settingsPrefs.update({ soundIncomingRing: v })}
            />
          </div>

          <div class="veil-settings-row">
            <div class="veil-settings-row-info">
              <div class="veil-settings-row-label">Yeni Mesaj Sesi</div>
              <div class="veil-settings-row-desc">Normal sohbet ve kanal mesajlarında çalar.</div>
            </div>
            <div class="veil-sound-actions">
              <button
                type="button"
                class="btn btn-ghost btn-xs"
                onclick={() => playMessageSound(0.4 * getVolumeMultiplier())}
                title="Sesi Dinle"
              >
                <Icon name="volume" size={13} />
                Dinle
              </button>
              <Toggle
                checked={settings.soundMessages ?? true}
                label="Yeni mesaj sesi"
                onChange={(v) => void save({ soundMessages: v })}
              />
            </div>
          </div>

          <div class="veil-settings-row">
            <div class="veil-settings-row-info">
              <div class="veil-settings-row-label">Bahsedilme Sesi (@mention)</div>
              <div class="veil-settings-row-desc">Direkt mesajlar ve @etiketlendiğinde çalar.</div>
            </div>
            <div class="veil-sound-actions">
              <button
                type="button"
                class="btn btn-ghost btn-xs"
                onclick={() => playMentionSound(0.5 * getVolumeMultiplier())}
                title="Sesi Dinle"
              >
                <Icon name="volume" size={13} />
                Dinle
              </button>
              <Toggle
                checked={settings.soundMentions ?? true}
                label="Bahsedilme sesi"
                onChange={(v) => void save({ soundMentions: v })}
              />
            </div>
          </div>

          <div class="veil-settings-row">
            <div class="veil-settings-row-info">
              <div class="veil-settings-row-label">Arkadaşlık İsteği Sesi</div>
              <div class="veil-settings-row-desc">Gelen arkadaşlık isteklerinde çalar.</div>
            </div>
            <div class="veil-sound-actions">
              <button
                type="button"
                class="btn btn-ghost btn-xs"
                onclick={() => playFriendRequestSound(0.45 * getVolumeMultiplier())}
                title="Sesi Dinle"
              >
                <Icon name="volume" size={13} />
                Dinle
              </button>
              <Toggle
                checked={settings.soundFriends ?? true}
                label="Arkadaşlık isteği sesi"
                onChange={(v) => void save({ soundFriends: v })}
              />
            </div>
          </div>

          <div class="veil-settings-row">
            <div class="veil-settings-row-info">
              <div class="veil-settings-row-label">Ses Kanalı Bağlantı Sesleri</div>
              <div class="veil-settings-row-desc">Odaya giriş ve çıkışlarda çalar.</div>
            </div>
            <div class="veil-sound-actions">
              <button
                type="button"
                class="btn btn-ghost btn-xs"
                onclick={() => playCallJoinSound(0.35 * getVolumeMultiplier())}
                title="Sesi Dinle"
              >
                <Icon name="volume" size={13} />
                Dinle
              </button>
              <Toggle
                checked={settings.soundCalls ?? true}
                label="Ses kanalı sesleri"
                onChange={(v) => void save({ soundCalls: v })}
              />
            </div>
          </div>
        </div>
      {/if}
    </div>

    <!-- ── TEST ───────────────────────────────────────────────────────── -->
    <div class="veil-settings-group" id="notif-test">
      <div class="veil-settings-row">
        <div class="veil-settings-row-info">
          <div class="veil-settings-row-label">Örnek Bildirim Gönder</div>
          <div class="veil-settings-row-desc">Seçili ses ve masaüstü ayarlarıyla deneme bildirimi gönder.</div>
        </div>
        <button
          type="button"
          class="btn btn-secondary btn-sm"
          onclick={() => {
            void notificationApi.sendTest().catch(() => {});
            toastStore.success('Test bildirimi gönderildi ✓');
            void toastStore.notifySystem('Test Bildirimi', 'Masaüstü ve sesli bildirimler aktif.');
          }}
        >
          <Icon name="sparkle" size={14} />
          Örnek Bildirim Gönder
        </button>
      </div>
    </div>

    <p class="veil-settings-row-desc veil-note">
      Velavox tüm bildirimleri Web Audio API ile sıfır gecikmeli ve yerel olarak sentezler; gizlilik ayarlarınıza tam uyum sağlar.
    </p>
  {/if}
</section>

<style>
  .veil-select-wrap {
    min-width: 180px;
  }
  .veil-note { margin-top: var(--space-2); }
  .veil-volume-slider-wrap {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    min-width: 200px;
    color: var(--veil-text-muted);
  }
  .veil-volume-slider-wrap input[type="range"] {
    flex: 1;
    accent-color: var(--veil-brand);
    cursor: pointer;
  }
  .veil-volume-val {
    font-family: var(--font-mono);
    font-size: var(--text-xs);
    color: var(--veil-text-secondary);
    min-width: 3.5ch;
    text-align: right;
  }
  .veil-settings-subgroup {
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
    padding-left: var(--space-3);
    border-left: 2px solid var(--veil-border-subtle);
    margin-top: var(--space-2);
  }
  .veil-sound-actions {
    display: flex;
    align-items: center;
    gap: var(--space-3);
  }
</style>
