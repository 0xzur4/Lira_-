//! Comprehensive Step 6 verification suite for `lirai-voice`.
//!
//! Verifies all mandatory Lirai OS v2.1 voice engine requirements natively on Windows & Linux:
//! 1. Two-Path NLMS AEC DSP: `ERLE > 10 dB` on synthetic speaker bleed + near-end speech preservation.
//! 2. End-to-end streaming voice pipeline latency (`audio -> AEC -> VAD -> STT -> first TTS chunk`) `< 350 ms`
//!    and first TTS chunk `< 40 ms`.
//! 3. Barge-In interrupt mid-TTS: speaker playback flushes & `VoiceEvent::Interrupt` emitted `< 30 ms`,
//!    remaining queued clauses aborted immediately.
//! 4. `/think` Audio Filler emission `< 150 ms` + accurate ID (`Piper id_ID`) vs EN (`Kokoro-82M`) routing.
//! 5. Crash-free microphone hotplug recovery: active mic unplug -> fallback mic -> `TextFallback` (`Super+Space`) -> recovery.
//! 6. Async IPC round-trip over `IpcListener`/`IpcStream` + HUD `hud_subscribe` + Pure OS (`AI Off`) clean shutdown.

use std::f32::consts::TAU;
use std::sync::Arc;
use std::time::{Duration, Instant};

use lirai_proto::{AiModeState, HudEvent, IpcStream, SocketPaths, VoiceEvent};
use lirai_voice::audio_pipewire::{
    spawn_hotplug_recovery_task, AecConfig, AudioDeviceEvent, AudioDeviceInfo, AudioInputMode,
    MicHotplugManager, MockAudioBackend, NlmsAec, PcmFrame, SpeakerPlaybackBuffer, FRAME_SAMPLES,
    SAMPLE_RATE_HZ, TEXT_FALLBACK_SHORTCUT,
};
use lirai_voice::stt_stream::{ScriptedStreamingDecoder, SherpaOnnxStt, SttConfig, SttEngine};
use lirai_voice::tts_stream::{
    route_tts_backend, TtsAbortHandle, TtsConfig, TtsError, TtsStreamDispatcher, TtsVoiceBackend,
    AUDIO_FILLER_BUDGET_MS, DEFAULT_FILLER_EN, DEFAULT_FILLER_ID, FIRST_CLAUSE_TTS_BUDGET_MS,
};
use lirai_voice::vad_wake::{
    BargeInConfig, BargeInController, OpenWakeWordAdapter, SileroVadV5Adapter, VadConfig,
    WakeConfig, BARGE_IN_BUDGET_MS,
};
use lirai_voice::{VoiceCoordinator, VoiceDaemonConfig, VoiceIpcServer};
use tokio::sync::{broadcast, mpsc, Mutex};

/// Deterministic LCG PRNG for reproducible acoustic broadband far-end test excitation.
struct DeterministicRng(u64);

impl DeterministicRng {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_f32_signed(&mut self) -> f32 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        let bits = ((self.0 >> 40) as u32) as f32 / (1u32 << 24) as f32;
        bits * 2.0 - 1.0
    }
}

/// Generates a rich multi-formant + broadband synthetic far-end speaker signal.
fn generate_far_end_samples(total_samples: usize) -> Vec<f32> {
    let mut rng = DeterministicRng::new(0x5EED_C0DE_1600);
    let sr = SAMPLE_RATE_HZ as f32;
    (0..total_samples)
        .map(|n| {
            let t = n as f32 / sr;
            let noise = rng.next_f32_signed() * 0.35;
            let voice = 0.25 * (TAU * 310.0 * t).sin()
                + 0.20 * (TAU * 920.0 * t).sin()
                + 0.15 * (TAU * 1840.0 * t).sin();
            ((noise + voice) * 0.55).clamp(-0.95, 0.95)
        })
        .collect()
}

/// Generates distinct near-end user speech-band waveform (`480 Hz + 1280 Hz + 2150 Hz`).
fn generate_near_end_speech_samples(total_samples: usize, start_offset: usize, amp: f32) -> Vec<f32> {
    let sr = SAMPLE_RATE_HZ as f32;
    (0..total_samples)
        .map(|i| {
            let t = (start_offset + i) as f32 / sr;
            let env = 0.65 + 0.35 * (TAU * 4.5 * t).sin().abs();
            let formants = 0.45 * (TAU * 480.0 * t).sin()
                + 0.35 * (TAU * 1280.0 * t).sin()
                + 0.20 * (TAU * 2150.0 * t).sin();
            (formants * env * amp).clamp(-0.95, 0.95)
        })
        .collect()
}

/// Simulates a multi-path laptop acoustic echo impulse response (`h[14]=0.55, h[31]=-0.24, h[58]=0.11`).
fn convolve_room_echo(far_end: &[f32]) -> Vec<f32> {
    let taps = [(14usize, 0.55_f32), (31usize, -0.24_f32), (58usize, 0.11_f32)];
    let mut echo = vec![0.0_f32; far_end.len()];
    for n in 0..far_end.len() {
        let mut acc = 0.0_f32;
        for &(delay, gain) in &taps {
            if n >= delay {
                acc += gain * far_end[n - delay];
            }
        }
        echo[n] = acc;
    }
    echo
}

fn slice_to_frames(samples: &[f32], start_seq: u64) -> Vec<PcmFrame> {
    samples
        .chunks_exact(FRAME_SAMPLES)
        .enumerate()
        .map(|(i, chunk)| {
            let seq = start_seq + i as u64;
            PcmFrame::new(chunk.to_vec(), seq, seq * 10)
        })
        .collect()
}

fn normalized_correlation(a: &[f32], b: &[f32]) -> f32 {
    let n = a.len().min(b.len());
    let mut dot = 0.0_f64;
    let mut na = 0.0_f64;
    let mut nb = 0.0_f64;
    for i in 0..n {
        let x = f64::from(a[i]);
        let y = f64::from(b[i]);
        dot += x * y;
        na += x * x;
        nb += y * y;
    }
    if na < 1e-12 || nb < 1e-12 {
        return 0.0;
    }
    (dot / (na.sqrt() * nb.sqrt())) as f32
}

#[test]
fn test_nlms_aec_attenuates_speaker_bleed_and_preserves_near_end_speech() {
    // 180 frames (1.8 s) convergence + 40 frames (0.4 s) double-talk evaluation
    let total_frames = 220;
    let far_samples = generate_far_end_samples(total_frames * FRAME_SAMPLES);
    let echo_samples = convolve_room_echo(&far_samples);

    let converge_frames = 180;
    let dt_frames = total_frames - converge_frames;
    let near_end_dt = generate_near_end_speech_samples(
        dt_frames * FRAME_SAMPLES,
        converge_frames * FRAME_SAMPLES,
        0.38,
    );

    let far_frames = slice_to_frames(&far_samples, 0);
    let echo_frames = slice_to_frames(&echo_samples, 0);

    let mut aec = NlmsAec::new(AecConfig::default());

    // Phase 1: Pure far-end speaker echo (verify ERLE > 10 dB after convergence)
    let mut post_conv_mic = Vec::new();
    let mut post_conv_res = Vec::new();
    for i in 0..converge_frames {
        let residual = aec.process_frame(&echo_frames[i], &far_frames[i]);
        if i >= 120 {
            post_conv_mic.push(echo_frames[i].clone());
            post_conv_res.push(residual);
        }
    }

    let erle_db = NlmsAec::compute_erle_db(&post_conv_mic, &post_conv_res);
    let telemetry = aec.telemetry();
    assert!(
        erle_db > 10.0,
        "expected NLMS AEC ERLE > 10 dB on synthetic speaker bleed, got {erle_db:.2} dB"
    );
    assert!(
        telemetry.filter_converged,
        "expected AEC filter_converged=true, telemetry={telemetry:?}"
    );

    // Phase 2: Double-talk (near-end user speech + simultaneous speaker bleed)
    let near_frames = slice_to_frames(&near_end_dt, converge_frames as u64);
    let mut cleaned_dt_samples = Vec::with_capacity(dt_frames * FRAME_SAMPLES);
    let mut raw_dt_samples = Vec::with_capacity(dt_frames * FRAME_SAMPLES);

    for j in 0..dt_frames {
        let idx = converge_frames + j;
        let mixed: Vec<f32> = echo_frames[idx]
            .samples
            .iter()
            .zip(near_frames[j].samples.iter())
            .map(|(&e, &s)| (e + s).clamp(-1.0, 1.0))
            .collect();
        raw_dt_samples.extend_from_slice(&mixed);
        let mic_frame = PcmFrame::new(mixed, idx as u64, idx as u64 * 10);
        let clean = aec.process_frame(&mic_frame, &far_frames[idx]);
        cleaned_dt_samples.extend_from_slice(&clean.samples);
    }

    let raw_corr = normalized_correlation(&raw_dt_samples, &near_end_dt);
    let clean_corr = normalized_correlation(&cleaned_dt_samples, &near_end_dt);
    assert!(
        clean_corr > 0.85 && clean_corr > raw_corr + 0.15,
        "expected AEC to preserve near-end speech cleanly while removing speaker bleed (clean_corr={clean_corr:.3}, raw_corr={raw_corr:.3})"
    );
}

#[test]
fn test_e2e_streaming_voice_pipeline_under_350ms() {
    let playback = SpeakerPlaybackBuffer::new(256);
    let abort = TtsAbortHandle::new();

    let mut stt_cfg = SttConfig::default();
    stt_cfg.endpoint_silence_ms = 30;
    let decoder = ScriptedStreamingDecoder::new(
        vec!["Tolong ubah tema senja dan buka LibreOffice".to_string()],
        2,
    );
    let stt: Box<dyn SttEngine> = Box::new(SherpaOnnxStt::with_decoder(stt_cfg, Box::new(decoder)));
    let tts = TtsStreamDispatcher::new(TtsConfig::default(), playback.clone(), abort.clone());
    let barge_in = BargeInController::new(BargeInConfig::default(), playback.clone(), abort);
    let hotplug = MicHotplugManager::new(vec![AudioDeviceInfo::microphone(
        "mic-1",
        "PipeWire Studio Mic",
        true,
    )]);

    let mut coord = VoiceCoordinator::with_components(
        playback.clone(),
        NlmsAec::new(AecConfig::default()),
        Box::new(SileroVadV5Adapter::new(VadConfig::default())),
        Box::new(OpenWakeWordAdapter::new(WakeConfig::default())),
        barge_in,
        stt,
        tts,
        hotplug,
        AiModeState::Enabled,
    );

    // Trigger wake word / active turn
    coord.start_listening_session(Some("sess-e2e".to_string()));

    let speech_samples = generate_near_end_speech_samples(14 * FRAME_SAMPLES, 0, 0.32);
    let speech_frames = slice_to_frames(&speech_samples, 0);

    let pipeline_started = Instant::now();
    let mut partial_count = 0usize;
    let mut final_transcript: Option<(String, String)> = None;

    // Stream 14 speech frames -> AEC -> VAD -> Sherpa-ONNX STT
    for frame in &speech_frames {
        let events = coord
            .process_duplex_frame(frame, None, frame.timestamp_ms)
            .unwrap();
        for ev in events {
            match ev {
                VoiceEvent::SttPartial { .. } => partial_count += 1,
                VoiceEvent::SttFinal { text, language, .. } => {
                    final_transcript = Some((text, language));
                }
                _ => {}
            }
        }
    }

    // Feed trailing silence frames until endpointed SttFinal triggers
    for i in 14..45 {
        let sil = PcmFrame::silence(i, i * 10);
        let events = coord.process_duplex_frame(&sil, None, i * 10).unwrap();
        for ev in events {
            if let VoiceEvent::SttFinal { text, language, .. } = ev {
                final_transcript = Some((text, language));
            }
        }
        if final_transcript.is_some() {
            break;
        }
    }

    assert!(partial_count >= 2, "expected live incremental SttPartial events");
    let (text, lang) = final_transcript.expect("expected finalized SttFinal event");
    assert_eq!(text, "Tolong ubah tema senja dan buka LibreOffice");
    assert_eq!(lang, "id");

    // Fast-path /no_think first "speech" clause arrives from lirai-brain -> TTS first chunk!
    let tts_started = Instant::now();
    let (out_events, tts_chunks) = coord
        .handle_inbound_event(VoiceEvent::SpeakChunk {
            session_id: "sess-e2e".to_string(),
            chunk_index: 0,
            text: "Baik, saya ubah tema senja sekarang.".to_string(),
            language: lang,
            is_final: false,
        })
        .unwrap();
    let first_tts_chunk_ms = tts_started.elapsed().as_millis() as u64;
    let total_e2e_ms = pipeline_started.elapsed().as_millis() as u64;

    assert_eq!(out_events.len(), 1);
    assert_eq!(tts_chunks.len(), 1);
    assert_eq!(tts_chunks[0].backend, TtsVoiceBackend::PiperId);
    assert!(!tts_chunks[0].frames.is_empty());
    assert!(playback.queued_frames() > 0);
    assert!(
        first_tts_chunk_ms < FIRST_CLAUSE_TTS_BUDGET_MS,
        "first TTS clause took {first_tts_chunk_ms} ms >= {FIRST_CLAUSE_TTS_BUDGET_MS} ms"
    );
    assert!(
        total_e2e_ms < 350,
        "total E2E streaming voice pipeline took {total_e2e_ms} ms >= 350 ms budget"
    );
}

#[test]
fn test_barge_in_flushes_playback_and_emits_interrupt_under_30ms() {
    let playback = SpeakerPlaybackBuffer::new(256);
    let abort = TtsAbortHandle::new();

    let mut coord = VoiceCoordinator::with_components(
        playback.clone(),
        NlmsAec::new(AecConfig::default()),
        Box::new(SileroVadV5Adapter::new(VadConfig::default())),
        Box::new(OpenWakeWordAdapter::new(WakeConfig::default())),
        BargeInController::new(BargeInConfig::default(), playback.clone(), abort.clone()),
        Box::new(SherpaOnnxStt::with_decoder(
            SttConfig::default(),
            Box::new(ScriptedStreamingDecoder::new(
                vec!["Tunggu, batalkan saja".to_string()],
                2,
            )),
        )),
        TtsStreamDispatcher::new(TtsConfig::default(), playback.clone(), abort.clone()),
        MicHotplugManager::new(vec![AudioDeviceInfo::microphone("mic-1", "Mic", true)]),
        AiModeState::Enabled,
    );

    // 1. Pre-converge AEC lightly on speaker bleed path so double-talk barge-in is clean
    let far_conv = generate_far_end_samples(140 * FRAME_SAMPLES);
    let echo_conv = convolve_room_echo(&far_conv);
    let far_conv_frames = slice_to_frames(&far_conv, 0);
    let echo_conv_frames = slice_to_frames(&echo_conv, 0);
    for i in 0..140 {
        let _ = coord
            .aec_mut()
            .process_frame(&echo_conv_frames[i], &far_conv_frames[i]);
    }

    // 2. Start multi-clause TTS playback so `tts_speaking == true` and queue is loaded
    let (_events, chunks) = coord
        .handle_inbound_event(VoiceEvent::SpeakChunk {
            session_id: "sess-barge".to_string(),
            chunk_index: 0,
            text: "Saya sedang membuka dokumen laporan tahunan Anda sekarang. Mohon tunggu sebentar sampai proses selesai."
                .to_string(),
            language: "id".to_string(),
            is_final: false,
        })
        .unwrap();
    assert!(!chunks.is_empty());
    assert!(playback.is_speaking());
    assert!(
        playback.queued_frames() >= 15,
        "expected active TTS playback frames queued, got {}",
        playback.queued_frames()
    );
    let active_tts_token = abort.current_generation();
    let active_playback_epoch = playback.current_epoch();

    // 3. User suddenly speaks mid-TTS (near-end barge-in speech mixed with speaker bleed)
    let user_barge_samples = generate_near_end_speech_samples(6 * FRAME_SAMPLES, 0, 0.48);
    let user_barge_frames = slice_to_frames(&user_barge_samples, 200);

    let barge_started = Instant::now();
    let mut interrupt_event: Option<VoiceEvent> = None;

    for (idx, user_frame) in user_barge_frames.iter().enumerate() {
        let speaker_ref = playback
            .pop_next_playback_frame()
            .unwrap_or_else(|| PcmFrame::silence(200 + idx as u64, 2000 + idx as u64 * 10));
        // Mix attenuated speaker bleed + loud near-end user interruption
        let mic_samples: Vec<f32> = user_frame
            .samples
            .iter()
            .zip(speaker_ref.samples.iter())
            .map(|(&u, &s)| (u + 0.25 * s).clamp(-1.0, 1.0))
            .collect();
        let mic = PcmFrame::new(mic_samples, user_frame.seq, user_frame.timestamp_ms);

        let emitted = coord
            .process_duplex_frame(&mic, Some(&speaker_ref), mic.timestamp_ms)
            .unwrap();
        for ev in emitted {
            if matches!(ev, VoiceEvent::Interrupt { .. }) {
                interrupt_event = Some(ev);
                break;
            }
        }
        if interrupt_event.is_some() {
            break;
        }
    }

    let measured_wall_ms = barge_started.elapsed().as_millis() as u32;
    let ev = interrupt_event.expect("expected VoiceEvent::Interrupt on mid-TTS user speech");

    match ev {
        VoiceEvent::Interrupt {
            reason,
            barge_in_latency_ms,
            ..
        } => {
            assert_eq!(reason, "user_barge_in");
            assert!(
                barge_in_latency_ms < BARGE_IN_BUDGET_MS,
                "reported barge-in latency {barge_in_latency_ms} ms >= {BARGE_IN_BUDGET_MS} ms"
            );
        }
        other => panic!("expected Interrupt, got {other:?}"),
    }

    assert!(
        measured_wall_ms < BARGE_IN_BUDGET_MS,
        "measured barge-in wall-clock {measured_wall_ms} ms >= {BARGE_IN_BUDGET_MS} ms"
    );
    assert_eq!(
        playback.queued_frames(),
        0,
        "speaker playback queue must be completely flushed on Barge-In"
    );
    assert!(
        !playback.is_speaking(),
        "tts_speaking flag must flip false immediately on Barge-In"
    );
    assert!(abort.is_aborted(), "TtsAbortHandle must be flagged aborted");
    assert!(
        !abort.is_active(active_tts_token),
        "prior TTS generation token must be invalidated immediately"
    );
    assert!(
        coord.is_listening(),
        "coordinator must transition directly into listening mode after Barge-In"
    );

    // 4. Stale remaining TTS chunks for the aborted utterance must drop immediately
    let stale_pushed = playback.push_frames_for_epoch(
        active_playback_epoch,
        vec![PcmFrame::silence(999, 9990)],
    );
    assert_eq!(stale_pushed, 0, "stale epoch frames must be dropped");

    // Re-checking abort inside TtsStreamDispatcher directly:
    let abort2 = TtsAbortHandle::new();
    let playback2 = SpeakerPlaybackBuffer::new(64);
    let mut tts2 = TtsStreamDispatcher::new(TtsConfig::default(), playback2, abort2.clone());
    tts2.begin_session("sess-drop");
    abort2.trigger_abort();
    let res = tts2.push_speak_chunk("sess-drop", "Sisa kalimat yang harus gugur.", "id", true);
    assert!(matches!(res, Err(TtsError::Aborted)));
}

#[test]
fn test_think_audio_filler_under_150ms_and_id_en_tts_routing() {
    let playback = SpeakerPlaybackBuffer::new(256);
    let abort = TtsAbortHandle::new();
    let mut tts = TtsStreamDispatcher::new(TtsConfig::default(), playback.clone(), abort);

    // 1. Indonesian /think Audio Filler (< 150 ms)
    let id_start = Instant::now();
    let (id_evt, id_chunk, id_elapsed) = tts.emit_audio_filler("think-id", "id", None).unwrap();
    let id_wall = id_start.elapsed().as_millis() as u64;
    assert!(
        id_elapsed < u64::from(AUDIO_FILLER_BUDGET_MS)
            && id_wall < u64::from(AUDIO_FILLER_BUDGET_MS),
        "ID /think filler exceeded 150 ms budget (reported={id_elapsed} ms, wall={id_wall} ms)"
    );
    assert_eq!(id_chunk.backend, TtsVoiceBackend::PiperId);
    assert_eq!(id_chunk.backend.engine_id(), "Piper id_ID");
    assert_eq!(id_chunk.clause_text, DEFAULT_FILLER_ID);
    assert!(matches!(
        id_evt,
        VoiceEvent::AudioFiller {
            ref phrase,
            ref language,
            latency_budget_ms: 150,
            ..
        } if phrase == DEFAULT_FILLER_ID && language == "id"
    ));

    // 2. English /think Audio Filler (< 150 ms)
    let en_start = Instant::now();
    let (en_evt, en_chunk, en_elapsed) = tts.emit_audio_filler("think-en", "en", None).unwrap();
    let en_wall = en_start.elapsed().as_millis() as u64;
    assert!(
        en_elapsed < u64::from(AUDIO_FILLER_BUDGET_MS)
            && en_wall < u64::from(AUDIO_FILLER_BUDGET_MS),
        "EN /think filler exceeded 150 ms budget (reported={en_elapsed} ms, wall={en_wall} ms)"
    );
    assert_eq!(en_chunk.backend, TtsVoiceBackend::KokoroEn);
    assert_eq!(en_chunk.backend.engine_id(), "Kokoro-82M");
    assert_eq!(en_chunk.clause_text, DEFAULT_FILLER_EN);
    assert!(matches!(
        en_evt,
        VoiceEvent::AudioFiller {
            ref phrase,
            ref language,
            latency_budget_ms: 150,
            ..
        } if phrase == DEFAULT_FILLER_EN && language == "en"
    ));

    // 3. Automatic ID vs EN clause routing accuracy (Piper id_ID vs Kokoro-82M)
    let id_cases = [
        "Baik, saya ubah tema desktop menjadi mode senja sekarang.",
        "Tolong tunggu sebentar, saya sedang membuka aplikasi Blender untuk Anda.",
        "Snapshot BTRFS sudah berhasil disimpan sebelum perubahan file.",
    ];
    for text in id_cases {
        let (backend, lang) = route_tts_backend(text, Some("auto"));
        assert_eq!(backend, TtsVoiceBackend::PiperId, "wrong backend for ID: {text}");
        assert_eq!(lang, "id");
    }

    let en_cases = [
        "Sure, I am switching your desktop theme to dark mode right now.",
        "Please wait a moment while I open the browser window and search your files.",
        "The security shield is enabled and all changes can be undone cleanly.",
    ];
    for text in en_cases {
        let (backend, lang) = route_tts_backend(text, Some("auto"));
        assert_eq!(backend, TtsVoiceBackend::KokoroEn, "wrong backend for EN: {text}");
        assert_eq!(lang, "en");
    }

    // 4. First clause streaming latency < 40 ms
    let clause_start = Instant::now();
    let chunks = tts
        .push_speak_chunk(
            "stream-en",
            "Opening your documents now. Please tell me if you need anything else.",
            "auto",
            true,
        )
        .unwrap();
    let clause_ms = clause_start.elapsed().as_millis() as u64;
    assert_eq!(chunks.len(), 2);
    assert_eq!(chunks[0].backend, TtsVoiceBackend::KokoroEn);
    assert_eq!(chunks[1].backend, TtsVoiceBackend::KokoroEn);
    assert!(
        clause_ms < FIRST_CLAUSE_TTS_BUDGET_MS,
        "streaming TTS took {clause_ms} ms >= {FIRST_CLAUSE_TTS_BUDGET_MS} ms"
    );
}

#[tokio::test]
async fn test_mic_hotplug_switches_to_fallback_and_text_fallback_without_crash() {
    let usb_mic = AudioDeviceInfo::microphone("pw-usb-1", "USB Podcast Mic", true);
    let builtin_mic = AudioDeviceInfo::microphone("pw-int-2", "Built-in Laptop Mic", false);
    let bt_mic = AudioDeviceInfo::microphone("pw-bt-3", "Bluetooth Headset Mic", true);

    let playback = SpeakerPlaybackBuffer::new(64);
    let mock_backend = Arc::new(MockAudioBackend::new(
        vec![usb_mic.clone(), builtin_mic.clone()],
        playback,
    ));
    let manager = Arc::new(std::sync::Mutex::new(MicHotplugManager::new(vec![
        usb_mic.clone(),
        builtin_mic.clone(),
    ])));

    let (dev_tx, dev_rx) = mpsc::channel::<AudioDeviceEvent>(16);
    let (event_tx, mut event_rx) = broadcast::channel::<VoiceEvent>(16);
    let task = spawn_hotplug_recovery_task(
        Arc::clone(&manager),
        Arc::clone(&mock_backend) as Arc<dyn lirai_voice::audio_pipewire::AudioBackend>,
        dev_rx,
        event_tx,
    );

    // 1. Unplug active USB mic -> seamlessly switches to Built-in Laptop Mic
    mock_backend.remove_device("pw-usb-1");
    dev_tx
        .send(AudioDeviceEvent::Disconnected {
            device_id: "pw-usb-1".to_string(),
            device_name: "USB Podcast Mic".to_string(),
        })
        .await
        .unwrap();

    let ev1 = tokio::time::timeout(Duration::from_secs(2), event_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        ev1,
        VoiceEvent::MicHotplug {
            device_name: "Built-in Laptop Mic".to_string(),
            connected: true,
            fallback_to_text: false,
        }
    );
    {
        let mgr = manager.lock().unwrap();
        assert_eq!(mgr.active_device_id(), Some("pw-int-2"));
        assert!(!mgr.is_text_fallback());
    }

    // 2. Unplug remaining Built-in mic -> enters crash-free TextFallback (Super+Space)
    mock_backend.remove_device("pw-int-2");
    dev_tx
        .send(AudioDeviceEvent::Disconnected {
            device_id: "pw-int-2".to_string(),
            device_name: "Built-in Laptop Mic".to_string(),
        })
        .await
        .unwrap();

    let ev2 = tokio::time::timeout(Duration::from_secs(2), event_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        ev2,
        VoiceEvent::MicHotplug {
            device_name: "Built-in Laptop Mic".to_string(),
            connected: false,
            fallback_to_text: true,
        }
    );
    {
        let mgr = manager.lock().unwrap();
        assert!(mgr.is_text_fallback());
        assert!(matches!(
            mgr.mode(),
            AudioInputMode::TextFallback { shortcut, .. } if shortcut == TEXT_FALLBACK_SHORTCUT
        ));
    }

    // 3. Spurious duplicate disconnect event while offline must never panic or crash
    dev_tx
        .send(AudioDeviceEvent::Disconnected {
            device_id: "pw-int-2".to_string(),
            device_name: "Built-in Laptop Mic".to_string(),
        })
        .await
        .unwrap();

    // 4. Plug in a new Bluetooth mic -> recovers cleanly back to Microphone mode
    mock_backend.add_device(bt_mic.clone());
    dev_tx
        .send(AudioDeviceEvent::Connected(bt_mic))
        .await
        .unwrap();

    let ev3 = tokio::time::timeout(Duration::from_secs(2), event_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        ev3,
        VoiceEvent::MicHotplug {
            device_name: "Bluetooth Headset Mic".to_string(),
            connected: true,
            fallback_to_text: false,
        }
    );
    {
        let mgr = manager.lock().unwrap();
        assert!(!mgr.is_text_fallback());
        assert_eq!(mgr.active_device_id(), Some("pw-bt-3"));
    }

    drop(dev_tx);
    task.await.unwrap();
}

#[tokio::test]
async fn test_async_ipc_roundtrip_over_listener_and_stream_with_hud_and_pure_os_shutdown() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = SocketPaths::for_temp_dir(tmp.path());

    let mut cfg = VoiceDaemonConfig::default();
    cfg.socket_path = paths.voice.clone();
    let coordinator = Arc::new(Mutex::new(VoiceCoordinator::new(
        cfg,
        vec![AudioDeviceInfo::microphone("pw-1", "Test Mic", true)],
    )));

    let server = VoiceIpcServer::bind(&paths.voice, Arc::clone(&coordinator))
        .await
        .unwrap();
    let server_handle = tokio::spawn(async move { server.run().await });

    // Connect two concurrent peers: `lirai-hud` and `lirai-brain`
    let mut hud_client = IpcStream::connect(&paths.voice).await.unwrap();
    let mut brain_client = IpcStream::connect(&paths.voice).await.unwrap();

    // Exact handshake emitted by lirai-hud/src/ipc_client.cpp on connect
    hud_client
        .send(&serde_json::json!({
            "event": "hud_subscribe",
            "data": { "client": "lirai-hud", "version": "2.1.0" }
        }))
        .await
        .unwrap();

    // Brief yield so both subscriptions register cleanly before brain publishes events
    tokio::time::sleep(Duration::from_millis(20)).await;

    // 1. Wake round-trip
    let wake = VoiceEvent::Wake {
        keyword: "Hey Lirai".to_string(),
        confidence: 0.97,
        timestamp_ms: 1001,
    };
    brain_client.send(&wake).await.unwrap();
    let hud_got_wake: VoiceEvent = tokio::time::timeout(Duration::from_secs(2), hud_client.recv())
        .await
        .unwrap()
        .unwrap();
    let brain_got_wake: VoiceEvent =
        tokio::time::timeout(Duration::from_secs(2), brain_client.recv())
            .await
            .unwrap()
            .unwrap();
    assert_eq!(hud_got_wake, wake);
    assert_eq!(brain_got_wake, wake);

    // 2. /think AudioFiller round-trip
    let filler_req = VoiceEvent::AudioFiller {
        session_id: "ipc-sess-1".to_string(),
        phrase: DEFAULT_FILLER_ID.to_string(),
        language: "id".to_string(),
        latency_budget_ms: AUDIO_FILLER_BUDGET_MS,
    };
    brain_client.send(&filler_req).await.unwrap();
    let hud_got_filler: VoiceEvent =
        tokio::time::timeout(Duration::from_secs(2), hud_client.recv())
            .await
            .unwrap()
            .unwrap();
    let _brain_got_filler: VoiceEvent =
        tokio::time::timeout(Duration::from_secs(2), brain_client.recv())
            .await
            .unwrap()
            .unwrap();
    assert_eq!(hud_got_filler, filler_req);

    // 3. SpeakChunk round-trip (verifies TTS queues frames on server)
    let speak = VoiceEvent::SpeakChunk {
        session_id: "ipc-sess-1".to_string(),
        chunk_index: 0,
        text: "Baik, semuanya sudah siap.".to_string(),
        language: "id".to_string(),
        is_final: true,
    };
    brain_client.send(&speak).await.unwrap();
    let hud_got_speak: VoiceEvent = tokio::time::timeout(Duration::from_secs(2), hud_client.recv())
        .await
        .unwrap()
        .unwrap();
    let _brain_got_speak: VoiceEvent =
        tokio::time::timeout(Duration::from_secs(2), brain_client.recv())
            .await
            .unwrap()
            .unwrap();
    assert_eq!(hud_got_speak, speak);

    {
        let coord = coordinator.lock().await;
        assert!(coord.playback_buffer().queued_frames() > 0);
    }

    // 4. Interrupt round-trip (flushes server playback buffer)
    let interrupt = VoiceEvent::Interrupt {
        reason: "user_barge_in".to_string(),
        barge_in_latency_ms: 8,
        timestamp_ms: 1050,
    };
    brain_client.send(&interrupt).await.unwrap();
    let hud_got_int: VoiceEvent = tokio::time::timeout(Duration::from_secs(2), hud_client.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(hud_got_int, interrupt);
    {
        let coord = coordinator.lock().await;
        assert_eq!(coord.playback_buffer().queued_frames(), 0);
    }

    // 5. Pure OS (AI Off) clean shutdown via HudEvent::AiModeChanged
    hud_client
        .send(&HudEvent::AiModeChanged {
            state: AiModeState::DisabledPureOs,
            active_model: None,
        })
        .await
        .unwrap();

    let server_result = tokio::time::timeout(Duration::from_secs(2), server_handle)
        .await
        .expect("VoiceIpcServer should shut down promptly on Pure OS mode")
        .unwrap();
    assert!(server_result.is_ok());
    assert!(coordinator.lock().await.shutdown_requested());
}
