use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// System-wide privileged socket path owned by `lirai-privileged` (Section 0 #2 & Section 1).
pub const DEFAULT_PRIVILEGED_SOCKET: &str = "/run/lirai-sys/priv.sock";

/// Immutable root read-only system guardrails document (Section 4.4A).
pub const DEFAULT_AGENT_SYSTEM_PATH: &str = "/etc/lirai/AGENT_SYSTEM.md";

/// Default SecLab authorized CIDR scope file (Section 4.5).
pub const DEFAULT_SECLAB_SCOPE_PATH: &str = "/etc/lirai/seclab_scope.json";

/// Read-only BTRFS snapshots directory (`0700 root:root`, Section 4.1).
pub const DEFAULT_SNAPSHOTS_DIR: &str = "/.lirai_snapshots";

/// Separated BTRFS state subvolume mount point immune to `@home` rollbacks (Section 4.1).
pub const DEFAULT_STATE_SUBVOL_MOUNT: &str = "/var/lib/lirai-state";

/// BTRFS SecLab container storage mount point (Section 4.1).
pub const DEFAULT_SECLAB_SUBVOL_MOUNT: &str = "/var/lib/lirai-seclab";

/// Resolved IPC socket endpoints for the privileged system daemon and user-session daemons.
///
/// Matches Section 1 & Step 1:
/// - System privileged daemon: `/run/lirai-sys/priv.sock`
/// - User session daemons: `$XDG_RUNTIME_DIR/lirai/{core,voice,brain}.sock`
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SocketPaths {
    pub privileged: PathBuf,
    pub core: PathBuf,
    pub voice: PathBuf,
    pub brain: PathBuf,
}

impl SocketPaths {
    /// Resolves socket paths from the current process environment.
    ///
    /// - `LIRAI_PRIV_SOCK` optionally overrides `/run/lirai-sys/priv.sock` (useful in tests/containers).
    /// - `XDG_RUNTIME_DIR` sets the base directory for `<XDG_RUNTIME_DIR>/lirai/{core,voice,brain}.sock`.
    ///   If unset, falls back to `<temp_dir>/lirai-runtime/lirai`.
    #[must_use]
    pub fn resolve() -> Self {
        let xdg = std::env::var("XDG_RUNTIME_DIR").ok();
        let priv_override = std::env::var("LIRAI_PRIV_SOCK").ok();
        Self::from_env_values(xdg.as_deref(), priv_override.as_deref())
    }

    /// Deterministic resolver from explicit environment values (thread-safe for parallel tests).
    #[must_use]
    pub fn from_env_values(
        xdg_runtime_dir: Option<&str>,
        privileged_override: Option<&str>,
    ) -> Self {
        let privileged = match privileged_override {
            Some(p) if !p.trim().is_empty() => PathBuf::from(p),
            _ => PathBuf::from(DEFAULT_PRIVILEGED_SOCKET),
        };

        let user_dir = match xdg_runtime_dir {
            Some(dir) if !dir.trim().is_empty() => PathBuf::from(dir).join("lirai"),
            _ => std::env::temp_dir().join("lirai-runtime").join("lirai"),
        };

        Self {
            privileged,
            core: user_dir.join("core.sock"),
            voice: user_dir.join("voice.sock"),
            brain: user_dir.join("brain.sock"),
        }
    }

    /// Creates isolated socket paths rooted inside `base_dir` for cross-platform integration tests.
    #[must_use]
    pub fn for_temp_dir(base_dir: &Path) -> Self {
        let sys_dir = base_dir.join("lirai-sys");
        let user_dir = base_dir.join("lirai");
        Self {
            privileged: sys_dir.join("priv.sock"),
            core: user_dir.join("core.sock"),
            voice: user_dir.join("voice.sock"),
            brain: user_dir.join("brain.sock"),
        }
    }
}
