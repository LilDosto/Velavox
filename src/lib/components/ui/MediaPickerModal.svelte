<script lang="ts">
  import Icon from './Icon.svelte';
  import Avatar from './Avatar.svelte';
  import BannerImage from './BannerImage.svelte';
  import { getRecentMedia } from '$lib/utils/recentMedia';

  let {
    open = false,
    mode = 'avatar',
    userId = '',
    displayName = '',
    currentHash = null,
    onUpload,
    onPickGif,
    onSelectRecent,
    onClose,
  }: {
    open: boolean;
    mode: 'avatar' | 'banner';
    userId: string;
    displayName?: string;
    currentHash?: string | null;
    onUpload: (mode: 'avatar' | 'banner') => void;
    onPickGif: (mode: 'avatar' | 'banner') => void;
    onSelectRecent: (mode: 'avatar' | 'banner', hash: string) => void;
    onClose: () => void;
  } = $props();

  const recentItems = $derived.by(() => {
    if (!open || !userId) return [] as string[];
    const saved = getRecentMedia(userId, mode);
    if (currentHash && currentHash.trim() && !saved.includes(currentHash.trim())) {
      return [currentHash.trim(), ...saved].slice(0, 6);
    }
    return saved;
  });

  const slots = $derived(Array.from({ length: 6 }, (_, i) => recentItems[i] ?? null));
  const recentHeading = $derived(mode === 'avatar' ? 'Son avatarlar' : "Son banner'lar");

  function handleWindowKeydown(e: KeyboardEvent) {
    if (!open) return;
    if (e.key === 'Escape') {
      e.preventDefault();
      e.stopPropagation();
      onClose();
    }
  }
</script>

<svelte:window onkeydown={handleWindowKeydown} />

{#if open}
  <div
    class="veil-mp-backdrop"
    role="presentation"
    onmousedown={(e) => {
      if (e.target === e.currentTarget) onClose();
    }}
  >
    <div
      class="veil-mp-modal"
      role="dialog"
      aria-modal="true"
      aria-label="Bir Görsel Seç"
      tabindex="-1"
    >
      <header class="veil-mp-header">
        <h3 class="veil-mp-title">Bir Görsel Seç</h3>
        <button
          type="button"
          class="veil-mp-close"
          aria-label="Kapat"
          title="Kapat"
          onclick={onClose}
        >
          <Icon name="x" size={16} />
        </button>
      </header>

      <div class="veil-mp-cards">
        <button
          type="button"
          class="veil-mp-card"
          onclick={() => {
            const target = mode;
            onClose();
            onUpload(target);
          }}
        >
          <div class="veil-mp-card-icon">
            <Icon name="upload" size={22} />
          </div>
          <span class="veil-mp-card-title">Görsel Yükle</span>
          <span class="veil-mp-card-sub">PNG, JPG, GIF veya WEBP seç</span>
        </button>

        <button
          type="button"
          class="veil-mp-card"
          data-gif-toggle
          onclick={() => {
            const target = mode;
            onClose();
            onPickGif(target);
          }}
        >
          <div class="veil-mp-card-icon gif">
            <Icon name="image" size={22} />
          </div>
          <span class="veil-mp-card-title">GIF Seç</span>
          <span class="veil-mp-card-sub">Animasyonlu GIF ara</span>
        </button>
      </div>

      <div class="veil-mp-recent">
        <div class="veil-mp-recent-head">
          <div class="veil-mp-recent-title">{recentHeading}</div>
          <p class="veil-mp-recent-sub">En son yüklediğin 6 görsele hızlıca eriş.</p>
        </div>

        <div class="veil-mp-slots" class:banner-mode={mode === 'banner'}>
          {#each slots as itemHash, idx (itemHash ?? `empty-${idx}`)}
            {#if itemHash}
              <button
                type="button"
                class="veil-mp-slot filled"
                class:active={currentHash === itemHash}
                class:banner={mode === 'banner'}
                title="Bu görseli kullan"
                aria-label="Kayıtlı görseli uygula"
                onclick={() => {
                  const target = mode;
                  onClose();
                  onSelectRecent(target, itemHash);
                }}
              >
                {#if mode === 'avatar'}
                  <Avatar name={displayName || 'Kullanıcı'} hash={itemHash} size="lg" animate={false} />
                {:else}
                  <BannerImage hash={itemHash} alt="" class="veil-mp-slot-banner" />
                {/if}
              </button>
            {:else}
              <div
                class="veil-mp-slot empty"
                class:banner={mode === 'banner'}
                aria-hidden="true"
              >
                <Icon name={mode === 'avatar' ? 'user' : 'image'} size={16} />
              </div>
            {/if}
          {/each}
        </div>
      </div>
    </div>
  </div>
{/if}

<style>
  .veil-mp-backdrop {
    position: fixed;
    inset: 0;
    z-index: calc(var(--z-modal, 200) + 15);
    background: rgba(0, 0, 0, 0.65);
    display: flex;
    align-items: center;
    justify-content: center;
    padding: 16px;
  }

  .veil-mp-modal {
    width: min(460px, 100%);
    background: #14181f;
    border: 1px solid #252b36;
    border-radius: 12px;
    box-shadow: 0 24px 56px rgba(0, 0, 0, 0.65);
    padding: 18px;
    display: flex;
    flex-direction: column;
    gap: 16px;
  }

  .veil-mp-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
  }

  .veil-mp-title {
    margin: 0;
    font-size: 16px;
    font-weight: 700;
    color: #f3f4f6;
  }

  .veil-mp-close {
    width: 28px;
    height: 28px;
    border: none;
    border-radius: 6px;
    background: transparent;
    color: #9ca3af;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    cursor: pointer;
    transition: background var(--t-fast), color var(--t-fast);
  }

  .veil-mp-close:hover {
    background: rgba(255, 255, 255, 0.08);
    color: #ffffff;
  }

  .veil-mp-cards {
    display: grid;
    grid-template-columns: repeat(2, 1fr);
    gap: 10px;
  }

  .veil-mp-card {
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: 8px;
    padding: 18px 12px;
    border-radius: 10px;
    border: 1px solid #232934;
    background: #1a1f28;
    color: #f3f4f6;
    cursor: pointer;
    text-align: center;
    transition: border-color var(--t-fast), background var(--t-fast);
  }

  .veil-mp-card:hover {
    background: #202631;
    border-color: #10b981;
  }

  .veil-mp-card-icon {
    width: 44px;
    height: 44px;
    border-radius: 50%;
    background: rgba(16, 185, 129, 0.14);
    color: #10b981;
    display: flex;
    align-items: center;
    justify-content: center;
  }

  .veil-mp-card-icon.gif {
    background: rgba(255, 255, 255, 0.08);
    color: #e5e7eb;
  }

  .veil-mp-card-title {
    font-size: 13.5px;
    font-weight: 600;
  }

  .veil-mp-card-sub {
    font-size: 11.5px;
    color: #9ca3af;
  }

  .veil-mp-recent {
    display: flex;
    flex-direction: column;
    gap: 10px;
    padding-top: 4px;
    border-top: 1px solid #1e232d;
  }

  .veil-mp-recent-title {
    font-size: 12.5px;
    font-weight: 700;
    color: #e5e7eb;
  }

  .veil-mp-recent-sub {
    margin: 2px 0 0;
    font-size: 11.5px;
    color: #9ca3af;
  }

  .veil-mp-slots {
    display: grid;
    grid-template-columns: repeat(6, 1fr);
    gap: 8px;
  }

  .veil-mp-slots.banner-mode {
    grid-template-columns: repeat(3, 1fr);
  }

  .veil-mp-slot {
    height: 54px;
    border-radius: 10px;
    border: 1px solid #222834;
    background: #0e1116;
    display: flex;
    align-items: center;
    justify-content: center;
    overflow: hidden;
    padding: 0;
  }

  .veil-mp-slot.banner {
    height: 56px;
    border-radius: 8px;
  }

  .veil-mp-slot.filled {
    cursor: pointer;
    transition: border-color var(--t-fast), transform var(--t-fast);
  }

  .veil-mp-slot.filled:hover {
    border-color: #10b981;
    transform: translateY(-1px);
  }

  .veil-mp-slot.filled.active {
    border-color: #10b981;
    box-shadow: 0 0 0 1px #10b981;
  }

  .veil-mp-slot.empty {
    color: #374151;
    border-style: dashed;
  }

  .veil-mp-slot :global(.veil-avatar) {
    width: 42px;
    height: 42px;
  }

  .veil-mp-slot :global(.veil-mp-slot-banner),
  .veil-mp-slot :global(.veil-mp-slot-banner img) {
    width: 100%;
    height: 100%;
    object-fit: cover;
    display: block;
  }
</style>
