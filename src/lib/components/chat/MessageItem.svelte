<script lang="ts" module>
  import type { LinkPreviewResult } from '$lib/api/tauri';
  import type { MediaCard } from '$lib/api/cards';

  const timeFormatter = new Intl.DateTimeFormat('tr-TR', {
    hour: '2-digit',
    minute: '2-digit',
  });

  function formatHeaderTimestamp(date: Date): string {
    const time = timeFormatter.format(date);
    const now = new Date();
    const todayStart = new Date(now.getFullYear(), now.getMonth(), now.getDate()).getTime();
    const msgDayStart = new Date(date.getFullYear(), date.getMonth(), date.getDate()).getTime();
    const diffDays = Math.round((todayStart - msgDayStart) / 86_400_000);
    if (diffDays === 0) return `Bugün ${time}`;
    if (diffDays === 1) return `Dün ${time}`;
    const dd = String(date.getDate()).padStart(2, '0');
    const mm = String(date.getMonth() + 1).padStart(2, '0');
    const yyyy = date.getFullYear();
    return `${dd}.${mm}.${yyyy} ${time}`;
  }

  const linkPreviewCache = new Map<string, LinkPreviewResult | null>();
  const MAX_LINK_PREVIEW_CACHE = 120;

  function cacheLinkPreview(url: string, value: LinkPreviewResult | null) {
    if (linkPreviewCache.size >= MAX_LINK_PREVIEW_CACHE) {
      const firstKey = linkPreviewCache.keys().next().value;
      if (firstKey !== undefined) linkPreviewCache.delete(firstKey);
    }
    linkPreviewCache.set(url, value);
  }

  // ── Zengin medya kartı (Steam / AniList) ──────────────────────────────────
  const MEDIA_CARD_URL_PATTERN =
    /^https?:\/\/(?:store\.steampowered\.com\/(?:agecheck\/)?app\/\d+|anilist\.co\/(?:anime|manga)\/\d+)(?:[/?#]|$)/i;
  const mediaCardCache = new Map<string, MediaCard | null>();
  const MAX_MEDIA_CARD_CACHE = 80;

  function isMediaCardUrl(url: string): boolean {
    return MEDIA_CARD_URL_PATTERN.test(url);
  }

  function cacheMediaCard(url: string, card: MediaCard | null) {
    if (mediaCardCache.size >= MAX_MEDIA_CARD_CACHE) {
      const firstKey = mediaCardCache.keys().next().value;
      if (firstKey !== undefined) mediaCardCache.delete(firstKey);
    }
    mediaCardCache.set(url, card);
  }

  /** Mesaj başına çeviri sonucu — bileşen yeniden bağlansa da korunur. */
  const translationCache = new Map<string, string>();

  // ── GIF algılama ──────────────────────────────────────────────────────────
  const URL_PATTERN = /https?:\/\/[^\s<>"'()]+/gi;
  const MARKDOWN_IMAGE_PATTERN = /!\[([^\]]*)\]\((https?:\/\/[^)\s]+)\)/;

  function isGifUrl(url: string): boolean {
    return isGifOrDirectMediaUrl(url);
  }

  /** giphy.com/gifs/<slug>-<id> sayfa bağlantısı ise doğrudan medya URL'ine çevirir. */
  function gifImageUrl(url: string): string {
    const page = url.match(/^https?:\/\/(?:www\.)?giphy\.com\/gifs\/(?:[^/?#]+\/)?([^/?#]+)/i);
    if (page) {
      const id = page[1].split('-').pop() ?? '';
      if (/^[a-z0-9]+$/i.test(id)) return `https://i.giphy.com/${id}.gif`;
    }
    return url;
  }

  function trimRest(value: string): string {
    const rest = value.trim();
    return /^[.,;:!?]+$/.test(rest) ? '' : rest;
  }

  interface GifMessage {
    url: string;
    imgUrl: string;
    alt: string;
    rest: string;
  }

  function extractGifMessage(content: string): GifMessage | null {
    if (!content) return null;

    const markdown = content.match(MARKDOWN_IMAGE_PATTERN);
    if (markdown && isGifUrl(markdown[2])) {
      return {
        url: markdown[2],
        imgUrl: gifImageUrl(markdown[2]),
        alt: markdown[1]?.trim() || 'GIF',
        rest: trimRest(content.replace(markdown[0], '')),
      };
    }

    for (const match of content.matchAll(URL_PATTERN)) {
      const url = match[0].replace(/[.,;:!?]+$/, '');
      if (isGifUrl(url)) {
        return {
          url,
          imgUrl: gifImageUrl(url),
          alt: 'GIF',
          rest: trimRest(content.replace(url, '')),
        };
      }
    }

    return null;
  }

  // ── ldchat://invite davet bağlantıları ──────────────────────────────────
  const INVITE_LINK_PATTERN = /(?:ldchat:\/\/invite\/|https?:\/\/(?:www\.)?ttmadethat\.shop\/invite\/)([A-Za-z0-9_-]+)\/?/gi;
  const MAX_INVITE_CARDS = 3;

  interface InviteLinkHit {
    code: string;
    start: number;
    end: number;
  }

  /**
   * Metindeki davet bağlantılarını bulur. Kod blokları ve satır içi kod
   * aynı uzunlukta maskelendiği için içlerindeki bağlantılar yok sayılır.
   */
  function findInviteLinks(content: string): InviteLinkHit[] {
    if (!content || (!content.toLowerCase().includes('ldchat://invite') && !content.toLowerCase().includes('ttmadethat.shop/invite'))) return [];
    const masked = content.replace(/```[\s\S]*?```|`[^`\n]+`/g, (m) => '\u0000'.repeat(m.length));
    const hits: InviteLinkHit[] = [];
    for (const match of masked.matchAll(INVITE_LINK_PATTERN)) {
      const code = match[1];
      if (!code) continue;
      hits.push({ code, start: match.index, end: match.index + match[0].length });
    }
    return hits;
  }

  /** Tekrarsız davet kodları (en fazla 3 kart). */
  function inviteCodesFrom(content: string): string[] {
    const codes: string[] = [];
    for (const hit of findInviteLinks(content)) {
      if (!codes.includes(hit.code)) codes.push(hit.code);
      if (codes.length >= MAX_INVITE_CARDS) break;
    }
    return codes;
  }

  /** Ham bağlantıyı metinden çıkarır — yerine kart çizilir. */
  function stripInviteLinks(content: string): string {
    const hits = findInviteLinks(content);
    if (hits.length === 0) return content;
    let out = content;
    for (let i = hits.length - 1; i >= 0; i--) {
      out = out.slice(0, hits[i].start) + out.slice(hits[i].end);
    }
    return out.trim();
  }
</script>

<script lang="ts">
  import { messageStore } from '$lib/stores/messages';
  import { toastStore } from '$lib/stores/notifications';
  import { uiStore } from '$lib/stores/ui';
  import { spaceStore } from '$lib/stores/spaces';
  import { authStore } from '$lib/stores/auth';
  import { friendsStore } from '$lib/stores/friends';
  import { getCachedMembers, memberCacheVersion } from '$lib/stores/memberListCache';
  import ActivityBadges from '../ui/ActivityBadges.svelte';
  import { fileApi, messageApi, friendApi, dmApi, privacyToolsApi, type FriendInfo, type MemberInfo } from '$lib/api/tauri';
  import { fetchMediaCard, translateText } from '$lib/api/cards';
  import { permissionsStore } from '$lib/stores/permissions';
  import { linkGuardStore } from '$lib/stores/linkGuard';
  import { privacySettingsStore } from '$lib/stores/privacySettings';
  import { save } from '@tauri-apps/plugin-dialog';
  import { tick, onMount } from 'svelte';
  import Icon from '../ui/Icon.svelte';
  import Markdown from '../ui/Markdown.svelte';
  import MessageEmbeds from './embeds/MessageEmbeds.svelte';
  import Avatar from '../ui/Avatar.svelte';
  import MediaAttachment from './MediaAttachment.svelte';
  import InviteCard from './InviteCard.svelte';
  import ContextMenu, { type ContextMenuItem } from '../ui/ContextMenu.svelte';
  import { COMMON_EMOJI, isEmoji } from '$lib/utils/emoji';
  import { handleEscape } from '$lib/utils/accessibility';
  import { copyText } from '$lib/utils/clipboard';
  import { sanitizeHexColor } from '$lib/utils/css-sanitizer';
  import { isMentionForMe } from '$lib/utils/mentions';
  import { memberApi } from '$lib/api/tauri';
  import { isDevMode } from '$lib/utils/devMode';
  import type { Message } from '$lib/stores/messages';
  import { detectDomains } from '$lib/utils/domainDetector';
  import { isGifOrDirectMediaUrl } from '$lib/utils/mediaUrl';
  import {
    ensureGifFavoritesLoaded,
    gifFavorites,
    toggleGifFavorite,
  } from '$lib/stores/gifFavorites';
  import { asActionRows, asEmbed, clickInteraction } from '$lib/bots/api';

  interface Attachment {
    fileId: string;
    r2Key: string;
    sizeBytes: number;
    contentKeyCiphertext?: string | null;
    mimeTypeHint?: string | null;
    fileName?: string | null;
  }

  let {
    message,
    grouped = false,
    isOwn = false,
    groupStart = false,
    repliedMsg = undefined,
    authorFriend = undefined,
    authorMember = undefined,
  } = $props<{
    message: Message;
    grouped?: boolean;
    isOwn?: boolean;
    groupStart?: boolean;
    repliedMsg?: Message | null;
    authorFriend?: FriendInfo | null;
    authorMember?: MemberInfo | null;
  }>();

  const auth = $derived($authStore);

  // Mention highlighting: evaluate the SENDER's permission in this space,
  // and check local user's real online presence for @here.
  const mentionedMe = $derived(
    isMentionForMe(message.content ?? '', {
      username: auth.identity?.username,
      online: $uiStore.presence === 'online',
      canMentionEveryone: permissionsStore.canUserInSpace(
        $uiStore.activeSpaceId,
        message.senderId === 'self' ? auth.identity?.id : message.senderId,
        'mention_everyone',
      ),
    })
  );

  const canDeleteAnyMessage = $derived(
    isOwn ||
    $permissionsStore.isOwner ||
    $permissionsStore.isAdmin ||
    $permissionsStore.has('manage_messages')
  );

  const resolvedAuthor = $derived.by(() => {
    if (isOwn || message.senderId === 'self' || message.senderId === auth.identity?.id) {
      return {
        name: auth.identity?.displayName || auth.identity?.username || 'Sen',
        username: auth.identity?.username || '',
        avatarHash: auth.identity?.avatarHash ?? null,
        roleColor: message.senderRoleColor ?? null,
      };
    }

    const rawName = message.senderName?.trim();
    const isCryptoKey = rawName && (/^[a-f0-9]{32,}$/i.test(rawName) || /^[0-9a-f]{8}-[0-9a-f]{4}-/i.test(rawName));

    if (rawName && rawName !== 'self' && !isCryptoKey) {
      return {
        name: rawName,
        username: rawName,
        avatarHash: message.senderAvatarHash ?? null,
        roleColor: message.senderRoleColor ?? null,
      };
    }

    return {
      name: 'Kullanıcı',
      username: '',
      avatarHash: message.senderAvatarHash ?? null,
      roleColor: message.senderRoleColor ?? null,
    };
  });

  let menuOpen = $state(false);
  let menuX = $state(0);
  let menuY = $state(0);
  let menuItems = $state<ContextMenuItem[]>([]);
  let reactOpen = $state(false);
  let reactPos = $state({ top: 0, left: 0 });

  function toggleReactionPicker(event: MouseEvent): void {
    event.stopPropagation();
    const r = (event.currentTarget as HTMLElement).getBoundingClientRect();
    const width = 252;
    const left = Math.max(8, Math.min(r.right - width, window.innerWidth - width - 8));
    const top = r.top > 60 ? r.top - 46 : r.bottom + 6;
    reactPos = { top: Math.max(8, top), left };
    reactOpen = !reactOpen;
  }

  $effect(() => {
    if (!reactOpen) return;
    const close = () => { reactOpen = false; };
    const onDown = (e: MouseEvent) => {
      const target = e.target as HTMLElement | null;
      if (target?.closest('.veil-react-pop')) return;
      reactOpen = false;
    };
    const cleanupEsc = handleEscape(close);
    window.addEventListener('mousedown', onDown, true);
    window.addEventListener('scroll', close, true);
    window.addEventListener('resize', close);
    return () => {
      cleanupEsc();
      window.removeEventListener('mousedown', onDown, true);
      window.removeEventListener('scroll', close, true);
      window.removeEventListener('resize', close);
    };
  });

  // ── Çeviri durumu (bu mesaja özel) ─────────────────────────────────────
  let translated = $state<string | null>(null);
  let translating = $state(false);

  // ── Inline düzenleme durumu (Discord tarzı) ────────────────────────────
  let editing = $state(false);
  let editDraft = $state('');
  let editTextarea = $state<HTMLTextAreaElement | null>(null);

  const createdDate = $derived(new Date(message.createdAt * 1000));
  const formattedTime = $derived(timeFormatter.format(createdDate));
  const headerTimestamp = $derived(formatHeaderTimestamp(createdDate));
  const isoTime = $derived(createdDate.toISOString());

  function formatBytes(bytes: number): string {
    if (bytes < 1024) return `${bytes} B`;
    if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
    return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  }

  async function handleDelete() {
    const ok = await uiStore.confirm('Bu mesajı silmek istediğine emin misin?', {
      title: 'Mesajı Sil',
      confirmLabel: 'Sil',
      danger: true,
    });
    if (!ok) return;
    await messageStore.deleteMessage(message.channelId, message.id);
  }

  /** "Gönderilemedi • Tekrar dene" — resend the same content/attachments. */
  async function retryFailed() {
    if (!isOwn) return;
    try {
      await messageStore.retrySend(message.channelId, message);
    } catch {
      toastStore.error('Mesaj gönderilemedi. Tekrar deneyin.');
    }
  }

  async function handleCopy() {
    if (message.content) {
      await copyText(message.content);
      toastStore.success('Kopyalandı');
    }
  }

  /** Türkçeye çevir — sonuç yalnızca bu mesajın altında gösterilir. */
  async function translateMessage() {
    if (translating) return;
    const text = (message.content ?? '').trim();
    if (!text) return;
    const cached = translationCache.get(message.id);
    if (cached) {
      translated = cached;
      return;
    }
    translating = true;
    try {
      const result = await translateText(text, 'tr');
      translationCache.set(message.id, result.translatedText);
      translated = result.translatedText;
    } catch {
      toastStore.error('Çeviri alınamadı.');
    } finally {
      translating = false;
    }
  }

  async function copyMessageLink() {
    await copyText(`https://ttmadethat.shop/message/${message.channelId}/${message.id}`);
    toastStore.success('Mesaj bağlantısı kopyalandı.');
  }

  const repliedMessage = $derived.by(() => {
    if (!message.replyToId) return null;
    if (repliedMsg !== undefined) return repliedMsg;
    return ($messageStore.byChannel[message.channelId] ?? []).find((m) => m.id === message.replyToId) ?? null;
  });
  const replyAuthor = $derived(repliedMessage ? (repliedMessage.isOwn ? 'Sen' : repliedMessage.senderName || 'Kullanıcı') : '');
  const replyPreview = $derived.by(() => {
    if (!repliedMessage) return 'bir mesaja';
    if (repliedMessage.deletedAt) return 'Orijinal mesaj silindi';
    const text = (repliedMessage.content ?? '').trim();
    if (repliedMessage.messageType === 'gif') return 'GIF';
    const attachments = (repliedMessage.attachments ?? []) as Array<{ name?: string; mimeType?: string; mimeTypeHint?: string }>;
    if (attachments.some((a) => (a.mimeType ?? a.mimeTypeHint ?? '').startsWith('image/'))) return text ? `📷 Fotoğraf · ${text}` : '📷 Fotoğraf';
    if (attachments[0]?.name) return `📎 ${attachments[0].name}${text ? ` · ${text}` : ''}`;
    return text || 'Mesaj';
  });
  function scrollToReplied() {
    if (!message.replyToId) return;
    if (typeof window !== 'undefined') {
      window.dispatchEvent(
        new CustomEvent('velavox:scroll-to-message', {
          detail: { channelId: message.channelId, messageId: message.replyToId },
        }),
      );
      return;
    }
    const el = document.getElementById(`msg-${message.replyToId}`);
    if (!el) return;
    el.scrollIntoView({ behavior: 'smooth', block: 'center' });
    el.classList.add('veil-message-highlight');
    setTimeout(() => el.classList.remove('veil-message-highlight'), 1400);
  }

  function handleDoubleClick(event: MouseEvent) {
    const target = event.target as HTMLElement | null;
    if (!target) return;
    if (isDeleted || editing || message.messageType === 'system') return;
    if (target.closest('a, button, img, video, audio, input, textarea, .veil-message-avatar, .veil-message-author, .veil-reaction, .veil-reactions, .veil-embed, .message-embeds, .veil-attachment, .veil-gif-card')) return;
    window.getSelection()?.removeAllRanges();
    startReply();
  }

  function startReply() {
    uiStore.setReplyTo({
      channelId: message.channelId,
      messageId: message.id,
      author: resolvedAuthor.name,
      content: (message.content ?? '').slice(0, 60),
    });
  }

  async function beginEdit() {
    // message.content null ise boş string ile başlat
    editDraft = message.content ?? '';
    editing = true;
    await tick();
    editTextarea?.focus();
    if (editDraft) {
      editTextarea?.select();
    } else {
      const len = editTextarea?.value.length ?? 0;
      editTextarea?.setSelectionRange(len, len);
    }
  }

  async function saveEdit() {
    const next = editDraft.trim();
    const originalContent = (message.content ?? '').trim();
    const hasAttachments = Array.isArray(message.attachments) && message.attachments.length > 0;

    // Hiçbir değişiklik yoksa iptal et
    if (next === originalContent) {
      cancelEdit();
      return;
    }
    // Ek yoksa boş içerik kaydedilemez; ek varsa başlık/altyazı boşaltılabilir.
    if (!next && !hasAttachments) {
      cancelEdit();
      return;
    }
    try {
      const edited = await messageApi.edit(message.id, next);
      toastStore.success('Mesaj düzenlendi.');
      messageStore.patchMessage(message.channelId, message.id, {
        content: edited?.content !== undefined ? edited.content : next,
        editedAt: edited?.editedAt ?? Math.floor(Date.now() / 1000),
      });
      editing = false;
    } catch {
      toastStore.error('Mesaj düzenlenemedi.');
    }
  }

  function cancelEdit() {
    editing = false;
    editDraft = '';
  }

  async function togglePin() {
    try {
      if (message.pinned) {
        await messageApi.unpin(message.id);
        toastStore.success('Sabitleme kaldırıldı.');
      } else {
        await messageApi.pin(message.id);
        toastStore.success('Mesaj sabitlendi.');
      }
      messageStore.patchMessage(message.channelId, message.id, { pinned: !message.pinned });
    } catch {
      toastStore.error('İşlem başarısız.');
    }
  }

  const pendingReactions = new Set<string>();

  async function addReaction(emoji: string) {
    reactOpen = false;
    if (!isEmoji(emoji) && !COMMON_EMOJI.includes(emoji)) {
      const custom = await uiStore.promptInput('Tepki emojisi:', {
        title: 'Tepki Ekle',
        confirmLabel: 'Ekle',
        defaultValue: '👍',
      });
      if (!custom) return;
      emoji = custom.trim();
    }
    if (!emoji || pendingReactions.has(emoji)) return;
    pendingReactions.add(emoji);
    try {
      await messageApi.addReaction(message.id, emoji);
      messageStore.patchReaction(message.channelId, message.id, emoji, true);
    } catch {
      toastStore.error('Tepki eklenemedi.');
    } finally {
      pendingReactions.delete(emoji);
    }
  }

  async function removeReaction(emoji: string) {
    if (!emoji || pendingReactions.has(emoji)) return;
    pendingReactions.add(emoji);
    try {
      await messageApi.removeReaction(message.id, emoji);
      messageStore.patchReaction(message.channelId, message.id, emoji, false);
    } catch {
      toastStore.error('Tepki kaldırılamadı.');
    } finally {
      pendingReactions.delete(emoji);
    }
  }

  function openMenu(e: MouseEvent) {
    e.preventDefault();
    e.stopPropagation();
    const perms = $permissionsStore;
    const canPin = perms.isOwner || perms.has('pin_messages') || perms.has('manage_messages');
    const canDelete = canDeleteAnyMessage || perms.isOwner || perms.isAdmin || perms.has('manage_messages');
    const canReact = perms.isOwner || perms.has('add_reactions');
    const canSend = perms.isOwner || perms.has('send_messages');

    const items: ContextMenuItem[] = [
      { label: 'Kopyala', icon: 'copy', onClick: handleCopy },
      { label: 'Mesaj bağlantısı', icon: 'link', onClick: copyMessageLink },
    ];

    if (!isDeleted && !gifMessage && (message.content ?? '').trim()) {
      items.push({
        label: translating ? 'Çevriliyor…' : 'Türkçeye Çevir',
        icon: 'globe',
        disabled: translating,
        onClick: () => void translateMessage(),
      });
    }

    if (canSend) {
      items.push({ label: '', separator: true });
      items.push({ label: 'Yanıtla', icon: 'arrow-left', onClick: startReply });
    }

    if (canReact) {
      const cx = e.clientX;
      const cy = e.clientY;
      items.push({
        label: 'Tepki ekle',
        icon: 'smile',
        onClick: () => {
          reactPos = {
            left: Math.max(8, Math.min(cx, window.innerWidth - 260)),
            top: Math.max(8, Math.min(cy, window.innerHeight - 60)),
          };
          reactOpen = true;
        },
      });
    }

    if (canPin) {
      items.push({ label: message.pinned ? 'Sabitlemeyi kaldır' : 'Sabitle', icon: 'pin', onClick: togglePin });
    }

    if (isOwn || canDelete) {
      items.push({ label: '', separator: true });
      if (isOwn) {
        items.push({ label: 'Düzenle', icon: 'edit', onClick: beginEdit });
      }
      if (canDelete) {
        items.push({ label: 'Sil', icon: 'trash', danger: true, onClick: handleDelete });
      }
    }
    menuItems = items;
    menuX = e.clientX;
    menuY = e.clientY;
    menuOpen = true;
  }

  async function openMentionProfile(name: string): Promise<void> {
    const lower = name.toLowerCase();
    if (lower === 'everyone' || lower === 'here') return;
    const spaceId = $uiStore.activeSpaceId;
    try {
      if (spaceId) {
        const members = await memberApi.list(spaceId);
        const member = members.find((m) => m.username.toLowerCase() === lower);
        if (!member) {
          toastStore.info(`@${name} bu sunucuda bulunamadı.`);
          return;
        }
        uiStore.openModal('user-profile', {
          userId: member.userId,
          username: member.username,
          displayName: member.displayName,
          avatarHash: member.avatarHash,
          onlineStatus: member.onlineStatus,
          isBot: member.isBot,
        });
        return;
      }
      const self = auth.identity;
      if (self && self.username?.toLowerCase() === lower) {
        uiStore.openModal('user-profile', {
          userId: self.id,
          username: self.username,
          displayName: self.displayName,
          avatarHash: self.avatarHash ?? null,
          onlineStatus: $uiStore.presence,
        });
        return;
      }
      const dmMembers = await dmApi.members(message.channelId).catch(() => []);
      const found = dmMembers.find((m) => m.username?.toLowerCase() === lower);
      if (found) {
        uiStore.openModal('user-profile', {
          userId: found.userId,
          username: found.username,
          displayName: found.displayName,
          avatarHash: found.avatarHash ?? null,
          onlineStatus: found.onlineStatus ?? 'offline',
        });
      } else {
        toastStore.info(`@${name} bu sohbette bulunamadı.`);
      }
    } catch {
      toastStore.error('Profil açılamadı.');
    }
  }

  function openUserProfile(e?: MouseEvent | KeyboardEvent) {
    e?.preventDefault();
    e?.stopPropagation();
    uiStore.openModal('user-profile', {
      userId: isOwn ? (auth.identity?.id ?? message.senderId) : message.senderId,
      username: resolvedAuthor.username || resolvedAuthor.name,
      displayName: resolvedAuthor.name,
      avatarHash: resolvedAuthor.avatarHash,
      onlineStatus: 'offline',
      isBot: isBotAuthor,
    });
  }

  function openUserMenu(e: MouseEvent) {
    e.preventDefault();
    e.stopPropagation();
    const items: ContextMenuItem[] = [
      { label: 'Profili gör', icon: 'user', onClick: () => openUserProfile(e) },
      {
        label: 'Profil bağlantısını kopyala',
        icon: 'link',
        onClick: async () => {
          const u = resolvedAuthor.username || resolvedAuthor.name;
          await copyText(`https://ttmadethat.shop/u/${u}`);
          toastStore.success('Profil bağlantısı kopyalandı.');
        },
      },
      { label: 'Etiketi kopyala', icon: 'copy', onClick: async () => { await copyText(`@${resolvedAuthor.name}`); toastStore.success('Etiket kopyalandı.'); } },
    ];
    if (isDevMode()) {
      items.push({
        label: 'Kullanıcı ID Kopyala',
        icon: 'copy',
        onClick: async () => {
          if (await copyText(message.senderId)) toastStore.success('Kullanıcı ID kopyalandı.');
          else toastStore.error('Kopyalanamadı.');
        },
      });
    }
    if (!isOwn && !isBotAuthor) {
      items.push(
        { label: '', separator: true },
        { label: 'DM ile devam et', icon: 'chat', onClick: () => void openDm() },
        { label: 'Engelle', icon: 'x', danger: true, onClick: () => void blockUser() },
      );
    }
    menuItems = items;
    menuX = e.clientX;
    menuY = e.clientY;
    menuOpen = true;
  }

  async function openDm() {
    try {
      const channel = await spaceStore.openDirectMessage(message.senderId);
      uiStore.navigateDm(channel.id);
    } catch {
      toastStore.error('DM kanalı açılamadı.');
    }
  }

  async function blockUser() {
    try {
      await friendApi.block(message.senderId);
      toastStore.success('Kullanıcı engellendi.');
    } catch {
      toastStore.error('Engellenemedi.');
    }
  }

  async function downloadAttachment(att: Attachment) {
    const realName = att.fileName?.trim();
    const path = await save({
      title: 'Dosyayı kaydet',
      defaultPath: realName ? realName : `veilanon-dosya-${att.fileId.slice(0, 8)}.bin`,
      filters: [{ name: 'Tüm dosyalar', extensions: ['*'] }],
    });
    if (!path) return;
    try {
      await fileApi.download({ fileId: att.fileId, destinationPath: path });
      toastStore.success('Dosya indirildi ve çözüldü.');
    } catch {
      toastStore.error('Dosya indirilemedi.');
    }
  }

  const isDeleted = $derived(Boolean(message.deletedAt));
  const displayContent = $derived(isDeleted ? '[Mesaj silindi]' : stripInviteLinks(message.content ?? ''));
  const inviteCodes = $derived(isDeleted ? [] : inviteCodesFrom(message.content ?? ''));

  // ── Bot mesajı: yazar rozeti, embed kartı ve etkileşim butonları ────────
  const isBotAuthor = $derived.by(() => {
    // The edge function sends `author_is_bot`; Rust's MessageInfo uses camelCase.
    const raw = message as Message & { author_is_bot?: boolean; senderIsBot?: boolean };
    return raw.authorIsBot === true || raw.author_is_bot === true || raw.isBot === true || raw.senderIsBot === true;
  });

  const resolvedAuthorBadges = $derived.by(() => {
    void $memberCacheVersion;
    if (isBotAuthor || message.senderId === 'system') {
      return { game: 0, music: 0, gamesCnt: 0, artistsCnt: 0, show: false, isBot: true };
    }
    if (isOwn || message.senderId === 'self' || message.senderId === auth.identity?.id) {
      return {
        game: auth.identity?.totalGameSeconds ?? 0,
        music: auth.identity?.totalMusicSeconds ?? 0,
        gamesCnt: auth.identity?.uniqueGamesCount ?? 0,
        artistsCnt: auth.identity?.uniqueArtistsCount ?? 0,
        show: auth.identity?.showActivityBadges !== false,
        isBot: false,
      };
    }
    const friend = authorFriend !== undefined
      ? (authorFriend ?? undefined)
      : $friendsStore.friends.find((f) => f.userId === message.senderId);
    const spaceId = $uiStore.activeSpaceId;
    const member = authorMember !== undefined
      ? (authorMember ?? undefined)
      : spaceId
        ? getCachedMembers(spaceId)?.find((m) => m.userId === message.senderId)
        : undefined;
    const visible = friend?.showActivityBadges ?? member?.showActivityBadges ?? message.senderShowActivityBadges ?? true;
    const isBot = Boolean(member?.isBot);
    if (!visible || isBot) {
      return { game: 0, music: 0, gamesCnt: 0, artistsCnt: 0, show: false, isBot };
    }
    return {
      game: Math.max(
        message.senderTotalGameSeconds ?? 0,
        friend?.totalGameSeconds ?? 0,
        member?.totalGameSeconds ?? 0,
      ),
      music: Math.max(
        message.senderTotalMusicSeconds ?? 0,
        friend?.totalMusicSeconds ?? 0,
        member?.totalMusicSeconds ?? 0,
      ),
      gamesCnt: Math.max(
        message.senderUniqueGamesCount ?? 0,
        friend?.uniqueGamesCount ?? 0,
        member?.uniqueGamesCount ?? 0,
      ),
      artistsCnt: Math.max(
        message.senderUniqueArtistsCount ?? 0,
        friend?.uniqueArtistsCount ?? 0,
        member?.uniqueArtistsCount ?? 0,
      ),
      show: true,
      isBot: false,
    };
  });
  const botEmbed = $derived(isDeleted ? null : asEmbed(message.embed));
  const botRows = $derived(isDeleted ? [] : asActionRows(message.components));
  let interactionBusy = $state<string | null>(null);

  async function handleComponentClick(customId: string) {
    if (interactionBusy) return;
    interactionBusy = customId;
    try {
      await clickInteraction({
        messageId: message.id,
        channelId: message.channelId,
        customId,
      });
      toastStore.success('Etkileşim gönderildi.');
    } catch {
      toastStore.error('Bot yanıt vermedi');
    } finally {
      setTimeout(() => {
        if (interactionBusy === customId) interactionBusy = null;
      }, 1500);
    }
  }

  // ── GIF mesajı (kart olarak çizilir) ────────────────────────────────────
  const gifMessage = $derived(isDeleted ? null : extractGifMessage(message.content ?? ''));
  const gifFavorite = $derived.by(() => {
    const id = gifMessage?.url ?? '';
    if (!id) return false;
    return $gifFavorites.some((gif) => gif.id === id);
  });

  function toggleGifCardFavorite(e: MouseEvent) {
    e.stopPropagation();
    if (!gifMessage) return;
    toggleGifFavorite({
      id: gifMessage.url,
      title: gifMessage.alt,
      previewUrl: gifMessage.imgUrl,
      fullUrl: gifMessage.url,
      width: 0,
      height: 0,
    });
  }

  onMount(() => {
    ensureGifFavoritesLoaded();
    // Bileşen yeniden bağlanırsa daha önce alınmış çeviri kaybolmasın.
    translated = translationCache.get(message.id) ?? null;
  });

  // ── Link Önizleme ────────────────────────────────────────────────────────
  const detectedUrls = $derived.by<string[]>(() => {
    if (!message.content) return [];
    const domains = detectDomains(message.content);
    const unsuppressed = domains.filter(d => !d.suppressed);
    return unsuppressed.slice(0, 1).map(d => d.url);
  });

  let linkPreview = $state<LinkPreviewResult | null>(null);
  let linkPreviewLoading = $state(false);
  let linkPreviewError = $state(false);

  function openExternalLink(url: string) {
    if (!url) return;
    void linkGuardStore.request(url);
  }

  // ── Zengin medya kartı: Steam / AniList ─────────────────────────────────
  let mediaCard = $state<MediaCard | null>(null);

  const mediaCardUrl = $derived.by<string | null>(() => {
    if (isDeleted || gifMessage || botEmbed || isBotAuthor) return null;
    const url = detectedUrls[0];
    return url && isMediaCardUrl(url) ? url : null;
  });

  $effect(() => {
    const url = mediaCardUrl;
    mediaCard = null;
    if (!url) return;
    if (mediaCardCache.has(url)) {
      mediaCard = mediaCardCache.get(url) ?? null;
      return;
    }
    let cancelled = false;
    fetchMediaCard(url)
      .then((card) => {
        if (cancelled) return;
        cacheMediaCard(url, card);
        mediaCard = card;
      })
      .catch(() => {
        if (cancelled) return;
        // Başarısız sonuç da önbellekte: aynı bağlantı için tekrar denenmez.
        cacheMediaCard(url, null);
      });
    return () => {
      cancelled = true;
    };
  });

  function openMediaCard() {
    if (mediaCard) openExternalLink(mediaCard.url);
  }

</script>


<article
  class="veil-message" class:mentioned={mentionedMe}
  class:grouped
  class:group-start={groupStart && !grouped}
  class:own={isOwn}
  id="msg-{message.id}"
  aria-label="Mesaj"
  oncontextmenu={openMenu}
  ondblclick={handleDoubleClick}
>
  {#if message.messageType === 'system'}
    <div class="veil-system-notice" role="status">{message.content}</div>
  {:else}
  <!-- Avatar (hidden when grouped) -->
  <div class="veil-message-avatar" aria-hidden="true">
    {#if !grouped}
      <button
        class="veil-message-avatar-btn"
        onclick={openUserProfile}
        oncontextmenu={openUserMenu}
        title={resolvedAuthor.name}
      >
        <Avatar name={resolvedAuthor.name} hash={resolvedAuthor.avatarHash} size="md" />
      </button>
    {/if}
  </div>

  <!-- Message body -->
  <div class="veil-message-body">
    {#if !grouped}
      {@const safeAuthorColor = sanitizeHexColor(resolvedAuthor.roleColor)}
      <div class="veil-message-header">
        <span
          class="veil-message-author"
          class:role-colored={!!safeAuthorColor}
          style={safeAuthorColor ? `color:${safeAuthorColor}` : ''}
          role="button"
          tabindex="0"
          onclick={openUserProfile}
          oncontextmenu={openUserMenu}
          onkeydown={(e) => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); openUserProfile(e); } }}
        >{resolvedAuthor.name}</span>
        <ActivityBadges
          totalGameSeconds={resolvedAuthorBadges.game}
          totalMusicSeconds={resolvedAuthorBadges.music}
          uniqueGamesCount={resolvedAuthorBadges.gamesCnt}
          uniqueArtistsCount={resolvedAuthorBadges.artistsCnt}
          showActivityBadges={resolvedAuthorBadges.show}
          isBot={resolvedAuthorBadges.isBot}
          size={17}
        />
        {#if isBotAuthor}
          <span class="veil-bot-badge" title="Bot hesabı">BOT</span>
        {/if}
        <time class="veil-message-time" datetime={isoTime}>
          {headerTimestamp}
        </time>
        {#if message.editedAt}
          <span class="veil-message-edited">(düzenlendi)</span>
        {/if}
        {#if message.pinned}
          <span class="veil-message-pinned" title="Sabitlenmiş mesaj"><Icon name="pin" size={11} /></span>
        {/if}
        {#if isOwn}
          <span class="veil-message-status" aria-label="Status: {message.status}">
            {#if message.status === 'sending'}
              <span class="veil-status-spinner" aria-hidden="true"></span>
            {:else if message.status === 'waiting_key'}
              <span class="veil-status-waiting" title="Anahtar bekleniyor">
                <Icon name="key" size={11} /> Anahtar bekleniyor
              </span>
            {:else if message.status === 'queued'}
              <span class="veil-status-waiting" title="Bağlantı bekleniyor">
                <Icon name="clock" size={11} /> Sırada
              </span>
            {:else if message.status === 'failed'}
              <button
                type="button"
                class="veil-status-retry"
                onclick={retryFailed}
                title={message.sendError ? `Tekrar dene\n${message.sendError}` : 'Tekrar dene'}
              >
                Gönderilemedi • Tekrar dene
              </button>
            {:else if message.status === 'read'}
              <span class="veil-status-read"><Icon name="check-double" size={13} /></span>
            {:else if message.status === 'delivered'}
              <span class="veil-status-delivered"><Icon name="check-double" size={13} /></span>
            {:else}
              <Icon name="check" size={12} />
            {/if}
          </span>
        {/if}
      </div>
    {:else}
      <time
        class="veil-message-time veil-message-time-grouped"
        datetime={isoTime}
      >
        {formattedTime}
      </time>
    {/if}

    <!-- Reply bar -->
    {#if message.replyToId}
      {@const safeReplyColor = sanitizeHexColor(repliedMessage?.senderRoleColor)}
      <button type="button" class="veil-reply-bar" onclick={scrollToReplied} title="Orijinal mesaja git">
        <span class="veil-reply-arrow">↪</span>
        <span class="veil-reply-author" style={safeReplyColor ? `color:${safeReplyColor}` : ''}>@{replyAuthor}</span>
        <span class="veil-reply-snippet">{replyPreview}</span>
      </button>
    {/if}

    <!-- Message content -->
    <div class="veil-message-content" class:deleted={isDeleted}>
      {#if editing}
        <div class="veil-message-edit-box">
          <textarea
            bind:this={editTextarea}
            bind:value={editDraft}
            class="veil-message-edit-input"
            maxlength="4000"
            rows={Math.min(6, Math.max(2, Math.ceil((editDraft.length || 1) / 80)))}
            aria-label="Mesaj düzenleme"
            onkeydown={(e) => {
              if (e.key === 'Escape') { e.preventDefault(); cancelEdit(); }
              if (e.key === 'Enter' && !e.shiftKey) { e.preventDefault(); void saveEdit(); }
            }}
          ></textarea>
          <div class="veil-message-edit-actions">
            <span class="veil-message-edit-hint">Esc ile vazgeç · Enter ile kaydet</span>
            <div class="veil-message-edit-btns">
              <button type="button" class="btn btn-ghost btn-sm" onclick={cancelEdit}>Vazgeç</button>
              <button
                type="button"
                class="btn btn-primary btn-sm"
                onclick={saveEdit}
                disabled={
                  editDraft.trim() === (message.content ?? '').trim() ||
                  (!editDraft.trim() && !(Array.isArray(message.attachments) && message.attachments.length > 0))
                }
              >Kaydet</button>
            </div>
          </div>
        </div>
      {:else if isDeleted}
        {displayContent}
      {:else if gifMessage}
        {#if gifMessage.rest}
          <Markdown content={gifMessage.rest} onMention={openMentionProfile} />
        {/if}
        <div class="veil-gif-card">
          <img
            class="veil-gif-img"
            src={gifMessage.imgUrl}
            alt={gifMessage.alt}
            loading="lazy"
            decoding="async"
          />
          <button
            type="button"
            class="veil-gif-fav"
            class:on={gifFavorite}
            aria-pressed={gifFavorite}
            title={gifFavorite ? 'Favorilerden çıkar' : 'Favorilere ekle'}
            aria-label={gifFavorite ? 'Favorilerden çıkar' : 'Favorilere ekle'}
            onclick={toggleGifCardFavorite}
          >
            <Icon name="star" size={13} />
          </button>
        </div>
      {:else if message.content}
        <Markdown content={displayContent} onMention={openMentionProfile} />
      {:else if message.status === 'locked' && !isBotAuthor}
        <span class="veil-message-locked">
          <Icon name="lock" size={12} /> Şifreli mesaj — anahtar bekleniyor
        </span>
      {/if}
    </div>

    {#if message.status !== 'sending'}<MessageEmbeds content={message.content ?? ''} />{/if}

    <!-- ldchat://invite davet kartları (ham bağlantı metinden çıkarılır) -->
    {#if inviteCodes.length > 0}
      {#each inviteCodes as code (code)}
        <InviteCard {code} />
      {/each}
    {/if}

    <!-- Delivery state for grouped messages (the header above shows it too). -->
    {#if grouped && !isDeleted}
      {#if message.status === 'failed'}
        <div class="veil-message-delivery veil-delivery-failed">
          <span>Gönderilemedi</span>
          <button
            type="button"
            onclick={retryFailed}
            title={message.sendError ? `Tekrar dene\n${message.sendError}` : 'Tekrar dene'}
          >Tekrar dene</button>
          {#if message.sendError}
            <span class="veil-delivery-reason">{message.sendError}</span>
          {/if}
        </div>
      {:else if message.status === 'waiting_key' && !isBotAuthor}
        <div class="veil-message-delivery veil-delivery-waiting">
          <Icon name="key" size={11} /> Anahtar bekleniyor
        </div>
      {/if}
    {/if}

    <!-- Türkçe çeviri (orijinal mesaj dokunulmadan) -->
    {#if translated}
      <div class="veil-translation">
        <p class="veil-translation-text">{translated}</p>
        <button type="button" class="veil-translation-hide" onclick={() => (translated = null)}>Gizle</button>
      </div>
    {:else if translating}
      <div class="veil-translation">
        <p class="veil-translation-text">Çevriliyor…</p>
      </div>
    {/if}

    <!-- Bot embed kartı + butonlar -->
    {#if botEmbed}
      <div class="veil-embed" style="border-left-color: {botEmbed.color}; --embed-accent: {botEmbed.color};">
        <div class="veil-embed-body">
          {#if botEmbed.authorName}
            <div class="veil-embed-author">
              {#if botEmbed.authorIcon}
                <img
                  class="veil-embed-author-icon"
                  src={botEmbed.authorIcon}
                  alt=""
                  loading="lazy"
                  onerror={(e) => { (e.currentTarget as HTMLImageElement).style.display = 'none'; }}
                />
              {/if}
              {#if botEmbed.authorUrl}
                <a
                  class="veil-embed-author-name"
                  href={botEmbed.authorUrl}
                  target="_blank"
                  rel="noreferrer noopener"
                  onclick={(e) => {
                    e.preventDefault();
                    if (botEmbed.authorUrl) void linkGuardStore.request(botEmbed.authorUrl);
                  }}
                >{botEmbed.authorName}</a>
              {:else}
                <span class="veil-embed-author-name">{botEmbed.authorName}</span>
              {/if}
            </div>
          {/if}
          {#if botEmbed.title}
            <div class="veil-embed-title">{botEmbed.title}</div>
          {/if}
          {#if botEmbed.description}
            <div class="veil-embed-desc"><Markdown content={botEmbed.description} /></div>
          {/if}
          {#if botEmbed.fields.length > 0}
            <div class="veil-embed-fields">
              {#each botEmbed.fields as field, i (`${i}:${field.name}`)}
                <div class="veil-embed-field" class:full={!field.inline}>
                  <div class="veil-embed-field-name">{field.name}</div>
                  <div class="veil-embed-field-value"><Markdown content={field.value} /></div>
                </div>
              {/each}
            </div>
          {/if}
          {#if botEmbed.footer}
            <div class="veil-embed-footer">{botEmbed.footer}</div>
          {/if}
        </div>
        {#if botEmbed.thumbnail}
          <img
            class="veil-embed-thumb"
            src={botEmbed.thumbnail}
            alt=""
            loading="lazy"
            onerror={(e) => { (e.currentTarget as HTMLImageElement).style.display = 'none'; }}
          />
        {/if}
      </div>
      {#if botEmbed.image}
        <img
          class="veil-embed-image"
          src={botEmbed.image}
          alt={botEmbed.title ?? 'Bot görseli'}
          loading="lazy"
          onerror={(e) => { (e.currentTarget as HTMLImageElement).style.display = 'none'; }}
        />
      {/if}
    {/if}

    {#if botRows.length > 0}
      <div class="veil-components" role="group" aria-label="Bot butonları">
        {#each botRows as row, rowIndex (`row-${rowIndex}`)}
          <div class="veil-component-row">
            {#each row.buttons as button (button.customId)}
              <button
                type="button"
                class="veil-component-btn {button.style}"
                disabled={button.disabled || interactionBusy === button.customId}
                onclick={() => handleComponentClick(button.customId)}
              >
                {#if interactionBusy === button.customId}
                  <span class="veil-spinner veil-spinner-sm" aria-hidden="true"></span>
                {/if}
                {button.label}
              </button>
            {/each}
          </div>
        {/each}
      </div>
    {/if}

    <!-- Steam / AniList zengin kart -->
    {#if mediaCard && mediaCardUrl}
      <div
        class="veil-media-card"
        class:anilist={mediaCard.kind !== 'steam'}
        role="link"
        tabindex="0"
        aria-label="{mediaCard.title} — {mediaCardUrl}"
        onclick={openMediaCard}
        onkeydown={(e) => {
          if (e.key === 'Enter' || e.key === ' ') {
            e.preventDefault();
            openMediaCard();
          }
        }}
      >
        {#if mediaCard.coverUrl}
          <img
            class="veil-media-cover"
            src={mediaCard.coverUrl}
            alt=""
            loading="lazy"
            onerror={(e) => { (e.currentTarget as HTMLImageElement).style.display = 'none'; }}
          />
        {/if}
        <div class="veil-media-body">
          <p class="veil-media-title">{mediaCard.title}</p>
          {#if mediaCard.badge || mediaCard.score !== null}
            <div class="veil-media-chips">
              {#if mediaCard.badge}
                <span class="veil-media-chip">{mediaCard.badge}</span>
              {:else if mediaCard.score !== null}
                <span class="veil-media-chip">{Math.round(mediaCard.score)} puan</span>
              {/if}
            </div>
          {/if}
          {#if mediaCard.genres.length > 0}
            <div class="veil-media-genres">
              {#each mediaCard.genres as genre (genre)}
                <span class="veil-media-genre">{genre}</span>
              {/each}
            </div>
          {/if}
          {#if mediaCard.summary}
            <p class="veil-media-summary">{mediaCard.summary}</p>
          {/if}
        </div>
      </div>
    {/if}

    <!-- Link Preview Card -->
    {#if detectedUrls.length > 0 && !isDeleted && !gifMessage && !mediaCardUrl}
      {#if linkPreviewLoading}
        <div class="veil-link-preview-loading">
          <div class="veil-link-preview-skeleton"></div>
        </div>
      {:else if linkPreview}
        <!-- svelte-ignore a11y_click_events_have_key_events -->
        <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
        <div
          class="veil-link-preview-card"
          role="link"
          tabindex="0"
          aria-label="Bağlantı önizleme: {linkPreview.title || detectedUrls[0]}"
          onclick={() => openExternalLink(detectedUrls[0])}
        >
          {#if linkPreview.image}
            <img
              class="veil-link-preview-img"
              src={linkPreview.image}
              alt={linkPreview.title ?? 'Önizleme'}
              loading="lazy"
              onerror={(e) => { (e.target as HTMLImageElement).style.display = 'none'; }}
            />
          {/if}
          <div class="veil-link-preview-body">
            {#if linkPreview.siteName}
              <span class="veil-link-preview-site">{linkPreview.siteName}</span>
            {/if}
            {#if linkPreview.title}
              <p class="veil-link-preview-title">{linkPreview.title}</p>
            {/if}
            {#if linkPreview.description}
              <p class="veil-link-preview-desc">{linkPreview.description.slice(0, 160)}</p>
            {/if}
            {#if detectedUrls[0]}
              <span class="veil-link-preview-url">{String(detectedUrls[0]).slice(0, 60)}{String(detectedUrls[0]).length > 60 ? '…' : ''}</span>
            {/if}
          </div>
        </div>
      {/if}
    {/if}

    <!-- Attachments (Images, Videos, Audio, Files) -->
    {#if !isDeleted && (message.attachments as Attachment[] | undefined)?.length}
      {#if (message.status === 'locked' || message.status === 'waiting_key') && !isBotAuthor}
        <div class="veil-message-locked-att" role="status">
          <Icon name="lock" size={14} />
          <span>Şifreli ek — anahtar bekleniyor…</span>
        </div>
      {:else}
        <div class="veil-message-attachments" role="group" aria-label="Ekler">
          {#each (message.attachments as Attachment[]) as att (att.fileId)}
            <MediaAttachment attachment={att} />
          {/each}
        </div>
      {/if}
    {/if}

    <!-- Reactions -->
    {#if message.reactions.length > 0}
      {@const myId = auth.identity?.id ?? ''}
      <div class="veil-reactions" role="group" aria-label="Tepkiler">
        {#each message.reactions as reaction}
          {@const isOwnReaction = reaction.userIds.includes(myId) || reaction.userIds.includes('self')}
          <button
            class="veil-reaction"
            class:own={isOwnReaction}
            aria-label="{reaction.emoji} {reaction.count}"
            title="{reaction.count} kişi tepki verdi"
            onclick={() => isOwnReaction ? removeReaction(reaction.emoji) : addReaction(reaction.emoji)}
          >
            {reaction.emoji}
            <span class="veil-reaction-count">{reaction.count}</span>
          </button>
        {/each}
        <button class="veil-reaction" aria-label="Tepki ekle" title="Tepki ekle" onclick={toggleReactionPicker}>
          <Icon name="plus" size={12} />
        </button>
      </div>
    {/if}
  </div>

  <!-- Message actions (appear on hover) -->
  <div class="veil-message-actions" role="toolbar" aria-label="Mesaj işlemleri">
    <button class="btn-icon" onclick={handleCopy} title="Kopyala" aria-label="Mesajı kopyala"><Icon name="copy" size={14} /></button>
    <button class="btn-icon" onclick={toggleReactionPicker} title="Tepki ekle" aria-label="Tepki ekle"><Icon name="smile" size={14} /></button>
    <button class="btn-icon" onclick={startReply} title="Yanıtla" aria-label="Mesaja yanıt ver"><span class="veil-reply-flip"><Icon name="arrow-left" size={14} /></span></button>
    {#if isOwn}
      <button class="btn-icon" onclick={beginEdit} title="Düzenle" aria-label="Mesajı düzenle"><Icon name="edit" size={14} /></button>
    {/if}
    {#if canDeleteAnyMessage}
      <button
        class="btn-icon"
        style="color: var(--veil-danger);"
        title="Sil"
        aria-label="Mesajı sil"
        onclick={handleDelete}
      ><Icon name="trash" size={14} /></button>
    {/if}
  </div>

  <!-- Quick reaction popover -->
  {#if reactOpen}
    <div class="veil-react-pop veil-pop-in" role="menu" aria-label="Hızlı tepkiler" style={`top:${reactPos.top}px; left:${reactPos.left}px;`}>
      {#each COMMON_EMOJI as emoji (emoji)}
        <button type="button" role="menuitem" aria-label={emoji} onclick={() => addReaction(emoji)}>
          {emoji}
        </button>
      {/each}
      <button type="button" class="veil-react-custom" aria-label="Özel tepki" title="Özel emoji" onclick={() => addReaction('')}>
        <Icon name="plus" size={12} />
      </button>
    </div>
  {/if}
  {/if}
</article>

<!-- Global context menu for this message (mounted lazily only when open) -->
{#if menuOpen}
  <ContextMenu open={menuOpen} x={menuX} y={menuY} items={menuItems} onClose={() => (menuOpen = false)} />
{/if}

<style>
  .veil-message.mentioned {
    background: rgba(245, 158, 11, 0.08);
    border-left: 2px solid #f59e0b;
  }

  .veil-message-avatar-btn {
    border: none;
    background: transparent;
    padding: 0;
    margin: 0;
    cursor: pointer;
    display: block;
    border-radius: var(--radius-full);
    transition: transform var(--t-fast);
  }
  .veil-message-avatar-btn:hover { transform: scale(1.06); }
  .veil-message-author.role-colored { filter: saturate(1.05); }
  .veil-message-author.role-colored:hover { color: var(--veil-brand); filter: brightness(1.1); }
  .veil-message-time-grouped {
    position: absolute;
    top: 3px;
    left: var(--space-4);
    width: 36px;
    text-align: center;
    opacity: 0;
    transition: opacity var(--t-fast);
    font-size: 10px;
    font-variant-numeric: tabular-nums;
    color: var(--veil-text-disabled);
    pointer-events: none;
  }
  .veil-message:hover .veil-message-time-grouped { opacity: 1; }
  .veil-message-status {
    font-size: var(--text-xs);
    color: var(--veil-text-muted);
    display: inline-flex;
    align-items: center;
    gap: 2px;
  }
  .veil-status-spinner {
    width: 10px;
    height: 10px;
    border: 1.5px solid var(--veil-border);
    border-top-color: var(--veil-brand);
    border-radius: var(--radius-full);
    animation: spin 0.7s linear infinite;
    display: inline-block;
  }
  .veil-status-failed { color: var(--veil-danger); display: inline-flex; }
  .veil-status-waiting {
    color: var(--veil-warning);
    display: inline-flex;
    align-items: center;
    gap: 3px;
    font-size: 11px;
    font-weight: 600;
  }
  .veil-status-retry {
    background: none;
    border: 0;
    padding: 0;
    cursor: pointer;
    color: var(--veil-danger);
    font: inherit;
    font-size: 11px;
    font-weight: 600;
    text-decoration: underline dotted;
  }
  .veil-status-retry:hover { text-decoration: underline; }
  .veil-message-locked {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    color: var(--veil-text-muted);
    font-style: italic;
    font-size: 13px;
  }
  .veil-message-locked-att {
    display: inline-flex;
    align-items: center;
    gap: 8px;
    margin-top: 6px;
    padding: 8px 12px;
    border-radius: var(--radius-md);
    border: 1px dashed var(--veil-border-default);
    background: var(--veil-bg-overlay);
    color: var(--veil-text-muted);
    font-size: 12px;
  }
  .veil-message-delivery {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    margin-top: 3px;
    font-size: 11px;
    font-weight: 600;
  }
  .veil-delivery-failed { color: var(--veil-danger); }
  .veil-delivery-failed button {
    background: none;
    border: 0;
    padding: 0;
    cursor: pointer;
    color: inherit;
    font: inherit;
    text-decoration: underline dotted;
  }
  .veil-delivery-waiting { color: var(--veil-warning); }
  .veil-delivery-reason {
    font-weight: 400;
    opacity: 0.85;
    max-width: 60ch;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .veil-status-read { color: var(--veil-info); display: inline-flex; }
  .veil-status-delivered { display: inline-flex; }
  .veil-reply-flip { display: inline-flex; transform: scaleX(-1); }
  .veil-message-pinned { color: var(--veil-warning); display: inline-flex; }

  /* ── BOT rozeti ──────────────────────────────────────────────── */
  .veil-bot-badge {
    background: rgba(16, 185, 129, 0.15);
    color: #10B981;
    font-size: 10px;
    font-weight: 700;
    padding: 1px 6px;
    border-radius: 4px;
    text-transform: uppercase;
    letter-spacing: 0.04em;
    display: inline-flex;
    align-items: center;
    flex-shrink: 0;
  }

  /* ── Yerel komut bildirimi ──────────────────────────────────── */
  .veil-system-notice {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    margin: 4px 0 4px 2px;
    padding: 7px 11px;
    border: 1px solid var(--veil-border-subtle);
    border-radius: var(--radius-full);
    background: var(--veil-bg-raised);
    color: var(--veil-text-muted);
    font-size: 12px;
    font-weight: 600;
    line-height: 1.35;
    box-shadow: var(--shadow-sm);
  }

  /* ── Bot embed kartı ─────────────────────────────────────────── */
  .veil-embed {
    display: flex;
    gap: 10px;
    margin-top: 6px;
    max-width: 520px;
    padding: 8px 12px;
    background: var(--veil-bg-surface);
    border: 1px solid var(--veil-border);
    border-left: 4px solid var(--veil-brand);
    border-radius: 6px;
  }
  .veil-embed-body {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 5px;
  }
  .veil-embed-author {
    display: flex;
    align-items: center;
    gap: 6px;
    min-width: 0;
  }
  .veil-embed-author-icon {
    width: 18px;
    height: 18px;
    border-radius: 50%;
    object-fit: cover;
    flex-shrink: 0;
  }
  .veil-embed-author-name {
    color: var(--veil-text-secondary);
    font-size: 11px;
    font-weight: 700;
    letter-spacing: 0.04em;
    text-transform: uppercase;
    text-decoration: none;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .veil-embed-title {
    font-size: 15px;
    font-weight: 700;
    color: var(--veil-text-primary);
    line-height: 1.35;
    letter-spacing: 0.01em;
  }
  .veil-embed-desc {
    font-size: 13px;
    color: var(--veil-text-secondary);
    line-height: 1.5;
    overflow-wrap: anywhere;
  }
  .veil-embed-desc :global(.veil-markdown),
  .veil-embed-field-value :global(.veil-markdown) {
    line-height: 1.45;
  }
  .veil-embed-desc :global(strong),
  .veil-embed-field-value :global(strong) {
    color: var(--veil-text-primary);
    font-weight: 700;
  }
  .veil-embed-desc :global(code),
  .veil-embed-field-value :global(code) {
    padding: 1px 4px;
    border-radius: 4px;
    background: rgba(255, 255, 255, 0.06);
    color: #A7F3D0;
    font-family: var(--font-mono);
    font-size: 0.92em;
  }
  .veil-embed-fields {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(118px, 1fr));
    gap: 6px 12px;
  }
  .veil-embed-field.full { grid-column: 1 / -1; }
  .veil-embed-field-name {
    font-size: 10.5px;
    font-weight: 700;
    color: #9CA3AF;
    letter-spacing: 0.04em;
    text-transform: uppercase;
    margin-bottom: 2px;
  }
  .veil-embed-field-value {
    font-size: 12.5px;
    color: #D1D5DB;
    line-height: 1.45;
    overflow-wrap: anywhere;
  }
  .veil-embed-footer {
    font-size: 11px;
    color: #9CA3AF;
    line-height: 1.4;
  }
  .veil-embed-thumb {
    width: 72px;
    max-width: 72px;
    max-height: 72px;
    border-radius: 6px;
    object-fit: cover;
    flex-shrink: 0;
    align-self: flex-start;
  }
  .veil-embed-image {
    display: block;
    width: 100%;
    max-width: 520px;
    margin-top: 6px;
    border-radius: 8px;
    object-fit: cover;
  }

  /* ── Bot etkileşim butonları ─────────────────────────────────── */
  .veil-components {
    display: flex;
    flex-direction: column;
    gap: 6px;
    margin-top: var(--space-2);
  }
  .veil-component-row {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
  }
  .veil-component-btn {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    height: 30px;
    padding: 0 12px;
    border-radius: 6px;
    border: 1px solid transparent;
    font-size: 12px;
    font-weight: 600;
    cursor: pointer;
    transition: filter var(--t-fast), opacity var(--t-fast);
  }
  .veil-component-btn.primary { background: var(--veil-brand); color: var(--veil-brand-foreground); }
  .veil-component-btn.secondary { background: var(--veil-bg-overlay); color: var(--veil-text-primary); }
  .veil-component-btn.danger { background: var(--veil-danger); color: #FFFFFF; }
  .veil-component-btn:hover:not(:disabled) { filter: brightness(1.08); }
  .veil-component-btn:disabled { opacity: 0.6; cursor: default; }

  .veil-message-attachments {
    display: flex;
    flex-wrap: wrap;
    gap: var(--space-2);
    margin-top: var(--space-2);
  }

  /* ── GIF mesaj kartı ─────────────────────────────────────────── */
  .veil-gif-card {
    position: relative;
    display: inline-block;
    margin-top: var(--space-2);
    line-height: 0;
  }

  .veil-gif-img {
    max-width: 320px;
    max-height: 260px;
    border-radius: 12px;
    object-fit: cover;
    background: #0E1116;
    display: block;
    border: 1px solid var(--veil-border-subtle);
  }

  .veil-gif-fav {
    position: absolute;
    top: 6px;
    right: 6px;
    width: 24px;
    height: 24px;
    display: flex;
    align-items: center;
    justify-content: center;
    padding: 0;
    border-radius: 6px;
    border: 1px solid #252B36;
    background: rgba(11, 13, 17, 0.82);
    color: #9CA3AF;
    cursor: pointer;
    opacity: 0;
    transition: opacity var(--t-fast), color var(--t-fast), border-color var(--t-fast);
  }

  .veil-gif-card:hover .veil-gif-fav,
  .veil-gif-card:focus-within .veil-gif-fav,
  .veil-gif-fav.on {
    opacity: 1;
  }

  .veil-gif-fav.on,
  .veil-gif-fav:hover {
    color: #10B981;
    border-color: #10B981;
  }

  .veil-react-pop {
    position: fixed;
    z-index: var(--z-popover);
    display: grid;
    grid-template-columns: repeat(6, 1fr);
    gap: 2px;
    padding: var(--space-2);
    background: var(--veil-bg-raised);
    border: 1px solid var(--veil-border);
    border-radius: var(--radius-lg);
    box-shadow: var(--shadow-lg);
  }
  .veil-react-pop button {
    width: 28px;
    height: 28px;
    border: none;
    background: transparent;
    border-radius: var(--radius-md);
    font-size: 17px;
    cursor: pointer;
    transition: background var(--t-fast), transform var(--t-fast);
  }
  .veil-react-pop button:hover { background: var(--veil-bg-overlay); transform: scale(1.15); }
  .veil-react-custom {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    color: var(--veil-text-muted);
  }

  /* ── Link Preview Card ───────────────────────────────────────── */
  .veil-link-preview-loading {
    margin-top: var(--space-2);
    max-width: 420px;
  }

  .veil-link-preview-skeleton {
    height: 80px;
    border-radius: var(--radius-lg);
    background: linear-gradient(
      90deg,
      var(--veil-bg-elevated) 25%,
      var(--veil-bg-surface) 50%,
      var(--veil-bg-elevated) 75%
    );
    background-size: 200% 100%;
    animation: skeleton-shimmer 1.4s ease-in-out infinite;
  }

  @keyframes skeleton-shimmer {
    0% { background-position: 200% 0; }
    100% { background-position: -200% 0; }
  }

  .veil-link-preview-card {
    margin-top: var(--space-2);
    max-width: 420px;
    border: 1px solid var(--veil-border-subtle);
    border-radius: var(--radius-lg);
    background: var(--veil-bg-elevated);
    overflow: hidden;
    cursor: pointer;
    transition: border-color var(--t-fast), box-shadow var(--t-fast), transform var(--t-fast);
    display: flex;
    flex-direction: column;
    animation: veil-pop-in 0.18s ease-out;
  }

  .veil-link-preview-card:hover {
    border-color: var(--veil-brand);
    box-shadow: var(--shadow-md);
    transform: translateY(-1px);
  }

  .veil-link-preview-img {
    width: 100%;
    max-height: 200px;
    object-fit: cover;
    display: block;
    border-bottom: 1px solid var(--veil-border-subtle);
    background: var(--veil-bg-surface);
  }

  .veil-link-preview-body {
    padding: var(--space-3);
    display: flex;
    flex-direction: column;
    gap: 3px;
  }

  .veil-link-preview-site {
    font-size: 10px;
    font-weight: 700;
    text-transform: uppercase;
    letter-spacing: var(--tracking-wider);
    color: var(--veil-brand);
  }

  .veil-link-preview-title {
    font-size: var(--text-sm);
    font-weight: 600;
    color: var(--veil-text-primary);
    line-height: var(--leading-snug);
    margin: 0;
    display: -webkit-box;
    -webkit-line-clamp: 2;
    line-clamp: 2;
    -webkit-box-orient: vertical;
    overflow: hidden;
  }

  .veil-link-preview-desc {
    font-size: var(--text-xs);
    color: var(--veil-text-muted);
    line-height: var(--leading-relaxed);
    margin: 0;
    display: -webkit-box;
    -webkit-line-clamp: 2;
    line-clamp: 2;
    -webkit-box-orient: vertical;
    overflow: hidden;
  }

  .veil-link-preview-url {
    font-size: 10px;
    font-family: var(--font-mono);
    color: var(--veil-text-disabled);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    margin-top: 2px;
  }

  @keyframes veil-pop-in {
    from { opacity: 0; transform: translateY(4px) scale(0.98); }
    to   { opacity: 1; transform: translateY(0) scale(1); }
  }

  .veil-message-edit-box {
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
    width: 100%;
    background: linear-gradient(180deg, var(--veil-bg-elevated), var(--veil-bg-surface));
    border: 1px solid var(--veil-brand-border);
    border-radius: var(--radius-lg);
    padding: var(--space-3);
    box-shadow: 0 8px 24px hsl(220 20% 4% / 0.18), 0 1px 0 hsl(0 0% 100% / 0.04) inset;
    animation: veil-pop-in 0.18s cubic-bezier(0.22,1,0.36,1);
  }
  .veil-message-edit-input {
    width: 100%;
    resize: vertical;
    min-height: 52px;
    background: var(--veil-bg-void);
    border: 1px solid var(--veil-border);
    border-radius: var(--radius-md);
    color: var(--veil-text-primary);
    font: inherit;
    font-size: var(--text-sm);
    line-height: var(--leading-relaxed);
    padding: var(--space-2) var(--space-3);
    outline: none;
    transition: border-color var(--t-fast), box-shadow var(--t-fast), background var(--t-fast);
  }
  .veil-message-edit-input:focus {
    border-color: var(--veil-brand);
    background: var(--veil-bg-base);
    box-shadow: 0 0 0 3px var(--veil-brand-subtle), 0 2px 10px hsl(220 20% 4% / 0.12);
  }
  .veil-message-edit-actions {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    flex-wrap: wrap;
  }
  .veil-message-edit-hint {
    font-size: 11px;
    color: var(--veil-text-muted);
    letter-spacing: 0.01em;
  }
  .veil-message-edit-btns {
    display: flex;
    gap: var(--space-2);
  }

  /* ── Türkçe çeviri bloğu ──────────────────────────────────────── */
  .veil-translation {
    border-left: 2px solid rgba(16, 185, 129, 0.5);
    padding-left: 10px;
    margin-top: 6px;
    font-size: 13px;
    color: #94A3B8;
  }
  .veil-translation-text {
    margin: 0;
    line-height: 1.5;
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }
  .veil-translation-hide {
    margin-top: 2px;
    padding: 0;
    border: none;
    background: none;
    color: #10B981;
    font-size: 11px;
    cursor: pointer;
  }
  .veil-translation-hide:hover { text-decoration: underline; }

  /* ── Steam / AniList zengin kartı ──────────────────────────────── */
  .veil-media-card {
    display: flex;
    flex-direction: column;
    margin-top: var(--space-2);
    max-width: 420px;
    background: var(--veil-bg-surface);
    border: 1px solid var(--veil-border);
    border-radius: 12px;
    overflow: hidden;
    cursor: pointer;
    transition: border-color var(--t-fast);
    animation: veil-pop-in 0.18s ease-out;
  }
  .veil-media-card:hover,
  .veil-media-card:focus-visible { border-color: var(--veil-brand); }
  .veil-media-card.anilist { flex-direction: row; }
  .veil-media-cover {
    display: block;
    width: 100%;
    aspect-ratio: 16 / 9;
    object-fit: cover;
    background: var(--veil-bg-elevated);
  }
  .veil-media-card.anilist .veil-media-cover {
    width: 80px;
    max-width: 80px;
    max-height: 120px;
    aspect-ratio: 2 / 3;
    flex-shrink: 0;
  }
  .veil-media-body {
    display: flex;
    flex-direction: column;
    gap: 6px;
    padding: 10px 12px;
    min-width: 0;
  }
  .veil-media-title {
    margin: 0;
    font-size: 14px;
    font-weight: 600;
    color: var(--veil-text-primary);
    line-height: 1.35;
    display: -webkit-box;
    -webkit-line-clamp: 2;
    line-clamp: 2;
    -webkit-box-orient: vertical;
    overflow: hidden;
  }
  .veil-media-chips {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
  }
  .veil-media-chip {
    font-size: 11px;
    font-weight: 600;
    color: var(--veil-brand);
    background: var(--veil-brand-subtle);
    border-radius: 6px;
    padding: 2px 8px;
  }
  .veil-media-genres {
    display: flex;
    flex-wrap: wrap;
    gap: 4px;
  }
  .veil-media-genre {
    font-size: 10px;
    color: var(--veil-text-secondary);
    background: var(--veil-bg-overlay);
    border: 1px solid var(--veil-border);
    border-radius: 6px;
    padding: 1px 6px;
  }
  .veil-media-summary {
    margin: 0;
    font-size: 12.5px;
    color: #94A3B8;
    line-height: 1.45;
    display: -webkit-box;
    -webkit-line-clamp: 2;
    line-clamp: 2;
    -webkit-box-orient: vertical;
    overflow: hidden;
  }


  .veil-reply-bar { display: flex; align-items: center; gap: 6px; max-width: 100%; border: 0; background: transparent; padding: 2px 6px; margin: 2px 0; border-radius: 6px; color: var(--veil-text-secondary); font-size: 11px; cursor: pointer; text-align: left; overflow: hidden; }
  .veil-reply-bar:hover { background: color-mix(in srgb, currentColor 8%, transparent); }
  .veil-reply-arrow { color: var(--veil-brand); flex-shrink: 0; }
  .veil-reply-author { font-weight: 600; color: var(--veil-brand); flex-shrink: 0; }
  .veil-reply-snippet { white-space: nowrap; overflow: hidden; text-overflow: ellipsis; min-width: 0; }
  .veil-message-highlight { background: color-mix(in srgb, var(--veil-brand) 18%, transparent) !important; }
</style>


