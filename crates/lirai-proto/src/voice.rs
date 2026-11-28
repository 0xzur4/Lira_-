use serde::{Deserialize, Serialize};

/// Real-time full-duplex voice pipeline events exchanged over `voice.sock` (Section 3 & Step 6).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", content = "data", rename_all = "snake_case")]
pub enum VoiceEvent {
    /// Wake word ("Hey Lirai") or hotkey (`Super+Space`) triggered listening.
    Wake {
        keyword: String,
        confidence: f32,
        timestamp_ms: u64,
    },
    /// User spoke over Lirai (*Barge-In*), clearing TTS speaker buffers in `< 30 ms`.
    Interrupt {
        reason: String,
        barge_in_latency_ms: u32,
        timestamp_ms: u64,
    },
    /// Incremental streaming speech-to-text transcript fragment.
    SttPartial {
        session_id: String,
        text: String,
        language: String,
        audio_level: f32,
    },
    /// Finalized utterance ready for `lirai-brain`.
    SttFinal {
        session_id: String,
        text: String,
        language: String,
        duration_ms: u64,
    },
    /// Sentence/phrase chunk streamed from `lirai-brain` to Piper/Kokoro TTS (`< 40 ms`).
    SpeakChunk {
        session_id: String,
        chunk_index: u32,
        text: String,
        language: String,
        is_final: bool,
    },
    /// Short natural acknowledgement played within `150 ms` when entering Slow-Path `/think`.
    AudioFiller {
        session_id: String,
        phrase: String,
        language: String,
        latency_budget_ms: u32,
    },
    /// PipeWire microphone connect/disconnect hotplug event for crash-free recovery (Section 4.6).
    MicHotplug {
        device_name: String,
        connected: bool,
        fallback_to_text: bool,
    },
}

/// Allowed physical triggers for Instant Human Yield (Audit Fix #4: zero keylogger surface).
///
/// `lirai-privileged/src/yield_watch.rs` strictly monitors only relative pointer movement
/// (`REL_X`/`REL_Y`) and `KEY_ESC`; it never reads or forwards alphanumeric keystrokes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum YieldTrigger {
    PhysicalMouseMove,
    EscapeKey,
    HudTakeoverButton,
}

/// Minimal boolean yield signal emitted by `lirai-privileged` to pause AI virtual input `< 10 ms`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HumanYieldSignal {
    pub yielded: bool,
    pub trigger: YieldTrigger,
    pub timestamp_ms: u64,
}

impl HumanYieldSignal {
    /// Creates an active human-yield signal with the given trigger and timestamp.
    #[must_use]
    pub const fn active(trigger: YieldTrigger, timestamp_ms: u64) -> Self {
        Self {
            yielded: true,
            trigger,
            timestamp_ms,
        }
    }
}
