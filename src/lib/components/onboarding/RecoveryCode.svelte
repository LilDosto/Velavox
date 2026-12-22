<script lang="ts">
  import Icon from '$lib/components/ui/Icon.svelte';
  import { toastStore } from '$lib/stores/notifications';
  import { copyText } from '$lib/utils/clipboard';

  let {
    code,
    onContinue,
  }: {
    code: string;
    onContinue: () => void;
  } = $props();

  async function copyCode() {
    const success = await copyText(code);
    if (success) {
      toastStore.success('Kurtarma kodu kopyalandı — güvenli bir yere kaydet!');
    } else {
      toastStore.error('Kopyalanamadı. Kodu elle not al.');
    }
  }
</script>

<div class="ld-auth-header">
  <div class="ld-step-kicker">
    <Icon name="check" size={12} strokeWidth={2.4} />
    <span>ACİL DURUM KİTİ</span>
  </div>
  <h2 class="ld-auth-title" id="recovery-title">Kimliğin Hazır!</h2>
  <p class="ld-auth-desc">
    Kurtarma kodunu güvenli bir yere kaydet. Bu kodu ve parolanı kaybedersen verilerine erişemezsin.
  </p>
</div>

<div class="ld-recovery-kit">
  <div class="ld-recovery-box" aria-label="Kurtarma kodu">
    <code class="ld-recovery-code veil-selectable">{code}</code>
  </div>

  <button type="button" class="ld-btn-copy" onclick={copyCode}>
    <Icon name="copy" size={15} />
    <span>Kurtarma Kodunu Kopyala</span>
  </button>

  <div class="ld-alert-warn" role="alert" style="margin-bottom: 0;">
    <Icon name="warning" size={15} />
    <span>Bu kod güvenlik gereği yalnızca şimdi gösterilir; lütfen çevrimdışı saklayın.</span>
  </div>

  <div class="ld-form-actions" style="margin-top: 4px;">
    <button type="button" class="ld-btn-submit" onclick={onContinue}>
      <span>Devam Et</span>
      <Icon name="arrow-right" size={16} />
    </button>
  </div>
</div>

<style>
  .ld-recovery-kit {
    display: flex;
    flex-direction: column;
    gap: 12px;
  }

  .ld-recovery-box {
    background: #14181f;
    border: 1px solid #232934;
    border-radius: 8px;
    padding: 14px 16px;
  }

  .ld-recovery-code {
    display: block;
    font-family: 'JetBrains Mono', 'Fira Code', var(--font-mono);
    font-size: 13px;
    font-weight: 600;
    letter-spacing: 0.08em;
    color: #34d399;
    word-break: break-all;
    line-height: 1.55;
  }

  .ld-btn-copy {
    width: 100%;
    height: 38px;
    border-radius: 8px;
    background: #161a20;
    border: 1px solid #262c36;
    color: #e5e7eb;
    font-size: 12.5px;
    font-weight: 500;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    gap: 8px;
    cursor: pointer;
    transition: all 150ms ease;
  }

  .ld-btn-copy:hover {
    background: #1b2028;
    border-color: rgba(16, 185, 129, 0.4);
    color: #34d399;
  }
</style>
