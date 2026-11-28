use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use subtle::ConstantTimeEq;

use crate::hardware::AiModeState;
use crate::security::{SecLabMode, SecurityEvent};
use crate::theme::ThemeTokens;
use crate::tool::{RingLevel, TaintContext, ToolCall, VisualClarification};
use crate::voice::{HumanYieldSignal, VoiceEvent};

type HmacSha256 = Hmac<Sha256>;

/// Default validity window (30 seconds) for a Ring 3 [`PhysicalNonce`] (Step 2).
pub const DEFAULT_NONCE_TTL_MS: u64 = 30_000;

/// Execution state for an individual step in the HUD Live Action Feed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveActionStepStatus {
    Pending,
    Running,
    Completed,
    Paused,
    Yielded,
    Failed,
    Denied,
}

/// Live progress entry rendered inside `lirai-hud`'s `LiveActionFeed.qml` (Section 1).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LiveActionStep {
    pub session_id: String,
    pub step_index: u32,
    pub control_tier: u8,
    pub ring_level: RingLevel,
    pub tool_name: String,
    pub label: String,
    pub status: LiveActionStepStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<u64>,
}

/// Cryptographic one-time confirmation token generated upon a real physical click in `lirai-hud`
/// and validated by `lirai-privileged/src/guard.rs` with HMAC-SHA256 + 30s TTL (Step 2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhysicalNonce {
    pub request_id: String,
    pub session_id: String,
    pub nonce: String,
    pub hmac_hex: String,
    pub issued_at_ms: u64,
    pub expires_at_ms: u64,
}

impl PhysicalNonce {
    /// Issues a signed one-time [`PhysicalNonce`] with the specified TTL in milliseconds.
    #[must_use]
    pub fn issue(
        request_id: impl Into<String>,
        session_id: impl Into<String>,
        nonce: impl Into<String>,
        issued_at_ms: u64,
        ttl_ms: u64,
        secret: &[u8],
    ) -> Self {
        let request_id = request_id.into();
        let session_id = session_id.into();
        let nonce = nonce.into();
        let expires_at_ms = issued_at_ms.saturating_add(ttl_ms);
        let hmac_hex = Self::compute_hmac_hex(
            &request_id,
            &session_id,
            &nonce,
            issued_at_ms,
            expires_at_ms,
            secret,
        );
        Self {
            request_id,
            session_id,
            nonce,
            hmac_hex,
            issued_at_ms,
            expires_at_ms,
        }
    }

    /// Verifies both the HMAC-SHA256 tag (in constant time) and the expiration window.
    #[must_use]
    pub fn verify(&self, secret: &[u8], now_ms: u64) -> bool {
        if self.expires_at_ms < self.issued_at_ms || now_ms > self.expires_at_ms {
            return false;
        }
        if self.expires_at_ms - self.issued_at_ms > DEFAULT_NONCE_TTL_MS {
            return false;
        }
        let Ok(provided_bytes) = hex::decode(&self.hmac_hex) else {
            return false;
        };
        let expected_bytes = Self::compute_hmac_bytes(
            &self.request_id,
            &self.session_id,
            &self.nonce,
            self.issued_at_ms,
            self.expires_at_ms,
            secret,
        );
        provided_bytes.len() == expected_bytes.len()
            && bool::from(provided_bytes.ct_eq(&expected_bytes))
    }

    fn compute_hmac_bytes(
        request_id: &str,
        session_id: &str,
        nonce: &str,
        issued_at_ms: u64,
        expires_at_ms: u64,
        secret: &[u8],
    ) -> Vec<u8> {
        let mut mac =
            HmacSha256::new_from_slice(secret).expect("HMAC-SHA256 accepts keys of any length");
        let canonical = format!(
            "{request_id}:{session_id}:{nonce}:{issued_at_ms}:{expires_at_ms}"
        );
        mac.update(canonical.as_bytes());
        mac.finalize().into_bytes().to_vec()
    }

    fn compute_hmac_hex(
        request_id: &str,
        session_id: &str,
        nonce: &str,
        issued_at_ms: u64,
        expires_at_ms: u64,
        secret: &[u8],
    ) -> String {
        hex::encode(Self::compute_hmac_bytes(
            request_id,
            session_id,
            nonce,
            issued_at_ms,
            expires_at_ms,
            secret,
        ))
    }
}

/// Topmost Ring 3 modal prompt sent to `lirai-hud`'s `PermissionDialog.qml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Ring3PermissionPrompt {
    pub request_id: String,
    pub session_id: String,
    pub title: String,
    pub description: String,
    pub tool_call: ToolCall,
    pub affected_paths: Vec<String>,
    pub taint: TaintContext,
    pub ttl_seconds: u32,
    pub issued_at_ms: u64,
}

/// Interactive session control actions triggered from `LiveActionFeed.qml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionControlAction {
    Pause,
    Resume,
    HumanTakeover,
    Undo,
}

/// Real-time events exchanged between Lirai daemons and `lirai-hud` (Qt6/QML Layer-Shell).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", content = "data", rename_all = "snake_case")]
pub enum HudEvent {
    AiModeChanged {
        state: AiModeState,
        active_model: Option<String>,
    },
    SecurityProfileChanged {
        mode: SecLabMode,
    },
    RamTelemetry {
        used_mb: u64,
        total_mb: u64,
    },
    VoiceUpdate(VoiceEvent),
    ActionStepUpdated(LiveActionStep),
    ThemeUpdated(ThemeTokens),
    CursorAuraUpdate {
        active: bool,
        x: i32,
        y: i32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
    },
    VisualClarificationRequested(VisualClarification),
    Ring3PromptRequested(Ring3PermissionPrompt),
    Ring3PromptResolved {
        request_id: String,
        approved: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        physical_nonce: Option<PhysicalNonce>,
    },
    SentinelAlert(SecurityEvent),
    HumanYield(HumanYieldSignal),
    SessionControl {
        session_id: String,
        action: SessionControlAction,
    },
}
