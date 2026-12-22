<script lang="ts">
  import { clockSeconds } from '$lib/stores/clock';
  import { formatActivityElapsedShort } from '$lib/stores/activity';

  let { startedAt = null }: { startedAt?: number | null } = $props();
  const text = $derived(startedAt ? formatActivityElapsedShort(startedAt, $clockSeconds) : '');
</script>

{#if text}<span class="veil-act-time">· {text}</span>{/if}

<style>
  .veil-act-time {
    color: var(--veil-text-muted);
    font-size: 11px;
    font-variant-numeric: tabular-nums;
    flex-shrink: 0;
  }
</style>
