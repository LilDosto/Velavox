<script lang="ts">
  import { tick, onDestroy, onMount } from 'svelte';
  import { messageStore, isAmbiguousSendTimeout } from '$lib/stores/messages';
  import { authStore } from '$lib/stores/auth';
  import { toastStore } from '$lib/stores/notifications';
  import { uiStore } from '$lib/stores/ui';
  import { fileApi, messageApi, presenceApi, privacyToolsApi, memberApi, type MemberInfo, type GifResult, type LinkPreviewResult } from '$lib/api/tauri';
  import { permissionsStore } from '$lib/stores/permissions';
  import { formatTimeoutRemaining } from '$lib/utils/permissions';
  import { open, type DialogFilter } from '@tauri-apps/plugin-dialog';
  import Icon, { type IconName } from '../ui/Icon.svelte';
  import Avatar from '../ui/Avatar.svelte';
  import type { GiphyGif } from '$lib/utils/giphy';

  let gifPickerPromise: Promise<typeof import('./GifPicker.svelte')> | null = null;
  function loadGifPicker() {
    return (gifPickerPromise ??= import('./GifPicker.svelte'));
  }
  let emojiGifPickerPromise: Promise<typeof import('./EmojiGifPicker.svelte')> | null = null;
  function loadEmojiGifPicker() {
    return (emojiGifPickerPromise ??= import('./EmojiGifPicker.svelte'));
  }
  import { draftStore } from '$lib/stores/drafts';
  import { extractImageFromClipboard } from '$lib/utils/clipboard';
  import type { Message } from '$lib/stores/messages';
  import { detectDomains, containsUnsuppressedLink } from '$lib/utils/domainDetector';
  import { listCommands, type BotCommand } from '$lib/bots/api';
  import { privacySettingsStore } from '$lib/stores/privacySettings';

  let { channelId, placeholder = 'Mesaj yaz...', slowModeSeconds = 0 } = $props<{
    channelId: string;
    placeholder?: string;
    slowModeSeconds?: number;
  }>();

  function formatSlowModeLabel(sec: number): string {
    if (sec >= 3600) return `${Math.round(sec / 3600)} sa`;
    if (sec >= 60) return `${Math.round(sec / 60)} dk`;
    return `${sec} sn`;
  }

  const ui = $derived($uiStore);
  const auth = $derived($authStore);

  let content = $state('');
  let sending = $state(false);
  let inputFocused = $state(false);
  let textareaEl = $state<HTMLTextAreaElement | null>(null);
  let pickerOpen = $state(false);
  let gifPickerOpen = $state(false);
  let gifBtnEl = $state<HTMLButtonElement | null>(null);
  let emojiBtnEl = $state<HTMLButtonElement | null>(null);
  let uploadMenuOpen = $state(false);
  let pendingFiles = $state<Array<{ name: string; fileId: string; r2Key: string; sizeBytes: number; mimeTypeHint: string | null }>>([]);
  let uploading = $state(false);

  // ── Eğik çizgi komut menüsü ──────────────────────────────────────────────
  let slashCommands = $state<BotCommand[]>([]);
  let slashLoading = $state(false);
  let slashError = $state(false);
  let slashIndex = $state(0);
  let slashDismissed = $state(false);

  const slashQuery = $derived.by<string | null>(() => {
    const match = /^\/([^\s]*)$/.exec(content);
    return match ? match[1].toLowerCase() : null;
  });

  const slashMatches = $derived.by(() => {
    if (slashQuery === null) return [] as BotCommand[];
    return slashCommands
      .filter((command) => !slashQuery || command.name.toLowerCase().startsWith(slashQuery))
      .slice(0, 8);
  });

  const slashOpen = $derived(slashQuery !== null && !slashDismissed && Boolean(ui.activeSpaceId));
  // ── @mention autocomplete ──────────────────────────────────────────────
  let mentionMembers = $state<MemberInfo[]>([]);
  let mentionMembersSpaceId = $state<string | null>(null);
  let mentionIndex = $state(0);
  let mentionDismissed = $state(false);
  let mentionLoading = $state(false);
  let cursorPos = $state(0);

  function updateCursorPos() {
    cursorPos = textareaEl?.selectionStart ?? content.length;
  }

  let lastReplyFocusKey = '';
  $effect(() => {
    const reply = ui.replyTo;
    const key = reply ? `${reply.channelId}:${reply.messageId}` : '';
    if (!key) { lastReplyFocusKey = ''; return; }
    if (key === lastReplyFocusKey) return;
    lastReplyFocusKey = key;
    tick().then(() => requestAnimationFrame(() => {
      const el = textareaEl;
      if (!el) return;
      el.focus();
      const end = el.value.length;
      el.setSelectionRange(end, end);
    }));
  });

  const mentionToken = $derived.by<{ query: string; start: number; end: number } | null>(() => {
    const end = Math.min(cursorPos, content.length);
    const before = content.slice(0, end);
    const match = /(^|\s)@([^\s@]{0,40})$/.exec(before);
    if (!match) return null;
    const start = match.index + match[1].length;
    return { query: match[2], start, end };
  });

  const mentionOpen = $derived(
    mentionToken !== null && !mentionDismissed && Boolean(ui.activeSpaceId) && !slashOpen,
  );

  const canMentionEveryone = $derived(
    $permissionsStore.isOwner || $permissionsStore.isAdmin || $permissionsStore.has('mention_everyone'),
  );

  const mentionMatches = $derived.by(() => {
    if (!mentionToken) return [] as Array<{ id: string; username: string; name: string; avatarHash?: string | null; online?: boolean; special?: boolean }>;
    const q = mentionToken.query.toLowerCase();
    const specials = canMentionEveryone
      ? [
          { id: '@everyone', username: 'everyone', name: 'everyone', special: true, avatarHash: null, online: false },
          { id: '@here', username: 'here', name: 'here', special: true, avatarHash: null, online: false },
        ]
      : [];
    const people = mentionMembers
      .filter((m) => {
        if (!q) return true;
        return (m.username ?? '').toLowerCase().includes(q) || (m.displayName ?? '').toLowerCase().includes(q);
      })
      .map((m) => ({
        id: m.userId,
        username: m.username,
        name: m.displayName || m.username,
        avatarHash: m.avatarHash ?? null,
        online: m.onlineStatus !== 'offline',
        special: false,
      }));
    return [...specials, ...people].filter((m) => !q || m.username.toLowerCase().includes(q) || m.name.toLowerCase().includes(q)).slice(0, 8);
  });

  const mentionActiveIndex = $derived(Math.min(mentionIndex, Math.max(mentionMatches.length - 1, 0)));

  $effect(() => {
    const spaceId = ui.activeSpaceId ?? null;
    if (spaceId !== mentionMembersSpaceId) {
      mentionMembersSpaceId = spaceId;
      mentionMembers = [];
      mentionLoading = false;
    }
  });

  $effect(() => {
    if (!mentionOpen || mentionMembers.length > 0 || mentionLoading) return;
    const spaceId = ui.activeSpaceId;
    if (!spaceId) return;
    const targetSpace = spaceId;
    mentionLoading = true;
    memberApi.list(targetSpace)
      .then((rows) => {
        if (ui.activeSpaceId === targetSpace) {
          mentionMembers = rows;
        }
      })
      .catch(() => {
        if (ui.activeSpaceId === targetSpace) {
          mentionMembers = [];
        }
      })
      .finally(() => { mentionLoading = false; });
  });

  const slashActiveIndex = $derived(Math.min(slashIndex, Math.max(slashMatches.length - 1, 0)));

  $effect(() => {
    if (slashQuery === null) return;
    const spaceId = ui.activeSpaceId;
    if (!spaceId) return;
    let cancelled = false;
    slashLoading = true;
    slashError = false;
    listCommands(spaceId)
      .then((commands) => {
        if (!cancelled) slashCommands = commands;
      })
      .catch(() => {
        if (cancelled) return;
        slashCommands = [];
        slashError = true;
      })
      .finally(() => {
        if (!cancelled) slashLoading = false;
      });
    return () => {
      cancelled = true;
    };
  });

  // Menü her açıldığında / sorgu değiştiğinde seçimi başa al.
  $effect(() => {
    void slashQuery;
    slashIndex = 0;
    slashDismissed = false;
  });

  function completeCommand(command: BotCommand) {
    content = `/${command.name} `;
    slashDismissed = true;
    syncDraft();
    void tick().then(() => {
      textareaEl?.focus();
      resizeTextarea();
    });
  }

  // Link preview detection and sender toggle
  let linkPreview = $state<LinkPreviewResult | null>(null);
  let linkPreviewLoading = $state(false);
  let linkPreviewEnabled = $state(true);
  let dismissedUrl = $state<string | null>(null);
  let linkPreviewDebounce: ReturnType<typeof setTimeout> | null = null;
  let linkPreviewSeq = 0;

  const detectedDomain = $derived.by(() => {
    // Use universal domain detector — catches all domains worldwide, not just http/https
    const domains = detectDomains(content);
    return domains.find(d => !d.suppressed) ?? null;
  });
  const detectedUrl = $derived(detectedDomain?.url ?? null);
  const detectedRawUrl = $derived(detectedDomain?.raw ?? null);

  $effect(() => {
    const url = detectedUrl;
    const allowPreview = $privacySettingsStore.linkPreviews;
    const seq = ++linkPreviewSeq;
    if (linkPreviewDebounce) {
      clearTimeout(linkPreviewDebounce);
      linkPreviewDebounce = null;
    }
    if (!allowPreview || !url || url === dismissedUrl) {
      linkPreview = null;
      linkPreviewLoading = false;
      return;
    }
    linkPreviewLoading = true;
    linkPreviewDebounce = setTimeout(() => {
      linkPreviewDebounce = null;
      let timer: ReturnType<typeof setTimeout> | null = null;
      const timeoutPromise = new Promise<never>((_, reject) => {
        timer = setTimeout(() => reject(new Error('link preview timeout')), 5000);
      });
      Promise.race([privacyToolsApi.fetchLinkPreview(url), timeoutPromise])
        .then((res) => {
          if (seq !== linkPreviewSeq || detectedUrl !== url) return;
          if (res && res.isSafe !== false && (res.title || res.description || res.image)) {
            linkPreview = res;
          } else {
            linkPreview = null;
          }
        })
        .catch(() => {
          if (seq !== linkPreviewSeq) return;
          linkPreview = null;
        })
        .finally(() => {
          if (timer !== null) {
            clearTimeout(timer);
            timer = null;
          }
          if (seq === linkPreviewSeq) {
            linkPreviewLoading = false;
          }
        });
    }, 350);
  });

  function dismissLinkPreview() {
    if (detectedUrl) {
      dismissedUrl = detectedUrl;
    }
    linkPreview = null;
    linkPreviewEnabled = false;
  }

  // Voice recording state
  let mediaRecorder = $state<MediaRecorder | null>(null);
  let audioChunks = $state<Blob[]>([]);
  let isRecordingVoice = $state(false);
  let voiceDuration = $state(0);
  let voiceInterval: ReturnType<typeof setInterval> | null = null;

  let activeTrackedChannel = $state('');

  function inferMime(fileName: string): string | null {
    const ext = fileName.split('.').pop()?.toLowerCase();
    switch (ext) {
      case 'png': return 'image/png';
      case 'jpg':
      case 'jpeg': return 'image/jpeg';
      case 'gif': return 'image/gif';
      case 'webp': return 'image/webp';
      case 'bmp': return 'image/bmp';
      case 'svg': return 'image/svg+xml';
      case 'mp4': return 'video/mp4';
      case 'webm': return 'video/webm';
      case 'mov': return 'video/quicktime';
      case 'mkv': return 'video/x-matroska';
      case 'mp3': return 'audio/mpeg';
      case 'wav': return 'audio/wav';
      case 'ogg': return 'audio/ogg';
      case 'm4a': return 'audio/mp4';
      case 'flac': return 'audio/flac';
      case 'pdf': return 'application/pdf';
      default: return null;
    }
  }

  let typingTimer: ReturnType<typeof setTimeout> | null = null;
  let typingSent = false;

  function stopTypingNow(chId: string) {
    if (typingTimer) {
      clearTimeout(typingTimer);
      typingTimer = null;
    }
    if (typingSent && chId) {
      typingSent = false;
      presenceApi.setTyping({ channelId: chId, isTyping: false }).catch(() => {});
    }
  }

  function syncDraft() {
    if (channelId) {
      draftStore.setDraft(channelId, content, ui.replyTo, pendingFiles);
    }
  }

  // Load / Switch draft when channelId changes
  $effect(() => {
    const nextChannel = channelId;
    if (nextChannel !== activeTrackedChannel) {
      // 1. Cancel any active voice recording silently and save draft for leaving channel
      cancelVoiceRecording(true);
      if (activeTrackedChannel) {
        draftStore.setDraft(activeTrackedChannel, content, ui.replyTo, pendingFiles);
        stopTypingNow(activeTrackedChannel);
      }

      // 2. Load draft for the channel we are entering
      activeTrackedChannel = nextChannel;
      uploadMenuOpen = false;
      pickerOpen = false;
      gifPickerOpen = false;
      mentionDismissed = false;
      slashDismissed = false;
      if (nextChannel) {
        const draft = draftStore.getDraft(nextChannel);
        content = draft?.content ?? '';
        cursorPos = content.length;
        pendingFiles = draft?.files ? [...draft.files] : [];
        if (draft?.replyTo) {
          uiStore.setReplyTo(draft.replyTo);
        } else {
          uiStore.clearReplyIfChannel(nextChannel);
        }
      }

      tick().then(() => {
        resizeTextarea();
      });
    }
  });

  function handleDroppedPaths(event: Event) {
    const paths = (event as CustomEvent<string[]>).detail;
    if (!paths?.length || uploading) return;
    void uploadPaths(paths).then(() => textareaEl?.focus());
  }
  onMount(() => window.addEventListener('ldchat:files-dropped', handleDroppedPaths));
  onDestroy(() => window.removeEventListener('ldchat:files-dropped', handleDroppedPaths));

  onMount(() => {
    function handleOutsidePointerDown(e: PointerEvent) {
      const target = e.target as HTMLElement | null;
      if (!target) return;
      if (uploadMenuOpen && !target.closest('.veil-upload-wrap')) {
        uploadMenuOpen = false;
      }
      if (pickerOpen && !target.closest('.veil-eg-wrap') && !target.closest('.veil-eg-picker')) {
        pickerOpen = false;
      }
      if (gifPickerOpen && !target.closest('.veil-send-wrap') && !target.closest('.gif-picker-root')) {
        gifPickerOpen = false;
      }
      if (mentionOpen && !target.closest('.veil-mention-menu') && !target.closest('.veil-message-textarea')) {
        mentionDismissed = true;
      }
      if (slashOpen && !target.closest('.veil-slash-menu') && !target.closest('.veil-message-textarea')) {
        slashDismissed = true;
      }
    }
    window.addEventListener('pointerdown', handleOutsidePointerDown);
    return () => {
      window.removeEventListener('pointerdown', handleOutsidePointerDown);
    };
  });

  let inputDestroyed = false;
  let recordingStream: MediaStream | null = null;
  let startingVoice = false;
  let recordingGen = 0;

  onDestroy(() => {
    inputDestroyed = true;
    cancelVoiceRecording(true);
    if (recordingStream) {
      recordingStream.getTracks().forEach((t) => t.stop());
      recordingStream = null;
    }
    if (typingTimer) {
      clearTimeout(typingTimer);
      typingTimer = null;
    }
    if (linkPreviewDebounce) {
      clearTimeout(linkPreviewDebounce);
      linkPreviewDebounce = null;
    }
    if (activeTrackedChannel) {
      draftStore.setDraft(activeTrackedChannel, content, ui.replyTo, pendingFiles);
      stopTypingNow(activeTrackedChannel);
    }
  });

  interface UploadKind {
    id: string;
    label: string;
    icon: IconName;
    filters: DialogFilter[];
  }

  const UPLOAD_KINDS: UploadKind[] = [
    { id: 'file', label: 'Dosya', icon: 'upload', filters: [{ name: 'Tüm dosyalar', extensions: ['*'] }] },
    { id: 'image', label: 'Fotoğraf', icon: 'camera', filters: [{ name: 'Görseller', extensions: ['png', 'jpg', 'jpeg', 'gif', 'webp', 'bmp'] }] },
    { id: 'video', label: 'Video', icon: 'screen', filters: [{ name: 'Videolar', extensions: ['mp4', 'webm', 'mov', 'mkv'] }] },
    { id: 'audio', label: 'Ses', icon: 'mic', filters: [{ name: 'Ses kayıtları', extensions: ['mp3', 'wav', 'ogg', 'm4a', 'flac'] }] },
  ];

  function sendTyping() {
    if (!channelId) return;
    if (!$privacySettingsStore.showTypingIndicator) {
      if (typingSent) stopTypingNow(channelId);
      return;
    }
    if (typingTimer) clearTimeout(typingTimer);
    if (!typingSent) {
      typingSent = true;
      presenceApi.setTyping({ channelId, isTyping: true }).catch(() => {});
    }
    typingTimer = setTimeout(() => {
      typingSent = false;
      presenceApi.setTyping({ channelId, isTyping: false }).catch(() => {});
    }, 3000);
  }

  async function send() {
    const trimmed = content.trim();
    if ((!trimmed && pendingFiles.length === 0) || sending || uploading) return;

    // ── Link Gönderme Yetki Kontrolü ─────────────────────────────────────────
    // embed_links izni yoksa (DM dışı kanallarda), hiçbir domain/URL gönderilemez.
    // Bu, reklam, virüs, sponsor ve dolandırıcılık linklerini sistematik olarak engeller.
    const canEmbedLinks = perms.isOwner || perms.has('embed_links');
    if (!canEmbedLinks && containsUnsuppressedLink(trimmed)) {
      toastStore.error('Bu kanalda bağlantı gönderme yetkiniz yok. Bağlantılar reklam, virüs veya dolandırıcılık içerebileceğinden yönetici tarafından kısıtlanmıştır.');
      return;
    }

    sending = true;
    const prev = content;
    const files = pendingFiles;
    const replyTarget = ui.replyTo && ui.replyTo.channelId === channelId ? ui.replyTo : null;
    if (linkPreviewDebounce) {
      clearTimeout(linkPreviewDebounce);
      linkPreviewDebounce = null;
    }
    let messageToSend = trimmed;
    const rawTarget = detectedRawUrl ?? detectedUrl;
    if (rawTarget && !linkPreviewEnabled && !messageToSend.includes(`<${rawTarget}>`)) {
      messageToSend = messageToSend.replace(rawTarget, `<${rawTarget}>`);
    }

    pendingFiles = [];
    content = '';
    linkPreview = null;
    dismissedUrl = null;
    linkPreviewEnabled = true;
    syncDraft();
    resetTextareaHeight();
    textareaEl?.focus();
    stopTypingNow(channelId);

    try {
      const attachments: Message['attachments'] = files.map(f => ({
        fileId: f.fileId,
        r2Key: f.r2Key,
        sizeBytes: f.sizeBytes,
        contentKeyCiphertext: null,
        mimeTypeHint: f.mimeTypeHint,
        fileName: f.name,
      }));
      await messageStore.sendMessage(channelId, messageToSend, replyTarget?.messageId, attachments);
      draftStore.clearDraft(channelId);
      uiStore.setReplyTo(null);
    } catch (err) {
      const errorMsg = String(err);
      if (isAmbiguousSendTimeout(err)) {
        // Backend may still have delivered the encrypted row before the HTTP response
        // arrived. Never re-fill the composer and trigger a duplicate send; sync instead.
        toastStore.warn(
          'Sunucu yanıtı gecikti — mesaj iletilmiş olabilir. Çift gönderimi önlemek için sohbeti yenileyin veya baloncuktan yeniden deneyin.'
        );
        void messageStore.syncChannel(channelId);
      } else {
        // A definite failure restores the previous draft ONLY while the composer is
        // still empty, never overwriting text typed after pressing Enter.
        const draftUnchanged = content.trim() === '' && pendingFiles.length === 0;
        if (draftUnchanged) {
          content = prev;
          pendingFiles = files;
          syncDraft();
        }
        if (errorMsg.includes('Kullanıcının genel anahtarı henüz kayıtlı değil')) {
          toastStore.error('Karşının anahtarı henüz senkronize edilmemiş. Karşı taraf uygulamayı açtığında otomatik düzelecek.');
        } else if (errorMsg.includes('Mesaj çok uzun')) {
          toastStore.error('Mesaj çok uzun. En fazla 4000 karakter gönderebilirsiniz.');
        } else if (errorMsg.includes('Mesaj içeriği veya dosya eklenmelidir')) {
          toastStore.error('Mesaj içeriği boş olamaz.');
        } else {
          toastStore.error('Mesaj gönderilemedi. Yeniden deneniyor...');
        }
      }
    } finally {
      sending = false;
      await tick();
      textareaEl?.focus();
      requestAnimationFrame(() => textareaEl?.focus());
    }
  }

  async function editLastOwnMessage() {
    const list = $messageStore.byChannel[channelId] ?? [];
    const myId = auth.identity?.id;
    const lastOwn = [...list]
      .reverse()
      .find(m => !m.deletedAt && (m.senderId === myId || m.isOwn || m.senderId === 'self'));
    const hasAtt = !!(lastOwn && Array.isArray((lastOwn as any).attachments) && (lastOwn as any).attachments.length > 0);
    if (!lastOwn || (!lastOwn.content && !hasAtt)) return;
    try {
      const next = await uiStore.promptInput('Mesajı düzenle:', {
        title: 'Son Mesajı Düzenle',
        confirmLabel: 'Kaydet',
        defaultValue: lastOwn.content ?? '',
      });
      if (next === null || next.trim() === (lastOwn.content ?? '')) return;
      const edited = await messageApi.edit(lastOwn.id, next.trim());
      messageStore.patchMessage(channelId, lastOwn.id, {
        content: edited.content,
        editedAt: edited.editedAt,
      });
      toastStore.success('Mesaj düzenlendi.');
    } catch {
      toastStore.error('Mesaj düzenlenemedi.');
    } finally {
      void tick().then(() => textareaEl?.focus());
    }
  }

  function completeMention(name: string): void {
    const tok = mentionToken;
    const inserted = `@${name} `;
    let nextPos: number;
    if (tok) {
      content = `${content.slice(0, tok.start)}${inserted}${content.slice(tok.end)}`;
      nextPos = tok.start + inserted.length;
    } else {
      content = content.replace(/(^|\s)@([^\s@]{0,40})$/, (_m, lead) => `${lead}${inserted}`);
      nextPos = content.length;
    }
    cursorPos = nextPos;
    mentionDismissed = true;
    void tick().then(() => {
      textareaEl?.focus();
      textareaEl?.setSelectionRange(nextPos, nextPos);
      resizeTextarea();
      syncDraft();
    });
  }

  function onKeydown(e: KeyboardEvent) {
    if (mentionOpen) {
      if (e.key === 'ArrowDown' && mentionMatches.length > 0) {
        e.preventDefault();
        mentionIndex = (mentionActiveIndex + 1) % mentionMatches.length;
        return;
      }
      if (e.key === 'ArrowUp' && mentionMatches.length > 0) {
        e.preventDefault();
        mentionIndex = (mentionActiveIndex - 1 + mentionMatches.length) % mentionMatches.length;
        return;
      }
      if ((e.key === 'Enter' || e.key === 'Tab') && mentionMatches.length > 0) {
        e.preventDefault();
        completeMention(mentionMatches[mentionActiveIndex].username);
        return;
      }
      if (e.key === 'Escape' || e.key === ' ') {
        if (e.key === 'Escape') e.preventDefault();
        mentionDismissed = true;
        return;
      }
    }
    if (slashOpen) {
      if (e.key === 'ArrowDown' && slashMatches.length > 0) {
        e.preventDefault();
        slashIndex = (slashActiveIndex + 1) % slashMatches.length;
        return;
      }
      if (e.key === 'ArrowUp' && slashMatches.length > 0) {
        e.preventDefault();
        slashIndex = (slashActiveIndex - 1 + slashMatches.length) % slashMatches.length;
        return;
      }
      if ((e.key === 'Enter' || e.key === 'Tab') && slashMatches.length > 0) {
        e.preventDefault();
        completeCommand(slashMatches[slashActiveIndex]);
        return;
      }
      if (e.key === 'Escape') {
        e.preventDefault();
        slashDismissed = true;
        return;
      }
    }

    if (e.key === 'Enter' && !e.shiftKey) {
      e.preventDefault();
      send();
    } else if (e.key === 'Escape') {
      if (gifPickerOpen) {
        e.preventDefault();
        gifPickerOpen = false;
      } else if (uploadMenuOpen) {
        e.preventDefault();
        uploadMenuOpen = false;
      } else if (pickerOpen) {
        e.preventDefault();
        pickerOpen = false;
      } else if (ui.replyTo) {
        e.preventDefault();
        uiStore.setReplyTo(null);
        syncDraft();
      }
    } else if (e.key === 'ArrowUp' && content === '' && pendingFiles.length === 0) {
      e.preventDefault();
      void editLastOwnMessage();
    }
  }

  function resetTextareaHeight() {
    if (!textareaEl) return;
    textareaEl.style.height = '';
    textareaEl.style.overflowY = 'hidden';
  }

  function resizeTextarea() {
    if (!textareaEl) return;
    if (content.length === 0 && textareaEl.value.length === 0) {
      resetTextareaHeight();
      return;
    }
    const maxHeight = Math.min(Math.round(window.innerHeight * 0.4), 320);
    textareaEl.style.height = 'auto';
    const nextHeight = Math.min(textareaEl.scrollHeight, maxHeight);
    textareaEl.style.height = `${nextHeight}px`;
    textareaEl.style.overflowY = textareaEl.scrollHeight > maxHeight ? 'auto' : 'hidden';
  }

  // Keep textarea height strictly synced with reactive `content` changes
  // (message send clear, draft clear/restore, channel switch, emoji/GIF insert).
  $effect(() => {
    const value = content;
    const el = textareaEl;
    if (!el) return;
    if (value.length === 0) {
      el.style.height = '';
      el.style.overflowY = 'hidden';
      return;
    }
    void tick().then(() => {
      if (textareaEl === el) {
        resizeTextarea();
      }
    });
  });

  function onInput() {
    updateCursorPos();
    mentionDismissed = false;
    mentionIndex = 0;
    resizeTextarea();
    syncDraft();
    if (content.trim().length > 0) {
      sendTyping();
    } else if (typingSent) {
      stopTypingNow(channelId);
    }
  }

  async function onPaste(e: ClipboardEvent) {
    const imgFile = extractImageFromClipboard(e);
    if (imgFile) {
      e.preventDefault();
      uploading = true;
      try {
        const arrayBuf = await imgFile.arrayBuffer();
        const bytes = new Uint8Array(arrayBuf);
        const fileName = imgFile.name || `clipboard-${Date.now()}.png`;
        const mimeTypeHint = inferMime(fileName) || imgFile.type || 'image/png';
        const info = await fileApi.uploadBytes({ bytes, channelId, fileName, mimeTypeHint });
        pendingFiles = [
          ...pendingFiles,
          {
            name: fileName,
            fileId: info.fileId,
            r2Key: info.r2Key ?? '',
            sizeBytes: info.sizeBytes,
            mimeTypeHint,
          },
        ];
        syncDraft();
        toastStore.success('Pano görseli eklendi.');
      } catch {
        toastStore.error('Pano görseli yüklenemedi.');
      } finally {
        uploading = false;
      }
      return;
    }

    // Normal text paste: let native paste happen, then resize & sync
    setTimeout(() => {
      resizeTextarea();
      syncDraft();
      if (content.trim().length > 0) {
        sendTyping();
      }
    }, 10);
  }

  async function pickFiles(kind: (typeof UPLOAD_KINDS)[number]) {
    if (uploading) return;
    uploadMenuOpen = false;
    const selected = await open({
      title: kind.label === 'Dosya' ? 'Dosya seç' : `${kind.label} seç`,
      multiple: true,
      filters: kind.filters,
    });
    if (!selected) return;
    const paths = Array.isArray(selected) ? selected : [selected];
    await uploadPaths(paths);
  }

  const MAX_UPLOAD_BYTES = 25 * 1024 * 1024; // 25 MB — mirrors server-side MAX_FILE_SIZE

  function isTooLargeError(err: unknown): boolean {
    const msg = String(err);
    return msg.includes('FileTooLarge') || msg.includes('çok büyük');
  }

  function reportUploadOutcome(uploadedCount: number, skipped: string[], failedNames: string[]) {
    if (uploadedCount > 0) {
      toastStore.success(`${uploadedCount} dosya eklendi.`);
    }
    if (skipped.length > 0) {
      toastStore.warning(`Boyut sınırı aşıldı: ${skipped.join(', ')}`);
    }
    if (failedNames.length > 0) {
      toastStore.error(`Yüklenemedi: ${failedNames.join(', ')}`);
    }
  }

  async function uploadPaths(paths: string[]) {
    uploading = true;
    const skipped: string[] = [];
    const failedNames: string[] = [];
    let uploadedCount = 0;
    try {
      for (const path of paths) {
        const fileName = path.split(/[\\/]/).pop() ?? 'dosya';
        try {
          const mimeTypeHint = inferMime(fileName);
          const info = await fileApi.upload({ path, channelId, fileName, mimeTypeHint });
          pendingFiles = [
            ...pendingFiles,
            {
              name: fileName,
              fileId: info.fileId,
              r2Key: info.r2Key ?? '',
              sizeBytes: info.sizeBytes,
              mimeTypeHint,
            },
          ];
          uploadedCount++;
        } catch (err) {
          // Server-side MAX_FILE_SIZE backstop surfaces as FileTooLarge
          if (isTooLargeError(err)) {
            skipped.push(fileName);
          } else {
            failedNames.push(fileName);
          }
        }
      }
      syncDraft();
      reportUploadOutcome(uploadedCount, skipped, failedNames);
      if (paths.length > 0 && !content.trim()) textareaEl?.focus();
    } finally {
      uploading = false;
      textareaEl?.focus();
    }
  }

  async function onDrop(e: DragEvent) {
    e.preventDefault();
    const files = e.dataTransfer?.files;
    if (!files?.length) return;
    uploading = true;
    const skipped: string[] = [];
    const failedNames: string[] = [];
    let uploadedCount = 0;
    try {
      for (let i = 0; i < files.length; i++) {
        const f = files[i];
        // Client-side size guard — reject before any upload attempt
        if (f.size > MAX_UPLOAD_BYTES) {
          skipped.push(f.name || 'dosya');
          continue;
        }
        try {
          const p = (f as File & { path?: string }).path;
          if (p && typeof p === 'string' && p.length > 0) {
            const fileName = p.split(/[\\/]/).pop() ?? f.name ?? 'dosya';
            const mimeTypeHint = inferMime(fileName) || f.type || null;
            const info = await fileApi.upload({ path: p, channelId, fileName, mimeTypeHint });
            pendingFiles = [
              ...pendingFiles,
              {
                name: fileName,
                fileId: info.fileId,
                r2Key: info.r2Key ?? '',
                sizeBytes: info.sizeBytes,
                mimeTypeHint,
              },
            ];
          } else {
            const arrayBuf = await f.arrayBuffer();
            const bytes = new Uint8Array(arrayBuf);
            const fileName = f.name || `dosya-${Date.now()}`;
            const mimeTypeHint = inferMime(fileName) || f.type || null;
            const info = await fileApi.uploadBytes({ bytes, channelId, fileName, mimeTypeHint });
            pendingFiles = [
              ...pendingFiles,
              {
                name: fileName,
                fileId: info.fileId,
                r2Key: info.r2Key ?? '',
                sizeBytes: info.sizeBytes,
                mimeTypeHint,
              },
            ];
          }
          uploadedCount++;
        } catch (err) {
          const fileName = f.name || 'dosya';
          if (isTooLargeError(err)) {
            skipped.push(fileName);
          } else {
            failedNames.push(fileName);
          }
        }
      }
      syncDraft();
      reportUploadOutcome(uploadedCount, skipped, failedNames);
      if (!content.trim()) textareaEl?.focus();
    } finally {
      uploading = false;
      textareaEl?.focus();
    }
  }

  async function startVoiceRecording() {
    if (isRecordingVoice || startingVoice || uploading || inputDestroyed) return;
    startingVoice = true;
    const gen = ++recordingGen;
    const targetChannelId = channelId;
    try {
      const stream = await navigator.mediaDevices.getUserMedia({ audio: true });
      if (inputDestroyed || gen !== recordingGen || channelId !== targetChannelId) {
        stream.getTracks().forEach((t) => t.stop());
        return;
      }
      recordingStream = stream;
      audioChunks = [];
      const mimeType = MediaRecorder.isTypeSupported('audio/webm')
        ? 'audio/webm'
        : MediaRecorder.isTypeSupported('audio/mp4')
        ? 'audio/mp4'
        : 'audio/ogg';
      const recorder = new MediaRecorder(stream, { mimeType });
      recorder.ondataavailable = (e) => {
        if (gen !== recordingGen) return;
        if (e.data && e.data.size > 0) {
          audioChunks.push(e.data);
        }
      };
      recorder.onstop = async () => {
        stream.getTracks().forEach((t) => t.stop());
        if (recordingStream === stream) recordingStream = null;
        if (voiceInterval) {
          clearInterval(voiceInterval);
          voiceInterval = null;
        }
        if (inputDestroyed || gen !== recordingGen || channelId !== targetChannelId || audioChunks.length === 0) {
          audioChunks = [];
          return;
        }
        const blob = new Blob(audioChunks, { type: mimeType });
        audioChunks = [];
        uploading = true;
        try {
          const arrayBuf = await blob.arrayBuffer();
          if (inputDestroyed || gen !== recordingGen || channelId !== targetChannelId) return;
          const bytes = new Uint8Array(arrayBuf);
          const ext = mimeType.includes('webm') ? 'webm' : mimeType.includes('mp4') ? 'mp4' : 'ogg';
          const fileName = `ses-kaydi-${Date.now()}.${ext}`;
          const info = await fileApi.uploadBytes({
            bytes,
            channelId: targetChannelId,
            fileName,
            mimeTypeHint: mimeType,
          });
          if (inputDestroyed || gen !== recordingGen || channelId !== targetChannelId) return;
          pendingFiles = [
            ...pendingFiles,
            {
              name: fileName,
              fileId: info.fileId,
              r2Key: info.r2Key ?? '',
              sizeBytes: info.sizeBytes,
              mimeTypeHint: mimeType,
            },
          ];
          syncDraft();
          toastStore.success('Ses kaydı eklendi — oynatıp sonra Gönder ile iletebilirsin.');
        } catch {
          if (!inputDestroyed && gen === recordingGen && channelId === targetChannelId) {
            toastStore.error('Ses kaydı yüklenemedi.');
          }
          return;
        } finally {
          uploading = false;
        }
      };
      mediaRecorder = recorder;
      recorder.start(250);
      isRecordingVoice = true;
      voiceDuration = 0;
      voiceInterval = setInterval(() => {
        voiceDuration += 1;
      }, 1000);
    } catch {
      if (!inputDestroyed && gen === recordingGen) {
        toastStore.error('Mikrofon erişimi sağlanamadı.');
      }
    } finally {
      startingVoice = false;
    }
  }

  function stopVoiceRecording() {
    if (mediaRecorder && mediaRecorder.state !== 'inactive') {
      mediaRecorder.stop();
    }
    isRecordingVoice = false;
    if (voiceInterval) {
      clearInterval(voiceInterval);
      voiceInterval = null;
    }
  }

  function cancelVoiceRecording(silent = false) {
    const wasActive = Boolean(isRecordingVoice || startingVoice || mediaRecorder || recordingStream);
    recordingGen++;
    startingVoice = false;
    if (mediaRecorder) {
      const rec = mediaRecorder;
      mediaRecorder = null;
      rec.ondataavailable = null;
      rec.onstop = () => {
        rec.stream?.getTracks().forEach((t) => t.stop());
      };
      if (rec.state !== 'inactive') {
        try { rec.stop(); } catch { /* best effort */ }
      }
      rec.stream?.getTracks().forEach((t) => t.stop());
    }
    if (recordingStream) {
      recordingStream.getTracks().forEach((t) => t.stop());
      recordingStream = null;
    }
    audioChunks = [];
    isRecordingVoice = false;
    if (voiceInterval) {
      clearInterval(voiceInterval);
      voiceInterval = null;
    }
    if (!silent && wasActive) {
      toastStore.info('Ses kaydı iptal edildi.');
    }
  }

  function formatDuration(sec: number): string {
    const m = Math.floor(sec / 60);
    const s = sec % 60;
    return `${m.toString().padStart(2, '0')}:${s.toString().padStart(2, '0')}`;
  }

  function insertEmoji(emoji: string) {
    content = `${content}${emoji}`;
    textareaEl?.focus();
    syncDraft();
    sendTyping();
  }

  function insertGif(gif: GifResult) {
    content = `${content}![${gif.title || 'gif'}](${gif.url})`;
    pickerOpen = false;
    textareaEl?.focus();
    syncDraft();
    sendTyping();
  }

  async function pickGif(gif: GiphyGif) {
    gifPickerOpen = false;
    try {
      await messageStore.sendMessage(channelId, gif.fullUrl);
    } catch {
      toastStore.error('GIF gönderilemedi.');
    } finally {
      void tick().then(() => textareaEl?.focus());
    }
  }

  function removePending(index: number) {
    pendingFiles = pendingFiles.filter((_, i) => i !== index);
    syncDraft();
  }

  function formatBytes(bytes: number): string {
    if (bytes < 1024) return `${bytes} B`;
    if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
    return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  }

  const perms = $derived($permissionsStore);
  const canSend = $derived(perms.isOwner || perms.has('send_messages'));
  const canAttach = $derived(perms.isOwner || perms.has('attach_files'));
  const isTimedOut = $derived(perms.isTimedOut);
  const timeoutSeconds = $derived(perms.timeoutRemainingSeconds);

  // ── Rich Character Counter & Animated Radial Ring ────────────────────────
  const MAX_CHAR_LIMIT = 4000;
  const charCount = $derived(content.length);
  const charPercent = $derived(Math.min(100, (charCount / MAX_CHAR_LIMIT) * 100));
  const remainingChars = $derived(MAX_CHAR_LIMIT - charCount);
  const ringRadius = 7.5;
  const ringCircumference = 2 * Math.PI * ringRadius; // ~47.12
  const strokeDashoffset = $derived(
    ringCircumference - (charPercent / 100) * ringCircumference
  );

  const counterLevel = $derived.by<'normal' | 'notice' | 'warning' | 'critical'>(() => {
    if (charCount >= 3900) return 'critical';
    if (charCount >= 3400) return 'warning';
    if (charCount >= 2500) return 'notice';
    return 'normal';
  });
  const showCharCounter = $derived((charCount > 0 || inputFocused) && !isRecordingVoice);
</script>

{#if isTimedOut}
  <div class="veil-message-box veil-message-box-locked timeout" role="alert">
    <Icon name="moon" size={18} />
    <span class="locked-text">
      Bu toplulukta susturuldunuz. Kalan süre: <strong>{formatTimeoutRemaining(timeoutSeconds)}</strong>
    </span>
  </div>
{:else if !canSend}
  <div class="veil-message-box veil-message-box-locked" role="alert">
    <Icon name="lock" size={18} />
    <span class="locked-text">Bu kanala mesaj gönderme iznin yok</span>
  </div>
{:else}
<div class="veil-composer-root">
  {#if (ui.replyTo && ui.replyTo.channelId === channelId) || pendingFiles.length > 0 || (detectedUrl && dismissedUrl !== detectedUrl && (linkPreview || linkPreviewLoading))}
    <div class="veil-composer-stack">
      {#if ui.replyTo && ui.replyTo.channelId === channelId}
        <div class="veil-reply-target">
          <span class="veil-reply-arrow">↩</span>
          <span class="veil-reply-meta">
            <span class="veil-reply-author">{ui.replyTo.author}</span>
            <span class="veil-reply-snippet">{ui.replyTo.content || 'Mesaj'}</span>
          </span>
          <button
            type="button"
            class="btn-icon veil-reply-cancel"
            aria-label="Yanıtı iptal et"
            title="Yanıtı iptal et"
            onclick={() => uiStore.setReplyTo(null)}
          >
            <Icon name="x" size={13} />
          </button>
        </div>
      {/if}

      {#if pendingFiles.length > 0}
        <div class="veil-pending-files" aria-label="Bekleyen dosyalar">
          {#each pendingFiles as file, i (file.fileId)}
            <span class="veil-pending-file" title={file.name}>
              <Icon name="upload" size={12} />
              <span class="veil-pending-name">{file.name}</span>
              <span class="veil-pending-size">{formatBytes(file.sizeBytes)}</span>
              <button
                type="button"
                class="btn-icon veil-pending-remove"
                aria-label="Dosyayı kaldır"
                onclick={() => removePending(i)}
              >
                <Icon name="x" size={12} />
              </button>
            </span>
          {/each}
        </div>
      {/if}

      {#if detectedUrl && dismissedUrl !== detectedUrl && (linkPreview || linkPreviewLoading)}
        <div class="veil-composer-link-preview" role="region" aria-label="Bağlantı önizleme çubuğu">
          <div class="veil-clp-info">
            {#if linkPreview?.image}
              <img src={linkPreview.image} alt="" class="veil-clp-thumb" />
            {:else}
              <div class="veil-clp-icon">
                <Icon name="link" size={14} />
              </div>
            {/if}
            <div class="veil-clp-text">
              <span class="veil-clp-title">{linkPreview?.title || detectedUrl}</span>
              <span class="veil-clp-domain">{linkPreview?.siteName || 'Web Bağlantısı'}</span>
            </div>
          </div>
          <div class="veil-clp-controls">
            <label class="veil-clp-toggle" title="Önizlemeyi aç / kapat">
              <input
                type="checkbox"
                checked={linkPreviewEnabled}
                onchange={(e) => (linkPreviewEnabled = (e.currentTarget as HTMLInputElement).checked)}
              />
              <span class="veil-clp-toggle-label">{linkPreviewEnabled ? 'Önizleme Açık' : 'Önizleme Kapalı'}</span>
            </label>
            <button
              type="button"
              class="btn-icon veil-clp-close"
              onclick={dismissLinkPreview}
              title="Önizlemeyi kaldır"
              aria-label="Önizlemeyi kaldır"
            >
              <Icon name="x" size={13} />
            </button>
          </div>
        </div>
      {/if}
    </div>
  {/if}

<div class="veil-message-box" role="form" aria-label="Mesaj gir">
  {#if slashOpen}
    <div class="veil-slash-menu" role="listbox" aria-label="Eğik çizgi komutları">
      {#if slashLoading && slashMatches.length === 0}
        <div class="veil-slash-state">
          <span class="veil-spinner veil-spinner-sm" aria-hidden="true"></span>
          Komutlar yükleniyor…
        </div>
      {:else if slashError && slashCommands.length === 0}
        <div class="veil-slash-state">Bot komutları alınamadı.</div>
      {:else if slashMatches.length === 0}
        <div class="veil-slash-state">
          {slashQuery ? `"/${slashQuery}" ile eşleşen komut yok.` : 'Bu sunucuda kayıtlı bot komutu yok.'}
        </div>
      {:else}
        {#each slashMatches as command, i (command.id)}
          <button
            type="button"
            role="option"
            aria-selected={i === slashActiveIndex}
            class="veil-slash-item"
            class:active={i === slashActiveIndex}
            onmouseenter={() => (slashIndex = i)}
            onclick={() => completeCommand(command)}
          >
            <span class="veil-slash-row">
              <span class="veil-slash-name">/{command.name}</span>
              {#if command.optionsHint}
                <span class="veil-slash-options">{command.optionsHint}</span>
              {/if}
            </span>
            <span class="veil-slash-desc">{command.description || 'Açıklama yok'}</span>
            <span class="veil-slash-bot">
              <span class="veil-bot-badge">BOT</span>
              {command.botName}
            </span>
          </button>
        {/each}
      {/if}
    </div>
  {/if}

  <div class="veil-upload-wrap">
    <button
      class="veil-attach-circle-btn"
      title={canAttach ? 'Dosya ekle' : 'Dosya ekleme izniniz yok'}
      aria-label="Dosya ekle"
      aria-expanded={uploadMenuOpen}
      disabled={uploading || !canAttach}
      onclick={() => { if (canAttach) uploadMenuOpen = !uploadMenuOpen; }}
    >
      {#if uploading}
        <div class="veil-spinner veil-spinner-sm" aria-hidden="true"></div>
      {:else}
        <Icon name="plus" size={15} />
      {/if}
    </button>
    {#if uploadMenuOpen}
      <div class="veil-upload-menu veil-pop-in" role="menu" aria-label="Eklenecek tür">
        {#each UPLOAD_KINDS as kind (kind.id)}
          <button type="button" role="menuitem" onclick={() => pickFiles(kind)}>
            <Icon name={kind.icon} size={15} />
            {kind.label}
          </button>
        {/each}
      </div>
    {/if}
  </div>

  {#if mentionOpen}
    <div class="veil-mention-menu" role="listbox" aria-label="Etiketleme önerileri">
      {#if mentionMatches.length === 0}
        <div class="veil-mention-empty">{mentionLoading ? 'Üyeler yükleniyor…' : 'Eşleşen üye yok'}</div>
      {:else}
        {#each mentionMatches as item, i (item.id)}
          <button
            type="button"
            role="option"
            aria-selected={i === mentionActiveIndex}
            class="veil-mention-item"
            class:active={i === mentionActiveIndex}
            onmousedown={(e) => { e.preventDefault(); completeMention(item.username); }}
          >
            {#if item.special}
              <span class="veil-mention-special">@</span>
            {:else}
              <Avatar name={item.name} size="sm" hash={item.avatarHash} presence={item.online ? 'online' : 'offline'} />
            {/if}
            <span class="veil-mention-text">
              <b>{item.special ? `@${item.username}` : item.name}</b>
              <small>{item.special ? (item.username === 'everyone' ? 'Bu kanaldaki tüm üyelere bildirim gönderir' : 'Şu anda çevrimiçi olan üyelere bildirim gönderir') : `@${item.username}`}</small>
            </span>
            {#if !item.special && item.online}<span class="veil-mention-dot"></span>{/if}
          </button>
        {/each}
      {/if}
    </div>
  {/if}

  {#if isRecordingVoice}
    <div class="veil-voice-recording-bar" role="region" aria-label="Ses kaydı yapılıyor">
      <div class="veil-recording-pulse" aria-hidden="true"></div>
      <span class="veil-recording-time">{formatDuration(voiceDuration)}</span>
      <span class="veil-recording-label">Ses kaydediliyor…</span>
      <button
        type="button"
        class="btn-icon veil-voice-cancel-btn"
        title="Kaydı iptal et"
        aria-label="Kaydı iptal et"
        onclick={() => cancelVoiceRecording(false)}
      >
        <Icon name="trash" size={16} />
      </button>
      <button
        type="button"
        class="btn-send veil-voice-stop-btn"
        title="Kaydı tamamla ve ekle"
        aria-label="Kaydı tamamla"
        onclick={stopVoiceRecording}
      >
        <Icon name="check" size={16} />
      </button>
    </div>
  {:else}
    <textarea
      bind:this={textareaEl}
      bind:value={content}
      class="veil-message-textarea"
      {placeholder}
      rows={1}
      aria-label="Mesaj içeriği"
      aria-multiline="true"
      maxlength={4000}
      onkeydown={onKeydown}
      oninput={onInput}
      onclick={updateCursorPos}
      onkeyup={updateCursorPos}
      onpaste={onPaste}
      ondrop={onDrop}
      onfocus={() => (inputFocused = true)}
      onblur={() => (inputFocused = false)}
    ></textarea>
  {/if}

  <div class="veil-input-actions">
    <!-- Rich Character Counter with Radial Progress Ring -->
    {#if showCharCounter}
      <div
        class="veil-char-counter {counterLevel}"
        role="status"
        aria-label="Karakter sayısı: {charCount} / {MAX_CHAR_LIMIT}"
      >
        <svg class="veil-char-ring" width="19" height="19" viewBox="0 0 20 20" aria-hidden="true">
          <circle
            cx="10"
            cy="10"
            r={ringRadius}
            class="veil-ring-track"
          />
          <circle
            cx="10"
            cy="10"
            r={ringRadius}
            class="veil-ring-progress"
            style="stroke-dasharray: {ringCircumference}; stroke-dashoffset: {strokeDashoffset};"
          />
        </svg>

        <div class="veil-char-tooltip" role="tooltip" aria-hidden="true">
          <div class="veil-char-tooltip-header">
            <span class="veil-char-tooltip-count">{charCount}</span>
            <span class="veil-char-tooltip-slash">/</span>
            <span class="veil-char-tooltip-max">{MAX_CHAR_LIMIT}</span>
          </div>
          <div class="veil-char-tooltip-sub">
            <span class="veil-char-tooltip-remain">{remainingChars} karakter kaldı</span>
            <span class="veil-char-tooltip-percent">%{Math.round((charCount / MAX_CHAR_LIMIT) * 100)}</span>
          </div>
        </div>
      </div>
    {/if}

    {#if !isRecordingVoice}
      <div class="veil-send-wrap">
        <button
          bind:this={gifBtnEl}
          type="button"
          class="veil-gif-btn"
          title="GIF gönder"
          aria-label="GIF seç"
          aria-expanded={gifPickerOpen}
          data-gif-toggle
          onclick={() => {
            const next = !gifPickerOpen;
            gifPickerOpen = next;
            if (next) {
              pickerOpen = false;
              uploadMenuOpen = false;
            }
          }}
        >GIF</button>
        {#if gifPickerOpen}
          {#await loadGifPicker() then { default: GifPicker }}
            <GifPicker
              anchorEl={gifBtnEl}
              onSelect={pickGif}
              onClose={() => (gifPickerOpen = false)}
            />
          {/await}
        {/if}

        <div class="veil-eg-wrap">
          <button
            bind:this={emojiBtnEl}
            class="btn-icon"
            title="Emoji ve GIF"
            aria-label="Emoji ve GIF ekle"
            aria-expanded={pickerOpen}
            data-emoji-toggle
            onclick={() => {
              const next = !pickerOpen;
              pickerOpen = next;
              if (next) {
                gifPickerOpen = false;
                uploadMenuOpen = false;
              }
            }}
          >
            <Icon name="smile" size={17} />
          </button>
          {#if pickerOpen}
            {#await loadEmojiGifPicker() then { default: EmojiGifPicker }}
              <EmojiGifPicker
                anchorEl={emojiBtnEl}
                onPickEmoji={insertEmoji}
                onPickGif={insertGif}
                onClose={() => (pickerOpen = false)}
              />
            {/await}
          {/if}
        </div>

        <button
          class="btn-icon"
          title="Sesli mesaj kaydet"
          aria-label="Sesli mesaj kaydet"
          onclick={startVoiceRecording}
          disabled={uploading || !canAttach}
        >
          <Icon name="mic" size={17} />
        </button>

        {#if content.trim().length > 0 || pendingFiles.length > 0 || sending}
          <button
            class="btn-send"
            onclick={send}
            disabled={sending || uploading}
            aria-label="Mesaj gönder"
            title="Gönder (Enter)"
          >
            {#if sending}
              <div class="veil-spinner" style="width:14px;height:14px;border-width:2px;"></div>
            {:else}
              <Icon name="arrow-right" size={16} />
            {/if}
          </button>
        {/if}
      </div>
    {/if}
  </div>
</div>
{#if slowModeSeconds > 0}
  <div class="veil-composer-slowmode" role="status">
    <Icon name="clock" size={11} />
    <span>Yavaş mod açık ({formatSlowModeLabel(slowModeSeconds)})</span>
  </div>
{/if}
</div>
{/if}

<style>
  .veil-composer-slowmode {
    display: flex;
    align-items: center;
    justify-content: flex-end;
    gap: 4px;
    padding: 0 4px;
    font-size: 11px;
    font-weight: 500;
    color: #9ca3af;
  }
  .veil-composer-root {
    display: flex;
    flex-direction: column;
    gap: 6px;
    position: relative;
  }
  .veil-composer-stack {
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  .veil-pending-files {
    display: flex;
    flex-wrap: wrap;
    gap: var(--space-1);
    padding: 0 2px;
  }
  .veil-pending-file {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    padding: 3px var(--space-2);
    background: var(--veil-bg-elevated);
    border: 1px solid var(--veil-border);
    border-radius: var(--radius-full);
    font-size: var(--text-xs);
    color: var(--veil-text-secondary);
    max-width: 220px;
  }
  .veil-pending-name {
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .veil-pending-size { color: var(--veil-text-muted); flex-shrink: 0; }
  .veil-pending-remove { padding: 1px; }
  .veil-message-box { position: relative; }

  /* ── Eğik çizgi komut menüsü ─────────────────────────────────── */
  .veil-slash-menu {
    position: absolute;
    bottom: 100%;
    left: 0;
    margin-bottom: 8px;
    width: 420px;
    max-width: calc(100vw - 40px);
    max-height: 320px;
    overflow-y: auto;
    padding: 6px;
    background: var(--veil-bg-surface);
    border: 1px solid var(--veil-border);
    border-radius: 12px;
    box-shadow: 0 12px 32px rgba(0, 0, 0, 0.45);
    z-index: var(--z-popover);
  }
  .veil-slash-state {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 10px 12px;
    font-size: 12px;
    color: var(--veil-text-secondary);
  }
  .veil-slash-item {
    display: flex;
    flex-direction: column;
    gap: 2px;
    width: 100%;
    padding: 8px 10px;
    border: none;
    border-radius: 8px;
    background: transparent;
    color: inherit;
    text-align: left;
    cursor: pointer;
  }
  .veil-slash-item.active,
  .veil-slash-item:hover { background: var(--veil-bg-overlay); }
  .veil-slash-row {
    display: flex;
    align-items: center;
    gap: 6px;
    min-width: 0;
  }
  .veil-slash-name {
    font-size: 13px;
    font-weight: 600;
    color: var(--veil-text-primary);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .veil-slash-options {
    font-size: 11px;
    color: var(--veil-text-secondary);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .veil-slash-desc {
    font-size: 12px;
    color: var(--veil-text-secondary);
    line-height: 1.35;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .veil-slash-bot {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    font-size: 11px;
    color: var(--veil-text-secondary);
  }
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

  .veil-reply-target {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    padding: var(--space-1) var(--space-2);
    background: var(--veil-bg-elevated);
    border: 1px solid var(--veil-border);
    border-left: 3px solid var(--veil-brand);
    border-radius: var(--radius-lg);
    font-size: var(--text-xs);
    color: var(--veil-text-muted);
  }
  .veil-reply-arrow { color: var(--veil-brand); }
  .veil-reply-meta {
    flex: 1;
    min-width: 0;
    display: flex;
    align-items: baseline;
    gap: var(--space-2);
  }
  .veil-reply-author { font-weight: 600; color: var(--veil-brand); flex-shrink: 0; }
  .veil-reply-snippet {
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .veil-reply-cancel { padding: 2px; }

  .veil-upload-wrap { position: relative; flex-shrink: 0; }
  .veil-attach-circle-btn {
    width: 26px;
    height: 26px;
    border-radius: 999px;
    border: none;
    background: var(--veil-bg-overlay);
    color: var(--veil-text-secondary);
    display: inline-flex;
    align-items: center;
    justify-content: center;
    cursor: pointer;
    transition: background var(--t-fast), color var(--t-fast);
  }
  .veil-attach-circle-btn:hover:not(:disabled) {
    background: var(--veil-bg-raised);
    color: var(--veil-text-primary);
  }
  .veil-attach-circle-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }
  .veil-upload-menu {
    position: absolute;
    bottom: calc(100% + 8px);
    left: 0;
    z-index: var(--z-popover);
    min-width: 180px;
    background: color-mix(in srgb, var(--veil-bg-raised) 92%, transparent);
    backdrop-filter: blur(14px);
    border: 1px solid var(--veil-border);
    border-radius: var(--radius-xl);
    box-shadow: var(--shadow-xl);
    padding: var(--space-1);
  }
  .veil-upload-menu button {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    width: 100%;
    padding: var(--space-2) var(--space-3);
    border: none;
    background: transparent;
    border-radius: var(--radius-md);
    color: var(--veil-text-secondary);
    font-family: var(--font-sans);
    font-size: var(--text-sm);
    cursor: pointer;
    text-align: left;
    transition: background var(--t-fast), color var(--t-fast);
  }
  .veil-upload-menu button:hover { background: var(--veil-bg-overlay); color: var(--veil-text-primary); }

  .veil-eg-wrap { position: relative; }

  .veil-send-wrap {
    position: relative;
    display: flex;
    align-items: center;
    gap: var(--space-1);
    flex-shrink: 0;
  }

  .veil-gif-btn {
    padding: 2px 8px;
    border-radius: 6px;
    font-size: 11px;
    font-weight: 700;
    line-height: 1.6;
    font-family: inherit;
    border: 1px solid #252B36;
    color: #9CA3AF;
    background: transparent;
    cursor: pointer;
    flex-shrink: 0;
    transition: border-color var(--t-fast), color var(--t-fast);
  }

  .veil-gif-btn:hover {
    border-color: #10B981;
    color: #10B981;
  }

  .veil-message-box-locked {
    display: flex;
    align-items: center;
    justify-content: center;
    gap: var(--space-3);
    padding: var(--space-4) var(--space-4);
    background: color-mix(in srgb, var(--veil-bg-surface) 90%, transparent);
    border: 1px dashed var(--veil-border);
    border-radius: var(--radius-xl);
    color: var(--veil-text-muted);
    font-size: var(--text-sm);
    user-select: none;
  }

  .veil-message-box-locked.timeout {
    background: rgba(235, 77, 75, 0.08);
    border-color: rgba(235, 77, 75, 0.3);
    color: #ff7675;
  }

  .locked-text {
    font-weight: 500;
  }

  /* ── Compact Character Counter Ring ────────────────────────── */
  .veil-char-counter {
    position: relative;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 22px;
    height: 22px;
    padding: 0;
    border-radius: 50%;
    background: transparent;
    border: none;
    user-select: none;
    cursor: default;
    transition: transform 0.18s cubic-bezier(0.16, 1, 0.3, 1);
    animation: char-pop-in 0.2s cubic-bezier(0.16, 1, 0.3, 1);
    margin-right: 2px;
  }

  .veil-char-tooltip {
    position: absolute;
    bottom: calc(100% + 10px);
    right: 50%;
    transform: translateX(50%) translateY(4px) scale(0.96);
    background: var(--veil-bg-elevated, #16181f);
    border: 1px solid var(--veil-border, rgba(255, 255, 255, 0.12));
    border-radius: var(--radius-lg, 10px);
    padding: 6px 10px;
    box-shadow: 0 12px 28px rgba(0, 0, 0, 0.5), 0 0 0 1px rgba(255, 255, 255, 0.05);
    backdrop-filter: blur(16px);
    pointer-events: none;
    opacity: 0;
    visibility: hidden;
    transition: opacity 0.18s cubic-bezier(0.16, 1, 0.3, 1), transform 0.18s cubic-bezier(0.16, 1, 0.3, 1), visibility 0.18s;
    z-index: var(--z-modal);
    display: flex;
    flex-direction: column;
    gap: 3px;
    white-space: nowrap;
    min-width: 140px;
  }

  .veil-char-tooltip::after {
    content: '';
    position: absolute;
    top: 100%;
    right: 50%;
    transform: translateX(50%);
    border-width: 5px;
    border-style: solid;
    border-color: var(--veil-border, rgba(255, 255, 255, 0.12)) transparent transparent transparent;
  }

  .veil-char-counter:hover .veil-char-tooltip,
  .veil-char-counter:focus-visible .veil-char-tooltip {
    opacity: 1;
    visibility: visible;
    transform: translateX(50%) translateY(0) scale(1);
  }

  .veil-char-tooltip-header {
    display: flex;
    align-items: baseline;
    justify-content: center;
    gap: 2px;
    font-size: 12px;
    font-weight: 700;
    font-family: var(--font-mono);
  }

  .veil-char-tooltip-count {
    color: var(--veil-text-primary, #fff);
  }

  .veil-char-tooltip-slash {
    color: var(--veil-text-muted);
    font-size: 11px;
    margin: 0 1px;
  }

  .veil-char-tooltip-max {
    color: var(--veil-text-muted);
    font-size: 11px;
  }

  .veil-char-tooltip-sub {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    font-size: 10px;
    font-weight: 500;
    color: var(--veil-text-secondary);
    border-top: 1px solid var(--veil-border-subtle, rgba(255, 255, 255, 0.08));
    padding-top: 3px;
  }

  .veil-char-tooltip-remain {
    color: var(--veil-text-muted);
  }

  .veil-char-tooltip-percent {
    font-weight: 700;
    color: var(--veil-brand);
    font-family: var(--font-mono);
  }

  @keyframes char-pop-in {
    from { opacity: 0; transform: scale(0.75); }
    to { opacity: 1; transform: scale(1); }
  }

  .veil-char-ring {
    transform: rotate(-90deg);
    flex-shrink: 0;
  }

  .veil-ring-track {
    fill: none;
    stroke: color-mix(in srgb, var(--veil-border) 80%, transparent);
    stroke-width: 2.2px;
  }

  .veil-ring-progress {
    fill: none;
    stroke-width: 2.2px;
    stroke-linecap: round;
    transition: stroke-dashoffset 0.15s ease, stroke 0.25s ease;
    stroke: var(--veil-brand);
  }

  /* Counter stages */
  .veil-char-counter.normal .veil-ring-progress {
    stroke: var(--veil-brand);
  }

  .veil-char-counter.notice .veil-ring-progress {
    stroke: hsl(200 90% 55%);
  }

  .veil-char-counter.warning .veil-ring-progress {
    stroke: hsl(45 95% 55%);
  }

  .veil-char-counter.critical {
    animation: char-pop-in 0.2s cubic-bezier(0.16, 1, 0.3, 1), char-pulse 1.2s infinite ease-in-out;
  }
  .veil-char-counter.critical .veil-ring-progress {
    stroke: hsl(0 84% 60%);
  }

  @keyframes char-pulse {
    0%, 100% { transform: scale(1); }
    50% { transform: scale(1.08); }
  }

  .veil-voice-recording-bar {
    flex: 1;
    display: flex;
    align-items: center;
    gap: var(--space-2);
    padding: var(--space-2) var(--space-3);
    background: color-mix(in srgb, hsl(0 84% 60%) 12%, var(--veil-bg-surface));
    border: 1px solid color-mix(in srgb, hsl(0 84% 60%) 35%, transparent);
    border-radius: var(--radius-xl);
    min-height: 40px;
  }
  .veil-recording-pulse {
    width: 10px;
    height: 10px;
    background: hsl(0 84% 60%);
    border-radius: 50%;
    animation: rec-pulse 1s infinite ease-in-out;
  }
  @keyframes rec-pulse {
    0%, 100% { transform: scale(1); opacity: 1; }
    50% { transform: scale(1.4); opacity: 0.4; }
  }
  .veil-recording-time {
    font-weight: 700;
    font-size: var(--text-sm);
    color: hsl(0 84% 60%);
    font-family: var(--font-mono, monospace);
  }
  .veil-recording-label {
    flex: 1;
    font-size: var(--text-xs);
    color: var(--veil-text-secondary);
  }
  .veil-voice-cancel-btn {
    color: var(--veil-text-muted);
  }
  .veil-voice-cancel-btn:hover {
    color: hsl(0 84% 60%);
    background: color-mix(in srgb, hsl(0 84% 60%) 15%, transparent);
  }
  .veil-voice-stop-btn {
    background: var(--veil-brand);
    color: #fff;
    border: none;
    border-radius: var(--radius-full);
    width: 32px;
    height: 32px;
    display: flex;
    align-items: center;
    justify-content: center;
    cursor: pointer;
    transition: transform var(--t-fast);
  }
  .veil-voice-stop-btn:hover {
    transform: scale(1.08);
  }

  /* ── Rich Link Preview Composer Bar ── */
  .veil-composer-link-preview {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: 6px 10px;
    background: color-mix(in srgb, var(--veil-bg-elevated) 95%, transparent);
    backdrop-filter: blur(12px);
    -webkit-backdrop-filter: blur(12px);
    border: 1px solid var(--veil-border);
    border-left: 3px solid var(--veil-brand);
    border-radius: var(--radius-lg);
    box-shadow: var(--shadow-md);
    animation: clp-slide-in 0.2s ease-out;
  }

  @keyframes clp-slide-in {
    from { opacity: 0; transform: translateY(6px); }
    to { opacity: 1; transform: translateY(0); }
  }

  .veil-clp-info {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    min-width: 0;
    flex: 1;
  }

  .veil-clp-thumb {
    width: 32px;
    height: 32px;
    border-radius: var(--radius-md);
    object-fit: cover;
    flex-shrink: 0;
  }

  .veil-clp-icon {
    width: 30px;
    height: 30px;
    border-radius: var(--radius-md);
    background: var(--veil-brand-subtle);
    color: var(--veil-brand);
    display: flex;
    align-items: center;
    justify-content: center;
    flex-shrink: 0;
  }

  .veil-clp-text {
    display: flex;
    flex-direction: column;
    overflow: hidden;
    min-width: 0;
  }

  .veil-clp-title {
    font-size: var(--text-xs);
    font-weight: 600;
    color: var(--veil-text-primary);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .veil-clp-domain {
    font-size: 11px;
    color: var(--veil-text-muted);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .veil-clp-controls {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    flex-shrink: 0;
  }

  .veil-clp-toggle {
    display: flex;
    align-items: center;
    gap: 5px;
    font-size: 11px;
    color: var(--veil-text-secondary);
    cursor: pointer;
    user-select: none;
  }

  .veil-clp-toggle input[type="checkbox"] {
    accent-color: var(--veil-brand);
    cursor: pointer;
  }

  .veil-clp-close {
    padding: 2px;
    color: var(--veil-text-muted);
  }

  .veil-clp-close:hover {
    color: var(--veil-text-primary);
  }

  .veil-mention-menu {
    position: absolute;
    left: 10px;
    bottom: calc(100% + 6px);
    width: min(320px, calc(100% - 20px));
    max-height: 250px;
    overflow-y: auto;
    padding: 5px;
    border-radius: 10px;
    border: 1px solid #252b36;
    background: #14181f;
    box-shadow: 0 16px 40px rgba(0,0,0,.5);
    z-index: var(--z-popover);
  }
  .veil-mention-item {
    display: flex; align-items: center; gap: 8px; width: 100%;
    padding: 5px 7px; border: 0; border-radius: 7px;
    background: transparent; color: #d4d4d8; text-align: left; cursor: pointer;
  }
  .veil-mention-item.active { background: rgba(16,185,129,.12); }
  .veil-mention-text { display: flex; flex-direction: column; min-width: 0; }
  .veil-mention-text b { font-size: 12px; font-weight: 600; color: #f4f4f5; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .veil-mention-text small { font-size: 10px; color: #71717a; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .veil-mention-special {
    width: 22px; height: 22px; border-radius: 6px;
    display: inline-flex; align-items: center; justify-content: center;
    background: rgba(245,158,11,.14); color: #fbbf24; font-weight: 700; font-size: 12px;
  }
  .veil-mention-dot { width: 6px; height: 6px; border-radius: 999px; background: #10b981; flex: 0 0 auto; }
  .veil-mention-empty { padding: 14px; text-align: center; font-size: 11px; color: #71717a; }

</style>
