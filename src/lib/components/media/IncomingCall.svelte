<script lang="ts">
  import { incomingCall, callStore } from '$lib/stores/call';
  import { mediaStore } from '$lib/stores/media';
  import Avatar from '../ui/Avatar.svelte';
  import Icon from '../ui/Icon.svelte';

  const call = $derived($incomingCall);
  const inServerVoice = $derived($mediaStore.isInCall && $mediaStore.callMode === 'voice_channel');
  let busy = $state(false);

  async function accept() {
    if (busy) return;
    busy = true;
    try {
      await callStore.accept();
    } finally {
      busy = false;
    }
  }

  function decline() {
    callStore.decline();
  }
</script>

{#if call}
  <div class="veil-incoming-call" role="dialog" aria-label="Gelen arama" aria-live="assertive">
    <div class="veil-ic-avatar">
      <Avatar name={call.fromDisplayName} hash={call.fromAvatarHash} size="md" />
      <span class="veil-ic-pulse" aria-hidden="true"></span>
    </div>

    <div class="veil-ic-info">
      <span class="veil-ic-name">{call.fromDisplayName}</span>
      <span class="veil-ic-kind">
        <Icon name={call.video ? 'video' : 'phone'} size={12} />
        {call.video ? 'Görüntülü arama' : 'Sesli arama'}
      </span>
      {#if inServerVoice}
        <span class="veil-ic-hint">Mevcut ses kanalından ayrılacaksın</span>
      {/if}
    </div>

    <div class="veil-ic-actions">
      <button
        type="button"
        class="veil-ic-btn accept"
        onclick={accept}
        disabled={busy}
        title={inServerVoice ? 'Mevcut sesten ayrılıp kabul et' : 'Kabul Et'}
        aria-label={inServerVoice ? 'Mevcut sesten ayrılıp kabul et' : 'Aramayı kabul et'}
      >
        <Icon name="phone" size={16} />
        <span>{inServerVoice ? 'Mevcut sesten ayrılıp kabul et' : 'Kabul Et'}</span>
      </button>
      <button
        type="button"
        class="veil-ic-btn decline"
        onclick={decline}
        title="Reddet"
        aria-label="Aramayı reddet"
      >
        <Icon name="phone-off" size={16} />
        <span>Reddet</span>
      </button>
    </div>
  </div>
{/if}

<style>
  .veil-incoming-call {
    position: fixed;
    top: 52px;
    left: 50%;
    transform: translateX(-50%);
    z-index: var(--z-modal);
    display: flex;
    align-items: center;
    gap: 12px;
    min-width: 320px;
    max-width: min(580px, calc(100vw - 24px));
    padding: 10px 12px;
    background: #14181f;
    border: 1px solid #252b36;
    border-radius: 12px;
    box-shadow: 0 18px 40px rgba(0, 0, 0, 0.6);
    animation: veil-ic-in 0.18s ease-out;
  }

  @keyframes veil-ic-in {
    from {
      opacity: 0;
      transform: translate(-50%, -8px);
    }
    to {
      opacity: 1;
      transform: translate(-50%, 0);
    }
  }

  .veil-ic-avatar {
    position: relative;
    flex-shrink: 0;
    display: flex;
  }

  .veil-ic-pulse {
    position: absolute;
    inset: -4px;
    border-radius: 50%;
    border: 2px solid #10b981;
    opacity: 0;
    animation: veil-ic-ring 1.6s ease-out infinite;
    pointer-events: none;
  }

  @keyframes veil-ic-ring {
    0% {
      transform: scale(0.9);
      opacity: 0.7;
    }
    100% {
      transform: scale(1.25);
      opacity: 0;
    }
  }

  .veil-ic-info {
    display: flex;
    flex-direction: column;
    gap: 2px;
    min-width: 0;
    flex: 1;
  }

  .veil-ic-name {
    font-size: 13.5px;
    font-weight: 600;
    color: #f3f4f6;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .veil-ic-kind {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    font-size: 11.5px;
    font-weight: 500;
    color: #9ca3af;
  }

  .veil-ic-hint {
    font-size: 11px;
    color: #fbbf24;
  }

  .veil-ic-actions {
    display: flex;
    align-items: center;
    gap: 6px;
    flex-shrink: 0;
  }

  .veil-ic-btn {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    height: 32px;
    padding: 0 11px;
    border-radius: 8px;
    border: 1px solid transparent;
    font-size: 12px;
    font-weight: 600;
    cursor: pointer;
    transition: background-color 0.15s ease, border-color 0.15s ease, opacity 0.15s ease;
  }

  .veil-ic-btn:disabled {
    opacity: 0.55;
    cursor: not-allowed;
  }

  .veil-ic-btn.accept {
    background: #10b981;
    border-color: #10b981;
    color: #04110c;
  }

  .veil-ic-btn.accept:hover:not(:disabled) {
    background: #34d399;
    border-color: #34d399;
  }

  .veil-ic-btn.decline {
    background: #2a1619;
    border-color: #452026;
    color: #f87171;
  }

  .veil-ic-btn.decline:hover:not(:disabled) {
    background: #351b1f;
    border-color: #592830;
    color: #fca5a5;
  }

  @media (max-width: 520px) {
    .veil-incoming-call {
      min-width: 0;
      width: calc(100vw - 20px);
    }
    .veil-ic-btn span {
      display: none;
    }
    .veil-ic-btn {
      padding: 0 9px;
    }
  }
</style>
