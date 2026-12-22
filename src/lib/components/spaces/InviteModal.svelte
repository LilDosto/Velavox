<script lang="ts">
  import { onDestroy } from 'svelte';
  import { listen, type UnlistenFn } from '@tauri-apps/api/event';
  import { uiStore } from '$lib/stores/ui';
  import { spaceStore } from '$lib/stores/spaces';
  import { authStore } from '$lib/stores/auth';
  import { permissionsStore } from '$lib/stores/permissions';
  import { toastStore } from '$lib/stores/notifications';
  import { humanizeError } from '$lib/utils/humanizeError';
  import Icon from '../ui/Icon.svelte';
  import VeilSelect from '../ui/VeilSelect.svelte';
  import { copyText } from '$lib/utils/clipboard';
  import { spaceApi, type InviteInfo } from '$lib/api/tauri';
  import { streamerMode, maskInviteLink } from '$lib/stores/streamerMode';

  const ui = $derived($uiStore);
  const spaces = $derived($spaceStore);
  const auth = $derived($authStore);
  const perms = $derived($permissionsStore);

  const spaceId = $derived(
    (ui.modalData as { spaceId?: string } | null)?.spaceId ?? ui.activeSpaceId ?? ''
  );
  const currentSpace = $derived(spaces.spaces.find((s) => s.id === spaceId) ?? null);
  const myUserId = $derived(auth.identity?.id ?? '');

  const isOwner = $derived(
    Boolean(currentSpace?.isOwner || (currentSpace?.ownerId && currentSpace.ownerId === myUserId))
  );
  const canManageInvites = $derived(
    isOwner ||
      (ui.activeSpaceId === spaceId &&
        (perms.isOwner || perms.isAdmin || perms.has('manage_invites') || perms.has('manage_space')))
  );

  const EXPIRY_OPTIONS = [
    { value: '1800', label: '30 dakika' },
    { value: '3600', label: '1 saat' },
    { value: '21600', label: '6 saat' },
    { value: '43200', label: '12 saat' },
    { value: '86400', label: '1 gün' },
    { value: '604800', label: '7 gün' },
    { value: '2592000', label: '30 gün' },
    { value: '0', label: 'Süresiz (Asla)' },
  ];

  const MAX_USES_OPTIONS = [
    { value: '0', label: 'Sınırsız' },
    { value: '1', label: '1 kullanım' },
    { value: '5', label: '5 kullanım' },
    { value: '10', label: '10 kullanım' },
    { value: '25', label: '25 kullanım' },
    { value: '50', label: '50 kullanım' },
    { value: '100', label: '100 kullanım' },
  ];

  let activeInvites = $state<InviteInfo[]>([]);
  let selectedCode = $state<string | null>(null);
  let expiresInSeconds = $state<string>('604800'); // 7 gün
  let maxUses = $state<string>('0'); // Sınırsız
  let loading = $state(true);
  let creating = $state(false);
  let revokingCode = $state<string | null>(null);
  let copiedCode = $state<string | null>(null);
  let copiedTimer: ReturnType<typeof setTimeout> | null = null;

  const selectedInvite = $derived(
    activeInvites.find((inv) => inv.code === selectedCode) ?? activeInvites[0] ?? null
  );

  function inviteUrl(inv: InviteInfo): string {
    return inv.url || `https://ttmadethat.shop/invite/${inv.code}`;
  }

  function displayInviteUrl(inv: InviteInfo): string {
    if ($streamerMode.enabled && $streamerMode.hideInviteLinks) {
      return maskInviteLink(inv.code);
    }
    return inviteUrl(inv);
  }

  function formatRemaining(expiresAt: number | null): string {
    if (!expiresAt) return 'Süresiz';
    const diffSec = expiresAt - Math.floor(Date.now() / 1000);
    if (diffSec <= 0) return 'Süresi doldu';
    const days = Math.floor(diffSec / 86400);
    const hours = Math.floor((diffSec % 86400) / 3600);
    const mins = Math.floor((diffSec % 3600) / 60);
    if (days > 0) {
      return hours > 0 ? `${days} gün ${hours} saat kaldı` : `${days} gün kaldı`;
    }
    if (hours > 0) {
      return mins > 0 ? `${hours} saat ${mins} dk kaldı` : `${hours} saat kaldı`;
    }
    return `${Math.max(1, mins)} dakika kaldı`;
  }

  function formatExactExpiry(expiresAt: number | null): string {
    if (!expiresAt) return 'Süre sınırı yok';
    return new Date(expiresAt * 1000).toLocaleString('tr-TR', {
      dateStyle: 'medium',
      timeStyle: 'short',
    });
  }

  function formatUsage(inv: InviteInfo): string {
    const used = inv.uses ?? inv.usedCount ?? 0;
    return inv.maxUses && inv.maxUses > 0 ? `${used} / ${inv.maxUses}` : `${used} / ∞`;
  }

  function canRevoke(inv: InviteInfo): boolean {
    return canManageInvites || (Boolean(myUserId) && inv.creatorId === myUserId);
  }

  async function loadInvites(id: string) {
    if (!id) return;
    loading = true;
    try {
      const list = await spaceApi.listInvites(id);
      activeInvites = list;
      if (selectedCode && list.some((i) => i.code === selectedCode)) {
        // Keep current selection
      } else {
        selectedCode = list[0]?.code ?? null;
      }
    } catch {
      toastStore.error('Aktif davet bağlantıları yüklenemedi.');
    } finally {
      loading = false;
    }
  }

  $effect(() => {
    const id = spaceId;
    if (!id) return;
    void loadInvites(id);
  });

  // Listen for live invite changes
  let unlistenInvites: UnlistenFn | null = null;
  $effect(() => {
    const id = spaceId;
    if (!id) return;
    let active = true;
    listen<{ spaceId?: string }>('invites:changed', (event) => {
      if (!active) return;
      if (!event.payload?.spaceId || event.payload.spaceId === id) {
        void loadInvites(id);
      }
    })
      .then((fn) => {
        if (!active) {
          fn();
        } else {
          unlistenInvites = fn;
        }
      })
      .catch(() => {});
    return () => {
      active = false;
      if (unlistenInvites) {
        unlistenInvites();
        unlistenInvites = null;
      }
    };
  });

  onDestroy(() => {
    if (copiedTimer) clearTimeout(copiedTimer);
    if (unlistenInvites) {
      unlistenInvites();
      unlistenInvites = null;
    }
  });

  async function createNewInvite() {
    if (!spaceId || creating) return;
    creating = true;
    try {
      const secs = Number(expiresInSeconds);
      const uses = Number(maxUses);
      const created = await spaceApi.createInvite({
        spaceId,
        maxUses: uses > 0 ? uses : null,
        expiresInSeconds: secs > 0 ? secs : null,
      });
      activeInvites = [created, ...activeInvites.filter((i) => i.code !== created.code)];
      selectedCode = created.code;
      toastStore.success('Yeni davet bağlantısı oluşturuldu.');
    } catch (err) {
      toastStore.error(humanizeError(err, 'Davet bağlantısı oluşturulamadı.'));
    } finally {
      creating = false;
    }
  }

  async function copyInvite(inv: InviteInfo) {
    selectedCode = inv.code;
    await copyText(inviteUrl(inv));
    copiedCode = inv.code;
    if (copiedTimer) clearTimeout(copiedTimer);
    copiedTimer = setTimeout(() => {
      copiedCode = null;
    }, 1800);
    toastStore.success('Davet bağlantısı kopyalandı.');
  }

  async function revokeInvite(inv: InviteInfo) {
    if (!spaceId || revokingCode) return;
    revokingCode = inv.code;
    try {
      await spaceApi.revokeInvite(spaceId, inv.code);
      const next = activeInvites.filter((i) => i.code !== inv.code);
      activeInvites = next;
      if (selectedCode === inv.code) {
        selectedCode = next[0]?.code ?? null;
      }
      toastStore.success('Davet bağlantısı silindi.');
    } catch (err) {
      toastStore.error(humanizeError(err, 'Davet bağlantısı silinemedi.'));
    } finally {
      revokingCode = null;
    }
  }

  async function copyCustomLink() {
    if (!currentSpace?.customLink) return;
    await copyText(`ldchat://join/${currentSpace.customLink}`);
    toastStore.success('Özel topluluk bağlantısı kopyalandı.');
  }
</script>

<div class="veil-invite-modal">
  <div class="invite-header">
    <div>
      <h2 class="veil-settings-title">Topluluk Davetleri</h2>
      <p class="invite-subtitle">
        {currentSpace ? `"${currentSpace.name}" için aktif bağlantıyı seç veya yeni süreli link üret.` : 'Aktif davet linkini seç veya yenisini oluştur.'}
      </p>
    </div>
    <button
      type="button"
      class="btn-icon btn-icon-sm"
      title="Listeyi yenile"
      aria-label="Aktif davetleri yenile"
      disabled={loading}
      onclick={() => spaceId && loadInvites(spaceId)}
    >
      <Icon name="refresh-cw" size={14} />
    </button>
  </div>

  {#if currentSpace?.customLink}
    <div class="veil-custom-vanity-box">
      <div class="veil-form-label">Özel Topluluk Bağlantısı</div>
      <div class="veil-custom-vanity-row">
        <code data-streamer-mask="invite" data-auto-protect="secret">
          {$streamerMode.enabled && $streamerMode.hideInviteLinks
            ? maskInviteLink(currentSpace.customLink)
            : `ldchat://join/${currentSpace.customLink}`}
        </code>
        <button type="button" class="btn btn-secondary btn-sm" onclick={copyCustomLink} title="Kopyala">
          <Icon name="copy" size={13} />
          Kopyala
        </button>
      </div>
    </div>
  {/if}

  <!-- Seçili Aktif Davet Kutusu -->
  {#if selectedInvite}
    <div class="selected-invite-card">
      <div class="selected-invite-top">
        <span class="veil-form-label">Seçili Davet Bağlantısı</span>
        <span class="selected-meta-pill" title={formatExactExpiry(selectedInvite.expiresAt)}>
          <Icon name="clock" size={12} />
          {formatRemaining(selectedInvite.expiresAt)}
        </span>
      </div>
      <div class="selected-invite-copy-row">
        <code class="selected-invite-url" data-streamer-mask="invite" data-auto-protect="secret">
          {displayInviteUrl(selectedInvite)}
        </code>
        <button type="button" class="btn btn-primary btn-sm" onclick={() => copyInvite(selectedInvite)}>
          <Icon name={copiedCode === selectedInvite.code ? 'check' : 'copy'} size={14} />
          {copiedCode === selectedInvite.code ? 'Kopyalandı' : 'Kopyala'}
        </button>
      </div>
      <div class="selected-invite-foot">
        <span>Kullanım: <strong>{formatUsage(selectedInvite)}</strong></span>
        {#if selectedInvite.creatorName}
          <span>· Oluşturan: <strong>{selectedInvite.creatorName}</strong></span>
        {/if}
      </div>
    </div>
  {/if}

  <!-- Yeni Davet Bağlantısı Oluştur -->
  <div class="create-invite-section">
    <div class="section-title">Yeni Davet Bağlantısı Oluştur</div>
    <div class="create-invite-controls">
      <div class="control-col">
        <VeilSelect
          label="Geçerlilik Süresi (Deaktif Olma)"
          options={EXPIRY_OPTIONS}
          value={expiresInSeconds}
          onChange={(v) => (expiresInSeconds = v)}
        />
      </div>
      <div class="control-col">
        <VeilSelect
          label="Kullanım Limiti"
          options={MAX_USES_OPTIONS}
          value={maxUses}
          onChange={(v) => (maxUses = v)}
        />
      </div>
    </div>
    <button
      type="button"
      class="btn btn-primary create-btn"
      onclick={createNewInvite}
      disabled={creating || !spaceId}
    >
      <Icon name="plus" size={15} />
      {creating ? 'Oluşturuluyor…' : 'Yeni Davet Linki Oluştur'}
    </button>
  </div>

  <!-- Aktif Davet Bağlantıları Listesi -->
  <div class="active-invites-section">
    <div class="active-invites-head">
      <span class="section-title">Aktif Davet Bağlantıları</span>
      <span class="count-badge">{activeInvites.length}</span>
    </div>

    {#if loading}
      <div class="invite-empty-state">
        <div class="veil-spinner veil-spinner-sm"></div>
        <span>Aktif davetler yükleniyor…</span>
      </div>
    {:else if activeInvites.length === 0}
      <div class="invite-empty-state">
        <Icon name="link" size={18} />
        <span>Henüz aktif davet bağlantısı yok. Yukarıdan süre seçip yeni bir link oluşturabilirsin.</span>
      </div>
    {:else}
      <div class="active-invites-list" role="listbox" aria-label="Aktif davet bağlantıları">
        {#each activeInvites as inv (inv.code)}
          {@const isSelected = selectedInvite?.code === inv.code}
          <div
            class="invite-row"
            class:selected={isSelected}
            role="option"
            aria-selected={isSelected}
            tabindex="0"
            onclick={() => (selectedCode = inv.code)}
            onkeydown={(e) => {
              if (e.key === 'Enter' || e.key === ' ') {
                e.preventDefault();
                selectedCode = inv.code;
              }
            }}
          >
            <div class="invite-row-main">
              <div class="invite-code-line">
                <code class="invite-code-text" data-streamer-mask="invite" data-auto-protect="secret">
                  {$streamerMode.enabled && $streamerMode.hideInviteLinks ? maskInviteLink(inv.code) : inv.code}
                </code>
                {#if isSelected}
                  <span class="selected-tag">Seçili</span>
                {/if}
              </div>
              <div class="invite-meta-line">
                <span class="meta-item" title={formatExactExpiry(inv.expiresAt)}>
                  <Icon name="clock" size={11} />
                  {formatRemaining(inv.expiresAt)}
                </span>
                <span class="meta-sep">·</span>
                <span class="meta-item">
                  <Icon name="users" size={11} />
                  {formatUsage(inv)}
                </span>
                {#if inv.creatorName}
                  <span class="meta-sep">·</span>
                  <span class="meta-creator">{inv.creatorName}</span>
                {/if}
              </div>
            </div>

            <div class="invite-row-actions">
              <button
                type="button"
                class="btn btn-secondary btn-xs"
                title="Davet bağlantısını kopyala"
                onclick={(e) => {
                  e.stopPropagation();
                  void copyInvite(inv);
                }}
              >
                <Icon name={copiedCode === inv.code ? 'check' : 'copy'} size={12} />
                {copiedCode === inv.code ? 'Kopyalandı' : 'Kopyala'}
              </button>
              {#if canRevoke(inv)}
                <button
                  type="button"
                  class="btn-icon btn-icon-danger"
                  title="Davet bağlantısını sil"
                  aria-label="{inv.code} davetini sil"
                  disabled={revokingCode === inv.code}
                  onclick={(e) => {
                    e.stopPropagation();
                    void revokeInvite(inv);
                  }}
                >
                  <Icon name="trash" size={13} />
                </button>
              {/if}
            </div>
          </div>
        {/each}
      </div>
    {/if}
  </div>

  <div class="invite-footer">
    <button type="button" class="btn btn-secondary" onclick={() => uiStore.closeModal()}>Kapat</button>
  </div>
</div>

<style>
  .veil-invite-modal {
    width: 100%;
    max-width: 540px;
    display: flex;
    flex-direction: column;
    gap: var(--space-4);
  }
  .invite-header {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    gap: var(--space-3);
  }
  .invite-subtitle {
    margin: 2px 0 0;
    font-size: var(--text-xs);
    color: var(--veil-text-muted);
  }
  .section-title {
    font-size: var(--text-xs);
    font-weight: 700;
    text-transform: uppercase;
    letter-spacing: var(--tracking-wider);
    color: var(--veil-text-muted);
  }
  .veil-custom-vanity-box {
    padding: var(--space-3);
    background: var(--veil-bg-elevated);
    border: 1px solid var(--veil-border-subtle);
    border-radius: var(--radius-lg);
  }
  .veil-custom-vanity-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    margin-top: var(--space-1);
  }
  .veil-custom-vanity-row code {
    font-family: var(--font-mono);
    font-size: var(--text-xs);
    color: var(--veil-brand);
    font-weight: 600;
    word-break: break-all;
  }

  .selected-invite-card {
    padding: var(--space-3) var(--space-4);
    background: var(--veil-bg-void);
    border: 1px solid var(--veil-brand-border);
    border-radius: var(--radius-lg);
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
  }
  .selected-invite-top {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
  }
  .selected-meta-pill {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    font-size: 11px;
    font-weight: 600;
    color: var(--veil-brand);
    background: color-mix(in srgb, var(--veil-brand) 14%, transparent);
    padding: 2px 8px;
    border-radius: var(--radius-full);
  }
  .selected-invite-copy-row {
    display: flex;
    align-items: center;
    gap: var(--space-2);
  }
  .selected-invite-url {
    flex: 1;
    min-width: 0;
    font-family: var(--font-mono);
    font-size: var(--text-sm);
    font-weight: 700;
    color: var(--veil-text-primary);
    background: var(--veil-bg-elevated);
    border: 1px solid var(--veil-border-subtle);
    border-radius: var(--radius-md);
    padding: 7px 10px;
    user-select: text;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .selected-invite-foot {
    font-size: var(--text-xs);
    color: var(--veil-text-muted);
    display: flex;
    align-items: center;
    gap: 6px;
    flex-wrap: wrap;
  }
  .selected-invite-foot strong {
    color: var(--veil-text-secondary);
  }

  .create-invite-section {
    padding: var(--space-3) var(--space-4);
    background: var(--veil-bg-elevated);
    border: 1px solid var(--veil-border-subtle);
    border-radius: var(--radius-lg);
    display: flex;
    flex-direction: column;
    gap: var(--space-3);
  }
  .create-invite-controls {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: var(--space-3);
  }
  .control-col {
    min-width: 0;
  }
  .create-btn {
    width: 100%;
    justify-content: center;
  }

  .active-invites-section {
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
  }
  .active-invites-head {
    display: flex;
    align-items: center;
    gap: var(--space-2);
  }
  .count-badge {
    font-size: 11px;
    font-weight: 700;
    padding: 1px 7px;
    border-radius: var(--radius-full);
    background: var(--veil-bg-overlay);
    color: var(--veil-text-secondary);
  }
  .active-invites-list {
    display: flex;
    flex-direction: column;
    gap: 6px;
    max-height: 220px;
    overflow-y: auto;
    padding-right: 2px;
  }
  .invite-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-3);
    padding: var(--space-2) var(--space-3);
    background: var(--veil-bg-elevated);
    border: 1px solid var(--veil-border-subtle);
    border-radius: var(--radius-md);
    cursor: pointer;
    transition: border-color var(--t-fast), background var(--t-fast);
  }
  .invite-row:hover {
    background: var(--veil-bg-raised);
    border-color: var(--veil-border);
  }
  .invite-row.selected {
    border-color: var(--veil-brand);
    background: color-mix(in srgb, var(--veil-brand) 10%, var(--veil-bg-elevated));
  }
  .invite-row-main {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 3px;
  }
  .invite-code-line {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    min-width: 0;
  }
  .invite-code-text {
    font-family: var(--font-mono);
    font-size: var(--text-xs);
    font-weight: 700;
    letter-spacing: 0.05em;
    color: var(--veil-text-primary);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .selected-tag {
    font-size: 10px;
    font-weight: 700;
    padding: 1px 6px;
    border-radius: var(--radius-full);
    background: var(--veil-brand);
    color: #fff;
    flex-shrink: 0;
  }
  .invite-meta-line {
    display: flex;
    align-items: center;
    gap: 5px;
    font-size: 11px;
    color: var(--veil-text-muted);
    flex-wrap: wrap;
  }
  .meta-item {
    display: inline-flex;
    align-items: center;
    gap: 3px;
  }
  .meta-sep {
    opacity: 0.5;
  }
  .meta-creator {
    max-width: 110px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .invite-row-actions {
    display: flex;
    align-items: center;
    gap: 6px;
    flex-shrink: 0;
  }
  .btn-icon-danger {
    width: 28px;
    height: 28px;
    border-radius: var(--radius-md);
    border: 1px solid transparent;
    background: transparent;
    color: var(--veil-text-muted);
    display: inline-flex;
    align-items: center;
    justify-content: center;
    cursor: pointer;
    transition: background var(--t-fast), color var(--t-fast);
  }
  .btn-icon-danger:hover:not(:disabled) {
    background: color-mix(in srgb, var(--veil-danger) 16%, transparent);
    color: var(--veil-danger);
  }
  .btn-icon-danger:disabled {
    opacity: 0.4;
    cursor: not-allowed;
  }
  .invite-empty-state {
    display: flex;
    align-items: center;
    justify-content: center;
    gap: var(--space-2);
    padding: var(--space-5) var(--space-4);
    background: var(--veil-bg-void);
    border: 1px dashed var(--veil-border-subtle);
    border-radius: var(--radius-lg);
    font-size: var(--text-xs);
    color: var(--veil-text-muted);
    text-align: center;
  }
  .invite-footer {
    display: flex;
    justify-content: flex-end;
  }
</style>
