<script lang="ts">
  import { onMount } from 'svelte';
  import { authStore } from '$lib/stores/auth';
  import { cryptoApi, identityApi, privacyToolsApi, socialApi, type ActivitySummary } from '$lib/api/tauri';
  import { formatFingerprint } from '$lib/crypto/verify';
  import { toastStore } from '$lib/stores/notifications';
  import { humanizeError } from '$lib/utils/humanizeError';
  import { uiStore } from '$lib/stores/ui';
  import { open } from '@tauri-apps/plugin-dialog';
  import Avatar, { cacheAvatar } from '$lib/components/ui/Avatar.svelte';
  import BannerImage, { cacheBanner, removeBannerCache } from '$lib/components/ui/BannerImage.svelte';
  import BannerCropModal from '$lib/components/ui/BannerCropModal.svelte';
  import ImageCropModal from '$lib/components/ui/ImageCropModal.svelte';
  import MediaPickerModal from '$lib/components/ui/MediaPickerModal.svelte';
  import type { GiphyGif } from '$lib/utils/giphy';

  let accountGifPickerPromise: Promise<typeof import('$lib/components/chat/GifPicker.svelte')> | null = null;
  function loadGifPicker() {
    return (accountGifPickerPromise ??= import('$lib/components/chat/GifPicker.svelte'));
  }
  import { addRecentMedia } from '$lib/utils/recentMedia';
  import Icon from '$lib/components/ui/Icon.svelte';
  import { readLocalImageAsDataUrl } from '$lib/utils/image-loader';
  import { streamerMode, maskUserId, maskText } from '$lib/stores/streamerMode';
  import { privacyShield, isShieldActive, isScreenShareActive, revealedSecretsStore } from '$lib/stores/privacyShield';
  import { copyText as copyToClipboard } from '$lib/utils/clipboard';
  import { PROFILE_GRADIENTS, getProfileGradient } from '$lib/constants/profileGradients';
  import ProfileActivityShowcase from '$lib/components/social/ProfileActivityShowcase.svelte';
  import Toggle from '$lib/components/ui/Toggle.svelte';
  import ActivityBadges from '$lib/components/ui/ActivityBadges.svelte';
  import { formatDurationHoursMinutes, getBadgeProgress } from '$lib/utils/activityBadges';

  let cropSrc = $state<string | null>(null);
  let avatarCropSrc = $state<string | null>(null);

  let deviceName = $state('…');
  let deviceOs = $state('');
  let fingerprint = $state('');
  let fingerprintError = $state<string | null>(null);
  let signingOut = $state(false);

  let nameDraft = $state('');
  let committedName = $state('');
  let nameError = $state<string | null>(null);
  let savingName = $state(false);

  let usernameDraft = $state('');
  let committedUsername = $state('');
  let usernameError = $state<string | null>(null);
  let savingUsername = $state(false);

  let bioDraft = $state('');
  let committedBio = $state('');
  let savingBio = $state(false);
  let avatarBusy = $state(false);
  let activitySummary = $state<ActivitySummary | null>(null);
  let mediaPickerMode = $state<'avatar' | 'banner' | null>(null);
  let gifPickerOpen = $state<'avatar' | 'banner' | null>(null);
  let savingGradient = $state(false);
  let savingBadges = $state(false);
  let editing = $state<'name' | 'username' | 'bio' | null>(null);
  let linkCopied = $state(false);

  const auth = $derived($authStore);
  const identity = $derived(auth.identity);
  const selectedGradientId = $derived(identity?.profileGradient || 'none');
  const activeProfileGradient = $derived(getProfileGradient(selectedGradientId));
  const badgesVisible = $derived(identity?.showActivityBadges !== false);
  const gameBadgeProgress = $derived(getBadgeProgress('game', identity?.totalGameSeconds ?? 0));
  const musicBadgeProgress = $derived(getBadgeProgress('music', identity?.totalMusicSeconds ?? 0));

  async function handleSelectGradient(nextId: string | null, label: string) {
    if (!identity || savingGradient) return;
    const currentId = identity.profileGradient || null;
    if (currentId === nextId) return;
    const prev = identity.profileGradient ?? null;
    savingGradient = true;
    authStore.updateIdentity({ profileGradient: nextId });
    try {
      await identityApi.updateProfile({
        displayName: identity.displayName,
        profileGradient: nextId,
        clearProfileGradient: nextId === null,
      });
      toastStore.success(nextId ? `Profil arka planı: ${label}` : 'Profil arka planı varsayılana sıfırlandı.');
    } catch (err) {
      authStore.updateIdentity({ profileGradient: prev });
      toastStore.error(humanizeError(err, 'Profil arka planı kaydedilemedi.'));
    } finally {
      savingGradient = false;
    }
  }

  async function handleToggleActivityBadges(next: boolean) {
    if (!identity || savingBadges) return;
    const prev = identity.showActivityBadges !== false;
    savingBadges = true;
    authStore.updateIdentity({ showActivityBadges: next });
    try {
      await identityApi.updateProfile({
        displayName: identity.displayName,
        showActivityBadges: next,
      });
      toastStore.success(
        next ? 'Aktivite rozetleri herkese görünür yapıldı.' : 'Aktivite rozetleri gizlendi.'
      );
    } catch (err) {
      authStore.updateIdentity({ showActivityBadges: prev });
      toastStore.error(humanizeError(err, 'Aktivite rozeti ayarı kaydedilemedi.'));
    } finally {
      savingBadges = false;
    }
  }
  const trimmedName = $derived(nameDraft.trim());
  const nameUnchanged = $derived(trimmedName === committedName);
  const trimmedUsername = $derived(usernameDraft.trim().toLowerCase());
  const usernameUnchanged = $derived(trimmedUsername === committedUsername.toLowerCase());
  const bioUnchanged = $derived(bioDraft.trim() === committedBio);
  const bioTooLong = $derived(bioDraft.length > 200);
  const devIdRevealed = $derived.by(() => {
    void $revealedSecretsStore;
    return privacyShield.isSecretRevealed('device-id');
  });
  const devIdDisplay = $derived.by(() => {
    void $revealedSecretsStore;
    return privacyShield.formatSecret(identity?.deviceId, 'device-id');
  });
  const fpRevealed = $derived.by(() => {
    void $revealedSecretsStore;
    return privacyShield.isSecretRevealed('fingerprint');
  });

  async function copyProfileLink() {
    if (!identity?.username) return;
    await copyText(`https://ttmadethat.shop/u/${identity.username}`, 'Profil bağlantısı');
    linkCopied = true;
    setTimeout(() => (linkCopied = false), 1800);
  }

  onMount(async () => {
    void privacyToolsApi.getActivitySummary().then((summary) => { activitySummary = summary; }).catch(() => {});
    if (identity?.id) {
      void socialApi.getUserProfile(identity.id).then((full) => {
        if (full.bio && full.bio !== committedBio && editing !== 'bio') {
          committedBio = full.bio;
          bioDraft = full.bio;
          authStore.updateIdentity({ bio: full.bio });
        }
      }).catch(() => {});
    }
    try {
      const device = await identityApi.getDeviceInfo();
      deviceName = device.name;
      deviceOs = device.os;
    } catch {
      deviceName = 'Bilinmeyen cihaz';
    }
    try {
      fingerprint = await cryptoApi.fingerprint();
    } catch {
      fingerprintError = 'Parmak izi alınamadı.';
    }
  });

  $effect(() => {
    const display = identity?.displayName ?? '';
    if (display !== committedName) {
      committedName = display;
      nameDraft = display;
    }
    const un = identity?.username ?? '';
    if (un !== committedUsername) {
      committedUsername = un;
      usernameDraft = un;
    }
    const bio = identity?.bio ?? '';
    if (bio !== committedBio) {
      committedBio = bio;
      bioDraft = bio;
    }
  });

  async function saveDisplayName() {
    nameError = null;
    if (!trimmedName) {
      nameError = 'Görünen ad boş olamaz.';
      return;
    }
    if (Array.from(trimmedName).length > 32) {
      nameError = 'Görünen ad en fazla 32 karakter olabilir.';
      return;
    }
    savingName = true;
    try {
      await identityApi.updateProfile({ displayName: trimmedName });
      authStore.updateIdentity({ displayName: trimmedName });
      committedName = trimmedName;
      nameDraft = trimmedName;
      toastStore.success('Görünen ad güncellendi.');
    } catch (err) {
      nameError = humanizeError(err, 'Görünen ad güncellenemedi.');
    } finally {
      savingName = false;
    }
  }

  let checkingUsername = $state(false);
  let usernameAvailable = $state<boolean | null>(null);
  let usernameDebounceTimer: ReturnType<typeof setTimeout> | null = null;

  $effect(() => {
    const un = trimmedUsername;
    usernameAvailable = null;
    if (usernameDebounceTimer) clearTimeout(usernameDebounceTimer);
    if (!un || un === committedUsername || un.length < 3 || !/^[a-z0-9_-]+$/.test(un)) {
      checkingUsername = false;
      return;
    }
    checkingUsername = true;
    usernameDebounceTimer = setTimeout(async () => {
      try {
        const ok = await identityApi.checkUsernameAvailable(un);
        if (trimmedUsername === un) {
          usernameAvailable = ok;
        }
      } catch {
        usernameAvailable = null;
      } finally {
        checkingUsername = false;
      }
    }, 300);
  });

  async function saveUsername() {
    usernameError = null;
    if (!trimmedUsername) {
      usernameError = 'Kullanıcı adı boş olamaz.';
      return;
    }
    if (trimmedUsername.length < 3 || trimmedUsername.length > 32) {
      usernameError = 'Kullanıcı adı 3-32 karakter arasında olmalıdır.';
      return;
    }
    if (!/^[a-z0-9_-]+$/.test(trimmedUsername)) {
      usernameError = 'Kullanıcı adı yalnızca küçük harf, rakam, alt çizgi (_) ve tire (-) içerebilir.';
      return;
    }
    if (usernameAvailable === false) {
      usernameError = 'Bu kullanıcı adı başka birisi tarafından kullanılıyor.';
      return;
    }
    savingUsername = true;
    try {
      await identityApi.updateProfile({
        displayName: identity?.displayName ?? trimmedUsername,
        username: trimmedUsername,
      });
      authStore.updateIdentity({ username: trimmedUsername });
      committedUsername = trimmedUsername;
      usernameDraft = trimmedUsername;
      usernameAvailable = null;
      toastStore.success('Kullanıcı adı güncellendi.');
    } catch (err) {
      usernameError = humanizeError(err, 'Kullanıcı adı güncellenemedi.');
    } finally {
      savingUsername = false;
    }
  }

  async function saveBio() {
    if (bioTooLong || !identity) return;
    savingBio = true;
    try {
      const bio = bioDraft.trim();
      await identityApi.updateProfile({ displayName: identity.displayName, bio: bio || null });
      authStore.updateIdentity({ bio: bio || null });
      committedBio = bio;
      toastStore.success('Hakkında güncellendi.');
    } catch {
      toastStore.error('Hakkında kaydedilemedi.');
    } finally {
      savingBio = false;
    }
  }

  async function changeAvatar() {
    if (avatarBusy) return;
    const selected = await open({
      title: 'Profil fotoğrafı seç',
      multiple: false,
      filters: [{ name: 'Görseller', extensions: ['png', 'jpg', 'jpeg', 'gif', 'webp'] }],
    });
    if (!selected || typeof selected !== 'string') return;
    avatarCropSrc = await readLocalImageAsDataUrl(selected);
  }

  async function handleAvatarCropSave(croppedDataUrl: string) {
    avatarCropSrc = null;
    avatarBusy = true;
    try {
      const hash = await identityApi.setAvatar(croppedDataUrl);
      cacheAvatar(hash, croppedDataUrl);
      if (identity?.id) addRecentMedia(identity.id, 'avatar', hash);
      authStore.updateIdentity({ avatarHash: hash });
      toastStore.success('Profil fotoğrafı güncellendi.');
    } catch {
      toastStore.error('Profil fotoğrafı yüklenemedi.');
    } finally {
      avatarBusy = false;
    }
  }

  async function removeAvatar() {
    if (!identity?.avatarHash) return;
    const ok = await uiStore.confirm('Profil fotoğrafını kaldırmak istiyor musun?', {
      title: 'Fotoğrafı Kaldır',
      confirmLabel: 'Kaldır',
      danger: true,
    });
    if (!ok) return;
    try {
      await identityApi.updateProfile({ displayName: identity.displayName, avatarHash: null });
      authStore.updateIdentity({ avatarHash: null });
      toastStore.success('Profil fotoğrafı kaldırıldı.');
    } catch {
      toastStore.error('Fotoğraf kaldırılamadı.');
    }
  }

  async function applyRecentMedia(target: 'avatar' | 'banner', hash: string) {
    if (!identity || avatarBusy) return;
    avatarBusy = true;
    try {
      if (target === 'avatar') {
        await identityApi.updateProfile({ displayName: identity.displayName, avatarHash: hash });
        addRecentMedia(identity.id, 'avatar', hash);
        authStore.updateIdentity({ avatarHash: hash });
        toastStore.success('Profil fotoğrafı güncellendi.');
      } else {
        await identityApi.updateProfile({ displayName: identity.displayName, bannerHash: hash });
        addRecentMedia(identity.id, 'banner', hash);
        authStore.updateIdentity({ bannerHash: hash });
        toastStore.success('Profil bannerı güncellendi.');
      }
    } catch {
      toastStore.error(
        target === 'avatar' ? 'Profil fotoğrafı güncellenemedi.' : 'Banner güncellenemedi.'
      );
    } finally {
      avatarBusy = false;
    }
  }

  async function handleGifSelect(gif: GiphyGif) {
    const target = gifPickerOpen;
    if (!target || !identity) return;
    gifPickerOpen = null;
    avatarBusy = true;
    try {
      if (target === 'avatar') {
        await identityApi.updateProfile({
          displayName: identity.displayName,
          avatarHash: gif.fullUrl,
        });
        addRecentMedia(identity.id, 'avatar', gif.fullUrl);
        authStore.updateIdentity({ avatarHash: gif.fullUrl });
        toastStore.success('Profil fotoğrafı güncellendi.');
      } else {
        await identityApi.updateProfile({
          displayName: identity.displayName,
          bannerHash: gif.fullUrl,
        });
        addRecentMedia(identity.id, 'banner', gif.fullUrl);
        authStore.updateIdentity({ bannerHash: gif.fullUrl });
        toastStore.success('Profil bannerı güncellendi.');
      }
    } catch {
      toastStore.error(
        target === 'avatar' ? 'Profil fotoğrafı güncellenemedi.' : 'Banner yüklenemedi.'
      );
    } finally {
      avatarBusy = false;
    }
  }

  async function changeBanner() {
    if (avatarBusy) return;
    const selected = await open({
      title: 'Profil bannerı seç',
      multiple: false,
      filters: [{ name: 'Görseller', extensions: ['png', 'jpg', 'jpeg', 'gif', 'webp'] }],
    });
    if (!selected || typeof selected !== 'string') return;
    cropSrc = await readLocalImageAsDataUrl(selected);
  }

  async function handleBannerCropSave(croppedDataUrl: string) {
    cropSrc = null;
    avatarBusy = true;
    try {
      const hash = await identityApi.setBanner(croppedDataUrl);
      cacheBanner(hash, croppedDataUrl);
      if (identity?.id) addRecentMedia(identity.id, 'banner', hash);
      authStore.updateIdentity({ bannerHash: hash });
      toastStore.success('Profil bannerı güncellendi.');
    } catch {
      toastStore.error('Banner yüklenemedi.');
    } finally {
      avatarBusy = false;
    }
  }

  async function removeBanner() {
    if (!identity?.bannerHash) return;
    const ok = await uiStore.confirm('Profil bannerını kaldırmak istiyor musun?', {
      title: 'Bannerı Kaldır',
      confirmLabel: 'Kaldır',
      danger: true,
    });
    if (!ok) return;
    try {
      // Explicit clear flag: a missing bannerHash means "keep", never "remove".
      await identityApi.updateProfile({ displayName: identity.displayName, clearBanner: true });
      removeBannerCache(identity.bannerHash);
      authStore.updateIdentity({ bannerHash: null });
      toastStore.success('Profil bannerı kaldırıldı.');
    } catch {
      toastStore.error('Banner kaldırılamadı.');
    }
  }

  function handleSubmit(event: SubmitEvent) {
    event.preventDefault();
    saveDisplayName();
  }

  async function copyText(text: string, label: string) {
    const success = await copyToClipboard(text);
    if (success) {
      toastStore.success(`${label} kopyalandı.`);
    } else {
      toastStore.error(`${label} kopyalanamadı.`);
    }
  }

  async function signOut() {
    const ok = await uiStore.confirm(
      'Bu cihazda oturumu kapatmak istediğine emin misin? Mesajların cihazında şifreli kalır.',
      { title: 'Oturumu Kapat', confirmLabel: 'Kapat', danger: true }
    );
    if (!ok) return;
    signingOut = true;
    try {
      await authStore.signOut();
      toastStore.success('Oturum kapatıldı.');
    } catch {
      signingOut = false;
      toastStore.error('Oturum kapatılamadı.');
    }
  }
</script>

<section aria-labelledby="hesap-title">
  <h2 class="veil-settings-title" id="hesap-title">Hesap</h2>

  <div class="account-columns">
    <div class="account-preview-col">
  <div
    class="veil-profile-hero"
    class:has-gradient={!!activeProfileGradient}
    class:tone-light={activeProfileGradient?.tone === 'light'}
    style={activeProfileGradient ? `background: ${activeProfileGradient.gradient};` : undefined}
  >
    <div class="veil-profile-hero-banner">
      <BannerImage hash={identity?.bannerHash} alt="" class="veil-profile-hero-banner-img" animate={true} />
      <button
        type="button"
        class="veil-banner-hit"
        aria-label="Bannerı değiştir"
        disabled={avatarBusy}
        onclick={() => { if (!avatarBusy) mediaPickerMode = 'banner'; }}
      ></button>
      <div class="veil-banner-hover-overlay" aria-hidden="true">
        <span class="veil-banner-hover-icon"><Icon name="edit" size={16} /></span>
      </div>
    </div>

    <div class="veil-profile-hero-body">
      <div class="veil-profile-hero-top">
        <div class="veil-avatar-edit" title="Profil fotoğrafını değiştir">
          <Avatar name={identity?.displayName ?? '…'} size="2xl" hash={identity?.avatarHash} animate={true} />
          <button
            class="veil-avatar-edit-btn"
            type="button"
            aria-label="Profil fotoğrafını değiştir"
            onclick={() => (mediaPickerMode = 'avatar')}
            disabled={avatarBusy}
          >
            {#if avatarBusy}
              <div class="veil-spinner veil-spinner-sm"></div>
            {:else}
              <Icon name="camera" size={16} />
              <span class="avatar-edit-label">Değiştir</span>
            {/if}
          </button>
        </div>

      </div>

      <div class="veil-profile-info">
        {#if editing === 'name'}
          <div class="inline-edit-row">
            <input class="inline-input" bind:value={nameDraft} maxlength={32}
              onkeydown={(e) => { if (e.key === 'Enter') { e.preventDefault(); void saveDisplayName().then(() => { if (!nameError) editing = null; }); } if (e.key === 'Escape') { nameDraft = committedName; editing = null; } }} />
            <button class="inline-ok" type="button" onclick={() => void saveDisplayName().then(() => { if (!nameError) editing = null; })}><Icon name="check" size={13} /></button>
            <button class="inline-cancel" type="button" onclick={() => { nameDraft = committedName; editing = null; }}><Icon name="x" size={13} /></button>
          </div>
        {:else}
          <button class="inline-name" type="button" onclick={() => (editing = 'name')} title="Görünen adı düzenle">
            <span>{nameDraft || identity?.displayName || 'Görünen Ad'}</span><Icon name="edit" size={12} />
          </button>
        {/if}
        {#if nameError}<p class="inline-error">{nameError}</p>{/if}

        {#if editing === 'username'}
          <div class="inline-edit-row">
            <input class="inline-input inline-username" bind:value={usernameDraft} maxlength={32}
              onkeydown={(e) => { if (e.key === 'Enter') { e.preventDefault(); void saveUsername().then(() => { if (!usernameError && usernameAvailable !== false) editing = null; }); } if (e.key === 'Escape') { usernameDraft = committedUsername; editing = null; } }} />
            <button class="inline-ok" type="button" onclick={() => void saveUsername().then(() => { if (!usernameError && usernameAvailable !== false) editing = null; })}><Icon name="check" size={13} /></button>
            <button class="inline-cancel" type="button" onclick={() => { usernameDraft = committedUsername; editing = null; }}><Icon name="x" size={13} /></button>
          </div>
        {:else}
          <div class="inline-username-row">
            <button class="inline-username" type="button" onclick={() => (editing = 'username')} title="Kullanıcı adını düzenle"><span>@{usernameDraft || identity?.username || 'kullanıcı'}</span><Icon name="edit" size={11} /></button>
            <button class="inline-copy" type="button" onclick={copyProfileLink} title="Profil bağlantısını kopyala" aria-label="Profil bağlantısını kopyala">
              <Icon name={linkCopied ? 'check' : 'copy'} size={12} />
            </button>
          </div>
        {/if}
        {#if checkingUsername}<p class="inline-hint">Kullanıcı adı kontrol ediliyor…</p>{:else if usernameAvailable === true && !usernameUnchanged}<p class="inline-hint ok">Bu kullanıcı adı kullanılabilir</p>{:else if usernameAvailable === false}<p class="inline-error">Bu kullanıcı adı kullanılıyor</p>{/if}
        {#if usernameError}<p class="inline-error">{usernameError}</p>{/if}

        {#if editing === 'bio'}
          <textarea class="inline-bio-input" bind:value={bioDraft} maxlength={200} rows={3} placeholder="Kendinden kısaca bahset..."></textarea>
          <div class="inline-bio-actions">
            <span>{bioDraft.length}/200</span>
            <button class="inline-ok" type="button" onclick={() => void saveBio().then(() => { if (!bioTooLong) editing = null; })} disabled={savingBio || bioTooLong}><Icon name="check" size={13} /></button>
            <button class="inline-cancel" type="button" onclick={() => { bioDraft = committedBio; editing = null; }}><Icon name="x" size={13} /></button>
          </div>
        {:else}
          <button class="inline-bio" type="button" onclick={() => (editing = 'bio')} title="Hakkımda düzenle">
            {#if bioDraft}<span class="inline-bio-text">{bioDraft}</span>{:else}<span class="inline-placeholder">Kendinden kısaca bahset...</span>{/if}
            <Icon name="edit" size={11} />
          </button>
        {/if}
      </div>
      <ProfileActivityShowcase summary={activitySummary} />
    </div>
  </div>
  </div>

  <div class="account-edit-col">
  <div class="veil-settings-group" id="account-info">
    <div class="veil-settings-group-label">Profil</div>
    <div class="veil-settings-row veil-settings-row-stack">
      <div class="veil-gradient-head">
        <div class="veil-settings-row-label">Profil Arka Planı</div>
        <span class="veil-gradient-active-name">
          {activeProfileGradient?.name ?? 'Varsayılan (Standart Koyu)'}
        </span>
      </div>
      <div class="veil-gradient-grid" role="radiogroup" aria-label="Profil arka plan gradyanı">
        <button
          type="button"
          class="veil-gradient-swatch is-default"
          class:selected={selectedGradientId === 'none'}
          disabled={!identity || savingGradient}
          title="Varsayılan (Standart Koyu)"
          aria-label="Varsayılan (Standart Koyu)"
          aria-pressed={selectedGradientId === 'none'}
          onclick={() => void handleSelectGradient(null, 'Varsayılan')}
        >
          {#if selectedGradientId === 'none'}
            <Icon name="check" size={14} />
          {/if}
        </button>
        {#each PROFILE_GRADIENTS as preset (preset.id)}
          {@const isSelected = selectedGradientId === preset.id}
          <button
            type="button"
            class="veil-gradient-swatch"
            class:selected={isSelected}
            class:tone-light={preset.tone === 'light'}
            disabled={!identity || savingGradient}
            style="background: {preset.gradient};"
            title={preset.name}
            aria-label={preset.name}
            aria-pressed={isSelected}
            onclick={() => void handleSelectGradient(preset.id, preset.name)}
          >
            {#if isSelected}
              <Icon name="check" size={14} />
            {/if}
          </button>
        {/each}
      </div>
    </div>
    </div>
  </div>
    </div>

  <div class="veil-settings-group" id="account-badges" style="margin-bottom: var(--space-4);">
    <div class="veil-settings-group-label">Aktivite Rozetleri</div>
    <div class="veil-settings-row">
      <div class="veil-settings-row-info">
        <div class="veil-settings-row-label">Oyun ve müzik rozetlerini ismin yanında göster</div>
        <div class="veil-settings-row-desc">
          5, 10, 20, 50, 75 ve 100 saatlik kademelerde açılan rozetlerin sohbet, üye listesi, ses kanalı ve profilinde görünmesini kontrol eder.
        </div>
      </div>
      <Toggle
        checked={badgesVisible}
        disabled={!identity || savingBadges}
        onChange={(v) => void handleToggleActivityBadges(v)}
        label="Oyun ve müzik rozetlerini ismin yanında göster"
      />
    </div>
    <div class="veil-settings-row veil-settings-row-stack">
      <div class="veil-badges-preview-head">
        <div class="veil-badges-self-row">
          <span class="veil-badges-self-name">{identity?.displayName || identity?.username || 'Sen'}</span>
          <ActivityBadges
            totalGameSeconds={identity?.totalGameSeconds ?? 0}
            totalMusicSeconds={identity?.totalMusicSeconds ?? 0}
            uniqueGamesCount={identity?.uniqueGamesCount ?? 0}
            uniqueArtistsCount={identity?.uniqueArtistsCount ?? 0}
            showActivityBadges={true}
            ignoreVisibility={true}
            size={18}
          />
          {#if !badgesVisible}
            <span class="veil-badges-hidden-pill">Diğer kullanıcılardan gizli</span>
          {/if}
        </div>
        <span class="veil-badges-totals">
          Oyun: {formatDurationHoursMinutes(gameBadgeProgress.totalSeconds)}
          · Müzik: {formatDurationHoursMinutes(musicBadgeProgress.totalSeconds)}
        </span>
      </div>
      {#if !gameBadgeProgress.current && !musicBadgeProgress.current}
        <div class="veil-badges-totals">
          İlk kademe (5 sa): Oyun {formatDurationHoursMinutes(gameBadgeProgress.remainingSeconds)} · Müzik {formatDurationHoursMinutes(musicBadgeProgress.remainingSeconds)} kaldı
        </div>
      {/if}
    </div>
  </div>

  <details class="veil-accordion" id="account-device" style="margin-bottom: var(--space-5);">
    <summary class="veil-accordion-summary">
      <span>Cihaz &amp; Kimlik Bilgileri</span>
      <span class="veil-accordion-chevron" aria-hidden="true">
        <Icon name="chevron-down" size={16} />
      </span>
    </summary>
    <div class="veil-accordion-body">
      <div class="veil-settings-row">
        <div class="veil-settings-row-info">
          <div class="veil-settings-row-label">Cihaz adı</div>
          <div class="veil-settings-row-desc veil-mono">{deviceName}</div>
        </div>
      </div>
      <div class="veil-settings-row">
        <div class="veil-settings-row-info">
          <div class="veil-settings-row-label">Platform</div>
          <div class="veil-settings-row-desc veil-mono">{deviceOs || '—'}</div>
        </div>
      </div>
      <div class="veil-settings-row">
        <div class="veil-settings-row-info">
          <div class="veil-settings-row-label">Cihaz Kimliği</div>
          <div
            class="veil-settings-row-desc veil-mono"
            data-streamer-mask="id"
            data-auto-protect="secret"
            data-revealed={devIdRevealed}
          >
            {devIdDisplay}
          </div>
        </div>
        {#if identity?.deviceId}
          <div style="display:flex;gap:4px;">
            <button
              class="btn-icon"
              type="button"
              title={devIdRevealed ? 'Gizle' : '5 saniyeliğine göster'}
              onclick={() => privacyShield.toggleSecret('device-id', 5)}
            >
              <Icon name={devIdRevealed ? 'eye-off' : 'eye'} size={14} />
            </button>
            <button
              class="btn-icon"
              type="button"
              title="Cihaz kimliğini kopyala"
              aria-label="Cihaz kimliğini kopyala"
              onclick={() => copyText(identity.deviceId, 'Cihaz kimliği')}
            >
              <Icon name="copy" size={14} />
            </button>
          </div>
        {/if}
      </div>

      <div class="veil-settings-row" style="flex-direction:column;align-items:stretch;">
        <div class="veil-settings-row-info">
          <div class="veil-settings-row-label">Kimlik parmak izi</div>
          <div class="veil-settings-row-desc">
            Görüşmelerde kimliğini karşı tarafla eşleştirmek için kullanabilirsin.
          </div>
        </div>
        {#if fingerprint}
          <pre
            class="veil-fingerprint"
            aria-label="Kimlik parmak izi"
            data-streamer-mask="id"
            data-auto-protect="secret"
            data-revealed={fpRevealed}
          >{fpRevealed ? formatFingerprint(fingerprint) : ($streamerMode.enabled || $isShieldActive ? '•••• •••• •••• •••• •••• •••• •••• ••••' : formatFingerprint(fingerprint))}</pre>
          <div style="display:flex;gap:8px;margin-top:4px;">
            <button
              class="btn btn-secondary btn-sm"
              type="button"
              onclick={() => privacyShield.toggleSecret('fingerprint', 5)}
            >
              <Icon name={fpRevealed ? 'eye-off' : 'eye'} size={14} />
              {fpRevealed ? 'Gizle' : '5 sn Göster'}
            </button>
            <button
              class="btn btn-secondary btn-sm"
              type="button"
              onclick={() => copyText(fingerprint, 'Parmak izi')}
            >
              <Icon name="copy" size={14} />
              Kopyala
            </button>
          </div>
        {:else if fingerprintError}
          <p class="veil-form-error">{fingerprintError}</p>
        {/if}
      </div>
    </div>
  </details>

  <div class="veil-settings-group" id="account-status">
    <div class="veil-settings-group-label">Oturum</div>
    <button
      class="btn btn-danger"
      onclick={signOut}
      disabled={signingOut}
    >
      {signingOut ? 'Kapatılıyor…' : 'Oturumu Kapat'}
      {#if !signingOut}<Icon name="logout" size={16} />{/if}
    </button>
    <p class="veil-settings-row-desc veil-settings-footnote">
      Oturum kapatmak hesabını silmez; verilerin cihazında güvende kalır.
    </p>
  </div>

  <MediaPickerModal
    open={mediaPickerMode !== null}
    mode={mediaPickerMode ?? 'avatar'}
    userId={identity?.id ?? ''}
    displayName={identity?.displayName ?? identity?.username ?? ''}
    currentHash={mediaPickerMode === 'banner' ? (identity?.bannerHash ?? null) : (identity?.avatarHash ?? null)}
    onUpload={(target) => {
      if (target === 'banner') void changeBanner();
      else void changeAvatar();
    }}
    onPickGif={(target) => {
      gifPickerOpen = target;
    }}
    onSelectRecent={(target, hash) => {
      void applyRecentMedia(target, hash);
    }}
    onClose={() => (mediaPickerMode = null)}
  />

  {#if gifPickerOpen}
    <div class="veil-gif-picker-anchor">
      {#await loadGifPicker() then { default: GifPicker }}
        <GifPicker
          quality={gifPickerOpen}
          onSelect={handleGifSelect}
          onClose={() => (gifPickerOpen = null)}
        />
      {/await}
    </div>
  {/if}

  {#if avatarCropSrc}
    <ImageCropModal
      src={avatarCropSrc}
      shape="circle"
      aspectRatio={1}
      title="Profil Fotoğrafını Ayarla"
      onSave={handleAvatarCropSave}
      onClose={() => { avatarCropSrc = null; }}
    />
  {/if}

  {#if cropSrc}
    <BannerCropModal
      src={cropSrc}
      aspectRatio={3}
      title="Profil Bannerını Ayarla"
      hasAvatarPreview={true}
      avatarName={identity?.displayName ?? identity?.username}
      avatarHash={identity?.avatarHash}
      onSave={handleBannerCropSave}
      onClose={() => { cropSrc = null; }}
    />
  {/if}
</section>

<style>
  .veil-mono { font-family: var(--font-mono); font-size: var(--text-xs); word-break: break-all; }
  .veil-fingerprint {
    margin: var(--space-2) 0;
    padding: var(--space-3);
    background: var(--veil-bg-void);
    border: 1px solid var(--veil-border);
    border-radius: var(--radius-lg);
    font-family: var(--font-mono);
    font-size: var(--text-sm);
    letter-spacing: 0.08em;
    line-height: var(--leading-relaxed);
    user-select: text;
    white-space: pre-wrap;
    word-break: break-all;
  }
  .veil-settings-footnote { margin-top: var(--space-2); }

  .veil-profile-hero {
    position: relative;
    border-radius: var(--radius-2xl);
    overflow: hidden;
    background: var(--veil-bg-elevated);
    border: 1px solid var(--veil-border-subtle);
    margin-bottom: var(--space-8);
    box-shadow: var(--shadow-md);
  }
  .veil-profile-hero-banner {
    width: 100%;
    height: 144px;
    aspect-ratio: 3 / 1;
    max-height: 144px;
    position: relative;
    background:
      radial-gradient(120% 160% at 15% 0%, var(--veil-brand-subtle), transparent 55%),
      linear-gradient(160deg, var(--veil-bg-surface), var(--veil-bg-void));
    overflow: hidden;
    display: block;
    cursor: pointer;
  }
  .veil-banner-hit {
    position: absolute;
    inset: 0;
    width: 100%;
    height: 100%;
    border: none;
    padding: 0;
    background: transparent;
    cursor: pointer;
    z-index: var(--z-base);
  }
  .veil-banner-hover-overlay {
    position: absolute;
    inset: 0;
    background: rgba(9, 11, 14, 0.45);
    display: flex;
    align-items: center;
    justify-content: center;
    opacity: 0;
    pointer-events: none;
    transition: opacity var(--t-base);
    z-index: var(--z-base);
  }
  .veil-profile-hero-banner:hover .veil-banner-hover-overlay {
    opacity: 1;
  }
  .veil-banner-hover-icon {
    width: 36px;
    height: 36px;
    border-radius: 50%;
    background: rgba(17, 20, 26, 0.85);
    border: 1px solid rgba(255, 255, 255, 0.16);
    color: #ffffff;
    display: flex;
    align-items: center;
    justify-content: center;
  }
  :global(.veil-profile-hero-banner-img) {
    width: 100%;
    height: 100%;
    min-height: 160px;
    object-fit: cover;
    object-position: center;
    display: block;
  }
  :global(.veil-profile-hero-banner-img .veil-banner-wrapper) {
    height: 100%;
    min-height: 160px;
  }
  :global(.veil-profile-hero-banner-img img) {
    object-fit: cover;
    object-position: center;
  }
  .veil-gif-picker-anchor {
    position: fixed;
    right: var(--space-6);
    bottom: var(--space-6);
    width: 0;
    height: 0;
    z-index: var(--z-modal);
  }
  .veil-profile-hero-body {
    padding: 0 var(--space-6) var(--space-5);
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
  }
  .veil-profile-hero-top {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    margin-top: 0;
    padding-top: 0;
    position: relative;
    z-index: var(--z-base);
    gap: var(--space-3);
  }
  .veil-profile-hero-top :global(.veil-avatar) {
    border: 4px solid var(--veil-bg-elevated);
    border-radius: var(--radius-full);
    box-shadow: var(--shadow-lg);
  }
  .veil-profile-info { color: var(--veil-text-primary); }
  .veil-profile-hero.tone-light .veil-profile-info { color: #111827; }
  .veil-profile-hero.has-gradient:not(.tone-light) .veil-profile-info { color: #fff; }
  .veil-profile-info { min-width: 0; }

  .veil-settings-row-stack { flex-direction: column; align-items: stretch; gap: var(--space-3); }

  .veil-avatar-edit {
    position: relative;
    z-index: var(--z-sidebar);
    flex-shrink: 0;
    margin-top: -48px;
  }
  .veil-avatar-edit-btn {
    position: absolute;
    inset: 0;
    display: flex;
    align-items: center;
    justify-content: center;
    border: none;
    border-radius: var(--radius-full);
    background: hsl(220 20% 4% / 0.55);
    color: #fff;
    opacity: 0;
    cursor: pointer;
    transition: opacity var(--t-base);
  }
  .veil-avatar-edit:hover .veil-avatar-edit-btn { opacity: 1; }
  .veil-avatar-edit-btn:disabled { cursor: wait; }


  .veil-profile-hero.has-gradient:not(.tone-light) .veil-profile-hero-top :global(.veil-avatar) {
    border-color: rgba(15, 23, 42, 0.72);
  }
  .veil-profile-hero.tone-light {
    border-color: rgba(17, 24, 39, 0.14);
  }
  .veil-profile-hero.tone-light .veil-profile-hero-top :global(.veil-avatar) {
    border-color: rgba(255, 255, 255, 0.85);
  }

  .veil-gradient-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-3);
    flex-wrap: wrap;
  }
  .veil-gradient-active-name {
    font-size: var(--text-xs);
    font-weight: 600;
    color: var(--veil-text-secondary);
    padding: 4px 10px;
    border-radius: var(--radius-full);
    background: var(--veil-bg-surface);
    border: 1px solid var(--veil-border-subtle);
  }
  .veil-gradient-grid {
    display: grid;
    grid-template-columns: repeat(3, minmax(0, 1fr));
    gap: 8px;
  }
  .veil-gradient-swatch {
    width: 100%;
    height: 40px;
    border-radius: var(--radius-lg);
    border: 2px solid rgba(255, 255, 255, 0.14);
    cursor: pointer;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    color: #ffffff;
    transition: transform var(--t-fast), border-color var(--t-fast), box-shadow var(--t-fast);
    padding: 0;
  }
  .veil-gradient-swatch.is-default {
    background: linear-gradient(160deg, #1e2028, #111317);
  }
  .veil-gradient-swatch.tone-light {
    color: #111827;
    border-color: rgba(17, 24, 39, 0.18);
  }
  .veil-gradient-swatch:hover {
    transform: translateY(-1px);
    border-color: var(--veil-border-focus);
  }
  .veil-gradient-swatch.selected {
    border-color: var(--veil-brand);
    box-shadow: 0 0 0 2px color-mix(in srgb, var(--veil-brand) 45%, transparent);
    transform: scale(1.03);
  }

  .account-columns {
    display: grid;
    grid-template-columns: minmax(0, 1fr) 220px;
    gap: 20px;
    align-items: start;
  }
  .account-edit-col { min-width: 0; }
  .account-preview-col { width: 100%; min-width: 0; }

  .inline-name { display: inline-flex; align-items: center; gap: 6px; border: 0; background: transparent; color: inherit; font-size: var(--text-xl); font-weight: 700; padding: 0; cursor: pointer; text-align: left; }
  .inline-name :global(svg) { opacity: 0; transition: opacity .15s ease; }
  .inline-name:hover :global(svg) { opacity: .7; }
  .inline-edit-row { display: flex; align-items: center; gap: 5px; }
  .inline-input { min-width: 0; flex: 1; height: 30px; border-radius: 7px; border: 1px solid var(--veil-border-strong); background: rgba(0,0,0,.25); color: inherit; padding: 0 8px; font: inherit; font-size: 14px; }
  .inline-username { font-family: ui-monospace, SFMono-Regular, monospace; font-size: 12px; border: 0; background: transparent; color: inherit; opacity: .8; padding: 0; cursor: pointer; text-align: left; }
  .inline-username-row { display: flex; align-items: center; gap: 5px; }
  .inline-copy, .inline-ok, .inline-cancel { width: 26px; height: 26px; border-radius: 6px; border: 1px solid rgba(255,255,255,.14); background: rgba(0,0,0,.2); color: inherit; display: inline-flex; align-items: center; justify-content: center; cursor: pointer; flex-shrink: 0; }
  .inline-ok { color: var(--veil-brand); }
  .inline-cancel:hover { color: #ef4444; }
  .inline-bio { display: flex; align-items: flex-start; gap: 6px; width: 100%; margin-top: 7px; padding: 0; border: 0; background: transparent; color: inherit; text-align: left; cursor: pointer; }
  .inline-bio-text { white-space: pre-wrap; overflow-wrap: anywhere; font-size: 12px; line-height: 1.45; opacity: .88; }
  .inline-placeholder { font-size: 12px; opacity: .5; }
  .inline-bio :global(svg) { margin-top: 3px; opacity: 0; }
  .inline-bio:hover :global(svg) { opacity: .65; }
  .inline-bio-input { width: 100%; margin-top: 7px; resize: vertical; min-height: 62px; border-radius: 8px; border: 1px solid var(--veil-border-strong); background: rgba(0,0,0,.25); color: inherit; padding: 7px 8px; font: inherit; font-size: 12px; }
  .inline-bio-actions { display: flex; align-items: center; justify-content: flex-end; gap: 5px; margin-top: 4px; font-size: 10px; opacity: .8; }
  .inline-error { margin: 2px 0 0; font-size: 10px; color: #f87171; }
  .inline-hint { margin: 2px 0 0; font-size: 10px; opacity: .65; }
  .inline-hint.ok { color: var(--veil-brand); }

  .veil-avatar-edit { margin-top: -56px; }
  .veil-avatar-edit :global(.veil-avatar) { width: 112px; height: 112px; }
  .veil-avatar-edit :global(.veil-avatar-fallback) { font-size: 32px; font-weight: 700; }
  .veil-profile-hero-top :global(.veil-avatar) { border-width: 5px; box-shadow: 0 0 0 5px rgba(15,23,42,.55); }
  .inline-name { padding: 1px 8px; margin-left: -8px; border: 1px dashed rgba(255,255,255,.15); border-radius: 8px; transition: border-color .15s ease, background .15s ease; }
  .inline-name:hover { border-color: rgba(255,255,255,.35); background: rgba(255,255,255,.05); }
  .inline-name :global(svg) { opacity: .5; }
  .inline-name:hover :global(svg) { opacity: .95; }
  .inline-username-row { display: inline-flex; align-items: center; gap: 5px; padding: 2px 8px; margin-left: -8px; border: 1px dashed rgba(255,255,255,.15); border-radius: 8px; transition: border-color .15s ease, background .15s ease; }
  .inline-username-row:hover { border-color: rgba(255,255,255,.35); background: rgba(255,255,255,.05); }
  .inline-username { display: inline-flex; align-items: center; gap: 5px; opacity: .85; }
  .inline-username :global(svg) { opacity: .55; }
  .inline-username:hover :global(svg) { opacity: .95; }
  .inline-bio { padding: 5px 8px; margin-left: -8px; border: 1px dashed rgba(255,255,255,.15); border-radius: 8px; transition: border-color .15s ease, background .15s ease; }
  .inline-bio:hover { border-color: rgba(255,255,255,.35); background: rgba(255,255,255,.05); }
  .inline-bio :global(svg) { opacity: .55; }
  .inline-bio:hover :global(svg) { opacity: .95; }
  .veil-gradient-head { display: flex; flex-direction: column; align-items: flex-start; justify-content: flex-start; gap: 6px; }
  .veil-gradient-active-name { margin-top: 0; }

  .veil-avatar-edit-btn { flex-direction: column; gap: 3px; background: rgba(0,0,0,.48); color: #fff; opacity: 0; transition: opacity .18s ease; }
  .veil-avatar-edit:hover .veil-avatar-edit-btn { opacity: 1; }
  .avatar-edit-label { font-size: 9.5px; font-weight: 600; }

  .account-edit-col { min-width: 0; overflow: hidden; }
  .veil-gradient-grid { width: 100%; box-sizing: border-box; }
  .veil-gradient-swatch { min-width: 0; box-sizing: border-box; }
  .veil-settings-group { box-sizing: border-box; }
  .veil-gradient-head { width: 100%; min-width: 0; }
  .veil-gradient-head .veil-settings-row-label { white-space: nowrap; overflow: hidden; text-overflow: ellipsis; max-width: 100%; }

  .veil-badges-preview-head {
    width: 100%;
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    flex-wrap: wrap;
  }
  .veil-badges-self-row {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    min-width: 0;
  }
  .veil-badges-self-name {
    font-size: 13px;
    font-weight: 600;
    color: var(--veil-text-primary);
  }
  .veil-badges-hidden-pill {
    font-size: 10px;
    font-weight: 600;
    padding: 2px 7px;
    border-radius: 999px;
    background: rgba(245, 158, 11, 0.14);
    color: #fbbf24;
    border: 1px solid rgba(245, 158, 11, 0.28);
  }
  .veil-badges-totals {
    font-size: 11.5px;
    color: var(--veil-text-muted);
  }
</style>
