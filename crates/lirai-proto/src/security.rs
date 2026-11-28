use serde::{Deserialize, Serialize};

use crate::hud::PhysicalNonce;
use crate::tool::{RingLevel, TaintContext, ToolRequest, ToolStatus};
use crate::voice::HumanYieldSignal;

/// Read-only BTRFS snapshot manifest persisted in `@lirai_state` (Section 4.1 & 4.3).
///
/// `@lirai_state` is mounted separately so rolling back `@home` or `@` never reverts Lirai's
/// undo database or theme history (Audit Fix #3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BtrfsSnapshotManifest {
    pub id: String,
    pub session_id: String,
    /// Target source subvolume: `"@home"` or `"@"`. Must never be `"@lirai_state"`.
    pub subvolume_source: String,
    /// Read-only snapshot path under `"/.lirai_snapshots/tx_..."` (`0700 root:root`).
    pub snapshot_path: String,
    /// Newly created files to remove during session undo.
    pub created_paths: Vec<String>,
    /// Modified or deleted files to restore via `cp --reflink=always` during session undo.
    pub modified_paths: Vec<String>,
    pub created_at: String,
    pub is_reverted: bool,
    pub read_only: bool,
}

/// Active firewall / cybersecurity profile enforced by `lirai-privileged` (Section 0 #7 & 4.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SecLabMode {
    /// Default Daily Shield (`nftables` input drop policy).
    #[serde(rename = "daily")]
    Daily,
    /// Rootless Podman SecLab container (BurpSuite, Ghidra, CTF, VPN) + kernel Scope Guard.
    #[serde(rename = "seclab_standard")]
    SecLabStandard,
    /// Rootful mount-isolated SecLab container (`--network=host`) requiring Ring 3 confirmation.
    #[serde(rename = "seclab_netaudit")]
    SecLabNetAudit,
}

impl SecLabMode {
    /// Returns true if switching into this mode requires a Ring 3 physical confirmation nonce.
    #[must_use]
    pub const fn requires_ring3_confirmation(self) -> bool {
        matches!(self, Self::SecLabNetAudit)
    }

    /// Canonical string representation matching SQLite `action_sessions.security_profile`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Daily => "daily",
            Self::SecLabStandard => "seclab_standard",
            Self::SecLabNetAudit => "seclab_netaudit",
        }
    }
}

/// Authorized target scope enforced directly by kernel `nftables` (`seclab_scope.json`, Section 4.5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecLabScope {
    /// IPv4/IPv6 CIDR blocks populated into `nftables` `@authorized_targets`.
    pub authorized_cidrs: Vec<String>,
    /// Optional domain allowlist resolved/verified before adding scope rules.
    #[serde(default)]
    pub authorized_domains: Vec<String>,
    /// Cgroup identifier matched by `meta cgroup == ...` in `table inet lirai_seclab_scope`.
    pub cgroup_id: String,
}

impl Default for SecLabScope {
    fn default() -> Self {
        Self {
            authorized_cidrs: vec!["127.0.0.0/8".to_string(), "10.10.0.0/16".to_string()],
            authorized_domains: Vec::new(),
            cgroup_id: "0x00100001".to_string(),
        }
    }
}

/// Severity classification for Sentinel and guardrail audit alerts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecuritySeverity {
    Info,
    Low,
    Medium,
    High,
    Critical,
}

/// Security event record matching `security_events` table in Section 4.3.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecurityEvent {
    pub id: String,
    pub severity: SecuritySeverity,
    pub source: String,
    pub description: String,
    pub action_taken: String,
    pub created_at: String,
}

/// IPC request envelope sent to the root-minimal `lirai-privileged` daemon (`/run/lirai-sys/priv.sock`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", content = "payload", rename_all = "snake_case")]
pub enum PrivilegedRequest {
    Ping,
    /// Validates Ring 1–3, taint rules, and optional `physical_nonce` before tool execution.
    ValidateAndAuthorize {
        request: ToolRequest,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        signed_nonce: Option<PhysicalNonce>,
    },
    /// Issues a signed cryptographic Ring 3 nonce after human physical approval in `lirai-hud`.
    IssuePhysicalNonce {
        request_id: String,
        session_id: String,
    },
    /// Verifies a previously issued [`PhysicalNonce`].
    VerifyPhysicalNonce {
        nonce: PhysicalNonce,
    },
    /// Evaluates taint rules against target filesystem paths and network egress domains.
    TaintCheck {
        taint: TaintContext,
        target_paths: Vec<String>,
        egress_domains: Vec<String>,
    },
    /// Creates a read-only BTRFS snapshot (`btrfs subvolume snapshot -r`) before Ring 2/3 writes.
    SnapshotCreateRo {
        session_id: String,
        subvolume_source: String,
    },
    /// Appends created/modified file paths to an active snapshot manifest.
    SnapshotRecordPaths {
        snapshot_id: String,
        created_paths: Vec<String>,
        modified_paths: Vec<String>,
    },
    /// Rolls back all files modified in `session_id` via `cp --reflink=always` and deletes created files.
    UndoSession {
        session_id: String,
    },
    /// Lists recent read-only BTRFS snapshots.
    ListSnapshots {
        limit: u32,
    },
    /// Switches between `Daily`, `SecLabStandard`, and `SecLabNetAudit` and updates `nftables`.
    SecLabSwitchMode {
        mode: SecLabMode,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scope: Option<SecLabScope>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        physical_nonce: Option<PhysicalNonce>,
    },
    /// Resets the `@seclab` BTRFS subvolume to a clean baseline in `< 1 s`.
    SecLabReset {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        physical_nonce: Option<PhysicalNonce>,
    },
    /// Queries active SecLab profile and `nftables` Scope Guard status.
    SecLabStatus,
    /// Installs Arch packages via `pacman` (Ring 3 physical nonce mandatory).
    PkgInstall {
        packages: Vec<String>,
        physical_nonce: PhysicalNonce,
    },
    /// Removes Arch packages via `pacman` (Ring 3 physical nonce mandatory).
    PkgRemove {
        packages: Vec<String>,
        physical_nonce: PhysicalNonce,
    },
    /// Fetches recent Sentinel security events.
    GetSentinelEvents {
        limit: u32,
    },
    /// Subscribes to `evdev` mouse/ESC `HumanYieldSignal` updates (`< 10 ms`).
    SubscribeHumanYield,
}

/// IPC response envelope returned by `lirai-privileged` (`/run/lirai-sys/priv.sock`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "result", content = "payload", rename_all = "snake_case")]
pub enum PrivilegedResponse {
    Pong {
        timestamp_ms: u64,
    },
    Authorized {
        ring_level: RingLevel,
        requires_snapshot: bool,
    },
    Denied {
        status: ToolStatus,
        reason: String,
    },
    NonceIssued(PhysicalNonce),
    NonceVerified {
        valid: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    SnapshotCreated(BtrfsSnapshotManifest),
    SnapshotUpdated(BtrfsSnapshotManifest),
    SessionReverted {
        session_id: String,
        restored_files: usize,
        deleted_files: usize,
        elapsed_ms: u64,
    },
    SnapshotList(Vec<BtrfsSnapshotManifest>),
    SecLabState {
        mode: SecLabMode,
        scope: SecLabScope,
        active_nft_rules: usize,
    },
    SecLabResetDone {
        elapsed_ms: u64,
    },
    PkgResult {
        success: bool,
        output: String,
    },
    SentinelEvents(Vec<SecurityEvent>),
    HumanYield(HumanYieldSignal),
    Error {
        message: String,
    },
}
