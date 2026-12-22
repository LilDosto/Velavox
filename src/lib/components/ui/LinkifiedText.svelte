<script lang="ts">
  import Icon from '$lib/components/ui/Icon.svelte';
  import { linkGuardStore, quickClassify } from '$lib/stores/linkGuard';
  import { trustedDomainsStore } from '$lib/stores/trustedDomains';

  interface Props {
    text: string;
    /** Optional additional class for the wrapper. */
    class?: string;
  }
  let { text, class: className = '' }: Props = $props();
  const trustedConfig = $derived($trustedDomainsStore);
  function levelFor(href: string) {
    return trustedConfig && trustedDomainsStore.isTrusted(href) ? 'safe' : quickClassify(href);
  }

  type Segment = { kind: 'text'; value: string } | { kind: 'link'; value: string; href: string };

  const URL_RE = /(https?:\/\/[^\s<>"']+|www\.[^\s<>"']+)/gi;
  const TRAILING = /[.,!?;:)\]}]+$/;

  function normalize(raw: string): string | null {
    let candidate = raw.replace(TRAILING, '');
    if (/^www\./i.test(candidate)) candidate = `https://${candidate}`;
    try {
      const url = new URL(candidate);
      if (url.protocol !== 'http:' && url.protocol !== 'https:') return null;
      return url.toString();
    } catch {
      return null;
    }
  }

  const segments = $derived.by<Segment[]>(() => {
    const out: Segment[] = [];
    let last = 0;
    for (const match of text.matchAll(URL_RE)) {
      const raw = match[0];
      const index = match.index ?? 0;
      if (index > last) out.push({ kind: 'text', value: text.slice(last, index) });
      const href = normalize(raw);
      if (href) out.push({ kind: 'link', value: raw.replace(TRAILING, ''), href });
      else out.push({ kind: 'text', value: raw });
      last = index + raw.length;
    }
    if (last < text.length) out.push({ kind: 'text', value: text.slice(last) });
    return out;
  });

  function activate(event: MouseEvent, href: string) {
    event.preventDefault();
    event.stopPropagation();
    void linkGuardStore.request(href);
  }
</script>

<span class="ld-linkified {className}">
  {#each segments as segment, i (i)}
    {#if segment.kind === 'link'}
      {@const level = levelFor(segment.href)}
      <button
        type="button"
        class="ld-linkified-link"
        class:dangerous={level === 'dangerous'}
        title={level === 'dangerous' ? 'Zararlı bağlantı — ayrıntı için tıklayın' : segment.href}
        onclick={(e) => activate(e, segment.href)}
      >{segment.value}</button>
      {#if level === 'safe'}
        <span class="ld-link-badge safe" title="Güvenilir site" aria-label="Güvenilir site">✓</span>
      {:else if level === 'dangerous'}
        <span class="ld-link-badge dangerous" title="Zararlı bağlantı" aria-label="Zararlı bağlantı"><Icon name="shield-alert" size={11} /></span>
      {/if}
    {:else}
      {segment.value}
    {/if}
  {/each}
</span>

<style>
  .ld-linkified {
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }

  .ld-linkified-link {
    display: inline;
    margin: 0;
    padding: 0;
    border: 0;
    background: transparent;
    color: inherit;
    font: inherit;
    line-height: inherit;
    text-align: left;
    text-decoration: underline;
    text-decoration-color: color-mix(in srgb, currentColor 45%, transparent);
    text-underline-offset: 2px;
    cursor: pointer;
  }

  .ld-linkified-link:hover {
    text-decoration-color: currentColor;
    text-decoration-thickness: 1.5px;
  }
  .ld-linkified-link.dangerous {
    text-decoration-color: color-mix(in srgb, var(--veil-danger) 70%, transparent);
  }
  .ld-link-badge {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    vertical-align: 1px;
    margin-left: 2px;
    line-height: 1;
    font-size: 10px;
    font-weight: 700;
    cursor: default;
  }
  .ld-link-badge.safe { color: var(--veil-success); }
  .ld-link-badge.dangerous { color: var(--veil-danger); }

  .ld-linkified-link:focus-visible {
    outline: 1px solid currentColor;
    outline-offset: 2px;
    border-radius: 2px;
  }
</style>
