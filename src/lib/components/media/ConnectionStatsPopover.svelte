<script lang="ts">
  import { portal } from '$lib/actions/portal';
  import { mediaStore } from '$lib/stores/media';
  import { mediaStatsStore, setStatsPopoverOpen } from '$lib/stores/mediaLiveState';
  import { computePopoverPosition } from '$lib/utils/popoverPosition';
  import { isSoftwareCpuBottleneck, type VideoStreamDiag } from '$lib/utils/rtcStats';

  let {
    open = false,
    anchor = null,
    onClose,
  }: {
    open?: boolean;
    anchor?: HTMLElement | null;
    onClose?: () => void;
  } = $props();

  const media = $derived($mediaStore);
  const mediaStats = $derived($mediaStatsStore);
  const stats = $derived(mediaStats.webrtcStats);
  const nativeShare = $derived(mediaStats.nativeShareStats?.active ? mediaStats.nativeShareStats : null);

  let posStyle = $state('');

  $effect(() => {
    if (!open) return;
    setStatsPopoverOpen(true);
    return () => {
      setStatsPopoverOpen(false);
    };
  });

  $effect(() => {
    if (!open || !anchor || typeof window === 'undefined') {
      posStyle = '';
      return;
    }
    const update = () => {
      if (!anchor.isConnected) return;
      const p = computePopoverPosition({
        anchor: anchor.getBoundingClientRect(),
        viewportWidth: window.innerWidth,
        viewportHeight: window.innerHeight,
        preferredWidth: 276,
        preferredMaxHeight: 340,
        gap: 10,
        topMargin: 8,
        edgeMargin: 10,
        align: 'left',
      });
      posStyle = `left:${p.left}px;bottom:${p.bottom}px;width:${p.width}px;max-height:${p.maxHeight}px;`;
    };
    update();
    const rafId = requestAnimationFrame(update);
    window.addEventListener('resize', update);
    return () => {
      cancelAnimationFrame(rafId);
      window.removeEventListener('resize', update);
    };
  });

  function formatQualityLabel(q: string): string {
    switch (q) {
      case 'excellent':
        return 'Mükemmel';
      case 'good':
        return 'İyi';
      case 'poor':
        return 'Zayıf';
      case 'lost':
        return 'Koptu';
      default:
        return 'Ölçülüyor';
    }
  }

  function formatBitrate(kbps: number | null): string {
    if (kbps === null) return '—';
    if (kbps >= 1000) return `${(kbps / 1000).toFixed(2)} Mbps`;
    return `${kbps} kbps`;
  }

  function formatLimitation(reason: string | null): string {
    switch (reason) {
      case 'bandwidth':
        return 'Bant Genişliği';
      case 'cpu':
        return 'CPU';
      case 'other':
        return 'Diğer';
      case 'none':
        return 'Yok';
      default:
        return '—';
    }
  }

  function formatTransport(protocol: string | null, candidateType: string | null): string {
    if (!protocol && !candidateType) return 'Ölçülüyor…';
    const proto = protocol ? protocol.toUpperCase() : '?';
    const cand = candidateType ?? '?';
    return `${proto} · ${cand}`;
  }

  function formatResFps(v: VideoStreamDiag): string {
    const res = v.width && v.height ? `${v.width}×${v.height}` : '—';
    const fps = v.fps !== null ? `${v.fps} FPS` : '—';
    return `${res} @ ${fps}`;
  }

  const transportWarning = $derived(
    stats?.protocol === 'tcp' || stats?.candidateType === 'relay'
  );
</script>

{#if open}
  <div
    class="veil-rtc-stats-popover"
    style={posStyle}
    use:portal
    data-popover-root
    role="dialog"
    aria-label="Bağlantı ve yayın istatistikleri"
  >
    <div class="veil-rtc-stats-head">
      <span>Bağlantı &amp; Yayın Bilgisi</span>
      <button
        type="button"
        class="veil-rtc-stats-close"
        aria-label="Kapat"
        onclick={() => onClose?.()}
      >×</button>
    </div>

    <div class="veil-rtc-stats-rows">
      <div class="veil-rtc-row">
        <span class="veil-rtc-k">Ping (RTT)</span>
        <span class="veil-rtc-v mono">
          {mediaStats.latencyMs !== null ? `${mediaStats.latencyMs} ms` : 'Ölçülüyor…'}
        </span>
      </div>

      <div class="veil-rtc-row">
        <span class="veil-rtc-k">Taşıma / ICE</span>
        <span class="veil-rtc-v mono" class:warn={transportWarning}>
          {formatTransport(stats?.protocol ?? null, stats?.candidateType ?? null)}
        </span>
      </div>

      <div class="veil-rtc-row">
        <span class="veil-rtc-k">Bağlantı Kalitesi</span>
        <span class="veil-rtc-v">{formatQualityLabel(media.connectionQuality)}</span>
      </div>

      <div class="veil-rtc-row">
        <span class="veil-rtc-k">Şifreleme (E2EE)</span>
        <span class="veil-rtc-v mono" class:warn={!media.isE2ee}>
          {media.isE2ee
            ? `SFrame Aktif${stats?.e2eeEpoch !== undefined && stats?.e2eeEpoch !== null ? ` (#${stats.e2eeEpoch})` : ''}`
            : 'Kapalı'}
        </span>
      </div>

      {#if stats?.availableOutgoingKbps !== null && stats?.availableOutgoingKbps !== undefined}
        <div class="veil-rtc-row">
          <span class="veil-rtc-k">Tahmini Çıkış</span>
          <span class="veil-rtc-v mono">{formatBitrate(stats.availableOutgoingKbps)}</span>
        </div>
      {/if}

      {#if nativeShare}
        <div class="veil-rtc-section">Ekran Paylaşımı (Yerel)</div>
        <div class="veil-rtc-row">
          <span class="veil-rtc-k">Codec / Kodlayıcı</span>
          <span class="veil-rtc-v mono">
            {(nativeShare.codec ?? '—').toUpperCase()} · {nativeShare.zeroCopyD3d11 ? 'D3D11' : 'CPU'}
          </span>
        </div>
        <div class="veil-rtc-row">
          <span class="veil-rtc-k">Çözünürlük</span>
          <span class="veil-rtc-v mono">
            {nativeShare.width && nativeShare.height ? `${nativeShare.width}×${nativeShare.height}` : '—'} @ {nativeShare.measuredFps || nativeShare.fps} FPS
          </span>
        </div>
        <div class="veil-rtc-row">
          <span class="veil-rtc-k">Gerçek Bitrate</span>
          <span class="veil-rtc-v mono">
            {formatBitrate(nativeShare.measuredBitrateKbps || nativeShare.bitrateKbps)}
          </span>
        </div>
        {#if nativeShare.pausedMinimized}
          <div class="veil-rtc-row">
            <span class="veil-rtc-k">Durum</span>
            <span class="veil-rtc-v warn">Duraklatıldı (Küçültülmüş)</span>
          </div>
        {/if}
      {/if}

      {#snippet videoBlock(title: string, v: VideoStreamDiag)}
        <div class="veil-rtc-section">{title}</div>
        <div class="veil-rtc-row">
          <span class="veil-rtc-k">Codec</span>
          <span class="veil-rtc-v mono">{v.codec ?? '—'}</span>
        </div>
        {#if v.direction === 'outbound'}
          <div class="veil-rtc-row">
            <span class="veil-rtc-k">Kodlayıcı</span>
            <span class="veil-rtc-v mono" class:warn={isSoftwareCpuBottleneck(v)}>
              {v.encoderImplementation ?? '—'}
            </span>
          </div>
        {:else}
          <div class="veil-rtc-row">
            <span class="veil-rtc-k">Çözücü</span>
            <span class="veil-rtc-v mono">{v.decoderImplementation ?? '—'}</span>
          </div>
        {/if}
        <div class="veil-rtc-row">
          <span class="veil-rtc-k">Çözünürlük</span>
          <span class="veil-rtc-v mono">{formatResFps(v)}</span>
        </div>
        <div class="veil-rtc-row">
          <span class="veil-rtc-k">Bitrate</span>
          <span class="veil-rtc-v mono">
            {formatBitrate(v.bitrateKbps)}{v.layerCount && v.layerCount > 1 ? ` (${v.layerCount} katman)` : ''}
          </span>
        </div>
        {#if v.direction === 'outbound' && v.qualityLimitationReason}
          <div class="veil-rtc-row">
            <span class="veil-rtc-k">Kısıtlama</span>
            <span
              class="veil-rtc-v"
              class:warn={v.qualityLimitationReason === 'bandwidth' || v.qualityLimitationReason === 'cpu'}
            >
              {formatLimitation(v.qualityLimitationReason)}
            </span>
          </div>
        {/if}
        {#if v.packetLossPct !== null}
          <div class="veil-rtc-row">
            <span class="veil-rtc-k">Paket Kaybı (Anlık)</span>
            <span class="veil-rtc-v mono" class:warn={v.packetLossPct >= 3}>%{v.packetLossPct.toFixed(1)}</span>
          </div>
        {/if}
        {#if v.direction === 'inbound' && (v.freezeCount || v.framesDropped)}
          <div class="veil-rtc-row">
            <span class="veil-rtc-k">Donma / Atlanan</span>
            <span class="veil-rtc-v mono">{v.freezeCount ?? 0} / {v.framesDropped ?? 0}</span>
          </div>
        {/if}
      {/snippet}

      {#if stats?.outboundCamera || stats?.outboundScreen}
        {#if stats.outboundCamera}
          {@render videoBlock('Giden Kamera', stats.outboundCamera)}
        {/if}
        {#if stats.outboundScreen}
          {@render videoBlock('Giden Ekran', stats.outboundScreen)}
        {/if}
      {:else if stats?.outboundVideo}
        {@render videoBlock('Giden Video', stats.outboundVideo)}
      {/if}

      {#if stats?.inboundCamera || stats?.inboundScreen}
        {#if stats.inboundCamera}
          {@render videoBlock('Gelen Kamera', stats.inboundCamera)}
        {/if}
        {#if stats.inboundScreen}
          {@render videoBlock('Gelen Ekran', stats.inboundScreen)}
        {/if}
      {:else if stats?.inboundVideo}
        {@render videoBlock('Gelen Video', stats.inboundVideo)}
      {/if}

      {#if stats?.inboundAudio}
        <div class="veil-rtc-section">Ses (Gelen)</div>
        <div class="veil-rtc-row">
          <span class="veil-rtc-k">Jitter / Kayıp</span>
          <span class="veil-rtc-v mono">
            {stats.inboundAudio.jitterMs !== null ? `${stats.inboundAudio.jitterMs} ms` : '—'}
            ·
            {stats.inboundAudio.packetLossPct !== null ? `%${stats.inboundAudio.packetLossPct.toFixed(1)}` : '—'}
          </span>
        </div>
      {/if}
    </div>
  </div>
{/if}

<style>
  .veil-rtc-stats-popover {
    position: fixed;
    z-index: var(--z-tooltip, 300);
    background: #14181f;
    border: 1px solid #262c38;
    border-radius: 10px;
    box-shadow: 0 14px 36px rgba(0, 0, 0, 0.58);
    color: #e5e7eb;
    font-size: 12px;
    overflow-y: auto;
    padding: 10px 12px;
    box-sizing: border-box;
  }

  .veil-rtc-stats-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding-bottom: 7px;
    margin-bottom: 7px;
    border-bottom: 1px solid #202633;
    font-weight: 600;
    font-size: 12px;
    color: #f3f4f6;
  }

  .veil-rtc-stats-close {
    border: none;
    background: transparent;
    color: #9ca3af;
    font-size: 16px;
    line-height: 1;
    cursor: pointer;
    padding: 0 2px;
  }

  .veil-rtc-stats-close:hover {
    color: #ffffff;
  }

  .veil-rtc-stats-rows {
    display: flex;
    flex-direction: column;
    gap: 5px;
  }

  .veil-rtc-section {
    margin-top: 6px;
    padding-top: 6px;
    border-top: 1px solid #202633;
    font-size: 10.5px;
    font-weight: 700;
    text-transform: uppercase;
    letter-spacing: 0.05em;
    color: #8b93a1;
  }

  .veil-rtc-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
  }

  .veil-rtc-k {
    color: #9ca3af;
    font-size: 11.5px;
  }

  .veil-rtc-v {
    color: #f3f4f6;
    font-weight: 600;
    font-size: 11.5px;
    text-align: right;
  }

  .veil-rtc-v.mono {
    font-family: var(--font-mono, monospace);
    font-variant-numeric: tabular-nums;
  }

  .veil-rtc-v.warn {
    color: #f59e0b;
  }
</style>
