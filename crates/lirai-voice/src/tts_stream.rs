//! Clause-boundary incremental streaming TTS dispatcher routing Indonesian text
//! to **Piper `id_ID`** and English text to **Kokoro-82M**, with instant pre-synthesized
//! `/think` Audio Filler cache (`< 150 ms`) and lock-free Barge-In abort (`< 30 ms`)
//! (Sections 2.2, 2.4 & Step 6).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

use lirai_proto::VoiceEvent;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::sync::Notify;

use crate::audio_pipewire::{
    now_epoch_ms, PcmFrame, SpeakerPlaybackBuffer, FRAME_SAMPLES, SAMPLE_RATE_HZ,
};
use crate::stt_stream::{detect_language, DetectedLanguage};

/// Default Indonesian `/think` slow-path acknowledgement phrase (Section 2.4).
pub const DEFAULT_FILLER_ID: &str = "Sebentar, saya analisis dulu...";

/// Default English `/think` slow-path acknowledgement phrase (Section 2.4).
pub const DEFAULT_FILLER_EN: &str = "One moment, analyzing...";

/// Target latency budget for `/think` Audio Filler playback (Section 2.4).
pub const AUDIO_FILLER_BUDGET_MS: u32 = 150;

/// Target first-clause TTS audio chunk yield latency (Step 6).
pub const FIRST_CLAUSE_TTS_BUDGET_MS: u64 = 40;

/// Errors returned by the streaming TTS subsystem.
#[derive(Debug, Error)]
pub enum TtsError {
    #[error("TTS synthesis aborted by Barge-In interrupt")]
    Aborted,

    #[error("TTS backend '{backend}' failed: {reason}")]
    BackendFailure { backend: String, reason: String },

    #[error("TTS I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Selected neural TTS voice backend per Section 2.2 & Step 6.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TtsVoiceBackend {
    /// **Piper `id_ID`** (~65 MB CPU-only ONNX) for natural Indonesian speech.
    PiperId,
    /// **Kokoro-82M** (~80 MB CPU-only ONNX) for expressive English speech.
    KokoroEn,
}

impl TtsVoiceBackend {
    /// Canonical engine display name matching Lirai OS v2.1 spec.
    #[must_use]
    pub const fn engine_id(self) -> &'static str {
        match self {
            Self::PiperId => "Piper id_ID",
            Self::KokoroEn => "Kokoro-82M",
        }
    }

    /// ISO language code associated with this backend.
    #[must_use]
    pub const fn language_code(self) -> &'static str {
        match self {
            Self::PiperId => "id",
            Self::KokoroEn => "en",
        }
    }
}

/// Automatically routes text to **Piper `id_ID`** (Indonesian) or **Kokoro-82M** (English).
///
/// Honors an explicit language hint (`"id"` / `"en"`) when provided, and automatically
/// invokes [`detect_language`] when `language_hint` is empty, `"auto"`, or omitted.
#[must_use]
pub fn route_tts_backend(text: &str, language_hint: Option<&str>) -> (TtsVoiceBackend, &'static str) {
    let lang = language_hint
        .and_then(DetectedLanguage::from_hint)
        .unwrap_or_else(|| detect_language(text));

    match lang {
        DetectedLanguage::Indonesian => (TtsVoiceBackend::PiperId, "id"),
        DetectedLanguage::English => (TtsVoiceBackend::KokoroEn, "en"),
    }
}

/// Lock-free instant TTS abort handle wired directly to [`crate::vad_wake::BargeInController`].
///
/// Triggering an abort increments the generation counter atomically and wakes any awaiting
/// streaming synthesis tasks within microseconds so remaining queued clauses drop `< 30 ms`.
#[derive(Clone)]
pub struct TtsAbortHandle {
    generation: Arc<AtomicU64>,
    aborted: Arc<AtomicBool>,
    notify: Arc<Notify>,
}

impl Default for TtsAbortHandle {
    fn default() -> Self {
        Self::new()
    }
}

impl TtsAbortHandle {
    /// Creates a fresh TTS abort handle.
    #[must_use]
    pub fn new() -> Self {
        Self {
            generation: Arc::new(AtomicU64::new(1)),
            aborted: Arc::new(AtomicBool::new(false)),
            notify: Arc::new(Notify::new()),
        }
    }

    /// Starts a new utterance generation and returns its epoch token.
    #[must_use]
    pub fn begin_utterance(&self) -> u64 {
        self.aborted.store(false, Ordering::Release);
        self.generation.fetch_add(1, Ordering::AcqRel) + 1
    }

    /// Immediately aborts any active/queued TTS generation (called by Barge-In `< 30 ms`).
    pub fn trigger_abort(&self) {
        self.aborted.store(true, Ordering::Release);
        self.generation.fetch_add(1, Ordering::AcqRel);
        self.notify.notify_waiters();
    }

    /// Returns true if `token` is still the active, non-aborted TTS generation.
    #[must_use]
    pub fn is_active(&self, token: u64) -> bool {
        !self.aborted.load(Ordering::Acquire) && self.generation.load(Ordering::Acquire) == token
    }

    /// Returns true if the most recent operation was aborted.
    #[must_use]
    pub fn is_aborted(&self) -> bool {
        self.aborted.load(Ordering::Acquire)
    }

    /// Current atomic generation counter.
    #[must_use]
    pub fn current_generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    /// Awaits an abort notification asynchronously.
    pub async fn notified(&self) {
        self.notify.notified().await;
    }
}

/// Incremental clause/sentence-boundary splitter for low-latency `"speech"`-first LLM streaming.
///
/// Emits the very first speakable clause immediately upon encountering sentence delimiters
/// (`.`, `!`, `?`, `\n`) or clause delimiters (`,`, `;`, `:`) once `min_clause_chars` is met,
/// ensuring first TTS audio yields `< 40 ms` without waiting for full LLM generation.
#[derive(Debug, Clone)]
pub struct ClauseChunker {
    buffer: String,
    min_clause_chars: usize,
}

impl Default for ClauseChunker {
    fn default() -> Self {
        Self::new(14)
    }
}

impl ClauseChunker {
    /// Creates a clause splitter with a minimum character threshold for comma/colon splits.
    #[must_use]
    pub const fn new(min_clause_chars: usize) -> Self {
        Self {
            buffer: String::new(),
            min_clause_chars,
        }
    }

    /// Feeds an incoming text delta and returns all ready-to-synthesize clauses.
    pub fn push(&mut self, delta: &str, is_final: bool) -> Vec<String> {
        self.buffer.push_str(delta);
        let mut emitted = Vec::new();

        loop {
            let split_at = self.find_split_index();
            let Some(idx) = split_at else {
                break;
            };
            let rest = self.buffer.split_off(idx);
            let clause = self.buffer.trim().to_string();
            self.buffer = rest;
            if !clause.is_empty() {
                emitted.push(clause);
            }
        }

        if is_final {
            let tail = self.buffer.trim().to_string();
            self.buffer.clear();
            if !tail.is_empty() {
                emitted.push(tail);
            }
        }

        emitted
    }

    /// Clears buffered partial text immediately (called on Barge-In interrupt).
    pub fn clear(&mut self) {
        self.buffer.clear();
    }

    fn find_split_index(&self) -> Option<usize> {
        let mut char_count = 0usize;
        for (byte_idx, ch) in self.buffer.char_indices() {
            char_count += 1;
            let next_byte = byte_idx + ch.len_utf8();
            let is_sentence_end = matches!(ch, '.' | '!' | '?' | '\n');
            let is_clause_end = matches!(ch, ',' | ';' | ':') && char_count >= self.min_clause_chars;

            if is_sentence_end {
                // Keep ellipsis "..." attached together before splitting.
                if ch == '.' && self.buffer[next_byte..].starts_with('.') {
                    continue;
                }
                return Some(next_byte);
            }
            if is_clause_end {
                return Some(next_byte);
            }
        }
        None
    }
}

/// Configuration for [`TtsStreamDispatcher`] and Linux Piper / Kokoro binaries.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TtsConfig {
    pub piper_binary: PathBuf,
    pub piper_id_model: PathBuf,
    pub kokoro_binary: PathBuf,
    pub kokoro_en_model: PathBuf,
    pub min_clause_chars: usize,
    pub sample_rate_hz: u32,
}

impl Default for TtsConfig {
    fn default() -> Self {
        let models_root = std::env::var("LIRAI_MODELS_DIR")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                let home = std::env::var("HOME")
                    .or_else(|_| std::env::var("USERPROFILE"))
                    .unwrap_or_else(|_| ".".to_string());
                PathBuf::from(home)
                    .join(".local")
                    .join("share")
                    .join("lirai")
                    .join("models")
            });
        let voice_dir = models_root.join("voice");
        Self {
            piper_binary: PathBuf::from("piper"),
            piper_id_model: voice_dir.join("id_ID-news_tts-medium.onnx"),
            kokoro_binary: PathBuf::from("kokoro-tts"),
            kokoro_en_model: voice_dir.join("kokoro-82m-v1.0.onnx"),
            min_clause_chars: 14,
            sample_rate_hz: SAMPLE_RATE_HZ,
        }
    }
}

/// Synthesized PCM audio chunk ready for `SpeakerPlaybackBuffer`.
#[derive(Debug, Clone)]
pub struct TtsSynthesizedChunk {
    pub session_id: String,
    pub chunk_index: u32,
    pub clause_text: String,
    pub language: String,
    pub backend: TtsVoiceBackend,
    pub frames: Vec<PcmFrame>,
    pub synth_latency_ms: u64,
    pub is_filler: bool,
    pub is_final: bool,
}

/// Trait abstracting neural TTS PCM synthesis (`Piper id_ID`, `Kokoro-82M`, and formant fallback).
pub trait TtsSynthesizer: Send + Sync {
    /// Synthesizes `text` using `backend` into `16 kHz` mono `10 ms` [`PcmFrame`] chunks.
    fn synthesize(
        &self,
        text: &str,
        backend: TtsVoiceBackend,
    ) -> Result<Vec<PcmFrame>, TtsError>;
}

/// Built-in speech-band formant PCM synthesizer producing realistic `16 kHz` mono frames
/// in `< 1 ms` per clause. Used natively on Windows, CI, and as fallback when Piper/Kokoro
/// ONNX weights have not yet been downloaded.
#[derive(Debug, Default, Clone)]
pub struct FormantPcmSynthesizer;

impl FormantPcmSynthesizer {
    /// Synthesizes voiced speech-band frames (`300–2500 Hz` formants + syllable amplitude envelope).
    #[must_use]
    pub fn synthesize_clause(text: &str, backend: TtsVoiceBackend) -> Vec<PcmFrame> {
        let word_count = text.split_whitespace().count().max(1);
        // Compact realistic frame count: ~8 frames (80 ms) per word, capped at 60 frames (600 ms).
        let num_frames = (word_count * 8).clamp(8, 60);
        let (f0, f1, f2) = match backend {
            TtsVoiceBackend::PiperId => (155.0_f32, 620.0_f32, 1650.0_f32),
            TtsVoiceBackend::KokoroEn => (195.0_f32, 740.0_f32, 1980.0_f32),
        };

        let base_ts = now_epoch_ms();
        let mut frames = Vec::with_capacity(num_frames);
        let sr = SAMPLE_RATE_HZ as f32;

        for frame_idx in 0..num_frames {
            let mut samples = Vec::with_capacity(FRAME_SAMPLES);
            for s in 0..FRAME_SAMPLES {
                let global_sample = frame_idx * FRAME_SAMPLES + s;
                let t = global_sample as f32 / sr;
                // Natural 5 Hz syllable modulation envelope
                let syllable_env = 0.55 + 0.45 * (std::f32::consts::TAU * 5.0 * t).sin().abs();
                let voiced = 0.45 * (std::f32::consts::TAU * f0 * t).sin()
                    + 0.35 * (std::f32::consts::TAU * f1 * t).sin()
                    + 0.20 * (std::f32::consts::TAU * f2 * t).sin();
                samples.push((voiced * syllable_env * 0.35).clamp(-0.95, 0.95));
            }
            frames.push(PcmFrame::new(
                samples,
                frame_idx as u64,
                base_ts + (frame_idx as u64 * 10),
            ));
        }

        frames
    }
}

impl TtsSynthesizer for FormantPcmSynthesizer {
    fn synthesize(
        &self,
        text: &str,
        backend: TtsVoiceBackend,
    ) -> Result<Vec<PcmFrame>, TtsError> {
        Ok(Self::synthesize_clause(text, backend))
    }
}

/// Native Linux Piper (`id_ID`) & Kokoro-82M (`en`) synthesizer with automatic formant fallback
/// when binaries or ONNX model files are not yet installed.
#[cfg(target_os = "linux")]
pub struct LinuxPiperKokoroSynthesizer {
    config: TtsConfig,
    fallback: FormantPcmSynthesizer,
}

#[cfg(target_os = "linux")]
impl LinuxPiperKokoroSynthesizer {
    #[must_use]
    pub fn new(config: TtsConfig) -> Self {
        Self {
            config,
            fallback: FormantPcmSynthesizer,
        }
    }

    fn resample_s16le_to_16k_frames(raw_bytes: &[u8], src_rate_hz: u32) -> Vec<PcmFrame> {
        let mut src_samples = Vec::with_capacity(raw_bytes.len() / 2);
        for chunk in raw_bytes.chunks_exact(2) {
            src_samples.push(f32::from(i16::from_le_bytes([chunk[0], chunk[1]])) / 32_768.0);
        }
        if src_samples.is_empty() {
            return Vec::new();
        }

        let resampled: Vec<f32> = if src_rate_hz == SAMPLE_RATE_HZ {
            src_samples
        } else {
            let ratio = src_rate_hz as f64 / f64::from(SAMPLE_RATE_HZ);
            let out_len = ((src_samples.len() as f64) / ratio).floor() as usize;
            let mut out = Vec::with_capacity(out_len);
            for i in 0..out_len {
                let pos = i as f64 * ratio;
                let idx = pos.floor() as usize;
                let frac = (pos - idx as f64) as f32;
                let a = src_samples[idx.min(src_samples.len() - 1)];
                let b = src_samples[(idx + 1).min(src_samples.len() - 1)];
                out.push(a + (b - a) * frac);
            }
            out
        };

        let base_ts = now_epoch_ms();
        let mut frames = Vec::new();
        for (seq, chunk) in resampled.chunks(FRAME_SAMPLES).enumerate() {
            let mut buf = chunk.to_vec();
            if buf.len() < FRAME_SAMPLES {
                buf.resize(FRAME_SAMPLES, 0.0);
            }
            frames.push(PcmFrame::new(buf, seq as u64, base_ts + (seq as u64 * 10)));
        }
        frames
    }

    fn invoke_piper(&self, text: &str) -> Option<Vec<PcmFrame>> {
        use std::io::Write;
        use std::process::{Command, Stdio};

        if !self.config.piper_id_model.exists() {
            return None;
        }
        let mut child = Command::new(&self.config.piper_binary)
            .arg("--model")
            .arg(&self.config.piper_id_model)
            .arg("--output-raw")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;

        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(text.as_bytes());
        }
        let output = child.wait_with_output().ok()?;
        if !output.status.success() || output.stdout.is_empty() {
            return None;
        }
        // Piper medium ONNX voices output 22050 Hz s16le raw PCM.
        Some(Self::resample_s16le_to_16k_frames(&output.stdout, 22_050))
    }

    fn invoke_kokoro(&self, text: &str) -> Option<Vec<PcmFrame>> {
        use std::io::Write;
        use std::process::{Command, Stdio};

        if !self.config.kokoro_en_model.exists() {
            return None;
        }
        let mut child = Command::new(&self.config.kokoro_binary)
            .arg("--model")
            .arg(&self.config.kokoro_en_model)
            .arg("--output-raw")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;

        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(text.as_bytes());
        }
        let output = child.wait_with_output().ok()?;
        if !output.status.success() || output.stdout.is_empty() {
            return None;
        }
        // Kokoro-82M native output is 24000 Hz s16le raw PCM.
        Some(Self::resample_s16le_to_16k_frames(&output.stdout, 24_000))
    }
}

#[cfg(target_os = "linux")]
impl TtsSynthesizer for LinuxPiperKokoroSynthesizer {
    fn synthesize(
        &self,
        text: &str,
        backend: TtsVoiceBackend,
    ) -> Result<Vec<PcmFrame>, TtsError> {
        let native = match backend {
            TtsVoiceBackend::PiperId => self.invoke_piper(text),
            TtsVoiceBackend::KokoroEn => self.invoke_kokoro(text),
        };
        match native {
            Some(frames) if !frames.is_empty() => Ok(frames),
            _ => self.fallback.synthesize(text, backend),
        }
    }
}

/// Pre-synthesized `/think` Audio Filler cache delivering instant `< 150 ms` playback
/// (`"Sebentar, saya analisis dulu..."` / `"One moment, analyzing..."`, Section 2.4).
#[derive(Clone)]
pub struct AudioFillerCache {
    entries: HashMap<&'static str, CachedFiller>,
}

/// One pre-synthesized filler utterance stored in RAM (~30 KB).
#[derive(Debug, Clone)]
pub struct CachedFiller {
    pub phrase: String,
    pub language: &'static str,
    pub backend: TtsVoiceBackend,
    pub frames: Vec<PcmFrame>,
}

impl AudioFillerCache {
    /// Pre-synthesizes default Indonesian (`Piper id_ID`) and English (`Kokoro-82M`) `/think` fillers.
    #[must_use]
    pub fn warm(synthesizer: &dyn TtsSynthesizer) -> Self {
        let mut entries = HashMap::new();

        let id_frames = synthesizer
            .synthesize(DEFAULT_FILLER_ID, TtsVoiceBackend::PiperId)
            .unwrap_or_else(|_| {
                FormantPcmSynthesizer::synthesize_clause(DEFAULT_FILLER_ID, TtsVoiceBackend::PiperId)
            });
        entries.insert(
            "id",
            CachedFiller {
                phrase: DEFAULT_FILLER_ID.to_string(),
                language: "id",
                backend: TtsVoiceBackend::PiperId,
                frames: id_frames,
            },
        );

        let en_frames = synthesizer
            .synthesize(DEFAULT_FILLER_EN, TtsVoiceBackend::KokoroEn)
            .unwrap_or_else(|_| {
                FormantPcmSynthesizer::synthesize_clause(DEFAULT_FILLER_EN, TtsVoiceBackend::KokoroEn)
            });
        entries.insert(
            "en",
            CachedFiller {
                phrase: DEFAULT_FILLER_EN.to_string(),
                language: "en",
                backend: TtsVoiceBackend::KokoroEn,
                frames: en_frames,
            },
        );

        Self { entries }
    }

    /// Fetches a pre-synthesized filler in O(1) time (`< 1 ms`) for the requested language.
    #[must_use]
    pub fn get(&self, language_hint: &str) -> &CachedFiller {
        let lang = DetectedLanguage::from_hint(language_hint)
            .unwrap_or(DetectedLanguage::Indonesian);
        self.entries
            .get(lang.as_code())
            .expect("AudioFillerCache always pre-populates 'id' and 'en'")
    }
}

/// Incremental clause-by-clause TTS streaming dispatcher with ID/EN routing, `/think`
/// filler cache, and lock-free Barge-In abort integration.
pub struct TtsStreamDispatcher {
    synthesizer: Arc<dyn TtsSynthesizer>,
    playback_buffer: SpeakerPlaybackBuffer,
    abort_handle: TtsAbortHandle,
    filler_cache: AudioFillerCache,
    chunker: ClauseChunker,
    active_session_id: Option<String>,
    active_tts_token: u64,
    active_playback_epoch: u64,
    next_chunk_index: u32,
}

impl TtsStreamDispatcher {
    /// Creates a new dispatcher with the platform-appropriate Piper/Kokoro synthesizer.
    #[must_use]
    pub fn new(
        config: TtsConfig,
        playback_buffer: SpeakerPlaybackBuffer,
        abort_handle: TtsAbortHandle,
    ) -> Self {
        #[cfg(target_os = "linux")]
        let synth: Arc<dyn TtsSynthesizer> = Arc::new(LinuxPiperKokoroSynthesizer::new(config.clone()));
        #[cfg(not(target_os = "linux"))]
        let synth: Arc<dyn TtsSynthesizer> = Arc::new(FormantPcmSynthesizer);

        Self::with_synthesizer(config, synth, playback_buffer, abort_handle)
    }

    /// Creates a dispatcher with a custom [`TtsSynthesizer`] implementation.
    #[must_use]
    pub fn with_synthesizer(
        config: TtsConfig,
        synthesizer: Arc<dyn TtsSynthesizer>,
        playback_buffer: SpeakerPlaybackBuffer,
        abort_handle: TtsAbortHandle,
    ) -> Self {
        let filler_cache = AudioFillerCache::warm(synthesizer.as_ref());
        let active_playback_epoch = playback_buffer.current_epoch();
        let active_tts_token = abort_handle.current_generation();
        Self {
            synthesizer,
            playback_buffer,
            abort_handle,
            filler_cache,
            chunker: ClauseChunker::new(config.min_clause_chars),
            active_session_id: None,
            active_tts_token,
            active_playback_epoch,
            next_chunk_index: 0,
        }
    }

    /// Returns a clone of the lock-free Barge-In abort handle.
    #[must_use]
    pub fn abort_handle(&self) -> TtsAbortHandle {
        self.abort_handle.clone()
    }

    /// Returns a reference to the pre-synthesized `/think` Audio Filler cache.
    #[must_use]
    pub fn filler_cache(&self) -> &AudioFillerCache {
        &self.filler_cache
    }

    /// Immediately aborts current utterance synthesis, drops buffered text, and flushes playback.
    pub fn abort_immediate(&mut self) -> usize {
        self.abort_handle.trigger_abort();
        self.chunker.clear();
        self.active_session_id = None;
        self.playback_buffer.flush_immediate()
    }

    /// Begins a fresh TTS utterance session (invalidating any previous aborted state).
    pub fn begin_session(&mut self, session_id: impl Into<String>) {
        self.chunker.clear();
        self.active_session_id = Some(session_id.into());
        self.active_tts_token = self.abort_handle.begin_utterance();
        self.active_playback_epoch = self.playback_buffer.current_epoch();
        self.next_chunk_index = 0;
    }

    /// Streams incoming text delta through the clause splitter, routes each completed clause
    /// to **Piper `id_ID`** or **Kokoro-82M**, and pushes PCM frames into `SpeakerPlaybackBuffer`.
    ///
    /// If Barge-In aborts mid-dispatch, remaining queued clauses are dropped immediately.
    pub fn push_speak_chunk(
        &mut self,
        session_id: &str,
        text: &str,
        language_hint: &str,
        is_final: bool,
    ) -> Result<Vec<TtsSynthesizedChunk>, TtsError> {
        if self.active_session_id.as_deref() != Some(session_id) {
            self.begin_session(session_id);
        }

        let token = self.active_tts_token;
        let playback_epoch = self.active_playback_epoch;
        if !self.abort_handle.is_active(token) {
            return Err(TtsError::Aborted);
        }

        let clauses = self.chunker.push(text, is_final);
        let mut produced = Vec::with_capacity(clauses.len());
        let total_clauses = clauses.len();

        for (idx, clause) in clauses.into_iter().enumerate() {
            if !self.abort_handle.is_active(token) {
                self.chunker.clear();
                return Err(TtsError::Aborted);
            }

            let started = Instant::now();
            let hint_opt = if language_hint.trim().is_empty() {
                None
            } else {
                Some(language_hint)
            };
            let (backend, resolved_lang) = route_tts_backend(&clause, hint_opt);
            let frames = self.synthesizer.synthesize(&clause, backend)?;

            // Check abort once more right after synthesis before pushing to speaker ring!
            if !self.abort_handle.is_active(token) {
                self.chunker.clear();
                return Err(TtsError::Aborted);
            }

            let pushed = self
                .playback_buffer
                .push_frames_for_epoch(playback_epoch, frames.clone());
            if pushed == 0 && !frames.is_empty() {
                // Playback buffer epoch advanced concurrently due to Barge-In flush!
                self.chunker.clear();
                return Err(TtsError::Aborted);
            }

            let synth_latency_ms = started.elapsed().as_millis() as u64;
            let chunk_index = self.next_chunk_index;
            self.next_chunk_index += 1;

            produced.push(TtsSynthesizedChunk {
                session_id: session_id.to_string(),
                chunk_index,
                clause_text: clause,
                language: resolved_lang.to_string(),
                backend,
                frames,
                synth_latency_ms,
                is_filler: false,
                is_final: is_final && idx + 1 == total_clauses,
            });
        }

        if is_final {
            self.active_session_id = None;
        }
        Ok(produced)
    }

    /// Emits an instant pre-synthesized `/think` Audio Filler (`< 150 ms`, Section 2.4).
    ///
    /// Uses the pre-warmed RAM cache for the standard ID/EN phrases (`"Sebentar, saya analisis dulu..."`
    /// or `"One moment, analyzing..."`), achieving sub-millisecond dispatch latency!
    pub fn emit_audio_filler(
        &mut self,
        session_id: &str,
        language_hint: &str,
        custom_phrase: Option<&str>,
    ) -> Result<(VoiceEvent, TtsSynthesizedChunk, u64), TtsError> {
        let started = Instant::now();
        self.begin_session(session_id);
        let token = self.active_tts_token;
        let playback_epoch = self.active_playback_epoch;

        let (phrase, resolved_lang, backend, frames) = match custom_phrase
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(p) if p != DEFAULT_FILLER_ID && p != DEFAULT_FILLER_EN => {
                let hint = if language_hint.trim().is_empty() {
                    None
                } else {
                    Some(language_hint)
                };
                let (b, l) = route_tts_backend(p, hint);
                let pcm = self.synthesizer.synthesize(p, b)?;
                (p.to_string(), l, b, pcm)
            }
            Some(p) if p == DEFAULT_FILLER_EN => {
                let cached = self.filler_cache.get("en");
                (
                    cached.phrase.clone(),
                    cached.language,
                    cached.backend,
                    cached.frames.clone(),
                )
            }
            Some(p) if p == DEFAULT_FILLER_ID => {
                let cached = self.filler_cache.get("id");
                (
                    cached.phrase.clone(),
                    cached.language,
                    cached.backend,
                    cached.frames.clone(),
                )
            }
            _ => {
                let cached = self.filler_cache.get(language_hint);
                (
                    cached.phrase.clone(),
                    cached.language,
                    cached.backend,
                    cached.frames.clone(),
                )
            }
        };

        if !self.abort_handle.is_active(token) {
            return Err(TtsError::Aborted);
        }

        let pushed = self
            .playback_buffer
            .push_frames_for_epoch(playback_epoch, frames.clone());
        if pushed == 0 && !frames.is_empty() {
            return Err(TtsError::Aborted);
        }

        let elapsed_ms = started.elapsed().as_millis() as u64;
        let event = VoiceEvent::AudioFiller {
            session_id: session_id.to_string(),
            phrase: phrase.clone(),
            language: resolved_lang.to_string(),
            latency_budget_ms: AUDIO_FILLER_BUDGET_MS,
        };
        let chunk = TtsSynthesizedChunk {
            session_id: session_id.to_string(),
            chunk_index: 0,
            clause_text: phrase,
            language: resolved_lang.to_string(),
            backend,
            frames,
            synth_latency_ms: elapsed_ms,
            is_filler: true,
            is_final: false,
        };

        Ok((event, chunk, elapsed_ms))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clause_chunker_emits_first_clause_before_stream_ends() {
        let mut chunker = ClauseChunker::default();
        let c1 = chunker.push("Baik, saya ubah tema senja sekarang. ", false);
        assert_eq!(c1, vec!["Baik, saya ubah tema senja sekarang."]);

        let c2 = chunker.push("Dan saya buka LibreOffice", false);
        assert!(c2.is_empty());

        let c3 = chunker.push(" untuk Anda.", true);
        assert_eq!(c3, vec!["Dan saya buka LibreOffice untuk Anda."]);
    }

    #[test]
    fn route_tts_selects_piper_for_id_and_kokoro_for_en() {
        let (b_id, l_id) = route_tts_backend("Baik, saya buka aplikasi browser sekarang.", None);
        assert_eq!(b_id, TtsVoiceBackend::PiperId);
        assert_eq!(l_id, "id");

        let (b_en, l_en) = route_tts_backend("Sure, opening the browser window right now.", None);
        assert_eq!(b_en, TtsVoiceBackend::KokoroEn);
        assert_eq!(l_en, "en");

        // Explicit language hint overrides automatic detection
        let (b_forced, l_forced) = route_tts_backend("OK", Some("en-US"));
        assert_eq!(b_forced, TtsVoiceBackend::KokoroEn);
        assert_eq!(l_forced, "en");
    }

    #[test]
    fn audio_filler_cache_emits_under_150ms() {
        let playback = SpeakerPlaybackBuffer::new(128);
        let abort = TtsAbortHandle::new();
        let mut dispatcher = TtsStreamDispatcher::new(TtsConfig::default(), playback.clone(), abort);

        let (evt_id, chunk_id, elapsed_id) = dispatcher
            .emit_audio_filler("think-1", "id", None)
            .unwrap();
        assert!(
            elapsed_id < u64::from(AUDIO_FILLER_BUDGET_MS),
            "ID filler took {elapsed_id} ms >= 150 ms"
        );
        assert_eq!(chunk_id.backend, TtsVoiceBackend::PiperId);
        assert_eq!(chunk_id.clause_text, DEFAULT_FILLER_ID);
        assert!(matches!(evt_id, VoiceEvent::AudioFiller { .. }));
        assert!(playback.queued_frames() > 0);

        let (_, chunk_en, elapsed_en) = dispatcher
            .emit_audio_filler("think-2", "en", None)
            .unwrap();
        assert!(
            elapsed_en < u64::from(AUDIO_FILLER_BUDGET_MS),
            "EN filler took {elapsed_en} ms >= 150 ms"
        );
        assert_eq!(chunk_en.backend, TtsVoiceBackend::KokoroEn);
        assert_eq!(chunk_en.clause_text, DEFAULT_FILLER_EN);
    }
}
