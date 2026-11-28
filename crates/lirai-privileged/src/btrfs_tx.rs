//! BTRFS Read-Only Snapshot & Atomic Session Undo Manager
//! (`LiraiOS-Plan.md` Section 0 #3, 4.1, 4.3, Step 2, Section 8).
//!
//! Security & Reliability Invariants:
//! - Snapshots are ALWAYS created **read-only** (`btrfs subvolume snapshot -r`) inside
//!   `/.lirai_snapshots` (`0700 root:root`), immune to user-space ransomware tampering.
//! - Subvolume `@lirai_state` (`/var/lib/lirai-state` and `~/.local/share/lirai/state`)
//!   is STRICTLY EXCLUDED from snapshots and rollbacks so `lirai_state.db` and Undo
//!   history can NEVER be rolled back or wiped.
//! - Atomic Undo restores modified/deleted files via `cp --reflink=always` from the
//!   read-only snapshot and removes newly created files listed in `created_paths`.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use chrono::Utc;
use lirai_proto::{
    BtrfsSnapshotManifest, DEFAULT_SNAPSHOTS_DIR, DEFAULT_STATE_SUBVOL_MOUNT,
};
use thiserror::Error;
use uuid::Uuid;

use crate::taint::normalize_path_lexical;

/// Errors returned by [`BtrfsTxManager`] and storage backends.
#[derive(Debug, Error)]
pub enum BtrfsTxError {
    #[error("Subvolume '{0}' cannot be snapshotted (only '@home' and '@' are permitted; '@lirai_state' is strictly excluded)")]
    UnsupportedSubvolume(String),

    #[error("Protected '@lirai_state' or snapshot path cannot be recorded or reverted: {0}")]
    ProtectedPathViolation(String),

    #[error("Snapshot '{0}' not found")]
    SnapshotNotFound(String),

    #[error("No active snapshots found for session '{0}'")]
    SessionNotFound(String),

    #[error("Snapshot '{0}' has already been reverted")]
    AlreadyReverted(String),

    #[error("Snapshot immutability verification failed for '{path}': {reason}")]
    ImmutabilityViolation { path: String, reason: String },

    #[error("Backend command '{cmd}' failed: {stderr}")]
    CommandFailed { cmd: String, stderr: String },

    #[error("Filesystem I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Summary returned after an atomic session Undo operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoReport {
    pub session_id: String,
    pub restored_files: usize,
    pub deleted_files: usize,
    pub elapsed_ms: u64,
}

/// Pluggable storage backend enabling authentic Linux BTRFS execution (`btrfs` + `cp --reflink=always`)
/// as well as fast local filesystem transactional tests on both Windows and Linux.
pub trait SnapshotBackend: Send + Sync {
    /// Creates a read-only snapshot of `subvolume_source` (`"@home"` or `"@"`) named `snapshot_id`.
    /// Returns the filesystem path of the newly created read-only snapshot.
    fn create_ro_snapshot(
        &self,
        subvolume_source: &str,
        snapshot_id: &str,
    ) -> Result<PathBuf, BtrfsTxError>;

    /// Restores a single modified or deleted file from the read-only snapshot back to `live_path`.
    fn restore_file_from_snapshot(
        &self,
        subvolume_source: &str,
        snapshot_path: &Path,
        live_path: &Path,
    ) -> Result<(), BtrfsTxError>;

    /// Deletes a file or empty directory created during the session.
    fn delete_created_path(&self, live_path: &Path) -> Result<bool, BtrfsTxError>;

    /// Verifies that the snapshot remains read-only and immutable.
    fn verify_snapshot_immutable(&self, snapshot_path: &Path) -> Result<(), BtrfsTxError>;

    /// Returns extra backend-specific protected state/snapshot directories that must never be rolled back.
    fn extra_protected_dirs(&self) -> Vec<PathBuf> {
        Vec::new()
    }
}

/// Authentic Linux BTRFS backend executing `btrfs subvolume snapshot -r` and `cp --reflink=always`.
#[derive(Debug, Clone)]
pub struct LinuxBtrfsBackend {
    pub home_mount: PathBuf,
    pub root_mount: PathBuf,
    pub snapshots_dir: PathBuf,
    pub state_mount: PathBuf,
}

impl Default for LinuxBtrfsBackend {
    fn default() -> Self {
        Self {
            home_mount: PathBuf::from("/home"),
            root_mount: PathBuf::from("/"),
            snapshots_dir: PathBuf::from(DEFAULT_SNAPSHOTS_DIR),
            state_mount: PathBuf::from(DEFAULT_STATE_SUBVOL_MOUNT),
        }
    }
}

impl LinuxBtrfsBackend {
    fn mount_for_subvolume(&self, subvolume_source: &str) -> Result<&Path, BtrfsTxError> {
        match subvolume_source {
            "@home" => Ok(&self.home_mount),
            "@" => Ok(&self.root_mount),
            other => Err(BtrfsTxError::UnsupportedSubvolume(other.to_string())),
        }
    }

    fn ensure_snapshots_dir_0700(&self) -> Result<(), BtrfsTxError> {
        fs::create_dir_all(&self.snapshots_dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&self.snapshots_dir, fs::Permissions::from_mode(0o700))?;
        }
        Ok(())
    }

    fn map_live_to_snapshot(
        &self,
        subvolume_source: &str,
        snapshot_path: &Path,
        live_path: &Path,
    ) -> Result<PathBuf, BtrfsTxError> {
        let mount = self.mount_for_subvolume(subvolume_source)?;
        let rel = live_path.strip_prefix(mount).map_err(|_| {
            BtrfsTxError::CommandFailed {
                cmd: "map_live_to_snapshot".into(),
                stderr: format!(
                    "path '{}' is outside subvolume mount '{}'",
                    live_path.display(),
                    mount.display()
                ),
            }
        })?;
        Ok(snapshot_path.join(rel))
    }
}

impl SnapshotBackend for LinuxBtrfsBackend {
    fn create_ro_snapshot(
        &self,
        subvolume_source: &str,
        snapshot_id: &str,
    ) -> Result<PathBuf, BtrfsTxError> {
        let source_mount = self.mount_for_subvolume(subvolume_source)?;
        self.ensure_snapshots_dir_0700()?;
        let dest = self.snapshots_dir.join(snapshot_id);

        #[cfg(target_os = "linux")]
        {
            let output = std::process::Command::new("btrfs")
                .args(["subvolume", "snapshot", "-r"])
                .arg(source_mount)
                .arg(&dest)
                .output()?;
            if !output.status.success() {
                return Err(BtrfsTxError::CommandFailed {
                    cmd: "btrfs subvolume snapshot -r".to_string(),
                    stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
                });
            }
            Ok(dest)
        }

        #[cfg(not(target_os = "linux"))]
        {
            let _ = (source_mount, dest);
            Err(BtrfsTxError::CommandFailed {
                cmd: "btrfs subvolume snapshot -r".to_string(),
                stderr: "LinuxBtrfsBackend requires a Linux BTRFS host; use LocalFsTransactionBackend on non-Linux hosts".to_string(),
            })
        }
    }

    fn restore_file_from_snapshot(
        &self,
        subvolume_source: &str,
        snapshot_path: &Path,
        live_path: &Path,
    ) -> Result<(), BtrfsTxError> {
        let snap_file = self.map_live_to_snapshot(subvolume_source, snapshot_path, live_path)?;
        if let Some(parent) = live_path.parent() {
            fs::create_dir_all(parent)?;
        }

        #[cfg(target_os = "linux")]
        {
            let output = std::process::Command::new("cp")
                .args(["--reflink=always", "--preserve=all", "--force", "--"])
                .arg(&snap_file)
                .arg(live_path)
                .output()?;
            if !output.status.success() {
                return Err(BtrfsTxError::CommandFailed {
                    cmd: "cp --reflink=always".to_string(),
                    stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
                });
            }
            Ok(())
        }

        #[cfg(not(target_os = "linux"))]
        {
            let _ = snap_file;
            Err(BtrfsTxError::CommandFailed {
                cmd: "cp --reflink=always".to_string(),
                stderr: "LinuxBtrfsBackend requires a Linux host".to_string(),
            })
        }
    }

    fn delete_created_path(&self, live_path: &Path) -> Result<bool, BtrfsTxError> {
        if !live_path.exists() {
            return Ok(false);
        }
        if live_path.is_dir() {
            fs::remove_dir_all(live_path)?;
        } else {
            fs::remove_file(live_path)?;
        }
        Ok(true)
    }

    fn verify_snapshot_immutable(&self, snapshot_path: &Path) -> Result<(), BtrfsTxError> {
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Ok(meta) = fs::metadata(&self.snapshots_dir) {
                let mode = meta.permissions().mode() & 0o777;
                if mode != 0o700 {
                    return Err(BtrfsTxError::ImmutabilityViolation {
                        path: self.snapshots_dir.display().to_string(),
                        reason: format!("expected 0700 permissions on snapshots root, got {mode:04o}"),
                    });
                }
            }
            let output = std::process::Command::new("btrfs")
                .args(["property", "get", "-ts"])
                .arg(snapshot_path)
                .arg("ro")
                .output()?;
            let stdout = String::from_utf8_lossy(&output.stdout);
            if !output.status.success() || !stdout.contains("ro=true") {
                return Err(BtrfsTxError::ImmutabilityViolation {
                    path: snapshot_path.display().to_string(),
                    reason: format!("btrfs ro property not true: '{stdout}'"),
                });
            }
            Ok(())
        }

        #[cfg(not(target_os = "linux"))]
        {
            let _ = snapshot_path;
            Err(BtrfsTxError::CommandFailed {
                cmd: "btrfs property get".to_string(),
                stderr: "LinuxBtrfsBackend requires a Linux host".to_string(),
            })
        }
    }

    fn extra_protected_dirs(&self) -> Vec<PathBuf> {
        vec![self.state_mount.clone(), self.snapshots_dir.clone()]
    }
}

/// Cross-platform local filesystem transactional snapshot backend for native Windows & Linux testing.
///
/// Mirrors the exact subvolume semantics of Section 4.1 (`@home`, `@`, `@lirai_snapshots`, `@lirai_state`),
/// enforcing read-only snapshot file/directory permissions and strict `@lirai_state` exclusion.
#[derive(Debug, Clone)]
pub struct LocalFsTransactionBackend {
    pub home_root: PathBuf,
    pub root_etc_dir: PathBuf,
    pub snapshots_dir: PathBuf,
    pub state_dir: PathBuf,
}

impl LocalFsTransactionBackend {
    /// Initializes a local sandboxed subvolume tree rooted under `base_dir`.
    pub fn in_dir(base_dir: &Path) -> Result<Self, BtrfsTxError> {
        let home_root = base_dir.join("home");
        let root_etc_dir = base_dir.join("root");
        let snapshots_dir = base_dir.join(".lirai_snapshots");
        let state_dir = base_dir.join("var_lib_lirai_state");

        fs::create_dir_all(&home_root)?;
        fs::create_dir_all(&root_etc_dir)?;
        fs::create_dir_all(&snapshots_dir)?;
        fs::create_dir_all(&state_dir)?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&snapshots_dir, fs::Permissions::from_mode(0o700))?;
        }

        Ok(Self {
            home_root,
            root_etc_dir,
            snapshots_dir,
            state_dir,
        })
    }

    fn source_root(&self, subvolume_source: &str) -> Result<&Path, BtrfsTxError> {
        match subvolume_source {
            "@home" => Ok(&self.home_root),
            "@" => Ok(&self.root_etc_dir),
            other => Err(BtrfsTxError::UnsupportedSubvolume(other.to_string())),
        }
    }
}

impl SnapshotBackend for LocalFsTransactionBackend {
    fn create_ro_snapshot(
        &self,
        subvolume_source: &str,
        snapshot_id: &str,
    ) -> Result<PathBuf, BtrfsTxError> {
        let src_root = self.source_root(subvolume_source)?;
        fs::create_dir_all(&self.snapshots_dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&self.snapshots_dir, fs::Permissions::from_mode(0o700))?;
        }

        let snap_dest = self.snapshots_dir.join(snapshot_id);
        fs::create_dir_all(&snap_dest)?;

        let extra_protected = self.extra_protected_dirs();
        copy_tree_excluding_state(src_root, &snap_dest, &extra_protected)?;
        mark_tree_readonly(&snap_dest)?;

        Ok(snap_dest)
    }

    fn restore_file_from_snapshot(
        &self,
        subvolume_source: &str,
        snapshot_path: &Path,
        live_path: &Path,
    ) -> Result<(), BtrfsTxError> {
        let src_root = self.source_root(subvolume_source)?;
        let rel = live_path
            .strip_prefix(src_root)
            .map_err(|_| BtrfsTxError::CommandFailed {
                cmd: "local_restore".into(),
                stderr: format!(
                    "live path '{}' is not inside subvolume root '{}'",
                    live_path.display(),
                    src_root.display()
                ),
            })?;

        let snap_file = snapshot_path.join(rel);
        if !snap_file.exists() {
            return Err(BtrfsTxError::CommandFailed {
                cmd: "local_restore".into(),
                stderr: format!(
                    "snapshot file '{}' does not exist in read-only snapshot",
                    snap_file.display()
                ),
            });
        }

        if let Some(parent) = live_path.parent() {
            fs::create_dir_all(parent)?;
        }

        // If the live target currently exists and was marked read-only, make it writable before overwriting.
        if live_path.exists() {
            set_writable(live_path)?;
        }

        fs::copy(&snap_file, live_path)?;
        // Restored live file must be writable by the user while snapshot remains strictly read-only.
        set_writable(live_path)?;
        Ok(())
    }

    fn delete_created_path(&self, live_path: &Path) -> Result<bool, BtrfsTxError> {
        if !live_path.exists() {
            return Ok(false);
        }
        set_writable(live_path)?;
        if live_path.is_dir() {
            fs::remove_dir_all(live_path)?;
        } else {
            fs::remove_file(live_path)?;
        }
        Ok(true)
    }

    fn verify_snapshot_immutable(&self, snapshot_path: &Path) -> Result<(), BtrfsTxError> {
        if !snapshot_path.exists() {
            return Err(BtrfsTxError::ImmutabilityViolation {
                path: snapshot_path.display().to_string(),
                reason: "snapshot directory does not exist".to_string(),
            });
        }

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let root_mode = fs::metadata(&self.snapshots_dir)?.permissions().mode() & 0o777;
            if root_mode != 0o700 {
                return Err(BtrfsTxError::ImmutabilityViolation {
                    path: self.snapshots_dir.display().to_string(),
                    reason: format!("snapshots root expected 0700, got {root_mode:04o}"),
                });
            }
        }

        verify_tree_readonly(snapshot_path)
    }

    fn extra_protected_dirs(&self) -> Vec<PathBuf> {
        vec![self.state_dir.clone(), self.snapshots_dir.clone()]
    }
}

#[derive(Default)]
struct SnapshotStore {
    /// Snapshots stored in chronological insertion order.
    manifests: Vec<BtrfsSnapshotManifest>,
    /// Lookup index mapping `snapshot_id` -> index in `manifests`.
    id_index: HashMap<String, usize>,
}

/// High-level BTRFS Transaction Manager coordinating read-only snapshots, manifest path tracking,
/// `@lirai_state` isolation, and atomic session rollback (`Ctrl+Z`).
pub struct BtrfsTxManager {
    backend: Arc<dyn SnapshotBackend>,
    /// Single unified lock over manifests & ID index (eliminates any AB-BA lock-order deadlock).
    store: Mutex<SnapshotStore>,
}

impl std::fmt::Debug for BtrfsTxManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let count = self.store.lock().map(|s| s.manifests.len()).unwrap_or(0);
        f.debug_struct("BtrfsTxManager")
            .field("snapshot_count", &count)
            .finish_non_exhaustive()
    }
}

impl BtrfsTxManager {
    /// Creates a new transaction manager wrapping any [`SnapshotBackend`].
    #[must_use]
    pub fn new(backend: Arc<dyn SnapshotBackend>) -> Self {
        Self {
            backend,
            store: Mutex::new(SnapshotStore::default()),
        }
    }

    /// Creates a manager backed by the real Linux BTRFS CLI (`btrfs` + `cp --reflink=always`).
    #[must_use]
    pub fn new_linux() -> Self {
        Self::new(Arc::new(LinuxBtrfsBackend::default()))
    }

    /// Creates a read-only snapshot (`tx_<id>`) for `session_id` on `@home` or `@`.
    pub fn create_ro_snapshot(
        &self,
        session_id: impl Into<String>,
        subvolume_source: &str,
    ) -> Result<BtrfsSnapshotManifest, BtrfsTxError> {
        if !matches!(subvolume_source, "@home" | "@") {
            return Err(BtrfsTxError::UnsupportedSubvolume(
                subvolume_source.to_string(),
            ));
        }

        let id = format!("tx_{}", Uuid::new_v4().simple());
        let snapshot_path = self.backend.create_ro_snapshot(subvolume_source, &id)?;

        let manifest = BtrfsSnapshotManifest {
            id: id.clone(),
            session_id: session_id.into(),
            subvolume_source: subvolume_source.to_string(),
            snapshot_path: snapshot_path.to_string_lossy().into_owned(),
            created_paths: Vec::new(),
            modified_paths: Vec::new(),
            created_at: Utc::now().to_rfc3339(),
            is_reverted: false,
            read_only: true,
        };

        let mut store = self.store.lock().expect("snapshot store mutex poisoned");
        let pos = store.manifests.len();
        store.manifests.push(manifest.clone());
        store.id_index.insert(id, pos);
        Ok(manifest)
    }

    /// Appends newly created and modified/deleted paths to a snapshot manifest,
    /// strictly rejecting any path targeting `@lirai_state` or `/.lirai_snapshots`
    /// and rejecting snapshots that have already been reverted.
    pub fn record_paths(
        &self,
        snapshot_id: &str,
        created_paths: &[String],
        modified_paths: &[String],
    ) -> Result<BtrfsSnapshotManifest, BtrfsTxError> {
        let extra = self.backend.extra_protected_dirs();
        for p in created_paths.iter().chain(modified_paths.iter()) {
            if is_protected_state_path(Path::new(p), &extra) {
                return Err(BtrfsTxError::ProtectedPathViolation(p.clone()));
            }
        }

        let mut store = self.store.lock().expect("snapshot store mutex poisoned");
        let &pos = store
            .id_index
            .get(snapshot_id)
            .ok_or_else(|| BtrfsTxError::SnapshotNotFound(snapshot_id.to_string()))?;
        let manifest = &mut store.manifests[pos];
        if manifest.is_reverted {
            return Err(BtrfsTxError::AlreadyReverted(snapshot_id.to_string()));
        }

        for p in created_paths {
            if !manifest.created_paths.contains(p) {
                manifest.created_paths.push(p.clone());
            }
        }
        for p in modified_paths {
            if !manifest.modified_paths.contains(p) {
                manifest.modified_paths.push(p.clone());
            }
        }
        Ok(manifest.clone())
    }

    /// Atomically rolls back all un-reverted snapshots belonging to `session_id`:
    /// restores `modified_paths` from the read-only snapshot and deletes `created_paths`,
    /// never touching `@lirai_state` and preserving read-only snapshot immutability.
    pub fn undo_session(&self, session_id: &str) -> Result<UndoReport, BtrfsTxError> {
        let started = Instant::now();
        let extra = self.backend.extra_protected_dirs();

        let target_positions: Vec<usize> = {
            let store = self.store.lock().expect("snapshot store mutex poisoned");
            store
                .manifests
                .iter()
                .enumerate()
                .filter(|(_, m)| m.session_id == session_id)
                .map(|(i, _)| i)
                .collect()
        };

        if target_positions.is_empty() {
            return Err(BtrfsTxError::SessionNotFound(session_id.to_string()));
        }

        let mut restored_files = 0usize;
        let mut deleted_files = 0usize;
        let mut any_active = false;

        // Revert in reverse chronological order so stacked snapshots unwind cleanly.
        for &pos in target_positions.iter().rev() {
            let manifest = {
                let store = self.store.lock().expect("snapshot store mutex poisoned");
                store.manifests[pos].clone()
            };

            if manifest.is_reverted {
                continue;
            }
            any_active = true;

            let snap_path = PathBuf::from(&manifest.snapshot_path);

            for modified in &manifest.modified_paths {
                let live = Path::new(modified);
                if is_protected_state_path(live, &extra) {
                    return Err(BtrfsTxError::ProtectedPathViolation(modified.clone()));
                }
                self.backend.restore_file_from_snapshot(
                    &manifest.subvolume_source,
                    &snap_path,
                    live,
                )?;
                restored_files += 1;
            }

            // Delete created paths in reverse order (files before parent dirs if nested).
            for created in manifest.created_paths.iter().rev() {
                let live = Path::new(created);
                if is_protected_state_path(live, &extra) {
                    return Err(BtrfsTxError::ProtectedPathViolation(created.clone()));
                }
                if self.backend.delete_created_path(live)? {
                    deleted_files += 1;
                }
            }

            let mut store = self.store.lock().expect("snapshot store mutex poisoned");
            store.manifests[pos].is_reverted = true;
        }

        if !any_active {
            return Err(BtrfsTxError::AlreadyReverted(session_id.to_string()));
        }

        let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        Ok(UndoReport {
            session_id: session_id.to_string(),
            restored_files,
            deleted_files,
            elapsed_ms,
        })
    }

    /// Lists up to `limit` most recent snapshot manifests (newest first).
    #[must_use]
    pub fn list_snapshots(&self, limit: u32) -> Vec<BtrfsSnapshotManifest> {
        let store = self.store.lock().expect("snapshot store mutex poisoned");
        let max = if limit == 0 {
            store.manifests.len()
        } else {
            usize::try_from(limit).unwrap_or(usize::MAX)
        };
        store.manifests.iter().rev().take(max).cloned().collect()
    }

    /// Verifies that a recorded snapshot remains strictly read-only and immutable.
    pub fn verify_snapshot_immutable(&self, snapshot_id: &str) -> Result<(), BtrfsTxError> {
        let snap_path = {
            let store = self.store.lock().expect("snapshot store mutex poisoned");
            let &pos = store
                .id_index
                .get(snapshot_id)
                .ok_or_else(|| BtrfsTxError::SnapshotNotFound(snapshot_id.to_string()))?;
            PathBuf::from(&store.manifests[pos].snapshot_path)
        };
        self.backend.verify_snapshot_immutable(&snap_path)
    }
}

/// Returns `true` if `path` resides inside `@lirai_state` (`/var/lib/lirai-state`,
/// `~/.local/share/lirai/state`, `lirai_state.db`) or `/.lirai_snapshots`.
#[must_use]
pub fn is_protected_state_path(path: &Path, extra_protected_dirs: &[PathBuf]) -> bool {
    let raw = path.to_string_lossy();
    let norm = normalize_path_lexical(&raw).to_ascii_lowercase();

    const PROTECTED_MARKERS: &[&str] = &[
        "/var/lib/lirai-state",
        ".local/share/lirai/state",
        "/.lirai_snapshots",
        "lirai_state.db",
        "lirai_state.db-wal",
        "lirai_state.db-shm",
    ];

    for marker in PROTECTED_MARKERS {
        if norm == *marker
            || norm.starts_with(&format!("{marker}/"))
            || norm.contains(&format!("/{marker}/"))
            || norm.ends_with(&format!("/{marker}"))
            || norm.contains(marker)
        {
            return true;
        }
    }

    for protected in extra_protected_dirs {
        let prot_norm = normalize_path_lexical(&protected.to_string_lossy()).to_ascii_lowercase();
        if !prot_norm.is_empty()
            && (norm == prot_norm || norm.starts_with(&format!("{prot_norm}/")))
        {
            return true;
        }
    }

    false
}

fn copy_tree_excluding_state(
    src: &Path,
    dst: &Path,
    extra_protected: &[PathBuf],
) -> Result<(), BtrfsTxError> {
    if !src.exists() {
        return Ok(());
    }
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let src_path = entry.path();
        if is_protected_state_path(&src_path, extra_protected) {
            continue;
        }
        let dst_path = dst.join(entry.file_name());
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            copy_tree_excluding_state(&src_path, &dst_path, extra_protected)?;
        } else if file_type.is_file() {
            fs::copy(&src_path, &dst_path)?;
        }
    }
    Ok(())
}

fn mark_tree_readonly(path: &Path) -> Result<(), BtrfsTxError> {
    if path.is_dir() {
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            mark_tree_readonly(&entry.path())?;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o500))?;
        }
        #[cfg(not(unix))]
        {
            let mut perms = fs::metadata(path)?.permissions();
            perms.set_readonly(true);
            let _ = fs::set_permissions(path, perms);
        }
    } else {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o400))?;
        }
        #[cfg(not(unix))]
        {
            let mut perms = fs::metadata(path)?.permissions();
            perms.set_readonly(true);
            fs::set_permissions(path, perms)?;
        }
    }
    Ok(())
}

fn verify_tree_readonly(path: &Path) -> Result<(), BtrfsTxError> {
    let meta = fs::metadata(path)?;
    if meta.is_file() {
        if !meta.permissions().readonly() {
            return Err(BtrfsTxError::ImmutabilityViolation {
                path: path.display().to_string(),
                reason: "snapshot file is writable".to_string(),
            });
        }
        return Ok(());
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = meta.permissions().mode() & 0o777;
        if mode & 0o222 != 0 {
            return Err(BtrfsTxError::ImmutabilityViolation {
                path: path.display().to_string(),
                reason: format!("snapshot directory has write bits set: {mode:04o}"),
            });
        }
    }

    for entry in fs::read_dir(path)? {
        let entry = entry?;
        verify_tree_readonly(&entry.path())?;
    }
    Ok(())
}

#[allow(clippy::permissions_set_readonly_false)]
fn set_writable(path: &Path) -> Result<(), BtrfsTxError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if path.is_dir() { 0o700 } else { 0o600 };
        fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
    }
    #[cfg(not(unix))]
    {
        let mut perms = fs::metadata(path)?.permissions();
        perms.set_readonly(false);
        fs::set_permissions(path, perms)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::OpenOptions;
    use tempfile::TempDir;

    #[test]
    fn rollback_20_modified_deleted_and_5_created_files_under_100ms_preserving_lirai_state() {
        let tmp = TempDir::new().expect("tempdir");
        let backend = Arc::new(LocalFsTransactionBackend::in_dir(tmp.path()).expect("init fs"));
        let manager = BtrfsTxManager::new(backend.clone());

        // Populate 20 original user files in `@home`.
        let user_docs = backend.home_root.join("alice").join("Documents");
        fs::create_dir_all(&user_docs).expect("create docs");
        let mut original_paths = Vec::with_capacity(20);
        for i in 0..20 {
            let p = user_docs.join(format!("doc_{i:02}.txt"));
            fs::write(&p, format!("original-content-{i}")).expect("write original");
            original_paths.push(p);
        }

        // Populate `@lirai_state` DB BOTH at dedicated state mount AND inside bind-mount mirror under @home.
        let state_db = backend.state_dir.join("lirai_state.db");
        fs::write(&state_db, "SQLITE_STATE_V1").expect("write state db");
        let home_state_bind = backend
            .home_root
            .join("alice")
            .join(".local")
            .join("share")
            .join("lirai")
            .join("state");
        fs::create_dir_all(&home_state_bind).expect("create bind state dir");
        let home_state_db = home_state_bind.join("lirai_state.db");
        fs::write(&home_state_db, "BIND_STATE_V1").expect("write bind state db");

        // Reject snapshotting @lirai_state directly.
        assert!(matches!(
            manager.create_ro_snapshot("sess-bad", "@lirai_state"),
            Err(BtrfsTxError::UnsupportedSubvolume(_))
        ));

        // 1. Create read-only snapshot of @home BEFORE mutations.
        let snap = manager
            .create_ro_snapshot("sess-42", "@home")
            .expect("create RO snapshot");
        assert!(snap.read_only);
        assert_eq!(snap.subvolume_source, "@home");
        manager
            .verify_snapshot_immutable(&snap.id)
            .expect("snapshot must be immutable/read-only");

        // Verify @lirai_state was NOT copied into snapshot.
        let snap_bind_state = PathBuf::from(&snap.snapshot_path)
            .join("alice")
            .join(".local")
            .join("share")
            .join("lirai")
            .join("state");
        assert!(
            !snap_bind_state.exists(),
            "@lirai_state bind dir must never be included in @home snapshot"
        );

        // Verify attempting to tamper with a snapshot file fails with PermissionDenied.
        let snap_sample = PathBuf::from(&snap.snapshot_path)
            .join("alice")
            .join("Documents")
            .join("doc_00.txt");
        let tamper_attempt = OpenOptions::new().write(true).open(&snap_sample);
        assert!(
            tamper_attempt.is_err(),
            "read-only snapshot file must reject write opens"
        );

        // 2. Simulate session mutations:
        //    - Modify 12 files (simulating edits/ransomware encryption)
        //    - Delete 8 files
        //    - Create 5 brand-new files
        //    - Advance `@lirai_state` DB (recording this undo session!)
        let mut modified_strs = Vec::with_capacity(20);
        for (i, path) in original_paths.iter().enumerate() {
            if i < 12 {
                fs::write(path, format!("CORRUPTED_BY_SESSION_{i}")).expect("modify file");
            } else {
                fs::remove_file(path).expect("delete file");
            }
            modified_strs.push(path.to_string_lossy().into_owned());
        }

        let mut created_paths = Vec::with_capacity(5);
        let mut created_strs = Vec::with_capacity(5);
        for i in 0..5 {
            let p = user_docs.join(format!("new_artifact_{i}.tmp"));
            fs::write(&p, format!("new-file-{i}")).expect("create new file");
            created_strs.push(p.to_string_lossy().into_owned());
            created_paths.push(p);
        }

        // Advance both @lirai_state DB files to V2 after snapshot.
        fs::write(&state_db, "SQLITE_STATE_V2_MUST_SURVIVE_UNDO").expect("advance state db");
        fs::write(&home_state_db, "BIND_STATE_V2_MUST_SURVIVE_UNDO")
            .expect("advance bind state db");

        // Attempting to record @lirai_state in manifest must be rejected!
        assert!(matches!(
            manager.record_paths(
                &snap.id,
                &[],
                &[state_db.to_string_lossy().into_owned()]
            ),
            Err(BtrfsTxError::ProtectedPathViolation(_))
        ));
        assert!(matches!(
            manager.record_paths(
                &snap.id,
                &[home_state_db.to_string_lossy().into_owned()],
                &[]
            ),
            Err(BtrfsTxError::ProtectedPathViolation(_))
        ));

        // Record the 5 created + 20 modified/deleted paths.
        manager
            .record_paths(&snap.id, &created_strs, &modified_strs)
            .expect("record paths");

        // 3. Execute atomic Undo and verify < 100 ms SLA!
        let report = manager.undo_session("sess-42").expect("undo session");
        assert_eq!(report.restored_files, 20);
        assert_eq!(report.deleted_files, 5);
        assert!(
            report.elapsed_ms < 100,
            "undo took {} ms, expected < 100 ms",
            report.elapsed_ms
        );

        // 4. Verify all 20 original files restored verbatim and all 5 created files deleted.
        for (i, path) in original_paths.iter().enumerate() {
            let content = fs::read_to_string(path).expect("restored file must exist");
            assert_eq!(content, format!("original-content-{i}"));
        }
        for path in &created_paths {
            assert!(!path.exists(), "created file '{}' should be deleted", path.display());
        }

        // 5. Verify @lirai_state DB remained completely untouched (still V2!).
        assert_eq!(
            fs::read_to_string(&state_db).expect("read state db"),
            "SQLITE_STATE_V2_MUST_SURVIVE_UNDO"
        );
        assert_eq!(
            fs::read_to_string(&home_state_db).expect("read bind state db"),
            "BIND_STATE_V2_MUST_SURVIVE_UNDO"
        );

        // 6. Verify snapshot is STILL immutable read-only after rollback.
        manager
            .verify_snapshot_immutable(&snap.id)
            .expect("snapshot remains immutable after rollback");
    }

    #[test]
    fn root_subvolume_snapshot_restores_etc_config_mutation() {
        let tmp = TempDir::new().expect("tempdir");
        let backend = Arc::new(LocalFsTransactionBackend::in_dir(tmp.path()).expect("init fs"));
        let manager = BtrfsTxManager::new(backend.clone());

        let etc_dir = backend.root_etc_dir.join("etc").join("lirai");
        fs::create_dir_all(&etc_dir).expect("create etc");
        let cfg = etc_dir.join("seclab_scope.json");
        fs::write(&cfg, r#"{"authorized_cidrs":["127.0.0.0/8"]}"#).expect("write etc cfg");

        let snap = manager
            .create_ro_snapshot("sess-etc", "@")
            .expect("snapshot @");
        assert_eq!(snap.subvolume_source, "@");
        assert!(snap.read_only);

        fs::write(&cfg, "CORRUPTED_CONFIG").expect("corrupt etc cfg");
        manager
            .record_paths(&snap.id, &[], &[cfg.to_string_lossy().into_owned()])
            .expect("record etc path");

        let rep = manager.undo_session("sess-etc").expect("undo @ session");
        assert_eq!(rep.restored_files, 1);
        assert_eq!(rep.deleted_files, 0);
        assert_eq!(
            fs::read_to_string(&cfg).expect("read restored cfg"),
            r#"{"authorized_cidrs":["127.0.0.0/8"]}"#
        );

        // Recording paths on an already-reverted snapshot must fail with AlreadyReverted.
        assert!(matches!(
            manager.record_paths(&snap.id, &[], &[cfg.to_string_lossy().into_owned()]),
            Err(BtrfsTxError::AlreadyReverted(_))
        ));
    }

    #[test]
    fn concurrent_snapshot_create_record_and_verify_never_deadlock() {
        let tmp = TempDir::new().expect("tempdir");
        let backend = Arc::new(LocalFsTransactionBackend::in_dir(tmp.path()).expect("init fs"));
        let manager = Arc::new(BtrfsTxManager::new(backend.clone()));

        let seed = backend.home_root.join("seed.txt");
        fs::write(&seed, "seed").expect("write seed");
        let initial = manager
            .create_ro_snapshot("shared-sess", "@home")
            .expect("initial snapshot");

        std::thread::scope(|s| {
            for t in 0..4 {
                let mgr = Arc::clone(&manager);
                let snap_id = initial.id.clone();
                let path_str = backend
                    .home_root
                    .join(format!("worker_{t}.txt"))
                    .to_string_lossy()
                    .into_owned();
                s.spawn(move || {
                    for i in 0..10 {
                        let created = mgr
                            .create_ro_snapshot(format!("sess-{t}-{i}"), "@home")
                            .expect("concurrent create");
                        mgr.verify_snapshot_immutable(&created.id)
                            .expect("concurrent verify");
                        mgr.record_paths(&snap_id, &[format!("{path_str}_{i}")], &[])
                            .expect("concurrent record");
                    }
                });
            }
        });

        assert_eq!(manager.list_snapshots(100).len(), 41);
    }
}
