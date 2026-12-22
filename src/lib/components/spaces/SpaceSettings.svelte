<script lang="ts">
  import Toggle from '../ui/Toggle.svelte';
  import VeilSelect from '../ui/VeilSelect.svelte';
  import Icon from '../ui/Icon.svelte';
  import type { IconName } from '$lib/types/icon';
  import Avatar, { cacheAvatar } from '../ui/Avatar.svelte';
  import BannerImage, { cacheBanner, removeBannerCache } from '../ui/BannerImage.svelte';
  import BannerCropModal from '../ui/BannerCropModal.svelte';
  import ImageCropModal from '../ui/ImageCropModal.svelte';
  import { readLocalImageAsDataUrl } from '$lib/utils/image-loader';
  import { listen, type UnlistenFn } from '@tauri-apps/api/event';
  import { uiStore } from '$lib/stores/ui';
  import { spaceStore } from '$lib/stores/spaces';
  import { toastStore } from '$lib/stores/notifications';
  import { humanizeError } from '$lib/utils/humanizeError';
  import { open } from '@tauri-apps/plugin-dialog';
  import { channelApi, roleApi, memberApi, mlsApi, spaceApi, type ChannelInfo, type RoleInfo, type MemberInfo, type InviteInfo, type BanInfo, type ChannelType } from '$lib/api/tauri';
  import { streamerMode, maskInviteLink, maskUserId } from '$lib/stores/streamerMode';
  import { privacyShield, isShieldActive, isScreenShareActive } from '$lib/stores/privacyShield';
  import { permissionsStore } from '$lib/stores/permissions';
  import { authStore } from '$lib/stores/auth';
  import { copyText } from '$lib/utils/clipboard';
  import { communityBannerLayout } from '$lib/utils/communityBannerLayout';
  import {
    BOT_PERMISSIONS,
    botErrorMessage,
    createBot,
    inviteBot,
    listCommands,
    listMyBots,
    listServerBots,
    permissionLabels,
    removeBot,
    resetBotToken,
    updateBotPermissions,
    type BotCommand,
    type InstalledBot,
    type MyBot,
  } from '$lib/bots/api';

  let { channelSidebarWidth = 250 }: { channelSidebarWidth?: number } = $props();
  const bannerLayout = $derived(communityBannerLayout(channelSidebarWidth));

  let cropSrc = $state<string | null>(null);
  let iconCropSrc = $state<string | null>(null);

  const ui = $derived($uiStore);
  const spaces = $derived($spaceStore);
  const auth = $derived($authStore);
  const perms = $derived($permissionsStore);

  const spaceId = $derived((ui.modalData as { spaceId?: string } | null)?.spaceId ?? ui.activeSpaceId);
  const space = $derived(spaces.spaces.find(s => s.id === spaceId) ?? null);

  const isOwner = $derived(Boolean(space?.isOwner));
  const canManageSpace = $derived(isOwner || perms.has('manage_space'));
  const canManageChannels = $derived(isOwner || perms.has('manage_channels'));
  const canManageRoles = $derived(isOwner || perms.has('manage_roles'));
  const canManageInvites = $derived(isOwner || perms.isAdmin || perms.has('manage_invites') || perms.has('manage_space'));
  const canKick = $derived(isOwner || perms.has('kick_members'));
  const canBan = $derived(isOwner || perms.has('ban_members'));
  const canModerate = $derived(isOwner || perms.has('moderate_members'));

  // Discord tarzı sekmeler: genel / kanallar / e2ee / roller / üyeler / davet / botlar
  type SettingsTab = 'general' | 'channels' | 'e2ee' | 'roles' | 'members' | 'invites' | 'bots';
  let tab = $state<SettingsTab>('general');

  const visibleTabs = $derived.by(() => {
    const list: SettingsTab[] = ['general'];
    if (canManageChannels) list.push('channels', 'e2ee');
    if (canManageRoles) list.push('roles');
    list.push('members', 'invites');
    if (canManageSpace) list.push('bots');
    return list;
  });

  const GROUPS: Array<{ label: string; ids: SettingsTab[] }> = [
    { label: 'TOPLULUK', ids: ['general', 'channels', 'e2ee'] },
    { label: 'KULLANICILAR & YETKİLER', ids: ['roles', 'members'] },
    { label: 'BAĞLANTILAR', ids: ['invites'] },
    { label: 'ENTEGRASYONLAR', ids: ['bots'] },
  ];

  const visibleGroups = $derived.by(() => {
    return GROUPS.map(g => ({
      label: g.label,
      ids: g.ids.filter(id => visibleTabs.includes(id))
    })).filter(g => g.ids.length > 0);
  });

  $effect(() => {
    const data = ui.modalData as { spaceId?: string; tab?: SettingsTab; channelId?: string } | null;
    if (data?.tab && visibleTabs.includes(data.tab)) {
      tab = data.tab;
    } else if (data?.channelId && canManageChannels) {
      tab = 'channels';
    } else if (!visibleTabs.includes(tab)) {
      tab = visibleTabs[0] ?? 'general';
    }
  });

  const TABS: Array<{ id: SettingsTab; label: string; icon: string }> = [
    { id: 'general', label: 'Genel', icon: 'info' },
    { id: 'channels', label: 'Kanallar', icon: 'hash' },
    { id: 'e2ee', label: 'E2EE Kanallar', icon: 'lock' },
    { id: 'roles', label: 'Roller', icon: 'shield' },
    { id: 'members', label: 'Üyeler', icon: 'users' },
    { id: 'invites', label: 'Davetler', icon: 'link' },
    { id: 'bots', label: 'Botlar & Entegrasyonlar', icon: 'cpu' },
  ];

  // Özel topluluk bağlantısı (bir kez alınabilir)
  let customLinkDraft = $state('');
  let customLinkBusy = $state(false);
  let customLinkError = $state<string | null>(null);

  const customLinkValue = $derived(space?.customLink ?? null);

  async function claimCustomLink() {
    if (!spaceId || !space?.isOwner || customLinkBusy) return;
    customLinkError = null;
    const link = customLinkDraft.trim().toLowerCase();
    if (link.length < 2 || link.length > 32 || !/^[a-z0-9-]+$/.test(link)) {
      customLinkError = 'Yalnızca küçük harf, rakam ve tire kullan (2-32 karakter).';
      return;
    }
    customLinkBusy = true;
    try {
      const updated = await spaceApi.setCustomLink(spaceId, link);
      spaceStore.applySpace(updated);
      customLinkDraft = '';
      toastStore.success('Özel bağlantın alındı: ldchat://join/' + link);
    } catch (err) {
      customLinkError = humanizeError(err, 'Özel bağlantı ayarlanamadı.');
    } finally {
      customLinkBusy = false;
    }
  }

  async function copyCustomLink() {
    if (!customLinkValue) return;
    await copyText(`ldchat://join/${customLinkValue}`);
    toastStore.success('Özel bağlantı kopyalandı.');
  }

  // Üyeye rol atama (yalnızca sahip)
  let roleAssignFor = $state<MemberInfo | null>(null);
  let roleAssignDraft = $state<string[]>([]);
  let roleAssignBusy = $state(false);

  function openRoleAssign(m: MemberInfo) {
    roleAssignFor = m;
    roleAssignDraft = [...m.roleIds];
  }

  function toggleRoleAssign(roleId: string) {
    roleAssignDraft = roleAssignDraft.includes(roleId)
      ? roleAssignDraft.filter(r => r !== roleId)
      : [...roleAssignDraft, roleId];
  }

  async function saveRoleAssign() {
    if (!spaceId || !roleAssignFor || roleAssignBusy) return;
    const targetUserId = roleAssignFor.userId;
    const targetName = roleAssignFor.displayName || roleAssignFor.username;
    const newRoles = [...roleAssignDraft];
    roleAssignBusy = true;
    try {
      await memberApi.update({ spaceId, userId: targetUserId, roleIds: newRoles });
      members = members.map(m => m.userId === targetUserId ? { ...m, roleIds: newRoles } : m);
      toastStore.success(`${targetName} için roller güncellendi.`);
      roleAssignFor = null;
      await reload();
    } catch (err) {
      toastStore.error(humanizeError(err, 'Roller kaydedilemedi, lütfen tekrar dene.'));
    } finally {
      roleAssignBusy = false;
    }
  }

  async function deleteRole(role: RoleInfo) {
    const ok = await uiStore.confirm(
      `"${role.name}" rolünü silmek istiyor musun? Bu rolü taşıyan üyelerin rolleri kaldırılır.`,
      { title: 'Rolü Sil', confirmLabel: 'Sil', danger: true }
    );
    if (!ok) return;
    try {
      await roleApi.deleteRole(role.id);
      toastStore.success('Rol silindi.');
      await reload();
    } catch (err) {
      toastStore.error(humanizeError(err, 'Rol silinemedi, lütfen tekrar dene.'));
    }
  }

  let channels = $state<ChannelInfo[]>([]);
  let roles = $state<RoleInfo[]>([]);
  let members = $state<MemberInfo[]>([]);
  let activeInvites = $state<InviteInfo[]>([]);
  let bans = $state<BanInfo[]>([]);
  let loading = $state(true);

  // Invite management state
  const INVITE_EXPIRY_OPTIONS = [
    { value: '1800', label: '30 dakika' },
    { value: '3600', label: '1 saat' },
    { value: '21600', label: '6 saat' },
    { value: '43200', label: '12 saat' },
    { value: '86400', label: '1 gün' },
    { value: '604800', label: '7 gün' },
    { value: '2592000', label: '30 gün' },
    { value: '0', label: 'Süresiz (Asla)' },
  ];
  const INVITE_MAX_USES_OPTIONS = [
    { value: '0', label: 'Sınırsız' },
    { value: '1', label: '1 kullanım' },
    { value: '5', label: '5 kullanım' },
    { value: '10', label: '10 kullanım' },
    { value: '25', label: '25 kullanım' },
    { value: '50', label: '50 kullanım' },
    { value: '100', label: '100 kullanım' },
  ];
  let inviteExpirySeconds = $state<string>('604800');
  let inviteMaxUses = $state<string>('0');
  let creatingInvite = $state(false);
  let revokingInviteCode = $state<string | null>(null);
  let copiedInviteCode = $state<string | null>(null);

  // New channel form (all channels are always E2EE)
  let newChannelName = $state('');
  let newChannelType = $state<ChannelType>('text');

  // E2EE üye daveti
  let inviteChannelId = $state<string | null>(null);
  let inviteMemberId = $state('');
  let inviteKeyPackage = $state('');
  let inviteBusy = $state(false);

  // Kendi E2EE anahtarı
  let myKeyPackage = $state<string | null>(null);

  const e2eeChannels = $derived(channels.filter(c => c.isE2ee));

  // Topluluk görünümü: ad, açıklama, ikon, banner
  let nameDraft = $state('');
  let committedName = $state('');
  let descDraft = $state('');
  let committedDesc = $state('');
  let savingName = $state(false);
  let savingDesc = $state(false);
  let mediaBusy = $state(false);

  $effect(() => {
    if (space && space.name !== committedName) {
      committedName = space.name;
      nameDraft = space.name;
    }
    if (space && (space.description ?? '') !== committedDesc) {
      committedDesc = space.description ?? '';
      descDraft = space.description ?? '';
    }
  });

  async function saveSpaceName() {
    const trimmed = nameDraft.trim();
    if (!spaceId || !trimmed || trimmed === committedName || savingName) return;
    savingName = true;
    try {
      const updated = await spaceApi.update({ id: spaceId, name: trimmed });
      spaceStore.applySpace(updated);
      committedName = trimmed;
      toastStore.success('Topluluk adı güncellendi.');
    } catch (err) {
      toastStore.error(humanizeError(err, 'Topluluk adı güncellenemedi.'));
    } finally {
      savingName = false;
    }
  }

  async function saveSpaceDesc() {
    if (!spaceId || savingDesc) return;
    const trimmed = descDraft.trim();
    if (trimmed === committedDesc) return;
    savingDesc = true;
    try {
      const updated = await spaceApi.update({ id: spaceId, description: trimmed || null });
      spaceStore.applySpace(updated);
      committedDesc = trimmed;
      toastStore.success('Açıklama güncellendi.');
    } catch (err) {
      toastStore.error(humanizeError(err, 'Açıklama güncellenemedi.'));
    } finally {
      savingDesc = false;
    }
  }

  async function refreshSpaceAfterMedia() {
    if (!spaceId) return;
    try {
      const updated = await spaceApi.update({ id: spaceId });
      spaceStore.applySpace(updated);
    } catch { /* keep previous */ }
  }

  async function changeSpaceIcon() {
    if (!spaceId || mediaBusy) return;
    const selected = await open({
      title: 'Topluluk ikonu seç',
      multiple: false,
      filters: [{ name: 'Görseller', extensions: ['png', 'jpg', 'jpeg', 'gif', 'webp'] }],
    });
    if (!selected || typeof selected !== 'string') return;
    iconCropSrc = await readLocalImageAsDataUrl(selected);
  }

  async function handleSpaceIconCropSave(croppedDataUrl: string) {
    iconCropSrc = null;
    if (!spaceId) return;
    mediaBusy = true;
    try {
      const hash = await spaceApi.setIcon(spaceId, croppedDataUrl);
      if (hash) {
        cacheAvatar(hash, croppedDataUrl);
      }
      await refreshSpaceAfterMedia();
      toastStore.success('Topluluk ikonu güncellendi.');
    } catch {
      toastStore.error('İkon yüklenemedi.');
    } finally {
      mediaBusy = false;
    }
  }

  async function changeSpaceBanner() {
    if (!spaceId || mediaBusy) return;
    const selected = await open({
      title: 'Topluluk bannerı seç',
      multiple: false,
      filters: [{ name: 'Görseller', extensions: ['png', 'jpg', 'jpeg', 'gif', 'webp'] }],
    });
    if (!selected || typeof selected !== 'string') return;
    cropSrc = await readLocalImageAsDataUrl(selected);
  }

  async function handleSpaceBannerCropSave(croppedDataUrl: string) {
    cropSrc = null;
    if (!spaceId) return;
    mediaBusy = true;
    try {
      const hash = await spaceApi.setBanner(spaceId, croppedDataUrl);
      if (hash) {
        cacheBanner(hash, croppedDataUrl);
      }
      await refreshSpaceAfterMedia();
      toastStore.success('Topluluk bannerı güncellendi.');
    } catch {
      toastStore.error('Banner yüklenemedi.');
    } finally {
      mediaBusy = false;
    }
  }

  async function removeSpaceIcon() {
    if (!spaceId) return;
    const ok = await uiStore.confirm('Topluluk ikonunu kaldırmak istiyor musun?', {
      title: 'İkonu Kaldır',
      confirmLabel: 'Kaldır',
      danger: true,
    });
    if (!ok) return;
    try {
      const updated = await spaceApi.update({ id: spaceId, clearIcon: true });
      spaceStore.applySpace(updated);
      toastStore.success('İkon kaldırıldı.');
    } catch {
      toastStore.error('İkon kaldırılamadı.');
    }
  }

  async function removeSpaceBanner() {
    if (!spaceId) return;
    const ok = await uiStore.confirm('Topluluk bannerını kaldırmak istiyor musun?', {
      title: 'Bannerı Kaldır',
      confirmLabel: 'Kaldır',
      danger: true,
    });
    if (!ok) return;
    try {
      // Explicit clear flag: a missing bannerHash means "keep", never "remove".
      const updated = await spaceApi.update({ id: spaceId, clearBanner: true });
      if (space?.bannerHash) removeBannerCache(space.bannerHash);
      spaceStore.applySpace(updated, { clearBanner: true });
      toastStore.success('Banner kaldırıldı.');
    } catch {
      toastStore.error('Banner kaldırılamadı.');
    }
  }

  // Modal açılışında veya topluluk değişince verileri yükle — onMount yerine
  // $effect kullanmak, modalData/spaceId geç set edilse bile yüklemeyi garantiler.
  $effect(() => {
    const id = spaceId;
    if (!id) return;
    loading = true;
    void fetchAll(id);
  });

  $effect(() => {
    const id = spaceId;
    if (!id) return;
    let active = true;
    let unlisten: UnlistenFn | null = null;
    listen<{ spaceId?: string }>('invites:changed', (event) => {
      if (!active) return;
      if (!event.payload?.spaceId || event.payload.spaceId === id) {
        void reloadInvites();
      }
    })
      .then((fn) => {
        if (!active) fn();
        else unlisten = fn;
      })
      .catch(() => {});
    return () => {
      active = false;
      if (unlisten) unlisten();
    };
  });

  const ROLE_PERMISSIONS = [
    { id: 'manage_channels', label: 'Kanalları yönet' },
    { id: 'manage_roles', label: 'Rolleri yönet' },
    { id: 'manage_members', label: 'Üyeleri yönet' },
    { id: 'manage_invites', label: 'Davetleri yönet' },
    { id: 'manage_messages', label: 'Mesajları yönet' },
    { id: 'kick_members', label: 'Üyeleri at' },
    { id: 'ban_members', label: 'Üyeleri yasakla' },
    { id: 'send_messages', label: 'Mesaj gönder' },
  ];

  async function fetchAll(id: string) {
    try {
      const [chs, rls, mbrs, bns, invs] = await Promise.all([
        channelApi.list(id).catch(() => []),
        roleApi.list(id).catch(() => []),
        memberApi.list(id).catch(() => []),
        memberApi.listBans(id).catch(() => []),
        spaceApi.listInvites(id).catch(() => []),
      ]);
      channels = chs;
      roles = rls;
      members = mbrs;
      bans = bns;
      activeInvites = invs;
    } catch {
      toastStore.error('Topluluk bilgileri yüklenemedi.');
    } finally {
      loading = false;
    }
  }

  async function reloadInvites() {
    if (!spaceId) return;
    try {
      activeInvites = await spaceApi.listInvites(spaceId);
    } catch { /* keep previous */ }
  }

  async function reloadBans() {
    if (!spaceId) return;
    try {
      bans = await memberApi.listBans(spaceId);
    } catch { /* keep previous */ }
  }

  async function moveRoleUp(index: number) {
    if (index <= 0 || !spaceId) return;
    const newRoles = [...roles];
    const temp = newRoles[index - 1];
    newRoles[index - 1] = newRoles[index];
    newRoles[index] = temp;
    roles = newRoles;
    try {
      const updated = await roleApi.reorder({ spaceId, roleIds: newRoles.map(r => r.id) });
      roles = updated;
      toastStore.success('Rol hiyerarşisi güncellendi.');
    } catch (err) {
      toastStore.error(humanizeError(err, 'Rol hiyerarşisi güncellenemedi.'));
      await reload();
    }
  }

  async function moveRoleDown(index: number) {
    if (index >= roles.length - 1 || !spaceId) return;
    const newRoles = [...roles];
    const temp = newRoles[index + 1];
    newRoles[index + 1] = newRoles[index];
    newRoles[index] = temp;
    roles = newRoles;
    try {
      const updated = await roleApi.reorder({ spaceId, roleIds: newRoles.map(r => r.id) });
      roles = updated;
      toastStore.success('Rol hiyerarşisi güncellendi.');
    } catch (err) {
      toastStore.error(humanizeError(err, 'Rol hiyerarşisi güncellenemedi.'));
      await reload();
    }
  }

  async function kickMember(m: MemberInfo) {
    if (!spaceId) return;
    const ok = await uiStore.confirm(
      `${m.displayName || m.username} kullanıcısını topluluktan atmak istiyor musun?`,
      { title: 'Üyeyi At', confirmLabel: 'At', danger: true }
    );
    if (!ok) return;
    try {
      await memberApi.kick({ spaceId, userId: m.userId });
      toastStore.success('Üye atıldı.');
      await reload();
    } catch (err) {
      toastStore.error(humanizeError(err, 'Üye topluluktan atılamadı.'));
    }
  }

  async function banMember(m: MemberInfo) {
    if (!spaceId) return;
    const reason = await uiStore.promptInput(
      'Yasaklama nedeni (isteğe bağlı):',
      { title: `${m.displayName || m.username} kullanıcısını yasakla`, confirmLabel: 'Yasakla' }
    );
    if (reason === null) return;
    try {
      await memberApi.ban({ spaceId, userId: m.userId, reason: reason.trim() || null });
      toastStore.success('Üye yasaklandı.');
      await reload();
    } catch (err) {
      toastStore.error(humanizeError(err, 'Üye yasaklanamadı.'));
    }
  }

  async function timeoutMember(m: MemberInfo) {
    if (!spaceId) return;
    const minutes = await uiStore.promptInput(
      'Susturma süresi (dakika, 0 = kaldır):',
      { title: `${m.displayName || m.username} kullanıcısını sustur`, confirmLabel: 'Sustur', defaultValue: '30' }
    );
    if (minutes === null) return;
    const n = Number(minutes.trim());
    if (!Number.isFinite(n) || n < 0) {
      toastStore.error('Geçerli bir dakika değeri gir.');
      return;
    }
    const until = n === 0 ? null : Math.floor(Date.now() / 1000) + n * 60;
    try {
      await memberApi.timeout({ spaceId, userId: m.userId, until });
      toastStore.success(n === 0 ? 'Susturma kaldırıldı.' : `${n} dakikalık susturma uygulandı.`);
    } catch (err) {
      toastStore.error(humanizeError(err, 'Üye susturulamadı.'));
    }
  }

  async function unbanMember(b: BanInfo) {
    if (!spaceId) return;
    try {
      await memberApi.unban({ spaceId, userId: b.userId });
      toastStore.success('Yasak kaldırıldı.');
      await reloadBans();
    } catch (err) {
      toastStore.error(humanizeError(err, 'Yasak kaldırılamadı.'));
    }
  }

  async function transferOwnershipToMember(m: MemberInfo) {
    if (!spaceId || !space?.isOwner) return;
    const ok = await uiStore.confirm(
      `"${space.name}" topluluğunun kuruculuk sahipliğini @${m.displayName || m.username} kullanıcısına devretmek istediğine emin misin?\n\nBu işlem geri alınamaz. Devrettikten sonra sunucu sahibi @${m.displayName || m.username} olacak.`,
      {
        title: 'Topluluk Sahipliğini Devret',
        confirmLabel: 'Sahipliği Devret',
        danger: true,
      }
    );
    if (!ok) return;
    try {
      await spaceStore.transferOwnership(spaceId, m.userId);
      toastStore.success(`Topluluk sahipliği ${m.displayName || m.username} kullanıcısına devredildi.`);
      await reload();
    } catch (err) {
      toastStore.error(humanizeError(err, 'Topluluk sahipliği aktarılamadı.'));
    }
  }

  async function reload() {
    if (!spaceId) return;
    loading = true;
    await fetchAll(spaceId);
  }

  async function createChannel() {
    const name = newChannelName.trim();
    if (!name || !spaceId) return;
    try {
      await spaceStore.createChannel(spaceId, name, newChannelType, undefined, true);
      newChannelName = '';
      toastStore.success('Kanal oluşturuldu.');
      await reload();
    } catch {
      toastStore.error('Kanal oluşturulamadı.');
    }
  }

  async function generateMyKeyPackage(channelId: string) {
    try {
      const kp = await mlsApi.createKeyPackage(channelId);
      myKeyPackage = kp.keyPackage;
      toastStore.success('Davet kodun üretildi. Sahibine ilet.');
    } catch {
      toastStore.error('Davet kodu üretilemedi.');
    }
  }

  async function consumeMyWelcome(channelId: string) {
    try {
      await mlsApi.consumeWelcome({ channelId });
      toastStore.success('E2EE anahtarı alındı. Kanal şifreli mesajlaşmaya hazır.');
      myKeyPackage = null;
    } catch (err) {
      toastStore.error(humanizeError(err, 'Şifreli kanal anahtarı alınamadı.'));
    }
  }

  async function sendInvite() {
    if (!inviteChannelId || !inviteMemberId || !inviteKeyPackage.trim() || inviteBusy) return;
    inviteBusy = true;
    try {
      await mlsApi.addMember({
        channelId: inviteChannelId,
        userId: inviteMemberId,
        keyPackage: inviteKeyPackage.trim(),
      });
      toastStore.success('Üye E2EE kanalına eklendi.');
      inviteKeyPackage = '';
      inviteMemberId = '';
      inviteChannelId = null;
    } catch (err) {
      toastStore.error(humanizeError(err, 'Üye şifreli kanala eklenemedi.'));
    } finally {
      inviteBusy = false;
    }
  }

  async function deleteChannel(channelId: string) {
    const ok = await uiStore.confirm(
      'Bu kanalı silmek istediğine emin misin?',
      { title: 'Kanalı Sil', confirmLabel: 'Sil', danger: true }
    );
    if (!ok) return;
    try {
      await channelApi.delete(channelId);
      toastStore.success('Kanal silindi.');
      await reload();
    } catch {
      toastStore.error('Kanal silinemedi.');
    }
  }

  function inviteUrl(inv: InviteInfo): string {
    return inv.url || `https://ttmadethat.shop/invite/${inv.code}`;
  }

  function formatInviteRemaining(expiresAt: number | null): string {
    if (!expiresAt) return 'Süresiz';
    const diffSec = expiresAt - Math.floor(Date.now() / 1000);
    if (diffSec <= 0) return 'Süresi doldu';
    const days = Math.floor(diffSec / 86400);
    const hours = Math.floor((diffSec % 86400) / 3600);
    const mins = Math.floor((diffSec % 3600) / 60);
    if (days > 0) return hours > 0 ? `${days} gün ${hours} saat kaldı` : `${days} gün kaldı`;
    if (hours > 0) return mins > 0 ? `${hours} saat ${mins} dk kaldı` : `${hours} saat kaldı`;
    return `${Math.max(1, mins)} dakika kaldı`;
  }

  function formatInviteExpiryDate(expiresAt: number | null): string {
    if (!expiresAt) return 'Süre sınırı yok';
    return new Date(expiresAt * 1000).toLocaleString('tr-TR', { dateStyle: 'medium', timeStyle: 'short' });
  }

  function formatInviteUsage(inv: InviteInfo): string {
    const used = inv.uses ?? inv.usedCount ?? 0;
    return inv.maxUses && inv.maxUses > 0 ? `${used} / ${inv.maxUses}` : `${used} / ∞`;
  }

  function canRevokeInvite(inv: InviteInfo): boolean {
    return canManageInvites || (Boolean(auth.identity?.id) && inv.creatorId === auth.identity?.id);
  }

  async function createInvite() {
    if (!spaceId || creatingInvite) return;
    creatingInvite = true;
    try {
      const secs = Number(inviteExpirySeconds);
      const uses = Number(inviteMaxUses);
      const created = await spaceApi.createInvite({
        spaceId,
        maxUses: uses > 0 ? uses : null,
        expiresInSeconds: secs > 0 ? secs : null,
      });
      activeInvites = [created, ...activeInvites.filter(i => i.code !== created.code)];
      toastStore.success('Yeni davet bağlantısı oluşturuldu.');
    } catch (err) {
      toastStore.error(humanizeError(err, 'Davet bağlantısı oluşturulamadı.'));
    } finally {
      creatingInvite = false;
    }
  }

  async function copyInviteItem(inv: InviteInfo) {
    await copyText(inviteUrl(inv));
    copiedInviteCode = inv.code;
    setTimeout(() => {
      if (copiedInviteCode === inv.code) copiedInviteCode = null;
    }, 1800);
    toastStore.success('Davet bağlantısı kopyalandı.');
  }

  async function revokeInviteItem(inv: InviteInfo) {
    if (!spaceId || revokingInviteCode) return;
    const ok = await uiStore.confirm(
      `"${inv.code}" davet bağlantısını kalıcı olarak iptal etmek istiyor musun?`,
      { title: 'Daveti Sil', confirmLabel: 'Sil', danger: true }
    );
    if (!ok) return;
    revokingInviteCode = inv.code;
    try {
      await spaceApi.revokeInvite(spaceId, inv.code);
      activeInvites = activeInvites.filter(i => i.code !== inv.code);
      toastStore.success('Davet bağlantısı silindi.');
    } catch (err) {
      toastStore.error(humanizeError(err, 'Davet bağlantısı silinemedi.'));
    } finally {
      revokingInviteCode = null;
    }
  }

  async function copyServerLink() {
    if (!spaceId) return;
    await copyText(`ldchat://server/${spaceId}`);
    toastStore.success('Topluluk bağlantısı kopyalandı.');
  }

  async function leaveOrDeleteThisSpace() {
    if (!space) return;
    if (space.isOwner) {
      const ok = await uiStore.confirm(
        `"${space.name}" topluluğunu kalıcı olarak silmek istediğine emin misin? Bu işlem tüm kanalları ve mesajları yok eder.`,
        { title: 'Topluluğu Sil', confirmLabel: 'Sil', danger: true }
      );
      if (!ok) return;
      try {
        await spaceStore.deleteSpace(space.id);
        uiStore.closeModal();
        uiStore.navigate(null, null);
        toastStore.success('Topluluk silindi.');
      } catch (err) {
        toastStore.error(humanizeError(err, 'Topluluk silinemedi.'));
      }
    } else {
      const ok = await uiStore.confirm(
        `"${space.name}" topluluğundan ayrılmak istediğine emin misin?`,
        { title: 'Topluluktan Ayrıl', confirmLabel: 'Ayrıl', danger: true }
      );
      if (!ok) return;
      try {
        await spaceStore.leaveSpace(space.id);
        uiStore.closeModal();
        uiStore.navigate(null, null);
        toastStore.success('Topluluktan ayrıldın.');
      } catch (err) {
        toastStore.error(humanizeError(err, 'Topluluktan ayrılınamadı.'));
      }
    }
  }

  // ── Botlar & Entegrasyonlar ─────────────────────────────────────────────
  let installedBots = $state<InstalledBot[]>([]);
  let botsLoading = $state(false);
  let botsError = $state<string | null>(null);
  let botBusyId = $state<string | null>(null);
  let botPermEditId = $state<string | null>(null);
  let botPermDraft = $state(0);

  let botNameDraft = $state('');
  let botDescDraft = $state('');
  let botCreating = $state(false);
  let botToken = $state<string | null>(null);
  let botTokenVisible = $state(false);

  let myBots = $state<MyBot[]>([]);
  let myBotsLoading = $state(false);
  let myBotsError = $state(false);
  let inviteBotId = $state('');
  let inviteMask = $state(0);
  let botInviteBusy = $state(false);

  // Sunucu ID'si + bot ID ile ekleme + kayıtlı komutlar
  let serverIdCopied = $state(false);
  let pasteBotId = $state('');
  let pasteMask = $state(0);
  let pasteInviteBusy = $state(false);
  let botCommands = $state<BotCommand[]>([]);
  let commandsLoading = $state(false);
  let commandsError = $state<string | null>(null);
  let commandsFor = $state<string | null>(null);

  const BOT_ID_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

  async function copyServerId() {
    if (!spaceId) return;
    if (!(await copyText(spaceId))) {
      toastStore.error('Sunucu ID kopyalanamadı.');
      return;
    }
    serverIdCopied = true;
    setTimeout(() => (serverIdCopied = false), 1600);
    toastStore.success('Sunucu ID kopyalandı.');
  }

  async function loadBotCommands(targetSpaceId: string) {
    commandsLoading = true;
    commandsError = null;
    try {
      botCommands = await listCommands(targetSpaceId, { force: true });
    } catch (err) {
      botCommands = [];
      commandsError = botErrorMessage(err);
    } finally {
      commandsLoading = false;
    }
  }

  function commandsOf(botId: string): BotCommand[] {
    return botCommands.filter((command) => command.botUserId === botId);
  }

  function toggleBotCommands(botId: string) {
    commandsFor = commandsFor === botId ? null : botId;
  }

  async function inviteByPastedId() {
    if (!spaceId || pasteInviteBusy) return;
    const botId = pasteBotId.trim();
    if (!BOT_ID_RE.test(botId)) {
      toastStore.error('Geçerli bir bot ID gir (UUID).');
      return;
    }
    pasteInviteBusy = true;
    try {
      await inviteBot(spaceId, botId, pasteMask);
      installedBots = [
        ...installedBots.filter((entry) => entry.id !== botId),
        { id: botId, name: 'Bot', description: null, permissions: pasteMask, isLocal: true },
      ];
      pasteBotId = '';
      toastStore.success('Bot sunucuya eklendi.');
      void loadBotCommands(spaceId);
    } catch (err) {
      toastStore.error(botErrorMessage(err));
    } finally {
      pasteInviteBusy = false;
    }
  }

  async function loadInstalledBots(targetSpaceId: string) {
    botsLoading = true;
    botsError = null;
    try {
      installedBots = await listServerBots(targetSpaceId);
    } catch (err) {
      installedBots = [];
      botsError = botErrorMessage(err);
    } finally {
      botsLoading = false;
    }
  }

  async function loadOwnBots() {
    myBotsLoading = true;
    myBotsError = false;
    try {
      myBots = await listMyBots();
      if (!inviteBotId && myBots.length > 0) inviteBotId = myBots[0].id;
    } catch {
      myBots = [];
      myBotsError = true;
    } finally {
      myBotsLoading = false;
    }
  }

  $effect(() => {
    if (tab !== 'bots' || !spaceId) return;
    void loadInstalledBots(spaceId);
    void loadOwnBots();
    void loadBotCommands(spaceId);
  });

  function toggleMask(mask: number, bit: number): number {
    return (mask ^ bit) >>> 0;
  }

  /** Son API çağrısına göre durum noktası: 5 dk içinde = canlı. */
  function botStatus(bot: InstalledBot): { className: string; label: string } {
    if (!bot.lastUsedAt) return { className: 'offline', label: 'Son görülme: hiç bağlanmadı' };
    const date = new Date(bot.lastUsedAt);
    if (Number.isNaN(date.getTime())) return { className: 'offline', label: 'Son görülme: hiç bağlanmadı' };
    const fresh = Date.now() - date.getTime() < 5 * 60 * 1000;
    return { className: fresh ? 'online' : 'idle', label: `Son görülme: ${date.toLocaleString('tr-TR')}` };
  }

  function openBotPermissions(bot: InstalledBot) {
    if (botPermEditId === bot.id) {
      botPermEditId = null;
      return;
    }
    botPermEditId = bot.id;
    botPermDraft = bot.permissions ?? 0;
  }

  async function saveBotPermissions(bot: InstalledBot) {
    if (!spaceId) return;
    botBusyId = bot.id;
    try {
      // Dedicated route: updates the row without ever creating one.
      const result = await updateBotPermissions(spaceId, bot.id, botPermDraft);
      installedBots = installedBots.map((entry) =>
        entry.id === bot.id ? { ...entry, permissions: result.permissions } : entry,
      );
      botPermEditId = null;
      toastStore.success('Bot izinleri kaydedildi.');
    } catch (err) {
      toastStore.error(botErrorMessage(err));
    } finally {
      botBusyId = null;
    }
  }

  async function removeInstalledBot(bot: InstalledBot) {
    if (!spaceId) return;
    const ok = await uiStore.confirm(
      `"${bot.name}" botunu sunucudan çıkarmak istediğine emin misin?`,
      { title: 'Sunucudan Çıkar', confirmLabel: 'Çıkar', danger: true },
    );
    if (!ok) return;
    botBusyId = bot.id;
    try {
      await removeBot(spaceId, bot.id);
      installedBots = installedBots.filter((entry) => entry.id !== bot.id);
      if (commandsFor === bot.id) commandsFor = null;
      toastStore.success('Bot sunucudan çıkarıldı.');
      void loadBotCommands(spaceId);
    } catch (err) {
      toastStore.error(botErrorMessage(err));
    } finally {
      botBusyId = null;
    }
  }

  async function createBotForUser() {
    const name = botNameDraft.trim();
    if (!name || botCreating) return;
    botCreating = true;
    botToken = null;
    botTokenVisible = false;
    try {
      const created = await createBot({ name, description: botDescDraft });
      botToken = created.token;
      myBots = [created.bot, ...myBots.filter((entry) => entry.id !== created.bot.id)];
      if (!inviteBotId && created.bot.id) inviteBotId = created.bot.id;
      botNameDraft = '';
      botDescDraft = '';
      toastStore.success('Bot oluşturuldu.');
    } catch (err) {
      toastStore.error(botErrorMessage(err));
    } finally {
      botCreating = false;
    }
  }

  async function copyBotToken() {
    if (!botToken) return;
    const ok = await copyText(botToken);
    if (ok) toastStore.success('Token kopyalandı.');
    else toastStore.error('Token kopyalanamadı.');
  }

  async function inviteSelectedBot() {
    if (!spaceId || !inviteBotId || botInviteBusy) return;
    botInviteBusy = true;
    const known = myBots.find((entry) => entry.id === inviteBotId);
    try {
      await inviteBot(spaceId, inviteBotId, inviteMask, {
        name: known?.displayName || known?.username,
        description: known?.description,
      });
      installedBots = [
        ...installedBots.filter((entry) => entry.id !== inviteBotId),
        {
          id: inviteBotId,
          name: known?.displayName || known?.username || 'Bot',
          description: known?.description ?? null,
          permissions: inviteMask,
          isLocal: true,
        },
      ];
      toastStore.success('Bot sunucuya eklendi.');
      void loadBotCommands(spaceId);
    } catch (err) {
      toastStore.error(botErrorMessage(err));
    } finally {
      botInviteBusy = false;
    }
  }

  async function resetSelectedBotToken() {
    if (!inviteBotId || botBusyId) return;
    const ok = await uiStore.confirm(
      'Token yenilenince botun mevcut tokenı geçersiz olur. Devam et?',
      { title: 'Token Yenile', confirmLabel: 'Yenile', danger: true },
    );
    if (!ok) return;
    botBusyId = inviteBotId;
    try {
      const result = await resetBotToken(inviteBotId);
      botToken = result.token;
      botTokenVisible = false;
      toastStore.success('Yeni token oluşturuldu.');
    } catch (err) {
      toastStore.error(botErrorMessage(err));
    } finally {
      botBusyId = null;
    }
  }
</script>

{#snippet permissionPicker(mask: number, onToggle: (bit: number) => void)}
  <div class="veil-bot-perms">
    {#each BOT_PERMISSIONS as permission (permission.key)}
      <label class="veil-bot-perm">
        <input
          type="checkbox"
          checked={(mask & permission.bit) !== 0}
          onchange={() => onToggle(permission.bit)}
        />
        <span>{permission.label}</span>
      </label>
    {/each}
  </div>
{/snippet}

{#if !space}
  <p class="veil-empty-inline">Topluluk bulunamadı.</p>
{:else}
  <div class="veil-space-settings-layout">
    <nav class="veil-space-settings-nav" aria-label="Topluluk ayarları sekmeleri">
      <div class="veil-space-nav-header">
        <Avatar name={space.name} hash={space.iconHash} size="md" />
        <div class="veil-space-nav-header-info">
          <div class="veil-space-nav-title">{space.name}</div>
          <div class="veil-space-nav-sub">{space.memberCount} üye{space.isOwner ? ' · Sahip' : ''}</div>
        </div>
      </div>

      <div class="veil-space-nav-scroll">
        {#each visibleGroups as group (group.label)}
          <div class="veil-settings-section-label">{group.label}</div>
          {#each TABS.filter(t => group.ids.includes(t.id)) as t (t.id)}
            <button
              class="veil-settings-nav-item"
              class:active={tab === t.id}
              onclick={() => (tab = t.id)}
              aria-current={tab === t.id ? 'page' : undefined}
            >
              <span class="veil-settings-nav-icon" aria-hidden="true"><Icon name={t.icon as IconName} size={17} /></span>
              <span class="veil-settings-nav-label">{t.label}</span>
            </button>
          {/each}
        {/each}
      </div>
    </nav>

    <div class="veil-space-settings-content" tabindex="-1">
      {#if loading}
        <div class="veil-spinner" style="margin: 4rem auto;"></div>
      {:else}
        <!-- ── GENEL ─────────────────────────────────────────────── -->
        {#if tab === 'general'}
        <div class="veil-settings-group">
          <div class="veil-settings-group-label">Topluluk Görünümü</div>
          <div class="veil-space-hero" style="aspect-ratio: {bannerLayout.aspectRatio};">
            {#if space.bannerHash}
              <BannerImage hash={space.bannerHash} alt="" class="veil-space-hero-banner" />
            {:else}
              <div class="veil-space-hero-banner veil-space-hero-placeholder" aria-hidden="true"></div>
            {/if}
            <div class="veil-space-hero-overlay">
              <Avatar name={space.name} hash={space.iconHash} size="lg" />
              <div class="veil-space-hero-info">
                <div class="veil-space-hero-name">{space.name}</div>
                <div class="veil-space-hero-meta">{space.memberCount} üye{space.isOwner ? ' · sahibi' : ''}</div>
              </div>
            </div>
          </div>
          {#if canManageSpace}
            <div class="veil-space-media-actions">
              <button class="btn btn-secondary btn-sm" onclick={changeSpaceIcon} disabled={mediaBusy}>
                <Icon name="camera" size={13} />
                İkon Değiştir
              </button>
              {#if space.iconHash}
                <button class="btn btn-ghost btn-sm" onclick={removeSpaceIcon}>İkonu Kaldır</button>
              {/if}
              <button class="btn btn-secondary btn-sm" onclick={changeSpaceBanner} disabled={mediaBusy}>
                <Icon name="image" size={13} />
                Banner Yükle
              </button>
              {#if space.bannerHash}
                <button class="btn btn-ghost btn-sm" onclick={removeSpaceBanner}>Bannerı Kaldır</button>
              {/if}
            </div>
          {/if}
          <div class="veil-settings-row veil-settings-row-stack">
            <div class="veil-settings-row-info">
              <label class="veil-settings-row-label" for="space-name-input">Topluluk Adı</label>
              <p class="veil-settings-row-desc">Topluluklarında görünen ad (en fazla 64 karakter).</p>
            </div>
            <form class="veil-displayname-form" onsubmit={(e) => { e.preventDefault(); if (canManageSpace) saveSpaceName(); }}>
              <input
                id="space-name-input"
                class="veil-input"
                bind:value={nameDraft}
                maxlength={64}
                autocomplete="off"
                placeholder="Topluluk adı"
                disabled={!canManageSpace}
              />
              {#if canManageSpace}
                <button class="btn btn-primary btn-sm" type="submit" disabled={savingName || !nameDraft.trim() || nameDraft.trim() === committedName}>
                  {savingName ? 'Kaydediliyor…' : 'Kaydet'}
                </button>
              {/if}
            </form>
          </div>
          <div class="veil-settings-row veil-settings-row-stack">
            <div class="veil-settings-row-info">
              <label class="veil-settings-row-label" for="space-desc-input">Açıklama</label>
              <p class="veil-settings-row-desc">Yeni üyelerin topluluğu tanıması için kısa bir tanıtım (en fazla 300 karakter). Yalnızca cihazında saklanır.</p>
            </div>
            <textarea
              id="space-desc-input"
              class="veil-input veil-bio-input"
              bind:value={descDraft}
              rows={2}
              maxlength={300}
              placeholder="Topluluğun hakkında…"
              disabled={!canManageSpace}
            ></textarea>
            {#if canManageSpace}
              <div class="veil-bio-actions">
                <span class="veil-bio-count">{descDraft.length}/300</span>
                <button class="btn btn-primary btn-sm" onclick={saveSpaceDesc} disabled={savingDesc || descDraft.trim() === committedDesc}>
                  {savingDesc ? 'Kaydediliyor…' : 'Kaydet'}
                </button>
              </div>
            {/if}
          </div>

          <div class="veil-settings-divider"></div>
          <div class="veil-settings-group-label" style="color: var(--veil-danger); margin-top: var(--space-4);">Tehlikeli Bölge</div>
          <div class="veil-settings-row">
            <div class="veil-settings-row-info">
              <div class="veil-settings-row-label" style="color: var(--veil-danger);">
                {space.isOwner ? 'Topluluğu Sil' : 'Topluluktan Ayrıl'}
              </div>
              <p class="veil-settings-row-desc">
                {space.isOwner
                  ? 'Topluluğu ve tüm kanallarını kalıcı olarak siler. Bu işlem geri alınamaz.'
                  : 'Bu topluluktan ayrılırsın. Tekrar katılmak için davet linkine veya açık topluluk listesine ihtiyacın olur.'}
              </p>
            </div>
            <button class="btn btn-danger btn-sm" onclick={leaveOrDeleteThisSpace}>
              <Icon name={space.isOwner ? 'trash' : 'log-out'} size={14} />
              {space.isOwner ? 'Topluluğu Sil' : 'Topluluktan Ayrıl'}
            </button>
          </div>
        </div>
      {/if}

      <!-- ── KANALLAR ──────────────────────────────────────────── -->
      {#if tab === 'channels'}
        <div class="veil-settings-group">
          <div class="veil-settings-group-label">Kanallar</div>
          {#each channels.filter(c => c.channelType !== 'category') as ch (ch.id)}
            <div class="veil-settings-row">
              <div class="veil-settings-row-info">
                <div class="veil-settings-row-label">
                  <span class="veil-channel-type-badge">{ch.channelType === 'voice' ? '🔊' : ch.channelType === 'announcement' ? '📣' : ch.channelType === 'forum' ? '💬' : '#'}</span>
                  {ch.name}
                  {#if ch.isNsfw}
                    <span class="badge-nsfw">NSFW</span>
                  {/if}
                </div>
                <div class="veil-settings-row-desc">
                  {ch.channelType === 'voice' ? 'Ses kanalı' : ch.channelType === 'announcement' ? 'Duyuru kanalı' : ch.channelType === 'forum' ? 'Forum kanalı' : 'Metin kanalı'}{ch.isE2ee ? ' · E2EE' : ''}
                </div>
              </div>
              <div class="veil-channel-actions">
                {#if canManageChannels}
                  <button
                    class="btn btn-secondary btn-sm"
                    title="Kanalı düzenle ve izinleri ayarla"
                    onclick={() => uiStore.openModal('channel-edit', { spaceId: space?.id, channelId: ch.id })}
                  >
                    <Icon name="settings" size={13} />
                    Düzenle & İzinler
                  </button>
                  <button class="btn-icon" title="Kanalı sil" aria-label="{ch.name} kanalını sil" onclick={() => deleteChannel(ch.id)}>
                    <Icon name="trash" size={16} />
                  </button>
                {/if}
              </div>
            </div>
          {/each}

          {#if canManageChannels}
            <div class="veil-create-channel">
              <input
                class="veil-input"
                bind:value={newChannelName}
                placeholder="Yeni kanal adı"
                aria-label="Yeni kanal adı"
                maxlength={64}
              />
              <VeilSelect
                options={[
                  { value: 'text', label: 'Metin' },
                  { value: 'voice', label: 'Ses' },
                  { value: 'announcement', label: 'Duyuru' },
                  { value: 'forum', label: 'Forum' },
                ]}
                value={newChannelType}
                onChange={(v) => (newChannelType = v as ChannelType)}
              />
              <button class="btn btn-primary btn-sm" onclick={createChannel} disabled={!newChannelName.trim()}>Ekle</button>
            </div>
          {/if}
        </div>
      {/if}

      <!-- ── E2EE KANALLAR ─────────────────────────────────────── -->
      {#if tab === 'e2ee'}
        {#if e2eeChannels.length > 0}
          <div class="veil-settings-group">
            <div class="veil-settings-group-label">E2EE Kanallar</div>
            {#each e2eeChannels as ch (ch.id)}
              <div class="veil-settings-row veil-e2ee-row">
                <div class="veil-settings-row-info">
                  <div class="veil-settings-row-label">
                    <Icon name="lock" size={13} class="veil-e2ee-mini" />
                    {ch.name}
                  </div>
                  <div class="veil-settings-row-desc">
                    {ch.channelType === 'voice' ? 'Ses kanalı' : 'Metin kanalı'} · Uçtan uca şifreli
                  </div>
                </div>
                <div class="veil-e2ee-actions">
                  <button class="btn btn-secondary btn-sm" onclick={() => generateMyKeyPackage(ch.id)} title="Katılmak için sahibine göndereceğin davet kodunu üret">
                    Davet kodun
                  </button>
                  <button class="btn btn-secondary btn-sm" onclick={() => consumeMyWelcome(ch.id)} title="Sahip seni ekledikten sonra anahtarı al">
                    Anahtarını al
                  </button>
                  {#if space.isOwner}
                    <button class="btn btn-secondary btn-sm" onclick={() => (inviteChannelId = inviteChannelId === ch.id ? null : ch.id)}>
                      Üye ekle
                    </button>
                  {/if}
                </div>
              </div>
              {#if inviteChannelId === ch.id}
                <div class="veil-e2ee-invite veil-pop-in">
                  <VeilSelect
                    options={members.map(m => ({ value: m.userId, label: m.displayName || m.username }))}
                    value={inviteMemberId}
                    label="Üye"
                    onChange={(v) => (inviteMemberId = v)}
                  />
                  <textarea
                    class="veil-input veil-e2ee-kp"
                    bind:value={inviteKeyPackage}
                    rows={3}
                    placeholder="Üyenin davet kodu (key package) — üye 'Davet kodun' ile üretir ve sana iletir"
                    aria-label="Davet kodu"
                  ></textarea>
                  <button class="btn btn-primary btn-sm" onclick={sendInvite} disabled={!inviteMemberId || !inviteKeyPackage.trim() || inviteBusy}>
                    {inviteBusy ? 'Ekleniyor…' : 'E2EE\'ye ekle'}
                  </button>
                </div>
              {/if}
              {#if myKeyPackage}
                <div class="veil-e2ee-mykp">
                  <code>{myKeyPackage.slice(0, 64)}…</code>
                  <button
                    class="btn-icon"
                    title="Kodu kopyala"
                    aria-label="Davet kodunu kopyala"
                    onclick={async () => { await copyText(myKeyPackage!); toastStore.success('Kod kopyalandı.'); }}
                  >
                    <Icon name="copy" size={14} />
                  </button>
                </div>
              {/if}
            {/each}
          </div>
        {:else}
          <p class="veil-empty-inline">Henüz şifreli kanal yok. Yeni oluşturulan tüm kanallar otomatik olarak uçtan uca şifrelenir.</p>
        {/if}
      {/if}

      <!-- ── ROLLER ────────────────────────────────────────────── -->
      {#if tab === 'roles'}
        <div class="veil-settings-group">
          <div class="veil-settings-group-header-row">
            <div>
              <div class="veil-settings-group-label">Roller & Hiyerarşi ({roles.length})</div>
              <p class="veil-settings-row-desc" style="margin-top:2px;">
                Listenin üstündeki roller daha yüksek yetkiye sahiptir. Ok butonlarıyla rol sırasını değiştirebilirsiniz.
              </p>
            </div>
            {#if canManageRoles}
              <button
                class="btn btn-primary btn-sm"
                onclick={() => uiStore.openModal('role-editor', { role: null, spaceId: space.id })}
              >
                <Icon name="plus" size={14} />
                Yeni Rol
              </button>
            {/if}
          </div>

          <div class="roles-hierarchy-list">
            {#each roles as role, index (role.id)}
              <div class="veil-settings-row veil-role-row">
                <!-- Reorder controls -->
                {#if canManageRoles}
                  <div class="role-reorder-controls">
                    <button
                      type="button"
                      class="btn-icon btn-icon-xs"
                      disabled={index === 0}
                      onclick={() => moveRoleUp(index)}
                      title="Yukarı taşı (Daha yüksek yetki)"
                      aria-label="Yukarı taşı"
                    >
                      <Icon name="arrow-up" size={12} />
                    </button>
                    <button
                      type="button"
                      class="btn-icon btn-icon-xs"
                      disabled={index === roles.length - 1}
                      onclick={() => moveRoleDown(index)}
                      title="Aşağı taşı (Daha düşük yetki)"
                      aria-label="Aşağı taşı"
                    >
                      <Icon name="arrow-down" size={12} />
                    </button>
                  </div>
                {/if}

                <div class="veil-settings-row-info">
                  <div class="veil-settings-row-label">
                    {#if role.color}
                      <span class="veil-role-dot" style="background:{role.color};" aria-hidden="true"></span>
                    {/if}
                    <span class="role-name-text">{role.name}</span>
                    <span class="role-rank-badge">#{index + 1}</span>
                    {#if role.permissions.includes('administrator')}
                      <span class="role-admin-badge" title="Tüm izinlere koşulsuz sahip">Yönetici</span>
                    {/if}
                  </div>
                  <div class="veil-settings-row-desc">
                    {role.permissions.includes('administrator') ? 'Tüm izinlere sahip (Admin)' : `${role.permissions.length} aktif izin`}
                  </div>
                </div>

                {#if canManageRoles}
                  <div class="veil-member-actions">
                    <button
                      class="btn btn-secondary btn-sm"
                      onclick={() => uiStore.openModal('role-editor', { role, spaceId: space.id })}
                    >
                      Düzenle
                    </button>
                    <button
                      class="btn-icon veil-role-delete"
                      title="Rolü sil"
                      aria-label="{role.name} rolünü sil"
                      onclick={() => deleteRole(role)}
                    >
                      <Icon name="trash" size={14} />
                    </button>
                  </div>
                {/if}
              </div>
            {/each}
          </div>
        </div>
      {/if}

      <!-- ── ÜYELER ────────────────────────────────────────────── -->
      {#if tab === 'members'}
        <div class="veil-settings-group">
          <div class="veil-settings-group-label">Üyeler ({members.length})</div>
          {#each members as m (m.userId)}
            <div class="veil-settings-row veil-member-row">
              <div class="veil-settings-row-info">
                <div class="veil-settings-row-label">
                  <Avatar name={m.displayName || m.username} size="sm" hash={m.avatarHash} />
                  <span class="veil-member-name-text">{m.displayName || m.username}</span>
                </div>
                <div class="veil-settings-row-desc">
                  @{m.username}
                  {#if m.roleIds.length > 0}
                    <span class="veil-member-role-chips">
                      {#each m.roleIds.slice(0, 3) as rid (rid)}
                        {@const role = roles.find(r => r.id === rid)}
                        {#if role}
                          <span class="veil-member-role-chip" class:colored={!!role.color} style={role.color ? `--role-color:${role.color}` : ''}>
                            {role.name}
                          </span>
                        {/if}
                      {/each}
                      {#if m.roleIds.length > 3}+{m.roleIds.length - 3}{/if}
                    </span>
                  {/if}
                </div>
              </div>
              <div class="veil-member-actions">
                {#if m.userId === space?.ownerId}
                  <span class="veil-owner-badge" title="Topluluk Kurucusu & Sahibi">
                    👑 Sahip
                  </span>
                {/if}
                {#if canManageRoles && m.userId !== space.ownerId}
                  <button class="btn btn-secondary btn-sm" title="Rolleri Yönet" onclick={() => openRoleAssign(m)}>
                    <Icon name="shield" size={13} />
                    Roller
                  </button>
                {/if}
                {#if isOwner && m.userId !== space.ownerId}
                  <button class="btn btn-secondary btn-sm" title="Sahipliği Devret" onclick={() => transferOwnershipToMember(m)}>
                    <Icon name="key" size={13} />
                    Sahipliği Aktar
                  </button>
                {/if}
                {#if canModerate && m.userId !== space.ownerId}
                  <button class="btn btn-secondary btn-sm" title="Geçici sustur" onclick={() => timeoutMember(m)}>
                    <Icon name="moon" size={13} />
                  </button>
                {/if}
                {#if canKick && m.userId !== space.ownerId}
                  <button class="btn btn-secondary btn-sm" title="Topluluktan at" onclick={() => kickMember(m)}>
                    <Icon name="logout" size={13} />
                  </button>
                {/if}
                {#if canBan && m.userId !== space.ownerId}
                  <button class="btn btn-danger btn-sm" title="Yasakla" onclick={() => banMember(m)}>
                    <Icon name="x" size={13} />
                  </button>
                {/if}
              </div>
            </div>
          {/each}
        </div>

        {#if bans.length > 0}
          <div class="veil-settings-group">
            <div class="veil-settings-group-label">Yasaklılar ({bans.length})</div>
            {#each bans as b (b.userId)}
              <div class="veil-settings-row">
                <div class="veil-settings-row-info">
                  <div class="veil-settings-row-label">{b.displayName || b.username}</div>
                  <div class="veil-settings-row-desc">
                    @{b.username}
                    {#if b.reason}<span class="veil-ban-reason">· {b.reason}</span>{/if}
                  </div>
                </div>
                {#if canBan}
                  <button class="btn btn-secondary btn-sm" onclick={() => unbanMember(b)}>Yasağı Kaldır</button>
                {/if}
              </div>
            {/each}
          </div>
        {/if}
      {/if}

      <!-- ── DAVETLER ──────────────────────────────────────────── -->
      {#if tab === 'invites'}
        <div class="veil-settings-group">
          <div class="veil-settings-group-header-row">
            <div>
              <div class="veil-settings-group-label">Aktif Davet Bağlantıları ({activeInvites.length})</div>
              <p class="veil-settings-row-desc" style="margin-top:2px;">
                Süreli veya kullanım limitli davet linkleri oluştur, aktif linkleri yönet ve istemediklerini sil.
              </p>
            </div>
            <button
              type="button"
              class="btn btn-secondary btn-sm"
              title="Davet listesini yenile"
              onclick={reloadInvites}
            >
              <Icon name="refresh-cw" size={13} />
              Yenile
            </button>
          </div>

          <!-- Yeni Davet Bağlantısı Oluştur -->
          <div class="veil-invite-create-card">
            <div class="veil-invite-create-grid">
              <VeilSelect
                label="Geçerlilik Süresi (Deaktif Olma)"
                options={INVITE_EXPIRY_OPTIONS}
                value={inviteExpirySeconds}
                onChange={(v) => (inviteExpirySeconds = v)}
              />
              <VeilSelect
                label="Kullanım Limiti"
                options={INVITE_MAX_USES_OPTIONS}
                value={inviteMaxUses}
                onChange={(v) => (inviteMaxUses = v)}
              />
            </div>
            <div class="veil-invite-create-actions">
              <button
                type="button"
                class="btn btn-primary btn-sm"
                onclick={createInvite}
                disabled={creatingInvite}
              >
                <Icon name="plus" size={14} />
                {creatingInvite ? 'Oluşturuluyor…' : 'Yeni Davet Bağlantısı Oluştur'}
              </button>
            </div>
          </div>

          <!-- Aktif Davetler Listesi -->
          {#if activeInvites.length === 0}
            <p class="veil-empty-inline">Henüz aktif davet bağlantısı yok. Yukarıdan süre seçip yeni bir davet linki oluşturabilirsin.</p>
          {:else}
            <div class="veil-active-invites-list">
              {#each activeInvites as inv (inv.code)}
                <div class="veil-settings-row veil-invite-item-row">
                  <div class="veil-settings-row-info">
                    <div class="veil-invite-item-code-row">
                      <code class="veil-invite-item-url" data-streamer-mask="invite" data-auto-protect="secret">
                        {$streamerMode.enabled && $streamerMode.hideInviteLinks ? maskInviteLink(inv.code) : inviteUrl(inv)}
                      </code>
                    </div>
                    <div class="veil-settings-row-desc veil-invite-item-meta">
                      <span title={formatInviteExpiryDate(inv.expiresAt)}>
                        <Icon name="clock" size={11} />
                        {formatInviteRemaining(inv.expiresAt)}
                      </span>
                      <span>·</span>
                      <span>
                        <Icon name="users" size={11} />
                        Kullanım: {formatInviteUsage(inv)}
                      </span>
                      {#if inv.creatorName}
                        <span>·</span>
                        <span>Oluşturan: {inv.creatorName}</span>
                      {/if}
                    </div>
                  </div>
                  <div class="veil-member-actions">
                    <button
                      type="button"
                      class="btn btn-secondary btn-sm"
                      title="Davet linkini kopyala"
                      onclick={() => copyInviteItem(inv)}
                    >
                      <Icon name={copiedInviteCode === inv.code ? 'check' : 'copy'} size={13} />
                      {copiedInviteCode === inv.code ? 'Kopyalandı' : 'Kopyala'}
                    </button>
                    {#if canRevokeInvite(inv)}
                      <button
                        type="button"
                        class="btn btn-danger btn-sm"
                        title="Davet linkini sil / iptal et"
                        aria-label="{inv.code} davetini sil"
                        disabled={revokingInviteCode === inv.code}
                        onclick={() => revokeInviteItem(inv)}
                      >
                        <Icon name="trash" size={13} />
                        Sil
                      </button>
                    {/if}
                  </div>
                </div>
              {/each}
            </div>
          {/if}
        </div>

        <div class="veil-settings-group">
          <div class="veil-settings-group-label">Özel Topluluk Bağlantısı</div>
          <p class="veil-settings-row-desc veil-note">
            Topluluğun için kısa ve akılda kalıcı bir bağlantı al: <code>ldchat://join/<b>adın</b></code>.
            Bu bağlantı <strong>yalnızca bir kez alınabilir</strong> ve sonradan değiştirilemez ya da iptal edilemez —
            paylaşan herkes bu bağlantıyla topluluğa katılabilir.
          </p>
          {#if customLinkValue}
            <div class="veil-invite-code" aria-label="Özel topluluk bağlantısı">
              <code data-streamer-mask="invite" data-auto-protect="secret">
                {$streamerMode.enabled && $streamerMode.hideInviteLinks ? maskInviteLink(customLinkValue) : `ldchat://join/${customLinkValue}`}
              </code>
              <button class="btn btn-secondary btn-sm" onclick={copyCustomLink} title="Bağlantıyı kopyala">
                <Icon name="copy" size={13} />
                Kopyala
              </button>
            </div>
            <p class="veil-settings-row-desc veil-note">Bu bağlantı bir kez alındı, değiştirilemez.</p>
          {:else if space?.isOwner}
            <div class="veil-create-channel">
              <input
                class="veil-input veil-mono-input"
                bind:value={customLinkDraft}
                placeholder="topluluk-adin (küçük harf, rakam, tire)"
                aria-label="Özel bağlantı adı"
                maxlength={32}
                autocomplete="off"
                spellcheck={false}
                onkeydown={(e) => { if (e.key === 'Enter') claimCustomLink(); }}
              />
              <button class="btn btn-primary btn-sm" onclick={claimCustomLink} disabled={customLinkBusy || !customLinkDraft.trim()}>
                {customLinkBusy ? 'Alınıyor…' : 'Bağlantıyı Al'}
              </button>
            </div>
            {#if customLinkError}
              <p class="veil-form-error" role="alert">{customLinkError}</p>
            {/if}
            <p class="veil-settings-row-desc veil-note">
              Özel bağlantı almadan da yukarıdaki süreli davet bağlantılarını sınırsızca yönetebilirsin.
            </p>
          {:else}
            <p class="veil-settings-row-desc">Bu topluluk sahibi özel bağlantı almamış. Yukarıdaki davet linkleriyle katılınabilir.</p>
          {/if}

          <div class="veil-server-link">
            <button class="btn btn-secondary btn-sm" onclick={copyServerLink} title="ldchat://server/... bağlantısını kopyala">
              <Icon name="link" size={13} />
              Topluluk bağlantısını kopyala
            </button>
            <span class="veil-settings-row-desc">Yüklü Velavox'ta bu topluluğu doğrudan açar.</span>
          </div>
        </div>
      {/if}

      <!-- ── BOTLAR & ENTEGRASYONLAR ───────────────────────────── -->
      {#if tab === 'bots'}
        <div class="veil-settings-group">
          <div class="veil-settings-group-label">Sunucu ID</div>
          <div class="veil-bot-id-row">
            <code class="veil-bot-id">{spaceId ?? '—'}</code>
            <button class="btn btn-secondary btn-sm" onclick={copyServerId} disabled={!spaceId}>
              <Icon name="copy" size={13} />
              <span>{serverIdCopied ? 'Kopyalandı ✓' : 'Kopyala'}</span>
            </button>
          </div>
          <p class="veil-settings-row-desc">Bot panellerinde ve API yanıtlarında bu ID görünür.</p>
        </div>

        <div class="veil-settings-group">
          <div class="veil-settings-group-label">Kurulu Botlar</div>
          {#if botsLoading && installedBots.length === 0}
            <div class="veil-bot-loading">
              <span class="veil-spinner veil-spinner-sm" aria-hidden="true"></span>
              Botlar yükleniyor…
            </div>
          {:else if installedBots.length === 0}
            <p class="veil-settings-row-desc">
              {botsError ?? 'Bu sunucuda kurulu bot yok. Aşağıdan bir bot oluşturup ekleyebilirsin.'}
            </p>
          {:else}
            <div class="veil-bot-list">
              {#each installedBots as bot (bot.id)}
                {@const status = botStatus(bot)}
                {@const botCommandsForBot = commandsOf(bot.id)}
                <div class="veil-bot-card">
                  <div class="veil-bot-card-head">
                    <div class="veil-bot-avatar" aria-hidden="true">{bot.name.slice(0, 1).toUpperCase() || 'B'}</div>
                    <div class="veil-bot-title">
                      <span class="veil-bot-card-name" title={bot.name}>{bot.name}</span>
                      <span class="veil-bot-badge">BOT</span>
                      <span class="veil-bot-dot {status.className}" title={status.label} aria-hidden="true"></span>
                    </div>
                    <div class="veil-bot-card-actions">
                      <button class="btn btn-secondary btn-sm" onclick={() => openBotPermissions(bot)} disabled={botBusyId === bot.id}>İzinleri Düzenle</button>
                      <button class="btn btn-ghost btn-sm" onclick={() => toggleBotCommands(bot.id)} aria-expanded={commandsFor === bot.id}>
                        Kayıtlı Komutlar ({botCommandsForBot.length})
                        <Icon name={commandsFor === bot.id ? 'chevron-up' : 'chevron-down'} size={13} />
                      </button>
                      <button class="btn btn-danger btn-sm" onclick={() => removeInstalledBot(bot)} disabled={botBusyId === bot.id}>Sunucudan Çıkar</button>
                    </div>
                  </div>
                  <div class="veil-bot-card-meta">
                    <span>{status.label}</span>
                    <span class="veil-bot-sep">•</span>
                    <span>{commandsLoading ? 'komutlar yükleniyor…' : `${botCommandsForBot.length} kayıtlı komut`}</span>
                  </div>
                  {#if bot.description}<p class="veil-bot-card-desc">{bot.description}</p>{/if}
                  <div class="veil-bot-chips">
                    {#if bot.permissions === null}
                      <span class="veil-bot-chip unknown">İzinler bilinmiyor</span>
                    {:else if permissionLabels(bot.permissions).length === 0}
                      <span class="veil-bot-chip unknown">İzin yok</span>
                    {:else}
                      {#each permissionLabels(bot.permissions) as label (label)}<span class="veil-bot-chip">{label}</span>{/each}
                    {/if}
                  </div>
                  {#if commandsFor === bot.id}
                    <div class="veil-bot-commands">
                      {#if commandsLoading}
                        <div class="veil-bot-loading">
                          <span class="veil-spinner veil-spinner-sm" aria-hidden="true"></span>
                          Komutlar yükleniyor…
                        </div>
                      {:else if botCommandsForBot.length === 0}
                        <p class="veil-settings-row-desc">
                          {commandsError ?? 'Bu bot henüz komut kaydetmedi (PUT /bot/commands).'}
                        </p>
                      {:else}
                        <ul>
                          {#each botCommandsForBot as command (command.id)}
                            <li>
                              <code>/{command.name}{command.optionsHint ? ` ${command.optionsHint}` : ''}</code>
                              <span>{command.description || 'Açıklama yok.'}</span>
                            </li>
                          {/each}
                        </ul>
                      {/if}
                    </div>
                  {/if}
                  {#if botPermEditId === bot.id}
                    <div class="veil-bot-perm-panel">
                      {@render permissionPicker(botPermDraft, (bit) => (botPermDraft = toggleMask(botPermDraft, bit)))}
                      <div class="veil-bot-perm-actions">
                        <button class="btn btn-ghost btn-sm" onclick={() => (botPermEditId = null)}>Vazgeç</button>
                        <button
                          class="btn btn-primary btn-sm"
                          onclick={() => saveBotPermissions(bot)}
                          disabled={botBusyId === bot.id}
                        >İzinleri Kaydet</button>
                      </div>
                    </div>
                  {/if}
                </div>
              {/each}
            </div>
          {/if}
          {#if botsError && installedBots.length > 0}
            <p class="veil-form-error" role="alert">{botsError}</p>
          {/if}
        </div>

        <div class="veil-settings-group">
          <div class="veil-settings-group-label">Yeni Bot Oluştur</div>
          <p class="veil-settings-row-desc">
            Bot için bir ad ve açıklama gir. Oluşturduğunda token yalnızca bir kez gösterilir.
          </p>
          <div class="veil-bot-form">
            <input
              class="veil-input"
              bind:value={botNameDraft}
              maxlength={64}
              placeholder="Bot adı"
              aria-label="Bot adı"
              autocomplete="off"
            />
            <input
              class="veil-input"
              bind:value={botDescDraft}
              maxlength={200}
              placeholder="Açıklama (isteğe bağlı)"
              aria-label="Bot açıklaması"
              autocomplete="off"
            />
            <button
              class="btn btn-primary btn-sm"
              onclick={createBotForUser}
              disabled={botCreating || !botNameDraft.trim()}
            >{botCreating ? 'Oluşturuluyor…' : 'Bot Oluştur'}</button>
          </div>
        </div>

        <div class="veil-settings-group">
          <div class="veil-settings-group-label">Bot ID ile Ekle</div>
          <p class="veil-settings-row-desc">
            Başka biri tarafından oluşturulmuş bir botu, ID'sini yapıştırarak ekle.
          </p>
          <div class="veil-bot-form">
            <input
              class="veil-input veil-mono-input"
              bind:value={pasteBotId}
              placeholder="00000000-0000-0000-0000-000000000000"
              aria-label="Eklenecek bot ID"
              autocomplete="off"
              spellcheck={false}
            />
            <button
              class="btn btn-primary btn-sm"
              onclick={() => void inviteByPastedId()}
              disabled={pasteInviteBusy || !pasteBotId.trim()}
            >{pasteInviteBusy ? 'Ekleniyor…' : 'Ekle'}</button>
          </div>
          {@render permissionPicker(pasteMask, (bit) => (pasteMask = toggleMask(pasteMask, bit)))}
        </div>

        <div class="veil-settings-group">
          <div class="veil-settings-group-label">Sunucuya Bot Ekle</div>
          {#if myBotsLoading && myBots.length === 0}
            <div class="veil-bot-loading">
              <span class="veil-spinner veil-spinner-sm" aria-hidden="true"></span>
              Botların yükleniyor…
            </div>
          {:else if myBotsError}
            <p class="veil-settings-row-desc">Botların alınamadı. Bot servisi şu an kullanılamıyor olabilir.</p>
          {:else if myBots.length === 0}
            <p class="veil-settings-row-desc">Henüz botun yok. Yukarıdan bir bot oluştur.</p>
          {:else}
            <div class="veil-bot-form">
              <select class="veil-input" bind:value={inviteBotId} aria-label="Eklenecek bot">
                {#each myBots as bot (bot.id)}
                  <option value={bot.id}>{bot.displayName || bot.username || 'Bot'}</option>
                {/each}
              </select>
              <button
                class="btn btn-primary btn-sm"
                onclick={inviteSelectedBot}
                disabled={botInviteBusy || !inviteBotId}
              >{botInviteBusy ? 'Ekleniyor…' : 'Sunucuya Ekle'}</button>
              <button
                class="btn btn-ghost btn-sm"
                onclick={resetSelectedBotToken}
                disabled={!inviteBotId || Boolean(botBusyId)}
                title="Yeni token üret (eski token geçersiz olur)"
              >Token Yenile</button>
            </div>
            {@render permissionPicker(inviteMask, (bit) => (inviteMask = toggleMask(inviteMask, bit)))}
          {/if}
        </div>

        {#if botToken}
          <div class="veil-settings-group">
            <div class="veil-settings-group-label">Bot Tokenı</div>
            <div class="veil-bot-token">
              <div class="veil-bot-token-warn">
                <Icon name="shield" size={13} />
                Bu token bir daha gösterilmeyecek
              </div>
              <div class="veil-bot-token-row">
                <input
                  class="veil-input veil-mono-input"
                  readonly
                  value={botTokenVisible ? botToken : '•'.repeat(32)}
                  aria-label="Bot token"
                  spellcheck={false}
                />
                <button class="btn btn-secondary btn-sm" onclick={() => (botTokenVisible = !botTokenVisible)}>
                  {botTokenVisible ? 'Gizle' : 'Göster'}
                </button>
                <button class="btn btn-secondary btn-sm" onclick={copyBotToken}>Kopyala</button>
              </div>
            </div>
          </div>
        {/if}
      {/if}
    {/if}
    </div>

    {#if roleAssignFor}
      <div class="veil-role-assign veil-pop-in" role="dialog" aria-label="Rol ata">
        <div class="veil-role-assign-head">
          <div class="veil-role-assign-title">
            <Avatar name={roleAssignFor.displayName || roleAssignFor.username} size="sm" hash={roleAssignFor.avatarHash} />
            <span>{roleAssignFor.displayName || roleAssignFor.username} için roller</span>
          </div>
          <button class="btn-icon" aria-label="Kapat" onclick={() => (roleAssignFor = null)}>
            <Icon name="x" size={14} />
          </button>
        </div>
        {#if roles.length === 0}
          <p class="veil-settings-row-desc">Henüz rol yok. Önce Roller sekmesinden rol oluştur.</p>
        {:else}
          <div class="veil-role-assign-list">
            {#each roles as role (role.id)}
              <label class="veil-perm-item">
                <input
                  type="checkbox"
                  checked={roleAssignDraft.includes(role.id)}
                  onchange={() => toggleRoleAssign(role.id)}
                />
                <span class="veil-role-assign-name">
                  {#if role.color}
                    <span class="veil-role-dot" style="background:{role.color};" aria-hidden="true"></span>
                  {/if}
                  {role.name}
                </span>
              </label>
            {/each}
          </div>
        {/if}
        <div class="veil-role-assign-actions">
          <button class="btn btn-secondary btn-sm" onclick={() => (roleAssignFor = null)}>Vazgeç</button>
          <button class="btn btn-primary btn-sm" onclick={saveRoleAssign} disabled={roleAssignBusy}>
            {roleAssignBusy ? 'Kaydediliyor…' : 'Kaydet'}
          </button>
        </div>
      </div>
    {/if}

    {#if iconCropSrc}
      <ImageCropModal
        src={iconCropSrc}
        shape="circle"
        aspectRatio={1}
        title="Topluluk İkonunu Ayarla"
        onSave={handleSpaceIconCropSave}
        onClose={() => { iconCropSrc = null; }}
      />
    {/if}

    {#if cropSrc}
      <BannerCropModal
        src={cropSrc}
        aspectRatio={bannerLayout.aspectRatio}
        exportWidth={bannerLayout.exportWidth}
        exportHeight={bannerLayout.exportHeight}
        title="Topluluk Bannerını Ayarla"
        previewMode="community"
        previewName={space?.name ?? ''}
        showCommunitySettings={canManageSpace}
        hasAvatarPreview={false}
        onSave={handleSpaceBannerCropSave}
        onClose={() => { cropSrc = null; }}
      />
    {/if}
  </div>
{/if}

<style>
  .veil-empty-inline { color: var(--veil-text-muted); padding: var(--space-4); }
  .veil-create-channel {
    display: flex;
    gap: var(--space-2);
    margin-top: var(--space-3);
  }
  .veil-role-dot {
    display: inline-block;
    width: 10px;
    height: 10px;
    border-radius: var(--radius-full);
    margin-right: var(--space-1);
  }
  .veil-invite-code {
    display: flex;
    align-items: center;
    gap: var(--space-3);
    padding: var(--space-3);
    background: var(--veil-bg-void);
    border: 1px solid var(--veil-border);
    border-radius: var(--radius-lg);
  }
  .veil-invite-code code {
    flex: 1;
    font-family: var(--font-mono);
    letter-spacing: 0.08em;
    user-select: text;
    word-break: break-all;
  }
  .veil-invite-create-card {
    padding: var(--space-3) var(--space-4);
    background: var(--veil-bg-elevated);
    border: 1px solid var(--veil-border-subtle);
    border-radius: var(--radius-lg);
    display: flex;
    flex-direction: column;
    gap: var(--space-3);
    margin-bottom: var(--space-3);
  }
  .veil-invite-create-grid {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: var(--space-3);
  }
  .veil-invite-create-actions {
    display: flex;
    justify-content: flex-end;
  }
  .veil-active-invites-list {
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
  }
  .veil-invite-item-row {
    flex-wrap: wrap;
    gap: var(--space-2);
  }
  .veil-invite-item-code-row {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    min-width: 0;
  }
  .veil-invite-item-url {
    font-family: var(--font-mono);
    font-size: var(--text-xs);
    font-weight: 700;
    color: var(--veil-brand);
    letter-spacing: 0.04em;
    user-select: text;
    word-break: break-all;
  }
  .veil-invite-item-meta {
    display: flex;
    align-items: center;
    gap: 6px;
    flex-wrap: wrap;
    margin-top: 2px;
  }
  .veil-invite-item-meta span {
    display: inline-flex;
    align-items: center;
    gap: 3px;
  }
  .veil-e2ee-row { flex-wrap: wrap; }
  .veil-e2ee-actions { display: flex; gap: var(--space-1); flex-wrap: wrap; }
  .veil-e2ee-invite {
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
    padding: var(--space-3);
    background: var(--veil-bg-elevated);
    border: 1px solid var(--veil-border-subtle);
    border-radius: var(--radius-lg);
    margin-bottom: var(--space-2);
  }
  .veil-e2ee-kp { resize: vertical; font-family: var(--font-mono); font-size: var(--text-xs); }
  .veil-e2ee-mykp {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    padding: var(--space-2) var(--space-3);
    background: var(--veil-bg-void);
    border: 1px solid var(--veil-border);
    border-radius: var(--radius-md);
    margin-bottom: var(--space-2);
  }
  .veil-e2ee-mykp code {
    flex: 1;
    font-family: var(--font-mono);
    font-size: var(--text-xs);
    color: var(--veil-text-secondary);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .veil-member-row { flex-wrap: wrap; }
  .veil-member-actions { display: flex; gap: var(--space-1); flex-shrink: 0; }
  .veil-ban-reason { color: var(--veil-text-muted); }
  .veil-server-link {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    margin-top: var(--space-2);
  }
  .veil-space-hero {
    position: relative;
    border-radius: var(--radius-xl);
    overflow: hidden;
    border: 1px solid var(--veil-border-subtle);
    margin-bottom: var(--space-4);
    background: var(--veil-bg-surface);
    width: 100%;
    height: auto;
    min-height: 0;
    max-height: none;
    box-shadow: var(--shadow-sm);
  }
  :global(.veil-space-hero-banner) {
    width: 100%;
    height: 100%;
    object-fit: cover;
    object-position: center;
    display: block;
  }
  .veil-space-hero-placeholder {
    width: 100%;
    height: 100%;
    background:
      radial-gradient(120% 160% at 15% 0%, var(--veil-brand-subtle), transparent 55%),
      linear-gradient(160deg, var(--veil-bg-surface), var(--veil-bg-void));
  }
  .veil-space-hero-overlay {
    position: absolute;
    inset: 0;
    background: linear-gradient(to top, rgba(10, 12, 18, 0.95) 0%, rgba(10, 12, 18, 0.6) 45%, transparent 100%);
    display: flex;
    align-items: flex-end;
    gap: var(--space-4);
    padding: var(--space-4) var(--space-5);
    z-index: var(--z-base);
  }
  .veil-space-hero-overlay :global(.veil-avatar) {
    border: 3px solid rgba(255, 255, 255, 0.25);
    border-radius: var(--radius-full);
    box-shadow: 0 4px 16px rgba(0, 0, 0, 0.6);
    flex-shrink: 0;
  }
  .veil-space-hero-info {
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 3px;
  }
  .veil-space-hero-name {
    font-size: var(--text-xl);
    font-weight: 700;
    letter-spacing: var(--tracking-tight);
    color: #ffffff;
    text-shadow: 0 2px 8px rgba(0, 0, 0, 0.85);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .veil-space-hero-meta {
    font-size: var(--text-xs);
    font-weight: 600;
    color: rgba(255, 255, 255, 0.8);
    text-shadow: 0 1px 4px rgba(0, 0, 0, 0.85);
  }
  .veil-owner-badge {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    padding: 3px 9px;
    border-radius: var(--radius-full);
    background: rgba(250, 179, 135, 0.16);
    border: 1px solid rgba(250, 179, 135, 0.4);
    color: #fab387;
    font-size: 11px;
    font-weight: 700;
    letter-spacing: 0.02em;
    user-select: none;
  }
  .veil-space-media-actions {
    display: flex;
    gap: var(--space-2);
    margin-bottom: var(--space-3);
    flex-wrap: wrap;
  }
  .veil-bio-input { resize: vertical; min-height: 56px; }
  .veil-bio-actions {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-3);
  }
  .veil-bio-count { font-size: var(--text-xs); color: var(--veil-text-muted); font-variant-numeric: tabular-nums; }
  .veil-displayname-form { display: flex; gap: var(--space-2); }
  .veil-displayname-form .veil-input { flex: 1; min-width: 0; }

  /* Discord tarzı dikey sol menü ve içerik düzeni */
  .veil-space-settings-layout {
    display: flex;
    min-height: min(640px, 78dvh);
    max-height: min(640px, 78dvh);
    margin: -1.25rem;
    overflow: hidden;
  }
  .veil-space-settings-nav {
    width: 230px;
    flex-shrink: 0;
    background: var(--veil-bg-raised);
    border-right: 1px solid var(--veil-border-subtle);
    display: flex;
    flex-direction: column;
    padding: var(--space-4) var(--space-3);
  }
  .veil-space-nav-header {
    display: flex;
    align-items: center;
    gap: var(--space-3);
    padding: var(--space-2) var(--space-2) var(--space-4) var(--space-2);
    border-bottom: 1px solid var(--veil-border-subtle);
    margin-bottom: var(--space-2);
  }
  .veil-space-nav-header-info { min-width: 0; }
  .veil-space-nav-title {
    font-weight: 700;
    font-size: var(--text-base);
    color: var(--veil-text-primary);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .veil-space-nav-sub {
    font-size: var(--text-xs);
    color: var(--veil-text-muted);
  }
  .veil-space-nav-scroll {
    flex: 1;
    overflow-y: auto;
    display: flex;
    flex-direction: column;
    gap: 2px;
  }
  .veil-space-settings-content {
    flex: 1;
    min-width: 0;
    padding: var(--space-5) var(--space-6);
    overflow-y: auto;
  }

  .veil-channel-type-badge { display: inline-block; width: 18px; text-align: center; margin-right: 2px; }
  .veil-role-row { flex-wrap: wrap; }
  .veil-role-delete { color: var(--veil-text-muted); }
  .veil-role-delete:hover { background: var(--veil-danger); color: #fff; }

  .veil-member-name-text { margin-left: var(--space-2); vertical-align: middle; }
  .veil-member-role-chips {
    display: inline-flex;
    gap: 3px;
    flex-wrap: wrap;
    margin-left: var(--space-1);
    vertical-align: middle;
  }
  .veil-member-role-chip {
    display: inline-flex;
    align-items: center;
    padding: 1px 6px;
    font-size: var(--text-xs);
    font-weight: 600;
    border-radius: var(--radius-full);
    background: var(--veil-bg-overlay);
    color: var(--veil-text-muted);
  }
  .veil-member-role-chip.colored {
    color: var(--role-color, var(--veil-brand));
    background: color-mix(in srgb, var(--role-color, var(--veil-brand)) 12%, transparent);
  }

  /* Rol atama paneli (üye satırından açılır) */
  .veil-role-assign {
    position: fixed;
    z-index: var(--z-modal);
    right: var(--space-5);
    bottom: var(--space-5);
    width: 320px;
    max-width: calc(100vw - var(--space-6));
    background: color-mix(in srgb, var(--veil-bg-raised) 96%, transparent);
    backdrop-filter: blur(14px);
    border: 1px solid var(--veil-border);
    border-radius: var(--radius-xl);
    box-shadow: var(--shadow-xl);
    padding: var(--space-4);
    display: flex;
    flex-direction: column;
    gap: var(--space-3);
  }
  .veil-role-assign-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
  }
  .veil-role-assign-title {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    font-weight: 600;
    font-size: var(--text-sm);
    min-width: 0;
  }
  .veil-role-assign-title span {
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .veil-role-assign-list {
    display: flex;
    flex-direction: column;
    gap: 2px;
    max-height: 260px;
    overflow-y: auto;
  }
  .veil-role-assign-name { display: inline-flex; align-items: center; gap: var(--space-1); }
  .veil-settings-group-header-row {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    gap: var(--space-3);
    margin-bottom: var(--space-2);
  }
  .role-reorder-controls {
    display: flex;
    flex-direction: column;
    gap: 2px;
    margin-right: var(--space-2);
  }
  .btn-icon-xs {
    width: 20px;
    height: 20px;
    padding: 0;
    border-radius: var(--radius-sm);
    display: flex;
    align-items: center;
    justify-content: center;
    background: var(--veil-bg-overlay);
    color: var(--veil-text-muted);
    border: none;
    cursor: pointer;
    transition: all var(--t-fast);
  }
  .btn-icon-xs:hover:not(:disabled) {
    background: var(--veil-bg-surface);
    color: var(--veil-text-primary);
  }
  .btn-icon-xs:disabled {
    opacity: 0.25;
    cursor: not-allowed;
  }
  .role-name-text {
    font-weight: 600;
  }
  .role-rank-badge {
    font-size: 10.5px;
    font-weight: 700;
    padding: 1px 6px;
    border-radius: var(--radius-full);
    background: var(--veil-bg-overlay);
    color: var(--veil-text-muted);
    margin-left: var(--space-1);
  }
  .role-admin-badge {
    font-size: 10px;
    font-weight: 700;
    padding: 1px 6px;
    border-radius: 4px;
    background: #eb4d4b;
    color: #ffffff;
    text-transform: uppercase;
    margin-left: var(--space-1);
  }

  /* ── Botlar & Entegrasyonlar ─────────────────────────────────── */
  .veil-bot-list {
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
    margin-top: var(--space-2);
  }
  .veil-bot-card {
    display: flex;
    flex-direction: column;
    gap: var(--space-3);
    padding: var(--space-3);
    background: #14181F;
    border: 1px solid #252B36;
    border-radius: 10px;
  }
  .veil-bot-card-head {
    display: flex;
    align-items: flex-start;
    gap: var(--space-3);
  }
  .veil-bot-avatar {
    width: 34px;
    height: 34px;
    border-radius: 10px;
    display: flex;
    align-items: center;
    justify-content: center;
    background: rgba(16, 185, 129, 0.15);
    color: #10B981;
    font-size: 15px;
    font-weight: 700;
    flex-shrink: 0;
  }
  .veil-bot-card-info {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 4px;
  }
  .veil-bot-card-name {
    display: flex;
    align-items: center;
    gap: 6px;
    font-size: 14px;
    font-weight: 600;
    color: var(--veil-text-primary);
  }
  .veil-bot-card-desc {
    margin: 0;
    font-size: 12px;
    color: var(--veil-text-muted);
    line-height: 1.4;
  }
  .veil-bot-card-actions {
    display: flex;
    gap: var(--space-2);
    flex-wrap: wrap;
    justify-content: flex-end;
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
  .veil-bot-chips {
    display: flex;
    flex-wrap: wrap;
    gap: 4px;
    margin-top: 2px;
  }
  .veil-bot-chip {
    padding: 1px 6px;
    border-radius: 4px;
    background: #1C212B;
    border: 1px solid #252B36;
    font-size: 11px;
    color: #D1D5DB;
  }
  .veil-bot-chip.unknown {
    color: #9CA3AF;
    font-style: italic;
  }
  .veil-bot-perm-panel {
    display: flex;
    flex-direction: column;
    gap: var(--space-3);
    padding-top: var(--space-3);
    border-top: 1px solid #252B36;
  }
  .veil-bot-perms {
    display: grid;
    grid-template-columns: repeat(2, minmax(0, 1fr));
    gap: 6px 12px;
  }
  .veil-bot-perm {
    display: flex;
    align-items: center;
    gap: 8px;
    font-size: 12.5px;
    color: var(--veil-text-secondary);
    cursor: pointer;
  }
  .veil-bot-perm input { accent-color: #10B981; }
  .veil-bot-perm-actions {
    display: flex;
    justify-content: flex-end;
    gap: var(--space-2);
  }
  .veil-bot-form {
    display: flex;
    gap: var(--space-2);
    flex-wrap: wrap;
    align-items: center;
    margin-top: var(--space-2);
  }
  .veil-bot-form .veil-input {
    flex: 1;
    min-width: 160px;
  }
  .veil-bot-form select.veil-input { max-width: 280px; }
  .veil-bot-token {
    margin-top: var(--space-3);
    padding: var(--space-3);
    background: var(--veil-bg-void);
    border: 1px solid #10B981;
    border-radius: 10px;
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
  }
  .veil-bot-token-warn {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    font-size: 12px;
    font-weight: 600;
    color: #10B981;
  }
  .veil-bot-token-row {
    display: flex;
    gap: var(--space-2);
    align-items: center;
    flex-wrap: wrap;
  }
  .veil-bot-token-row .veil-input {
    flex: 1;
    min-width: 180px;
  }
  .veil-bot-loading {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: var(--space-3) 0;
    font-size: 12.5px;
    color: var(--veil-text-muted);
  }
  .veil-bot-id-row {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    flex-wrap: wrap;
    margin-top: var(--space-2);
  }
  .veil-bot-id {
    flex: 1;
    min-width: 200px;
    padding: 7px 10px;
    background: #0B0D11;
    border: 1px solid #1E2430;
    border-radius: 8px;
    font-family: var(--font-mono);
    font-size: 11.5px;
    color: #D1D5DB;
    word-break: break-all;
  }
  .veil-bot-card-meta {
    display: flex;
    align-items: center;
    gap: 5px;
    font-size: 11px;
    color: var(--veil-text-muted);
    flex-wrap: wrap;
  }
  .veil-bot-dot {
    width: 7px;
    height: 7px;
    border-radius: 50%;
    flex-shrink: 0;
    background: #4B5563;
  }
  .veil-bot-dot.online { background: #10B981; box-shadow: 0 0 0 3px rgba(16, 185, 129, 0.16); }
  .veil-bot-dot.idle { background: #F59E0B; }
  .veil-bot-dot.offline { background: #4B5563; }
  .veil-bot-commands {
    padding: var(--space-3);
    background: #0B0D11;
    border: 1px solid #1E2430;
    border-radius: 8px;
  }
  .veil-bot-commands ul {
    margin: 0;
    padding: 0;
    list-style: none;
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  .veil-bot-commands li {
    display: flex;
    align-items: baseline;
    gap: 8px;
    flex-wrap: wrap;
    font-size: 12px;
    color: var(--veil-text-muted);
  }
  .veil-bot-commands code {
    font-family: var(--font-mono);
    font-size: 11.5px;
    color: #A7F3D0;
  }

  .veil-bot-card { background: var(--veil-bg-surface); border-color: var(--veil-border-subtle); gap: 8px; }
  .veil-bot-card-head { align-items: center; flex-wrap: wrap; }
  .veil-bot-title { display: flex; align-items: center; gap: 6px; min-width: 0; flex: 1; }
  .veil-bot-card-name { white-space: nowrap; overflow: hidden; text-overflow: ellipsis; min-width: 0; }
  .veil-bot-card-actions { margin-left: auto; justify-content: flex-end; }
  .veil-bot-card-meta { width: 100%; gap: 6px; margin-top: 2px; }
  .veil-bot-sep { color: var(--veil-text-muted); }
  .veil-bot-chips { width: 100%; gap: 6px; }
  .veil-bot-chip { white-space: nowrap; background: var(--veil-bg-elevated); border-color: var(--veil-border-subtle); color: var(--veil-text-secondary); }
  .veil-bot-chip.unknown { color: var(--veil-text-muted); }
  .veil-bot-perm-panel { border-top-color: var(--veil-border-subtle); }
  .veil-bot-commands { background: var(--veil-bg-base); border-color: var(--veil-border-subtle); }
  .veil-bot-commands code { color: var(--veil-brand); }
</style>
