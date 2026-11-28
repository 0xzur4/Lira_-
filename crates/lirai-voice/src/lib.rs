//! **Lirai OS v2.1 Full-Duplex Low-Latency Voice Engine** (`lirai-voice`, Step 6).
//!
//! Integrates:
//! - [`audio_pipewire`]: `16 kHz` mono `10 ms` PCM framing, lock-free ring buffers,
//!   Two-Path NLMS Acoustic Echo Cancellation (AEC), PipeWire Linux backend, and
//!   crash-free microphone hotplug recovery (`TextFallback` -> `Super+Space`).
//! - [`vad_wake`]: `Silero VAD v5` ONNX adapter + built-in DSP VAD (short-time energy,
//!   ZCR, `300–3400 Hz` speech-band ratio, hangover hysteresis), `openWakeWord`
//!   (`"Hey Lirai"`), and `< 30 ms` Barge-In interrupt controller.
//! - [`stt_stream`]: Streaming `Sherpa-ONNX` Indonesian (`id`) & English (`en`) STT
//!   bridge with incremental `SttPartial` and endpointed `SttFinal` + latency metrics.
//! - [`tts_stream`]: Clause-boundary incremental streaming TTS dispatcher routing
//!   Indonesian to **Piper `id_ID`** and English to **Kokoro-82M** (`< 40 ms` first chunk),
//!   pre-synthesized `/think` Audio Filler cache (`< 150 ms`), and instant Barge-In abort.
//! - [`VoiceCoordinator`] & [`VoiceIpcServer`]: Full-duplex coordinator and async IPC
//!   server on `$XDG_RUNTIME_DIR/lirai/voice.sock` exchanging [`VoiceEvent`]s with
//!   `lirai-brain` and `lirai-hud`, supporting Pure OS (`AI Off`) & `SIGTERM` shutdown.

pub mod audio_pipewire;
pub mod stt_stream;
pub mod tts_stream;
pub mod vad_wake;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use lirai_proto::{
    AiModeState, HudEvent, IpcError, IpcListener, IpcStream, SocketPaths, VoiceEvent,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::sync::{broadcast, watch, Mutex};
use uuid::Uuid;

use crate::audio_pipewire::{
    AecConfig, AecTelemetry, AudioDeviceEvent, AudioDeviceInfo, AudioInputMode, MicHotplugManager,
    NlmsAec, PcmFrame, SpeakerPlaybackBuffer,
};
use crate::stt_stream::{SherpaOnnxStt, SttConfig, SttEngine, SttError};
use crate::tts_stream::{
    TtsAbortHandle, TtsConfig, TtsError, TtsStreamDispatcher, TtsSynthesizedChunk,
};
use crate::vad_wake::{
    BargeInConfig, BargeInController, OpenWakeWordAdapter, SileroVadV5Adapter, VadConfig,
    VadEngine, WakeConfig, WakeWordEngine,
};

/// Default capacity of the speaker playback ring buffer (`256` frames = `2.56 s`).
pub const DEFAULT_PLAYBACK_RING_FRAMES: usize = 256;

/// Default broadcast channel capacity for outbound `VoiceEvent` subscribers.
pub const DEFAULT_EVENT_BUS_CAPACITY: usize = 256;

/// Unified error type for the voice coordinator and IPC server.
#[derive(Debug, Error)]
pub enum VoiceError {
    #[error("audio error: {0}")]
    Audio(#[from] audio_pipewire::AudioError),

    #[error("STT error: {0}")]
    Stt(#[from] SttError),

    #[error("TTS error: {0}")]
    Tts(#[from] TtsError),

    #[error("IPC transport error: {0}")]
    Ipc(#[from] IpcError),
}

/// Top-level configuration for the `lirai-voice` daemon.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VoiceDaemonConfig {
    pub socket_path: PathBuf,
    pub aec: AecConfig,
    pub vad: VadConfig,
    pub wake: WakeConfig,
    pub barge_in: BargeInConfig,
    pub stt: SttConfig,
    pub tts: TtsConfig,
    pub playback_ring_frames: usize,
    pub ai_mode: AiModeState,
}

impl Default for VoiceDaemonConfig {
    fn default() -> Self {
        Self {
            socket_path: SocketPaths::resolve().voice,
            aec: AecConfig::default(),
            vad: VadConfig::default(),
            wake: WakeConfig::default(),
            barge_in: BargeInConfig::default(),
            stt: SttConfig::default(),
            tts: TtsConfig::default(),
            playback_ring_frames: DEFAULT_PLAYBACK_RING_FRAMES,
            ai_mode: AiModeState::Enabled,
        }
    }
}

/// Full-duplex voice coordinator wiring Capture -> AEC -> VAD / Wake / Barge-In -> STT -> TTS.
pub struct VoiceCoordinator {
    playback_buffer: SpeakerPlaybackBuffer,
    aec: NlmsAec,
    vad: Box<dyn VadEngine>,
    wake: Box<dyn WakeWordEngine>,
    barge_in: BargeInController,
    stt: Box<dyn SttEngine>,
    tts: TtsStreamDispatcher,
    hotplug: MicHotplugManager,
    ai_mode: AiModeState,
    listening: bool,
    active_session_id: Option<String>,
    shutdown_requested: bool,
}

impl VoiceCoordinator {
    /// Creates a coordinator using platform-default audio/VAD/STT/TTS components.
    #[must_use]
    pub fn new(config: VoiceDaemonConfig, initial_devices: Vec<AudioDeviceInfo>) -> Self {
        let playback_buffer = SpeakerPlaybackBuffer::new(config.playback_ring_frames);
        let abort_handle = TtsAbortHandle::new();
        let aec = NlmsAec::new(config.aec.clone());
        let vad: Box<dyn VadEngine> = Box::new(SileroVadV5Adapter::new(config.vad.clone()));
        let wake: Box<dyn WakeWordEngine> = Box::new(OpenWakeWordAdapter::new(config.wake.clone()));
        let barge_in = BargeInController::new(
            config.barge_in.clone(),
            playback_buffer.clone(),
            abort_handle.clone(),
        );
        let stt: Box<dyn SttEngine> = Box::new(SherpaOnnxStt::new(config.stt.clone()));
        let tts = TtsStreamDispatcher::new(
            config.tts.clone(),
            playback_buffer.clone(),
            abort_handle,
        );
        let hotplug = MicHotplugManager::new(initial_devices);

        Self {
            playback_buffer,
            aec,
            vad,
            wake,
            barge_in,
            stt,
            tts,
            hotplug,
            ai_mode: config.ai_mode,
            listening: false,
            active_session_id: None,
            shutdown_requested: matches!(config.ai_mode, AiModeState::DisabledPureOs),
        }
    }

    /// Creates a coordinator with explicitly injected DSP/STT/TTS backends (ideal for deterministic tests).
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn with_components(
        playback_buffer: SpeakerPlaybackBuffer,
        aec: NlmsAec,
        vad: Box<dyn VadEngine>,
        wake: Box<dyn WakeWordEngine>,
        barge_in: BargeInController,
        stt: Box<dyn SttEngine>,
        tts: TtsStreamDispatcher,
        hotplug: MicHotplugManager,
        ai_mode: AiModeState,
    ) -> Self {
        Self {
            playback_buffer,
            aec,
            vad,
            wake,
            barge_in,
            stt,
            tts,
            hotplug,
            ai_mode,
            listening: false,
            active_session_id: None,
            shutdown_requested: matches!(ai_mode, AiModeState::DisabledPureOs),
        }
    }

    /// Returns a clone of the shared speaker playback buffer.
    #[must_use]
    pub fn playback_buffer(&self) -> SpeakerPlaybackBuffer {
        self.playback_buffer.clone()
    }

    /// Returns a clone of the lock-free TTS Barge-In abort handle.
    #[must_use]
    pub fn tts_abort_handle(&self) -> TtsAbortHandle {
        self.tts.abort_handle()
    }

    /// Returns live Two-Path NLMS AEC telemetry (ERLE dB, convergence, double-talk).
    #[must_use]
    pub fn aec_telemetry(&self) -> AecTelemetry {
        self.aec.telemetry()
    }

    /// Returns current microphone / fallback mode (`Microphone` or `TextFallback`).
    #[must_use]
    pub fn hotplug_mode(&self) -> &AudioInputMode {
        self.hotplug.mode()
    }

    /// Returns true if currently streaming user speech into STT.
    #[must_use]
    pub const fn is_listening(&self) -> bool {
        self.listening
    }

    /// Returns the current master AI lifecycle state.
    #[must_use]
    pub const fn ai_mode(&self) -> AiModeState {
        self.ai_mode
    }

    /// Returns true if Pure OS (`AI Off`) shutdown has been requested.
    #[must_use]
    pub const fn shutdown_requested(&self) -> bool {
        self.shutdown_requested
    }

    /// Mutable access to the TTS dispatcher for direct inspection or testing.
    pub fn tts_mut(&mut self) -> &mut TtsStreamDispatcher {
        &mut self.tts
    }

    /// Mutable access to the Two-Path NLMS AEC for direct convergence or testing.
    pub fn aec_mut(&mut self) -> &mut NlmsAec {
        &mut self.aec
    }

    /// Explicitly starts a listening turn (e.g. triggered by `Super+Space` or `"Hey Lirai"`).
    pub fn start_listening_session(&mut self, session_id: Option<String>) -> String {
        let sid = session_id.unwrap_or_else(|| format!("voice-{}", Uuid::new_v4()));
        self.stt.start_session(sid.clone());
        self.listening = true;
        self.active_session_id = Some(sid.clone());
        sid
    }

    /// Applies an AI mode transition (`Enabled`, `Sleeping`, or Pure OS `DisabledPureOs`).
    pub fn set_ai_mode(&mut self, mode: AiModeState) {
        self.ai_mode = mode;
        match mode {
            AiModeState::Enabled => {
                self.shutdown_requested = false;
            }
            AiModeState::Sleeping => {
                self.tts.abort_immediate();
                self.stt.abort_session();
                self.listening = false;
                self.active_session_id = None;
                self.vad.reset();
                self.wake.reset();
                self.barge_in.reset();
            }
            AiModeState::DisabledPureOs => {
                self.tts.abort_immediate();
                self.stt.abort_session();
                self.listening = false;
                self.active_session_id = None;
                self.shutdown_requested = true;
            }
        }
    }

    /// Processes a single full-duplex `10 ms` (`160`-sample @ `16 kHz`) microphone frame.
    ///
    /// Executes:
    /// 1. Synchronized far-end speaker reference lookup + Two-Path NLMS AEC echo cancellation.
    /// 2. `Silero VAD v5` / real DSP VAD speech probability & hysteresis decision.
    /// 3. If `tts_speaking`: Barge-In detection -> instant speaker flush + TTS abort + `VoiceEvent::Interrupt` (`< 30 ms`).
    /// 4. If idle: `openWakeWord` ("Hey Lirai") check -> `VoiceEvent::Wake`.
    /// 5. If listening: streaming `Sherpa-ONNX` STT -> `VoiceEvent::SttPartial` / `VoiceEvent::SttFinal`.
    pub fn process_duplex_frame(
        &mut self,
        mic_frame: &PcmFrame,
        far_end_override: Option<&PcmFrame>,
        now_ms: u64,
    ) -> Result<Vec<VoiceEvent>, VoiceError> {
        if self.ai_mode != AiModeState::Enabled || self.hotplug.is_text_fallback() {
            return Ok(Vec::new());
        }

        let tts_speaking = self.playback_buffer.is_speaking();
        let speaker_ref = match far_end_override {
            Some(ref_frame) => ref_frame.clone(),
            None => self
                .playback_buffer
                .pop_aec_reference(mic_frame.seq, now_ms),
        };

        // 1. Acoustic Echo Cancellation
        let clean_frame = self.aec.process_frame(mic_frame, &speaker_ref);

        // 2. Voice Activity Detection on echo-cancelled speech
        let vad_decision = self.vad.process_frame(&clean_frame);

        let mut events = Vec::new();

        // 3. Full-duplex Barge-In check while Lirai is speaking (< 30 ms)
        if tts_speaking {
            if let Some((interrupt_event, _flushed)) =
                self.barge_in
                    .evaluate_frame(true, &vad_decision, now_ms)
            {
                // Ensure chunker & active TTS session state are also dropped cleanly.
                let _ = self.tts.abort_immediate();
                events.push(interrupt_event);
                // Immediately begin listening to capture the user's interrupting utterance.
                self.start_listening_session(None);
            }
        }

        // 4. Passive wake-word spotting when idle
        if !self.listening {
            if let Some(wake_event) = self.wake.process_frame(&clean_frame, &vad_decision) {
                events.push(wake_event);
                self.start_listening_session(None);
            }
        }

        // 5. Active streaming STT recognition
        if self.listening {
            if let Some(stt_out) = self.stt.feed_frame(&clean_frame, vad_decision.is_speech)? {
                let is_final = matches!(stt_out.event, VoiceEvent::SttFinal { .. });
                events.push(stt_out.event);
                if is_final {
                    self.listening = false;
                    self.active_session_id = None;
                    self.wake.reset();
                }
            }
        }

        Ok(events)
    }

    /// Processes a PipeWire microphone hotplug event without ever panicking (Section 4.6).
    ///
    /// Automatically switches to a fallback mic or transitions into `TextFallback` (`Super+Space`),
    /// resetting AEC weights for the new acoustic path.
    pub fn handle_hotplug_event(&mut self, dev_event: AudioDeviceEvent) -> Option<VoiceEvent> {
        let emitted = self.hotplug.handle_event(dev_event);
        if emitted.is_some() {
            // New mic (or disconnect) invalidates previous speaker-to-mic acoustic echo path.
            self.aec.reset();
            self.vad.reset();
            if self.hotplug.is_text_fallback() {
                self.stt.abort_session();
                self.listening = false;
                self.active_session_id = None;
            }
        }
        emitted
    }

    /// Handles an inbound [`VoiceEvent`] received over `voice.sock` from `lirai-brain` or `lirai-hud`.
    ///
    /// Returns the outbound [`VoiceEvent`]s to broadcast to connected IPC peers along with any
    /// synthesized TTS chunks produced.
    pub fn handle_inbound_event(
        &mut self,
        event: VoiceEvent,
    ) -> Result<(Vec<VoiceEvent>, Vec<TtsSynthesizedChunk>), VoiceError> {
        if self.ai_mode == AiModeState::DisabledPureOs {
            return Ok((Vec::new(), Vec::new()));
        }

        match event {
            VoiceEvent::Wake {
                keyword,
                confidence,
                timestamp_ms,
            } => {
                // External wake (e.g. Super+Space hotkey): interrupt TTS if speaking and start listening.
                if self.playback_buffer.is_speaking() {
                    let _ = self.tts.abort_immediate();
                }
                self.start_listening_session(None);
                Ok((
                    vec![VoiceEvent::Wake {
                        keyword,
                        confidence,
                        timestamp_ms,
                    }],
                    Vec::new(),
                ))
            }
            VoiceEvent::Interrupt {
                reason,
                barge_in_latency_ms,
                timestamp_ms,
            } => {
                let _ = self.tts.abort_immediate();
                self.barge_in.reset();
                Ok((
                    vec![VoiceEvent::Interrupt {
                        reason,
                        barge_in_latency_ms,
                        timestamp_ms,
                    }],
                    Vec::new(),
                ))
            }
            VoiceEvent::SpeakChunk {
                session_id,
                chunk_index,
                text,
                language,
                is_final,
            } => {
                let chunks = match self
                    .tts
                    .push_speak_chunk(&session_id, &text, &language, is_final)
                {
                    Ok(c) => c,
                    Err(TtsError::Aborted) => return Ok((Vec::new(), Vec::new())),
                    Err(err) => return Err(VoiceError::Tts(err)),
                };
                let resolved_lang = chunks
                    .first()
                    .map(|c| c.language.clone())
                    .unwrap_or_else(|| {
                        if language.trim().is_empty() {
                            "id".to_string()
                        } else {
                            language
                        }
                    });
                Ok((
                    vec![VoiceEvent::SpeakChunk {
                        session_id,
                        chunk_index,
                        text,
                        language: resolved_lang,
                        is_final,
                    }],
                    chunks,
                ))
            }
            VoiceEvent::AudioFiller {
                session_id,
                phrase,
                language,
                ..
            } => {
                let custom = if phrase.trim().is_empty() {
                    None
                } else {
                    Some(phrase.as_str())
                };
                let (filler_event, chunk, _elapsed_ms) =
                    self.tts.emit_audio_filler(&session_id, &language, custom)?;
                Ok((vec![filler_event], vec![chunk]))
            }
            VoiceEvent::MicHotplug {
                device_name,
                connected,
                fallback_to_text,
            } => {
                let ev = if connected {
                    self.handle_hotplug_event(AudioDeviceEvent::Connected(
                        AudioDeviceInfo::microphone(device_name.clone(), device_name.clone(), true),
                    ))
                } else {
                    self.handle_hotplug_event(AudioDeviceEvent::Disconnected {
                        device_id: device_name.clone(),
                        device_name: device_name.clone(),
                    })
                };
                let outbound = ev.unwrap_or(VoiceEvent::MicHotplug {
                    device_name,
                    connected,
                    fallback_to_text,
                });
                Ok((vec![outbound], Vec::new()))
            }
            other @ (VoiceEvent::SttPartial { .. } | VoiceEvent::SttFinal { .. }) => {
                Ok((vec![other], Vec::new()))
            }
        }
    }
}

/// Async IPC server bound to `$XDG_RUNTIME_DIR/lirai/voice.sock` (`IpcListener` / `IpcStream`).
///
/// Exchanges framed JSON [`VoiceEvent`] messages with `lirai-brain` and `lirai-hud`,
/// supports `lirai-hud`'s `hud_subscribe` handshake, and shuts down cleanly on `SIGTERM`
/// or Pure OS (`AiModeState::DisabledPureOs`) transitions.
pub struct VoiceIpcServer {
    listener: IpcListener,
    coordinator: Arc<Mutex<VoiceCoordinator>>,
    event_tx: broadcast::Sender<VoiceEvent>,
    shutdown_tx: watch::Sender<bool>,
}

impl VoiceIpcServer {
    /// Binds a new async voice IPC server at `socket_path`.
    pub async fn bind(
        socket_path: impl AsRef<Path>,
        coordinator: Arc<Mutex<VoiceCoordinator>>,
    ) -> Result<Self, VoiceError> {
        let listener = IpcListener::bind(socket_path).await?;
        let (event_tx, _) = broadcast::channel(DEFAULT_EVENT_BUS_CAPACITY);
        let (shutdown_tx, _) = watch::channel(false);
        Ok(Self {
            listener,
            coordinator,
            event_tx,
            shutdown_tx,
        })
    }

    /// Returns the bound IPC socket path.
    #[must_use]
    pub fn socket_path(&self) -> &Path {
        self.listener.path()
    }

    /// Returns a shared handle to the underlying [`VoiceCoordinator`].
    #[must_use]
    pub fn coordinator(&self) -> Arc<Mutex<VoiceCoordinator>> {
        Arc::clone(&self.coordinator)
    }

    /// Returns a broadcast sender for publishing pipeline events to all IPC clients.
    #[must_use]
    pub fn event_sender(&self) -> broadcast::Sender<VoiceEvent> {
        self.event_tx.clone()
    }

    /// Subscribes to all outbound [`VoiceEvent`]s published by this server.
    #[must_use]
    pub fn subscribe_events(&self) -> broadcast::Receiver<VoiceEvent> {
        self.event_tx.subscribe()
    }

    /// Returns a clone of the shutdown watch sender (for `SIGTERM` / Pure OS teardown).
    #[must_use]
    pub fn shutdown_sender(&self) -> watch::Sender<bool> {
        self.shutdown_tx.clone()
    }

    /// Triggers graceful server shutdown.
    pub fn trigger_shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
    }

    /// Runs the accept loop until a shutdown signal is received.
    pub async fn run(self) -> Result<(), VoiceError> {
        let mut shutdown_rx = self.shutdown_tx.subscribe();
        tracing::info!(
            socket = %self.listener.path().display(),
            "lirai-voice IPC server listening"
        );

        loop {
            if *shutdown_rx.borrow() {
                break;
            }

            tokio::select! {
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        tracing::info!("lirai-voice IPC server received shutdown signal");
                        break;
                    }
                }
                accept_res = self.listener.accept() => {
                    match accept_res {
                        Ok(stream) => {
                            let coord = Arc::clone(&self.coordinator);
                            let ev_tx = self.event_tx.clone();
                            let sd_tx = self.shutdown_tx.clone();
                            tokio::spawn(async move {
                                handle_ipc_client(stream, coord, ev_tx, sd_tx).await;
                            });
                        }
                        Err(err) => {
                            tracing::warn!(error = %err, "voice IPC accept failed");
                        }
                    }
                }
            }
        }

        // Abort any active TTS playback cleanly on daemon teardown.
        let mut coord = self.coordinator.lock().await;
        let _ = coord.tts_mut().abort_immediate();
        Ok(())
    }
}

async fn handle_ipc_client(
    stream: IpcStream,
    coordinator: Arc<Mutex<VoiceCoordinator>>,
    event_tx: broadcast::Sender<VoiceEvent>,
    shutdown_tx: watch::Sender<bool>,
) {
    let (mut reader, mut writer) = stream.into_split();
    let mut event_rx = event_tx.subscribe();
    let mut shutdown_rx = shutdown_tx.subscribe();

    let writer_task = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                }
                recv = event_rx.recv() => {
                    match recv {
                        Ok(voice_event) => {
                            if writer.send(&voice_event).await.is_err() {
                                break;
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
            }
        }
    });

    let mut read_shutdown = shutdown_tx.subscribe();
    loop {
        tokio::select! {
            _ = read_shutdown.changed() => {
                if *read_shutdown.borrow() {
                    break;
                }
            }
            frame = reader.recv_opt::<serde_json::Value>() => {
                match frame {
                    Ok(Some(raw_value)) => {
                        if let Err(err) = dispatch_raw_ipc_frame(
                            raw_value,
                            &coordinator,
                            &event_tx,
                            &shutdown_tx,
                        ).await {
                            tracing::warn!(error = %err, "failed to dispatch inbound voice IPC frame");
                        }
                    }
                    Ok(None) => break,
                    Err(err) => {
                        tracing::debug!(error = %err, "voice IPC peer disconnected");
                        break;
                    }
                }
            }
        }
    }

    writer_task.abort();
}

async fn dispatch_raw_ipc_frame(
    raw_value: serde_json::Value,
    coordinator: &Arc<Mutex<VoiceCoordinator>>,
    event_tx: &broadcast::Sender<VoiceEvent>,
    shutdown_tx: &watch::Sender<bool>,
) -> Result<(), VoiceError> {
    // 1. Direct lirai-proto VoiceEvent frame
    if let Ok(voice_event) = serde_json::from_value::<VoiceEvent>(raw_value.clone()) {
        let outbound = {
            let mut coord = coordinator.lock().await;
            let (events, _chunks) = coord.handle_inbound_event(voice_event)?;
            events
        };
        for ev in outbound {
            let _ = event_tx.send(ev);
        }
        return Ok(());
    }

    // 2. HudEvent frames (e.g. AiModeChanged for Pure OS shutdown, or wrapped VoiceUpdate)
    if let Ok(hud_event) = serde_json::from_value::<HudEvent>(raw_value.clone()) {
        match hud_event {
            HudEvent::AiModeChanged { state, .. } => {
                let mut coord = coordinator.lock().await;
                coord.set_ai_mode(state);
                if coord.shutdown_requested() {
                    tracing::info!("Pure OS (AI Off) mode activated — shutting down lirai-voice");
                    let _ = shutdown_tx.send(true);
                }
            }
            HudEvent::VoiceUpdate(voice_event) => {
                let outbound = {
                    let mut coord = coordinator.lock().await;
                    let (events, _chunks) = coord.handle_inbound_event(voice_event)?;
                    events
                };
                for ev in outbound {
                    let _ = event_tx.send(ev);
                }
            }
            _ => {}
        }
        return Ok(());
    }

    // 3. lirai-hud subscription handshake (`{"event": "hud_subscribe", ...}`)
    let event_tag = raw_value
        .get("event")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if event_tag == "hud_subscribe" {
        let fallback_notice = {
            let coord = coordinator.lock().await;
            if let AudioInputMode::TextFallback { .. } = coord.hotplug_mode() {
                Some(VoiceEvent::MicHotplug {
                    device_name: "none".to_string(),
                    connected: false,
                    fallback_to_text: true,
                })
            } else {
                None
            }
        };
        if let Some(ev) = fallback_notice {
            let _ = event_tx.send(ev);
        }
    }

    Ok(())
}
