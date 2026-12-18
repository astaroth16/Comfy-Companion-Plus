use crate::state::AppState;
use serde::Serialize;
use std::f32::consts::PI;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use windows::Win32::Media::Audio::{
    eConsole, eMultimedia, eRender, IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator,
    MMDeviceEnumerator, AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMFLAGS_LOOPBACK, WAVEFORMATEX, WAVEFORMATEXTENSIBLE,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    COINIT_MULTITHREADED,
};

const FFT_SIZE: usize = 512;
const NUM_BANDS: usize = 16;
const WAVE_POINTS: usize = 32;
const WAVE_FORMAT_PCM_TAG: u16 = 1;
const WAVE_FORMAT_IEEE_FLOAT_TAG: u16 = 3;
const WAVE_FORMAT_EXTENSIBLE_TAG: u16 = 0xFFFE;

#[derive(Debug, Clone, Default, Serialize)]
pub struct AudioFrame {
    pub a: bool,
    pub l: u8,
    pub b: [u8; NUM_BANDS],
    pub w: [i8; WAVE_POINTS],
    #[serde(skip_serializing_if = "String::is_empty")]
    pub diag: String,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn hann_window() -> &'static [f32; FFT_SIZE] {
    static HANN: OnceLock<[f32; FFT_SIZE]> = OnceLock::new();
    HANN.get_or_init(|| {
        let mut w = [0.0f32; FFT_SIZE];
        for (i, slot) in w.iter_mut().enumerate() {
            *slot = 0.5 * (1.0 - (2.0 * PI * i as f32 / (FFT_SIZE - 1) as f32).cos());
        }
        w
    })
}

type BandRanges = [(usize, usize, f32); NUM_BANDS];

fn band_ranges_for(sample_rate: f32) -> BandRanges {
    let half_n = FFT_SIZE / 2;
    let bin_hz = sample_rate / (FFT_SIZE as f32);
    let min_hz = 55.0f32;
    let max_hz = (sample_rate * 0.44).min(14_000.0).max(4_000.0);
    let mut ranges = [(1usize, 1usize, 1.0f32); NUM_BANDS];
    for (band, slot) in ranges.iter_mut().enumerate() {
        let t0 = band as f32 / NUM_BANDS as f32;
        let t1 = (band + 1) as f32 / NUM_BANDS as f32;
        let f0 = min_hz * (max_hz / min_hz).powf(t0);
        let f1 = min_hz * (max_hz / min_hz).powf(t1);
        let bin_f0 = (f0 / bin_hz).max(1.0);
        let bin_f1 = (f1 / bin_hz).max(bin_f0 + 0.35);
        let idx_start = (bin_f0.floor() as usize).clamp(1, half_n - 1);
        let idx_end = (bin_f1.ceil() as usize).clamp(idx_start, half_n - 1);
        let tilt = 1.0 + (band as f32 / NUM_BANDS as f32) * 1.45;
        *slot = (idx_start, idx_end, tilt);
    }
    ranges
}

pub struct AudioVizGuard {
    viz: Arc<AudioViz>,
}

impl Drop for AudioVizGuard {
    fn drop(&mut self) {
        self.viz.active_listeners.fetch_sub(1, Ordering::AcqRel);
    }
}

pub struct AudioViz {
    inner: Mutex<(u64, AudioFrame)>,
    last_diag: Mutex<String>,
    active_listeners: AtomicUsize,
    last_http_poll_ms: AtomicU64,
}

impl AudioViz {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new((0, AudioFrame::default())),
            last_diag: Mutex::new(String::from("idle: sin clientes")),
            active_listeners: AtomicUsize::new(0),
            last_http_poll_ms: AtomicU64::new(0),
        }
    }

    pub fn subscribe(self: &Arc<Self>) -> AudioVizGuard {
        self.active_listeners.fetch_add(1, Ordering::AcqRel);
        AudioVizGuard {
            viz: Arc::clone(self),
        }
    }

    pub fn mark_http_poll(&self) {
        self.last_http_poll_ms.store(now_ms(), Ordering::Release);
    }

    pub fn has_consumers(&self) -> bool {
        if self.active_listeners.load(Ordering::Acquire) > 0 {
            return true;
        }
        let last = self.last_http_poll_ms.load(Ordering::Acquire);
        last > 0 && now_ms().saturating_sub(last) < 5_000
    }

    pub fn latest_frame(&self) -> AudioFrame {
        let mut frame = self
            .inner
            .lock()
            .map(|g| g.1.clone())
            .unwrap_or_default();
        if frame.diag.is_empty() {
            if let Ok(d) = self.last_diag.lock() {
                frame.diag = d.clone();
            }
        }
        frame
    }

    pub fn latest_with_seq(&self) -> (u64, AudioFrame) {
        match self.inner.lock() {
            Ok(g) => (g.0, g.1.clone()),
            Err(_) => (0, AudioFrame::default()),
        }
    }

    fn set_diag(&self, diag: String) {
        if let Ok(mut g) = self.last_diag.lock() {
            *g = diag;
        }
    }

    fn publish(&self, frame: AudioFrame) {
        if let Ok(mut g) = self.inner.lock() {
            g.0 = g.0.wrapping_add(1);
            g.1 = frame;
        }
    }

    pub fn spawn(self: &Arc<Self>, state: Arc<AppState>) {
        let viz = Arc::clone(self);
        thread::Builder::new()
            .name("nowbar-audio-viz".to_string())
            .spawn(move || {
                unsafe {
                    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                }
                run_capture_loop(&viz, &state);
                unsafe {
                    CoUninitialize();
                }
            })
            .expect("Failed to spawn audio visualizer thread");
    }
}

#[derive(Clone, Copy)]
struct SampleFormat {
    channels: usize,
    sample_rate: f32,
    bits_per_sample: u16,
    is_float: bool,
    is_pcm: bool,
}

unsafe fn parse_mix_format(mix_ptr: *const WAVEFORMATEX) -> SampleFormat {
    let wf = std::ptr::read_unaligned(mix_ptr);
    let tag = wf.wFormatTag;
    let channels = (wf.nChannels as usize).max(1);
    let sample_rate = (wf.nSamplesPerSec as f32).max(8000.0);
    let bits = wf.wBitsPerSample;

    if tag == WAVE_FORMAT_EXTENSIBLE_TAG {
        let wfe = std::ptr::read_unaligned(mix_ptr as *const WAVEFORMATEXTENSIBLE);
        let sub_tag = std::ptr::addr_of!(wfe.SubFormat).read_unaligned().data1;
        SampleFormat {
            channels,
            sample_rate,
            bits_per_sample: bits,
            is_float: sub_tag == WAVE_FORMAT_IEEE_FLOAT_TAG as u32,
            is_pcm: sub_tag == WAVE_FORMAT_PCM_TAG as u32,
        }
    } else {
        SampleFormat {
            channels,
            sample_rate,
            bits_per_sample: bits,
            is_float: tag == WAVE_FORMAT_IEEE_FLOAT_TAG,
            is_pcm: tag == WAVE_FORMAT_PCM_TAG,
        }
    }
}

struct LoopbackSession {
    audio_client: IAudioClient,
    capture_client: IAudioCaptureClient,
    format: SampleFormat,
    diag: String,
}

impl Drop for LoopbackSession {
    fn drop(&mut self) {
        unsafe {
            let _ = self.audio_client.Stop();
        }
    }
}

unsafe fn open_loopback_session() -> windows::core::Result<LoopbackSession> {
    let enumerator: IMMDeviceEnumerator =
        CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
    let device = enumerator
        .GetDefaultAudioEndpoint(eRender, eMultimedia)
        .or_else(|_| enumerator.GetDefaultAudioEndpoint(eRender, eConsole))?;
    let audio_client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;

    let mix_ptr = audio_client.GetMixFormat()?;
    if mix_ptr.is_null() {
        return Err(windows::core::Error::from_win32());
    }

    let format = parse_mix_format(mix_ptr);
    let fmt_tag = if format.is_float {
        "f32"
    } else if format.is_pcm {
        "pcm"
    } else {
        "other"
    };
    let diag = format!(
        "ok: {}Hz {}ch {}bit {}",
        format.sample_rate.round() as u32,
        format.channels,
        format.bits_per_sample,
        fmt_tag
    );

    // 100 ms shared loopback buffer (in 100ns units)
    let init_res = audio_client.Initialize(
        AUDCLNT_SHAREMODE_SHARED,
        AUDCLNT_STREAMFLAGS_LOOPBACK,
        1_000_000,
        0,
        mix_ptr,
        None,
    );
    CoTaskMemFree(Some(mix_ptr as *const c_void));
    init_res?;

    let capture_client: IAudioCaptureClient = audio_client.GetService()?;
    audio_client.Start()?;

    Ok(LoopbackSession {
        audio_client,
        capture_client,
        format,
        diag,
    })
}

fn push_mono_sample(ring: &mut [f32; FFT_SIZE], ring_pos: &mut usize, sample: f32) {
    ring[*ring_pos] = sample;
    *ring_pos = (*ring_pos + 1) % FFT_SIZE;
}

unsafe fn drain_packets(
    session: &LoopbackSession,
    ring: &mut [f32; FFT_SIZE],
    ring_pos: &mut usize,
) -> windows::core::Result<bool> {
    let mut got_frames = false;
    let ch = session.format.channels;

    loop {
        let packet_len = session.capture_client.GetNextPacketSize()?;
        if packet_len == 0 {
            break;
        }

        let mut data_ptr: *mut u8 = std::ptr::null_mut();
        let mut num_frames: u32 = 0;
        let mut flags: u32 = 0;

        session.capture_client.GetBuffer(
            &mut data_ptr,
            &mut num_frames,
            &mut flags,
            None,
            None,
        )?;

        got_frames = true;
        let n_frames = num_frames as usize;
        let is_silent = (flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)) != 0 || data_ptr.is_null();

        if is_silent {
            let zero_count = n_frames.min(FFT_SIZE);
            for _ in 0..zero_count {
                push_mono_sample(ring, ring_pos, 0.0);
            }
        } else if session.format.is_float && session.format.bits_per_sample == 32 {
            let floats = std::slice::from_raw_parts(data_ptr as *const f32, n_frames * ch);
            for frame in floats.chunks_exact(ch) {
                let sum: f32 = frame.iter().copied().sum();
                push_mono_sample(ring, ring_pos, (sum / ch as f32).clamp(-1.0, 1.0));
            }
        } else if session.format.is_pcm && session.format.bits_per_sample == 16 {
            let ints = std::slice::from_raw_parts(data_ptr as *const i16, n_frames * ch);
            for frame in ints.chunks_exact(ch) {
                let sum: f32 = frame.iter().map(|&v| v as f32 / 32768.0).sum();
                push_mono_sample(ring, ring_pos, (sum / ch as f32).clamp(-1.0, 1.0));
            }
        } else if session.format.is_pcm && session.format.bits_per_sample == 32 {
            let ints = std::slice::from_raw_parts(data_ptr as *const i32, n_frames * ch);
            for frame in ints.chunks_exact(ch) {
                let sum: f32 = frame.iter().map(|&v| v as f32 / 2_147_483_648.0).sum();
                push_mono_sample(ring, ring_pos, (sum / ch as f32).clamp(-1.0, 1.0));
            }
        }

        session.capture_client.ReleaseBuffer(num_frames)?;
    }

    Ok(got_frames)
}

fn run_capture_loop(viz: &AudioViz, state: &AppState) {
    let mut session: Option<LoopbackSession> = None;
    let mut ring = [0.0f32; FFT_SIZE];
    let mut ring_pos: usize = 0;
    let mut prev_bands = [0.0f32; NUM_BANDS];
    let mut auto_gain = 1.6f32;
    let mut silent_ticks: u32 = 0;
    let mut cached_sr: u32 = 0;
    let mut cached_ranges = band_ranges_for(48_000.0);

    while !state.is_shutdown() {
        if !viz.has_consumers() {
            if session.is_some() {
                session = None;
                ring.fill(0.0);
                ring_pos = 0;
                prev_bands.fill(0.0);
                silent_ticks = 0;
                viz.set_diag("idle: sin clientes".to_string());
                viz.publish(AudioFrame::default());
            }
            thread::sleep(Duration::from_millis(250));
            continue;
        }

        if session.is_none() {
            match unsafe { open_loopback_session() } {
                Ok(s) => {
                    viz.set_diag(s.diag.clone());
                    cached_sr = s.format.sample_rate.round() as u32;
                    cached_ranges = band_ranges_for(s.format.sample_rate);
                    session = Some(s);
                    silent_ticks = 0;
                }
                Err(err) => {
                    let diag = format!("open_err: {err}");
                    viz.set_diag(diag.clone());
                    let mut frame = AudioFrame::default();
                    frame.diag = diag;
                    viz.publish(frame);
                    thread::sleep(Duration::from_millis(1500));
                    continue;
                }
            }
        }

        let Some(sess) = session.as_ref() else {
            continue;
        };

        let sample_rate = sess.format.sample_rate;
        let sr_key = sample_rate.round() as u32;
        if sr_key != cached_sr {
            cached_sr = sr_key;
            cached_ranges = band_ranges_for(sample_rate);
        }

        match unsafe { drain_packets(sess, &mut ring, &mut ring_pos) } {
            Ok(got_frames) => {
                if !got_frames {
                    silent_ticks = silent_ticks.saturating_add(1);
                    if silent_ticks >= 3 {
                        for _ in 0..64 {
                            push_mono_sample(&mut ring, &mut ring_pos, 0.0);
                        }
                    }
                } else {
                    silent_ticks = 0;
                }

                let mut ordered = [0.0f32; FFT_SIZE];
                let first_len = FFT_SIZE - ring_pos;
                ordered[..first_len].copy_from_slice(&ring[ring_pos..]);
                if ring_pos > 0 {
                    ordered[first_len..].copy_from_slice(&ring[..ring_pos]);
                }

                let frame = compute_spectrum_and_wave_cached(
                    &ordered,
                    &cached_ranges,
                    &mut prev_bands,
                    &mut auto_gain,
                );
                viz.publish(frame);
            }
            Err(err) => {
                // Default audio device changed or disconnected; reopen cleanly
                session = None;
                ring.fill(0.0);
                prev_bands.fill(0.0);
                let diag = format!("drain_err: {err}");
                viz.set_diag(diag.clone());
                let mut frame = AudioFrame::default();
                frame.diag = diag;
                viz.publish(frame);
                thread::sleep(Duration::from_millis(500));
                continue;
            }
        }

        thread::sleep(Duration::from_millis(28));
    }
}

/// In-place Radix-2 Cooley-Tukey FFT on `N = FFT_SIZE` points.
fn fft_in_place(re: &mut [f32; FFT_SIZE], im: &mut [f32; FFT_SIZE]) {
    let n = FFT_SIZE;
    let mut j = 0usize;
    for i in 1..n {
        let mut bit = n >> 1;
        while (j & bit) != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }

    let mut len = 2usize;
    while len <= n {
        let half = len / 2;
        let angle_step = -2.0 * PI / (len as f32);
        let (w_sin, w_cos) = angle_step.sin_cos();

        let mut start = 0usize;
        while start < n {
            let mut wr = 1.0f32;
            let mut wi = 0.0f32;
            for k in 0..half {
                let even = start + k;
                let odd = even + half;
                let tr = wr * re[odd] - wi * im[odd];
                let ti = wr * im[odd] + wi * re[odd];

                re[odd] = re[even] - tr;
                im[odd] = im[even] - ti;
                re[even] += tr;
                im[even] += ti;

                let next_wr = wr * w_cos - wi * w_sin;
                wi = wr * w_sin + wi * w_cos;
                wr = next_wr;
            }
            start += len;
        }
        len <<= 1;
    }
}

#[cfg_attr(not(test), allow(dead_code))]
pub fn compute_spectrum_and_wave(
    samples: &[f32; FFT_SIZE],
    sample_rate: f32,
    prev_bands: &mut [f32; NUM_BANDS],
    auto_gain: &mut f32,
) -> AudioFrame {
    let ranges = band_ranges_for(sample_rate);
    compute_spectrum_and_wave_cached(samples, &ranges, prev_bands, auto_gain)
}

fn compute_spectrum_and_wave_cached(
    samples: &[f32; FFT_SIZE],
    ranges: &BandRanges,
    prev_bands: &mut [f32; NUM_BANDS],
    auto_gain: &mut f32,
) -> AudioFrame {
    let mut sum_sq = 0.0f32;
    let mut peak = 0.0f32;
    for &s in samples {
        sum_sq += s * s;
        let abs = s.abs();
        if abs > peak {
            peak = abs;
        }
    }
    let rms = (sum_sq / FFT_SIZE as f32).sqrt();
    let is_active = rms > 0.0004 || peak > 0.0012;

    if !is_active {
        let mut frame = AudioFrame::default();
        let mut any_residual = false;
        for i in 0..NUM_BANDS {
            prev_bands[i] *= 0.72;
            if prev_bands[i] < 1.0 {
                prev_bands[i] = 0.0;
            } else {
                any_residual = true;
            }
            frame.b[i] = prev_bands[i].round().clamp(0.0, 100.0) as u8;
        }
        *auto_gain = (*auto_gain * 0.995).max(1.6);
        frame.a = any_residual;
        frame.l = 0;
        return frame;
    }

    // Smooth AGC to adapt nicely to quiet YouTube/Spotify tracks without amplifying silence
    let desired_gain = (0.42 / rms.max(0.015)).clamp(1.2, 8.5);
    *auto_gain = *auto_gain * 0.92 + desired_gain * 0.08;

    let hann = hann_window();
    let mut re = [0.0f32; FFT_SIZE];
    let mut im = [0.0f32; FFT_SIZE];
    for i in 0..FFT_SIZE {
        re[i] = samples[i] * hann[i];
    }
    fft_in_place(&mut re, &mut im);

    let mut bands = [0u8; NUM_BANDS];
    for band in 0..NUM_BANDS {
        let (idx_start, idx_end, tilt) = ranges[band];

        let mut energy = 0.0f32;
        let mut count = 0.0f32;
        for bin in idx_start..=idx_end {
            let mag = (re[bin] * re[bin] + im[bin] * im[bin]).sqrt() / (FFT_SIZE as f32 * 0.35);
            energy += mag;
            count += 1.0;
        }
        let avg_mag = if count > 0.0 { energy / count } else { 0.0 };

        let scaled = (avg_mag * *auto_gain * tilt).powf(0.62) * 118.0;
        let target = scaled.clamp(0.0, 100.0);

        let prev = prev_bands[band];
        let smoothed = if target >= prev {
            prev * 0.35 + target * 0.65
        } else {
            prev * 0.72 + target * 0.28
        };
        prev_bands[band] = smoothed;
        bands[band] = smoothed.round().clamp(0.0, 100.0) as u8;
    }

    // Extract 32 recent waveform points normalized gently for clean curve drawing
    let mut wave = [0i8; WAVE_POINTS];
    let wave_start = FFT_SIZE - WAVE_POINTS * 4;
    for i in 0..WAVE_POINTS {
        let base = wave_start + i * 4;
        let avg = (samples[base] + samples[base + 1] + samples[base + 2] + samples[base + 3]) * 0.25;
        let v = (avg * (*auto_gain * 0.85) * 100.0).round().clamp(-100.0, 100.0);
        wave[i] = v as i8;
    }

    let level = ((rms * *auto_gain * 135.0).min(100.0)).round() as u8;

    AudioFrame {
        a: true,
        l: level.max(4),
        b: bands,
        w: wave,
        diag: String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_fft_detects_sine_wave_and_silence() {
        let silence = [0.0f32; FFT_SIZE];
        let mut prev = [0.0f32; NUM_BANDS];
        let mut gain = 2.0f32;

        let silent_frame = compute_spectrum_and_wave(&silence, 48_000.0, &mut prev, &mut gain);
        assert!(!silent_frame.a);
        assert_eq!(silent_frame.l, 0);
        assert!(silent_frame.b.iter().all(|&x| x == 0));

        let mut sine = [0.0f32; FFT_SIZE];
        for (i, sample) in sine.iter_mut().enumerate() {
            *sample = 0.45 * (2.0 * PI * 440.0 * (i as f32) / 48_000.0).sin();
        }
        let active_frame = compute_spectrum_and_wave(&sine, 48_000.0, &mut prev, &mut gain);
        assert!(active_frame.a);
        assert!(active_frame.l > 20);
        assert!(active_frame.b.iter().any(|&x| x > 40));
        assert!(active_frame.w.iter().any(|&x| x.abs() > 10));
    }
}
