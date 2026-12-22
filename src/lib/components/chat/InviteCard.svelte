<script lang="ts" module>
  /** Tüm kartlar arasında tek seferde tek katılma isteği. */
  let joinInFlight = false;
</script>

<script lang="ts">
  import { spaceStore } from '$lib/stores/spaces';
  import { uiStore } from '$lib/stores/ui';
  import { toastStore } from '$lib/stores/notifications';
  import Avatar from '../ui/Avatar.svelte';

  let { code }: { code: string } = $props();

  let busy = $state(false);

  /** Kod bir davet kodu, özel bağlantı veya topluluk kimliği olabilir. */
  const space = $derived(
    $spaceStore.spaces.find(
      (s) => s.id === code || (s.customLink ? s.customLink.toLowerCase() === code.toLowerCase() : false)
    ) ?? null
  );
  const isMember = $derived(!!space);
  const title = $derived(space?.name ?? 'Topluluğa davet');
  const memberLabel = $derived(
    space && space.memberCount > 0 ? `${space.memberCount} üye` : 'Topluluk daveti'
  );

  async function openOrJoin(e: MouseEvent) {
    e.preventDefault();
    e.stopPropagation();
    if (busy || joinInFlight) return;

    if (space) {
      // Üyeyiz: yalnızca git (navigateSpace varsayılan metin kanalını seçer).
      await uiStore.navigateSpace(space.id);
      return;
    }

    joinInFlight = true;
    busy = true;
    try {
      // redeem → invites_redeem (davet kodu). Özel bağlantı ise joinPublic'e düşer.
      const joined = await spaceStore.redeem(code).catch(() => spaceStore.joinPublic(code));
      toastStore.success(`Topluluğa katıldın: ${joined.name}`);
      await uiStore.navigateSpace(joined.id);
    } catch {
      toastStore.error('Davet geçersiz ya da süresi dolmuş.');
    } finally {
      joinInFlight = false;
      busy = false;
    }
  }
</script>

<div class="veil-invite-card" role="group" aria-label="Topluluk daveti: {title}">
  <div class="veil-invite-body">
    <Avatar name={title} hash={space?.iconHash ?? null} size="md" />
    <div class="veil-invite-info">
      <span class="veil-invite-kicker">ttmadethat.shop/invite</span>
      <span class="veil-invite-name" title={title}>{title}</span>
      <span class="veil-invite-meta">{memberLabel}</span>
    </div>
  </div>
  <button
    type="button"
    class="veil-invite-btn"
    class:join={!isMember}
    onclick={openOrJoin}
    disabled={busy}
  >
    {#if busy}
      <span class="veil-invite-spinner" aria-hidden="true"></span>
    {/if}
    {busy ? 'Katılıyor…' : isMember ? 'Sunucuya Git' : 'Katıl'}
  </button>
</div>

<style>
  .veil-invite-card {
    display: flex;
    align-items: center;
    gap: 10px;
    margin-top: 8px;
    max-width: 360px;
    padding: 12px;
    background: #14181f;
    border: 1px solid #252b36;
    border-radius: 12px;
  }

  .veil-invite-body {
    display: flex;
    align-items: center;
    gap: 10px;
    min-width: 0;
    flex: 1;
  }

  .veil-invite-info {
    display: flex;
    flex-direction: column;
    gap: 2px;
    min-width: 0;
  }

  .veil-invite-kicker {
    font-size: 10px;
    font-weight: 600;
    letter-spacing: 0.04em;
    color: #10b981;
    font-family: var(--font-mono, ui-monospace, monospace);
  }

  .veil-invite-name {
    font-size: 13px;
    font-weight: 600;
    color: #ffffff;
    line-height: 1.25;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .veil-invite-meta {
    font-size: 11px;
    color: var(--veil-text-muted, #9ca3af);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .veil-invite-btn {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    flex-shrink: 0;
    height: 30px;
    padding: 0 12px;
    border-radius: 8px;
    font-size: 12px;
    font-weight: 600;
    cursor: pointer;
    background: transparent;
    color: #10b981;
    border: 1px solid #10b981;
    transition: filter var(--t-fast, 0.15s), opacity var(--t-fast, 0.15s);
  }

  .veil-invite-btn.join {
    background: #10b981;
    color: #0e1116;
    border-color: #10b981;
  }

  .veil-invite-btn:hover:not(:disabled) {
    filter: brightness(1.08);
  }

  .veil-invite-btn:disabled {
    opacity: 0.65;
    cursor: default;
  }

  .veil-invite-spinner {
    width: 11px;
    height: 11px;
    border-radius: 50%;
    border: 2px solid currentColor;
    border-top-color: transparent;
    animation: veil-invite-spin 0.7s linear infinite;
  }

  @keyframes veil-invite-spin {
    to {
      transform: rotate(360deg);
    }
  }
</style>
