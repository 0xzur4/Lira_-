use std::collections::HashMap;
use std::sync::Mutex;

use chrono::Utc;
use hmac::{Hmac, Mac};
use sha2::Sha256;
use subtle::ConstantTimeEq;
use thiserror::Error;
use uuid::Uuid;

use crate::protocol::LanRequest;

type HmacSha256 = Hmac<Sha256>;

/// Maximum allowed clock skew / replay window for LAN pairing tokens (30 seconds).
pub const DEFAULT_AUTH_SKEW_MS: u64 = 30_000;

/// Authentication failure reasons returned during LAN worker pairing verification.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum AuthError {
    #[error("client_id and nonce must be non-empty")]
    EmptyIdentity,

    #[error("authentication timestamp {timestamp_ms} outside allowed skew window (now={now_ms})")]
    TimestampOutOfWindow { timestamp_ms: u64, now_ms: u64 },

    #[error("invalid HMAC-SHA256 pairing signature")]
    InvalidSignature,

    #[error("replayed authentication nonce rejected")]
    NonceReplayed,
}

/// Shared-secret HMAC-SHA256 pairing verifier with replay-nonce protection.
pub struct PairingAuth {
    secret: Vec<u8>,
    max_skew_ms: u64,
    seen_nonces: Mutex<HashMap<String, u64>>,
}

impl PairingAuth {
    /// Creates a pairing authenticator with the default 30-second skew/replay window.
    #[must_use]
    pub fn new(secret: impl Into<Vec<u8>>) -> Self {
        Self::with_max_skew_ms(secret, DEFAULT_AUTH_SKEW_MS)
    }

    /// Creates a pairing authenticator with a custom timestamp skew window in milliseconds.
    #[must_use]
    pub fn with_max_skew_ms(secret: impl Into<Vec<u8>>, max_skew_ms: u64) -> Self {
        Self {
            secret: secret.into(),
            max_skew_ms,
            seen_nonces: Mutex::new(HashMap::new()),
        }
    }

    /// Returns the current UTC Unix timestamp in milliseconds.
    #[must_use]
    pub fn now_ms() -> u64 {
        u64::try_from(Utc::now().timestamp_millis()).unwrap_or(0)
    }

    /// Builds a signed [`LanRequest::Authenticate`] message using a fresh UUIDv4 nonce.
    #[must_use]
    pub fn build_auth_request(&self, client_id: impl Into<String>) -> LanRequest {
        self.build_auth_request_at(
            client_id,
            Uuid::new_v4().simple().to_string(),
            Self::now_ms(),
        )
    }

    /// Builds a deterministic signed [`LanRequest::Authenticate`] message at an explicit timestamp.
    #[must_use]
    pub fn build_auth_request_at(
        &self,
        client_id: impl Into<String>,
        nonce: impl Into<String>,
        timestamp_ms: u64,
    ) -> LanRequest {
        let client_id = client_id.into();
        let nonce = nonce.into();
        let hmac_hex = hex::encode(self.compute_hmac_bytes(&client_id, &nonce, timestamp_ms));
        LanRequest::Authenticate {
            client_id,
            nonce,
            timestamp_ms,
            hmac_hex,
        }
    }

    /// Verifies HMAC-SHA256 signature, timestamp freshness, and single-use nonce uniqueness.
    pub fn verify_auth(
        &self,
        client_id: &str,
        nonce: &str,
        timestamp_ms: u64,
        hmac_hex: &str,
        now_ms: u64,
    ) -> Result<(), AuthError> {
        if client_id.trim().is_empty() || nonce.trim().is_empty() {
            return Err(AuthError::EmptyIdentity);
        }

        let delta = now_ms.abs_diff(timestamp_ms);
        if delta > self.max_skew_ms {
            return Err(AuthError::TimestampOutOfWindow {
                timestamp_ms,
                now_ms,
            });
        }

        let provided = hex::decode(hmac_hex).map_err(|_| AuthError::InvalidSignature)?;
        let expected = self.compute_hmac_bytes(client_id, nonce, timestamp_ms);
        if provided.len() != expected.len() || !bool::from(provided.ct_eq(&expected)) {
            return Err(AuthError::InvalidSignature);
        }

        let replay_key = format!("{client_id}:{nonce}");
        let mut guard = self
            .seen_nonces
            .lock()
            .expect("pairing replay cache mutex poisoned");
        guard.retain(|_, seen_ts| now_ms.abs_diff(*seen_ts) <= self.max_skew_ms);
        if guard.contains_key(&replay_key) {
            return Err(AuthError::NonceReplayed);
        }
        guard.insert(replay_key, timestamp_ms);
        Ok(())
    }

    fn compute_hmac_bytes(&self, client_id: &str, nonce: &str, timestamp_ms: u64) -> Vec<u8> {
        let mut mac = HmacSha256::new_from_slice(&self.secret)
            .expect("HMAC-SHA256 accepts keys of any length");
        let canonical = format!("lirai-lan-v1:{client_id}:{nonce}:{timestamp_ms}");
        mac.update(canonical.as_bytes());
        mac.finalize().into_bytes().to_vec()
    }
}
