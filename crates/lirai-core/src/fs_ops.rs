//! Step 3 (Tier 1): Safe filesystem operations (`move`, `copy`, `rename`, `mkdir`, `trash`).
//!
//! Security & rollback invariants:
//! 1. **Mandatory Ring 2 BTRFS RO Snapshot:** Every mutating operation MUST first obtain a
//!    confirmed `read_only == true` snapshot manifest from `lirai-privileged` (`/run/lirai-sys/priv.sock`)
//!    before touching disk.
//! 2. **Taint Guard:** When `TaintContext.is_tainted == true`, sensitive credential/key paths
//!    (`~/.ssh`, `~/.gnupg`, keyrings, `/etc/shadow`, etc.) are strictly rejected (`DeniedTaint`).
//! 3. **Protected State Immunity:** Never mutates `@lirai_state` (`/var/lib/lirai-state`,
//!    `~/.local/share/lirai/state`), `/.lirai_snapshots`, or `/etc/lirai/AGENT_SYSTEM.md`.
//! 4. **Manifest Accounting:** Records exact `created_paths` and `modified_paths` back to
//!    `lirai-privileged` so `< 1 s` session Undo is always exact.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use chrono::Utc;
use lirai_proto::{
    BtrfsSnapshotManifest, IpcStream, PrivilegedRequest, PrivilegedResponse, TaintContext,
    DEFAULT_AGENT_SYSTEM_PATH, DEFAULT_SNAPSHOTS_DIR, DEFAULT_STATE_SUBVOL_MOUNT,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

use crate::kwin_wm::BoxFuture;

/// Result of a safe Tier 1 filesystem operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FsOpReport {
    pub op: String,
    pub snapshot_id: String,
    pub snapshot_path: String,
    pub src: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dst: Option<String>,
    pub created_paths: Vec<String>,
    pub modified_paths: Vec<String>,
}

/// Errors returned by [`FsOpsManager`].
#[derive(Debug, Error)]
pub enum FsOpsError {
    #[error("refused filesystem write: confirmed read-only BTRFS snapshot required ({0})")]
    SnapshotRequired(String),

    #[error("tainted session denied access to sensitive path '{path}' (sources: {sources:?})")]
    TaintDenied { path: String, sources: Vec<String> },

    #[error("protected Lirai system/state path cannot be modified: '{0}'")]
    ProtectedPath(String),

    #[error("invalid filesystem operation '{0}'")]
    InvalidOperation(String),

    #[error("missing destination path for operation '{0}'")]
    MissingDestination(String),

    #[error("filesystem I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Abstraction over `lirai-privileged`'s Ring 2 BTRFS snapshot RPCs.
pub trait SnapshotClient: Send + Sync {
    fn create_ro_snapshot(
        &self,
        session_id: &str,
        subvolume_source: &str,
    ) -> BoxFuture<'_, Result<BtrfsSnapshotManifest, FsOpsError>>;

    fn record_manifest_paths(
        &self,
        snapshot_id: &str,
        created_paths: Vec<String>,
        modified_paths: Vec<String>,
    ) -> BoxFuture<'_, Result<BtrfsSnapshotManifest, FsOpsError>>;
}

/// Production IPC client talking to `lirai-privileged` at `/run/lirai-sys/priv.sock`.
pub struct PrivilegedIpcSnapshotClient {
    priv_socket: PathBuf,
}

impl PrivilegedIpcSnapshotClient {
    #[must_use]
    pub fn new(priv_socket: PathBuf) -> Self {
        Self { priv_socket }
    }
}

impl SnapshotClient for PrivilegedIpcSnapshotClient {
    fn create_ro_snapshot(
        &self,
        session_id: &str,
        subvolume_source: &str,
    ) -> BoxFuture<'_, Result<BtrfsSnapshotManifest, FsOpsError>> {
        let sock = self.priv_socket.clone();
        let session_id = session_id.to_string();
        let subvolume_source = subvolume_source.to_string();
        Box::pin(async move {
            let mut stream = IpcStream::connect(&sock)
                .await
                .map_err(|e| FsOpsError::SnapshotRequired(format!("priv.sock connect failed: {e}")))?;
            let req = PrivilegedRequest::SnapshotCreateRo {
                session_id,
                subvolume_source,
            };
            let resp: PrivilegedResponse = stream
                .request(&req)
                .await
                .map_err(|e| FsOpsError::SnapshotRequired(format!("priv.sock RPC failed: {e}")))?;

            match resp {
                PrivilegedResponse::SnapshotCreated(manifest) => {
                    if !manifest.read_only {
                        return Err(FsOpsError::SnapshotRequired(
                            "returned snapshot is not read-only".to_string(),
                        ));
                    }
                    Ok(manifest)
                }
                PrivilegedResponse::Denied { reason, .. } => Err(FsOpsError::SnapshotRequired(reason)),
                PrivilegedResponse::Error { message } => Err(FsOpsError::SnapshotRequired(message)),
                other => Err(FsOpsError::SnapshotRequired(format!(
                    "unexpected privileged response: {other:?}"
                ))),
            }
        })
    }

    fn record_manifest_paths(
        &self,
        snapshot_id: &str,
        created_paths: Vec<String>,
        modified_paths: Vec<String>,
    ) -> BoxFuture<'_, Result<BtrfsSnapshotManifest, FsOpsError>> {
        let sock = self.priv_socket.clone();
        let snapshot_id = snapshot_id.to_string();
        Box::pin(async move {
            let mut stream = IpcStream::connect(&sock)
                .await
                .map_err(|e| FsOpsError::SnapshotRequired(format!("priv.sock connect failed: {e}")))?;
            let req = PrivilegedRequest::SnapshotRecordPaths {
                snapshot_id,
                created_paths,
                modified_paths,
            };
            let resp: PrivilegedResponse = stream
                .request(&req)
                .await
                .map_err(|e| FsOpsError::SnapshotRequired(format!("priv.sock RPC failed: {e}")))?;

            match resp {
                PrivilegedResponse::SnapshotUpdated(manifest) => Ok(manifest),
                PrivilegedResponse::Denied { reason, .. } => Err(FsOpsError::SnapshotRequired(reason)),
                PrivilegedResponse::Error { message } => Err(FsOpsError::SnapshotRequired(message)),
                other => Err(FsOpsError::SnapshotRequired(format!(
                    "unexpected privileged response: {other:?}"
                ))),
            }
        })
    }
}

/// Configurable snapshot client for cross-platform unit & integration tests.
pub struct MockSnapshotClient {
    state: Mutex<MockSnapshotState>,
}

struct MockSnapshotState {
    allow_snapshots: bool,
    force_non_readonly: bool,
    manifests: HashMap<String, BtrfsSnapshotManifest>,
}

impl Default for MockSnapshotClient {
    fn default() -> Self {
        Self::confirming()
    }
}

impl MockSnapshotClient {
    /// Creates a mock client that confirms read-only BTRFS snapshots and tracks manifests.
    #[must_use]
    pub fn confirming() -> Self {
        Self {
            state: Mutex::new(MockSnapshotState {
                allow_snapshots: true,
                force_non_readonly: false,
                manifests: HashMap::new(),
            }),
        }
    }

    /// Creates a mock client simulating an unavailable or refusing privileged snapshot daemon.
    #[must_use]
    pub fn refusing() -> Self {
        Self {
            state: Mutex::new(MockSnapshotState {
                allow_snapshots: false,
                force_non_readonly: false,
                manifests: HashMap::new(),
            }),
        }
    }

    /// Creates a mock client that returns a non-RO snapshot (which `FsOpsManager` MUST reject).
    #[must_use]
    pub fn returning_writable_snapshot() -> Self {
        Self {
            state: Mutex::new(MockSnapshotState {
                allow_snapshots: true,
                force_non_readonly: true,
                manifests: HashMap::new(),
            }),
        }
    }

    /// Returns a snapshot manifest recorded by ID.
    #[must_use]
    pub fn get_manifest(&self, snapshot_id: &str) -> Option<BtrfsSnapshotManifest> {
        self.state
            .lock()
            .expect("mock snapshot lock")
            .manifests
            .get(snapshot_id)
            .cloned()
    }
}

impl SnapshotClient for MockSnapshotClient {
    fn create_ro_snapshot(
        &self,
        session_id: &str,
        subvolume_source: &str,
    ) -> BoxFuture<'_, Result<BtrfsSnapshotManifest, FsOpsError>> {
        let session_id = session_id.to_string();
        let subvolume_source = subvolume_source.to_string();
        Box::pin(async move {
            let mut st = self.state.lock().expect("mock snapshot lock");
            if !st.allow_snapshots {
                return Err(FsOpsError::SnapshotRequired(
                    "lirai-privileged snapshot daemon unavailable".to_string(),
                ));
            }
            let id = format!("tx_{}", Uuid::new_v4().simple());
            let manifest = BtrfsSnapshotManifest {
                id: id.clone(),
                session_id,
                subvolume_source,
                snapshot_path: format!("{DEFAULT_SNAPSHOTS_DIR}/{id}"),
                created_paths: Vec::new(),
                modified_paths: Vec::new(),
                created_at: Utc::now().to_rfc3339(),
                is_reverted: false,
                read_only: !st.force_non_readonly,
            };
            st.manifests.insert(id, manifest.clone());
            Ok(manifest)
        })
    }

    fn record_manifest_paths(
        &self,
        snapshot_id: &str,
        created_paths: Vec<String>,
        modified_paths: Vec<String>,
    ) -> BoxFuture<'_, Result<BtrfsSnapshotManifest, FsOpsError>> {
        let snapshot_id = snapshot_id.to_string();
        Box::pin(async move {
            let mut st = self.state.lock().expect("mock snapshot lock");
            let manifest = st.manifests.get_mut(&snapshot_id).ok_or_else(|| {
                FsOpsError::SnapshotRequired(format!("unknown snapshot '{snapshot_id}'"))
            })?;
            for p in created_paths {
                if !manifest.created_paths.contains(&p) {
                    manifest.created_paths.push(p);
                }
            }
            for p in modified_paths {
                if !manifest.modified_paths.contains(&p) {
                    manifest.modified_paths.push(p);
                }
            }
            Ok(manifest.clone())
        })
    }
}

/// Checks whether a normalized path targets a Lirai immutable/state path that user ops must never touch.
#[must_use]
pub fn is_protected_lirai_path(path: &str) -> bool {
    let norm = path.replace('\\', "/").to_ascii_lowercase();
    let state_mount = DEFAULT_STATE_SUBVOL_MOUNT.to_ascii_lowercase();
    let snap_dir = DEFAULT_SNAPSHOTS_DIR.to_ascii_lowercase();
    let agent_sys = DEFAULT_AGENT_SYSTEM_PATH.to_ascii_lowercase();

    norm.starts_with(&state_mount)
        || norm.starts_with(&snap_dir)
        || norm == agent_sys
        || norm.contains("/.local/share/lirai/state")
        || norm.contains("/lirai-state/")
        || norm.contains("/.lirai_snapshots/")
}

/// Checks whether a path is sensitive under `TaintContext.is_tainted == true` (Section 4.4A Rule 4).
#[must_use]
pub fn is_taint_sensitive_path(path: &str) -> bool {
    let norm = path.replace('\\', "/").to_ascii_lowercase();
    let patterns = [
        "/.ssh",
        "~/.ssh",
        "/.gnupg",
        "~/.gnupg",
        "/keyrings",
        "/keyring",
        "/etc/shadow",
        "/etc/sudoers",
        "/.aws/",
        "/.kube/",
        "/id_rsa",
        "/id_ed25519",
        "/kwalletd",
        "/.mozilla/",
        "/.config/google-chrome",
    ];
    patterns.iter().any(|p| norm.contains(p)) || norm.ends_with(".ssh") || norm.ends_with(".gnupg")
}

/// Safe Tier 1 filesystem manager enforcing Ring 2 RO snapshots & taint checks.
pub struct FsOpsManager {
    snapshot_client: Arc<dyn SnapshotClient>,
    trash_root: PathBuf,
    session_snapshots: Mutex<HashMap<String, BtrfsSnapshotManifest>>,
}

impl FsOpsManager {
    /// Creates a new manager using the given snapshot client and trash directory.
    #[must_use]
    pub fn new(snapshot_client: Arc<dyn SnapshotClient>, trash_root: PathBuf) -> Self {
        Self {
            snapshot_client,
            trash_root,
            session_snapshots: Mutex::new(HashMap::new()),
        }
    }

    /// Default XDG trash location (`$XDG_DATA_HOME/Trash/files` or `~/.local/share/Trash/files`).
    #[must_use]
    pub fn default_trash_root() -> PathBuf {
        if let Ok(xdg) = std::env::var("XDG_DATA_HOME") {
            if !xdg.trim().is_empty() {
                return PathBuf::from(xdg).join("Trash").join("files");
            }
        }
        if let Ok(home) = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")) {
            return PathBuf::from(home)
                .join(".local")
                .join("share")
                .join("Trash")
                .join("files");
        }
        std::env::temp_dir().join("lirai-trash")
    }

    fn validate_paths(&self, taint: &TaintContext, paths: &[&str]) -> Result<(), FsOpsError> {
        for &p in paths {
            if is_protected_lirai_path(p) {
                return Err(FsOpsError::ProtectedPath(p.to_string()));
            }
            if taint.is_tainted && is_taint_sensitive_path(p) {
                return Err(FsOpsError::TaintDenied {
                    path: p.to_string(),
                    sources: taint.sources.clone(),
                });
            }
        }
        Ok(())
    }

    async fn ensure_ro_snapshot(
        &self,
        session_id: &str,
        target_path: &str,
    ) -> Result<BtrfsSnapshotManifest, FsOpsError> {
        {
            let cache = self.session_snapshots.lock().expect("snap cache lock");
            if let Some(existing) = cache.get(session_id) {
                if existing.read_only {
                    return Ok(existing.clone());
                }
            }
        }

        let subvolume = if target_path.replace('\\', "/").starts_with("/etc") {
            "@"
        } else {
            "@home"
        };

        let manifest = self
            .snapshot_client
            .create_ro_snapshot(session_id, subvolume)
            .await?;

        if !manifest.read_only {
            return Err(FsOpsError::SnapshotRequired(format!(
                "snapshot '{}' is NOT read-only; refusing write",
                manifest.id
            )));
        }

        self.session_snapshots
            .lock()
            .expect("snap cache lock")
            .insert(session_id.to_string(), manifest.clone());
        Ok(manifest)
    }

    /// Executes `ToolCall::FsOrganize { op, src, dst }` safely with mandatory Ring 2 RO snapshot.
    pub async fn organize(
        &self,
        session_id: &str,
        taint: &TaintContext,
        op: &str,
        src: &str,
        dst: Option<&str>,
    ) -> Result<FsOpReport, FsOpsError> {
        let norm_op = op.trim().to_ascii_lowercase();
        let mut check_paths = vec![src];
        if let Some(d) = dst {
            check_paths.push(d);
        }
        self.validate_paths(taint, &check_paths)?;

        // Validate operation syntax BEFORE taking a snapshot.
        let requires_dst = matches!(norm_op.as_str(), "move" | "mv" | "copy" | "cp" | "rename");
        if requires_dst && dst.map(str::trim).unwrap_or("").is_empty() {
            return Err(FsOpsError::MissingDestination(norm_op));
        }
        if !matches!(
            norm_op.as_str(),
            "move" | "mv" | "copy" | "cp" | "rename" | "mkdir" | "trash"
        ) {
            return Err(FsOpsError::InvalidOperation(norm_op));
        }

        // MANDATORY Ring 2 BTRFS Read-Only Snapshot BEFORE any disk mutation!
        let snapshot = self.ensure_ro_snapshot(session_id, src).await?;

        let mut created_paths = Vec::new();
        let mut modified_paths = Vec::new();
        let effective_dst: Option<String>;

        match norm_op.as_str() {
            "mkdir" => {
                let target = Path::new(src);
                if !target.exists() {
                    tokio::fs::create_dir_all(target).await?;
                    created_paths.push(src.to_string());
                }
                effective_dst = None;
            }
            "copy" | "cp" => {
                let dst_str = dst.expect("validated above");
                let dst_path = Path::new(dst_str);
                let existed = dst_path.exists();
                if let Some(parent) = dst_path.parent() {
                    if !parent.as_os_str().is_empty() {
                        tokio::fs::create_dir_all(parent).await?;
                    }
                }
                copy_recursive(Path::new(src), dst_path).await?;
                if existed {
                    modified_paths.push(dst_str.to_string());
                } else {
                    created_paths.push(dst_str.to_string());
                }
                effective_dst = Some(dst_str.to_string());
            }
            "move" | "mv" | "rename" => {
                let dst_str = dst.expect("validated above");
                let dst_path = Path::new(dst_str);
                let dst_existed = dst_path.exists();
                if let Some(parent) = dst_path.parent() {
                    if !parent.as_os_str().is_empty() {
                        tokio::fs::create_dir_all(parent).await?;
                    }
                }
                move_path(Path::new(src), dst_path).await?;
                modified_paths.push(src.to_string());
                if dst_existed {
                    modified_paths.push(dst_str.to_string());
                } else {
                    created_paths.push(dst_str.to_string());
                }
                effective_dst = Some(dst_str.to_string());
            }
            "trash" => {
                tokio::fs::create_dir_all(&self.trash_root).await?;
                let src_path = Path::new(src);
                let file_name = src_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("item");
                let unique_trash = self
                    .trash_root
                    .join(format!("{}_{file_name}", Uuid::new_v4().simple()));
                move_path(src_path, &unique_trash).await?;
                modified_paths.push(src.to_string());
                let trash_str = unique_trash.to_string_lossy().to_string();
                created_paths.push(trash_str.clone());
                effective_dst = Some(trash_str);
            }
            _ => unreachable!("operation validated above"),
        }

        let _ = self
            .snapshot_client
            .record_manifest_paths(&snapshot.id, created_paths.clone(), modified_paths.clone())
            .await?;

        Ok(FsOpReport {
            op: norm_op,
            snapshot_id: snapshot.id,
            snapshot_path: snapshot.snapshot_path,
            src: src.to_string(),
            dst: effective_dst,
            created_paths,
            modified_paths,
        })
    }
}

async fn move_path(src: &Path, dst: &Path) -> Result<(), std::io::Error> {
    match tokio::fs::rename(src, dst).await {
        Ok(()) => Ok(()),
        Err(_) => {
            copy_recursive(src, dst).await?;
            if src.is_dir() {
                tokio::fs::remove_dir_all(src).await?;
            } else {
                tokio::fs::remove_file(src).await?;
            }
            Ok(())
        }
    }
}

fn copy_recursive<'a>(
    src: &'a Path,
    dst: &'a Path,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), std::io::Error>> + Send + 'a>> {
    Box::pin(async move {
        let meta = tokio::fs::metadata(src).await?;
        if meta.is_dir() {
            tokio::fs::create_dir_all(dst).await?;
            let mut entries = tokio::fs::read_dir(src).await?;
            while let Some(entry) = entries.next_entry().await? {
                let child_src = entry.path();
                let child_dst = dst.join(entry.file_name());
                copy_recursive(&child_src, &child_dst).await?;
            }
        } else {
            tokio::fs::copy(src, dst).await?;
        }
        Ok(())
    })
}
