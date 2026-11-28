//! 2-Level Lirai SecLab Controller & `< 1s` `@seclab` Subvolume Reset
//! (`LiraiOS-Plan.md` Section 0 #7, 4.1, 4.5, Step 2, Section 8).
//!
//! Isolation Levels:
//! - `SecLabMode::Daily`: Daily Shield only, SecLab containers stopped.
//! - `SecLabMode::SecLabStandard`: Rootless Podman container (BurpSuite, Ghidra, CTF, VPN)
//!   confined by kernel `nftables` `lirai_seclab_scope`.
//! - `SecLabMode::SecLabNetAudit`: Rootful mount-isolated Podman container (`--network=host`,
//!   `CAP_NET_RAW`/`CAP_NET_ADMIN` for Wireshark/Aircrack-ng/nmap `-sS`), STRICTLY requiring
//!   a valid Ring 3 cryptographic `physical_nonce` + kernel `nftables` Scope Guard.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use lirai_proto::{PhysicalNonce, SecLabMode, SecLabScope, DEFAULT_SECLAB_SUBVOL_MOUNT};
use thiserror::Error;

use crate::firewall::{FirewallError, FirewallManager};
use crate::guard::{NonceError, NonceManager};

/// Errors produced by [`SecLabController`].
#[derive(Debug, Error)]
pub enum SecLabError {
    #[error("SecLabNetAudit mode requires a Ring 3 physical confirmation nonce")]
    Ring3NonceRequired,

    #[error("SecLab Ring 3 nonce verification failed: {0}")]
    Ring3NonceInvalid(#[from] NonceError),

    #[error("Firewall scope enforcement failed: {0}")]
    Firewall(#[from] FirewallError),

    #[error("SecLab container/subvolume command '{cmd}' failed: {stderr}")]
    RuntimeFailed { cmd: String, stderr: String },

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Snapshot of active SecLab mode, scope, isolation profile, and `nftables` rule count.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecLabStatusSnapshot {
    pub mode: SecLabMode,
    pub scope: SecLabScope,
    pub active_nft_rules: usize,
    pub container_running: bool,
    pub rootless: bool,
}

/// Summary returned after resetting `@seclab` to its clean baseline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecLabResetReport {
    pub elapsed_ms: u64,
    pub subvolume_mount: String,
}

/// Pluggable container & `@seclab` BTRFS subvolume backend.
pub trait SecLabRuntimeBackend: Send + Sync {
    /// Launches the rootless Podman `SecLabStandard` container inside `scope.cgroup_id`.
    fn start_standard_rootless(&self, scope: &SecLabScope) -> Result<(), SecLabError>;

    /// Launches the rootful mount-isolated `SecLabNetAudit` container (`--network=host`).
    fn start_netaudit_rootful(&self, scope: &SecLabScope) -> Result<(), SecLabError>;

    /// Stops any active SecLab container cleanly.
    fn stop_containers(&self) -> Result<(), SecLabError>;

    /// Resets the `@seclab` BTRFS subvolume (or sandboxed active dir) from clean baseline in `< 1s`.
    fn reset_seclab_subvolume(&self) -> Result<SecLabResetReport, SecLabError>;

    /// Returns whether a SecLab container is currently running.
    fn is_container_running(&self) -> bool;
}

/// Authentic Linux Podman + BTRFS `@seclab` subvolume backend.
#[derive(Debug, Clone)]
pub struct LinuxSecLabBackend {
    pub seclab_mount: PathBuf,
    pub image: String,
    running: Arc<Mutex<bool>>,
}

impl Default for LinuxSecLabBackend {
    fn default() -> Self {
        Self {
            seclab_mount: PathBuf::from(DEFAULT_SECLAB_SUBVOL_MOUNT),
            image: "localhost/lirai-seclab-blackarch:latest".to_string(),
            running: Arc::new(Mutex::new(false)),
        }
    }
}

impl LinuxSecLabBackend {
    #[cfg(target_os = "linux")]
    fn exec_cmd(program: &str, args: &[&str]) -> Result<(), SecLabError> {
        let output = std::process::Command::new(program).args(args).output()?;
        if !output.status.success() {
            return Err(SecLabError::RuntimeFailed {
                cmd: format!("{program} {}", args.join(" ")),
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            });
        }
        Ok(())
    }
}

impl SecLabRuntimeBackend for LinuxSecLabBackend {
    fn start_standard_rootless(&self, scope: &SecLabScope) -> Result<(), SecLabError> {
        #[cfg(target_os = "linux")]
        {
            let active_dir = self.seclab_mount.join("active");
            let volume_arg = format!("{}:/workspace:rw,Z", active_dir.display());
            let cgroup_arg = format!("lirai-seclab-{}.slice", scope.cgroup_id);
            Self::exec_cmd(
                "podman",
                &[
                    "run",
                    "--rm",
                    "-d",
                    "--name",
                    "lirai-seclab-standard",
                    "--security-opt",
                    "no-new-privileges",
                    "--cgroup-parent",
                    &cgroup_arg,
                    "-v",
                    &volume_arg,
                    &self.image,
                    "sleep",
                    "infinity",
                ],
            )?;
            *self.running.lock().expect("running mutex") = true;
            Ok(())
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = scope;
            Err(SecLabError::RuntimeFailed {
                cmd: "podman run (rootless)".into(),
                stderr: "LinuxSecLabBackend requires Linux + Podman".into(),
            })
        }
    }

    fn start_netaudit_rootful(&self, scope: &SecLabScope) -> Result<(), SecLabError> {
        #[cfg(target_os = "linux")]
        {
            let active_dir = self.seclab_mount.join("active");
            let volume_arg = format!("{}:/workspace:rw,Z", active_dir.display());
            let cgroup_arg = format!("lirai-seclab-{}.slice", scope.cgroup_id);
            Self::exec_cmd(
                "podman",
                &[
                    "run",
                    "--rm",
                    "-d",
                    "--name",
                    "lirai-seclab-netaudit",
                    "--network=host",
                    "--cap-drop=ALL",
                    "--cap-add=NET_RAW",
                    "--cap-add=NET_ADMIN",
                    "--cgroup-parent",
                    &cgroup_arg,
                    "-v",
                    &volume_arg,
                    &self.image,
                    "sleep",
                    "infinity",
                ],
            )?;
            *self.running.lock().expect("running mutex") = true;
            Ok(())
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = scope;
            Err(SecLabError::RuntimeFailed {
                cmd: "podman run --network=host (rootful)".into(),
                stderr: "LinuxSecLabBackend requires Linux + Podman".into(),
            })
        }
    }

    fn stop_containers(&self) -> Result<(), SecLabError> {
        #[cfg(target_os = "linux")]
        {
            for name in ["lirai-seclab-standard", "lirai-seclab-netaudit"] {
                let _ = std::process::Command::new("podman")
                    .args(["rm", "-f", name])
                    .output();
            }
        }
        *self.running.lock().expect("running mutex") = false;
        Ok(())
    }

    fn reset_seclab_subvolume(&self) -> Result<SecLabResetReport, SecLabError> {
        let started = Instant::now();
        self.stop_containers()?;

        #[cfg(target_os = "linux")]
        {
            let baseline = self.seclab_mount.join("baseline");
            let active = self.seclab_mount.join("active");
            if active.exists() {
                Self::exec_cmd(
                    "btrfs",
                    &["subvolume", "delete", &active.to_string_lossy()],
                )?;
            }
            Self::exec_cmd(
                "btrfs",
                &[
                    "subvolume",
                    "snapshot",
                    &baseline.to_string_lossy(),
                    &active.to_string_lossy(),
                ],
            )?;
            let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            Ok(SecLabResetReport {
                elapsed_ms,
                subvolume_mount: self.seclab_mount.to_string_lossy().into_owned(),
            })
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = started;
            Err(SecLabError::RuntimeFailed {
                cmd: "btrfs subvolume snapshot @seclab".into(),
                stderr: "LinuxSecLabBackend requires Linux + BTRFS".into(),
            })
        }
    }

    fn is_container_running(&self) -> bool {
        *self.running.lock().expect("running mutex")
    }
}

/// Cross-platform local SecLab backend simulating Podman containers and `@seclab` baseline resets
/// on real directories for native Windows & Linux testing.
#[derive(Debug)]
pub struct LocalSecLabBackend {
    pub baseline_dir: PathBuf,
    pub active_dir: PathBuf,
    state: Mutex<LocalContainerState>,
}

#[derive(Debug, Default, Clone)]
struct LocalContainerState {
    running: bool,
    rootless: bool,
    last_mode: Option<SecLabMode>,
}

impl LocalSecLabBackend {
    /// Creates a clean `@seclab` baseline and active working directory under `base_dir`.
    pub fn in_dir(base_dir: &Path) -> Result<Self, SecLabError> {
        let baseline_dir = base_dir.join("seclab_baseline");
        let active_dir = base_dir.join("seclab_active");
        fs::create_dir_all(&baseline_dir)?;
        fs::create_dir_all(&active_dir)?;
        fs::write(
            baseline_dir.join("README_SECLAB.txt"),
            "Lirai OS SecLab Clean Baseline Subvolume (@seclab)\n",
        )?;
        copy_dir_recursive(&baseline_dir, &active_dir)?;

        Ok(Self {
            baseline_dir,
            active_dir,
            state: Mutex::new(LocalContainerState::default()),
        })
    }

    #[must_use]
    pub fn last_started_mode(&self) -> Option<SecLabMode> {
        self.state.lock().expect("local seclab state").last_mode
    }
}

impl SecLabRuntimeBackend for LocalSecLabBackend {
    fn start_standard_rootless(&self, _scope: &SecLabScope) -> Result<(), SecLabError> {
        let mut st = self.state.lock().expect("local seclab state");
        st.running = true;
        st.rootless = true;
        st.last_mode = Some(SecLabMode::SecLabStandard);
        Ok(())
    }

    fn start_netaudit_rootful(&self, _scope: &SecLabScope) -> Result<(), SecLabError> {
        let mut st = self.state.lock().expect("local seclab state");
        st.running = true;
        st.rootless = false;
        st.last_mode = Some(SecLabMode::SecLabNetAudit);
        Ok(())
    }

    fn stop_containers(&self) -> Result<(), SecLabError> {
        let mut st = self.state.lock().expect("local seclab state");
        st.running = false;
        st.rootless = true;
        Ok(())
    }

    fn reset_seclab_subvolume(&self) -> Result<SecLabResetReport, SecLabError> {
        let started = Instant::now();
        self.stop_containers()?;
        if self.active_dir.exists() {
            fs::remove_dir_all(&self.active_dir)?;
        }
        copy_dir_recursive(&self.baseline_dir, &self.active_dir)?;
        let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        Ok(SecLabResetReport {
            elapsed_ms,
            subvolume_mount: self.active_dir.to_string_lossy().into_owned(),
        })
    }

    fn is_container_running(&self) -> bool {
        self.state.lock().expect("local seclab state").running
    }
}

/// Coordinates 2-Level SecLab isolation, kernel `nftables` Scope Guard, Ring 3 nonce checks,
/// and instant `< 1s` `@seclab` resets.
pub struct SecLabController {
    firewall: Arc<FirewallManager>,
    nonces: Arc<NonceManager>,
    runtime: Arc<dyn SecLabRuntimeBackend>,
}

impl std::fmt::Debug for SecLabController {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecLabController")
            .field("mode", &self.firewall.current_mode())
            .field("running", &self.runtime.is_container_running())
            .finish_non_exhaustive()
    }
}

impl SecLabController {
    #[must_use]
    pub fn new(
        firewall: Arc<FirewallManager>,
        nonces: Arc<NonceManager>,
        runtime: Arc<dyn SecLabRuntimeBackend>,
    ) -> Self {
        Self {
            firewall,
            nonces,
            runtime,
        }
    }

    /// Switches between `Daily`, `SecLabStandard` (rootless), and `SecLabNetAudit` (rootful,
    /// Ring 3 physical nonce mandatory).
    pub fn switch_mode(
        &self,
        mode: SecLabMode,
        scope: Option<SecLabScope>,
        physical_nonce: Option<&PhysicalNonce>,
    ) -> Result<SecLabStatusSnapshot, SecLabError> {
        // 1. Enforce mandatory Ring 3 cryptographic nonce for SecLabNetAudit (Audit Fix #7).
        if mode.requires_ring3_confirmation() {
            let nonce = physical_nonce.ok_or(SecLabError::Ring3NonceRequired)?;
            self.nonces.verify_and_consume(nonce, None)?;
        }

        // 2. Always stop any previous container before changing firewall & isolation level.
        self.runtime.stop_containers()?;

        // 3. Apply kernel nftables ruleset BEFORE starting any SecLab container!
        let active_nft_rules = self.firewall.apply_profile(mode, scope)?;
        let active_scope = self.firewall.current_scope();

        // 4. Launch container at appropriate privilege level.
        match mode {
            SecLabMode::Daily => {}
            SecLabMode::SecLabStandard => {
                self.runtime.start_standard_rootless(&active_scope)?;
            }
            SecLabMode::SecLabNetAudit => {
                self.runtime.start_netaudit_rootful(&active_scope)?;
            }
        }

        Ok(SecLabStatusSnapshot {
            mode,
            scope: active_scope,
            active_nft_rules,
            container_running: self.runtime.is_container_running(),
            rootless: mode != SecLabMode::SecLabNetAudit,
        })
    }

    /// Resets `@seclab` back to its pristine baseline in `< 1 s`.
    pub fn reset(
        &self,
        physical_nonce: Option<&PhysicalNonce>,
    ) -> Result<SecLabResetReport, SecLabError> {
        if let Some(nonce) = physical_nonce {
            self.nonces.verify_and_consume(nonce, None)?;
        }
        let report = self.runtime.reset_seclab_subvolume()?;
        // Return firewall cleanly to Daily Shield after wiping the ephemeral lab.
        let _ = self.firewall.apply_profile(SecLabMode::Daily, None);
        Ok(report)
    }

    /// Returns current SecLab mode, authorized CIDR scope, and active `nftables` rule count.
    #[must_use]
    pub fn status(&self) -> SecLabStatusSnapshot {
        let mode = self.firewall.current_mode();
        SecLabStatusSnapshot {
            mode,
            scope: self.firewall.current_scope(),
            active_nft_rules: self.firewall.active_rule_count(),
            container_running: self.runtime.is_container_running(),
            rootless: mode != SecLabMode::SecLabNetAudit,
        }
    }
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<(), std::io::Error> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir_recursive(&src_path, &dst_path)?;
        } else {
            fs::copy(&src_path, &dst_path)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::firewall::InMemoryFirewallBackend;
    use tempfile::TempDir;

    #[test]
    fn blocks_netaudit_without_ring3_nonce_and_resets_seclab_under_1s() {
        let tmp = TempDir::new().expect("tempdir");
        let fw = Arc::new(
            FirewallManager::new(Arc::new(InMemoryFirewallBackend::new())).expect("fw"),
        );
        let nonces = Arc::new(NonceManager::new_random());
        let runtime = Arc::new(LocalSecLabBackend::in_dir(tmp.path()).expect("local seclab"));
        let ctrl = SecLabController::new(fw.clone(), nonces.clone(), runtime.clone());

        // 1. SecLabStandard (rootless) succeeds without Ring 3 nonce.
        let std_status = ctrl
            .switch_mode(SecLabMode::SecLabStandard, None, None)
            .expect("standard seclab should start without ring 3 nonce");
        assert_eq!(std_status.mode, SecLabMode::SecLabStandard);
        assert!(std_status.container_running);
        assert!(std_status.rootless);

        // 2. SecLabNetAudit WITHOUT Ring 3 nonce is strictly BLOCKED!
        let blocked = ctrl.switch_mode(SecLabMode::SecLabNetAudit, None, None);
        assert!(matches!(blocked, Err(SecLabError::Ring3NonceRequired)));

        // 3. SecLabNetAudit WITH valid Ring 3 nonce SUCCEEDS (and consumes nonce).
        let valid_nonce = nonces.issue("req-netaudit", "sess-sec");
        let netaudit_status = ctrl
            .switch_mode(SecLabMode::SecLabNetAudit, None, Some(&valid_nonce))
            .expect("netaudit should succeed with valid Ring 3 nonce");
        assert_eq!(netaudit_status.mode, SecLabMode::SecLabNetAudit);
        assert!(netaudit_status.container_running);
        assert!(!netaudit_status.rootless);

        // 4. Replaying the same Ring 3 nonce is BLOCKED!
        let replayed = ctrl.switch_mode(SecLabMode::SecLabNetAudit, None, Some(&valid_nonce));
        assert!(matches!(
            replayed,
            Err(SecLabError::Ring3NonceInvalid(NonceError::Replayed))
        ));

        // 5. Dirty the @seclab active directory, then reset < 1 second!
        let dirty_file = runtime.active_dir.join("exploit_loot.pcap");
        fs::write(&dirty_file, b"captured-lab-traffic").expect("write dirty file");
        assert!(dirty_file.exists());

        let report = ctrl.reset(None).expect("reset @seclab");
        assert!(
            report.elapsed_ms < 1_000,
            "@seclab reset took {} ms, expected < 1000 ms",
            report.elapsed_ms
        );
        assert!(
            !dirty_file.exists(),
            "dirty artifacts must be wiped on @seclab reset"
        );
        assert!(
            runtime.active_dir.join("README_SECLAB.txt").exists(),
            "clean baseline file must be restored after @seclab reset"
        );
        assert_eq!(ctrl.status().mode, SecLabMode::Daily);
    }
}
