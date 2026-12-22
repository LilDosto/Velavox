<script lang="ts">
  import { renderMarkdown, setupSpoilerReveal } from '$lib/utils/markdown';
  import { linkGuardStore, quickClassify } from '$lib/stores/linkGuard';
  import { trustedDomainsStore } from '$lib/stores/trustedDomains';

  let { content = '', onMention }: { content?: string; onMention?: (username: string) => void } = $props();

  let containerEl = $state<HTMLDivElement | null>(null);

  $effect(() => {
    void content;
    const el = containerEl;
    if (!el) return;
    const cleanupSpoiler = setupSpoilerReveal(el);
    const cleanupMentions = decorateMentions(el, onMention);
    const cleanupBadges = decorateLinkBadges(el);

    const onLinkClick = (e: MouseEvent) => {
      const target = e.target as HTMLElement | null;
      const anchor = target?.closest('a') as HTMLAnchorElement | null;
      if (!anchor || !el.contains(anchor)) return;

      const url = anchor.getAttribute('data-external-url') || anchor.href;
      if (!url) return;

      e.preventDefault();
      e.stopPropagation();

      void linkGuardStore.request(url);
    };

    el.addEventListener('click', onLinkClick);

    return () => {
      cleanupSpoiler?.();
      cleanupMentions?.();
      cleanupBadges?.();
      el.removeEventListener('click', onLinkClick);
    };
  });

  const MENTION_RE = /(^|[\s(])(@[A-Za-z0-9_.-]{1,64})/g;

  /**
   * Replace rendered @mentions with interactive pills. Runs on text nodes only,
   * so markdown formatting/code/links keep working and no HTML is injected.
   */
  function decorateLinkBadges(root: HTMLElement): () => void {
    const badges: HTMLElement[] = [];
    for (const anchor of root.querySelectorAll<HTMLAnchorElement>('a[href]')) {
      if (anchor.dataset.linkBadged) continue;
      const href = anchor.getAttribute('data-external-url') || anchor.href;
      if (!href || !/^https?:/i.test(href)) continue;
      const level = trustedDomainsStore.isTrusted(href) ? 'safe' : quickClassify(href);
      anchor.dataset.linkBadged = '1';
      if (level === 'dangerous') anchor.classList.add('link-danger');
      if (level !== 'unknown') {
        const badge = document.createElement('span');
        badge.className = `link-badge ${level}`;
        badge.textContent = level === 'safe' ? '✓' : '⛨';
        badge.title = level === 'safe' ? 'Güvenilir site' : 'Zararlı bağlantı';
        badge.setAttribute('aria-hidden', 'true');
        anchor.insertAdjacentElement('afterend', badge);
        badges.push(badge);
      }
    }
    return () => { for (const badge of badges) badge.remove(); };
  }

  function decorateMentions(root: HTMLElement, onMention?: (username: string) => void): () => void {
    if (!onMention) return () => {};
    const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
    const targets: Text[] = [];
    let node: Node | null;
    while ((node = walker.nextNode())) {
      const parent = node.parentElement;
      if (!parent || parent.closest('a, code, pre, .mention-pill')) continue;
      if (node.textContent && /@[A-Za-z0-9_.-]{1,64}/.test(node.textContent)) targets.push(node as Text);
    }
    for (const textNode of targets) {
      const text = textNode.textContent ?? '';
      const frag = document.createDocumentFragment();
      let last = 0;
      for (const match of text.matchAll(MENTION_RE)) {
        const idx = match.index ?? 0;
        const name = match[2].slice(1);
        if (idx > last) frag.appendChild(document.createTextNode(text.slice(last, idx)));
        if (match[1]) frag.appendChild(document.createTextNode(match[1]));
        const lower = name.toLowerCase();
        const pill = document.createElement('button');
        pill.type = 'button';
        pill.className = `mention-pill${lower === 'everyone' || lower === 'here' ? ' special' : ''}`;
        pill.textContent = `@${name}`;
        pill.dataset.username = name;
        frag.appendChild(pill);
        last = idx + match[0].length;
      }
      if (last < text.length) frag.appendChild(document.createTextNode(text.slice(last)));
      textNode.replaceWith(frag);
    }
    const onClick = (e: MouseEvent) => {
      const target = (e.target as HTMLElement | null)?.closest('.mention-pill') as HTMLElement | null;
      if (!target) return;
      e.preventDefault();
      e.stopPropagation();
      const name = target.dataset.username;
      if (name) onMention(name);
    };
    root.addEventListener('click', onClick);
    return () => root.removeEventListener('click', onClick);
  }

</script>




<div class="veil-markdown" bind:this={containerEl}>
  <!-- renderMarkdown escapes ALL user content — never raw HTML. -->
  {@html renderMarkdown(content)}
</div>

<style>
  .veil-markdown {
    white-space: normal;
    word-break: break-word;
    overflow-wrap: anywhere;
    line-height: 1.32;
  }
  .veil-markdown :global(br) {
    display: block;
    content: '';
    margin: 0;
  }
  .veil-markdown :global(a) {
    color: var(--veil-brand);
    text-decoration: none;
    cursor: pointer;
    transition: color var(--t-fast), text-decoration var(--t-fast);
  }
  .veil-markdown :global(a.link-danger) {
    color: var(--veil-danger);
    text-decoration-color: color-mix(in srgb, var(--veil-danger) 65%, transparent);
  }
  .veil-markdown :global(.link-badge) {
    display: inline-block;
    margin-left: 2px;
    font-size: 10px;
    font-weight: 700;
    line-height: 1;
    vertical-align: 1px;
  }
  .veil-markdown :global(.link-badge.safe) { color: var(--veil-success); }
  .veil-markdown :global(.link-badge.dangerous) { color: var(--veil-danger); }
  .veil-markdown :global(a:hover) {
    text-decoration: underline;
    color: var(--veil-brand-hover);
  }
  .veil-markdown :global(a.trusted) {
    color: var(--veil-brand);
  }
  .veil-markdown :global(pre) { white-space: pre; }
  .veil-markdown :global(.mention-pill) {
    display: inline;
    padding: 0 3px;
    border-radius: 4px;
    border: none;
    background: rgba(16, 185, 129, 0.16);
    color: #6ee7b7;
    font-size: inherit;
    font-weight: 600;
    cursor: pointer;
    line-height: inherit;
  }
  .veil-markdown :global(.mention-pill:hover) { background: rgba(16, 185, 129, 0.26); }
  .veil-markdown :global(.mention-pill.special) {
    border-color: rgba(245, 158, 11, 0.32);
    background: rgba(245, 158, 11, 0.14);
    color: #fbbf24;
  }
</style>
