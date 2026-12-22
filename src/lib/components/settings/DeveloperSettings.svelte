<script lang="ts">
  /**
   * DeveloperSettings — Discord Developer Portal tarzı bot paneli:
   * bot oluştur, token yönet, .env kopyala, sunucuya ekle, sil.
   */
  import { onMount } from 'svelte';
  import Icon from '../ui/Icon.svelte';
  import Avatar from '../ui/Avatar.svelte';
  import BannerImage from '../ui/BannerImage.svelte';
  import Toggle from '../ui/Toggle.svelte';
  import { giphyUrlForQuality, type GiphyGif } from '$lib/utils/giphy';

  let devGifPickerPromise: Promise<typeof import('../chat/GifPicker.svelte')> | null = null;
  function loadGifPicker() {
    return (devGifPickerPromise ??= import('../chat/GifPicker.svelte'));
  }
  import { uiStore } from '$lib/stores/ui';
  import { spaceStore } from '$lib/stores/spaces';
  import { permissionsStore } from '$lib/stores/permissions';
  import { toastStore } from '$lib/stores/notifications';
  import { copyText } from '$lib/utils/clipboard';
  import { isDevMode, setDevMode } from '$lib/utils/devMode';
  import {
    ALL_BOT_PERMISSIONS,
    BOT_PERMISSIONS,
    BotApiError,
    botErrorMessage,
    createBot,
    deleteBot,
    inviteBot,
    listMyBots,
    resetBotToken,
    updateBotProfile,
    type BotProfilePatch,
    type MyBot,
  } from '$lib/bots/api';

  /** Same base URL the Tauri bridge uses for every bot-api call. */
  const API_URL = 'https://api.80-253-246-50.sslip.io/functions/v1/bot-api';
  const TOKEN_PLACEHOLDER = '<BOT_TOKEN>';
  const MASKED_TOKEN = '••••••••••••';

  let devMode = $state(true);

  let bots = $state<MyBot[]>([]);
  let loading = $state(false);
  let error = $state<string | null>(null);
  let selectedId = $state<string | null>(null);
  const selected = $derived(bots.find((bot) => bot.id === selectedId) ?? null);

  /** Session-only avatar preview from the create modal, until it is saved. */
  let botAvatars = $state<Record<string, string>>({});

  // ── Bot Profili (persisted in users.avatar_hash / banner_hash) ────────────
  // `undefined` means "untouched — show the saved value"; `null` means "clear";
  // a string is a staged absolute/data URL. This keeps "Kaldır" distinguishable
  // from "no change" without a second dirty flag per field.
  let profileName = $state('');
  let profileDescription = $state('');
  let profileAvatarDraft = $state<string | null | undefined>(undefined);
  let profileBannerDraft = $state<string | null | undefined>(undefined);
  let profileGifTarget = $state<'avatar' | 'banner' | null>(null);
  let profileSaving = $state(false);
  let profileUploading = $state<'avatar' | 'banner' | null>(null);
  let profileError = $state<string | null>(null);

  const profileAvatar = $derived(
    profileAvatarDraft !== undefined ? profileAvatarDraft : (selected?.avatarHash ?? null),
  );
  const profileBanner = $derived(
    profileBannerDraft !== undefined ? profileBannerDraft : (selected?.bannerHash ?? null),
  );
  const profileDirty = $derived(
    !!selected &&
      (profileAvatarDraft !== undefined ||
        profileBannerDraft !== undefined ||
        profileName.trim() !== (selected.displayName ?? '').trim() ||
        profileDescription.trim() !== (selected.description ?? '').trim()),
  );

  // Selecting another bot (or refreshing the list after a save) starts the
  // editor from the persisted values. A create-time preview carries over so it
  // can be saved with one click.
  $effect(() => {
    const bot = selected;
    profileName = bot?.displayName ?? '';
    profileDescription = bot?.description ?? '';
    profileAvatarDraft = bot ? botAvatars[bot.id] : undefined;
    profileBannerDraft = undefined;
    profileGifTarget = null;
    profileError = null;
    profileUploading = null;
  });

  // ── Yeni bot ─────────────────────────────────────────────────────────────
  let createOpen = $state(false);
  let nameDraft = $state('');
  let descDraft = $state('');
  let avatarPreview = $state<string | null>(null);
  let gifOpen = $state(false);
  let creating = $state(false);
  let createError = $state<string | null>(null);

  // ── Token & .env ─────────────────────────────────────────────────────────
  let freshToken = $state<string | null>(null);
  let tokenVisible = $state(false);
  let tokenCopied = $state(false);
  let envCopied = $state(false);
  let copiedId = $state<string | null>(null);
  let busy = $state(false);

  // ── Sunucuya ekleme ──────────────────────────────────────────────────────
  let inviteSpaceId = $state('');
  let inviteMask = $state(0);
  let inviteBusy = $state(false);

  const spaces = $derived($spaceStore);
  const perms = $derived($permissionsStore);

  /** Owner of the space, or manage_space on the one being viewed. */
  const adminSpaces = $derived(
    spaces.spaces.filter(
      (space) => space.isOwner || (space.id === $uiStore.activeSpaceId && perms.has('manage_space')),
    ),
  );

  const inviteTotal = $derived(inviteMask & ALL_BOT_PERMISSIONS);

  const envBlock = $derived(
    [
      `LD_BOT_API_URL=${API_URL}`,
      `LD_BOT_TOKEN=${freshToken ?? TOKEN_PLACEHOLDER}`,
      `LD_BOT_ID=${selected?.id ?? '<BOT_ID>'}`,
    ].join('\n'),
  );

  onMount(() => {
    devMode = isDevMode();
    if (devMode) void loadBots();
  });

  async function loadBots() {
    loading = true;
    error = null;
    try {
      bots = await listMyBots();
      if (selectedId && !bots.some((bot) => bot.id === selectedId)) selectedId = null;
    } catch (err) {
      bots = [];
      // An unreachable IPC bridge is the one case worth naming explicitly.
      error = err instanceof BotApiError ? botErrorMessage(err) : 'Bot servisi kullanılamıyor.';
    } finally {
      loading = false;
    }
  }

  function applyDevMode(enabled: boolean) {
    devMode = enabled;
    setDevMode(enabled);
    if (enabled && bots.length === 0 && !loading) void loadBots();
  }

  function selectBot(bot: MyBot) {
    selectedId = bot.id;
    freshToken = null;
    tokenVisible = false;
    tokenCopied = false;
    envCopied = false;
    copiedId = null;
    inviteMask = 0;
  }

  function openCreate() {
    createOpen = true;
    createError = null;
    nameDraft = '';
    descDraft = '';
    avatarPreview = null;
    gifOpen = false;
  }

  function closeCreate() {
    if (creating) return;
    createOpen = false;
    gifOpen = false;
  }

  function onAvatarFile(event: Event) {
    const file = (event.currentTarget as HTMLInputElement).files?.[0];
    if (!file) return;
    if (!file.type.startsWith('image/')) {
      createError = 'Yalnızca görsel dosyaları seçilebilir.';
      return;
    }
    const reader = new FileReader();
    reader.onload = () => {
      avatarPreview = typeof reader.result === 'string' ? reader.result : null;
      createError = null;
    };
    reader.onerror = () => (createError = 'Görsel okunamadı.');
    reader.readAsDataURL(file);
  }

  function onGifSelected(gif: GiphyGif) {
    avatarPreview = gif.fixedWidthUrl ?? gif.originalUrl ?? gif.previewUrl;
    gifOpen = false;
  }

  async function submitCreate() {
    const name = nameDraft.trim();
    if (creating) return;
    if (name.length < 2) {
      createError = 'Bot adı en az 2 karakter olmalı.';
      return;
    }
    creating = true;
    createError = null;
    try {
      const created = await createBot({ name, description: descDraft });
      bots = [created.bot, ...bots.filter((bot) => bot.id !== created.bot.id)];
      if (avatarPreview) botAvatars = { ...botAvatars, [created.bot.id]: avatarPreview };
      selectBot(created.bot);
      freshToken = created.token || null;
      createOpen = false;
      gifOpen = false;
      toastStore.success('Bot oluşturuldu — token yalnızca bir kez gösterilir.');
    } catch (err) {
      createError = botErrorMessage(err);
    } finally {
      creating = false;
    }
  }

  async function copyId(id: string) {
    if (!id) return;
    if (!(await copyText(id))) {
      toastStore.error('Kopyalanamadı.');
      return;
    }
    copiedId = id;
    setTimeout(() => {
      if (copiedId === id) copiedId = null;
    }, 1600);
    toastStore.success('Bot ID kopyalandı.');
  }

  async function copyToken() {
    if (!freshToken) return;
    if (!(await copyText(freshToken))) {
      toastStore.error('Kopyalanamadı.');
      return;
    }
    tokenCopied = true;
    setTimeout(() => (tokenCopied = false), 1600);
    toastStore.success('Token kopyalandı.');
  }

  async function copyEnv() {
    if (!(await copyText(envBlock))) {
      toastStore.error('Kopyalanamadı.');
      return;
    }
    envCopied = true;
    setTimeout(() => (envCopied = false), 1600);
    toastStore.success('.env kopyalandı.');
  }

  async function resetToken() {
    if (!selected || busy) return;
    const ok = await uiStore.confirm(
      'Token yenilenince botun eski tokenı hemen geçersiz olur. Devam et?',
      { title: 'Token Yenile', confirmLabel: 'Yenile', danger: true },
    );
    if (!ok) return;
    busy = true;
    try {
      const result = await resetBotToken(selected.id);
      freshToken = result.token || null;
      tokenVisible = false;
      tokenCopied = false;
      envCopied = false;
      toastStore.success('Yeni token oluşturuldu.');
    } catch (err) {
      toastStore.error(botErrorMessage(err));
    } finally {
      busy = false;
    }
  }

  async function inviteSelectedBot() {
    if (!selected || !inviteSpaceId || inviteBusy) return;
    inviteBusy = true;
    try {
      await inviteBot(inviteSpaceId, selected.id, inviteTotal, {
        name: selected.displayName || selected.username,
        description: selected.description,
      });
      const serverName = adminSpaces.find((space) => space.id === inviteSpaceId)?.name ?? 'Sunucu';
      toastStore.success(`Bot "${serverName}" sunucusuna eklendi.`);
    } catch (err) {
      toastStore.error(botErrorMessage(err));
    } finally {
      inviteBusy = false;
    }
  }

  async function removeSelectedBot() {
    if (!selected || busy) return;
    const name = selected.displayName || selected.username || 'Bot';
    const ok = await uiStore.confirm(
      `"${name}" botu, tokenları ve komutları kalıcı olarak silinecek. Emin misin?`,
      { title: 'Botu Sil', confirmLabel: 'Sil', danger: true },
    );
    if (!ok) return;
    const botId = selected.id;
    busy = true;
    try {
      await deleteBot(botId);
      bots = bots.filter((bot) => bot.id !== botId);
      if (selectedId === botId) selectedId = null;
      freshToken = null;
      const avatars = { ...botAvatars };
      delete avatars[botId];
      botAvatars = avatars;
      toastStore.success('Bot silindi.');
    } catch (err) {
      toastStore.error(botErrorMessage(err));
    } finally {
      busy = false;
    }
  }

  function toggleBit(mask: number, bit: number): number {
    return (mask ^ bit) >>> 0;
  }

  function formatDate(iso: string | null): string {
    if (!iso) return '—';
    const date = new Date(iso);
    return Number.isNaN(date.getTime()) ? '—' : date.toLocaleDateString('tr-TR');
  }

  function formatLastSeen(iso: string | null | undefined): string {
    if (!iso) return 'hiç bağlanmadı';
    const date = new Date(iso);
    return Number.isNaN(date.getTime()) ? 'hiç bağlanmadı' : `son görülme ${date.toLocaleString('tr-TR')}`;
  }

  // ── Bot Profili: görsel hazırlama ─────────────────────────────────────────

  interface ScaleOptions {
    maxWidth: number;
    maxHeight: number;
    quality: number;
    maxBytes: number;
  }

  const AVATAR_SCALE: ScaleOptions = { maxWidth: 512, maxHeight: 512, quality: 0.85, maxBytes: 300 * 1024 };
  const BANNER_SCALE: ScaleOptions = { maxWidth: 1600, maxHeight: 600, quality: 0.85, maxBytes: 400 * 1024 };

  function readFileAsDataUrl(file: File): Promise<string> {
    return new Promise((resolve, reject) => {
      const reader = new FileReader();
      reader.onload = () => resolve(typeof reader.result === 'string' ? reader.result : '');
      reader.onerror = () => reject(new Error('Dosya okunamadı.'));
      reader.readAsDataURL(file);
    });
  }

  function loadImageElement(src: string): Promise<HTMLImageElement> {
    return new Promise((resolve, reject) => {
      const image = new Image();
      image.onload = () => resolve(image);
      image.onerror = () => reject(new Error('Görsel açılamadı — dosya bozuk olabilir.'));
      image.src = src;
    });
  }

  /** `toDataURL` silently falls back to PNG when WebP is unsupported. */
  function encodeCanvas(canvas: HTMLCanvasElement, type: string, quality: number): string {
    const encoded = canvas.toDataURL(type, quality);
    if (encoded.startsWith(`data:${type}`)) return encoded;
    return canvas.toDataURL('image/jpeg', quality);
  }

  function dataUrlBytes(dataUrl: string): number {
    const comma = dataUrl.indexOf(',');
    const payload = comma >= 0 ? dataUrl.slice(comma + 1) : dataUrl;
    const padding = payload.endsWith('==') ? 2 : payload.endsWith('=') ? 1 : 0;
    return Math.max(0, Math.floor((payload.length * 3) / 4) - padding);
  }

  /**
   * Downscales a picked file on a canvas to fit `maxWidth`×`maxHeight`,
   * encodes WebP (JPEG fallback) and steps quality down until `maxBytes`.
   * Resolves with a `data:image/...` URL the edge function accepts.
   */
  async function fileToScaledDataUrl(file: File, options: ScaleOptions): Promise<string> {
    const source = await readFileAsDataUrl(file);
    const image = await loadImageElement(source);
    const width0 = image.naturalWidth || image.width;
    const height0 = image.naturalHeight || image.height;
    if (!width0 || !height0) throw new Error('Görsel boyutu okunamadı.');

    const scale = Math.min(1, options.maxWidth / width0, options.maxHeight / height0);
    const width = Math.max(1, Math.round(width0 * scale));
    const height = Math.max(1, Math.round(height0 * scale));

    const canvas = document.createElement('canvas');
    canvas.width = width;
    canvas.height = height;
    const ctx = canvas.getContext('2d');
    if (!ctx) throw new Error('Görsel işlenemedi.');
    // JPEG has no alpha channel: a matte keeps transparent PNGs from going black.
    ctx.fillStyle = '#14181F';
    ctx.fillRect(0, 0, width, height);
    ctx.imageSmoothingEnabled = true;
    ctx.imageSmoothingQuality = 'high';
    ctx.drawImage(image, 0, 0, width, height);

    let dataUrl = encodeCanvas(canvas, 'image/webp', options.quality);
    if (dataUrlBytes(dataUrl) > options.maxBytes) {
      dataUrl = encodeCanvas(canvas, 'image/jpeg', options.quality);
    }
    for (let quality = options.quality - 0.1; dataUrlBytes(dataUrl) > options.maxBytes && quality >= 0.45; quality -= 0.1) {
      dataUrl = encodeCanvas(canvas, 'image/jpeg', quality);
    }
    if (dataUrlBytes(dataUrl) > options.maxBytes) {
      throw new Error(
        `Görsel ${Math.round(options.maxBytes / 1024)} KB sınırına indirilemedi — daha küçük bir dosya seç.`,
      );
    }
    return dataUrl;
  }

  async function onProfileImageFile(kind: 'avatar' | 'banner', event: Event) {
    const input = event.currentTarget as HTMLInputElement;
    const file = input.files?.[0];
    input.value = ''; // aynı dosya yeniden seçilebilsin
    if (!file || profileUploading) return;
    if (!file.type.startsWith('image/')) {
      profileError = 'Yalnızca görsel dosyaları seçilebilir.';
      return;
    }
    const targetBotId = selectedId;
    profileError = null;
    profileUploading = kind;
    try {
      const dataUrl = await fileToScaledDataUrl(file, kind === 'avatar' ? AVATAR_SCALE : BANNER_SCALE);
      // The user switched bots while the file was being processed.
      if (selectedId !== targetBotId) return;
      if (kind === 'avatar') profileAvatarDraft = dataUrl;
      else profileBannerDraft = dataUrl;
      profileGifTarget = null;
    } catch (err) {
      if (selectedId === targetBotId) {
        profileError = err instanceof Error ? err.message : 'Görsel işlenemedi.';
      }
    } finally {
      profileUploading = null;
    }
  }

  function onProfileGifSelected(gif: GiphyGif) {
    const target = profileGifTarget ?? 'avatar';
    profileGifTarget = null;
    const url = giphyUrlForQuality(gif, target);
    if (!url) {
      profileError = 'GIF bağlantısı okunamadı.';
      return;
    }
    if (target === 'avatar') profileAvatarDraft = url;
    else profileBannerDraft = url;
    profileError = null;
  }

  function clearProfileImage(kind: 'avatar' | 'banner') {
    if (kind === 'avatar') profileAvatarDraft = null;
    else profileBannerDraft = null;
    profileError = null;
  }

  /**
   * The IPC bridge flattens the edge function's JSON body into a fixed message,
   * so map the statuses this endpoint can return to actionable Turkish text and
   * keep any specific transport message instead of hiding it.
   */
  function profileErrorMessage(err: unknown): string {
    if (!(err instanceof BotApiError)) return 'Bot profili kaydedilemedi.';
    const raw = err.message.trim();
    if (err.status === 413) {
      return 'Görsel çok büyük — avatar en fazla 300 KB, banner en fazla 400 KB olabilir.';
    }
    if (err.status === 404) return 'Bot bulunamadı ya da bu botun sahibi değilsin.';
    if (err.status === 401) return 'Oturum doğrulanamadı.';
    if (err.status === 400 || /Geçersiz istek|invalid/i.test(raw)) {
      return 'Profil doğrulanamadı — görünen ad 1–64, açıklama en fazla 500 karakter olmalı.';
    }
    if (raw && !/^server returned an error|^not authenticated|^permission denied|^rate limit exceeded/i.test(raw)) {
      return raw;
    }
    return botErrorMessage(err);
  }

  async function saveBotProfile() {
    if (!selected || profileSaving) return;
    const bot = selected;
    const name = profileName.trim();
    if (name.length < 1 || name.length > 64) {
      profileError = 'Görünen ad 1–64 karakter olmalı.';
      return;
    }
    const description = profileDescription.trim();
    if (description.length > 500) {
      profileError = 'Açıklama en fazla 500 karakter olabilir.';
      return;
    }

    const patch: BotProfilePatch = {};
    if (name !== (bot.displayName ?? '').trim()) patch.displayName = name;
    if (description !== (bot.description ?? '').trim()) patch.description = description;
    if (profileAvatarDraft !== undefined) patch.avatarUrl = profileAvatarDraft;
    if (profileBannerDraft !== undefined) patch.bannerUrl = profileBannerDraft;
    if (Object.keys(patch).length === 0) {
      profileError = 'Kaydedilecek değişiklik yok.';
      return;
    }

    profileSaving = true;
    profileError = null;
    try {
      const updated = await updateBotProfile(bot.id, patch);
      // Replace in place: the cards and the detail header re-render immediately.
      bots = bots.map((entry) => (entry.id === updated.id ? updated : entry));
      if (botAvatars[updated.id]) {
        const next = { ...botAvatars };
        delete next[updated.id];
        botAvatars = next;
      }
      toastStore.success('Bot profili güncellendi.');
    } catch (err) {
      const message = profileErrorMessage(err);
      profileError = message;
      toastStore.error(message);
    } finally {
      profileSaving = false;
    }
  }
</script>

<div class="ds-pane">
  <div class="ds-master" class:enabled={devMode}>
    <div class="ds-master-left">
      <div class="ds-master-icon" class:enabled={devMode}>
        <Icon name="terminal" size={20} />
      </div>
      <div>
        <div class="ds-master-title">Geliştirici Modu</div>
        <div class="ds-master-sub">
          Bot panelini ve sağ tık menülerindeki "ID kopyala" seçeneklerini açar.
        </div>
      </div>
    </div>
    <Toggle checked={devMode} onChange={applyDevMode} label="Geliştirici Modu" />
  </div>

  {#if !devMode}
    <p class="ds-hint">Geliştirici modu kapalı — açtığında bot yönetimi yeniden görünür.</p>
  {:else}
    <div class="ds-section">
      <div class="ds-section-head">
        <span class="ds-section-title">Botlarım</span>
        <button type="button" class="ds-create-btn" onclick={openCreate}>
          <Icon name="plus" size={14} />
          <span>Yeni Bot Oluştur</span>
        </button>
      </div>

      {#if loading && bots.length === 0}
        <div class="ds-status">
          <span class="veil-spinner veil-spinner-sm" aria-hidden="true"></span>
          Botlar yükleniyor…
        </div>
      {:else if error}
        <p class="ds-error" role="alert">{error}</p>
        <button type="button" class="btn btn-secondary btn-sm" onclick={() => void loadBots()}>
          <Icon name="refresh-cw" size={13} />
          <span>Tekrar dene</span>
        </button>
      {:else if bots.length === 0}
        <p class="ds-hint">Henüz botun yok. "Yeni Bot Oluştur" ile ilk botunu oluştur.</p>
      {:else}
        <div class="ds-bot-grid">
          {#each bots as bot (bot.id)}
            <button
              type="button"
              class="ds-bot-card"
              class:selected={selectedId === bot.id}
              onclick={() => selectBot(bot)}
            >
              <Avatar
                name={bot.displayName || bot.username || 'Bot'}
                size="sm"
                hash={bot.avatarHash ?? botAvatars[bot.id] ?? null}
              />
              <span class="ds-bot-card-info">
                <span class="ds-bot-card-name">
                  {bot.displayName || bot.username || 'Bot'}
                  <span class="ds-bot-badge">BOT</span>
                </span>
                <span class="ds-bot-card-meta">
                  {formatDate(bot.createdAt)} · {formatLastSeen(bot.lastUsedAt)}
                </span>
              </span>
            </button>
          {/each}
        </div>
      {/if}
    </div>

    {#if selected}
      <div class="ds-section ds-detail">
        {#if selected.bannerHash}
          <div class="ds-detail-banner">
            <BannerImage hash={selected.bannerHash} alt="" />
          </div>
        {/if}
        <div class="ds-detail-head">
          <Avatar
            name={selected.displayName || selected.username || 'Bot'}
            size="lg"
            hash={selected.avatarHash ?? botAvatars[selected.id] ?? null}
          />
          <div class="ds-detail-title">
            <div class="ds-detail-name">
              {selected.displayName || selected.username || 'Bot'}
              <span class="ds-bot-badge">BOT</span>
            </div>
            <p>{selected.description || 'Açıklama yok.'}</p>
          </div>
        </div>

        <div class="ds-field ds-profile">
          <div class="ds-field-row ds-field-row-between">
            <span class="ds-field-label">Bot Profili</span>
            <span class="ds-profile-status" class:dirty={profileDirty}>
              {profileSaving ? 'Kaydediliyor…' : profileDirty ? 'Kaydedilmemiş değişiklik' : 'Güncel'}
            </span>
          </div>

          <div class="ds-profile-media">
            <div class="ds-profile-avatar-block">
              <div class="ds-profile-avatar">
                <Avatar
                  name={profileName || selected.username || 'Bot'}
                  size="2xl"
                  hash={profileAvatar}
                />
              </div>
              <div class="ds-profile-actions">
                <button
                  type="button"
                  class="btn btn-secondary btn-sm"
                  data-gif-toggle
                  onclick={() => (profileGifTarget = profileGifTarget === 'avatar' ? null : 'avatar')}
                  disabled={profileSaving}
                >
                  <Icon name="film" size={13} />
                  <span>GIF Seç</span>
                </button>
                <label class="btn btn-secondary btn-sm ds-file-btn">
                  <Icon name="upload" size={13} />
                  <span>{profileUploading === 'avatar' ? 'İşleniyor…' : 'Dosya Yükle'}</span>
                  <input
                    type="file"
                    accept="image/png,image/jpeg,image/webp,image/gif"
                    onchange={(e) => void onProfileImageFile('avatar', e)}
                    disabled={profileSaving || profileUploading !== null}
                  />
                </label>
                <button
                  type="button"
                  class="btn btn-ghost btn-sm"
                  onclick={() => clearProfileImage('avatar')}
                  disabled={profileSaving || !profileAvatar}
                >
                  <Icon name="trash" size={13} />
                  <span>Kaldır</span>
                </button>
              </div>
            </div>

            <div class="ds-profile-banner-block">
              <div class="ds-profile-banner" class:empty={!profileBanner}>
                {#if profileBanner}
                  <BannerImage hash={profileBanner} alt="" />
                {:else}
                  <span>Banner yok</span>
                {/if}
              </div>
              <div class="ds-profile-actions">
                <button
                  type="button"
                  class="btn btn-secondary btn-sm"
                  data-gif-toggle
                  onclick={() => (profileGifTarget = profileGifTarget === 'banner' ? null : 'banner')}
                  disabled={profileSaving}
                >
                  <Icon name="film" size={13} />
                  <span>GIF Seç</span>
                </button>
                <label class="btn btn-secondary btn-sm ds-file-btn">
                  <Icon name="upload" size={13} />
                  <span>{profileUploading === 'banner' ? 'İşleniyor…' : 'Dosya Yükle'}</span>
                  <input
                    type="file"
                    accept="image/png,image/jpeg,image/webp,image/gif"
                    onchange={(e) => void onProfileImageFile('banner', e)}
                    disabled={profileSaving || profileUploading !== null}
                  />
                </label>
                <button
                  type="button"
                  class="btn btn-ghost btn-sm"
                  onclick={() => clearProfileImage('banner')}
                  disabled={profileSaving || !profileBanner}
                >
                  <Icon name="trash" size={13} />
                  <span>Kaldır</span>
                </button>
              </div>
            </div>
          </div>

          {#if profileGifTarget}
            {#await loadGifPicker() then { default: GifPicker }}
              <GifPicker
                quality={profileGifTarget}
                onSelect={onProfileGifSelected}
                onClose={() => (profileGifTarget = null)}
              />
            {/await}
          {/if}

          <label class="ds-label" for="ds-profile-name">Görünen Ad</label>
          <input
            id="ds-profile-name"
            class="veil-input"
            bind:value={profileName}
            maxlength={64}
            autocomplete="off"
            disabled={profileSaving}
          />

          <div class="ds-field-row ds-field-row-between">
            <label class="ds-label" for="ds-profile-desc">Açıklama</label>
            <span class="ds-profile-count">{profileDescription.length}/500</span>
          </div>
          <textarea
            id="ds-profile-desc"
            class="veil-input ds-textarea"
            bind:value={profileDescription}
            maxlength={500}
            rows={3}
            disabled={profileSaving}
          ></textarea>

          {#if profileError}
            <p class="ds-error" role="alert">{profileError}</p>
          {/if}

          <div class="ds-profile-save">
            <button
              type="button"
              class="ds-create-btn"
              onclick={() => void saveBotProfile()}
              disabled={profileSaving || !profileDirty}
            >
              <Icon name="check" size={14} />
              <span>{profileSaving ? 'Kaydediliyor…' : 'Kaydet'}</span>
            </button>
          </div>
        </div>

        <div class="ds-field">
          <span class="ds-field-label">Bot ID</span>
          <div class="ds-field-row">
            <code class="ds-code">{selected.id}</code>
            <button type="button" class="btn btn-secondary btn-sm" onclick={() => void copyId(selected.id)}>
              {copiedId === selected.id ? 'Kopyalandı ✓' : 'Kopyala'}
            </button>
          </div>
        </div>

        <div class="ds-field">
          <span class="ds-field-label">Bot Token</span>
          {#if freshToken}
            <div class="ds-token-box">
              <div class="ds-token-warn">
                <Icon name="shield" size={13} />
                Bu token bir daha gösterilmeyecek — şimdi kopyala.
              </div>
              <div class="ds-field-row">
                <code class="ds-code ds-token">{tokenVisible ? freshToken : MASKED_TOKEN}</code>
                <button type="button" class="btn btn-secondary btn-sm" onclick={() => (tokenVisible = !tokenVisible)}>
                  {tokenVisible ? 'Gizle' : 'Göster'}
                </button>
                <button type="button" class="btn btn-secondary btn-sm" onclick={() => void copyToken()}>
                  {tokenCopied ? 'Kopyalandı ✓' : 'Kopyala'}
                </button>
              </div>
              <div>
                <button type="button" class="btn btn-ghost btn-sm" onclick={() => void resetToken()} disabled={busy}>
                  <Icon name="refresh-cw" size={13} />
                  <span>Token Yenile</span>
                </button>
              </div>
            </div>
          {:else}
            <div class="ds-field-row">
              <code class="ds-code ds-token">{MASKED_TOKEN}</code>
              <button
                type="button"
                class="btn btn-secondary btn-sm"
                onclick={() => void resetToken()}
                disabled={busy}
              >
                <Icon name="refresh-cw" size={13} />
                <span>{busy ? 'Yenileniyor…' : 'Token Yenile'}</span>
              </button>
            </div>
          {/if}
        </div>

        <div class="ds-field">
          <div class="ds-field-row ds-field-row-between">
            <span class="ds-field-label">Hazır .env</span>
            <button type="button" class="btn btn-secondary btn-sm" onclick={() => void copyEnv()}>
              <Icon name="copy" size={13} />
              <span>{envCopied ? 'Kopyalandı ✓' : '.env Kopyala'}</span>
            </button>
          </div>
          <pre class="ds-env">{envBlock}</pre>
          {#if !freshToken}
            <p class="ds-hint">
              Token yalnızca oluşturma/yenileme anında görünür — elindeki tokenı yerleştir veya "Token Yenile".
            </p>
          {/if}
        </div>

        <div class="ds-field">
          <span class="ds-field-label">Sunucuya Ekle</span>
          {#if adminSpaces.length === 0}
            <p class="ds-hint">Bot ekleyebileceğin bir sunucu yok — sahip veya yönetici olman gerekir.</p>
          {:else}
            <div class="ds-field-row">
              <select class="veil-input ds-select" bind:value={inviteSpaceId} aria-label="Sunucu seç">
                <option value="">Sunucu seç…</option>
                {#each adminSpaces as space (space.id)}
                  <option value={space.id}>{space.name}{space.isOwner ? ' (sahip)' : ''}</option>
                {/each}
              </select>
              <button
                type="button"
                class="btn btn-primary btn-sm"
                onclick={() => void inviteSelectedBot()}
                disabled={!inviteSpaceId || inviteBusy}
              >{inviteBusy ? 'Ekleniyor…' : 'Seçili Sunucuya Ekle'}</button>
              <button type="button" class="btn btn-secondary btn-sm" onclick={() => void copyId(selected.id)}>
                Bot ID / Davet Kodu Kopyala
              </button>
            </div>

            <div class="ds-perm-grid">
              {#each BOT_PERMISSIONS as permission (permission.key)}
                <label class="ds-perm">
                  <input
                    type="checkbox"
                    checked={(inviteMask & permission.bit) !== 0}
                    onchange={() => (inviteMask = toggleBit(inviteMask, permission.bit))}
                  />
                  <span>{permission.label}</span>
                  <span class="ds-perm-bit">{permission.bit}</span>
                </label>
              {/each}
            </div>
            <div class="ds-mask-total">
              <span>Bitmask toplamı</span>
              <code class="ds-code">{inviteTotal}</code>
            </div>
          {/if}
        </div>

        <div class="ds-danger-row">
          <div>
            <div class="ds-field-label">Botu Sil</div>
            <p class="ds-hint">Bot, tokenları, komutları ve sunucu kurulumları kalıcı olarak silinir.</p>
          </div>
          <button type="button" class="btn btn-danger btn-sm" onclick={() => void removeSelectedBot()} disabled={busy}>
            <Icon name="trash" size={13} />
            <span>Botu Sil</span>
          </button>
        </div>
      </div>
    {/if}
  {/if}
</div>

{#if createOpen}
  <div
    class="ds-overlay"
    role="presentation"
    onclick={(e) => {
      if (e.target === e.currentTarget) closeCreate();
    }}
  >
    <div class="ds-modal" role="dialog" aria-modal="true" aria-label="Yeni bot oluştur">
      <div class="ds-modal-head">
        <span>Yeni Bot Oluştur</span>
        <button type="button" class="btn-icon" aria-label="Kapat" onclick={closeCreate}>
          <Icon name="x" size={14} />
        </button>
      </div>

      <label class="ds-label" for="ds-bot-name">Bot Adı</label>
      <input
        id="ds-bot-name"
        class="veil-input"
        bind:value={nameDraft}
        maxlength={32}
        placeholder="Örn. GuardBot"
        autocomplete="off"
      />

      <label class="ds-label" for="ds-bot-desc">Açıklama</label>
      <textarea
        id="ds-bot-desc"
        class="veil-input ds-textarea"
        bind:value={descDraft}
        maxlength={512}
        rows={3}
        placeholder="Bot ne yapıyor? (isteğe bağlı)"
      ></textarea>

      <label class="ds-label" for="ds-bot-avatar">Avatar (isteğe bağlı)</label>
      <div class="ds-avatar-row">
        <Avatar name={nameDraft || 'Bot'} size="md" src={avatarPreview} />
        <label class="btn btn-secondary btn-sm ds-file-btn">
          <Icon name="upload" size={13} />
          <span>Dosya Seç</span>
          <input id="ds-bot-avatar" type="file" accept="image/*" onchange={onAvatarFile} />
        </label>
        <button type="button" class="btn btn-secondary btn-sm" data-gif-toggle onclick={() => (gifOpen = !gifOpen)}>
          <Icon name="film" size={13} />
          <span>GIF Seç</span>
        </button>
        {#if gifOpen}
          {#await loadGifPicker() then { default: GifPicker }}
            <GifPicker quality="avatar" onSelect={onGifSelected} onClose={() => (gifOpen = false)} />
          {/await}
        {/if}
      </div>
      <p class="ds-hint">
        Avatar burada yalnızca önizlemedir; bot oluşturulduktan sonra "Bot Profili" bölümünden
        kaydedilir (GIF veya dosya).
      </p>

      {#if createError}
        <p class="ds-error" role="alert">{createError}</p>
      {/if}

      <div class="ds-modal-actions">
        <button type="button" class="btn btn-ghost btn-sm" onclick={closeCreate} disabled={creating}>Vazgeç</button>
        <button
          type="button"
          class="ds-create-btn"
          onclick={() => void submitCreate()}
          disabled={creating || nameDraft.trim().length < 2}
        >{creating ? 'Oluşturuluyor…' : 'Oluştur'}</button>
      </div>
    </div>
  </div>
{/if}

<style>
  .ds-pane {
    display: flex;
    flex-direction: column;
    gap: var(--space-4);
    padding-bottom: var(--space-4);
  }

  /* ── Master toggle ─────────────────────────────────────────────────── */
  .ds-master {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-4);
    padding: var(--space-4) var(--space-5);
    background: var(--veil-bg-elevated);
    border: 1px solid var(--veil-border-subtle);
    border-radius: var(--radius-xl);
    transition: border-color var(--t-fast), background var(--t-fast);
  }
  .ds-master.enabled {
    border-color: #10b981;
    background: color-mix(in srgb, #10b981 5%, var(--veil-bg-elevated));
  }
  .ds-master-left {
    display: flex;
    align-items: center;
    gap: var(--space-3);
    min-width: 0;
  }
  .ds-master-icon {
    width: 36px;
    height: 36px;
    display: flex;
    align-items: center;
    justify-content: center;
    border-radius: var(--radius-lg);
    background: var(--veil-bg-surface);
    color: var(--veil-text-muted);
    flex-shrink: 0;
  }
  .ds-master-icon.enabled {
    background: color-mix(in srgb, #10b981 15%, transparent);
    color: #10b981;
  }
  .ds-master-title {
    font-size: var(--text-sm);
    font-weight: 700;
    color: var(--veil-text-primary);
  }
  .ds-master-sub {
    font-size: 11.5px;
    color: var(--veil-text-muted);
    line-height: 1.45;
  }

  /* ── Sections ──────────────────────────────────────────────────────── */
  .ds-section {
    display: flex;
    flex-direction: column;
    gap: var(--space-3);
  }
  .ds-section-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-3);
  }
  .ds-section-title {
    font-size: 11px;
    font-weight: 700;
    text-transform: uppercase;
    letter-spacing: 0.08em;
    color: var(--veil-text-muted);
  }

  .ds-create-btn {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    padding: 7px 14px;
    background: #10b981;
    color: #0e1116;
    font-weight: 600;
    font-size: var(--text-sm);
    font-family: var(--font-sans);
    border: none;
    border-radius: var(--radius-lg);
    cursor: pointer;
    transition: opacity var(--t-fast), transform var(--t-fast);
  }
  .ds-create-btn:hover:not(:disabled) {
    opacity: 0.92;
  }
  .ds-create-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .ds-status {
    display: flex;
    align-items: center;
    gap: 8px;
    font-size: 12.5px;
    color: var(--veil-text-muted);
  }
  .ds-hint {
    margin: 0;
    font-size: 11.5px;
    color: var(--veil-text-muted);
    line-height: 1.5;
  }
  .ds-error {
    margin: 0;
    font-size: 12px;
    color: var(--veil-danger, #f87171);
  }

  /* ── Bot cards ─────────────────────────────────────────────────────── */
  .ds-bot-grid {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(240px, 1fr));
    gap: var(--space-2);
  }
  .ds-bot-card {
    display: flex;
    align-items: center;
    gap: var(--space-3);
    padding: var(--space-3);
    background: #14181f;
    border: 1px solid #252b36;
    border-radius: 10px;
    cursor: pointer;
    text-align: left;
    transition: border-color var(--t-fast), background var(--t-fast);
  }
  .ds-bot-card:hover {
    border-color: #3a4150;
  }
  .ds-bot-card.selected {
    border-color: #10b981;
    background: color-mix(in srgb, #10b981 7%, #14181f);
  }
  .ds-bot-card-info {
    display: flex;
    flex-direction: column;
    gap: 2px;
    min-width: 0;
  }
  .ds-bot-card-name {
    display: flex;
    align-items: center;
    gap: 6px;
    font-size: 13.5px;
    font-weight: 600;
    color: var(--veil-text-primary);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .ds-bot-card-meta {
    font-size: 11px;
    color: var(--veil-text-muted);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .ds-bot-badge {
    background: rgba(16, 185, 129, 0.15);
    color: #10b981;
    font-size: 9.5px;
    font-weight: 700;
    padding: 1px 5px;
    border-radius: 4px;
    letter-spacing: 0.04em;
    flex-shrink: 0;
  }

  /* ── Detail ────────────────────────────────────────────────────────── */
  .ds-detail {
    padding: var(--space-4);
    background: #14181f;
    border: 1px solid #1e2430;
    border-radius: 12px;
  }
  .ds-detail-head {
    display: flex;
    align-items: center;
    gap: var(--space-3);
    padding-bottom: var(--space-3);
    border-bottom: 1px solid #252b36;
  }
  .ds-detail-title {
    min-width: 0;
  }
  .ds-detail-name {
    display: flex;
    align-items: center;
    gap: 6px;
    font-size: 15px;
    font-weight: 700;
    color: var(--veil-text-primary);
  }
  .ds-detail-title p {
    margin: 2px 0 0;
    font-size: 12px;
    color: var(--veil-text-muted);
  }

  /* Full-bleed banner at the top of the detail card. */
  .ds-detail-banner {
    height: 96px;
    margin: calc(-1 * var(--space-4)) calc(-1 * var(--space-4)) var(--space-3);
    overflow: hidden;
    border-radius: 12px 12px 0 0;
    border-bottom: 1px solid #252b36;
  }
  .ds-detail-banner :global(.veil-banner-wrapper) {
    min-height: 0;
    height: 100%;
  }

  /* ── Bot profile editor ────────────────────────────────────────────── */
  .ds-profile {
    position: relative; /* GIF picker popover anchors here */
  }
  .ds-profile-media {
    display: flex;
    flex-wrap: wrap;
    align-items: flex-start;
    gap: var(--space-3);
  }
  .ds-profile-avatar-block,
  .ds-profile-banner-block {
    display: flex;
    flex-direction: column;
    gap: 6px;
    min-width: 0;
  }
  .ds-profile-avatar-block {
    flex: 0 0 auto;
  }
  .ds-profile-banner-block {
    flex: 1 1 220px;
    max-width: 360px;
  }
  .ds-profile-avatar {
    width: 64px;
    height: 64px;
    border-radius: 50%;
    overflow: hidden;
    background: #14181f;
    border: 1px solid #252b36;
  }
  .ds-profile-avatar :global(.veil-avatar) {
    width: 64px;
    height: 64px;
    font-size: 20px;
    border-radius: 50%;
  }
  .ds-profile-banner {
    position: relative;
    width: 100%;
    aspect-ratio: 16 / 6;
    min-height: 96px;
    border-radius: 10px;
    overflow: hidden;
    background: #14181f;
    border: 1px solid #252b36;
    color: var(--veil-text-disabled);
    font-size: 11.5px;
    letter-spacing: 0.04em;
  }
  .ds-profile-banner.empty {
    display: flex;
    align-items: center;
    justify-content: center;
  }
  .ds-profile-banner :global(.veil-banner-wrapper) {
    min-height: 0;
    height: 100%;
  }
  .ds-profile-actions {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 6px;
  }
  .ds-profile-status {
    font-size: 10.5px;
    font-weight: 600;
    letter-spacing: 0.04em;
    color: var(--veil-text-disabled);
  }
  .ds-profile-status.dirty {
    color: #fbbf24;
  }
  .ds-profile-count {
    font-family: var(--font-mono);
    font-size: 10.5px;
    color: var(--veil-text-disabled);
  }
  .ds-profile-save {
    display: flex;
    justify-content: flex-end;
    padding-top: 2px;
  }

  .ds-field {
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
    padding-top: var(--space-3);
  }
  .ds-field-label {
    font-size: 11px;
    font-weight: 700;
    text-transform: uppercase;
    letter-spacing: 0.06em;
    color: var(--veil-text-muted);
  }
  .ds-field-row {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    flex-wrap: wrap;
  }
  .ds-field-row-between {
    justify-content: space-between;
  }
  .ds-code {
    flex: 1;
    min-width: 180px;
    padding: 7px 10px;
    background: #0b0d11;
    border: 1px solid #1e2430;
    border-radius: 8px;
    font-family: var(--font-mono);
    font-size: 11.5px;
    color: #d1d5db;
    word-break: break-all;
  }
  .ds-token {
    letter-spacing: 0.08em;
  }
  .ds-token-box {
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
    padding: var(--space-3);
    background: #0b0d11;
    border: 1px solid #10b981;
    border-radius: 10px;
  }
  .ds-token-warn {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    font-size: 11.5px;
    font-weight: 600;
    color: #10b981;
  }
  .ds-env {
    margin: 0;
    padding: var(--space-3);
    background: #0b0d11;
    border: 1px solid #1e2430;
    border-radius: 8px;
    font-family: var(--font-mono);
    font-size: 11.5px;
    line-height: 1.7;
    color: #a7f3d0;
    overflow-x: auto;
    white-space: pre;
  }
  .ds-select {
    flex: 1;
    min-width: 180px;
    max-width: 320px;
  }

  .ds-perm-grid {
    display: grid;
    grid-template-columns: repeat(2, minmax(0, 1fr));
    gap: 6px 12px;
    padding-top: var(--space-2);
  }
  .ds-perm {
    display: flex;
    align-items: center;
    gap: 8px;
    font-size: 12.5px;
    color: var(--veil-text-secondary);
    cursor: pointer;
  }
  .ds-perm input {
    accent-color: #10b981;
  }
  .ds-perm-bit {
    margin-left: auto;
    font-family: var(--font-mono);
    font-size: 10.5px;
    color: var(--veil-text-disabled);
  }
  .ds-mask-total {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding-top: var(--space-2);
    font-size: 12px;
    color: var(--veil-text-muted);
  }
  .ds-mask-total .ds-code {
    flex: 0 0 auto;
    min-width: 60px;
    text-align: right;
  }

  .ds-danger-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-3);
    margin-top: var(--space-4);
    padding-top: var(--space-3);
    border-top: 1px solid #252b36;
  }

  /* ── Create modal ──────────────────────────────────────────────────── */
  .ds-overlay {
    position: fixed;
    inset: 0;
    z-index: var(--z-toast);
    display: flex;
    align-items: center;
    justify-content: center;
    padding: var(--space-4);
    background: rgba(5, 7, 10, 0.72);
    backdrop-filter: blur(6px);
  }
  .ds-modal {
    width: min(460px, 100%);
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
    padding: var(--space-4);
    background: #14181f;
    border: 1px solid #252b36;
    border-radius: 14px;
    box-shadow: 0 24px 60px rgba(0, 0, 0, 0.55);
  }
  .ds-modal-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    font-size: var(--text-base);
    font-weight: 700;
    color: var(--veil-text-primary);
    margin-bottom: var(--space-2);
  }
  .ds-label {
    margin-top: var(--space-2);
    font-size: 11px;
    font-weight: 700;
    text-transform: uppercase;
    letter-spacing: 0.06em;
    color: var(--veil-text-muted);
  }
  .ds-textarea {
    resize: vertical;
    min-height: 64px;
    font-family: var(--font-sans);
  }
  .ds-avatar-row {
    position: relative;
    display: flex;
    align-items: center;
    gap: var(--space-2);
    flex-wrap: wrap;
  }
  .ds-file-btn {
    position: relative;
    overflow: hidden;
  }
  .ds-file-btn input {
    position: absolute;
    inset: 0;
    opacity: 0;
    cursor: pointer;
  }
  .ds-file-btn:has(input:disabled) {
    opacity: 0.5;
    pointer-events: none;
  }
  .ds-modal-actions {
    display: flex;
    justify-content: flex-end;
    gap: var(--space-2);
    margin-top: var(--space-3);
  }
</style>
