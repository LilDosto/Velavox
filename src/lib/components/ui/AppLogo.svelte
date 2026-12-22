<script lang="ts">
  /**
   * Velavox AppLogo — tek kaynak marka logo component'i.
   * Kaynak: static/velavox-logo.png
   * Her yerde (onboarding, splash, sidebar, hakkında, ayarlar) aynı logo
   * kullanılır; buradan değiştirmek tüm uygulamaya yayılır.
   */
  let {
    size = 56,
    radius = 0,
    alt = 'Velavox',
    title,
    class: className = '',
  }: {
    size?: number;
    /** Köşe yuvarlaklığı (px). */
    radius?: number;
    alt?: string;
    title?: string;
    class?: string;
  } = $props();

  let computedRadius = $derived(radius ?? 0);
</script>

<img
  src="/velavox-logo.png"
  {alt}
  {title}
  class="veil-app-logo {className}"
  style:width="{size}px"
  style:height="{size}px"
  style:border-radius="{computedRadius}px"
  draggable="false"
/>

<style>
  .veil-app-logo {
    display: inline-block;
    object-fit: contain;
    flex-shrink: 0;
    user-select: none;
    -webkit-user-drag: none;
    transition: transform var(--t-fast), filter var(--t-fast), border-radius var(--t-fast);
  }
</style>
