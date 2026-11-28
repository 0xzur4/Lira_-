//! Full-duplex 16 kHz PCM audio capture/playback, lock-free ring buffering,
//! Two-Path NLMS Acoustic Echo Cancellation (AEC), PipeWire Linux backend,
//! and crash-free microphone hotplug recovery (Section 4.6 & Step 6).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use lirai_proto::VoiceEvent;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::sync::{broadcast, mpsc};

/// Standard Lirai voice pipeline sample rate (`16 kHz` mono).
pub const SAMPLE_RATE_HZ: u32 = 16_000;

/// Standard real-time framing duration (`10 ms`).
pub const FRAME_DURATION_MS: u32 = 10;

/// Exact PCM sample count per `10 ms` mono frame at `16 kHz` (`160` samples).
pub const FRAME_SAMPLES: usize = (SAMPLE_RATE_HZ as usize * FRAME_DURATION_MS as usize) / 1_000;

/// Byte length of one `10 ms` `s16le` mono PCM frame (`320` bytes).
pub const FRAME_BYTES_S16LE: usize = FRAME_SAMPLES * std::mem::size_of::<i16>();

/// Keyboard shortcut surfaced when falling back to text input (Section 4.6).
pub const TEXT_FALLBACK_SHORTCUT: &str = "Super+Space";

/// Errors produced by the audio transport, ring buffer, and PipeWire backend.
#[derive(Debug, Error)]
pub enum AudioError {
    #[error("audio device '{0}' not found")]
    DeviceNotFound(String),

    #[error("no microphone input devices available; transitioned to text fallback")]
    NoInputDevice,

    #[error("PipeWire runtime unavailable: {0}")]
    BackendUnavailable(String),

    #[error("audio stream I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Returns current UNIX epoch time in milliseconds.
#[must_use]
pub fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// One mono `16 kHz` PCM audio frame (`10 ms` = `160` normalized `f32` samples in `[-1.0, 1.0]`).
#[derive(Debug, Clone, PartialEq)]
pub struct PcmFrame {
    pub samples: Vec<f32>,
    pub seq: u64,
    pub timestamp_ms: u64,
}

impl PcmFrame {
    /// Creates a new PCM frame from normalized `f32` samples.
    #[must_use]
    pub fn new(samples: Vec<f32>, seq: u64, timestamp_ms: u64) -> Self {
        Self {
            samples,
            seq,
            timestamp_ms,
        }
    }

    /// Creates a `10 ms` (`160`-sample) silent frame.
    #[must_use]
    pub fn silence(seq: u64, timestamp_ms: u64) -> Self {
        Self {
            samples: vec![0.0; FRAME_SAMPLES],
            seq,
            timestamp_ms,
        }
    }

    /// Decodes little-endian signed 16-bit PCM bytes (`s16le`) into a normalized [`PcmFrame`].
    #[must_use]
    pub fn from_s16le_bytes(bytes: &[u8], seq: u64, timestamp_ms: u64) -> Self {
        let mut samples = Vec::with_capacity(bytes.len() / 2);
        for chunk in bytes.chunks_exact(2) {
            let s = i16::from_le_bytes([chunk[0], chunk[1]]);
            samples.push(f32::from(s) / 32_768.0);
        }
        Self {
            samples,
            seq,
            timestamp_ms,
        }
    }

    /// Converts signed 16-bit PCM samples into a normalized [`PcmFrame`].
    #[must_use]
    pub fn from_i16_slice(pcm: &[i16], seq: u64, timestamp_ms: u64) -> Self {
        let samples = pcm.iter().map(|&s| f32::from(s) / 32_768.0).collect();
        Self {
            samples,
            seq,
            timestamp_ms,
        }
    }

    /// Encodes normalized `f32` samples into signed 16-bit PCM (`i16`) with clamping.
    #[must_use]
    pub fn to_i16_vec(&self) -> Vec<i16> {
        self.samples
            .iter()
            .map(|&s| {
                let clamped = s.clamp(-1.0, 1.0);
                (clamped * 32_767.0).round() as i16
            })
            .collect()
    }

    /// Encodes normalized `f32` samples into little-endian `s16le` bytes for PipeWire `pw-play`.
    #[must_use]
    pub fn to_s16le_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.samples.len() * 2);
        for &s in &self.samples {
            let v = (s.clamp(-1.0, 1.0) * 32_767.0).round() as i16;
            out.extend_from_slice(&v.to_le_bytes());
        }
        out
    }

    /// Computes mean squared energy of the frame.
    #[must_use]
    pub fn energy(&self) -> f32 {
        if self.samples.is_empty() {
            return 0.0;
        }
        let sum_sq: f32 = self.samples.iter().map(|&s| s * s).sum();
        sum_sq / self.samples.len() as f32
    }

    /// Computes root-mean-square (RMS) amplitude of the frame.
    #[must_use]
    pub fn rms(&self) -> f32 {
        self.energy().sqrt()
    }

    /// Computes peak absolute amplitude of the frame.
    #[must_use]
    pub fn peak(&self) -> f32 {
        self.samples
            .iter()
            .fold(0.0_f32, |acc, &s| acc.max(s.abs()))
    }
}

/// Zero-`unsafe` bounded lock-free single-producer / single-consumer ring buffer for `f32` PCM samples.
///
/// Uses `AtomicU32` bit storage (`f32::to_bits`) and `Acquire`/`Release` head/tail cursors
/// so real-time audio capture/playback threads never block on locks.
pub struct LockFreePcmRing {
    slots: Box<[AtomicU32]>,
    mask: usize,
    capacity: usize,
    read_idx: AtomicUsize,
    write_idx: AtomicUsize,
    dropped_samples: AtomicU64,
}

impl LockFreePcmRing {
    /// Creates a bounded lock-free ring buffer rounded up to the next power of two.
    #[must_use]
    pub fn with_capacity(min_capacity: usize) -> Self {
        let cap = min_capacity.max(FRAME_SAMPLES).next_power_of_two();
        let mut vec = Vec::with_capacity(cap);
        for _ in 0..cap {
            vec.push(AtomicU32::new(0));
        }
        Self {
            slots: vec.into_boxed_slice(),
            mask: cap - 1,
            capacity: cap,
            read_idx: AtomicUsize::new(0),
            write_idx: AtomicUsize::new(0),
            dropped_samples: AtomicU64::new(0),
        }
    }

    /// Usable capacity in samples (`capacity - 1` to distinguish full vs empty).
    #[must_use]
    pub const fn capacity(&self) -> usize {
        self.capacity - 1
    }

    /// Number of samples currently buffered for reading.
    #[must_use]
    pub fn len(&self) -> usize {
        let w = self.write_idx.load(Ordering::Acquire);
        let r = self.read_idx.load(Ordering::Acquire);
        w.wrapping_sub(r)
    }

    /// Returns true if no samples are currently buffered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Total samples dropped due to ring overflow.
    #[must_use]
    pub fn dropped_samples(&self) -> u64 {
        self.dropped_samples.load(Ordering::Relaxed)
    }

    /// Pushes as many samples as fit without blocking; returns count pushed.
    pub fn push_slice(&self, samples: &[f32]) -> usize {
        let r = self.read_idx.load(Ordering::Acquire);
        let mut w = self.write_idx.load(Ordering::Relaxed);
        let avail = self.capacity().saturating_sub(w.wrapping_sub(r));
        let to_write = samples.len().min(avail);

        for &sample in &samples[..to_write] {
            self.slots[w & self.mask].store(sample.to_bits(), Ordering::Relaxed);
            w = w.wrapping_add(1);
        }
        self.write_idx.store(w, Ordering::Release);

        if to_write < samples.len() {
            self.dropped_samples
                .fetch_add((samples.len() - to_write) as u64, Ordering::Relaxed);
        }
        to_write
    }

    /// Pops up to `out.len()` samples without blocking; returns count popped.
    pub fn pop_slice(&self, out: &mut [f32]) -> usize {
        let w = self.write_idx.load(Ordering::Acquire);
        let mut r = self.read_idx.load(Ordering::Relaxed);
        let avail = w.wrapping_sub(r);
        let to_read = out.len().min(avail);

        for dst in &mut out[..to_read] {
            let bits = self.slots[r & self.mask].load(Ordering::Relaxed);
            *dst = f32::from_bits(bits);
            r = r.wrapping_add(1);
        }
        self.read_idx.store(r, Ordering::Release);
        to_read
    }

    /// Discards all currently queued samples immediately. Returns sample count cleared.
    pub fn flush(&self) -> usize {
        let w = self.write_idx.load(Ordering::Acquire);
        let r = self.read_idx.swap(w, Ordering::AcqRel);
        w.wrapping_sub(r)
    }
}

/// Bounded speaker playback queue with generation-tagged instant Barge-In flush (`< 1 ms`)
/// and synchronized far-end reference history for AEC.
#[derive(Clone)]
pub struct SpeakerPlaybackBuffer {
    inner: Arc<Mutex<PlaybackQueueInner>>,
    max_frames: usize,
    speaking: Arc<AtomicBool>,
    flush_epoch: Arc<AtomicU64>,
}

struct PlaybackQueueInner {
    pending_frames: VecDeque<(u64, PcmFrame)>,
    reference_frames: VecDeque<PcmFrame>,
    total_flushed_frames: u64,
}

impl SpeakerPlaybackBuffer {
    /// Creates a bounded speaker queue (default capacity e.g. `256` frames = `2.56 s`).
    #[must_use]
    pub fn new(max_frames: usize) -> Self {
        let cap = max_frames.max(8);
        Self {
            inner: Arc::new(Mutex::new(PlaybackQueueInner {
                pending_frames: VecDeque::with_capacity(cap),
                reference_frames: VecDeque::with_capacity(cap),
                total_flushed_frames: 0,
            })),
            max_frames: cap,
            speaking: Arc::new(AtomicBool::new(false)),
            flush_epoch: Arc::new(AtomicU64::new(1)),
        }
    }

    /// Current playback generation epoch (incremented on every barge-in flush).
    #[must_use]
    pub fn current_epoch(&self) -> u64 {
        self.flush_epoch.load(Ordering::Acquire)
    }

    /// True while TTS playback frames are queued or actively being rendered to speakers.
    #[must_use]
    pub fn is_speaking(&self) -> bool {
        self.speaking.load(Ordering::Acquire)
    }

    /// Number of queued `10 ms` playback frames remaining.
    #[must_use]
    pub fn queued_frames(&self) -> usize {
        self.inner
            .lock()
            .map(|g| g.pending_frames.len())
            .unwrap_or(0)
    }

    /// Cumulative frames discarded via immediate barge-in flushes.
    #[must_use]
    pub fn total_flushed_frames(&self) -> u64 {
        self.inner
            .lock()
            .map(|g| g.total_flushed_frames)
            .unwrap_or(0)
    }

    /// Enqueues frames belonging to `epoch`. Stale epochs (post-barge-in) are dropped immediately.
    pub fn push_frames_for_epoch(&self, epoch: u64, frames: impl IntoIterator<Item = PcmFrame>) -> usize {
        if self.flush_epoch.load(Ordering::Acquire) != epoch {
            return 0;
        }
        let mut guard = match self.inner.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        if self.flush_epoch.load(Ordering::Acquire) != epoch {
            return 0;
        }
        let mut pushed = 0usize;
        for frame in frames {
            if guard.pending_frames.len() >= self.max_frames {
                guard.pending_frames.pop_front();
            }
            guard.pending_frames.push_back((epoch, frame));
            pushed += 1;
        }
        if !guard.pending_frames.is_empty() {
            self.speaking.store(true, Ordering::Release);
        }
        pushed
    }

    /// Pops the next `10 ms` frame for speaker rendering AND records it as far-end AEC reference.
    #[must_use]
    pub fn pop_next_playback_frame(&self) -> Option<PcmFrame> {
        let active_epoch = self.flush_epoch.load(Ordering::Acquire);
        let mut guard = match self.inner.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        while let Some((epoch, frame)) = guard.pending_frames.pop_front() {
            if epoch == active_epoch {
                if guard.reference_frames.len() >= self.max_frames {
                    guard.reference_frames.pop_front();
                }
                guard.reference_frames.push_back(frame.clone());
                if guard.pending_frames.is_empty() {
                    // Keep `speaking` true for one more reference frame cycle if desired,
                    // or update when queue drains:
                    self.speaking.store(false, Ordering::Release);
                }
                return Some(frame);
            }
        }
        self.speaking.store(false, Ordering::Release);
        None
    }

    /// Pops the corresponding far-end speaker reference frame for AEC (or returns silence).
    #[must_use]
    pub fn pop_aec_reference(&self, seq: u64, timestamp_ms: u64) -> PcmFrame {
        let mut guard = match self.inner.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard
            .reference_frames
            .pop_front()
            .unwrap_or_else(|| PcmFrame::silence(seq, timestamp_ms))
    }

    /// Immediately clears all pending playback and stale reference frames for `< 30 ms` Barge-In.
    ///
    /// Increments the playback epoch so any concurrent TTS producer still emitting frames
    /// for the aborted utterance has its remaining chunks discarded atomically.
    pub fn flush_immediate(&self) -> usize {
        self.flush_epoch.fetch_add(1, Ordering::AcqRel);
        self.speaking.store(false, Ordering::Release);
        let mut guard = match self.inner.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        let dropped = guard.pending_frames.len();
        guard.pending_frames.clear();
        guard.reference_frames.clear();
        guard.total_flushed_frames += dropped as u64;
        dropped
    }
}

/// Configuration for the Two-Path NLMS Acoustic Echo Canceller.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AecConfig {
    /// Adaptive FIR filter length in samples (`256` = `16 ms`, `512` = `32 ms` at `16 kHz`).
    pub filter_taps: usize,
    /// NLMS normalized step size (`0.05..=0.8`; default `0.45`).
    pub step_size: f32,
    /// Regularization constant preventing division instability on silence.
    pub regularization: f32,
    /// Minimum far-end frame power required to adapt weights.
    pub min_far_end_power: f32,
    /// Leakage factor (`~0.99995`) keeping adaptive weights bounded over hours of uptime.
    pub leakage: f32,
    /// Exponential smoothing factor for Two-Path shadow-filter power comparison.
    pub power_smoothing: f32,
}

impl Default for AecConfig {
    fn default() -> Self {
        Self {
            filter_taps: 256,
            step_size: 0.45,
            regularization: 1e-4,
            min_far_end_power: 1e-5,
            leakage: 0.999_98,
            power_smoothing: 0.96,
        }
    }
}

/// Live telemetry metrics from [`NlmsAec`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct AecTelemetry {
    /// Echo Return Loss Enhancement in decibels (`10 * log10(P_mic / P_residual)`).
    pub erle_db: f32,
    /// True when double-talk (near-end speech simultaneous with speaker playback) is detected.
    pub double_talk_active: bool,
    /// True once foreground filter achieves meaningful echo suppression (`ERLE > 6 dB`).
    pub filter_converged: bool,
    /// Total 10 ms frames processed.
    pub processed_frames: u64,
}

/// Two-Path Normalized Least Mean Squares (NLMS) Acoustic Echo Canceller.
///
/// Maintains a continuously adapting background filter (`w_bg`) and a committed
/// foreground filter (`w_fg`) that produces the echo-cancelled output. When near-end
/// user speech overlaps with speaker output (full-duplex Barge-In / double-talk),
/// the foreground filter stays locked on the acoustic echo path without diverging,
/// cancelling speaker bleed while preserving near-end speech cleanly.
pub struct NlmsAec {
    config: AecConfig,
    /// Foreground (committed) FIR echo-path model weights.
    w_fg: Vec<f32>,
    /// Background (shadow) adaptive FIR weights.
    w_bg: Vec<f32>,
    /// Circular delay line storing recent far-end reference samples.
    ref_ring: Vec<f32>,
    ref_head: usize,
    /// Running power of reference delay line (`sum x[k]^2`).
    ref_power_sum: f32,
    /// Smoothed multi-frame powers (`~50 ms` effective window) for Two-Path transfer & ERLE.
    smoothed_mic_power: f32,
    smoothed_fg_err_power: f32,
    smoothed_bg_err_power: f32,
    smoothed_fg_echo_power: f32,
    smoothed_far_power: f32,
    /// Fast (`~1 ms`) foreground residual power tracker for instant double-talk detection.
    fast_fg_err_power: f32,
    /// True once foreground filter has genuinely achieved `>= 12 dB` echo attenuation.
    fg_converged: bool,
    /// Remaining samples of double-talk hangover freeze preventing weight corruption across zero-crossings.
    dtd_hangover_samples: u32,
    double_talk_active: bool,
    processed_frames: u64,
}

impl NlmsAec {
    /// Creates a new Two-Path NLMS AEC processor.
    #[must_use]
    pub fn new(config: AecConfig) -> Self {
        let taps = config.filter_taps.max(16);
        let mut cfg = config;
        cfg.filter_taps = taps;
        Self {
            config: cfg,
            w_fg: vec![0.0; taps],
            w_bg: vec![0.0; taps],
            ref_ring: vec![0.0; taps],
            ref_head: 0,
            ref_power_sum: 0.0,
            smoothed_mic_power: 1e-6,
            smoothed_fg_err_power: 1e-6,
            smoothed_bg_err_power: 1e-6,
            smoothed_fg_echo_power: 1e-6,
            smoothed_far_power: 1e-6,
            fast_fg_err_power: 1e-6,
            fg_converged: false,
            dtd_hangover_samples: 0,
            double_talk_active: false,
            processed_frames: 0,
        }
    }

    /// Resets adaptive filter weights and delay line (e.g. after a microphone hotplug switch).
    pub fn reset(&mut self) {
        self.w_fg.fill(0.0);
        self.w_bg.fill(0.0);
        self.ref_ring.fill(0.0);
        self.ref_head = 0;
        self.ref_power_sum = 0.0;
        self.smoothed_mic_power = 1e-6;
        self.smoothed_fg_err_power = 1e-6;
        self.smoothed_bg_err_power = 1e-6;
        self.smoothed_fg_echo_power = 1e-6;
        self.smoothed_far_power = 1e-6;
        self.fast_fg_err_power = 1e-6;
        self.fg_converged = false;
        self.dtd_hangover_samples = 0;
        self.double_talk_active = false;
    }

    /// Processes a single sample pair `(mic_sample, far_end_sample)` and returns the echo-cancelled sample.
    pub fn process_sample(&mut self, mic_sample: f32, far_end_sample: f32) -> f32 {
        let taps = self.config.filter_taps;

        // Update circular reference buffer and maintain running power sum.
        let oldest = self.ref_ring[self.ref_head];
        self.ref_ring[self.ref_head] = far_end_sample;
        self.ref_power_sum =
            (self.ref_power_sum - oldest * oldest + far_end_sample * far_end_sample).max(0.0);

        let head = self.ref_head;
        self.ref_head = if head + 1 == taps { 0 } else { head + 1 };

        // Compute foreground and background echo estimates via dot product over ring.
        // Index k=0 corresponds to `head` (most recent sample), stepping backward mod taps.
        let mut y_fg = 0.0_f32;
        let mut y_bg = 0.0_f32;
        let mut idx = head;
        for k in 0..taps {
            let x_k = self.ref_ring[idx];
            y_fg += self.w_fg[k] * x_k;
            y_bg += self.w_bg[k] * x_k;
            idx = if idx == 0 { taps - 1 } else { idx - 1 };
        }

        let e_fg = mic_sample - y_fg;
        let e_bg = mic_sample - y_bg;

        // Fast (~1 ms) residual tracker for sub-millisecond double-talk onset detection.
        self.fast_fg_err_power = 0.92 * self.fast_fg_err_power + 0.08 * (e_fg * e_fg);

        let mean_ref_power = self.ref_power_sum / taps as f32;
        let far_active = mean_ref_power > self.config.min_far_end_power;

        // Double-Talk Detector (DTD):
        // Once `w_fg` has genuinely converged (`>= 12 dB` ERLE), a jump in fast foreground
        // residual power above `45%` of the estimated speaker echo power signals overlapping
        // near-end user speech. Freeze NLMS adaptation with 40 ms hangover so `w_bg` never
        // diverges on near-end speech while `w_fg` keeps cancelling speaker bleed cleanly.
        let dt_trigger = self.fg_converged
            && far_active
            && self.smoothed_fg_echo_power > 1e-5
            && self.fast_fg_err_power > 0.45 * self.smoothed_fg_echo_power;

        if dt_trigger {
            self.dtd_hangover_samples = 640; // 40 ms at 16 kHz
            self.double_talk_active = true;
        } else if self.dtd_hangover_samples > 0 {
            self.dtd_hangover_samples -= 1;
            self.double_talk_active = far_active;
        } else {
            self.double_talk_active = false;
        }

        // Adapt background filter via Normalized LMS when far-end is active and no double-talk.
        if far_active && !self.double_talk_active {
            let norm = self.ref_power_sum + self.config.regularization;
            let step = (self.config.step_size * e_bg) / norm;
            let leak = self.config.leakage;

            let mut w_idx = head;
            for k in 0..taps {
                let x_k = self.ref_ring[w_idx];
                self.w_bg[k] = (self.w_bg[k] * leak + step * x_k).clamp(-4.0, 4.0);
                w_idx = if w_idx == 0 { taps - 1 } else { w_idx - 1 };
            }
        }

        // Return foreground echo-cancelled output whenever converged or not amplifying mic.
        let out = if self.fg_converged || self.smoothed_fg_err_power <= self.smoothed_mic_power * 1.15
        {
            e_fg
        } else {
            mic_sample
        };
        out.clamp(-1.0, 1.0)
    }

    /// Processes a full `10 ms` frame pair and runs Two-Path filter transfer logic.
    #[must_use]
    pub fn process_frame(&mut self, mic: &PcmFrame, far_end: &PcmFrame) -> PcmFrame {
        let len = mic.samples.len();
        let mut out_samples = Vec::with_capacity(len);

        let mut frame_mic_sq = 0.0_f32;
        let mut frame_fg_err_sq = 0.0_f32;
        let mut frame_bg_err_sq = 0.0_f32;
        let mut frame_fg_echo_sq = 0.0_f32;
        let mut frame_far_sq = 0.0_f32;

        let taps = self.config.filter_taps;
        for i in 0..len {
            let d = mic.samples[i];
            let x = far_end.samples.get(i).copied().unwrap_or(0.0);
            let out = self.process_sample(d, x);
            out_samples.push(out);

            // Compute exact post-sample foreground/background residuals over full 10 ms frame.
            let prev_head = if self.ref_head == 0 {
                taps - 1
            } else {
                self.ref_head - 1
            };
            let mut y_fg = 0.0_f32;
            let mut y_bg = 0.0_f32;
            let mut idx = prev_head;
            for k in 0..taps {
                let x_k = self.ref_ring[idx];
                y_fg += self.w_fg[k] * x_k;
                y_bg += self.w_bg[k] * x_k;
                idx = if idx == 0 { taps - 1 } else { idx - 1 };
            }
            let e_fg = d - y_fg;
            let e_bg = d - y_bg;

            frame_mic_sq += d * d;
            frame_fg_err_sq += e_fg * e_fg;
            frame_bg_err_sq += e_bg * e_bg;
            frame_fg_echo_sq += y_fg * y_fg;
            frame_far_sq += x * x;
        }

        let inv_n = 1.0 / (len.max(1) as f32);
        // Frame-level smoothing (~50 ms effective window = 800 samples >> 256 taps) prevents
        // short-window overfitting from falsely triggering shadow-to-foreground transfer.
        let beta = (self.config.power_smoothing * 0.80).clamp(0.5, 0.90);
        let one_minus_beta = 1.0 - beta;
        self.smoothed_mic_power = beta * self.smoothed_mic_power + one_minus_beta * (frame_mic_sq * inv_n);
        self.smoothed_fg_err_power =
            beta * self.smoothed_fg_err_power + one_minus_beta * (frame_fg_err_sq * inv_n);
        self.smoothed_bg_err_power =
            beta * self.smoothed_bg_err_power + one_minus_beta * (frame_bg_err_sq * inv_n);
        self.smoothed_fg_echo_power =
            beta * self.smoothed_fg_echo_power + one_minus_beta * (frame_fg_echo_sq * inv_n);
        self.smoothed_far_power = beta * self.smoothed_far_power + one_minus_beta * (frame_far_sq * inv_n);

        // Exact reference power recomputation once per 10 ms frame prevents cumulative FP drift.
        self.ref_power_sum = self.ref_ring.iter().map(|&v| v * v).sum();

        // Two-Path commit / divergence recovery decision at frame boundary:
        if self.smoothed_far_power > self.config.min_far_end_power {
            if self.double_talk_active
                || self.smoothed_bg_err_power > self.smoothed_fg_err_power * 1.25
            {
                // Keep shadow filter synchronized with stable foreground during double-talk/divergence.
                self.w_bg.copy_from_slice(&self.w_fg);
                self.smoothed_bg_err_power = self.smoothed_fg_err_power;
            } else if self.smoothed_bg_err_power < self.smoothed_fg_err_power * 0.90
                && self.smoothed_bg_err_power < self.smoothed_mic_power * 0.85
            {
                // Background shadow filter genuinely tracks the room impulse response better.
                self.w_fg.copy_from_slice(&self.w_bg);
                self.smoothed_fg_err_power = self.smoothed_bg_err_power;
                // Mark converged once foreground achieves >= 12 dB attenuation (err < 6.3% of mic).
                if self.smoothed_mic_power > 1e-4
                    && self.smoothed_fg_err_power < 0.063 * self.smoothed_mic_power
                {
                    self.fg_converged = true;
                }
            }
        }

        self.processed_frames += 1;
        PcmFrame::new(out_samples, mic.seq, mic.timestamp_ms)
    }

    /// Returns current AEC performance metrics (ERLE in dB, double-talk state, convergence).
    #[must_use]
    pub fn telemetry(&self) -> AecTelemetry {
        let ratio = (self.smoothed_mic_power / self.smoothed_fg_err_power.max(1e-12)).max(1e-6);
        let erle_db = 10.0 * ratio.log10();
        AecTelemetry {
            erle_db,
            double_talk_active: self.double_talk_active,
            filter_converged: erle_db > 6.0,
            processed_frames: self.processed_frames,
        }
    }

    /// Computes Echo Return Loss Enhancement (ERLE) in decibels between raw mic and AEC output frames.
    #[must_use]
    pub fn compute_erle_db(mic_frames: &[PcmFrame], residual_frames: &[PcmFrame]) -> f32 {
        let mic_energy: f32 = mic_frames.iter().map(PcmFrame::energy).sum();
        let res_energy: f32 = residual_frames.iter().map(PcmFrame::energy).sum();
        let ratio = (mic_energy / res_energy.max(1e-12)).max(1e-6);
        10.0 * ratio.log10()
    }
}

/// Metadata for a discovered PipeWire / OS audio input device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioDeviceInfo {
    pub id: String,
    pub name: String,
    pub is_default: bool,
    pub available: bool,
    pub sample_rate_hz: u32,
    pub channels: u16,
}

impl AudioDeviceInfo {
    /// Convenience builder for a standard 16 kHz mono microphone descriptor.
    #[must_use]
    pub fn microphone(id: impl Into<String>, name: impl Into<String>, is_default: bool) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            is_default,
            available: true,
            sample_rate_hz: SAMPLE_RATE_HZ,
            channels: 1,
        }
    }
}

/// Active audio capture mode (supports seamless fallback to `Super+Space` text input per Section 4.6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AudioInputMode {
    Microphone {
        device_id: String,
        device_name: String,
    },
    TextFallback {
        shortcut: String,
        reason: String,
    },
}

/// Hotplug notifications emitted by PipeWire (`pw-mon` / node registry) or test harnesses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AudioDeviceEvent {
    Connected(AudioDeviceInfo),
    Disconnected {
        device_id: String,
        device_name: String,
    },
    DefaultChanged(AudioDeviceInfo),
}

/// Crash-free microphone hotplug state machine (Section 4.6).
///
/// Guarantees that unplugging the active microphone either switches immediately to the next
/// available microphone OR transitions gracefully into `TextFallback` (`Super+Space`) without
/// ever panicking or crashing the daemon.
#[derive(Debug, Clone)]
pub struct MicHotplugManager {
    devices: Vec<AudioDeviceInfo>,
    mode: AudioInputMode,
    switch_count: u64,
}

impl MicHotplugManager {
    /// Initializes the manager from the initial set of available input devices.
    #[must_use]
    pub fn new(initial_devices: Vec<AudioDeviceInfo>) -> Self {
        let mut mgr = Self {
            devices: initial_devices,
            mode: AudioInputMode::TextFallback {
                shortcut: TEXT_FALLBACK_SHORTCUT.to_string(),
                reason: "no_microphone_detected".to_string(),
            },
            switch_count: 0,
        };
        if let Some(best) = mgr.pick_best_available() {
            mgr.mode = AudioInputMode::Microphone {
                device_id: best.id,
                device_name: best.name,
            };
        }
        mgr
    }

    /// Returns the current input mode (`Microphone` or `TextFallback`).
    #[must_use]
    pub fn mode(&self) -> &AudioInputMode {
        &self.mode
    }

    /// Returns true if the daemon is currently in crash-free `TextFallback` (`Super+Space`) mode.
    #[must_use]
    pub fn is_text_fallback(&self) -> bool {
        matches!(self.mode, AudioInputMode::TextFallback { .. })
    }

    /// Returns the currently active microphone ID, if any.
    #[must_use]
    pub fn active_device_id(&self) -> Option<&str> {
        match &self.mode {
            AudioInputMode::Microphone { device_id, .. } => Some(device_id.as_str()),
            AudioInputMode::TextFallback { .. } => None,
        }
    }

    /// Returns the currently active microphone display name, if any.
    #[must_use]
    pub fn active_device_name(&self) -> Option<&str> {
        match &self.mode {
            AudioInputMode::Microphone { device_name, .. } => Some(device_name.as_str()),
            AudioInputMode::TextFallback { .. } => None,
        }
    }

    /// Returns all currently tracked available devices.
    #[must_use]
    pub fn available_devices(&self) -> Vec<AudioDeviceInfo> {
        self.devices
            .iter()
            .filter(|d| d.available)
            .cloned()
            .collect()
    }

    /// Total number of automatic device switches or fallback transitions performed.
    #[must_use]
    pub const fn switch_count(&self) -> u64 {
        self.switch_count
    }

    /// Applies a PipeWire hotplug event and returns the resulting [`VoiceEvent::MicHotplug`] if state changed.
    pub fn handle_event(&mut self, event: AudioDeviceEvent) -> Option<VoiceEvent> {
        match event {
            AudioDeviceEvent::Connected(mut dev) => {
                dev.available = true;
                if let Some(existing) = self.devices.iter_mut().find(|d| d.id == dev.id) {
                    *existing = dev.clone();
                } else {
                    self.devices.push(dev.clone());
                }

                // Recover automatically from TextFallback or adopt a newly connected default device.
                let should_activate = self.is_text_fallback() || dev.is_default;
                if should_activate {
                    self.mode = AudioInputMode::Microphone {
                        device_id: dev.id.clone(),
                        device_name: dev.name.clone(),
                    };
                    self.switch_count += 1;
                    return Some(VoiceEvent::MicHotplug {
                        device_name: dev.name,
                        connected: true,
                        fallback_to_text: false,
                    });
                }
                None
            }
            AudioDeviceEvent::Disconnected {
                device_id,
                device_name,
            } => {
                let was_active = self.active_device_id() == Some(device_id.as_str());
                self.devices.retain(|d| d.id != device_id);

                if !was_active {
                    // Unplugging a non-active secondary mic does not disrupt current capture.
                    return None;
                }

                self.switch_count += 1;
                if let Some(fallback_mic) = self.pick_best_available() {
                    self.mode = AudioInputMode::Microphone {
                        device_id: fallback_mic.id.clone(),
                        device_name: fallback_mic.name.clone(),
                    };
                    Some(VoiceEvent::MicHotplug {
                        device_name: fallback_mic.name,
                        connected: true,
                        fallback_to_text: false,
                    })
                } else {
                    self.mode = AudioInputMode::TextFallback {
                        shortcut: TEXT_FALLBACK_SHORTCUT.to_string(),
                        reason: format!("microphone '{device_name}' disconnected"),
                    };
                    Some(VoiceEvent::MicHotplug {
                        device_name,
                        connected: false,
                        fallback_to_text: true,
                    })
                }
            }
            AudioDeviceEvent::DefaultChanged(mut dev) => {
                dev.available = true;
                for existing in &mut self.devices {
                    existing.is_default = existing.id == dev.id;
                }
                if !self.devices.iter().any(|d| d.id == dev.id) {
                    self.devices.push(dev.clone());
                }
                if self.active_device_id() != Some(dev.id.as_str()) {
                    self.mode = AudioInputMode::Microphone {
                        device_id: dev.id.clone(),
                        device_name: dev.name.clone(),
                    };
                    self.switch_count += 1;
                    return Some(VoiceEvent::MicHotplug {
                        device_name: dev.name,
                        connected: true,
                        fallback_to_text: false,
                    });
                }
                None
            }
        }
    }

    fn pick_best_available(&self) -> Option<AudioDeviceInfo> {
        self.devices
            .iter()
            .find(|d| d.available && d.is_default)
            .or_else(|| self.devices.iter().find(|d| d.available))
            .cloned()
    }
}

/// Trait abstracting full-duplex audio capture & playback across Linux PipeWire and cross-platform mocks.
pub trait AudioBackend: Send + Sync {
    /// Human-readable backend identifier (`"pipewire"` or `"mock"`).
    fn backend_name(&self) -> &'static str;

    /// Lists currently available microphone input devices.
    fn list_input_devices(&self) -> Result<Vec<AudioDeviceInfo>, AudioError>;

    /// Selects a specific microphone device for capture.
    fn select_input_device(&self, device_id: &str) -> Result<AudioDeviceInfo, AudioError>;

    /// Captures the next `10 ms` mono `16 kHz` frame if available.
    fn capture_frame(&self) -> Result<Option<PcmFrame>, AudioError>;

    /// Submits a `10 ms` mono `16 kHz` frame for speaker playback.
    fn play_frame(&self, frame: &PcmFrame) -> Result<(), AudioError>;

    /// Immediately flushes speaker output buffers for `< 30 ms` Barge-In.
    fn flush_playback(&self) -> Result<usize, AudioError>;
}

/// Cross-platform in-memory audio backend used for native Windows & Linux testing and CI.
pub struct MockAudioBackend {
    devices: Mutex<Vec<AudioDeviceInfo>>,
    active_device_id: Mutex<Option<String>>,
    capture_queue: Mutex<VecDeque<PcmFrame>>,
    played_frames: Mutex<Vec<PcmFrame>>,
    playback_buffer: SpeakerPlaybackBuffer,
}

impl MockAudioBackend {
    /// Creates a mock audio backend populated with `devices`.
    #[must_use]
    pub fn new(devices: Vec<AudioDeviceInfo>, playback_buffer: SpeakerPlaybackBuffer) -> Self {
        let initial = devices
            .iter()
            .find(|d| d.is_default && d.available)
            .or_else(|| devices.iter().find(|d| d.available))
            .map(|d| d.id.clone());
        Self {
            devices: Mutex::new(devices),
            active_device_id: Mutex::new(initial),
            capture_queue: Mutex::new(VecDeque::new()),
            played_frames: Mutex::new(Vec::new()),
            playback_buffer,
        }
    }

    /// Injects synthetic microphone frames into the capture queue.
    pub fn push_capture_frames(&self, frames: impl IntoIterator<Item = PcmFrame>) {
        if let Ok(mut q) = self.capture_queue.lock() {
            q.extend(frames);
        }
    }

    /// Simulates unplugging a microphone device.
    pub fn remove_device(&self, device_id: &str) {
        if let Ok(mut devs) = self.devices.lock() {
            devs.retain(|d| d.id != device_id);
        }
        if let Ok(mut active) = self.active_device_id.lock() {
            if active.as_deref() == Some(device_id) {
                *active = None;
            }
        }
    }

    /// Simulates plugging in a microphone device.
    pub fn add_device(&self, dev: AudioDeviceInfo) {
        if let Ok(mut devs) = self.devices.lock() {
            devs.retain(|d| d.id != dev.id);
            devs.push(dev);
        }
    }

    /// Returns all frames written to speaker playback so far.
    #[must_use]
    pub fn played_frames(&self) -> Vec<PcmFrame> {
        self.played_frames
            .lock()
            .map(|v| v.clone())
            .unwrap_or_default()
    }
}

impl AudioBackend for MockAudioBackend {
    fn backend_name(&self) -> &'static str {
        "mock"
    }

    fn list_input_devices(&self) -> Result<Vec<AudioDeviceInfo>, AudioError> {
        let devs = self
            .devices
            .lock()
            .map_err(|_| AudioError::BackendUnavailable("mock lock poisoned".into()))?;
        Ok(devs.iter().filter(|d| d.available).cloned().collect())
    }

    fn select_input_device(&self, device_id: &str) -> Result<AudioDeviceInfo, AudioError> {
        let devs = self
            .devices
            .lock()
            .map_err(|_| AudioError::BackendUnavailable("mock lock poisoned".into()))?;
        let found = devs
            .iter()
            .find(|d| d.id == device_id && d.available)
            .cloned()
            .ok_or_else(|| AudioError::DeviceNotFound(device_id.to_string()))?;
        if let Ok(mut active) = self.active_device_id.lock() {
            *active = Some(found.id.clone());
        }
        Ok(found)
    }

    fn capture_frame(&self) -> Result<Option<PcmFrame>, AudioError> {
        if self.active_device_id.lock().ok().and_then(|g| g.clone()).is_none() {
            return Err(AudioError::NoInputDevice);
        }
        Ok(self.capture_queue.lock().ok().and_then(|mut q| q.pop_front()))
    }

    fn play_frame(&self, frame: &PcmFrame) -> Result<(), AudioError> {
        if let Ok(mut played) = self.played_frames.lock() {
            played.push(frame.clone());
        }
        Ok(())
    }

    fn flush_playback(&self) -> Result<usize, AudioError> {
        Ok(self.playback_buffer.flush_immediate())
    }
}

/// Parses `pw-dump` JSON output from PipeWire to discover active `Audio/Source` microphones.
///
/// Exposed cross-platform so PipeWire JSON parsing is unit-tested on both Windows and Linux.
#[must_use]
pub fn parse_pw_dump_input_devices(json_str: &str) -> Vec<AudioDeviceInfo> {
    let Ok(serde_json::Value::Array(nodes)) = serde_json::from_str::<serde_json::Value>(json_str)
    else {
        return Vec::new();
    };

    let mut devices = Vec::new();
    for node in nodes {
        let obj_type = node.get("type").and_then(|v| v.as_str()).unwrap_or("");
        if obj_type != "PipeWire:Interface:Node" {
            continue;
        }
        let Some(props) = node.pointer("/info/props") else {
            continue;
        };
        let media_class = props
            .get("media.class")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if media_class != "Audio/Source" && media_class != "Audio/Source/Virtual" {
            continue;
        }
        let id = node
            .get("id")
            .and_then(|v| v.as_u64())
            .map(|id| id.to_string())
            .or_else(|| {
                props
                    .get("node.name")
                    .and_then(|v| v.as_str())
                    .map(ToString::to_string)
            })
            .unwrap_or_else(|| "pipewire-default".to_string());

        let name = props
            .get("node.description")
            .or_else(|| props.get("node.nick"))
            .or_else(|| props.get("node.name"))
            .and_then(|v| v.as_str())
            .unwrap_or("PipeWire Microphone")
            .to_string();

        let is_default = props
            .get("priority.session")
            .and_then(|v| v.as_i64())
            .map(|p| p >= 2000)
            .unwrap_or(false);

        devices.push(AudioDeviceInfo {
            id,
            name,
            is_default,
            available: true,
            sample_rate_hz: SAMPLE_RATE_HZ,
            channels: 1,
        });
    }

    if !devices.is_empty() && !devices.iter().any(|d| d.is_default) {
        devices[0].is_default = true;
    }
    devices
}

/// Native Linux PipeWire audio stream backend (`pw-dump`, `pw-record`, `pw-play`, `pw-mon`).
#[cfg(target_os = "linux")]
pub struct PipeWireBackend {
    active_target: Mutex<Option<String>>,
    capture_child: Mutex<Option<std::process::Child>>,
    playback_child: Mutex<Option<std::process::Child>>,
    playback_buffer: SpeakerPlaybackBuffer,
    seq: AtomicU64,
}

#[cfg(target_os = "linux")]
impl PipeWireBackend {
    /// Creates a PipeWire backend wired to `playback_buffer`.
    #[must_use]
    pub fn new(playback_buffer: SpeakerPlaybackBuffer) -> Self {
        Self {
            active_target: Mutex::new(None),
            capture_child: Mutex::new(None),
            playback_child: Mutex::new(None),
            playback_buffer,
            seq: AtomicU64::new(0),
        }
    }

    fn spawn_capture_stream(&self, target: Option<&str>) -> Result<std::process::Child, AudioError> {
        use std::process::{Command, Stdio};

        let mut cmd = Command::new("pw-record");
        cmd.args([
            "--rate",
            "16000",
            "--channels",
            "1",
            "--format",
            "s16",
            "--latency",
            "10ms",
        ]);
        if let Some(t) = target {
            cmd.args(["--target", t]);
        }
        cmd.arg("-")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());

        cmd.spawn()
            .map_err(|e| AudioError::BackendUnavailable(format!("pw-record spawn failed: {e}")))
    }

    fn spawn_playback_stream(&self) -> Result<std::process::Child, AudioError> {
        use std::process::{Command, Stdio};

        let mut cmd = Command::new("pw-play");
        cmd.args([
            "--raw",
            "--rate",
            "16000",
            "--channels",
            "1",
            "--format",
            "s16",
            "--latency",
            "10ms",
            "-",
        ]);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        cmd.spawn()
            .map_err(|e| AudioError::BackendUnavailable(format!("pw-play spawn failed: {e}")))
    }

    /// Spawns a background PipeWire hotplug monitor polling `pw-dump` for device arrivals/removals.
    pub fn spawn_hotplug_monitor(
        event_tx: mpsc::Sender<AudioDeviceEvent>,
        mut shutdown_rx: tokio::sync::watch::Receiver<bool>,
    ) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            let mut known: Vec<AudioDeviceInfo> = Vec::new();
            let mut interval = tokio::time::interval(std::time::Duration::from_millis(500));
            loop {
                tokio::select! {
                    _ = shutdown_rx.changed() => {
                        if *shutdown_rx.borrow() {
                            break;
                        }
                    }
                    _ = interval.tick() => {
                        let output = tokio::process::Command::new("pw-dump")
                            .output()
                            .await;
                        let Ok(out) = output else {
                            continue;
                        };
                        if !out.status.success() {
                            continue;
                        }
                        let current = parse_pw_dump_input_devices(&String::from_utf8_lossy(&out.stdout));
                        for prev in &known {
                            if !current.iter().any(|c| c.id == prev.id) {
                                let _ = event_tx.send(AudioDeviceEvent::Disconnected {
                                    device_id: prev.id.clone(),
                                    device_name: prev.name.clone(),
                                }).await;
                            }
                        }
                        for dev in &current {
                            if !known.iter().any(|k| k.id == dev.id) {
                                let _ = event_tx.send(AudioDeviceEvent::Connected(dev.clone())).await;
                            }
                        }
                        known = current;
                    }
                }
            }
        })
    }
}

#[cfg(target_os = "linux")]
impl Drop for PipeWireBackend {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.capture_child.lock() {
            if let Some(mut child) = guard.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
        if let Ok(mut guard) = self.playback_child.lock() {
            if let Some(mut child) = guard.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }
}

#[cfg(target_os = "linux")]
impl AudioBackend for PipeWireBackend {
    fn backend_name(&self) -> &'static str {
        "pipewire"
    }

    fn list_input_devices(&self) -> Result<Vec<AudioDeviceInfo>, AudioError> {
        let output = std::process::Command::new("pw-dump")
            .output()
            .map_err(|e| AudioError::BackendUnavailable(format!("pw-dump failed: {e}")))?;
        if !output.status.success() {
            return Err(AudioError::BackendUnavailable(
                "pw-dump exited non-zero".to_string(),
            ));
        }
        Ok(parse_pw_dump_input_devices(&String::from_utf8_lossy(
            &output.stdout,
        )))
    }

    fn select_input_device(&self, device_id: &str) -> Result<AudioDeviceInfo, AudioError> {
        let devices = self.list_input_devices()?;
        let found = devices
            .into_iter()
            .find(|d| d.id == device_id)
            .ok_or_else(|| AudioError::DeviceNotFound(device_id.to_string()))?;

        // Restart capture stream bound to the newly selected PipeWire node.
        if let Ok(mut cap) = self.capture_child.lock() {
            if let Some(mut old) = cap.take() {
                let _ = old.kill();
                let _ = old.wait();
            }
        }
        if let Ok(mut target) = self.active_target.lock() {
            *target = Some(found.id.clone());
        }
        Ok(found)
    }

    fn capture_frame(&self) -> Result<Option<PcmFrame>, AudioError> {
        use std::io::Read;

        let mut cap_guard = self
            .capture_child
            .lock()
            .map_err(|_| AudioError::BackendUnavailable("capture mutex poisoned".into()))?;

        if cap_guard.is_none() {
            let target = self.active_target.lock().ok().and_then(|g| g.clone());
            *cap_guard = Some(self.spawn_capture_stream(target.as_deref())?);
        }

        let Some(child) = cap_guard.as_mut() else {
            return Ok(None);
        };
        let Some(stdout) = child.stdout.as_mut() else {
            return Ok(None);
        };

        let mut raw = [0u8; FRAME_BYTES_S16LE];
        match stdout.read_exact(&mut raw) {
            Ok(()) => {
                let seq = self.seq.fetch_add(1, Ordering::Relaxed);
                Ok(Some(PcmFrame::from_s16le_bytes(&raw, seq, now_epoch_ms())))
            }
            Err(err) if err.kind() == std::io::ErrorKind::UnexpectedEof => {
                // PipeWire capture node went away (mic unplugged) — reset stream cleanly.
                if let Some(mut dead) = cap_guard.take() {
                    let _ = dead.kill();
                    let _ = dead.wait();
                }
                Err(AudioError::NoInputDevice)
            }
            Err(err) => Err(AudioError::Io(err)),
        }
    }

    fn play_frame(&self, frame: &PcmFrame) -> Result<(), AudioError> {
        use std::io::Write;

        let mut play_guard = self
            .playback_child
            .lock()
            .map_err(|_| AudioError::BackendUnavailable("playback mutex poisoned".into()))?;

        if play_guard.is_none() {
            *play_guard = Some(self.spawn_playback_stream()?);
        }

        if let Some(child) = play_guard.as_mut() {
            if let Some(stdin) = child.stdin.as_mut() {
                let bytes = frame.to_s16le_bytes();
                if let Err(err) = stdin.write_all(&bytes) {
                    if let Some(mut dead) = play_guard.take() {
                        let _ = dead.kill();
                        let _ = dead.wait();
                    }
                    return Err(AudioError::Io(err));
                }
            }
        }
        Ok(())
    }

    fn flush_playback(&self) -> Result<usize, AudioError> {
        let dropped = self.playback_buffer.flush_immediate();
        if let Ok(mut play_guard) = self.playback_child.lock() {
            if let Some(mut child) = play_guard.take() {
                // Terminating pw-play immediately stops hardware speaker output within < 5 ms.
                let _ = child.kill();
                let _ = child.wait();
            }
        }
        Ok(dropped)
    }
}

/// Async hotplug recovery coordinator that listens for [`AudioDeviceEvent`]s, updates
/// [`MicHotplugManager`], switches the [`AudioBackend`] without panicking, and broadcasts
/// [`VoiceEvent::MicHotplug`] notifications to `lirai-hud` and `lirai-brain`.
pub fn spawn_hotplug_recovery_task(
    manager: Arc<Mutex<MicHotplugManager>>,
    backend: Arc<dyn AudioBackend>,
    mut rx: mpsc::Receiver<AudioDeviceEvent>,
    event_tx: broadcast::Sender<VoiceEvent>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        while let Some(dev_event) = rx.recv().await {
            let emitted = {
                let mut mgr = match manager.lock() {
                    Ok(g) => g,
                    Err(poisoned) => poisoned.into_inner(),
                };
                let ev = mgr.handle_event(dev_event);
                if let Some(active_id) = mgr.active_device_id() {
                    let _ = backend.select_input_device(active_id);
                }
                ev
            };

            if let Some(voice_event) = emitted {
                let _ = event_tx.send(voice_event);
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pcm_frame_s16le_round_trip() {
        let samples: Vec<f32> = (0..FRAME_SAMPLES)
            .map(|i| ((i as f32 / FRAME_SAMPLES as f32) * std::f32::consts::TAU).sin() * 0.75)
            .collect();
        let frame = PcmFrame::new(samples.clone(), 7, 1234);
        assert_eq!(frame.samples.len(), FRAME_SAMPLES);

        let bytes = frame.to_s16le_bytes();
        assert_eq!(bytes.len(), FRAME_BYTES_S16LE);

        let decoded = PcmFrame::from_s16le_bytes(&bytes, 7, 1234);
        for (a, b) in samples.iter().zip(decoded.samples.iter()) {
            assert!((a - b).abs() < 1e-3, "s16le round-trip drift: {a} vs {b}");
        }
    }

    #[test]
    fn lock_free_ring_wraparound_and_flush() {
        let ring = LockFreePcmRing::with_capacity(256);
        let a = vec![0.25_f32; 160];
        assert_eq!(ring.push_slice(&a), 160);
        assert_eq!(ring.len(), 160);

        let mut out = vec![0.0_f32; 100];
        assert_eq!(ring.pop_slice(&mut out), 100);
        assert_eq!(ring.len(), 60);
        assert!((out[0] - 0.25).abs() < 1e-6);

        // Push across wrap boundary
        let b = vec![-0.5_f32; 160];
        assert_eq!(ring.push_slice(&b), 160);
        assert_eq!(ring.len(), 220);

        let flushed = ring.flush();
        assert_eq!(flushed, 220);
        assert!(ring.is_empty());
    }

    #[test]
    fn parse_pipewire_dump_extracts_audio_sources() {
        let dump = r#"[
            {"id": 41, "type": "PipeWire:Interface:Node", "info": {"props": {"media.class": "Audio/Sink", "node.description": "Speakers"}}},
            {"id": 52, "type": "PipeWire:Interface:Node", "info": {"props": {"media.class": "Audio/Source", "node.name": "alsa_input.usb", "node.description": "USB Condenser Mic", "priority.session": 2100}}},
            {"id": 53, "type": "PipeWire:Interface:Node", "info": {"props": {"media.class": "Audio/Source", "node.name": "alsa_input.internal", "node.description": "Built-in Mic", "priority.session": 1200}}}
        ]"#;
        let devs = parse_pw_dump_input_devices(dump);
        assert_eq!(devs.len(), 2);
        assert_eq!(devs[0].id, "52");
        assert_eq!(devs[0].name, "USB Condenser Mic");
        assert!(devs[0].is_default);
        assert_eq!(devs[1].id, "53");
        assert!(!devs[1].is_default);
    }

    #[test]
    fn speaker_playback_buffer_epoch_drops_stale_frames_after_flush() {
        let buf = SpeakerPlaybackBuffer::new(32);
        let epoch1 = buf.current_epoch();
        buf.push_frames_for_epoch(epoch1, vec![PcmFrame::silence(0, 0), PcmFrame::silence(1, 10)]);
        assert!(buf.is_speaking());
        assert_eq!(buf.queued_frames(), 2);

        let dropped = buf.flush_immediate();
        assert_eq!(dropped, 2);
        assert!(!buf.is_speaking());
        assert_eq!(buf.queued_frames(), 0);

        // Attempting to push stale epoch frames must be rejected atomically.
        assert_eq!(buf.push_frames_for_epoch(epoch1, vec![PcmFrame::silence(2, 20)]), 0);
        assert!(!buf.is_speaking());
    }
}
