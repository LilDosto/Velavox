<script lang="ts">
  import { onMount } from 'svelte';
  import { authStore } from '$lib/stores/auth';
  import { uiStore } from '$lib/stores/ui';
  import { mediaStore } from '$lib/stores/media';
  import { mediaStatsStore } from '$lib/stores/mediaLiveState';
  import { callStore } from '$lib/stores/call';
  import { spaceStore } from '$lib/stores/spaces';
  import { friendsStore } from '$lib/stores/friends';
  import { settingsApi } from '$lib/api/tauri';
  import UserStatusMenu from '../ui/UserStatusMenu.svelte';
  import Avatar from '$lib/components/ui/Avatar.svelte';
  import Icon from '$lib/components/ui/Icon.svelte';
  import DevicePopover from '$lib/components/media/DevicePopover.svelte';
  import AudioProcessingControls from '$lib/components/media/AudioProcessingControls.svelte';
  import ScreenShareQualityPopover from '$lib/components/media/ScreenShareQualityPopover.svelte';
  import SoundboardPopover from '$lib/components/media/SoundboardPopover.svelte';
  import ConnectionStatsPopover from '$lib/components/media/ConnectionStatsPopover.svelte';
  import {
    loadScreenShareQuality,
    SCREEN_SHARE_QUALITY_EVENT,
    type ScreenShareQuality,
  } from '$lib/utils/screenShareQuality';

  type MenuKind = 'mic' | 'output' | 'camera' | 'noise' | 'screen' | 'soundboard' | 'stats' | null;

  const auth = $derived($authStore);
  const ui = $derived($uiStore);
  const media = $derived($mediaStore);
  const mediaStats = $derived($mediaStatsStore);
  const spaces = $derived($spaceStore);
  const friendsState = $derived($friendsStore);

  let openMenu = $state<MenuKind>(null);
  let screenQuality = $state<ScreenShareQuality>(loadScreenShareQuality());
  let micAnchor = $state<HTMLButtonElement | null>(null);
  let outputAnchor = $state<HTMLButtonElement | null>(null);
  let cameraAnchor = $state<HTMLButtonElement | null>(null);
  let screenAnchor = $state<HTMLButtonElement | null>(null);
  let statsAnchor = $state<HTMLButtonElement | null>(null);
  let deviceIds = $state<{ input: string | null; output: string | null; video: string | null }>({
    input: null,
    output: null,
    video: null,
  });

  const noiseOn = $derived(media.activeNoiseSuppression !== 'off');
  const isDirectCall = $derived(media.callMode === 'direct_call');

  const directPeer = $derived.by(() => {
    const dm = media.channelId ? spaces.dmChannels.find((d) => d.id === media.channelId) : undefined;
    const peerId = media.directCallPeerId ?? dm?.peerId ?? null;
    const friend = peerId ? friendsState.friends.find((f) => f.userId === peerId) : undefined;
    const selfId = auth.identity?.id ?? null;
    const remoteParticipant = media.participants.find((p) => (p.userId ?? p.id) !== selfId);
    const dmName = dm?.name && !(dm.name.length === 36 && dm.name.includes('-')) ? dm.name : '';
    return {
      name: friend?.displayName || friend?.username || dmName || remoteParticipant?.name || '1:1 Arama',
      avatarHash: friend?.avatarHash ?? dm?.avatarHash ?? remoteParticipant?.avatarHash ?? null,
    };
  });

  const callSubtitle = $derived.by(() => {
    if (!media.channelId) return isDirectCall ? '1:1 Arama' : 'Ses Kanalı';
    if (isDirectCall) return directPeer.name;
    const dm = spaces.dmChannels.find(d => d.id === media.channelId);
    if (dm) {
      return dm.name && !(dm.name.length === 36 && dm.name.includes('-')) ? dm.name : 'Direkt Arama';
    }
    for (const [spaceId, channels] of Object.entries(spaces.channelsBySpace)) {
      const ch = channels.find(c => c.id === media.channelId);
      if (ch) {
        const chName = ch.name && !(ch.name.length === 36 && ch.name.includes('-')) ? ch.name : 'Ses Kanalı';
        const sp = spaces.spaces.find(s => s.id === spaceId);
        return sp?.name ? `${chName} / ${sp.name}` : chName;
      }
    }
    return 'Ses Kanalı';
  });

  const pingLabel = $derived(
    media.connectionState === 'reconnecting'
      ? 'yeniden bağlanıyor…'
      : media.connectionState === 'connecting'
        ? 'bağlanıyor…'
        : mediaStats.latencyMs !== null
          ? `${mediaStats.latencyMs} ms`
          : 'ölçülüyor…'
  );

  const signalTier = $derived<'good' | 'fair' | 'poor'>(
    media.connectionState !== 'connected' ||
      media.connectionQuality === 'poor' ||
      media.connectionQuality === 'lost' ||
      (mediaStats.latencyMs !== null && mediaStats.latencyMs >= 250)
      ? 'poor'
      : (mediaStats.latencyMs !== null && mediaStats.latencyMs >= 100) ||
          (media.connectionQuality === 'good' && mediaStats.latencyMs !== null && mediaStats.latencyMs >= 85)
        ? 'fair'
        : 'good'
  );

  const signalColor = $derived(
    signalTier === 'poor' ? '#f23f42' : signalTier === 'fair' ? '#eab308' : '#23a55a'
  );

  const signalBg = $derived(
    signalTier === 'poor'
      ? 'rgba(242, 63, 66, 0.16)'
      : signalTier === 'fair'
        ? 'rgba(234, 179, 8, 0.16)'
        : 'rgba(35, 165, 90, 0.14)'
  );

  const signalBars = $derived(signalTier === 'poor' ? 1 : signalTier === 'fair' ? 2 : 3);

  onMount(() => {
    void loadDevices();
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') openMenu = null;
    };
    const onPointerDown = (e: MouseEvent) => {
      if (!openMenu) return;
      const target = e.target as Element | null;
      if (!target) return;
      if (target.closest('[data-popover-root]')) return;
      if (target.closest('.split-anchor') || target.closest('.sound-anchor') || target.closest('.veil-dock-signal-btn')) return;
      openMenu = null;
    };
    const onSettingsUpdated = () => { void loadDevices(); };
    const onScreenQualityChanged = () => { screenQuality = loadScreenShareQuality(); };
    window.addEventListener('keydown', onKey);
    window.addEventListener('veilanon:settings-updated', onSettingsUpdated);
    window.addEventListener(SCREEN_SHARE_QUALITY_EVENT, onScreenQualityChanged);
    document.addEventListener('mousedown', onPointerDown, true);
    return () => {
      window.removeEventListener('keydown', onKey);
      window.removeEventListener('veilanon:settings-updated', onSettingsUpdated);
      window.removeEventListener(SCREEN_SHARE_QUALITY_EVENT, onScreenQualityChanged);
      document.removeEventListener('mousedown', onPointerDown, true);
    };
  });

  async function loadDevices() {
    try {
      const s = await settingsApi.get();
      deviceIds = {
        input: s.inputDeviceId ?? null,
        output: s.outputDeviceId ?? null,
        video: s.videoDeviceId ?? null,
      };
    } catch { /* defaults */ }
  }

  async function pickDevice(kind: 'audioinput' | 'audiooutput' | 'videoinput', deviceId: string) {
    const normalizedId = deviceId && deviceId !== 'default' ? deviceId : null;
    deviceIds = {
      input: kind === 'audioinput' ? normalizedId : deviceIds.input,
      output: kind === 'audiooutput' ? normalizedId : deviceIds.output,
      video: kind === 'videoinput' ? normalizedId : deviceIds.video,
    };
    try {
      const s = await settingsApi.get();
      const patch =
        kind === 'audioinput'
          ? { inputDeviceId: normalizedId }
          : kind === 'audiooutput'
            ? { outputDeviceId: normalizedId }
            : { videoDeviceId: normalizedId };
      await settingsApi.update({ ...s, ...patch });
      window.dispatchEvent(new CustomEvent('veilanon:settings-updated'));
    } catch { /* persistence is best effort */ }
    try {
      await mediaStore.switchActiveDevice(kind, normalizedId);
    } catch { /* live switch is best effort */ }
  }

  function toggleMenu(menu: Exclude<MenuKind, null>) {
    openMenu = openMenu === menu ? null : menu;
  }

  function navigateToCallChannel() {
    if (!media.channelId) return;
    if (isDirectCall) {
      uiStore.navigateDm(media.channelId);
      return;
    }
    const dm = spaces.dmChannels.find(d => d.id === media.channelId);
    if (dm) {
      uiStore.navigateDm(dm.id);
      return;
    }
    for (const spaceId in spaces.channelsBySpace) {
      const ch = spaces.channelsBySpace[spaceId].find(c => c.id === media.channelId);
      if (ch) {
        uiStore.navigate(spaceId, ch.id);
        return;
      }
    }
  }

  async function updateScreenQuality(next: ScreenShareQuality) {
    screenQuality = next;
    await mediaStore.applyScreenShareQuality(next);
  }

  async function toggleScreenShare() {
    try {
      if (media.isScreenSharing) await mediaStore.stopScreenShare();
      else uiStore.openModal('screen-share-picker');
    } catch { /* media store already surfaces the failure */ }
  }

  function disconnectCall() {
    if (isDirectCall || media.directCallPeerId || mediaStore.getCallPeerId() || callStore.hasActiveDirectCall()) {
      callStore.end();
    } else {
      void mediaStore.leaveVoice();
    }
  }
</script>

<div class="veil-bottom-bar" role="region" aria-label="Kullanıcı ve ses paneli">
  <div class="veil-dock-unified">
    {#if media.isInCall && media.channelId}
      <div class="veil-dock-voice">
        <div class="veil-dock-top">
          <div class="veil-dock-conn-wrap">
            <button
              bind:this={statsAnchor}
              type="button"
              class="veil-dock-signal-badge veil-dock-signal-btn"
              style="color: {signalColor}; background: {signalBg};"
              title="{pingLabel} • {media.isE2ee ? 'E2EE Aktif' : 'E2EE Kapalı'} (detaylar için tıkla)"
              aria-label="Bağlantı ve yayın istatistikleri ({pingLabel})"
              aria-expanded={openMenu === 'stats'}
              onclick={() => toggleMenu('stats')}
            >
              <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" aria-hidden="true">
                <line x1="6" y1="18" x2="6" y2="14" opacity={signalBars >= 1 ? 1 : 0.25} />
                <line x1="12" y1="18" x2="12" y2="9" opacity={signalBars >= 2 ? 1 : 0.25} />
                <line x1="18" y1="18" x2="18" y2="5" opacity={signalBars >= 3 ? 1 : 0.25} />
              </svg>
            </button>
            <ConnectionStatsPopover
              open={openMenu === 'stats'}
              anchor={statsAnchor}
              onClose={() => (openMenu = null)}
            />

            <button
              type="button"
              class="veil-dock-conn"
              onclick={navigateToCallChannel}
              title="{pingLabel} • {media.isE2ee ? 'E2EE Aktif' : 'E2EE Kapalı'}"
            >
              {#if isDirectCall}
                <span class="veil-dock-peer-avatar" aria-hidden="true">
                  <Avatar name={directPeer.name} hash={directPeer.avatarHash} size="sm" />
                </span>
              {/if}
              <span class="veil-dock-conn-text">
                <span class="veil-dock-conn-title" style="color: {signalColor};">
                  {media.connectionState === 'connecting'
                    ? 'Bağlanıyor…'
                    : media.connectionState === 'reconnecting'
                      ? 'Yeniden Bağlanıyor…'
                      : isDirectCall
                        ? media.directCallPhase === 'ringing'
                          ? 'Aranıyor…'
                          : '1:1 Arama'
                        : 'Ses Bağlantısı Kuruldu'}
                </span>
                <span class="veil-dock-conn-sub">
                  <span class="veil-dock-conn-sub-name">{callSubtitle}</span>
                  {#if media.connectionState === 'connected' && mediaStats.latencyMs !== null}
                    <span class="veil-dock-ping-inline">· {mediaStats.latencyMs} ms</span>
                  {/if}
                </span>
              </span>
            </button>
          </div>

          <div class="veil-dock-top-actions">
            <div class="split-anchor">
              <button
                type="button"
                class="veil-dock-top-btn"
                class:active-soft={noiseOn}
                title={noiseOn ? 'Gürültü Azaltma: Açık' : 'Gürültü Azaltma: Kapalı'}
                aria-label={noiseOn ? 'Gürültü Azaltma: Açık' : 'Gürültü Azaltma: Kapalı'}
                aria-expanded={openMenu === 'noise'}
                onclick={() => toggleMenu('noise')}
              >
                <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" aria-hidden="true">
                  <line x1="4" y1="10" x2="4" y2="14" />
                  <line x1="8" y1="6" x2="8" y2="18" />
                  <line x1="12" y1="4" x2="12" y2="20" />
                  <line x1="16" y1="7" x2="16" y2="17" />
                  <line x1="20" y1="10" x2="20" y2="14" />
                  {#if !noiseOn}
                    <line x1="3" y1="21" x2="21" y2="3" stroke="#f23f42" stroke-width="2.2" />
                  {/if}
                </svg>
              </button>
              <AudioProcessingControls open={openMenu === 'noise'} />
            </div>

            <button
              type="button"
              class="veil-dock-top-btn danger"
              title={isDirectCall ? 'Aramayı Sonlandır' : 'Bağlantıyı Kes'}
              aria-label={isDirectCall ? 'Aramayı sonlandır' : 'Ses kanalından ayrıl'}
              onclick={disconnectCall}
            >
              <Icon name="phone-off" size={16} />
            </button>
          </div>
        </div>

        <div class="veil-dock-actions">
          <div class="split-anchor">
            <button
              type="button"
              class="veil-dock-action"
              class:on={media.isCameraOn}
              disabled={media.isCameraBusy}
              aria-busy={media.isCameraBusy}
              title={media.isCameraOn ? 'Kamerayı kapat (cihaz için sağ tık)' : 'Kamerayı aç (cihaz için sağ tık)'}
              aria-label="Kamera"
              aria-pressed={media.isCameraOn}
              onclick={() => mediaStore.toggleCamera()}
              oncontextmenu={(e) => { e.preventDefault(); toggleMenu('camera'); }}
              bind:this={cameraAnchor}
            >
              <Icon name={media.isCameraOn ? 'video' : 'video-off'} size={16} />
            </button>
            <DevicePopover
              open={openMenu === 'camera'}
              kind="videoinput"
              currentDeviceId={deviceIds.video}
              anchor={cameraAnchor}
              onselect={(id) => void pickDevice('videoinput', id)}
              onclose={() => (openMenu = null)}
            />
          </div>

          <div class="split-anchor">
            <button
              type="button"
              class="veil-dock-action"
              class:on={media.isScreenSharing}
              title={media.isScreenSharing ? 'Yayını durdur (kalite için sağ tık)' : 'Ekran paylaş (kalite için sağ tık)'}
              aria-label="Ekran paylaşımı"
              aria-pressed={media.isScreenSharing}
              onclick={toggleScreenShare}
              oncontextmenu={(e) => { e.preventDefault(); toggleMenu('screen'); }}
              bind:this={screenAnchor}
            >
              <Icon name="monitor" size={16} />
            </button>
            <ScreenShareQualityPopover
              open={openMenu === 'screen'}
              quality={screenQuality}
              anchor={screenAnchor}
              sourceKind={media.selectedNativeSource?.kind ?? null}
              sourceResolutionHint={media.selectedNativeSource && media.selectedNativeSource.width > 0 && media.selectedNativeSource.height > 0 ? `${media.selectedNativeSource.width}×${media.selectedNativeSource.height}` : null}
              onchange={(q) => void updateScreenQuality(q)}
            />
          </div>

          <button
            type="button"
            class="veil-dock-action"
            class:on={ui.watchTogetherOpen}
            title="Birlikte İzle"
            aria-label="Birlikte İzle"
            aria-pressed={ui.watchTogetherOpen}
            onclick={() => {
              if (ui.activeChannelId !== media.channelId && ui.activeDmId !== media.channelId) {
                navigateToCallChannel();
              }
              uiStore.toggleWatchTogether();
            }}
          >
            <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
              <path d="M20.2 6 3 11l-.9-2.4c-.3-1.1.3-2.2 1.3-2.5l13.5-4c1.1-.3 2.2.3 2.5 1.3Z" />
              <path d="m6.2 5.3 3.1 3.9" />
              <path d="m12.4 3.4 3.1 4" />
              <path d="M3 11h18v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2Z" />
            </svg>
          </button>

          <div class="split-anchor sound-anchor">
            <button
              type="button"
              class="veil-dock-action"
              data-soundboard-trigger
              class:on={openMenu === 'soundboard'}
              title="Ses tahtası"
              aria-label="Ses tahtası"
              aria-expanded={openMenu === 'soundboard'}
              onclick={() => toggleMenu('soundboard')}
            >
              <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                <path d="M9 18V5l12-2v13" />
                <circle cx="6" cy="18" r="3" />
                <circle cx="18" cy="16" r="3" />
              </svg>
            </button>
            <SoundboardPopover
              open={openMenu === 'soundboard'}
              align="start"
              onclose={() => (openMenu = null)}
            />
          </div>
        </div>
      </div>
      <div class="veil-dock-line" aria-hidden="true"></div>
    {/if}

    <div class="veil-dock-user">
      <UserStatusMenu
        class="veil-dock-profile"
        name={auth.identity?.displayName ?? 'Velavox'}
        username={auth.identity?.username ?? ''}
        avatarHash={auth.identity?.avatarHash ?? null}
        presence={ui.presence}
        statusText={media.isInCall ? 'Sesli aramada' : undefined}
        inVoice={media.isInCall}
        placement="up"
        showLabel
        actions={[
          {
            icon: 'user',
            label: 'Profili Gör',
            onClick: () => uiStore.openModal('user-profile', {
              userId: auth.identity?.id ?? '',
              username: auth.identity?.username ?? '',
              displayName: auth.identity?.displayName ?? '',
              avatarHash: auth.identity?.avatarHash ?? null,
              onlineStatus: ui.presence,
            }),
          },
          {
            icon: 'settings',
            label: 'Ayarlar',
            onClick: () => uiStore.openModal('settings'),
          },
          {
            icon: 'logout',
            label: 'Oturumu Kapat',
            danger: true,
            onClick: async () => {
              const ok = await uiStore.confirm(
                'Bu cihazda oturumu kapatmak istediğine emin misin? Mesajların cihazında şifreli kalır.',
                { title: 'Oturumu Kapat', confirmLabel: 'Kapat', danger: true }
              );
              if (ok) {
                try { await authStore.signOut(); } catch { /* store handles state */ }
              }
            },
          },
        ]}
      />

      <div class="veil-dock-controls">
        <div class="split-anchor dock-btn-group">
          <button
            type="button"
            class="veil-dock-icon-btn"
            class:muted={media.isMuted}
            title={!media.canSpeak ? 'Bu kanalda konuşma iznin yok' : media.isServerMuted ? 'Sunucu yöneticisi tarafından susturuldun' : media.isMuted ? 'Mikrofonu aç' : 'Mikrofonu kapat'}
            aria-label={!media.canSpeak ? 'Konuşma izni kapalı' : media.isMuted ? 'Mikrofonu aç' : 'Mikrofonu kapat'}
            aria-pressed={!media.isMuted}
            onclick={() => mediaStore.toggleMute()}
          >
            <Icon name={media.isMuted ? 'mic-off' : 'mic'} size={17} />
          </button>
          <button
            type="button"
            class="veil-dock-chevron-btn"
            class:active={openMenu === 'mic'}
            bind:this={micAnchor}
            title="Mikrofon cihazı seç"
            aria-label="Mikrofon cihazı seç"
            onclick={(e) => { e.stopPropagation(); toggleMenu('mic'); }}
          >
            <Icon name={openMenu === 'mic' ? 'chevron-down' : 'chevron-up'} size={11} />
          </button>
          <DevicePopover
            open={openMenu === 'mic'}
            kind="audioinput"
            currentDeviceId={deviceIds.input}
            anchor={micAnchor}
            onselect={(id) => void pickDevice('audioinput', id)}
            onclose={() => (openMenu = null)}
          />
        </div>

        <div class="split-anchor dock-btn-group">
          <button
            type="button"
            class="veil-dock-icon-btn"
            class:muted={media.isDeafened}
            title={media.isDeafened ? 'Kulaklığı aç' : 'Kulaklığı kapat'}
            aria-label={media.isDeafened ? 'Kulaklığı aç' : 'Kulaklığı kapat'}
            aria-pressed={!media.isDeafened}
            onclick={() => mediaStore.toggleDeafen()}
          >
            <svg width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
              <path d="M3 18v-6a9 9 0 0 1 18 0v6" />
              <path d="M21 19a2 2 0 0 1-2 2h-1a2 2 0 0 1-2-2v-3a2 2 0 0 1 2-2h3zM3 19a2 2 0 0 0 2 2h1a2 2 0 0 0 2-2v-3a2 2 0 0 0-2-2H3z" />
              {#if media.isDeafened}
                <line x1="2" y1="22" x2="22" y2="2" stroke="currentColor" stroke-width="2.3" />
              {/if}
            </svg>
          </button>
          <button
            type="button"
            class="veil-dock-chevron-btn"
            class:active={openMenu === 'output'}
            bind:this={outputAnchor}
            title="Çıkış cihazı seç"
            aria-label="Çıkış cihazı seç"
            onclick={(e) => { e.stopPropagation(); toggleMenu('output'); }}
          >
            <Icon name={openMenu === 'output' ? 'chevron-down' : 'chevron-up'} size={11} />
          </button>
          <DevicePopover
            open={openMenu === 'output'}
            kind="audiooutput"
            currentDeviceId={deviceIds.output}
            anchor={outputAnchor}
            onselect={(id) => void pickDevice('audiooutput', id)}
            onclose={() => (openMenu = null)}
          />
        </div>

        <button
          type="button"
          class="veil-dock-icon-btn"
          title="Kullanıcı Ayarları"
          aria-label="Ayarlar"
          onclick={() => uiStore.openModal('settings')}
        >
          <Icon name="settings" size={17} />
        </button>
      </div>
    </div>
  </div>
</div>

<style>
  .veil-bottom-bar {
    grid-area: bottom-user;
    position: relative;
    z-index: var(--z-dock);
    display: flex;
    flex-direction: column;
    background: var(--veil-sidebar-bg);
    width: 100%;
    min-width: 0;
    box-sizing: border-box;
    padding: 6px 8px 8px;
  }

  .veil-dock-unified {
    width: 100%;
    max-width: 100%;
    box-sizing: border-box;
    background: var(--veil-bg-surface);
    border: 1px solid var(--veil-border-subtle);
    border-radius: 10px;
    overflow: visible;
    box-shadow: 0 4px 16px rgba(0, 0, 0, 0.24);
  }

  .veil-dock-voice {
    display: flex;
    flex-direction: column;
  }

  .veil-dock-top {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 4px;
    padding: 8px 8px 6px;
  }

  .veil-dock-peer-avatar {
    display: inline-flex;
    align-items: center;
    flex-shrink: 0;
    transform: scale(0.75);
    transform-origin: center left;
    margin-right: -4px;
  }

  .veil-dock-conn-wrap {
    flex: 1;
    min-width: 0;
    display: flex;
    align-items: center;
    gap: 6px;
  }

  .veil-dock-conn {
    flex: 1;
    min-width: 0;
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 2px 4px;
    border: none;
    border-radius: 6px;
    background: transparent;
    color: inherit;
    text-align: left;
    cursor: pointer;
    transition: background 120ms ease;
  }
  .veil-dock-conn:hover {
    background: rgba(255, 255, 255, 0.05);
  }

  .veil-dock-signal-badge {
    width: 30px;
    height: 30px;
    border: none;
    border-radius: 8px;
    background: rgba(35, 165, 90, 0.14);
    display: inline-flex;
    align-items: center;
    justify-content: center;
    flex-shrink: 0;
    cursor: pointer;
    transition: filter 120ms ease, background 150ms ease, color 150ms ease;
  }
  .veil-dock-signal-btn:hover {
    filter: brightness(1.16);
  }

  .veil-dock-conn-text {
    display: flex;
    flex-direction: column;
    min-width: 0;
  }

  .veil-dock-conn-title {
    font-size: 12.5px;
    font-weight: 600;
    line-height: 1.2;
    color: #23a55a;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .veil-dock-conn-sub {
    display: flex;
    align-items: center;
    gap: 4px;
    font-size: 11px;
    line-height: 1.25;
    color: var(--veil-text-muted);
    min-width: 0;
  }

  .veil-dock-conn-sub-name {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .veil-dock-ping-inline {
    flex-shrink: 0;
    font-variant-numeric: tabular-nums;
    opacity: 0.85;
  }

  .veil-dock-top-actions {
    display: flex;
    align-items: center;
    gap: 2px;
    flex-shrink: 0;
  }

  .veil-dock-top-btn {
    width: 28px;
    height: 28px;
    border: none;
    border-radius: 6px;
    background: transparent;
    color: #b5bac1;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    cursor: pointer;
    transition: background 120ms ease, color 120ms ease;
  }
  .veil-dock-top-btn:hover {
    background: rgba(255, 255, 255, 0.08);
    color: #f2f3f5;
  }
  .veil-dock-top-btn.active-soft {
    color: #f2f3f5;
  }
  .veil-dock-top-btn.danger:hover {
    background: rgba(242, 63, 66, 0.15);
    color: #f23f42;
  }

  .veil-dock-actions {
    display: grid;
    grid-template-columns: repeat(4, 1fr);
    gap: 6px;
    padding: 0 8px 8px;
  }

  .veil-dock-action {
    width: 100%;
    height: 32px;
    border: none;
    border-radius: 6px;
    background: rgba(255, 255, 255, 0.07);
    color: #dbdee1;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    cursor: pointer;
    transition: background 120ms ease, color 120ms ease;
  }
  .veil-dock-action:hover {
    background: rgba(255, 255, 255, 0.13);
    color: #ffffff;
  }
  .veil-dock-action.on {
    background: rgba(35, 165, 90, 0.2);
    color: #23a55a;
  }
  .veil-dock-action:disabled {
    opacity: 0.55;
    cursor: wait;
  }

  .veil-dock-line {
    height: 1px;
    background: var(--veil-border-subtle);
  }

  .veil-dock-user {
    height: 52px;
    padding: 0 6px 0 8px;
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 4px;
    box-sizing: border-box;
  }

  :global(.veil-dock-profile) {
    flex: 1 1 0;
    min-width: 0;
  }

  .veil-dock-controls {
    display: flex;
    align-items: center;
    gap: 1px;
    flex-shrink: 0;
  }

  .split-anchor {
    position: relative;
    display: inline-flex;
    align-items: center;
  }

  .dock-btn-group {
    border-radius: 6px;
  }
  .dock-btn-group:hover {
    background: transparent;
  }

  .veil-dock-icon-btn {
    width: 28px;
    height: 30px;
    border: none;
    border-radius: 6px;
    background: transparent;
    color: #b5bac1;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    cursor: pointer;
    transition: background 120ms ease, color 120ms ease;
  }
  .veil-dock-icon-btn:hover {
    background: rgba(255, 255, 255, 0.08);
    color: #f2f3f5;
  }
  .veil-dock-icon-btn.muted {
    background: rgba(242, 63, 66, 0.14);
    color: #f23f42;
  }
  .veil-dock-icon-btn.muted:hover {
    background: rgba(242, 63, 66, 0.22);
    color: #ff6b6e;
  }

  .veil-dock-chevron-btn {
    width: 18px;
    height: 30px;
    border: none;
    border-radius: 0 6px 6px 0;
    background: transparent;
    color: #80848e;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    padding: 0;
    cursor: pointer;
    transition: background 120ms ease, color 120ms ease;
  }
  .veil-dock-chevron-btn:hover,
  .veil-dock-chevron-btn.active {
    background: rgba(255, 255, 255, 0.08);
    color: #f2f3f5;
  }
</style>

