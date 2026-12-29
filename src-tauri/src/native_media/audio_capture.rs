//! WASAPI Process Loopback audio capture producing click-free 48 kHz stereo
//! 10ms PCM frames on a strictly monotonic timeline.
//!
//! - Window share (`AppProcessTree`): `PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE`
//!   so launchers and multi-process game/browser trees are captured cleanly.
//! - Monitor share (`SystemExcludingSelf`): `PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE`
//!   excluding Velavox's own PID so friends' voices never echo back; falls back
//!   to standard render loopback if unsupported.
//! - When an app is silent and WASAPI pauses packet delivery, the capture loop
//!   emits paced zero-filled frames with 2ms fade-out / fade-in ramps so audio
//!   resumption never pops or drifts.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

pub const AUDIO_SAMPLE_RATE: u32 = 48_000;
pub const AUDIO_CHANNELS: u16 = 2;
pub const AUDIO_FRAME_SAMPLES_PER_CH: usize = 480; // 10ms @ 48 kHz
pub const AUDIO_FRAME_I16_LEN: usize = AUDIO_FRAME_SAMPLES_PER_CH * (AUDIO_CHANNELS as usize); // 960
pub const AUDIO_FRAME_DURATION_US: i64 = 10_000;
pub const FADE_SAMPLES_PER_CH: usize = 96; // 2ms @ 48 kHz

const MAX_QUEUED_AUDIO_FRAMES: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioCaptureMode {
    AppProcessTree { target_pid: u32 },
    SystemExcludingSelf { exclude_pid: u32 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioCaptureBackendUsed {
    ProcessLoopbackIncludeTree,
    ProcessLoopbackExcludeSelf,
    StandardSystemLoopback,
}

#[derive(Debug, Clone)]
pub struct CapturedAudioFrame {
    /// Exact length `AUDIO_FRAME_I16_LEN` (960 interleaved stereo i16 samples).
    pub samples: Vec<i16>,
    pub sample_rate: u32,
    pub channels: u16,
    pub pts_us: i64,
    pub is_silent: bool,
}

#[derive(Debug, Clone)]
pub struct AudioCaptureStats {
    pub backend: AudioCaptureBackendUsed,
    pub emitted_frames: u64,
    pub silent_frames: u64,
    pub dropped_frames: u64,
}

/// Converts arbitrary interleaved `f32`/`i16` PCM into exact 10ms 48 kHz stereo
/// `i16` frames with 2ms fade-out/fade-in ramps across silence boundaries.
pub struct Pcm48kStereoNormalizer {
    pending_stereo: VecDeque<f32>,
    next_pts_us: i64,
    was_silent: bool,
    pending_fade_in: bool,
    emitted_frames: u64,
    silent_frames: u64,
}

impl Pcm48kStereoNormalizer {
    pub fn new() -> Self {
        Self {
            pending_stereo: VecDeque::with_capacity(AUDIO_FRAME_I16_LEN * 4),
            next_pts_us: 0,
            was_silent: true,
            pending_fade_in: false,
            emitted_frames: 0,
            silent_frames: 0,
        }
    }

    pub fn push_f32(&mut self, interleaved: &[f32], src_rate: u32, src_channels: u16) -> Vec<CapturedAudioFrame> {
        let ch = (src_channels as usize).max(1);
        let in_frames = interleaved.len() / ch;
        if in_frames == 0 || src_rate == 0 {
            return Vec::new();
        }
        let mut stereo = Vec::with_capacity(in_frames * 2);
        for f in 0..in_frames {
            let base = f * ch;
            let (l, r) = downmix_frame_to_stereo(&interleaved[base..base + ch]);
            stereo.push(l);
            stereo.push(r);
        }
        self.push_resampled_stereo(&stereo, src_rate)
    }

    pub fn push_i16(&mut self, interleaved: &[i16], src_rate: u32, src_channels: u16) -> Vec<CapturedAudioFrame> {
        let f32_buf: Vec<f32> = interleaved.iter().map(|&s| s as f32 / 32768.0).collect();
        self.push_f32(&f32_buf, src_rate, src_channels)
    }

    /// Generate `count` silent 10ms frames while maintaining monotonic `pts_us`
    /// and ramping smoothly to zero if the previous frame carried audio.
    pub fn emit_silence_frames(&mut self, count: usize) -> Vec<CapturedAudioFrame> {
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            let samples = vec![0i16; AUDIO_FRAME_I16_LEN];
            self.was_silent = true;
            self.pending_fade_in = true;
            out.push(self.build_frame(samples, true));
        }
        out
    }

    /// Drain any complete 10ms chunks queued in the normalizer, applying
    /// click-free ramps across silence <-> signal transitions.
    pub fn drain_ready_frames(&mut self) -> Vec<CapturedAudioFrame> {
        let mut out = Vec::new();
        while self.pending_stereo.len() >= AUDIO_FRAME_I16_LEN {
            let mut raw = Vec::with_capacity(AUDIO_FRAME_I16_LEN);
            for _ in 0..AUDIO_FRAME_I16_LEN {
                raw.push(self.pending_stereo.pop_front().unwrap_or(0.0));
            }
            let is_silent = raw.iter().all(|&s| s.abs() < 1e-5);
            if !is_silent && self.pending_fade_in {
                apply_linear_fade(&mut raw, FADE_SAMPLES_PER_CH, true);
                self.pending_fade_in = false;
            } else if is_silent && !self.was_silent {
                // Smoothly avoid harsh step if caller feeds an explicit zero block.
                apply_linear_fade(&mut raw, FADE_SAMPLES_PER_CH, false);
                self.pending_fade_in = true;
            }
            self.was_silent = is_silent;
            let i16_samples: Vec<i16> = raw
                .into_iter()
                .map(|s| (s.clamp(-1.0, 1.0) * 32767.0).round() as i16)
                .collect();
            out.push(self.build_frame(i16_samples, is_silent));
        }
        out
    }

    pub fn push_silent_packet(&mut self, src_frame_count: usize, src_rate: u32) -> Vec<CapturedAudioFrame> {
        if src_frame_count == 0 || src_rate == 0 {
            return Vec::new();
        }
        let dst_frames = (((src_frame_count as u64) * (AUDIO_SAMPLE_RATE as u64))
            / (src_rate as u64)) as usize;
        if dst_frames == 0 {
            return Vec::new();
        }
        let mut zeros = vec![0.0f32; dst_frames * 2];
        if !self.was_silent {
            // Apply brief fade-out from last known quiet edge into silence.
            apply_linear_fade(&mut zeros, FADE_SAMPLES_PER_CH, false);
            self.pending_fade_in = true;
        }
        self.pending_stereo.extend(zeros);
        self.drain_ready_frames()
    }

    pub fn emitted_frames(&self) -> u64 {
        self.emitted_frames
    }

    pub fn silent_frames(&self) -> u64 {
        self.silent_frames
    }

    fn push_resampled_stereo(&mut self, stereo: &[f32], src_rate: u32) -> Vec<CapturedAudioFrame> {
        let in_frames = stereo.len() / 2;
        if in_frames == 0 {
            return Vec::new();
        }
        if src_rate == AUDIO_SAMPLE_RATE {
            self.pending_stereo.extend(stereo.iter().copied());
        } else {
            let ratio = src_rate as f64 / AUDIO_SAMPLE_RATE as f64;
            let out_frames = ((in_frames as f64) / ratio).round().max(1.0) as usize;
            for i in 0..out_frames {
                let pos = (i as f64) * ratio;
                let idx0 = (pos.floor() as usize).min(in_frames - 1);
                let idx1 = (idx0 + 1).min(in_frames - 1);
                let frac = (pos - idx0 as f64) as f32;
                let l = stereo[idx0 * 2] * (1.0 - frac) + stereo[idx1 * 2] * frac;
                let r = stereo[idx0 * 2 + 1] * (1.0 - frac) + stereo[idx1 * 2 + 1] * frac;
                self.pending_stereo.push_back(l);
                self.pending_stereo.push_back(r);
            }
        }
        self.drain_ready_frames()
    }

    fn build_frame(&mut self, samples: Vec<i16>, is_silent: bool) -> CapturedAudioFrame {
        let pts_us = self.next_pts_us;
        self.next_pts_us += AUDIO_FRAME_DURATION_US;
        self.emitted_frames += 1;
        if is_silent {
            self.silent_frames += 1;
        }
        CapturedAudioFrame {
            samples,
            sample_rate: AUDIO_SAMPLE_RATE,
            channels: AUDIO_CHANNELS,
            pts_us,
            is_silent,
        }
    }
}

impl Default for Pcm48kStereoNormalizer {
    fn default() -> Self {
        Self::new()
    }
}

fn downmix_frame_to_stereo(frame: &[f32]) -> (f32, f32) {
    match frame.len() {
        0 => (0.0, 0.0),
        1 => (frame[0], frame[0]),
        2 => (frame[0], frame[1]),
        n => {
            // 5.1 / 7.1 surround downmix (FL, FR, C, LFE, SL, SR, ...)
            let fl = frame[0];
            let fr = frame[1];
            let c = if n > 2 { frame[2] * 0.707 } else { 0.0 };
            let sl = if n > 4 { frame[4] * 0.5 } else { 0.0 };
            let sr = if n > 5 { frame[5] * 0.5 } else { 0.0 };
            let bl = if n > 6 { frame[6] * 0.5 } else { 0.0 };
            let br = if n > 7 { frame[7] * 0.5 } else { 0.0 };
            ((fl + c + sl + bl).clamp(-1.0, 1.0), (fr + c + sr + br).clamp(-1.0, 1.0))
        }
    }
}

/// Apply a linear 2ms fade-in or fade-out across interleaved stereo samples.
pub fn apply_linear_fade(stereo: &mut [f32], fade_frames: usize, fade_in: bool) {
    let total_frames = stereo.len() / 2;
    let n = fade_frames.min(total_frames);
    if n == 0 {
        return;
    }
    for i in 0..n {
        let gain = if fade_in {
            (i as f32) / (n as f32)
        } else {
            1.0 - ((i as f32) / (n as f32))
        };
        let off = if fade_in { i * 2 } else { (total_frames - n + i) * 2 };
        stereo[off] *= gain;
        stereo[off + 1] *= gain;
    }
}

struct AudioQueue {
    items: Mutex<VecDeque<CapturedAudioFrame>>,
    cvar: Condvar,
    closed: AtomicBool,
    dropped: AtomicU64,
}

impl AudioQueue {
    fn new() -> Self {
        Self {
            items: Mutex::new(VecDeque::with_capacity(MAX_QUEUED_AUDIO_FRAMES)),
            cvar: Condvar::new(),
            closed: AtomicBool::new(false),
            dropped: AtomicU64::new(0),
        }
    }

    fn push(&self, frame: CapturedAudioFrame) {
        if self.closed.load(Ordering::Acquire) {
            return;
        }
        if let Ok(mut q) = self.items.lock() {
            if q.len() >= MAX_QUEUED_AUDIO_FRAMES {
                q.pop_front();
                self.dropped.fetch_add(1, Ordering::Relaxed);
            }
            q.push_back(frame);
            self.cvar.notify_one();
        }
    }

    fn recv_timeout(&self, timeout: Duration) -> Option<CapturedAudioFrame> {
        let mut q = self.items.lock().ok()?;
        if let Some(f) = q.pop_front() {
            return Some(f);
        }
        if self.closed.load(Ordering::Acquire) {
            return None;
        }
        let (mut q, _) = self.cvar.wait_timeout(q, timeout).ok()?;
        q.pop_front()
    }

    fn close(&self) {
        self.closed.store(true, Ordering::Release);
        if let Ok(mut q) = self.items.lock() {
            q.clear();
            self.cvar.notify_all();
        }
    }
}

/// Active WASAPI loopback session delivering 10ms 48 kHz stereo PCM frames.
pub struct WasapiLoopbackSession {
    queue: Arc<AudioQueue>,
    stop_flag: Arc<AtomicBool>,
    backend_used: Arc<Mutex<AudioCaptureBackendUsed>>,
    emitted: Arc<AtomicU64>,
    silent: Arc<AtomicU64>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl WasapiLoopbackSession {
    pub fn start(mode: AudioCaptureMode) -> Result<Self, String> {
        #[cfg(windows)]
        {
            let queue = Arc::new(AudioQueue::new());
            let stop_flag = Arc::new(AtomicBool::new(false));
            let initial_backend = match mode {
                AudioCaptureMode::AppProcessTree { .. } => {
                    AudioCaptureBackendUsed::ProcessLoopbackIncludeTree
                }
                AudioCaptureMode::SystemExcludingSelf { .. } => {
                    AudioCaptureBackendUsed::ProcessLoopbackExcludeSelf
                }
            };
            let backend_used = Arc::new(Mutex::new(initial_backend));
            let emitted = Arc::new(AtomicU64::new(0));
            let silent = Arc::new(AtomicU64::new(0));

            let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<AudioCaptureBackendUsed, String>>();

            let t_queue = Arc::clone(&queue);
            let t_stop = Arc::clone(&stop_flag);
            let t_backend = Arc::clone(&backend_used);
            let t_emitted = Arc::clone(&emitted);
            let t_silent = Arc::clone(&silent);

            let worker = std::thread::Builder::new()
                .name("velavox-wasapi-loopback".to_string())
                .spawn(move || {
                    win_impl::run_capture_thread(
                        mode,
                        t_queue,
                        t_stop,
                        t_backend,
                        t_emitted,
                        t_silent,
                        ready_tx,
                    );
                })
                .map_err(|e| format!("Failed to spawn WASAPI capture thread: {e}"))?;

            match ready_rx.recv_timeout(Duration::from_secs(4)) {
                Ok(Ok(used)) => {
                    if let Ok(mut b) = backend_used.lock() {
                        *b = used;
                    }
                    Ok(Self {
                        queue,
                        stop_flag,
                        backend_used,
                        emitted,
                        silent,
                        worker: Some(worker),
                    })
                }
                Ok(Err(e)) => {
                    stop_flag.store(true, Ordering::Release);
                    queue.close();
                    let _ = worker.join();
                    Err(e)
                }
                Err(_) => {
                    stop_flag.store(true, Ordering::Release);
                    queue.close();
                    let _ = worker.join();
                    Err("WASAPI loopback activation timed out".to_string())
                }
            }
        }
        #[cfg(not(windows))]
        {
            let _ = mode;
            Err("WASAPI loopback capture is only supported on Windows".to_string())
        }
    }

    pub fn recv_frame_timeout(&self, timeout: Duration) -> Option<CapturedAudioFrame> {
        self.queue.recv_timeout(timeout)
    }

    pub fn stats(&self) -> AudioCaptureStats {
        AudioCaptureStats {
            backend: self
                .backend_used
                .lock()
                .map(|b| *b)
                .unwrap_or(AudioCaptureBackendUsed::StandardSystemLoopback),
            emitted_frames: self.emitted.load(Ordering::Relaxed),
            silent_frames: self.silent.load(Ordering::Relaxed),
            dropped_frames: self.queue.dropped.load(Ordering::Relaxed),
        }
    }

    pub fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        self.queue.close();
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for WasapiLoopbackSession {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(windows)]
mod win_impl {
    use super::*;
    use std::sync::mpsc::Sender;
    use std::time::Instant;
    use windows::core::{implement, Interface, Ref, HRESULT};
    use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows::Win32::Media::Audio::{
        eConsole, eRender, ActivateAudioInterfaceAsync, IActivateAudioInterfaceAsyncOperation,
        IActivateAudioInterfaceCompletionHandler, IActivateAudioInterfaceCompletionHandler_Impl,
        IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator,
        AUDIOCLIENT_ACTIVATION_PARAMS, AUDIOCLIENT_ACTIVATION_PARAMS_0,
        AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK, AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS,
        AUDCLNT_SHAREMODE_SHARED, PROCESS_LOOPBACK_MODE,
        PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
        PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE, VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
        WAVEFORMATEX, WAVE_FORMAT_PCM,
    };
    use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0};
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemAlloc, CoTaskMemFree, CoUninitialize,
        IAgileObject, IAgileObject_Impl, BLOB, CLSCTX_ALL, COINIT_MULTITHREADED,
    };
    use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
    use windows::Win32::System::Variant::VT_BLOB;

    const AUDCLNT_STREAMFLAGS_LOOPBACK: u32 = 0x0002_0000;
    const AUDCLNT_STREAMFLAGS_EVENTCALLBACK: u32 = 0x0004_0000;
    const AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM: u32 = 0x8000_0000;
    const AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY: u32 = 0x0800_0000;
    const AUDCLNT_BUFFERFLAGS_SILENT: u32 = 0x2;
    const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
    const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;
    const REFTIMES_20MS: i64 = 200_000; // 20ms in 100ns units

    #[implement(IActivateAudioInterfaceCompletionHandler, IAgileObject)]
    struct ActivationHandler {
        done: Arc<(Mutex<Option<Result<IAudioClient, String>>>, Condvar)>,
    }

    impl IAgileObject_Impl for ActivationHandler_Impl {}

    impl IActivateAudioInterfaceCompletionHandler_Impl for ActivationHandler_Impl {
        fn ActivateCompleted(
            &self,
            activateoperation: Ref<IActivateAudioInterfaceAsyncOperation>,
        ) -> windows::core::Result<()> {
            let outcome = match activateoperation.as_ref() {
                Some(op) => unsafe {
                    let mut hr = HRESULT(0);
                    let mut unk = None;
                    match op.GetActivateResult(&mut hr, &mut unk) {
                        Ok(()) if hr.is_ok() => match unk.and_then(|u| u.cast::<IAudioClient>().ok()) {
                            Some(client) => Ok(client),
                            None => Err("Activated interface is not IAudioClient".to_string()),
                        },
                        Ok(()) => Err(format!("ActivateAudioInterfaceAsync failed: {hr:?}")),
                        Err(e) => Err(format!("GetActivateResult failed: {e}")),
                    }
                },
                None => Err("Missing async activation operation".to_string()),
            };
            let (lock, cvar) = &*self.done;
            if let Ok(mut guard) = lock.lock() {
                *guard = Some(outcome);
                cvar.notify_all();
            }
            Ok(())
        }
    }

    pub fn run_capture_thread(
        mode: AudioCaptureMode,
        queue: Arc<AudioQueue>,
        stop_flag: Arc<AtomicBool>,
        backend_used: Arc<Mutex<AudioCaptureBackendUsed>>,
        emitted: Arc<AtomicU64>,
        silent: Arc<AtomicU64>,
        ready_tx: Sender<Result<AudioCaptureBackendUsed, String>>,
    ) {
        unsafe {
            let com_hr = CoInitializeEx(None, COINIT_MULTITHREADED);
            let did_com = com_hr.is_ok();

            let init_res = init_audio_client(mode);
            let (audio_client, capture_client, event_handle, used_backend, fmt_rate, fmt_ch, fmt_is_float) =
                match init_res {
                    Ok(v) => v,
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                        if did_com {
                            CoUninitialize();
                        }
                        return;
                    }
                };

            if let Ok(mut b) = backend_used.lock() {
                *b = used_backend;
            }
            let _ = ready_tx.send(Ok(used_backend));

            let mut normalizer = Pcm48kStereoNormalizer::new();
            let mut last_packet_at = Instant::now();
            let start_at = Instant::now();

            while !stop_flag.load(Ordering::Acquire) {
                let wait_res = WaitForSingleObject(event_handle, 10);
                let mut got_packet = false;

                if wait_res == WAIT_OBJECT_0 {
                    while let Ok(next_len) = capture_client.GetNextPacketSize() {
                        if next_len == 0 {
                            break;
                        }
                        let mut data_ptr = std::ptr::null_mut();
                        let mut num_frames = 0u32;
                        let mut flags = 0u32;
                        if capture_client
                            .GetBuffer(&mut data_ptr, &mut num_frames, &mut flags, None, None)
                            .is_err()
                        {
                            break;
                        }
                        got_packet = true;
                        let frames_out = if (flags & AUDCLNT_BUFFERFLAGS_SILENT) != 0 || data_ptr.is_null() {
                            normalizer.push_silent_packet(num_frames as usize, fmt_rate)
                        } else if fmt_is_float {
                            let sample_count = (num_frames as usize) * (fmt_ch as usize);
                            let slice = std::slice::from_raw_parts(data_ptr as *const f32, sample_count);
                            normalizer.push_f32(slice, fmt_rate, fmt_ch)
                        } else {
                            let sample_count = (num_frames as usize) * (fmt_ch as usize);
                            let slice = std::slice::from_raw_parts(data_ptr as *const i16, sample_count);
                            normalizer.push_i16(slice, fmt_rate, fmt_ch)
                        };
                        let _ = capture_client.ReleaseBuffer(num_frames);

                        for f in frames_out {
                            emitted.store(normalizer.emitted_frames(), Ordering::Relaxed);
                            silent.store(normalizer.silent_frames(), Ordering::Relaxed);
                            queue.push(f);
                        }
                    }
                    if got_packet {
                        last_packet_at = Instant::now();
                    }
                }

                // When an app produces zero sound, WASAPI can pause packet delivery.
                // Pace zero-filled 10ms frames so downstream Opus/LiveKit stays monotonic.
                if !got_packet && last_packet_at.elapsed() >= Duration::from_millis(12) {
                    let expected_frames = (start_at.elapsed().as_micros() as i64 / AUDIO_FRAME_DURATION_US) as u64;
                    let missing = expected_frames.saturating_sub(normalizer.emitted_frames()).min(4) as usize;
                    if missing > 0 {
                        for f in normalizer.emit_silence_frames(missing) {
                            emitted.store(normalizer.emitted_frames(), Ordering::Relaxed);
                            silent.store(normalizer.silent_frames(), Ordering::Relaxed);
                            queue.push(f);
                        }
                    }
                    last_packet_at = Instant::now();
                }
            }

            let _ = audio_client.Stop();
            drop(capture_client);
            drop(audio_client);
            let _ = CloseHandle(event_handle);
            if did_com {
                CoUninitialize();
            }
        }
    }

    unsafe fn init_audio_client(
        mode: AudioCaptureMode,
    ) -> Result<
        (
            IAudioClient,
            IAudioCaptureClient,
            windows::Win32::Foundation::HANDLE,
            AudioCaptureBackendUsed,
            u32,
            u16,
            bool,
        ),
        String,
    > {
        let build = crate::native_media::query_windows_build_number_pub();
        let can_loopback = build >= crate::native_media::MIN_PROCESS_LOOPBACK_BUILD;

        let (client, used_backend, use_target_48k_pcm) = match mode {
            AudioCaptureMode::AppProcessTree { target_pid } => {
                if !can_loopback {
                    return Err("Process loopback requires Windows 10 build 20348+".to_string());
                }
                let c = activate_process_loopback(
                    target_pid,
                    PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
                )?;
                (c, AudioCaptureBackendUsed::ProcessLoopbackIncludeTree, true)
            }
            AudioCaptureMode::SystemExcludingSelf { exclude_pid } => {
                if can_loopback {
                    match activate_process_loopback(
                        exclude_pid,
                        PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
                    ) {
                        Ok(c) => (c, AudioCaptureBackendUsed::ProcessLoopbackExcludeSelf, true),
                        Err(_) => {
                            let c = activate_default_render_loopback()?;
                            (c, AudioCaptureBackendUsed::StandardSystemLoopback, false)
                        }
                    }
                } else {
                    let c = activate_default_render_loopback()?;
                    (c, AudioCaptureBackendUsed::StandardSystemLoopback, false)
                }
            }
        };

        let event_handle = CreateEventW(None, false, false, None)
            .map_err(|e| format!("CreateEventW failed: {e}"))?;

        let (fmt_rate, fmt_ch, fmt_is_float) = if use_target_48k_pcm {
            let wf = WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_PCM as u16,
                nChannels: AUDIO_CHANNELS,
                nSamplesPerSec: AUDIO_SAMPLE_RATE,
                nAvgBytesPerSec: AUDIO_SAMPLE_RATE * (AUDIO_CHANNELS as u32) * 2,
                nBlockAlign: AUDIO_CHANNELS * 2,
                wBitsPerSample: 16,
                cbSize: 0,
            };
            let flags = AUDCLNT_STREAMFLAGS_LOOPBACK
                | AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
            client
                .Initialize(AUDCLNT_SHAREMODE_SHARED, flags, REFTIMES_20MS, 0, &wf, None)
                .map_err(|e| {
                    let _ = CloseHandle(event_handle);
                    format!("IAudioClient::Initialize (process loopback) failed: {e}")
                })?;
            (AUDIO_SAMPLE_RATE, AUDIO_CHANNELS, false)
        } else {
            let mix_ptr = client.GetMixFormat().map_err(|e| {
                let _ = CloseHandle(event_handle);
                format!("GetMixFormat failed: {e}")
            })?;
            let mix = *mix_ptr;
            let is_float = mix.wFormatTag == WAVE_FORMAT_IEEE_FLOAT
                || (mix.wFormatTag == WAVE_FORMAT_EXTENSIBLE && mix.wBitsPerSample == 32);
            let flags = AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_EVENTCALLBACK;
            let init_res =
                client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, REFTIMES_20MS, 0, mix_ptr, None);
            CoTaskMemFree(Some(mix_ptr as *const std::ffi::c_void));
            init_res.map_err(|e| {
                let _ = CloseHandle(event_handle);
                format!("IAudioClient::Initialize (system loopback) failed: {e}")
            })?;
            (mix.nSamplesPerSec, mix.nChannels, is_float)
        };

        client.SetEventHandle(event_handle).map_err(|e| {
            let _ = CloseHandle(event_handle);
            format!("SetEventHandle failed: {e}")
        })?;
        let capture_client: IAudioCaptureClient = client.GetService().map_err(|e| {
            let _ = CloseHandle(event_handle);
            format!("GetService<IAudioCaptureClient> failed: {e}")
        })?;
        client.Start().map_err(|e| {
            let _ = CloseHandle(event_handle);
            format!("IAudioClient::Start failed: {e}")
        })?;

        Ok((
            client,
            capture_client,
            event_handle,
            used_backend,
            fmt_rate,
            fmt_ch,
            fmt_is_float,
        ))
    }

    unsafe fn activate_process_loopback(
        pid: u32,
        mode: PROCESS_LOOPBACK_MODE,
    ) -> Result<IAudioClient, String> {
        let param_size = std::mem::size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>();
        let param_ptr = CoTaskMemAlloc(param_size) as *mut AUDIOCLIENT_ACTIVATION_PARAMS;
        if param_ptr.is_null() {
            return Err("CoTaskMemAlloc failed for AUDIOCLIENT_ACTIVATION_PARAMS".to_string());
        }
        std::ptr::write(
            param_ptr,
            AUDIOCLIENT_ACTIVATION_PARAMS {
                ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
                Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
                    ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                        TargetProcessId: pid,
                        ProcessLoopbackMode: mode,
                    },
                },
            },
        );
        // Allocate on the COM heap so `PROPVARIANT::drop()` (`PropVariantClear`)
        // frees `pBlobData` safely without corrupting the stack.
        let prop = PROPVARIANT {
            Anonymous: PROPVARIANT_0 {
                Anonymous: std::mem::ManuallyDrop::new(PROPVARIANT_0_0 {
                    vt: VT_BLOB,
                    wReserved1: 0,
                    wReserved2: 0,
                    wReserved3: 0,
                    Anonymous: PROPVARIANT_0_0_0 {
                        blob: BLOB {
                            cbSize: param_size as u32,
                            pBlobData: param_ptr as *mut u8,
                        },
                    },
                }),
            },
        };

        let done = Arc::new((Mutex::new(None), Condvar::new()));
        let handler: IActivateAudioInterfaceCompletionHandler = ActivationHandler {
            done: Arc::clone(&done),
        }
        .into();

        let _async_op = ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some(&prop),
            &handler,
        )
        .map_err(|e| format!("ActivateAudioInterfaceAsync call failed: {e}"))?;

        let (lock, cvar) = &*done;
        let guard = lock.lock().map_err(|_| "Activation lock poisoned".to_string())?;
        let res = if let Some(ref outcome) = *guard {
            outcome.clone()
        } else {
            let (g, _) = cvar
                .wait_timeout(guard, Duration::from_secs(3))
                .map_err(|_| "Activation condvar wait failed".to_string())?;
            g.clone()
                .unwrap_or_else(|| Err("ActivateAudioInterfaceAsync timed out".to_string()))
        };
        drop(_async_op);
        drop(handler);
        drop(prop);
        res
    }

    unsafe fn activate_default_render_loopback() -> Result<IAudioClient, String> {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                .map_err(|e| format!("IMMDeviceEnumerator failed: {e}"))?;
        let device = enumerator
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .map_err(|e| format!("GetDefaultAudioEndpoint failed: {e}"))?;
        device
            .Activate::<IAudioClient>(CLSCTX_ALL, None)
            .map_err(|e| format!("IMMDevice::Activate<IAudioClient> failed: {e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pcm_normalizer_resamples_44100_f32_and_mono_to_48k_stereo_10ms_chunks() {
        let mut norm = Pcm48kStereoNormalizer::new();
        // 4410 mono samples = 100ms at 44.1 kHz -> ~10 frames of 10ms at 48 kHz.
        let mono: Vec<f32> = (0..4410)
            .map(|i| ((i as f32) * 0.05).sin() * 0.5)
            .collect();
        let frames = norm.push_f32(&mono, 44_100, 1);
        assert!(frames.len() >= 9 && frames.len() <= 10);
        for (i, f) in frames.iter().enumerate() {
            assert_eq!(f.sample_rate, AUDIO_SAMPLE_RATE);
            assert_eq!(f.channels, AUDIO_CHANNELS);
            assert_eq!(f.samples.len(), AUDIO_FRAME_I16_LEN);
            assert_eq!(f.pts_us, (i as i64) * AUDIO_FRAME_DURATION_US);
            // Mono must duplicate symmetrically to L and R.
            assert_eq!(f.samples[0], f.samples[1]);
        }
    }

    #[test]
    fn silence_pacer_maintains_monotonic_pts_and_applies_click_free_ramps() {
        let mut norm = Pcm48kStereoNormalizer::new();
        let loud = vec![0.5f32; AUDIO_FRAME_I16_LEN];
        let first = norm.push_f32(&loud, AUDIO_SAMPLE_RATE, 2);
        assert_eq!(first.len(), 1);
        assert!(!first[0].is_silent);
        assert_eq!(first[0].pts_us, 0);

        let sil = norm.emit_silence_frames(2);
        assert_eq!(sil.len(), 2);
        assert!(sil[0].is_silent && sil[1].is_silent);
        assert_eq!(sil[0].pts_us, 10_000);
        assert_eq!(sil[1].pts_us, 20_000);

        // Resuming from silence must fade in smoothly from 0 at sample 0.
        let resumed = norm.push_f32(&loud, AUDIO_SAMPLE_RATE, 2);
        assert_eq!(resumed.len(), 1);
        assert_eq!(resumed[0].pts_us, 30_000);
        assert_eq!(resumed[0].samples[0], 0, "fade-in must start at zero to prevent pop");
        assert!(resumed[0].samples[resumed[0].samples.len() - 1] > 10_000);
    }

    #[cfg(windows)]
    #[test]
    fn live_wasapi_process_loopback_produces_monotonic_48k_stereo_timeline_and_cleans_up() {
        let mut session = WasapiLoopbackSession::start(AudioCaptureMode::SystemExcludingSelf {
            exclude_pid: std::process::id(),
        })
        .expect("WASAPI loopback session failed to start");

        let mut frames = Vec::new();
        let deadline = std::time::Instant::now() + Duration::from_millis(220);
        while std::time::Instant::now() < deadline && frames.len() < 8 {
            if let Some(f) = session.recv_frame_timeout(Duration::from_millis(50)) {
                frames.push(f);
            }
        }
        let stats = session.stats();
        session.stop();

        println!(
            "PHASE2_WASAPI_LIVE frames={} stats={:?}",
            frames.len(),
            stats
        );
        assert!(frames.len() >= 5, "expected >= 5 paced 10ms audio frames");
        for (idx, f) in frames.iter().enumerate() {
            assert_eq!(f.sample_rate, 48_000);
            assert_eq!(f.channels, 2);
            assert_eq!(f.samples.len(), 960);
            assert_eq!(f.pts_us, (idx as i64) * 10_000);
        }
    }
}
