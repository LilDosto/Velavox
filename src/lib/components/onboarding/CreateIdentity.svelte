<script lang="ts">
  import { authStore, type IdentityInfo } from '$lib/stores/auth';
  import { privacyToolsApi } from '$lib/api/tauri';
  import { humanizeError } from '$lib/utils/humanizeError';
  import Icon from '$lib/components/ui/Icon.svelte';

  let {
    onBack,
    onCreated,
    identityExists = false,
  }: {
    onBack: () => void;
    /** Called with the recovery code after a successful create. */
    onCreated: (recoveryCode: string | null) => void;
    /** True when the backend already holds an identity on this device. */
    identityExists?: boolean;
  } = $props();

  let username    = $state('');
  let displayName = $state('');
  let passphrase  = $state('');
  let passConfirm = $state('');
  let showPass    = $state(false);
  let rememberMe  = $state(true);
  let loading     = $state(false);
  let error       = $state<string | null>(null);

  let pwnedWarning = $state<string | null>(null);
  let pwnedDebounce: ReturnType<typeof setTimeout> | null = null;

  $effect(() => {
    const p = passphrase;
    if (pwnedDebounce) clearTimeout(pwnedDebounce);
    if (p.length >= 8) {
      pwnedDebounce = setTimeout(async () => {
        try {
          const res = await privacyToolsApi.checkPasswordPwned(p);
          if (res.isPwned) {
            pwnedWarning = `Bu parola bilinen ${res.breachCount.toLocaleString('tr-TR')} veri sızıntısında bulundu. Farklı bir parola seçmeniz önerilir.`;
          } else {
            pwnedWarning = null;
          }
        } catch {
          pwnedWarning = null;
        }
      }, 600);
    } else {
      pwnedWarning = null;
    }
  });

  function scorePassphrase(p: string): { label: string; color: string; segments: number } {
    if (!p) return { label: '', color: 'transparent', segments: 0 };
    let score = 0;
    if (p.length >= 12) score++;
    if (/[A-Z]/.test(p)) score++;
    if (/[0-9]/.test(p)) score++;
    if (/[^A-Za-z0-9]/.test(p)) score++;
    if (p.length >= 20) score++;
    if (score <= 1) return { label: 'Zayıf', color: '#ef4444', segments: 1 };
    if (score === 2) return { label: 'Orta', color: '#f59e0b', segments: 2 };
    if (score <= 4) return { label: 'Güçlü', color: '#10b981', segments: 3 };
    return { label: 'Çok güçlü', color: '#34d399', segments: 4 };
  }

  const passStrength = $derived(scorePassphrase(passphrase));

  const canCreate = $derived(
    username.trim().length >= 2 &&
    passphrase.length >= 8 &&
    passphrase === passConfirm &&
    !loading
  );

  async function createIdentity() {
    if (!canCreate) return;
    error = null;
    loading = true;
    try {
      const resp = await authStore.createIdentity(
        username.trim(),
        displayName.trim() || username.trim(),
        passphrase,
        rememberMe
      );
      const code = (resp as IdentityInfo & { recoveryCode?: string }).recoveryCode ?? null;
      onCreated(code);
    } catch (err) {
      const raw = String(err).replace(/^Error:\s*/, '');
      const msg = raw.toLowerCase();
      if (raw.includes('Invalid input:')) {
        error = raw.replace('Invalid input:', '').trim();
      } else if (msg.includes('identity exists') || msg.includes('identityexists') || msg.includes('kimlik var')) {
        error = 'Bu cihazda zaten kayıtlı bir kimlik var. Yeni kimlik oluşturmak için önce mevcut kimliği sıfırlamalısınız.';
      } else if (msg.includes('rate limit')) {
        error = 'Çok fazla deneme yapıldı. Lütfen biraz bekleyip tekrar deneyin.';
      } else {
        error = humanizeError(err, 'Kimlik oluşturulamadı. Lütfen bilgilerinizi kontrol edip tekrar deneyin.');
      }
    } finally {
      loading = false;
    }
  }
</script>

<div class="ld-auth-header">
  <div class="ld-step-kicker">
    <Icon name="plus" size={12} />
    <span>YENİ KİMLİK</span>
  </div>
  <h2 class="ld-auth-title" id="create-title">Yeni Kimlik Oluştur</h2>
  <p class="ld-auth-desc">
    E-posta gerekmez. Anahtarlarınız yerel cihazınızda üretilir.
  </p>
</div>

{#if identityExists}
  <div class="ld-alert-warn" role="status">
    <Icon name="info" size={15} />
    <span>Bu cihazda zaten kayıtlı bir kimlik mevcut; yeni kimlik için önce sıfırlama gerekebilir.</span>
  </div>
{/if}

{#if error}
  <div class="ld-alert-error" role="alert">
    <Icon name="warning" size={15} />
    <span>{error}</span>
  </div>
{/if}

<form class="ld-form" onsubmit={(e) => { e.preventDefault(); createIdentity(); }}>
  <div class="ld-field">
    <div class="ld-field-head">
      <label class="ld-field-label" for="username">Kullanıcı Adı</label>
      <span class="ld-field-hint">2-32 karakter, harf ve rakam</span>
    </div>
    <!-- svelte-ignore a11y_autofocus — first field of the creation flow -->
    <input
      id="username"
      class="ld-input"
      class:error={username.length > 0 && username.trim().length < 2}
      type="text"
      bind:value={username}
      placeholder="örn: atlas"
      maxlength={32}
      autocomplete="off"
      spellcheck={false}
      autofocus
      required
    />
  </div>

  <div class="ld-field">
    <div class="ld-field-head">
      <label class="ld-field-label" for="displayName">Görünen Ad</label>
      <span class="ld-field-hint">İsteğe bağlı</span>
    </div>
    <input
      id="displayName"
      class="ld-input"
      type="text"
      bind:value={displayName}
      placeholder={username || 'Görünen adın'}
      maxlength={64}
      autocomplete="off"
    />
  </div>

  <div class="ld-field">
    <div class="ld-pass-grid">
      <div class="ld-field">
        <div class="ld-field-head">
          <label class="ld-field-label" for="passphrase">Parola</label>
          <span class="ld-field-hint">En az 8</span>
        </div>
        <div class="ld-input-wrap">
          <input
            id="passphrase"
            class="ld-input has-toggle"
            type={showPass ? 'text' : 'password'}
            bind:value={passphrase}
            placeholder="••••••••"
            minlength={8}
            autocomplete="new-password"
            required
          />
          <button
            type="button"
            class="ld-input-icon-btn"
            onclick={() => (showPass = !showPass)}
            title={showPass ? 'Parolayı gizle' : 'Parolayı göster'}
            aria-label={showPass ? 'Parolayı gizle' : 'Parolayı göster'}
          >
            <Icon name={showPass ? 'eye-off' : 'eye'} size={15} />
          </button>
        </div>
      </div>

      <div class="ld-field">
        <div class="ld-field-head">
          <label class="ld-field-label" for="passConfirm">Parolayı Onayla</label>
        </div>
        <input
          id="passConfirm"
          class="ld-input"
          class:error={passConfirm.length > 0 && passConfirm !== passphrase}
          type={showPass ? 'text' : 'password'}
          bind:value={passConfirm}
          placeholder="••••••••"
          autocomplete="new-password"
          required
        />
      </div>
    </div>

    {#if passphrase}
      <div
        class="ld-strength-row"
        role="meter"
        aria-label="Parola gücü: {passStrength.label}"
        aria-valuemin={0}
        aria-valuemax={4}
        aria-valuenow={passStrength.segments}
      >
        <div class="ld-strength-track">
          {#each [1, 2, 3, 4] as n}
            <span
              class="ld-strength-seg"
              style:background={n <= passStrength.segments ? passStrength.color : '#1f2530'}
            ></span>
          {/each}
        </div>
        <span class="ld-strength-text" style:color={passStrength.color}>{passStrength.label}</span>
      </div>
    {/if}

    {#if passConfirm.length > 0 && passConfirm !== passphrase}
      <span class="ld-field-error" role="alert">Parolalar eşleşmiyor.</span>
    {/if}

    {#if pwnedWarning}
      <span class="ld-field-error" role="alert">{pwnedWarning}</span>
    {/if}
  </div>

  <label class="ld-remember-row">
    <input class="ld-checkbox" type="checkbox" bind:checked={rememberMe} />
    <span>Bu cihazda beni hatırla (Açılışta parola sorma)</span>
  </label>

  <div class="ld-form-actions">
    <button type="button" class="ld-btn-back" onclick={onBack}>
      <Icon name="arrow-left" size={15} />
      <span>Geri</span>
    </button>
    <button type="submit" class="ld-btn-submit" disabled={!canCreate}>
      {#if loading}
        <div class="veil-spinner veil-spinner-sm" aria-hidden="true"></div>
        <span>Oluşturuluyor…</span>
      {:else}
        <span>Kimlik Oluştur</span>
        <Icon name="arrow-right" size={15} />
      {/if}
    </button>
  </div>
</form>

<footer class="ld-form-footer">
  <Icon name="key" size={13} />
  <span>Parolanızı unutursanız verilerinize erişemezsiniz.</span>
</footer>

<style>
  .ld-strength-row {
    display: flex;
    align-items: center;
    gap: 10px;
    margin-top: 8px;
  }

  .ld-strength-track {
    flex: 1;
    display: grid;
    grid-template-columns: repeat(4, 1fr);
    gap: 5px;
  }

  .ld-strength-seg {
    height: 3px;
    border-radius: 999px;
    transition: background-color 150ms ease;
  }

  .ld-strength-text {
    font-family: 'JetBrains Mono', 'Fira Code', var(--font-mono);
    font-size: 10.5px;
    font-weight: 600;
    min-width: 60px;
    text-align: right;
  }
</style>
