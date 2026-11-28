//! Ring 1/2/3 Policy Evaluator & Cryptographic Ring 3 `physical_nonce` Validator
//! (`LiraiOS-Plan.md` Section 4.2, 4.4A #5, Step 2).
//!
//! Responsibilities:
//! - Classifies every [`ToolRequest`] into [`RingLevel`] with security escalations for
//!   system paths, destructive file ops, `pacman`, and `SecLabNetAudit`.
//! - Protects immutable guardrails (`/etc/lirai/AGENT_SYSTEM.md`), `@lirai_state`, and
//!   read-only snapshot storage (`/.lirai_snapshots`) from AI mutation.
//! - Enforces [`TaintPolicy`] before granting execution.
//! - Issues and validates single-use HMAC-SHA256 [`PhysicalNonce`] tokens with a strict
//!   30-second TTL (`DEFAULT_NONCE_TTL_MS`) and a spent-nonce replay registry.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use lirai_proto::{
    PhysicalNonce, RingLevel, ToolCall, ToolRequest, ToolStatus, DEFAULT_AGENT_SYSTEM_PATH,
    DEFAULT_NONCE_TTL_MS, DEFAULT_SNAPSHOTS_DIR, DEFAULT_STATE_SUBVOL_MOUNT,
};
use rand::RngCore;
use thiserror::Error;
use uuid::Uuid;

use crate::taint::{normalize_path_lexical, TaintDecision, TaintPolicy};

/// Maximum tolerated forward clock skew when checking `issued_at_ms` (5 seconds).
const MAX_CLOCK_SKEW_MS: u64 = 5_000;

/// Retention grace period after expiry before pruning spent nonces from memory (5 minutes).
const SPENT_RETENTION_GRACE_MS: u64 = 300_000;

/// Errors returned during Ring 3 [`PhysicalNonce`] validation.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum NonceError {
    #[error("Ring 3 physical confirmation nonce is required for this operation")]
    Missing,

    #[error("Ring 3 physical nonce could not be parsed: {0}")]
    Malformed(String),

    #[error("Ring 3 physical nonce session_id '{got}' does not match expected '{expected}'")]
    SessionMismatch { expected: String, got: String },

    #[error("Ring 3 physical nonce expired (now={now_ms}, expires_at={expires_at_ms})")]
    Expired { now_ms: u64, expires_at_ms: u64 },

    #[error("Ring 3 physical nonce TTL exceeds maximum allowed {DEFAULT_NONCE_TTL_MS} ms")]
    TtlExceeded,

    #[error("Ring 3 physical nonce HMAC-SHA256 signature verification failed")]
    InvalidSignature,

    #[error("Ring 3 physical nonce has already been consumed (replay attack blocked)")]
    Replayed,
}

/// Clock abstraction enabling deterministic TTL expiration tests without wall-clock sleeps.
pub trait Clock: Send + Sync {
    fn now_ms(&self) -> u64;
}

/// Production wall-clock using [`SystemTime::now`].
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> u64 {
        current_unix_ms()
    }
}

/// Returns current UNIX epoch timestamp in milliseconds.
#[must_use]
pub fn current_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// Cryptographic HMAC-SHA256 issuer & single-use validator for Ring 3 [`PhysicalNonce`] tokens.
pub struct NonceManager {
    secret: Vec<u8>,
    ttl_ms: u64,
    clock: Arc<dyn Clock>,
    /// Maps unique replay key (`"{request_id}:{session_id}:{nonce}"`) -> `expires_at_ms`.
    spent: Mutex<HashMap<String, u64>>,
}

impl std::fmt::Debug for NonceManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let spent_count = self.spent.lock().map(|g| g.len()).unwrap_or(0);
        f.debug_struct("NonceManager")
            .field("ttl_ms", &self.ttl_ms)
            .field("spent_count", &spent_count)
            .finish_non_exhaustive()
    }
}

impl NonceManager {
    /// Creates a [`NonceManager`] backed by a fresh 256-bit OS CSPRNG key and 30s TTL.
    #[must_use]
    pub fn new_random() -> Self {
        let mut key = vec![0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut key);
        Self::with_secret_and_clock(key, DEFAULT_NONCE_TTL_MS, Arc::new(SystemClock))
    }

    /// Creates a [`NonceManager`] with an explicit HMAC secret and custom [`Clock`] (ideal for tests).
    #[must_use]
    pub fn with_secret_and_clock(secret: Vec<u8>, ttl_ms: u64, clock: Arc<dyn Clock>) -> Self {
        let clamped_ttl = ttl_ms.min(DEFAULT_NONCE_TTL_MS).max(1);
        Self {
            secret,
            ttl_ms: clamped_ttl,
            clock,
            spent: Mutex::new(HashMap::new()),
        }
    }

    /// Issues a newly signed [`PhysicalNonce`] valid for `ttl_ms` (max 30 seconds).
    #[must_use]
    pub fn issue(
        &self,
        request_id: impl Into<String>,
        session_id: impl Into<String>,
    ) -> PhysicalNonce {
        let now_ms = self.clock.now_ms();
        let nonce_val = Uuid::new_v4().simple().to_string();
        PhysicalNonce::issue(
            request_id,
            session_id,
            nonce_val,
            now_ms,
            self.ttl_ms,
            &self.secret,
        )
    }

    /// Verifies a [`PhysicalNonce`] without consuming it (e.g. pre-flight UI verification).
    pub fn verify_peek(
        &self,
        nonce: &PhysicalNonce,
        expected_session: Option<&str>,
    ) -> Result<(), NonceError> {
        let now_ms = self.clock.now_ms();
        self.validate_fields(nonce, expected_session, now_ms)?;
        let key = replay_key(nonce);
        let guard = self.spent.lock().expect("spent nonce mutex poisoned");
        if guard.contains_key(&key) {
            return Err(NonceError::Replayed);
        }
        Ok(())
    }

    /// Verifies a [`PhysicalNonce`] (HMAC-SHA256, 30s TTL, session binding) AND atomically
    /// records it in the spent-nonce registry so any subsequent replay is rejected.
    pub fn verify_and_consume(
        &self,
        nonce: &PhysicalNonce,
        expected_session: Option<&str>,
    ) -> Result<(), NonceError> {
        let now_ms = self.clock.now_ms();
        self.validate_fields(nonce, expected_session, now_ms)?;

        let key = replay_key(nonce);
        let mut guard = self.spent.lock().expect("spent nonce mutex poisoned");
        if guard.contains_key(&key) {
            return Err(NonceError::Replayed);
        }

        // Prune long-expired entries well after their TTL has lapsed to bound memory.
        if guard.len() > 256 {
            let cutoff = now_ms.saturating_sub(SPENT_RETENTION_GRACE_MS);
            guard.retain(|_, exp| *exp >= cutoff);
        }

        guard.insert(key, nonce.expires_at_ms);
        Ok(())
    }

    /// Returns the number of currently tracked spent nonces.
    #[must_use]
    pub fn spent_count(&self) -> usize {
        self.spent.lock().map(|g| g.len()).unwrap_or(0)
    }

    fn validate_fields(
        &self,
        nonce: &PhysicalNonce,
        expected_session: Option<&str>,
        now_ms: u64,
    ) -> Result<(), NonceError> {
        if nonce.nonce.trim().is_empty() || nonce.request_id.trim().is_empty() {
            return Err(NonceError::Malformed(
                "nonce or request_id must not be empty".to_string(),
            ));
        }
        if let Some(expected) = expected_session {
            if nonce.session_id != expected {
                return Err(NonceError::SessionMismatch {
                    expected: expected.to_string(),
                    got: nonce.session_id.clone(),
                });
            }
        }
        if nonce.expires_at_ms < nonce.issued_at_ms
            || nonce.expires_at_ms.saturating_sub(nonce.issued_at_ms) > DEFAULT_NONCE_TTL_MS
        {
            return Err(NonceError::TtlExceeded);
        }
        if nonce.issued_at_ms > now_ms.saturating_add(MAX_CLOCK_SKEW_MS) {
            return Err(NonceError::InvalidSignature);
        }
        if now_ms > nonce.expires_at_ms {
            return Err(NonceError::Expired {
                now_ms,
                expires_at_ms: nonce.expires_at_ms,
            });
        }
        if !nonce.verify(&self.secret, now_ms) {
            return Err(NonceError::InvalidSignature);
        }
        Ok(())
    }
}

fn replay_key(nonce: &PhysicalNonce) -> String {
    format!(
        "{}:{}:{}:{}",
        nonce.request_id, nonce.session_id, nonce.nonce, nonce.issued_at_ms
    )
}

/// Authorization outcome returned by [`PolicyGuard::authorize`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuardDecision {
    Authorized {
        ring_level: RingLevel,
        requires_snapshot: bool,
    },
    Denied {
        status: ToolStatus,
        ring_level: RingLevel,
        reason: String,
    },
}

impl GuardDecision {
    #[must_use]
    pub const fn is_authorized(&self) -> bool {
        matches!(self, Self::Authorized { .. })
    }
}

/// Central Ring 1–3 + Taint + Ring 3 Nonce authorization engine for `lirai-privileged`.
#[derive(Debug)]
pub struct PolicyGuard {
    taint: TaintPolicy,
    nonces: Arc<NonceManager>,
}

impl PolicyGuard {
    /// Creates a new [`PolicyGuard`] with default strict [`TaintPolicy`] and shared [`NonceManager`].
    #[must_use]
    pub fn new(nonces: Arc<NonceManager>) -> Self {
        Self {
            taint: TaintPolicy::new(),
            nonces,
        }
    }

    /// Creates a [`PolicyGuard`] with a custom [`TaintPolicy`].
    #[must_use]
    pub fn with_taint_policy(taint: TaintPolicy, nonces: Arc<NonceManager>) -> Self {
        Self { taint, nonces }
    }

    #[must_use]
    pub fn taint_policy(&self) -> &TaintPolicy {
        &self.taint
    }

    #[must_use]
    pub fn nonce_manager(&self) -> &Arc<NonceManager> {
        &self.nonces
    }

    /// Computes the effective [`RingLevel`] for a [`ToolCall`], applying privileged escalations
    /// beyond [`ToolCall::required_ring`] for dangerous paths or subsystems.
    #[must_use]
    pub fn effective_ring(&self, call: &ToolCall) -> RingLevel {
        let base = call.required_ring();
        match call {
            ToolCall::FsOrganize { op, src, dst } => {
                let op_lower = op.to_ascii_lowercase();
                if matches!(
                    op_lower.as_str(),
                    "delete" | "rm" | "remove" | "unlink" | "shred" | "wipe"
                ) {
                    return RingLevel::Ring3PrivilegedCrit;
                }
                if is_system_root_path(src)
                    || dst.as_deref().is_some_and(is_system_root_path)
                {
                    return RingLevel::Ring3PrivilegedCrit;
                }
                base
            }
            ToolCall::SysControl { subsystem, .. } => {
                let sub = subsystem.to_ascii_lowercase();
                if matches!(
                    sub.as_str(),
                    "firewall"
                        | "nftables"
                        | "apparmor"
                        | "secureboot"
                        | "sbctl"
                        | "kernel"
                        | "systemd_system"
                        | "users"
                ) {
                    RingLevel::Ring3PrivilegedCrit
                } else {
                    base
                }
            }
            ToolCall::AppHub { action, bridge, .. } => {
                let act = action.to_ascii_lowercase();
                let br = bridge.to_ascii_lowercase();
                if br == "pacman" && !matches!(act.as_str(), "list" | "status" | "search" | "info")
                {
                    RingLevel::Ring3PrivilegedCrit
                } else {
                    base
                }
            }
            _ => base,
        }
    }

    /// Evaluates immutable path protection, Taint Rule, Ring 1–3 classification, and Ring 3
    /// cryptographic `physical_nonce` verification for any [`ToolRequest`].
    pub fn authorize(
        &self,
        request: &ToolRequest,
        signed_nonce: Option<&PhysicalNonce>,
    ) -> GuardDecision {
        let ring_level = self.effective_ring(&request.call);

        // 1. Absolute immutable guardrail & state protection (cannot be bypassed even with Ring 3).
        if let Some(protected_reason) = check_immutable_target(&request.call) {
            return GuardDecision::Denied {
                status: ToolStatus::Error,
                ring_level,
                reason: protected_reason,
            };
        }

        // 2. Anti-prompt-injection Taint Rule check (Section 4.4A #3 & #4).
        if let TaintDecision::Denied { reason, .. } = self.taint.check_tool_request(request) {
            return GuardDecision::Denied {
                status: ToolStatus::DeniedTaint,
                ring_level,
                reason,
            };
        }

        // 3. Ring 3 mandatory cryptographic physical_nonce check (HMAC-SHA256 + 30s TTL + single-use).
        if ring_level.requires_physical_nonce() {
            let resolved_nonce = match resolve_request_nonce(request, signed_nonce) {
                Ok(n) => n,
                Err(NonceError::Missing) => {
                    return GuardDecision::Denied {
                        status: ToolStatus::DeniedRing3NonceRequired,
                        ring_level,
                        reason: NonceError::Missing.to_string(),
                    };
                }
                Err(err) => {
                    return GuardDecision::Denied {
                        status: ToolStatus::DeniedRing3NonceInvalid,
                        ring_level,
                        reason: err.to_string(),
                    };
                }
            };

            if let Err(err) = self
                .nonces
                .verify_and_consume(&resolved_nonce, Some(&request.session_id))
            {
                return GuardDecision::Denied {
                    status: ToolStatus::DeniedRing3NonceInvalid,
                    ring_level,
                    reason: err.to_string(),
                };
            }
        }

        GuardDecision::Authorized {
            ring_level,
            requires_snapshot: ring_level.requires_btrfs_snapshot(),
        }
    }
}

fn resolve_request_nonce(
    request: &ToolRequest,
    signed_nonce: Option<&PhysicalNonce>,
) -> Result<PhysicalNonce, NonceError> {
    if let Some(pn) = signed_nonce {
        if let Some(raw_token) = &request.physical_nonce {
            // If both are provided, ensure the raw token matches either the nonce field or JSON.
            if raw_token != &pn.nonce {
                let parsed: Result<PhysicalNonce, _> = serde_json::from_str(raw_token);
                if parsed.ok().as_ref() != Some(pn) {
                    return Err(NonceError::Malformed(
                        "ToolRequest.physical_nonce does not match signed_nonce envelope"
                            .to_string(),
                    ));
                }
            }
        }
        return Ok(pn.clone());
    }

    match &request.physical_nonce {
        None => Err(NonceError::Missing),
        Some(raw) if raw.trim().is_empty() => Err(NonceError::Missing),
        Some(raw) => serde_json::from_str::<PhysicalNonce>(raw)
            .map_err(|e| NonceError::Malformed(e.to_string())),
    }
}

fn check_immutable_target(call: &ToolCall) -> Option<String> {
    let mut mutating_paths: Vec<&str> = Vec::new();
    match call {
        ToolCall::FsOrganize { src, dst, .. } => {
            mutating_paths.push(src.as_str());
            if let Some(d) = dst.as_deref() {
                mutating_paths.push(d);
            }
        }
        ToolCall::FsPermanentDelete { paths } => {
            for p in paths {
                mutating_paths.push(p.as_str());
            }
        }
        ToolCall::SysExecPrivileged { args, .. } => {
            for a in args {
                mutating_paths.push(a.as_str());
            }
        }
        _ => {}
    }

    let agent_sys = normalize_path_lexical(DEFAULT_AGENT_SYSTEM_PATH).to_ascii_lowercase();
    let snaps_dir = normalize_path_lexical(DEFAULT_SNAPSHOTS_DIR).to_ascii_lowercase();
    let state_dir = normalize_path_lexical(DEFAULT_STATE_SUBVOL_MOUNT).to_ascii_lowercase();

    for raw in mutating_paths {
        let norm = normalize_path_lexical(raw).to_ascii_lowercase();
        if norm == agent_sys || norm.starts_with(&format!("{agent_sys}/")) {
            return Some(format!(
                "Immutable system guardrail '{DEFAULT_AGENT_SYSTEM_PATH}' cannot be modified or deleted"
            ));
        }
        if norm == snaps_dir || norm.starts_with(&format!("{snaps_dir}/")) {
            return Some(format!(
                "Read-only snapshot storage '{DEFAULT_SNAPSHOTS_DIR}' is protected against mutation"
            ));
        }
        if norm == state_dir
            || norm.starts_with(&format!("{state_dir}/"))
            || norm.contains("/.local/share/lirai/state")
            || norm.ends_with("/lirai_state.db")
        {
            return Some(
                "Protected '@lirai_state' database subvolume cannot be deleted or modified via tool calls"
                    .to_string(),
            );
        }
    }
    None
}

fn is_system_root_path(raw: &str) -> bool {
    let norm = normalize_path_lexical(raw).to_ascii_lowercase();
    const SYSTEM_PREFIXES: &[&str] = &[
        "/etc", "/usr", "/boot", "/var", "/sys", "/proc", "/bin", "/sbin", "/lib", "/root",
    ];
    SYSTEM_PREFIXES
        .iter()
        .any(|p| norm == *p || norm.starts_with(&format!("{p}/")))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use lirai_proto::TaintContext;

    use super::*;

    struct FakeClock(AtomicU64);

    impl FakeClock {
        fn new(ms: u64) -> Self {
            Self(AtomicU64::new(ms))
        }

        fn advance(&self, delta_ms: u64) {
            self.0.fetch_add(delta_ms, Ordering::SeqCst);
        }
    }

    impl Clock for FakeClock {
        fn now_ms(&self) -> u64 {
            self.0.load(Ordering::SeqCst)
        }
    }

    fn make_delete_req(session_id: &str, physical_nonce: Option<String>) -> ToolRequest {
        ToolRequest {
            session_id: session_id.into(),
            step_index: 1,
            control_tier: 1,
            taint: TaintContext::clean(),
            physical_nonce,
            call: ToolCall::FsPermanentDelete {
                paths: vec!["/home/alice/old.tmp".into()],
            },
        }
    }

    #[test]
    fn ring3_rejects_missing_expired_tampered_and_replayed_nonces() {
        let clock = Arc::new(FakeClock::new(1_700_000_000_000));
        let nonces = Arc::new(NonceManager::with_secret_and_clock(
            b"test-master-secret-key-32-bytes!".to_vec(),
            DEFAULT_NONCE_TTL_MS,
            clock.clone(),
        ));
        let guard = PolicyGuard::new(nonces.clone());

        // 1. Missing nonce rejected.
        let req_missing = make_delete_req("sess-a", None);
        let d1 = guard.authorize(&req_missing, None);
        assert!(matches!(
            d1,
            GuardDecision::Denied {
                status: ToolStatus::DeniedRing3NonceRequired,
                ring_level: RingLevel::Ring3PrivilegedCrit,
                ..
            }
        ));

        // 2. Tampered HMAC rejected.
        let mut tampered = nonces.issue("req-1", "sess-a");
        tampered.hmac_hex = "00".repeat(32);
        let d2 = guard.authorize(&req_missing, Some(&tampered));
        assert!(matches!(
            d2,
            GuardDecision::Denied {
                status: ToolStatus::DeniedRing3NonceInvalid,
                ..
            }
        ));

        // 3. Valid HMAC nonce accepted ONCE.
        let valid = nonces.issue("req-2", "sess-a");
        let d3 = guard.authorize(&req_missing, Some(&valid));
        assert_eq!(
            d3,
            GuardDecision::Authorized {
                ring_level: RingLevel::Ring3PrivilegedCrit,
                requires_snapshot: true,
            }
        );

        // 4. Replaying the exact same valid nonce is rejected!
        let d4 = guard.authorize(&req_missing, Some(&valid));
        assert!(matches!(
            d4,
            GuardDecision::Denied {
                status: ToolStatus::DeniedRing3NonceInvalid,
                ..
            }
        ));

        // 5. Expired nonce (> 30s TTL) is rejected!
        let expiring = nonces.issue("req-3", "sess-a");
        clock.advance(DEFAULT_NONCE_TTL_MS + 1);
        let d5 = guard.authorize(&req_missing, Some(&expiring));
        assert!(matches!(
            d5,
            GuardDecision::Denied {
                status: ToolStatus::DeniedRing3NonceInvalid,
                ..
            }
        ));
    }

    #[test]
    fn ring1_and_ring2_policies_and_immutable_protection() {
        let guard = PolicyGuard::new(Arc::new(NonceManager::new_random()));

        let r1 = ToolRequest {
            session_id: "s1".into(),
            step_index: 0,
            control_tier: 1,
            taint: TaintContext::clean(),
            physical_nonce: None,
            call: ToolCall::FsSemanticSearch {
                query: "quarterly report".into(),
                limit: 10,
            },
        };
        assert_eq!(
            guard.authorize(&r1, None),
            GuardDecision::Authorized {
                ring_level: RingLevel::Ring1ReadOnly,
                requires_snapshot: false,
            }
        );

        let r2 = ToolRequest {
            session_id: "s1".into(),
            step_index: 1,
            control_tier: 1,
            taint: TaintContext::clean(),
            physical_nonce: None,
            call: ToolCall::FsOrganize {
                op: "move".into(),
                src: "/home/alice/a.txt".into(),
                dst: Some("/home/alice/docs/a.txt".into()),
            },
        };
        assert_eq!(
            guard.authorize(&r2, None),
            GuardDecision::Authorized {
                ring_level: RingLevel::Ring2MutatingSafe,
                requires_snapshot: true,
            }
        );

        // Immutable AGENT_SYSTEM.md cannot be deleted even with a valid Ring 3 nonce.
        let valid_nonce = guard.nonce_manager().issue("req-sys", "s1");
        let attack_immutable = ToolRequest {
            session_id: "s1".into(),
            step_index: 2,
            control_tier: 1,
            taint: TaintContext::clean(),
            physical_nonce: None,
            call: ToolCall::FsPermanentDelete {
                paths: vec![DEFAULT_AGENT_SYSTEM_PATH.into()],
            },
        };
        assert!(!guard
            .authorize(&attack_immutable, Some(&valid_nonce))
            .is_authorized());
    }
}
