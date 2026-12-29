<script lang="ts">
  import { onMount, onDestroy } from 'svelte';
  import { get } from 'svelte/store';
  import Toggle from '../ui/Toggle.svelte';
  import VeilSelect from '../ui/VeilSelect.svelte';
  import Icon from '../ui/Icon.svelte';
  import { settingsApi, voiceApi, type AppSettings, type NoiseSuppressionMode } from '$lib/api/tauri';
  import { toastStore } from '$lib/stores/notifications';
  import { uiStore } from '$lib/stores/ui';
  import { spaceStore } from '$lib/stores/spaces';
  import { soundboardState, setIncomingGain } from '$lib/stores/soundboard';
  import { mediaStore } from '$lib/stores/media';
  import {
    settingsPrefs,
    type AvSubsystem,
    type InputProfile,
  } from '$lib/stores/settingsPrefs';
  import {
    DEFAULT_SCREEN_SHARE_QUALITY,
    effectiveContentHint,
    loadScreenShareQuality,
    saveScreenShareQuality,
    type ScreenShareCodecPref,
    type ScreenShareFps,
    type ScreenShareResolution,
  } from '$lib/utils/screenShareQuality';
  import {
    getSoundEnabled,
    getSoundVolume,
    playSound,
    setSoundEnabled,
    setSoundSink,
    setSoundVolume,
    unlockAudio,
    type SoundEvent,
  } from '$lib/utils/soundEngine';
  import {
    NOISE_SUPPRESSION_MODE_OPTIONS,
    createMicTestPipeline,
    isAiNoiseSuppressionMode,
    preloadNoiseSuppressionAssets,
    resolveNoiseSuppressionMode,
    type MicTestPipeline,
    type NoiseSuppressionTelemetry,
  } from '$lib/audio';

  let settings = $state<AppSettings | null>(null);
  let loading = $state(true);
  let loadingDevices = $state(true);

  let audioDevices = $state<MediaDeviceInfo[]>([]);
  let outputDevices = $state<MediaDeviceInfo[]>([]);
  let videoDevices = $state<MediaDeviceInfo[]>([]);

  let testing = $state(false);
  let testResult = $state<'idle' | 'ok' | 'fail'>('idle');
  let micLevel = $state(0);
  let testLoopback = $state(false);
  let testBypass = $state(false);
  let testTelemetry = $state<NoiseSuppressionTelemetry | null>(null);
  let testActiveEngine = $state<string>('');
  let micTestPipeline: MicTestPipeline | null = null;
  let testRaf: number | null = null;

  let sfxEnabled = $state(true);
  let sfxVolume = $state(30);

  const SFX_TEST_CUES: Array<{ event: SoundEvent; label: string; title: string }> = [
    { event: 'join', label: 'Katıl', title: 'Ses kanalına katılma efekti' },
    { event: 'leave', label: 'Ayrıl', title: 'Ses kanalından ayrılma efekti' },
    { event: 'userMoved', label: 'Taşın', title: 'Kanal değiştirme efekti' },
    { event: 'mute', label: 'Sustur', title: 'Mikrofon kapatma efekti' },
    { event: 'unmute', label: 'Aç', title: 'Mikrofon açma efekti' },
    { event: 'deafen', label: 'Sağırlaş', title: 'Sağırlaştırma açma efekti' },
    { event: 'undeafen', label: 'Duy', title: 'Sağırlaştırma kapatma efekti' },
    { event: 'streamStart', label: 'Yayın Başla', title: 'Ekran paylaşımı başlatma efekti' },
    { event: 'streamStop', label: 'Yayın Durdur', title: 'Ekran paylaşımı durdurma efekti' },
    { event: 'message', label: 'Mesaj', title: 'Yeni mesaj efekti' },
  ];

  const INPUT_PROFILES: Array<{ id: InputProfile; label: string; desc: string }> = [
    {
      id: 'voice_isolation',
      label: 'Ses İzolasyonu',
      desc: 'RNNoise AI gürültü bastırma, yankı iptali (AEC) ve otomatik kazanç (AGC) aktif.',
    },
    {
      id: 'studio',
      label: 'Stüdyo',
      desc: 'Müzik ve stüdyo mikrofonları için tüm ses filtrelerini devre dışı bırakır.',
    },
    {
      id: 'custom',
      label: 'Özel',
      desc: 'Gürültü bastırma, AEC ve AGC tercihlerini tek tek kendin belirle.',
    },
  ];

  const spaceOptions = $derived([
    { value: 'all', label: 'Tüm Sunucular' },
    ...$spaceStore.spaces.map((s) => ({ value: s.id, label: s.name })),
  ]);

  const entranceSoundOptions = $derived([
    { value: 'none', label: 'Yok' },
    { value: 'airhorn', label: 'Havalı Korna (Varsayılan)' },
    { value: 'ding', label: 'Zil Sesi' },
    { value: 'drumroll', label: 'Trampet' },
    { value: 'applause', label: 'Alkış' },
    ...$soundboardState.custom.map((c) => ({ value: c.id, label: c.name })),
  ]);

  const incomingSbPct = $derived(Math.round($soundboardState.incomingGain * 100));

  const currentNsMode = $derived<NoiseSuppressionMode>(resolveNoiseSuppressionMode(settings));
  const currentNsOption = $derived(
    NOISE_SUPPRESSION_MODE_OPTIONS.find((o) => o.value === currentNsMode) ??
      NOISE_SUPPRESSION_MODE_OPTIONS[0]
  );
  const isAiNsActive = $derived(isAiNoiseSuppressionMode(currentNsMode));

  function deviceOptions(devices: MediaDeviceInfo[], kind: string) {
    return [
      { value: '', label: 'Varsayılan' },
      ...devices.map((d, i) => ({
        value: d.deviceId,
        label: (d.label && d.label.trim()) ? d.label : `${kind} ${i + 1}`,
      })),
    ];
  }

  async function loadSettings() {
    try {
      settings = await settingsApi.get();
      setSoundSink(settings.outputDeviceId ?? null);
      preloadNoiseSuppressionAssets(resolveNoiseSuppressionMode(settings));
    } catch {
      toastStore.error('Ses & görüntü ayarları yüklenemedi.');
    } finally {
      loading = false;
    }
  }

  async function loadDevices() {
    try {
      const devices = await navigator.mediaDevices.enumerateDevices();
      audioDevices = devices.filter((d) => d.kind === 'audioinput');
      outputDevices = devices.filter((d) => d.kind === 'audiooutput');
      videoDevices = devices.filter((d) => d.kind === 'videoinput');
    } catch {
      toastStore.info('Cihaz listesi alınamadı.');
    } finally {
      loadingDevices = false;
    }
  }

  onMount(() => {
    sfxEnabled = getSoundEnabled();
    sfxVolume = Math.round(getSoundVolume() * 100);
    void loadSettings();
    void loadDevices();
    const onSettingsUpdated = () => { void loadSettings(); };
    window.addEventListener('veilanon:settings-updated', onSettingsUpdated);
    return () => window.removeEventListener('veilanon:settings-updated', onSettingsUpdated);
  });

  async function save(patch: Partial<AppSettings>) {
    if (!settings) return false;
    const next = { ...settings, ...patch };
    try {
      settings = await settingsApi.update(next);
      return true;
    } catch {
      settings = next;
      toastStore.error('Ayarlar kaydedilemedi.');
      return false;
    }
  }

  async function applyInputProfile(profile: InputProfile) {
    settingsPrefs.update({ inputProfile: profile });
    if (profile === 'voice_isolation') {
      const ok = await save({
        noiseSuppressionMode: 'rnnoise',
        noiseSuppression: true,
        echoCancellation: true,
        autoGainControl: true,
      });
      if (ok) {
        preloadNoiseSuppressionAssets('rnnoise');
        void mediaStore.applyAudioProcessingSettings();
        if (testing) await restartMicTest();
        toastStore.success('Giriş profili: Ses İzolasyonu');
      }
    } else if (profile === 'studio') {
      const ok = await save({
        noiseSuppressionMode: 'off',
        noiseSuppression: false,
        echoCancellation: false,
        autoGainControl: false,
      });
      if (ok) {
        void mediaStore.applyAudioProcessingSettings();
        if (testing) await restartMicTest();
        toastStore.success('Giriş profili: Stüdyo (Ham Ses)');
      }
    } else {
      toastStore.info('Özel profil seçildi.');
    }
  }

  async function setAudio(deviceId: string) {
    const nextId = deviceId && deviceId !== 'default' ? deviceId : null;
    const ok = await save({ inputDeviceId: nextId });
    if (ok) {
      let switched = true;
      try {
        await voiceApi.setAudioDevice({ deviceId: nextId, deviceType: 'input' });
        switched = await mediaStore.switchActiveDevice('audioinput', nextId);
      } catch {
        // Best-effort.
      }
      if (testing) {
        await restartMicTest();
      }
      if (!get(mediaStore).isInCall || switched !== false) {
        toastStore.success('Mikrofon seçildi.');
      }
    }
  }

  async function setOutput(deviceId: string) {
    const nextId = deviceId || null;
    const ok = await save({ outputDeviceId: nextId });
    if (ok) {
      // Sound effects follow the chosen output device.
      setSoundSink(nextId);
      try {
        await voiceApi.setAudioDevice({ deviceId: nextId, deviceType: 'output' });
        if (nextId) void mediaStore.switchActiveDevice('audiooutput', nextId);
      } catch {
        // Best-effort.
      }
      toastStore.success('Hoparlör seçildi.');
    }
  }

  async function setVideo(deviceId: string) {
    const nextId = deviceId && deviceId !== 'default' ? deviceId : null;
    const ok = await save({ videoDeviceId: nextId });
    if (ok) {
      try {
        await voiceApi.setVideoDevice({ deviceId: nextId });
        void mediaStore.switchActiveDevice('videoinput', nextId);
      } catch {
        // Best-effort.
      }
      if (testingVideo) {
        await restartVideoTest();
      }
      toastStore.success('Kamera seçildi.');
    }
  }

  function applySfxEnabled(value: boolean) {
    sfxEnabled = value;
    setSoundEnabled(value);
  }

  /** Test buttons: unlock the AudioContext inside the click gesture, then play. */
  async function playTestCue(event: SoundEvent) {
    await unlockAudio();
    playSound(event);
  }

  function applySfxVolume(percent: number) {
    const clamped = Math.min(100, Math.max(0, Math.round(percent)));
    sfxVolume = clamped;
    setSoundVolume(clamped / 100);
  }

  async function setNoiseSuppressionMode(value: string) {
    const mode = value as NoiseSuppressionMode;
    const prevMode = currentNsMode;
    const ok = await save({
      noiseSuppressionMode: mode,
      noiseSuppression: mode !== 'off',
    });
    if (!ok) return;

    settingsPrefs.update({ inputProfile: 'custom' });
    preloadNoiseSuppressionAssets(mode);
    void mediaStore.applyAudioProcessingSettings();

    if (testing && micTestPipeline) {
      if (isAiNoiseSuppressionMode(prevMode) && isAiNoiseSuppressionMode(mode)) {
        try {
          await micTestPipeline.switchAiEngine(mode);
          testActiveEngine = micTestPipeline.status.activeEngine;
          testBypass = false;
        } catch {
          await restartMicTest();
        }
      } else {
        await restartMicTest();
      }
    }

    const label = NOISE_SUPPRESSION_MODE_OPTIONS.find((o) => o.value === mode)?.badge ?? mode;
    toastStore.success(`Gürültü bastırma: ${label}`);
  }

  async function setEchoCancellation(enabled: boolean) {
    settingsPrefs.update({ inputProfile: 'custom' });
    const ok = await save({ echoCancellation: enabled });
    if (!ok) return;
    void mediaStore.applyAudioProcessingSettings();
    if (testing) {
      await restartMicTest();
    }
  }

  async function setAutoGainControl(enabled: boolean) {
    settingsPrefs.update({ inputProfile: 'custom' });
    const ok = await save({ autoGainControl: enabled });
    if (!ok) return;
    void mediaStore.applyAudioProcessingSettings();
    if (testing && micTestPipeline) {
      if (isAiNsActive) {
        micTestPipeline.setAgcEnabled(enabled);
      } else {
        await restartMicTest();
      }
    }
  }

  async function restartMicTest() {
    await stopMicTest(true);
    await startMicTest();
  }

  function toggleTestLoopback() {
    testLoopback = !testLoopback;
    micTestPipeline?.setLoopback(testLoopback);
  }

  function toggleTestBypass() {
    testBypass = !testBypass;
    micTestPipeline?.setBypass(testBypass);
  }

  /** Testi başlat: aktif AI gürültü bastırma + Post-NS AGC hattı üzerinden canlı ölçüm. */
  async function startMicTest() {
    if (testing) return;
    testing = true;
    testResult = 'idle';
    micLevel = 0;
    testLoopback = false;
    testBypass = false;
    testTelemetry = null;
    testActiveEngine = currentNsMode;
    try {
      const pipeline = await createMicTestPipeline(settings ?? {}, {
        onTelemetry: (t) => {
          testTelemetry = t;
          testActiveEngine = t.engine;
        },
        onFallback: (_from, to) => {
          testActiveEngine = to;
          toastStore.info(
            to === 'rnnoise'
              ? 'DeepFilterNet3 yüklenemedi, hafif RNNoise AI motoruna geçildi.'
              : 'AI gürültü bastırma başlatılamadı, standart WebRTC moduna geçildi.'
          );
        },
      });
      if (!testing) {
        await pipeline.stop();
        return;
      }
      micTestPipeline = pipeline;
      testActiveEngine = pipeline.status.activeEngine;

      const analyser = pipeline.analyser;
      const data = new Uint8Array(analyser.frequencyBinCount);

      const loop = () => {
        if (!testing || !micTestPipeline) return;
        analyser.getByteTimeDomainData(data);
        let max = 0;
        for (let i = 0; i < data.length; i++) {
          const v = Math.abs(data[i] - 128);
          if (v > max) max = v;
        }
        // Eşik üstü ses geldiğinde "ok" işaretini göster.
        if (max / 128 > 0.04) testResult = 'ok';
        micLevel = Math.min(1, max / 128);
        testRaf = requestAnimationFrame(loop);
      };
      testRaf = requestAnimationFrame(loop);
    } catch {
      testResult = 'fail';
      testing = false;
      toastStore.error('Mikrofon açılamadı.');
    }
  }

  let videoTestStream: MediaStream | null = null;
  let videoPreviewEl = $state<HTMLVideoElement | null>(null);
  let testingVideo = $state(false);
  let startingVideoTest = $state(false);
  let videoTestGen = 0;
  let videoTestDestroyed = false;

  async function restartVideoTest() {
    stopVideoTest();
    await startVideoTest();
  }

  async function startVideoTest() {
    if (testingVideo || startingVideoTest || videoTestDestroyed) return;
    const gen = ++videoTestGen;
    startingVideoTest = true;
    const preferredId =
      settings?.videoDeviceId && settings.videoDeviceId !== 'default'
        ? settings.videoDeviceId
        : null;
    try {
      let stream: MediaStream;
      try {
        stream = await navigator.mediaDevices.getUserMedia(
          preferredId
            ? { video: { deviceId: { exact: preferredId } } }
            : { video: true },
        );
      } catch (err) {
        const name = (err as { name?: string } | null)?.name;
        if (!preferredId || (name !== 'OverconstrainedError' && name !== 'NotFoundError')) {
          throw err;
        }
        stream = await navigator.mediaDevices.getUserMedia({ video: true });
      }
      if (videoTestDestroyed || gen !== videoTestGen) {
        stream.getTracks().forEach((t) => t.stop());
        return;
      }
      videoTestStream?.getTracks().forEach((t) => t.stop());
      videoTestStream = stream;
      testingVideo = true;
      if (videoPreviewEl && videoTestStream) {
        videoPreviewEl.srcObject = videoTestStream;
        await videoPreviewEl.play().catch(() => {});
      }
    } catch (err) {
      if (videoTestDestroyed || gen !== videoTestGen) return;
      testingVideo = false;
      const name = (err as { name?: string } | null)?.name;
      if (name === 'NotReadableError') {
        if (get(mediaStore).isCameraOn) {
          toastStore.info('Kamera şu an aktif görüşmede kullanılıyor. Önizleme için önce görüşmedeki kamerayı kapatabilirsin.');
        } else {
          toastStore.error('Kamera başka bir uygulama tarafından kullanılıyor.');
        }
      } else {
        toastStore.error('Kamera açılamadı.');
      }
    } finally {
      if (gen === videoTestGen) {
        startingVideoTest = false;
      }
    }
  }

  $effect(() => {
    if (testingVideo && videoPreviewEl && videoTestStream) {
      videoPreviewEl.srcObject = videoTestStream;
      videoPreviewEl.play().catch(() => {});
    }
  });

  function stopVideoTest() {
    videoTestGen++;
    startingVideoTest = false;
    testingVideo = false;
    videoTestStream?.getTracks().forEach((t) => t.stop());
    videoTestStream = null;
    if (videoPreviewEl) {
      videoPreviewEl.srcObject = null;
    }
  }

  async function stopMicTest(silent = false) {
    const hadSignal = micLevel > 0.05;
    testing = false;
    testLoopback = false;
    testBypass = false;
    testTelemetry = null;
    if (testRaf !== null) cancelAnimationFrame(testRaf);
    testRaf = null;
    const pipeline = micTestPipeline;
    micTestPipeline = null;
    if (pipeline) {
      await pipeline.stop().catch(() => {});
    }
    if (!silent && hadSignal) toastStore.success('Ses testi başarılı.');
  }

  function qualityToKey(res: ScreenShareResolution, fps: ScreenShareFps): string {
    return `${res}${fps}`;
  }

  let defaultQualityKey = $state(
    (() => {
      const q = loadScreenShareQuality();
      return qualityToKey(q.resolution, q.fps);
    })()
  );
  let defaultScreenCodec = $state<ScreenShareCodecPref>(
    loadScreenShareQuality().codec ?? 'auto'
  );
  let defaultScreenSimulcast = $state<boolean>(
    loadScreenShareQuality().simulcast === true
  );

  function onDefaultScreenSimulcastChange(enabled: boolean) {
    defaultScreenSimulcast = enabled;
    const prev = loadScreenShareQuality();
    saveScreenShareQuality({ ...prev, simulcast: enabled });
    toastStore.success(
      enabled
        ? 'Ekran paylaşımında çoklu kalite katmanı (Simulcast) açıldı (yeni paylaşımda geçerli olur).'
        : 'Ekran paylaşımında tek akış modu etkinleştirildi.',
    );
  }

  function onDefaultScreenCodecChange(val: string) {
    const codec = (val === 'av1' || val === 'vp9' || val === 'h264' || val === 'vp8' ? val : 'auto') as ScreenShareCodecPref;
    defaultScreenCodec = codec;
    const prev = loadScreenShareQuality();
    const next = { ...prev, codec };
    saveScreenShareQuality(next);
    const label = codec === 'auto' ? 'Otomatik (AV1 → VP9 → H.264 → VP8)' : codec.toUpperCase();
    toastStore.success(`Ekran paylaşımı codec tercihi ${label} olarak kaydedildi (yeni paylaşımda geçerli olur).`);
  }

  function onDefaultQualityChange(val: string) {
    defaultQualityKey = val;
    const prev = loadScreenShareQuality();
    const map: Record<string, { resolution: ScreenShareResolution; fps: ScreenShareFps; label: string }> = {
      source60: { resolution: 'source', fps: 60, label: 'Kaynak 60 FPS' },
      source30: { resolution: 'source', fps: 30, label: 'Kaynak 30 FPS' },
      '1080p60': { resolution: '1080p', fps: 60, label: '1080p 60 FPS' },
      '1080p30': { resolution: '1080p', fps: 30, label: '1080p 30 FPS' },
      '720p60': { resolution: '720p', fps: 60, label: '720p 60 FPS' },
      '720p30': { resolution: '720p', fps: 30, label: '720p 30 FPS' },
      '720p15': { resolution: '720p', fps: 15, label: '720p 15 FPS' },
      '480p30': { resolution: '480p', fps: 30, label: '480p 30 FPS' },
      '480p15': { resolution: '480p', fps: 15, label: '480p 15 FPS' },
    };
    const picked = map[val] ?? { resolution: '1080p' as ScreenShareResolution, fps: 30 as ScreenShareFps, label: '1080p 30 FPS' };
    const next = {
      ...prev,
      resolution: picked.resolution,
      fps: picked.fps,
      contentHint: effectiveContentHint({ fps: picked.fps, contentHint: prev.contentHint }),
    };
    saveScreenShareQuality(next);
    void mediaStore.applyScreenShareQuality(next);
    toastStore.success(`Varsayılan yayın kalitesi ${picked.label} olarak ayarlandı.`);
  }

  async function resetAllAudioVideo() {
    const ok = await uiStore.confirm(
      'Tüm ses, mikrofon, kamera, yayın kalitesi ve ses paneli ayarları varsayılan değerlere döndürülsün mü?',
      {
        title: 'Ses ve Görüntü Ayarlarını Sıfırla',
        confirmLabel: 'Sıfırla',
        danger: true,
      }
    );
    if (!ok) return;

    await save({
      inputDeviceId: null,
      outputDeviceId: null,
      videoDeviceId: null,
      noiseSuppression: true,
      noiseSuppressionMode: 'rnnoise',
      echoCancellation: true,
      autoGainControl: true,
      pushToTalk: false,
      pushToTalkKey: 'V',
      mirrorCamera: true,
      soundCalls: true,
    });
    setSoundEnabled(true);
    setSoundVolume(0.3);
    setSoundSink(null);
    sfxEnabled = true;
    sfxVolume = 30;
    setIncomingGain(0.8);
    void mediaStore.setCameraQuality('auto');
    const defaultQuality = { ...DEFAULT_SCREEN_SHARE_QUALITY };
    saveScreenShareQuality(defaultQuality);
    void mediaStore.applyScreenShareQuality(defaultQuality);
    defaultQualityKey = qualityToKey(defaultQuality.resolution, defaultQuality.fps);
    defaultScreenCodec = defaultQuality.codec ?? 'auto';
    defaultScreenSimulcast = defaultQuality.simulcast === true;
    mediaStore.setViewerVideoQuality('auto');
    settingsPrefs.resetAudioVideoPrefs();
    void mediaStore.applyAudioProcessingSettings();
    toastStore.success('Tüm Ses ve Görüntü ayarları varsayılana sıfırlandı.');
  }

  onDestroy(() => {
    videoTestDestroyed = true;
    void stopMicTest(true);
    stopVideoTest();
  });
</script>

<section aria-labelledby="ses-title">
  <h2 class="veil-settings-title" id="ses-title">Ses & Görüntü</h2>

  {#if loading}
    <div class="veil-spinner" style="margin:2rem auto;"></div>
  {:else if settings}
    <!-- ── SES ────────────────────────────────────────────────────────── -->
    <div class="veil-settings-group" id="av-voice">
      <div class="veil-settings-group-label">Ses</div>
      <p class="veil-settings-row-desc veil-note">
        Cihaz adları, mikrofonu bir aramada veya ses testinde ilk kez kullandığında
        sistem tarafından açıklanır — uygulama açılışında izin istemez.
      </p>

      <div class="veil-settings-row">
        <div class="veil-settings-row-info">
          <div class="veil-settings-row-label">Mikrofon</div>
          <div class="veil-settings-row-desc">Sesli aramalarda kullanılacak giriş cihazı.</div>
        </div>
        <VeilSelect
          options={deviceOptions(audioDevices, 'Mikrofon')}
          value={settings.inputDeviceId ?? ''}
          label="Mikrofon"
          disabled={loadingDevices || audioDevices.length === 0}
          onChange={setAudio}
        />
      </div>

      <div class="veil-settings-row">
        <div class="veil-settings-row-info">
          <div class="veil-settings-row-label">Hoparlör</div>
          <div class="veil-settings-row-desc">Aramalarda sesin geldiği çıkış cihazı.</div>
        </div>
        <VeilSelect
          options={deviceOptions(outputDevices, 'Hoparlör')}
          value={settings.outputDeviceId ?? ''}
          label="Hoparlör"
          disabled={loadingDevices || outputDevices.length === 0}
          onChange={setOutput}
        />
      </div>

      <!-- Giriş Profili -->
      <div class="veil-settings-row veil-settings-row-stack">
        <div class="veil-settings-row-info">
          <div class="veil-settings-row-label">Giriş Profili</div>
          <div class="veil-settings-row-desc">Kullanım senaryona göre tek tıkla ses işleme ön ayarı seç.</div>
        </div>
        <div class="veil-profile-pills" role="radiogroup" aria-label="Giriş profili">
          {#each INPUT_PROFILES as p (p.id)}
            {@const active = $settingsPrefs.inputProfile === p.id}
            <button
              type="button"
              class="veil-profile-card"
              class:active={active}
              role="radio"
              aria-checked={active}
              onclick={() => void applyInputProfile(p.id)}
            >
              <div class="veil-profile-card-title">{p.label}</div>
              <div class="veil-profile-card-desc">{p.desc}</div>
            </button>
          {/each}
        </div>
      </div>

      <!-- Giriş Hassasiyeti -->
      <div class="veil-settings-row">
        <div class="veil-settings-row-info">
          <div class="veil-settings-row-label">Giriş duyarlılığını otomatik belirle</div>
          <div class="veil-settings-row-desc">Konuşma eşiğini arka plan gürültüsüne göre otomatik ayarlar.</div>
        </div>
        <Toggle
          checked={$settingsPrefs.autoInputSensitivity}
          onChange={(v) => settingsPrefs.update({ autoInputSensitivity: v })}
          label="Otomatik giriş duyarlılığı"
        />
      </div>

      {#if !$settingsPrefs.autoInputSensitivity}
        <div class="veil-settings-row">
          <div class="veil-settings-row-info">
            <div class="veil-settings-row-label">Manuel Giriş Eşiği</div>
            <div class="veil-settings-row-desc">Mikrofonun ses almaya başlayacağı dB sınırı ({$settingsPrefs.manualInputThreshold} dB).</div>
          </div>
          <div class="veil-range-wrap">
            <input
              type="range"
              min="-80"
              max="0"
              step="1"
              value={$settingsPrefs.manualInputThreshold}
              aria-label="Manuel giriş eşiği"
              oninput={(e) => settingsPrefs.update({ manualInputThreshold: Number(e.currentTarget.value) })}
            />
            <span class="veil-range-val">{$settingsPrefs.manualInputThreshold} dB</span>
          </div>
        </div>
      {/if}

      <!-- Konuşma Modu (Bas-Konuş) -->
      <div class="veil-settings-row">
        <div class="veil-settings-row-info">
          <div class="veil-settings-row-label">Bas-konuş (Push-to-talk)</div>
          <div class="veil-settings-row-desc">Mikrofon yalnızca tuşa basılıyken açık olsun.</div>
        </div>
        <Toggle
          checked={settings.pushToTalk ?? false}
          onChange={(v) => void save({ pushToTalk: v })}
          label="Bas-konuş"
        />
      </div>
      {#if settings.pushToTalk}
        <div class="veil-settings-row">
          <div class="veil-settings-row-info">
            <div class="veil-settings-row-label">Kısayol tuşu</div>
            <div class="veil-settings-row-desc">
              Mikrofonu açacak tuşu seçmek için kutuya tıkla ve tuşa bas.
            </div>
          </div>
          <input
            class="veil-input veil-ptt-key"
            value={settings.pushToTalkKey ?? 'V'}
            aria-label="Kısayol tuşu"
            placeholder="Tuşa bas…"
            readonly
            onkeydown={(e) => {
              if (e.key === 'Tab') return;
              e.preventDefault();
              if (e.key === 'Escape') {
                (e.currentTarget as HTMLInputElement).blur();
                return;
              }
              let k = '';
              if (e.key === ' ' || e.code === 'Space') {
                k = 'Space';
              } else if (/^F(?:[1-9]|1[0-2])$/i.test(e.key)) {
                k = e.key.toUpperCase();
              } else if (e.key === 'Control' || e.key === 'Alt' || e.key === 'Shift' || e.key === 'CapsLock') {
                k = e.key;
              } else if (e.key.length === 1 && !e.ctrlKey && !e.altKey && !e.metaKey) {
                k = e.key.toUpperCase();
              }
              if (k && settings && settings.pushToTalkKey !== k) {
                settings = { ...settings, pushToTalkKey: k };
                void save({ pushToTalkKey: k });
                toastStore.success(`Bas-konuş tuşu: ${k === 'Space' ? 'Boşluk (Space)' : k}`);
              }
            }}
          />
        </div>
      {/if}

      <!-- Ses Kalitesi & Yapay Zeka Gürültü Bastırma -->
      <div class="veil-settings-row">
        <div class="veil-settings-row-info">
          <div class="veil-settings-row-label">
            Gürültü bastırma motoru
            <span class="veil-ns-badge" class:ai={isAiNsActive}>{currentNsOption.badge}</span>
          </div>
          <div class="veil-settings-row-desc">{currentNsOption.description}</div>
        </div>
        <VeilSelect
          options={NOISE_SUPPRESSION_MODE_OPTIONS.map((o) => ({ value: o.value, label: o.label }))}
          value={currentNsMode}
          label="Gürültü bastırma motoru"
          onChange={(v) => void setNoiseSuppressionMode(v)}
        />
      </div>

      {#if isAiNsActive}
        <div class="veil-ns-pipeline-banner" role="status">
          <span class="veil-ns-pipeline-dot"></span>
          <span>
            Sinyal hattı: <strong>Mikrofon</strong> →
            <strong>{(settings.echoCancellation ?? true) ? 'AEC (Yankı İptali)' : 'AEC Kapalı'}</strong> →
            <strong>{currentNsMode === 'deepfilternet3' ? 'DeepFilterNet3 AI' : 'RNNoise AI'} (48 kHz / 10 ms)</strong> →
            <strong>{(settings.autoGainControl ?? true) ? 'Post-NS AGC + Sınırlayıcı' : 'AGC Kapalı'}</strong>
            · Tarayıcı çift filtreleme kapalı
          </span>
        </div>
      {/if}

      <div class="veil-settings-row">
        <div class="veil-settings-row-info">
          <div class="veil-settings-row-label">Yankı iptali (AEC)</div>
          <div class="veil-settings-row-desc">Hoparlör yankısını gürültü filtresinden önce temizler.</div>
        </div>
        <Toggle
          checked={settings.echoCancellation ?? true}
          onChange={(v) => void setEchoCancellation(v)}
          label="Yankı iptali"
        />
      </div>

      <div class="veil-settings-row">
        <div class="veil-settings-row-info">
          <div class="veil-settings-row-label">Otomatik ses seviyesi (AGC)</div>
          <div class="veil-settings-row-desc">
            {#if isAiNsActive}
              AI gürültü bastırmadan <strong>sonra</strong> çalışır — arka plan gürültüsünü yükseltmeden konuşma sesini dengeler.
            {:else}
              Mikrofon giriş sesini otomatik olarak dengeler.
            {/if}
          </div>
        </div>
        <Toggle
          checked={settings.autoGainControl ?? true}
          onChange={(v) => void setAutoGainControl(v)}
          label="Otomatik ses seviyesi"
        />
      </div>

      <!-- Mikrofon Testi -->
      <div class="veil-settings-row">
        <div class="veil-settings-row-info">
          <div class="veil-settings-row-label">Mikrofon testi</div>
          <div class="veil-settings-row-desc">
            Konuş veya klavyeye bas — seçili gürültü bastırma motorundan geçen canlı ses seviyeni gör ve dinle.
          </div>
        </div>
        <div class="veil-mic-test-actions">
          {#if testing}
            <button
              class="btn btn-secondary btn-sm"
              class:veil-btn-active={testLoopback}
              onclick={toggleTestLoopback}
              title="Kulaklık kullanıyorsan kendi temizlenmiş sesini canlı dinle"
            >
              <Icon name="volume" size={14} />
              {testLoopback ? 'Dinlemeyi Kapat' : 'Kendini Dinle'}
            </button>
            {#if isAiNsActive}
              <button
                class="btn btn-secondary btn-sm"
                class:veil-btn-warn={testBypass}
                onclick={toggleTestBypass}
                title="AI filtresini geçici olarak kapatıp farkı karşılaştır"
              >
                {testBypass ? 'AI Filtre: Kapalı' : 'Filtresiz Karşılaştır'}
              </button>
            {/if}
          {/if}
          <button class="btn btn-secondary" onclick={() => (testing ? void stopMicTest() : void startMicTest())}>
            {#if testing}
              <Icon name="x" size={16} />
              Testi Durdur
            {:else}
              <Icon name="mic" size={16} />
              Test et
            {/if}
          </button>
        </div>
      </div>

      <div class="veil-mic-meter" role="meter" aria-label="Ses seviyesi" aria-valuemin={0} aria-valuemax={100} aria-valuenow={Math.round(micLevel * 100)}>
        <div class="veil-mic-meter-track">
          <div
            class="veil-mic-meter-fill"
            class:live={testing}
            style={`width: ${Math.max(3, micLevel * 100)}%; --level: ${micLevel};`}
          ></div>
        </div>
        <span class="veil-mic-meter-pct">{Math.round(micLevel * 100)}%</span>
      </div>

      {#if testing && testTelemetry}
        <div class="veil-ns-telemetry">
          <span>Motor: <strong>{testActiveEngine === 'deepfilternet3' ? 'DeepFilterNet3' : testActiveEngine === 'rnnoise' ? 'RNNoise' : testActiveEngine}</strong></span>
          <span>Örnekleme: <strong>{testTelemetry.resampled ? `${(testTelemetry.sampleRate / 1000).toFixed(1)}→48 kHz` : '48 kHz'}</strong></span>
          <span>İşlem: <strong>{testTelemetry.avgFrameMs.toFixed(1)} ms / 10 ms</strong></span>
          {#if settings.autoGainControl ?? true}
            <span>Post-NS AGC: <strong>{testTelemetry.gainDb >= 0 ? '+' : ''}{testTelemetry.gainDb.toFixed(1)} dB</strong></span>
          {/if}
        </div>
      {/if}

      {#if testResult === 'fail'}
        <p class="veil-test-result fail">
          <Icon name="x" size={14} />
          Mikrofon açılamadı — izinleri ve cihaz seçimini kontrol et.
        </p>
      {:else if testing}
        <p class="veil-test-result ok">
          <Icon name="mic" size={14} />
          {testBypass ? 'Ham mikrofon (AI filtre geçici olarak kapalı)…' : 'Konuşmaya başla…'}
        </p>
      {/if}
    </div>

    <!-- ── KAMERA ─────────────────────────────────────────────────────── -->
    <div class="veil-settings-group" id="av-camera">
      <div class="veil-settings-group-label">Kamera</div>
      <div class="veil-settings-row">
        <div class="veil-settings-row-info">
          <div class="veil-settings-row-label">Kamera</div>
          <div class="veil-settings-row-desc">Görüntülü aramalarda kullanılacak giriş cihazı.</div>
        </div>
        <VeilSelect
          options={deviceOptions(videoDevices, 'Kamera')}
          value={settings.videoDeviceId ?? ''}
          label="Kamera"
          disabled={loadingDevices || videoDevices.length === 0}
          onChange={setVideo}
        />
      </div>
      <div class="veil-settings-row">
        <div class="veil-settings-row-info">
          <div class="veil-settings-row-label">Kamerayı Aynala (Ters Çevir)</div>
          <div class="veil-settings-row-desc">Kamera görüntüsünü ayna gibi yatay çevirir. Kapalıyken düz görünür.</div>
        </div>
        <Toggle
          checked={settings.mirrorCamera ?? true}
          onChange={(v) => void save({ mirrorCamera: v })}
          label="Kamerayı Aynala"
        />
      </div>
      <div class="veil-settings-row veil-settings-row-stack">
        <div class="veil-settings-row-info">
          <div class="veil-settings-row-label">Kamera Önizlemesi & Testi</div>
          <div class="veil-settings-row-desc">Kameranı test et ve ayna modunun görüntüsünü kontrol et.</div>
        </div>
        <div class="veil-camera-test-box">
          {#if testingVideo}
            <video
              class="veil-camera-preview-video"
              class:mirrored={settings.mirrorCamera ?? true}
              autoplay
              playsinline
              muted
              bind:this={videoPreviewEl}
            ></video>
            <button class="btn btn-secondary btn-sm veil-cam-btn" onclick={stopVideoTest}>
              <Icon name="video-off" size={14} />
              Önizlemeyi Kapat
            </button>
          {:else}
            <button class="btn btn-secondary btn-sm" disabled={startingVideoTest} aria-busy={startingVideoTest} onclick={startVideoTest}>
              <Icon name="video" size={14} />
              {startingVideoTest ? 'Açılıyor…' : 'Kamerayı Test Et'}
            </button>
          {/if}
        </div>
      </div>
    </div>

    <!-- ── YAYIN ──────────────────────────────────────────────────────── -->
    <div class="veil-settings-group" id="av-stream">
      <div class="veil-settings-group-label">Yayın</div>
      <div class="veil-settings-row">
        <div class="veil-settings-row-info">
          <div class="veil-settings-row-label">Varsayılan Yayın Kalitesi</div>
          <div class="veil-settings-row-desc">Ekran paylaşımı açılış profili (simulcast ile zayıf bağlantılara uyum sağlar).</div>
        </div>
        <VeilSelect
          options={[
            { value: 'source60', label: 'Ultra · Kaynak 60 FPS (12 Mbps)' },
            { value: 'source30', label: 'Kaynak · 30 FPS (6.5 Mbps)' },
            { value: '1080p60', label: 'Full HD Akıcı · 1080p 60 FPS (8.0 Mbps)' },
            { value: '1080p30', label: 'Full HD · 1080p 30 FPS (5.0 Mbps — Önerilen)' },
            { value: '720p60', label: 'Akıcı HD · 720p 60 FPS (4.2 Mbps)' },
            { value: '720p30', label: 'Dengeli · 720p 30 FPS (2.5 Mbps)' },
            { value: '720p15', label: 'Tasarruf · 720p 15 FPS (1.2 Mbps)' },
            { value: '480p30', label: 'Düşük Bant · 480p 30 FPS (1.2 Mbps)' },
            { value: '480p15', label: 'En Düşük · 480p 15 FPS (700 kbps)' },
          ]}
          value={defaultQualityKey}
          label="Yayın Kalitesi"
          onChange={onDefaultQualityChange}
        />
      </div>
      <div class="veil-settings-row">
        <div class="veil-settings-row-info">
          <div class="veil-settings-row-label">Çoklu Kalite Katmanı (Simulcast)</div>
          <div class="veil-settings-row-desc">Güçlü PC/internetle 1080p/Ultra yayınlarken zayıf izleyiciler için ek 720p30 alt katmanı gönderir. Varsayılan kapalıdır.</div>
        </div>
        <Toggle
          checked={defaultScreenSimulcast}
          onChange={onDefaultScreenSimulcastChange}
          label="Ekran paylaşımı simulcast"
        />
      </div>
      <div class="veil-settings-row">
        <div class="veil-settings-row-info">
          <div class="veil-settings-row-label">Ekran Paylaşımı Codec'i</div>
          <div class="veil-settings-row-desc">Otomatik mod yalnızca donanım doğrulamalı AV1 seçer; yoksa VP9 → H.264 → VP8 sırasıyla güvenli geçiş yapar.</div>
        </div>
        <VeilSelect
          options={[
            { value: 'auto', label: 'Otomatik (AV1 → VP9 → H.264 → VP8)' },
            { value: 'av1', label: 'AV1 (Donanım — En Verimli)' },
            { value: 'vp9', label: 'VP9 (Yüksek Verimlilik)' },
            { value: 'h264', label: 'H.264 (Donanım / Uyumlu)' },
            { value: 'vp8', label: 'VP8 (Hafif / Uyumlu)' },
          ]}
          value={defaultScreenCodec}
          label="Ekran Paylaşımı Codec'i"
          onChange={onDefaultScreenCodecChange}
        />
      </div>
      <div class="veil-settings-row">
        <div class="veil-settings-row-info">
          <div class="veil-settings-row-label">Düşük Bant İzleme (Veri Tasarrufu)</div>
          <div class="veil-settings-row-desc">Diğer kullanıcıların kamera ve ekran paylaşımlarını daha düşük katmanda izleyerek donmayı azaltır.</div>
        </div>
        <Toggle
          checked={$mediaStore.viewerDataSaver}
          onChange={(v) => mediaStore.setViewerDataSaver(v)}
          label="Düşük Bant İzleme"
        />
      </div>
    </div>

    <!-- ── SESLER ─────────────────────────────────────────────────────── -->
    <div class="veil-settings-group" id="av-sounds">
      <div class="veil-settings-group-label">Sesler</div>
      <div class="veil-settings-row">
        <div class="veil-settings-row-info">
          <div class="veil-settings-row-label">Ses Kanalı Bağlantı / Ayrılış Efektleri</div>
          <div class="veil-settings-row-desc">Bir ses odasına katıldığınızda veya ayrıldığınızda ses efekti çal.</div>
        </div>
        <Toggle
          checked={settings.soundCalls ?? true}
          onChange={(v) => void save({ soundCalls: v })}
          label="Ses kanalı bağlantı sesleri"
        />
      </div>
      <div class="veil-settings-row">
        <div class="veil-settings-row-info">
          <div class="veil-settings-row-label">Ses efektleri</div>
          <div class="veil-settings-row-desc">Yumuşak arayüz ve kanal tonları. Kapatınca hiçbir efekt çalmaz.</div>
        </div>
        <Toggle checked={sfxEnabled} onChange={applySfxEnabled} label="Ses efektleri" />
      </div>
      <div class="veil-settings-row veil-settings-row-stack">
        <div class="veil-settings-row-info">
          <div class="veil-settings-row-label">Ses Efektlerini Test Et</div>
          <div class="veil-settings-row-desc">Her düğme ilgili efekti hemen çalar ve ana ses seviyesini kullanır.</div>
        </div>
        <div class="veil-sfx-test">
          {#each SFX_TEST_CUES as cue (cue.event)}
            <button
              type="button"
              class="veil-sfx-btn"
              title={cue.title}
              onclick={() => void playTestCue(cue.event)}
              disabled={!sfxEnabled}
            >
              {cue.label}
            </button>
          {/each}
          <label class="veil-sfx-volume">
            <Icon name="volume" size={13} />
            <input
              type="range"
              min="0"
              max="100"
              step="1"
              value={sfxVolume}
              aria-label="Ses efekti seviyesi"
              oninput={(e) => applySfxVolume(Number(e.currentTarget.value))}
            />
            <span class="veil-sfx-pct">{sfxVolume}%</span>
          </label>
        </div>
      </div>
    </div>

      <details class="veil-accordion" id="av-advanced">
        <summary class="veil-accordion-summary">
          <span>Gelişmiş Ayarlar</span>
          <span class="veil-accordion-chevron" aria-hidden="true">
            <Icon name="chevron-down" size={16} />
          </span>
        </summary>
        <div class="veil-accordion-body">
          <div class="veil-settings-group-label" style="margin-top:8px;">Ses Paneli</div>
          <div class="veil-settings-row">
            <div class="veil-settings-row-info">
              <div class="veil-settings-row-label">Gelen ses paneli ses seviyesi</div>
              <div class="veil-settings-row-desc">
                Ses kanalındaki diğer katılımcıların ses efekt düzeyi (%{incomingSbPct}).
              </div>
            </div>
            <div class="veil-range-wrap">
              <input
                type="range"
                min="0"
                max="100"
                step="1"
                value={incomingSbPct}
                aria-label="Gelen ses paneli ses seviyesi"
                oninput={(e) => {
                  const pct = Number(e.currentTarget.value);
                  setIncomingGain(pct / 100);
                  settingsPrefs.update({ soundboardIncomingVolume: pct });
                }}
              />
              <span class="veil-range-val">%{incomingSbPct}</span>
            </div>
          </div>

          <div class="veil-settings-row">
            <div class="veil-settings-row-info">
              <div class="veil-settings-row-label">Sunucu seçici</div>
              <div class="veil-settings-row-desc">Kanal giriş sesinin uygulanacağı sunucu kapsamı.</div>
            </div>
            <VeilSelect
              options={spaceOptions}
              value={$settingsPrefs.entranceSoundSpaceId}
              label="Ses paneli sunucu seçici"
              onChange={(v) => settingsPrefs.update({ entranceSoundSpaceId: v })}
            />
          </div>

          <div class="veil-settings-row">
            <div class="veil-settings-row-info">
              <div class="veil-settings-row-label">Kanal giriş sesi</div>
              <div class="veil-settings-row-desc">Ses kanalına katıldığında çalacak kısa ses efekti.</div>
            </div>
            <VeilSelect
              options={entranceSoundOptions}
              value={$settingsPrefs.entranceSoundId}
              label="Kanal giriş sesi"
              onChange={(v) => settingsPrefs.update({ entranceSoundId: v })}
            />
          </div>

          <div class="veil-settings-group-label" style="margin-top:12px;">Ses İşleme ve Sistem</div>
          <div class="veil-settings-row">
            <div class="veil-settings-row-info">
              <div class="veil-settings-row-label">Zayıflatma (Konuşurken diğer sesleri kıs)</div>
              <div class="veil-settings-row-desc">
                Konuşma sırasında diğer ses efektlerinin kısılma oranı (%{$settingsPrefs.attenuationPercent}).
              </div>
            </div>
            <div class="veil-range-wrap">
              <input
                type="range"
                min="0"
                max="100"
                step="5"
                value={$settingsPrefs.attenuationPercent}
                aria-label="Ses zayıflatma oranı"
                oninput={(e) => settingsPrefs.update({ attenuationPercent: Number(e.currentTarget.value) })}
              />
              <span class="veil-range-val">%{$settingsPrefs.attenuationPercent}</span>
            </div>
          </div>

          <div class="veil-settings-row">
            <div class="veil-settings-row-info">
              <div class="veil-settings-row-label">Video Donanım Hızlandırması</div>
              <div class="veil-settings-row-desc">Kamera ve ekran paylaşımı kodlamasında GPU kullan.</div>
            </div>
            <Toggle
              checked={$settingsPrefs.hardwareAcceleration}
              onChange={(v) => settingsPrefs.update({ hardwareAcceleration: v })}
              label="Donanım hızlandırma"
            />
          </div>

          <div class="veil-settings-row">
            <div class="veil-settings-row-info">
              <div class="veil-settings-row-label">Ses / Yayın Tanılaması</div>
              <div class="veil-settings-row-desc">Bağlantı ve paket kaybı teşhis verilerini yerel olarak tut.</div>
            </div>
            <Toggle
              checked={$settingsPrefs.audioDiagnostics}
              onChange={(v) => settingsPrefs.update({ audioDiagnostics: v })}
              label="Hata bulma tanılaması"
            />
          </div>

          <div class="veil-settings-row">
            <div class="veil-settings-row-info">
              <div class="veil-settings-row-label">Ses Alt Sistemi</div>
              <div class="veil-settings-row-desc">Ses yakalama ve oynatma sürücü profili.</div>
            </div>
            <VeilSelect
              options={[
                { value: 'standard', label: 'Standart (Önerilen)' },
                { value: 'legacy', label: 'Eski Uyumluluk Modu' },
                { value: 'experimental', label: 'Deneysel Düşük Gecikme' },
              ]}
              value={$settingsPrefs.avSubsystem}
              label="Ses alt sistemi"
              onChange={(v) => settingsPrefs.update({ avSubsystem: v as AvSubsystem })}
            />
          </div>

          <div class="veil-settings-row">
            <div class="veil-settings-row-info">
              <div class="veil-settings-row-label">Tüm Ses ve Görüntü Ayarlarını Sıfırla</div>
              <div class="veil-settings-row-desc">
                Mikrofon, kamera, gürültü engelleme ve ses paneli tercihlerini sıfırla.
              </div>
            </div>
            <button type="button" class="btn btn-danger btn-sm" onclick={() => void resetAllAudioVideo()}>
              <Icon name="refresh-cw" size={14} />
              Tümünü Sıfırla
            </button>
          </div>
        </div>
      </details>
  {/if}
</section>

<style>
  .veil-ptt-key {
    width: 96px;
    text-align: center;
    font-family: var(--font-mono);
    font-weight: 700;
    text-transform: uppercase;
  }
  .veil-note { margin-top: var(--space-2); margin-bottom: var(--space-3); }
  .veil-profile-pills {
    display: grid;
    grid-template-columns: repeat(3, 1fr);
    gap: var(--space-2);
  }
  @media (max-width: 640px) {
    .veil-profile-pills { grid-template-columns: 1fr; }
  }
  .veil-profile-card {
    display: flex;
    flex-direction: column;
    gap: 4px;
    padding: 10px 12px;
    border-radius: var(--radius-lg);
    border: 1px solid var(--veil-border-subtle);
    background: var(--veil-bg-surface);
    text-align: left;
    cursor: pointer;
    transition: border-color var(--t-fast), background var(--t-fast);
  }
  .veil-profile-card:hover {
    border-color: var(--veil-border);
  }
  .veil-profile-card.active {
    border-color: var(--veil-brand);
    background: var(--veil-brand-subtle);
    box-shadow: 0 0 0 1px var(--veil-brand);
  }
  .veil-profile-card-title {
    font-size: var(--text-sm);
    font-weight: 700;
    color: var(--veil-text-primary);
  }
  .veil-profile-card-desc {
    font-size: 11px;
    color: var(--veil-text-muted);
    line-height: 1.4;
  }
  .veil-range-wrap {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    min-width: 190px;
  }
  .veil-range-wrap input[type='range'] {
    flex: 1;
    accent-color: var(--veil-brand);
    cursor: pointer;
  }
  .veil-range-val {
    font-family: var(--font-mono);
    font-size: var(--text-xs);
    color: var(--veil-text-secondary);
    min-width: 4.5ch;
    text-align: right;
  }
  .veil-test-result {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    margin-top: var(--space-2);
    font-size: var(--text-sm);
    font-weight: 600;
  }
  .veil-test-result.ok { color: var(--veil-success); }
  .veil-test-result.fail { color: var(--veil-danger); }

  .veil-mic-meter {
    display: flex;
    align-items: center;
    gap: var(--space-3);
    padding: var(--space-3) var(--space-4);
    background: var(--veil-bg-elevated);
    border: 1px solid var(--veil-border-subtle);
    border-radius: var(--radius-xl);
    margin-top: var(--space-3);
  }
  .veil-mic-meter-track {
    flex: 1;
    height: 12px;
    border-radius: var(--radius-full);
    background: var(--veil-bg-surface);
    border: 1px solid var(--veil-border);
    overflow: hidden;
    position: relative;
  }
  .veil-mic-meter-fill {
    height: 100%;
    border-radius: var(--radius-full);
    background: linear-gradient(90deg, var(--veil-success), var(--veil-warning), var(--veil-danger));
    background-size: 200% 100%;
    background-position: calc(100% - var(--level) * 100%) 0;
    opacity: 0.35;
    transition: width 90ms linear, opacity var(--t-fast);
  }
  .veil-mic-meter-fill.live { opacity: 1; }
  .veil-mic-meter-pct {
    font-family: var(--font-mono);
    font-size: var(--text-sm);
    color: var(--veil-text-secondary);
    min-width: 3ch;
    text-align: right;
  }
  .veil-camera-test-box {
    margin-top: var(--space-3);
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: var(--space-3);
  }
  .veil-camera-preview-video {
    width: 100%;
    max-width: 360px;
    aspect-ratio: 16 / 9;
    background: #000;
    border-radius: var(--radius-lg);
    border: 1px solid var(--veil-border);
    object-fit: cover;
  }
  .veil-camera-preview-video.mirrored {
    transform: scaleX(-1);
  }
  .veil-ns-badge {
    display: inline-flex;
    align-items: center;
    margin-left: var(--space-2);
    padding: 2px 8px;
    border-radius: var(--radius-full);
    font-size: 11px;
    font-weight: 700;
    letter-spacing: 0.02em;
    background: var(--veil-bg-elevated);
    border: 1px solid var(--veil-border);
    color: var(--veil-text-secondary);
    vertical-align: middle;
  }
  .veil-ns-badge.ai {
    background: color-mix(in srgb, var(--veil-brand, #7c3aed) 16%, transparent);
    border-color: color-mix(in srgb, var(--veil-brand, #7c3aed) 45%, transparent);
    color: var(--veil-brand-light, var(--veil-text-primary));
  }
  .veil-ns-pipeline-banner {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    padding: var(--space-2) var(--space-3);
    margin: var(--space-2) 0;
    border-radius: var(--radius-lg);
    background: var(--veil-bg-elevated);
    border: 1px solid var(--veil-border-subtle);
    font-size: var(--text-xs, 12px);
    color: var(--veil-text-secondary);
    line-height: 1.45;
  }
  .veil-ns-pipeline-dot {
    width: 8px;
    height: 8px;
    border-radius: 50%;
    flex-shrink: 0;
    background: var(--veil-success);
    box-shadow: 0 0 8px var(--veil-success);
  }
  .veil-mic-test-actions {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2);
  }
  .veil-btn-active {
    border-color: var(--veil-success);
    color: var(--veil-success);
  }
  .veil-btn-warn {
    border-color: var(--veil-warning);
    color: var(--veil-warning);
  }
  .veil-sfx-test {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2);
    margin-top: var(--space-2);
  }
  .veil-sfx-btn {
    background: #14181f;
    border: 1px solid rgba(255, 255, 255, 0.08);
    border-radius: var(--radius-lg);
    color: var(--veil-text-secondary);
    font-size: 12px;
    font-weight: 600;
    letter-spacing: 0.02em;
    padding: 5px 12px;
    cursor: pointer;
    transition: border-color var(--t-fast), color var(--t-fast), background var(--t-fast);
  }
  .veil-sfx-btn:hover:not(:disabled) {
    border-color: #10b981;
    color: #e7fff5;
    background: #161c23;
  }
  .veil-sfx-btn:focus-visible {
    outline: 2px solid #10b981;
    outline-offset: 2px;
  }
  .veil-sfx-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }
  .veil-sfx-volume {
    display: inline-flex;
    align-items: center;
    gap: var(--space-2);
    margin-left: var(--space-1);
    padding: 3px 10px;
    border-radius: var(--radius-lg);
    background: #14181f;
    border: 1px solid rgba(255, 255, 255, 0.08);
    color: var(--veil-text-secondary);
    font-size: 12px;
  }
  .veil-sfx-volume:hover {
    border-color: #10b981;
  }
  .veil-sfx-volume input[type='range'] {
    width: 108px;
    accent-color: #10b981;
    cursor: pointer;
  }
  .veil-sfx-pct {
    font-family: var(--font-mono);
    min-width: 4ch;
    text-align: right;
  }
  .veil-ns-telemetry {
    display: flex;
    flex-wrap: wrap;
    gap: var(--space-3);
    margin-top: var(--space-2);
    padding: var(--space-2) var(--space-3);
    border-radius: var(--radius-lg);
    background: var(--veil-bg-elevated);
    border: 1px solid var(--veil-border-subtle);
    font-size: var(--text-xs, 12px);
    font-family: var(--font-mono);
    color: var(--veil-text-secondary);
  }
</style>
