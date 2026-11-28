//! `lirai-privileged` — Protected System Daemon for **Lirai OS v2.1**
//! (`LiraiOS-Plan.md` Section 0 #2/#3/#4/#7, Section 1, 4.1, 4.2, 4.5, Step 2).
//!
//! Runs with minimal root capabilities on `/run/lirai-sys/priv.sock` (group `lirai`),
//! strictly separated from user-session daemons (`lirai-core`, `lirai-voice`, `lirai-brain`).

pub mod btrfs_tx;
pub mod firewall;
pub mod guard;
pub mod pkg_root;
pub mod seclab;
pub mod sentinel;
pub mod taint;
pub mod yield_watch;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Result;
use chrono::Utc;
use lirai_proto::{
    IpcError, IpcListener, IpcStream, PrivilegedRequest, PrivilegedResponse, RingLevel,
    SecLabMode, SecLabScope, SecurityEvent, SecuritySeverity, ToolStatus,
    DEFAULT_SECLAB_SCOPE_PATH,
};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::watch;
use uuid::Uuid;

use crate::btrfs_tx::{BtrfsTxManager, LinuxBtrfsBackend, LocalFsTransactionBackend};
use crate::firewall::{
    load_seclab_scope, FirewallManager, InMemoryFirewallBackend, LinuxNftablesBackend,
};
use crate::guard::{current_unix_ms, GuardDecision, NonceManager, PolicyGuard};
use crate::pkg_root::{LinuxPacmanBackend, MockPkgBackend, PkgError, PkgRootManager};
use crate::seclab::{LinuxSecLabBackend, LocalSecLabBackend, SecLabController, SecLabError};
use crate::sentinel::Sentinel;
use crate::taint::TaintDecision;
use crate::yield_watch::YieldWatcher;

/// Shared runtime state owned by the `lirai-privileged` async IPC daemon.
pub struct PrivilegedState {
    pub nonces: Arc<NonceManager>,
    pub guard: Arc<PolicyGuard>,
    pub btrfs: Arc<BtrfsTxManager>,
    pub firewall: Arc<FirewallManager>,
    pub seclab: Arc<SecLabController>,
    pub sentinel: Arc<Sentinel>,
    pub yield_watcher: Arc<YieldWatcher>,
    pub pkg: Arc<PkgRootManager>,
}

impl PrivilegedState {
    /// Builds a fully functional cross-platform sandboxed daemon state rooted at `base_dir`.
    ///
    /// Uses real local filesystem snapshots (`LocalFsTransactionBackend`), in-memory `nftables`
    /// rule verification (`InMemoryFirewallBackend`), local `@seclab` directory resets
    /// (`LocalSecLabBackend`), and `MockPkgBackend`. Runs natively on both Windows and Linux.
    pub fn new_sandboxed(base_dir: &Path) -> Result<Self> {
        let nonces = Arc::new(NonceManager::new_random());
        let guard = Arc::new(PolicyGuard::new(Arc::clone(&nonces)));
        let btrfs = Arc::new(BtrfsTxManager::new(Arc::new(
            LocalFsTransactionBackend::in_dir(base_dir)?,
        )));
        let firewall = Arc::new(FirewallManager::new(Arc::new(
            InMemoryFirewallBackend::new(),
        ))?);
        let seclab = Arc::new(SecLabController::new(
            Arc::clone(&firewall),
            Arc::clone(&nonces),
            Arc::new(LocalSecLabBackend::in_dir(base_dir)?),
        ));
        let sentinel = Arc::new(Sentinel::new(SecLabMode::Daily, SecLabScope::default()));
        let yield_watcher = Arc::new(YieldWatcher::new(256, 0));
        let pkg = Arc::new(PkgRootManager::new(
            Arc::clone(&nonces),
            Arc::new(MockPkgBackend::new()),
        ));

        Ok(Self {
            nonces,
            guard,
            btrfs,
            firewall,
            seclab,
            sentinel,
            yield_watcher,
            pkg,
        })
    }

    /// Builds the production Arch Linux daemon state wired to real `btrfs`, `nftables`,
    /// `podman`, `pacman`, `sbctl`, and `/dev/input/event*` subsystems.
    pub fn new_linux_production() -> Result<Self> {
        let nonces = Arc::new(NonceManager::new_random());
        let guard = Arc::new(PolicyGuard::new(Arc::clone(&nonces)));
        let btrfs = Arc::new(BtrfsTxManager::new(Arc::new(LinuxBtrfsBackend::default())));
        let firewall = Arc::new(FirewallManager::new(Arc::new(LinuxNftablesBackend))?);

        let scope = load_seclab_scope(Path::new(DEFAULT_SECLAB_SCOPE_PATH))
            .unwrap_or_else(|_| SecLabScope::default());
        let _ = firewall.apply_profile(SecLabMode::Daily, Some(scope.clone()));

        let seclab = Arc::new(SecLabController::new(
            Arc::clone(&firewall),
            Arc::clone(&nonces),
            Arc::new(LinuxSecLabBackend::default()),
        ));
        let sentinel = Arc::new(Sentinel::new(SecLabMode::Daily, scope));
        let yield_watcher = Arc::new(YieldWatcher::new(256, 10));
        let pkg = Arc::new(PkgRootManager::new(
            Arc::clone(&nonces),
            Arc::new(LinuxPacmanBackend),
        ));

        Ok(Self {
            nonces,
            guard,
            btrfs,
            firewall,
            seclab,
            sentinel,
            yield_watcher,
            pkg,
        })
    }

    /// Dispatches a single synchronous/request-response [`PrivilegedRequest`] into a
    /// [`PrivilegedResponse`]. Streaming [`PrivilegedRequest::SubscribeHumanYield`] is handled
    /// directly by [`PrivilegedServer`].
    #[must_use]
    pub fn dispatch(&self, req: PrivilegedRequest) -> PrivilegedResponse {
        match req {
            PrivilegedRequest::Ping => PrivilegedResponse::Pong {
                timestamp_ms: current_unix_ms(),
            },

            PrivilegedRequest::ValidateAndAuthorize {
                request,
                signed_nonce,
            } => match self.guard.authorize(&request, signed_nonce.as_ref()) {
                GuardDecision::Authorized {
                    ring_level,
                    requires_snapshot,
                } => PrivilegedResponse::Authorized {
                    ring_level,
                    requires_snapshot,
                },
                GuardDecision::Denied { status, reason, .. } => {
                    if status == ToolStatus::DeniedTaint {
                        self.record_policy_alert("guard.taint", &reason, "denied_taint");
                    }
                    PrivilegedResponse::Denied { status, reason }
                }
            },

            PrivilegedRequest::IssuePhysicalNonce {
                request_id,
                session_id,
            } => PrivilegedResponse::NonceIssued(self.nonces.issue(request_id, session_id)),

            PrivilegedRequest::VerifyPhysicalNonce { nonce } => {
                match self.nonces.verify_peek(&nonce, None) {
                    Ok(()) => PrivilegedResponse::NonceVerified {
                        valid: true,
                        reason: None,
                    },
                    Err(err) => PrivilegedResponse::NonceVerified {
                        valid: false,
                        reason: Some(err.to_string()),
                    },
                }
            }

            PrivilegedRequest::TaintCheck {
                taint,
                target_paths,
                egress_domains,
            } => match self
                .guard
                .taint_policy()
                .check_targets(&taint, &target_paths, &egress_domains)
            {
                TaintDecision::Allowed => PrivilegedResponse::Authorized {
                    ring_level: RingLevel::Ring1ReadOnly,
                    requires_snapshot: false,
                },
                TaintDecision::Denied { reason, .. } => {
                    self.record_policy_alert("taint.policy", &reason, "denied_taint");
                    PrivilegedResponse::Denied {
                        status: ToolStatus::DeniedTaint,
                        reason,
                    }
                }
            },

            PrivilegedRequest::SnapshotCreateRo {
                session_id,
                subvolume_source,
            } => match self.btrfs.create_ro_snapshot(session_id, &subvolume_source) {
                Ok(manifest) => PrivilegedResponse::SnapshotCreated(manifest),
                Err(err) => PrivilegedResponse::Error {
                    message: err.to_string(),
                },
            },

            PrivilegedRequest::SnapshotRecordPaths {
                snapshot_id,
                created_paths,
                modified_paths,
            } => match self
                .btrfs
                .record_paths(&snapshot_id, &created_paths, &modified_paths)
            {
                Ok(manifest) => PrivilegedResponse::SnapshotUpdated(manifest),
                Err(err) => PrivilegedResponse::Error {
                    message: err.to_string(),
                },
            },

            PrivilegedRequest::UndoSession { session_id } => {
                match self.btrfs.undo_session(&session_id) {
                    Ok(report) => PrivilegedResponse::SessionReverted {
                        session_id: report.session_id,
                        restored_files: report.restored_files,
                        deleted_files: report.deleted_files,
                        elapsed_ms: report.elapsed_ms,
                    },
                    Err(err) => PrivilegedResponse::Error {
                        message: err.to_string(),
                    },
                }
            }

            PrivilegedRequest::ListSnapshots { limit } => {
                PrivilegedResponse::SnapshotList(self.btrfs.list_snapshots(limit))
            }

            PrivilegedRequest::SecLabSwitchMode {
                mode,
                scope,
                physical_nonce,
            } => match self
                .seclab
                .switch_mode(mode, scope, physical_nonce.as_ref())
            {
                Ok(status) => {
                    self.sentinel
                        .update_seclab_context(status.mode, &status.scope);
                    PrivilegedResponse::SecLabState {
                        mode: status.mode,
                        scope: status.scope,
                        active_nft_rules: status.active_nft_rules,
                    }
                }
                Err(SecLabError::Ring3NonceRequired) => PrivilegedResponse::Denied {
                    status: ToolStatus::DeniedRing3NonceRequired,
                    reason: SecLabError::Ring3NonceRequired.to_string(),
                },
                Err(SecLabError::Ring3NonceInvalid(err)) => PrivilegedResponse::Denied {
                    status: ToolStatus::DeniedRing3NonceInvalid,
                    reason: err.to_string(),
                },
                Err(err) => PrivilegedResponse::Error {
                    message: err.to_string(),
                },
            },

            PrivilegedRequest::SecLabReset { physical_nonce } => {
                match self.seclab.reset(physical_nonce.as_ref()) {
                    Ok(report) => {
                        self.sentinel.update_seclab_context(
                            SecLabMode::Daily,
                            &self.firewall.current_scope(),
                        );
                        PrivilegedResponse::SecLabResetDone {
                            elapsed_ms: report.elapsed_ms,
                        }
                    }
                    Err(SecLabError::Ring3NonceInvalid(err)) => PrivilegedResponse::Denied {
                        status: ToolStatus::DeniedRing3NonceInvalid,
                        reason: err.to_string(),
                    },
                    Err(err) => PrivilegedResponse::Error {
                        message: err.to_string(),
                    },
                }
            }

            PrivilegedRequest::SecLabStatus => {
                let st = self.seclab.status();
                PrivilegedResponse::SecLabState {
                    mode: st.mode,
                    scope: st.scope,
                    active_nft_rules: st.active_nft_rules,
                }
            }

            PrivilegedRequest::PkgInstall {
                packages,
                physical_nonce,
            } => match self.pkg.install(&packages, &physical_nonce) {
                Ok(out) => PrivilegedResponse::PkgResult {
                    success: out.success,
                    output: out.output,
                },
                Err(PkgError::NonceInvalid(err)) => PrivilegedResponse::Denied {
                    status: ToolStatus::DeniedRing3NonceInvalid,
                    reason: err.to_string(),
                },
                Err(PkgError::InvalidPackageName(pkg)) => PrivilegedResponse::Denied {
                    status: ToolStatus::Error,
                    reason: format!("Invalid package name '{pkg}' rejected by sanitizer"),
                },
                Err(err) => PrivilegedResponse::Error {
                    message: err.to_string(),
                },
            },

            PrivilegedRequest::PkgRemove {
                packages,
                physical_nonce,
            } => match self.pkg.remove(&packages, &physical_nonce) {
                Ok(out) => PrivilegedResponse::PkgResult {
                    success: out.success,
                    output: out.output,
                },
                Err(PkgError::NonceInvalid(err)) => PrivilegedResponse::Denied {
                    status: ToolStatus::DeniedRing3NonceInvalid,
                    reason: err.to_string(),
                },
                Err(PkgError::InvalidPackageName(pkg)) => PrivilegedResponse::Denied {
                    status: ToolStatus::Error,
                    reason: format!("Invalid package name '{pkg}' rejected by sanitizer"),
                },
                Err(err) => PrivilegedResponse::Error {
                    message: err.to_string(),
                },
            },

            PrivilegedRequest::GetSentinelEvents { limit } => {
                PrivilegedResponse::SentinelEvents(self.sentinel.recent_events(limit))
            }

            PrivilegedRequest::SubscribeHumanYield => PrivilegedResponse::Error {
                message: "SubscribeHumanYield must be handled over a streaming IPC connection"
                    .to_string(),
            },
        }
    }

    fn record_policy_alert(&self, source: &str, description: &str, action_taken: &str) {
        self.sentinel.record_event(SecurityEvent {
            id: format!("sec_{}", Uuid::new_v4().simple()),
            severity: SecuritySeverity::High,
            source: source.to_string(),
            description: description.to_string(),
            action_taken: action_taken.to_string(),
            created_at: Utc::now().to_rfc3339(),
        });
    }
}

/// Async IPC server listening on `/run/lirai-sys/priv.sock` (or test endpoint).
pub struct PrivilegedServer {
    listener: IpcListener,
    socket_path: PathBuf,
    state: Arc<PrivilegedState>,
}

impl PrivilegedServer {
    /// Binds the privileged IPC listener at `socket_path`.
    pub async fn bind(
        socket_path: impl AsRef<Path>,
        state: Arc<PrivilegedState>,
    ) -> Result<Self, IpcError> {
        let path_buf = socket_path.as_ref().to_path_buf();
        let listener = IpcListener::bind(&path_buf).await?;

        // On Unix, restrict socket permissions to `0660` (owner root + group `lirai`).
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&path_buf, std::fs::Permissions::from_mode(0o660));
        }

        Ok(Self {
            listener,
            socket_path: path_buf,
            state,
        })
    }

    #[must_use]
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    #[must_use]
    pub fn state(&self) -> &Arc<PrivilegedState> {
        &self.state
    }

    /// Runs the accept loop until `shutdown` transitions to `true`.
    pub async fn serve(self, mut shutdown: watch::Receiver<bool>) -> Result<(), IpcError> {
        loop {
            tokio::select! {
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() {
                        break;
                    }
                }
                accepted = self.listener.accept() => {
                    match accepted {
                        Ok(stream) => {
                            let state = Arc::clone(&self.state);
                            let conn_shutdown = shutdown.clone();
                            tokio::spawn(async move {
                                if let Err(err) = handle_connection(stream, state, conn_shutdown).await {
                                    tracing::debug!(error = %err, "privileged IPC connection ended");
                                }
                            });
                        }
                        Err(err) => {
                            tracing::warn!(error = %err, "failed to accept privileged IPC connection");
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

async fn handle_connection(
    mut stream: IpcStream,
    state: Arc<PrivilegedState>,
    mut shutdown: watch::Receiver<bool>,
) -> Result<(), IpcError> {
    loop {
        let maybe_req = tokio::select! {
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    return Ok(());
                }
                continue;
            }
            res = stream.recv_opt::<PrivilegedRequest>() => res?,
        };

        let Some(req) = maybe_req else {
            return Ok(());
        };

        if matches!(req, PrivilegedRequest::SubscribeHumanYield) {
            let mut rx = state.yield_watcher.subscribe();
            loop {
                tokio::select! {
                    changed = shutdown.changed() => {
                        if changed.is_err() || *shutdown.borrow() {
                            return Ok(());
                        }
                    }
                    signal = rx.recv() => {
                        match signal {
                            Ok(sig) => {
                                stream.send(&PrivilegedResponse::HumanYield(sig)).await?;
                            }
                            Err(RecvError::Lagged(_)) => continue,
                            Err(RecvError::Closed) => return Ok(()),
                        }
                    }
                }
            }
        }

        let response = state.dispatch(req);
        stream.send(&response).await?;
    }
}
