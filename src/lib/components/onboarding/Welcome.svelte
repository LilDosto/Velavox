<script module lang="ts">
  import { writable } from 'svelte/store';

  /**
   * Set to true once the recovery code has been acknowledged.
   * authStore flips isAuthenticated at the end of createIdentity, so the
   * AppLayout gate in +page.svelte must also wait for this flag —
   * otherwise the recovery step would unmount before it is ever shown.
   */
  export const recoveryAcknowledged = writable(false);
</script>

<script lang="ts">
  import { prefersReducedMotion } from 'svelte/motion';
  import { fly } from 'svelte/transition';
  import { authStore } from '$lib/stores/auth';
  import { invoke } from '@tauri-apps/api/core';
  import Icon from '$lib/components/ui/Icon.svelte';
  import AppLogo from '$lib/components/ui/AppLogo.svelte';
  import { toastStore } from '$lib/stores/notifications';
  import { humanizeError } from '$lib/utils/humanizeError';
  import CreateIdentity from './CreateIdentity.svelte';
  import UnlockIdentity from './UnlockIdentity.svelte';
  import RecoveryCode from './RecoveryCode.svelte';

  type Step = 'welcome' | 'create' | 'unlock' | 'recovery' | 'reset';
  let step = $state<Step>('welcome');
  let recoveryCode = $state<string | null>(null);
  let resetConfirm = $state('');
  let resetLoading = $state(false);
  let resetError = $state<string | null>(null);
  /** Unlock ekranı hangi modda açılacak: parola veya kurtarma kodu. */
  let unlockMode = $state<'pass' | 'recover'>('pass');
  let activeUnlockMode = $state<'pass' | 'credentials' | 'recover'>('pass');

  // Identity exists → only the unlock path is offered; creating a second
  // identity on this device is intentionally blocked by the backend too.
  const hasIdentity = $derived(!!$authStore.identityHint?.hasIdentity);

  // If a keyring-backed account exists, never hide it behind the generic
  // welcome screen. After sign-out this is the first thing the user sees.
  let savedLoginChecked = $state(false);
  $effect(() => {
    if (savedLoginChecked || step !== 'welcome' || $authStore.isAuthenticated) return;
    savedLoginChecked = true;
    void invoke<Array<{ hasSavedPassword: boolean }>>('list_saved_accounts')
      .then((rows) => {
        if (rows.some((row) => row.hasSavedPassword)) {
          unlockMode = 'pass';
          step = 'unlock';
        }
      })
      .catch(() => {});
  });

  const stepTransition = $derived(
    prefersReducedMotion.current ? { duration: 0, y: 0 } : { duration: 150, y: 8 }
  );

  const cryptoContext = $derived.by(() => {
    if (step === 'create') {
      return {
        status: 'KEY GENERATION',
        scope: 'ON-DEVICE',
        parts: ['Generating Ed25519 Identity', 'Zero-Knowledge'],
        tags: ['Ed25519 + X25519', 'Argon2id 64 MiB', 'OS Keychain'],
      };
    }
    if (step === 'unlock') {
      if (activeUnlockMode === 'recover') {
        return {
          status: 'RECOVERY PROTOCOL',
          scope: 'RE-ENCRYPTION',
          parts: ['Emergency Kit Verification', 'Key Re-encryption'],
          tags: ['AES-256-GCM Wrap', 'Zero-Knowledge', 'Local Vault'],
        };
      }
      return {
        status: 'AUTH VERIFICATION',
        scope: 'LOCAL KEYSTORE',
        parts: ['Local Keystore Ready', 'Argon2id Verification'],
        tags: ['Argon2id KDF', 'AES-256-GCM DB', 'OpenMLS 0.8'],
      };
    }
    if (step === 'recovery') {
      return {
        status: 'EMERGENCY KIT',
        scope: 'ONE-TIME DISPLAY',
        parts: ['Double-Wrapped Recovery Key', 'Offline Backup'],
        tags: ['AES-256-GCM', 'Zero-Knowledge', 'Client-Only'],
      };
    }
    if (step === 'reset') {
      return {
        status: 'FACTORY RESET',
        scope: 'IRREVERSIBLE',
        parts: ['Local Vault Wipe', 'Cryptographic Key Erasure'],
        tags: ['Zeroize Keys', 'SQLite Purge', 'Fresh Identity'],
      };
    }
    return {
      status: 'CRYPTO ENGINE READY',
      scope: 'LOCAL-FIRST',
      parts: ['X25519 Key Exchange', 'ChaCha20-Poly1305', 'Local-First Storage'],
      tags: ['OpenMLS 0.8', 'Double Ratchet', 'Argon2id'],
    };
  });

  function go(where: Step) {
    step = where;
    resetConfirm = '';
    resetError = null;
  }

  function goUnlock(mode: 'pass' | 'recover') {
    unlockMode = mode;
    activeUnlockMode = mode === 'recover' ? 'recover' : hasIdentity ? 'pass' : 'credentials';
    step = 'unlock';
  }

  function handleCreated(code: string | null) {
    if (!code) {
      // No code surfaced from the backend — do not block the user.
      recoveryAcknowledged.set(true);
      return;
    }
    recoveryCode = code;
    step = 'recovery';
  }

  async function performReset() {
    if (resetConfirm.trim().toLocaleLowerCase('tr') !== 'sıfırla') return;
    resetLoading = true;
    resetError = null;
    try {
      await authStore.resetIdentity();
      toastStore.success('Bu cihaz sıfırlandı — artık yeni bir kimlik oluşturabilirsin.');
      go('welcome');
    } catch (err) {
      resetError = humanizeError(err, 'Kimlik sıfırlanamadı.');
    } finally {
      resetLoading = false;
    }
  }
</script>

<div class="ld-auth-shell" role="main">
  <!-- Sol Panel (%58) — Sabit Marka ve Görsel Kimlik Alanı -->
  <section class="ld-auth-left" aria-label="Velavox mimari ve güvenlik özeti">
    <header class="ld-brand-lockup">
      <AppLogo size={36} radius={0} alt="Velavox" />
      <div class="ld-brand-wordmark">
        <span class="ld-brand-ld">VELA</span><span class="ld-brand-chat">VOX</span>
      </div>
      <span class="ld-brand-divider" aria-hidden="true"></span>
      <span class="ld-brand-client-tag">DESKTOP CLIENT</span>
    </header>

    <div class="ld-hero-block">
      <div class="ld-hero-kicker">
        <span class="ld-kicker-dot" aria-hidden="true"></span>
        <span>E2EE // ZERO-KNOWLEDGE ARCHITECTURE</span>
      </div>
      <h1 class="ld-hero-title">Sıfır Güven.<br />Tam Kontrol.</h1>
      <p class="ld-hero-subtitle">
        Mesajlarınız yalnızca yerel cihazınızda şifrelenir ve çözülür.
      </p>
    </div>

    <div class="ld-crypto-card">
      <div class="ld-crypto-card-head">
        <span class="ld-crypto-status">
          <span class="ld-crypto-status-dot" aria-hidden="true"></span>
          {cryptoContext.status}
        </span>
        <span class="ld-crypto-scope">{cryptoContext.scope}</span>
      </div>
      <div class="ld-crypto-spec">
        {#each cryptoContext.parts as part, idx}
          {#if idx > 0}<span class="ld-sep">•</span>{/if}{part}
        {/each}
      </div>
      <div class="ld-crypto-tags">
        {#each cryptoContext.tags as tag}
          <span class="ld-crypto-tag">{tag}</span>
        {/each}
      </div>
    </div>
  </section>

  <!-- Sağ Panel (%42) — Etkileşim ve Kimlik Doğrulama Alanı -->
  <section class="ld-auth-right" aria-label="Kimlik doğrulama">
    <div class="ld-auth-column">
      {#key step}
        <div class="ld-step-panel" transition:fly={stepTransition}>
          {#if step === 'welcome'}
            <div class="ld-auth-header">
              <div class="ld-step-kicker">
                <span class="ld-kicker-mini-dot" aria-hidden="true"></span>
                <span>{hasIdentity ? 'OTURUM HAZIR' : 'BAŞLANGIÇ'}</span>
              </div>
              <h2 class="ld-auth-title" id="welcome-title">
                {hasIdentity ? 'Oturum Açın' : 'Hoş Geldiniz'}
              </h2>
              <p class="ld-auth-desc">
                {hasIdentity
                  ? 'Bu cihazdaki şifreli kimliğinizle devam edin veya yeni hesap oluşturun.'
                  : 'Devam etmek için yeni bir kimlik oluşturun ya da mevcut hesabınızı açın.'}
              </p>
            </div>

            {#if hasIdentity}
              <div class="ld-identity-notice" role="status">
                <Icon name="user" size={14} />
                <span>
                  Kayıtlı kimlik: <strong>{$authStore.identityHint?.displayName ?? $authStore.identityHint?.username ?? 'Yerel Kimlik'}</strong>
                </span>
              </div>
            {/if}

            <div class="ld-actions-stack">
              <button type="button" class="ld-btn-primary" onclick={() => go('create')}>
                <span class="ld-btn-content">
                  <Icon name="plus" size={16} />
                  <span>Yeni Kimlik Oluştur</span>
                </span>
                <span class="ld-btn-arrow" aria-hidden="true">
                  <Icon name="arrow-right" size={16} />
                </span>
              </button>

              <div class="ld-secondary-group">
                <button type="button" class="ld-btn-secondary" onclick={() => goUnlock('pass')}>
                  <Icon name="key" size={15} />
                  <span>Mevcut Kimliğimle Giriş Yap</span>
                </button>

                <button type="button" class="ld-btn-secondary" onclick={() => goUnlock('recover')}>
                  <Icon name="shield" size={15} />
                  <span>Kurtarma Kodu ile Giriş</span>
                </button>
              </div>

              {#if hasIdentity}
                <button type="button" class="ld-reset-trigger" onclick={() => go('reset')}>
                  <Icon name="trash" size={13} />
                  <span>Parolayı mı unuttun? Cihazı sıfırla</span>
                </button>
              {/if}
            </div>

            <footer class="ld-form-footer">
              <Icon name="lock" size={13} />
              <span>Yerel şifreli depolama aktif. Sunucu içeriğe erişemez.</span>
            </footer>

          {:else if step === 'create'}
            <CreateIdentity
              onBack={() => go('welcome')}
              onCreated={handleCreated}
              identityExists={hasIdentity}
            />

          {:else if step === 'unlock'}
            <UnlockIdentity
              onBack={() => go('welcome')}
              onReset={() => go('reset')}
              onModeChange={(m) => (activeUnlockMode = m)}
              identityHint={$authStore.identityHint}
              initialMode={unlockMode}
            />

          {:else if step === 'reset'}
            <div class="ld-auth-header">
              <div class="ld-step-kicker danger">
                <Icon name="warning" size={12} />
                <span>CİHAZ SIFIRLAMA</span>
              </div>
              <h2 class="ld-auth-title" id="reset-title">Bu Cihazı Sıfırla</h2>
              <p class="ld-auth-desc">
                Parolanı ve kurtarma kodunu kaybettiysen kimliğine erişmek mümkün değildir. Sıfırlama işlemi <strong>tüm yerel verileri kalıcı olarak siler</strong>.
              </p>
            </div>

            {#if resetError}
              <div class="ld-alert-error" role="alert">
                <Icon name="warning" size={15} />
                <span>{resetError}</span>
              </div>
            {/if}

            <div class="ld-alert-warn" role="alert">
              <Icon name="warning" size={15} />
              <span>Bu işlem geri alınamaz. Emin değilsen önce kurtarma kodunu dene.</span>
            </div>

            <form class="ld-form" onsubmit={(e) => { e.preventDefault(); performReset(); }}>
              <div class="ld-field">
                <div class="ld-field-head">
                  <label class="ld-field-label" for="resetConfirm">Onay Kelimesi</label>
                  <span class="ld-field-hint">Onaylamak için "sıfırla" yazın</span>
                </div>
                <!-- svelte-ignore a11y_autofocus — confirmation field is the only interactive step -->
                <input
                  id="resetConfirm"
                  class="ld-input"
                  type="text"
                  bind:value={resetConfirm}
                  placeholder="sıfırla"
                  autocomplete="off"
                  spellcheck={false}
                  autofocus
                  required
                />
              </div>

              <div class="ld-form-actions">
                <button type="button" class="ld-btn-back" onclick={() => go('welcome')}>
                  <Icon name="arrow-left" size={15} />
                  <span>Geri</span>
                </button>
                <button
                  type="submit"
                  class="ld-btn-danger"
                  disabled={resetConfirm.trim().toLocaleLowerCase('tr') !== 'sıfırla' || resetLoading}
                >
                  {#if resetLoading}
                    <div class="veil-spinner veil-spinner-sm" aria-hidden="true"></div>
                    <span>Sıfırlanıyor…</span>
                  {:else}
                    <Icon name="trash" size={15} />
                    <span>Cihazı Sıfırla</span>
                  {/if}
                </button>
              </div>
            </form>

          {:else if step === 'recovery' && recoveryCode}
            <RecoveryCode code={recoveryCode} onContinue={() => recoveryAcknowledged.set(true)} />

          {:else if step === 'recovery'}
            <div class="ld-auth-header">
              <div class="ld-step-kicker">
                <Icon name="shield" size={12} />
                <span>KURTARMA BİLGİSİ</span>
              </div>
              <h2 class="ld-auth-title" id="recovery-help-title">Kurtarma</h2>
              <p class="ld-auth-desc">
                Kurtarma kodu yalnızca kimlik oluşturulurken bir kez gösterilir.
              </p>
            </div>
            <div class="ld-alert-warn" role="note">
              <Icon name="warning" size={15} />
              <span>
                Parolanı ve kurtarma kodunu kaybettiysen, şifreleme tasarımı gereği kimliğine
                erişmek mümkün değildir — bu cihazda yeni bir kimlik oluşturman gerekir.
              </span>
            </div>
            <div class="ld-form-actions">
              <button type="button" class="ld-btn-back" style="width: 100%; justify-content: center;" onclick={() => go('welcome')}>
                <Icon name="arrow-left" size={15} />
                <span>Geri</span>
              </button>
            </div>
          {/if}
        </div>
      {/key}
    </div>
  </section>
</div>

<style>
  .ld-auth-shell {
    --veil-brand: #10b981;
    --veil-brand-hover: #059669;
    --veil-brand-subtle: rgba(16, 185, 129, 0.12);
    --veil-brand-border: rgba(16, 185, 129, 0.28);
    --veil-info: #10b981;
    --veil-border-focus: #10b981;
    --veil-bg-surface: #14181f;
    --veil-bg-overlay: #1f242d;
    --veil-border: #232934;
    --veil-border-subtle: #1e232b;

    display: grid;
    grid-template-columns: 58fr 42fr;
    width: 100%;
    height: 100%;
    min-height: 0;
    overflow: hidden;
    background: #090b0e;
  }

  /* ── Sol Panel (%58) ───────────────────────────────────────────────────── */
  .ld-auth-left {
    position: relative;
    display: flex;
    flex-direction: column;
    justify-content: space-between;
    padding: 36px 48px 32px;
    background:
      radial-gradient(640px 440px at 14% 12%, rgba(16, 185, 129, 0.055), transparent 68%),
      radial-gradient(520px 420px at 88% 92%, rgba(255, 255, 255, 0.02), transparent 70%),
      #090b0e;
    overflow: hidden;
    min-height: 0;
  }

  .ld-auth-left::before {
    content: '';
    position: absolute;
    inset: 0;
    background-image:
      linear-gradient(to right, rgba(255, 255, 255, 0.028) 1px, transparent 1px),
      linear-gradient(to bottom, rgba(255, 255, 255, 0.028) 1px, transparent 1px);
    background-size: 40px 40px;
    -webkit-mask-image: radial-gradient(ellipse 82% 76% at 38% 46%, #000 30%, transparent 100%);
    mask-image: radial-gradient(ellipse 82% 76% at 38% 46%, #000 30%, transparent 100%);
    pointer-events: none;
  }

  .ld-auth-left > * {
    position: relative;
    z-index: var(--z-base);
  }

  .ld-brand-lockup {
    display: flex;
    align-items: center;
    gap: 12px;
  }

  .ld-brand-wordmark {
    display: inline-flex;
    align-items: center;
    gap: 0;
    font-family: var(--font-sans);
    font-size: 15px;
    font-weight: 720;
    letter-spacing: 0.12em;
    line-height: 1;
  }

  .ld-brand-ld {
    color: #eef2ff;
  }

  .ld-brand-chat {
    color: #8fa6ff;
    background: linear-gradient(110deg, #aebcff 0%, #7b93ff 100%);
    background-clip: text;
    -webkit-background-clip: text;
    -webkit-text-fill-color: transparent;
  }

  .ld-brand-divider {
    width: 1px;
    height: 14px;
    background: #222730;
    margin: 0 2px;
  }

  .ld-brand-client-tag {
    font-family: 'JetBrains Mono', 'Fira Code', var(--font-mono);
    font-size: 10.5px;
    font-weight: 500;
    letter-spacing: 0.1em;
    color: rgba(148, 163, 184, 0.65);
  }

  .ld-hero-block {
    max-width: 520px;
    margin: auto 0;
    padding: 20px 0;
  }

  .ld-hero-kicker {
    display: inline-flex;
    align-items: center;
    gap: 8px;
    font-family: 'JetBrains Mono', 'Fira Code', var(--font-mono);
    font-size: 11px;
    font-weight: 500;
    letter-spacing: 0.1em;
    color: #34d399;
    margin-bottom: 16px;
  }

  .ld-kicker-dot {
    width: 6px;
    height: 6px;
    border-radius: 50%;
    background: #10b981;
  }

  .ld-hero-title {
    margin: 0 0 14px;
    font-size: clamp(32px, 3.2vw, 44px);
    font-weight: 700;
    line-height: 1.08;
    letter-spacing: -0.035em;
    color: #f8fafc;
  }

  .ld-hero-subtitle {
    margin: 0;
    font-size: 14.5px;
    line-height: 1.55;
    color: #8b949e;
    max-width: 46ch;
  }

  .ld-crypto-card {
    max-width: 520px;
    background: rgba(15, 18, 22, 0.88);
    border: 1px solid #1e232b;
    border-radius: 10px;
    padding: 14px 16px;
    display: flex;
    flex-direction: column;
    gap: 8px;
    transition: border-color 150ms ease;
  }

  .ld-crypto-card-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    font-family: 'JetBrains Mono', 'Fira Code', var(--font-mono);
    font-size: 10.5px;
    letter-spacing: 0.08em;
  }

  .ld-crypto-status {
    display: inline-flex;
    align-items: center;
    gap: 7px;
    color: #9ca3af;
    font-weight: 600;
  }

  .ld-crypto-status-dot {
    width: 6px;
    height: 6px;
    border-radius: 50%;
    background: #10b981;
  }

  .ld-crypto-scope {
    color: #6b7280;
  }

  .ld-crypto-spec {
    font-family: 'JetBrains Mono', 'Fira Code', var(--font-mono);
    font-size: 12px;
    font-weight: 500;
    color: #e5e7eb;
    letter-spacing: -0.01em;
    line-height: 1.45;
  }

  .ld-sep {
    color: #10b981;
    margin: 0 7px;
  }

  .ld-crypto-tags {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
    padding-top: 2px;
  }

  .ld-crypto-tag {
    font-family: 'JetBrains Mono', 'Fira Code', var(--font-mono);
    font-size: 10.5px;
    color: #9ca3af;
    background: #161a20;
    border: 1px solid #222832;
    border-radius: 5px;
    padding: 2px 8px;
  }

  /* ── Sağ Panel (%42) ───────────────────────────────────────────────────── */
  .ld-auth-right {
    background: #0f1216;
    border-left: 1px solid #1e232b;
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    padding: 24px 34px;
    overflow-y: auto;
    min-height: 0;
  }

  .ld-auth-column {
    width: 100%;
    max-width: 400px;
    margin: auto 0;
  }

  .ld-step-panel {
    width: 100%;
  }

  /* ── Ortak Alt Ekran Tipografi & Form Sistemi (:global) ────────────────── */
  .ld-auth-column :global(.ld-auth-header) {
    margin-bottom: 18px;
  }

  .ld-auth-column :global(.ld-step-kicker) {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    font-family: 'JetBrains Mono', 'Fira Code', var(--font-mono);
    font-size: 11px;
    font-weight: 600;
    letter-spacing: 0.1em;
    text-transform: uppercase;
    color: #34d399;
    margin-bottom: 7px;
  }

  .ld-auth-column :global(.ld-step-kicker.danger) {
    color: #f87171;
  }

  .ld-kicker-mini-dot {
    width: 5px;
    height: 5px;
    border-radius: 50%;
    background: #10b981;
  }

  .ld-auth-column :global(.ld-auth-title) {
    margin: 0 0 5px;
    font-size: 21px;
    font-weight: 650;
    letter-spacing: -0.025em;
    color: #f9fafb;
    line-height: 1.2;
  }

  .ld-auth-column :global(.ld-auth-desc) {
    margin: 0;
    font-size: 13px;
    line-height: 1.48;
    color: #8b949e;
  }

  .ld-identity-notice {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 9px 12px;
    margin-bottom: 14px;
    border-radius: 8px;
    background: #14181f;
    border: 1px solid #232934;
    color: #cbd5e1;
    font-size: 12.5px;
  }

  .ld-identity-notice strong {
    color: #f8fafc;
    font-weight: 600;
  }

  .ld-actions-stack {
    display: flex;
    flex-direction: column;
    gap: 10px;
  }

  .ld-btn-primary {
    width: 100%;
    height: 42px;
    padding: 0 15px;
    border-radius: 8px;
    background: #10b981;
    border: 1px solid rgba(255, 255, 255, 0.14);
    box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.16);
    color: #050807;
    font-size: 13.5px;
    font-weight: 650;
    display: flex;
    align-items: center;
    justify-content: space-between;
    cursor: pointer;
    transition: all 150ms ease;
  }

  .ld-btn-primary:hover {
    background: #059669;
    border-color: rgba(255, 255, 255, 0.2);
  }

  .ld-btn-primary:active {
    transform: translateY(1px);
  }

  .ld-btn-content {
    display: inline-flex;
    align-items: center;
    gap: 9px;
  }

  .ld-btn-arrow {
    display: inline-flex;
    align-items: center;
    transition: transform 150ms ease;
  }

  .ld-btn-primary:hover .ld-btn-arrow {
    transform: translateX(2px);
  }

  .ld-secondary-group {
    display: flex;
    flex-direction: column;
    gap: 8px;
  }

  .ld-btn-secondary {
    width: 100%;
    height: 40px;
    padding: 0 14px;
    border-radius: 8px;
    background: #161a20;
    border: 1px solid #262c36;
    color: #e5e7eb;
    font-size: 13px;
    font-weight: 500;
    display: flex;
    align-items: center;
    gap: 10px;
    cursor: pointer;
    transition: all 150ms ease;
    text-align: left;
  }

  .ld-btn-secondary:hover {
    background: #1b2028;
    border-color: #3a4352;
    color: #ffffff;
  }

  .ld-btn-secondary:active {
    transform: translateY(1px);
  }

  .ld-reset-trigger {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    gap: 7px;
    width: 100%;
    margin-top: 2px;
    padding: 7px 10px;
    border-radius: 8px;
    background: transparent;
    border: none;
    color: #6b7280;
    font-size: 12px;
    font-weight: 500;
    cursor: pointer;
    transition: all 150ms ease;
  }

  .ld-reset-trigger:hover {
    color: #f87171;
    background: rgba(239, 68, 68, 0.08);
  }

  /* ── Form Alanları & Kontroller ────────────────────────────────────────── */
  .ld-auth-column :global(.ld-form) {
    display: flex;
    flex-direction: column;
    gap: 12px;
  }

  .ld-auth-column :global(.ld-field) {
    display: flex;
    flex-direction: column;
    min-width: 0;
  }

  .ld-auth-column :global(.ld-field-head) {
    display: flex;
    align-items: baseline;
    justify-content: space-between;
    gap: 8px;
    margin-bottom: 6px;
  }

  .ld-auth-column :global(.ld-field-label) {
    font-size: 12px;
    font-weight: 500;
    color: #d1d5db;
    line-height: 1.3;
  }

  .ld-auth-column :global(.ld-field-hint) {
    font-size: 11px;
    color: #6b7280;
    line-height: 1.3;
    white-space: nowrap;
  }

  .ld-auth-column :global(.ld-field-subhint) {
    margin-top: 5px;
    font-size: 11px;
    color: #6b7280;
    line-height: 1.4;
  }

  .ld-auth-column :global(.ld-field-error) {
    margin-top: 5px;
    font-size: 11px;
    color: #f87171;
    line-height: 1.4;
  }

  .ld-auth-column :global(.ld-pass-grid) {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: 12px;
  }

  .ld-auth-column :global(.ld-input-wrap) {
    position: relative;
    display: flex;
    align-items: center;
  }

  .ld-auth-column :global(.ld-input) {
    width: 100%;
    height: 40px;
    padding: 0 12px;
    background: #14181f;
    border: 1px solid #232934;
    border-radius: 8px;
    color: #f3f4f6;
    font-family: var(--font-sans);
    font-size: 13px;
    line-height: 1.4;
    outline: none;
    transition: all 150ms ease;
    box-sizing: border-box;
  }

  .ld-auth-column :global(.ld-input::placeholder) {
    color: #525b68;
  }

  .ld-auth-column :global(.ld-input:hover) {
    border-color: #323a48;
  }

  .ld-auth-column :global(.ld-input:focus) {
    border-color: #10b981;
    box-shadow: 0 0 0 2px rgba(16, 185, 129, 0.15);
  }

  .ld-auth-column :global(.ld-input.error) {
    border-color: #ef4444;
    box-shadow: 0 0 0 2px rgba(239, 68, 68, 0.14);
  }

  .ld-auth-column :global(.ld-input.has-toggle) {
    padding-right: 38px;
  }

  .ld-auth-column :global(.ld-input.has-paste) {
    padding-right: 76px;
  }

  .ld-auth-column :global(.ld-input.ld-mono) {
    font-family: 'JetBrains Mono', 'Fira Code', var(--font-mono);
    letter-spacing: 0.08em;
    font-size: 12.5px;
  }

  .ld-auth-column :global(.ld-input-icon-btn) {
    position: absolute;
    right: 6px;
    top: 50%;
    transform: translateY(-50%);
    width: 28px;
    height: 28px;
    border-radius: 6px;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    color: #6b7280;
    background: transparent;
    border: none;
    cursor: pointer;
    transition: all 150ms ease;
  }

  .ld-auth-column :global(.ld-input-icon-btn:hover) {
    color: #e5e7eb;
    background: rgba(255, 255, 255, 0.06);
  }

  .ld-auth-column :global(.ld-paste-btn) {
    position: absolute;
    right: 6px;
    top: 50%;
    transform: translateY(-50%);
    height: 26px;
    padding: 0 9px;
    border-radius: 5px;
    background: #1b212a;
    border: 1px solid #2b3340;
    color: #cbd5e1;
    font-family: 'JetBrains Mono', 'Fira Code', var(--font-mono);
    font-size: 11px;
    font-weight: 500;
    cursor: pointer;
    transition: all 150ms ease;
  }

  .ld-auth-column :global(.ld-paste-btn:hover) {
    background: rgba(16, 185, 129, 0.12);
    border-color: rgba(16, 185, 129, 0.35);
    color: #34d399;
  }

  /* ── Custom Zümrüt Yeşili Checkbox (Sıfır Mavi) ────────────────────────── */
  .ld-auth-column :global(.ld-remember-row) {
    display: inline-flex;
    align-items: center;
    gap: 9px;
    font-size: 12px;
    color: #9ca3af;
    cursor: pointer;
    user-select: none;
    margin-top: 2px;
    transition: color 150ms ease;
  }

  .ld-auth-column :global(.ld-remember-row:hover) {
    color: #e5e7eb;
  }

  .ld-auth-column :global(.ld-checkbox) {
    appearance: none;
    -webkit-appearance: none;
    width: 16px;
    height: 16px;
    flex-shrink: 0;
    border-radius: 4px;
    background: #14181f;
    border: 1px solid #2e3643;
    display: inline-grid;
    place-content: center;
    cursor: pointer;
    transition: all 150ms ease;
    margin: 0;
  }

  .ld-auth-column :global(.ld-checkbox:hover) {
    border-color: #10b981;
  }

  .ld-auth-column :global(.ld-checkbox:focus-visible) {
    outline: none;
    border-color: #10b981;
    box-shadow: 0 0 0 2px rgba(16, 185, 129, 0.2);
  }

  .ld-auth-column :global(.ld-checkbox:checked) {
    background: #10b981;
    border-color: #10b981;
  }

  .ld-auth-column :global(.ld-checkbox::after) {
    content: '';
    width: 8px;
    height: 5px;
    border-left: 1.8px solid #050807;
    border-bottom: 1.8px solid #050807;
    transform: rotate(-45deg) scale(0);
    margin-top: -1px;
    transition: transform 120ms ease;
  }

  .ld-auth-column :global(.ld-checkbox:checked::after) {
    transform: rotate(-45deg) scale(1);
  }

  /* ── Tutarlı Form Alt Barı (← Geri + Esnek Ana Aksiyon) ───────────────── */
  .ld-auth-column :global(.ld-form-actions) {
    display: flex;
    align-items: center;
    gap: 10px;
    margin-top: 6px;
  }

  .ld-auth-column :global(.ld-btn-back) {
    height: 40px;
    padding: 0 14px;
    border-radius: 8px;
    background: #161a20;
    border: 1px solid #262c36;
    color: #d1d5db;
    font-size: 13px;
    font-weight: 500;
    display: inline-flex;
    align-items: center;
    gap: 7px;
    flex-shrink: 0;
    cursor: pointer;
    transition: all 150ms ease;
  }

  .ld-auth-column :global(.ld-btn-back:hover) {
    background: #1c2129;
    border-color: #3a4352;
    color: #ffffff;
  }

  .ld-auth-column :global(.ld-btn-submit) {
    flex: 1;
    height: 40px;
    padding: 0 16px;
    border-radius: 8px;
    background: #10b981;
    border: 1px solid rgba(255, 255, 255, 0.14);
    box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.15);
    color: #050807;
    font-size: 13px;
    font-weight: 650;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    gap: 8px;
    cursor: pointer;
    transition: all 150ms ease;
  }

  .ld-auth-column :global(.ld-btn-submit:hover:not(:disabled)) {
    background: #059669;
    border-color: rgba(255, 255, 255, 0.2);
  }

  .ld-auth-column :global(.ld-btn-submit:disabled) {
    background: rgba(16, 185, 129, 0.2);
    border-color: rgba(16, 185, 129, 0.16);
    box-shadow: none;
    color: rgba(16, 185, 129, 0.5);
    cursor: not-allowed;
  }

  .ld-auth-column :global(.ld-btn-danger) {
    flex: 1;
    height: 40px;
    padding: 0 16px;
    border-radius: 8px;
    background: #dc2626;
    border: 1px solid rgba(255, 255, 255, 0.12);
    color: #ffffff;
    font-size: 13px;
    font-weight: 600;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    gap: 8px;
    cursor: pointer;
    transition: all 150ms ease;
  }

  .ld-auth-column :global(.ld-btn-danger:hover:not(:disabled)) {
    background: #b91c1c;
  }

  .ld-auth-column :global(.ld-btn-danger:disabled) {
    background: rgba(220, 38, 38, 0.2);
    border-color: rgba(220, 38, 38, 0.22);
    color: rgba(248, 113, 113, 0.55);
    cursor: not-allowed;
  }

  /* ── Uyarı, Footer ve Alt Linkler ──────────────────────────────────────── */
  .ld-auth-column :global(.ld-alert-error) {
    display: flex;
    align-items: flex-start;
    gap: 8px;
    padding: 9px 12px;
    margin-bottom: 12px;
    border-radius: 8px;
    background: rgba(239, 68, 68, 0.1);
    border: 1px solid rgba(239, 68, 68, 0.26);
    color: #fca5a5;
    font-size: 12px;
    line-height: 1.45;
  }

  .ld-auth-column :global(.ld-alert-warn) {
    display: flex;
    align-items: flex-start;
    gap: 8px;
    padding: 9px 12px;
    margin-bottom: 12px;
    border-radius: 8px;
    background: rgba(245, 158, 11, 0.08);
    border: 1px solid rgba(245, 158, 11, 0.24);
    color: #fcd34d;
    font-size: 12px;
    line-height: 1.45;
  }

  .ld-auth-column :global(.ld-form-footer) {
    display: flex;
    align-items: center;
    gap: 8px;
    margin-top: 18px;
    padding-top: 12px;
    border-top: 1px solid #1e232b;
    font-size: 12px;
    line-height: 1.45;
    color: #6b7280;
  }

  .ld-auth-column :global(.ld-form-footer .veil-icon) {
    color: #10b981;
    flex-shrink: 0;
  }

  .ld-auth-column :global(.ld-auth-links) {
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: 6px;
    margin-top: 16px;
    padding-top: 14px;
    border-top: 1px solid #1e232b;
  }

  .ld-auth-column :global(.ld-text-link) {
    background: transparent;
    border: none;
    padding: 4px 8px;
    border-radius: 6px;
    font-size: 12px;
    font-weight: 500;
    color: #8b949e;
    display: inline-flex;
    align-items: center;
    gap: 6px;
    cursor: pointer;
    transition: all 150ms ease;
    text-align: center;
  }

  .ld-auth-column :global(.ld-text-link:hover) {
    color: #10b981;
  }

  .ld-auth-column :global(.ld-text-link.danger:hover) {
    color: #f87171;
  }

  @media (max-width: 820px) {
    .ld-auth-shell {
      grid-template-columns: 1fr;
      overflow-y: auto;
    }

    .ld-auth-left {
      padding: 24px 24px 20px;
      gap: 20px;
    }

    .ld-auth-right {
      border-left: none;
      border-top: 1px solid #1e232b;
      padding: 24px;
    }
  }

  @media (max-width: 460px) {
    .ld-auth-column :global(.ld-pass-grid) {
      grid-template-columns: 1fr;
    }
  }
</style>
