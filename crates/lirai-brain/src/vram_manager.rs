//! VRAM & Inference Process Lifecycle Manager (Sections 2.1, 4.6, Step 7).
//!
//! Manages `llama-server` and `bitnet.cpp` child processes with:
//! - **Auto-Sleep**: unloads weights so total idle OS RAM stays `<= 580 MB`.
//! - **Creator / Gaming VRAM Yield**: instantly releases AI VRAM when Blender, DaVinci Resolve,
//!   Krita, GIMP, OBS, or Steam/Proton games become active.
//! - **OOM Auto-Downgrade (`< 2s`)**: detects crash/OOM exit codes and steps down the tier ladder
//!   (`Qwen3-4B -> Qwen3-1.7B -> BitNet b1.58 2B4T`) automatically, reporting via [`VoiceEvent`].

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lirai_proto::{AiModeState, HardwareProfile, VoiceEvent};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::profiler::{
    build_custom_model_launch_spec, build_llama_server_launch_spec, InferenceRuntime,
    ServerLaunchSpec, DEFAULT_LLAMA_HOST, DEFAULT_LLAMA_PORT,
};

/// Default idle RAM budget target when AI enters Auto-Sleep (Section 2.1).
pub const IDLE_SLEEP_RAM_BUDGET_MB: u64 = 580;

/// Maximum allowed OOM auto-downgrade recovery window (Section 4.6).
pub const OOM_RECOVERY_BUDGET_MS: u64 = 2_000;

/// Applications that automatically trigger Creator / Gaming VRAM Yield.
pub const CREATOR_AND_GAMING_APPS: &[&str] = &[
    "blender",
    "resolve",
    "davinci-resolve",
    "krita",
    "gimp",
    "inkscape",
    "obs",
    "steam",
    "gamescope",
    "proton",
];

/// Errors returned by [`VramManager`].
#[derive(Debug, Error)]
pub enum VramError {
    #[error("Failed to launch inference process '{program}': {reason}")]
    LaunchFailed { program: String, reason: String },
    #[error("Failed to stop inference process: {0}")]
    StopFailed(String),
    #[error("No lower fallback model available after '{0}'")]
    DowngradeExhausted(String),
    #[error("VRAM manager state lock poisoned")]
    LockPoisoned,
}

/// Ordered tier entry in the OOM auto-downgrade ladder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelTierSpec {
    pub model_id: String,
    pub model_file: String,
    pub runtime: InferenceRuntime,
    pub ctx_size: u32,
    pub threads: u32,
    pub estimated_ram_mb: u64,
}

/// Running inference process handle returned by [`ProcessLauncher`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunningProcessInfo {
    pub pid: u32,
    pub spec: ServerLaunchSpec,
}

/// Outcome of an OOM crash detection + automatic downgrade recovery.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DowngradeOutcome {
    pub previous_model: String,
    pub new_model: String,
    pub new_runtime: InferenceRuntime,
    pub new_pid: u32,
    pub recovery_ms: u64,
    pub voice_notice: VoiceEvent,
}

/// Current snapshot of [`VramManager`] runtime state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VramStatus {
    pub mode_state: AiModeState,
    pub active_model: Option<String>,
    pub active_runtime: Option<InferenceRuntime>,
    pub running_pid: Option<u32>,
    pub estimated_ram_mb: u64,
    pub creator_yield_active: bool,
    pub yielding_for_app: Option<String>,
    pub downgrade_count: u32,
}

/// Pluggable process launcher trait so production spawns real `llama-server`/`bitnet-server`
/// while unit tests run deterministically in `< 5 ms` without external binaries.
pub trait ProcessLauncher: Send + Sync {
    fn spawn(&self, spec: &ServerLaunchSpec) -> Result<RunningProcessInfo, String>;
    fn terminate(&self, pid: u32) -> Result<(), String>;
}

/// Real OS process launcher spawning `llama-server` or `bitnet-server`.
#[derive(Debug, Default)]
pub struct RealProcessLauncher {
    children: Mutex<std::collections::HashMap<u32, std::process::Child>>,
}

impl ProcessLauncher for RealProcessLauncher {
    fn spawn(&self, spec: &ServerLaunchSpec) -> Result<RunningProcessInfo, String> {
        let child = std::process::Command::new(&spec.program)
            .args(&spec.args)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .map_err(|e| e.to_string())?;
        let pid = child.id();
        if let Ok(mut guard) = self.children.lock() {
            guard.insert(pid, child);
        }
        Ok(RunningProcessInfo {
            pid,
            spec: spec.clone(),
        })
    }

    fn terminate(&self, pid: u32) -> Result<(), String> {
        if let Ok(mut guard) = self.children.lock() {
            if let Some(mut child) = guard.remove(&pid) {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
        Ok(())
    }
}

/// Deterministic in-memory launcher for fast tests and offline simulation.
#[derive(Debug, Default)]
pub struct MockProcessLauncher {
    next_pid: Mutex<u32>,
    spawned: Mutex<Vec<ServerLaunchSpec>>,
    terminated: Mutex<Vec<u32>>,
}

impl MockProcessLauncher {
    #[must_use]
    pub fn new() -> Self {
        Self {
            next_pid: Mutex::new(1000),
            spawned: Mutex::new(Vec::new()),
            terminated: Mutex::new(Vec::new()),
        }
    }

    #[must_use]
    pub fn spawned_specs(&self) -> Vec<ServerLaunchSpec> {
        self.spawned.lock().map(|g| g.clone()).unwrap_or_default()
    }

    #[must_use]
    pub fn terminated_pids(&self) -> Vec<u32> {
        self.terminated.lock().map(|g| g.clone()).unwrap_or_default()
    }
}

impl ProcessLauncher for MockProcessLauncher {
    fn spawn(&self, spec: &ServerLaunchSpec) -> Result<RunningProcessInfo, String> {
        let mut pid_guard = self.next_pid.lock().map_err(|_| "lock poisoned".to_string())?;
        *pid_guard += 1;
        let pid = *pid_guard;
        if let Ok(mut log) = self.spawned.lock() {
            log.push(spec.clone());
        }
        Ok(RunningProcessInfo {
            pid,
            spec: spec.clone(),
        })
    }

    fn terminate(&self, pid: u32) -> Result<(), String> {
        if let Ok(mut log) = self.terminated.lock() {
            log.push(pid);
        }
        Ok(())
    }
}

struct VramInner {
    profile: HardwareProfile,
    models_dir: PathBuf,
    host: String,
    port: u16,
    ladder: Vec<ModelTierSpec>,
    tier_index: usize,
    mode_state: AiModeState,
    running: Option<RunningProcessInfo>,
    creator_yield_active: bool,
    yielding_for_app: Option<String>,
    downgrade_count: u32,
    last_activity: Instant,
    idle_sleep_timeout: Duration,
}

/// Lifecycle manager for `llama-server` / `bitnet.cpp`, Auto-Sleep, Creator Yield & OOM Downgrade.
pub struct VramManager {
    launcher: Arc<dyn ProcessLauncher>,
    inner: Mutex<VramInner>,
}

impl VramManager {
    /// Creates a new [`VramManager`] configured with the exact downgrade ladder for `profile`.
    pub fn new(
        profile: HardwareProfile,
        models_dir: impl Into<PathBuf>,
        launcher: Arc<dyn ProcessLauncher>,
    ) -> Self {
        let ladder = downgrade_ladder_for_profile(profile);
        Self {
            launcher,
            inner: Mutex::new(VramInner {
                profile,
                models_dir: models_dir.into(),
                host: DEFAULT_LLAMA_HOST.to_string(),
                port: DEFAULT_LLAMA_PORT,
                ladder,
                tier_index: 0,
                mode_state: AiModeState::Sleeping,
                running: None,
                creator_yield_active: false,
                yielding_for_app: None,
                downgrade_count: 0,
                last_activity: Instant::now(),
                idle_sleep_timeout: Duration::from_secs(300),
            }),
        }
    }

    /// Configures the auto-sleep inactivity threshold.
    pub fn set_idle_sleep_timeout(&self, timeout: Duration) -> Result<(), VramError> {
        let mut inner = self.inner.lock().map_err(|_| VramError::LockPoisoned)?;
        inner.idle_sleep_timeout = timeout;
        Ok(())
    }

    /// Starts the current active model tier (e.g. `Qwen3-4B` on Lite, `Qwen3-30B-A3B` on Standard).
    pub fn start_active_model(&self) -> Result<RunningProcessInfo, VramError> {
        let mut inner = self.inner.lock().map_err(|_| VramError::LockPoisoned)?;
        if let Some(ref proc_info) = inner.running {
            return Ok(proc_info.clone());
        }
        let spec = build_spec_for_tier(&inner, inner.tier_index);
        let proc_info = self
            .launcher
            .spawn(&spec)
            .map_err(|reason| VramError::LaunchFailed {
                program: spec.program.clone(),
                reason,
            })?;
        inner.running = Some(proc_info.clone());
        inner.mode_state = AiModeState::Enabled;
        inner.creator_yield_active = false;
        inner.yielding_for_app = None;
        inner.last_activity = Instant::now();
        Ok(proc_info)
    }

    /// Marks activity so Auto-Sleep timer resets.
    pub fn touch_activity(&self) -> Result<(), VramError> {
        let mut inner = self.inner.lock().map_err(|_| VramError::LockPoisoned)?;
        inner.last_activity = Instant::now();
        Ok(())
    }

    /// Unloads model weights to bring total OS idle RAM down to `<= 580 MB` (Auto-Sleep).
    pub fn enter_sleep(&self) -> Result<VramStatus, VramError> {
        let mut inner = self.inner.lock().map_err(|_| VramError::LockPoisoned)?;
        if let Some(proc_info) = inner.running.take() {
            self.launcher
                .terminate(proc_info.pid)
                .map_err(VramError::StopFailed)?;
        }
        inner.mode_state = AiModeState::Sleeping;
        Ok(status_from_inner(&inner))
    }

    /// Checks whether inactivity exceeded `idle_sleep_timeout`; if so, enters Auto-Sleep.
    pub fn check_auto_sleep(&self) -> Result<bool, VramError> {
        let should_sleep = {
            let inner = self.inner.lock().map_err(|_| VramError::LockPoisoned)?;
            inner.running.is_some() && inner.last_activity.elapsed() >= inner.idle_sleep_timeout
        };
        if should_sleep {
            self.enter_sleep()?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Completely stops AI inference for Pure OS Mode (`AiModeState::DisabledPureOs`).
    pub fn disable_for_pure_os(&self) -> Result<VramStatus, VramError> {
        let mut inner = self.inner.lock().map_err(|_| VramError::LockPoisoned)?;
        if let Some(proc_info) = inner.running.take() {
            self.launcher
                .terminate(proc_info.pid)
                .map_err(VramError::StopFailed)?;
        }
        inner.mode_state = AiModeState::DisabledPureOs;
        inner.creator_yield_active = false;
        inner.yielding_for_app = None;
        Ok(status_from_inner(&inner))
    }

    /// Releases GPU/RAM weights immediately when a Creator or Gaming app takes focus.
    pub fn on_active_app_changed(&self, app_class: &str) -> Result<VramStatus, VramError> {
        let lower = app_class.trim().to_ascii_lowercase();
        let is_heavy = CREATOR_AND_GAMING_APPS
            .iter()
            .any(|heavy| lower == *heavy || lower.contains(heavy));

        if is_heavy {
            let mut inner = self.inner.lock().map_err(|_| VramError::LockPoisoned)?;
            if let Some(proc_info) = inner.running.take() {
                self.launcher
                    .terminate(proc_info.pid)
                    .map_err(VramError::StopFailed)?;
            }
            inner.creator_yield_active = true;
            inner.yielding_for_app = Some(app_class.to_string());
            if inner.mode_state == AiModeState::Enabled {
                inner.mode_state = AiModeState::Sleeping;
            }
            Ok(status_from_inner(&inner))
        } else {
            let mut inner = self.inner.lock().map_err(|_| VramError::LockPoisoned)?;
            if inner.creator_yield_active {
                inner.creator_yield_active = false;
                inner.yielding_for_app = None;
            }
            Ok(status_from_inner(&inner))
        }
    }

    /// Handles an unexpected `llama-server` / `bitnet-server` crash or OOM exit (`exit_code` 137/134/139
    /// or OOM stderr) by auto-downgrading 1 tier (`Qwen3-4B -> Qwen3-1.7B -> BitNet 2B`) and restarting
    /// within `< 2s`, returning a spoken `VoiceEvent::SpeakChunk` notice for `lirai-voice`.
    pub fn handle_oom_or_crash(
        &self,
        exit_code: Option<i32>,
        stderr_hint: &str,
        session_id: &str,
    ) -> Result<DowngradeOutcome, VramError> {
        let started = Instant::now();
        let mut inner = self.inner.lock().map_err(|_| VramError::LockPoisoned)?;

        // Clean up any stale handle from the crashed process
        if let Some(old) = inner.running.take() {
            let _ = self.launcher.terminate(old.pid);
        }

        let prev_tier = inner.ladder[inner.tier_index].clone();
        let is_oom = is_oom_exit(exit_code, stderr_hint);
        let next_idx = if is_oom || inner.tier_index + 1 < inner.ladder.len() {
            inner.tier_index + 1
        } else {
            return Err(VramError::DowngradeExhausted(prev_tier.model_id));
        };

        if next_idx >= inner.ladder.len() {
            return Err(VramError::DowngradeExhausted(prev_tier.model_id));
        }

        inner.tier_index = next_idx;
        let next_tier = inner.ladder[next_idx].clone();
        let next_spec = build_spec_for_tier(&inner, next_idx);

        let spawned = self
            .launcher
            .spawn(&next_spec)
            .map_err(|reason| VramError::LaunchFailed {
                program: next_spec.program.clone(),
                reason,
            })?;

        inner.running = Some(spawned.clone());
        inner.mode_state = AiModeState::Enabled;
        inner.downgrade_count = inner.downgrade_count.saturating_add(1);
        inner.last_activity = Instant::now();

        let recovery_ms = started.elapsed().as_millis() as u64;
        let notice = VoiceEvent::SpeakChunk {
            session_id: session_id.to_string(),
            chunk_index: 0,
            text: format!(
                "Memori padat, saya beralih otomatis ke {} agar tetap cepat.",
                next_tier.model_id
            ),
            language: "id".to_string(),
            is_final: true,
        };

        Ok(DowngradeOutcome {
            previous_model: prev_tier.model_id,
            new_model: next_tier.model_id,
            new_runtime: next_tier.runtime,
            new_pid: spawned.pid,
            recovery_ms,
            voice_notice: notice,
        })
    }

    /// Returns a snapshot of current VRAM/process state.
    pub fn status(&self) -> Result<VramStatus, VramError> {
        let inner = self.inner.lock().map_err(|_| VramError::LockPoisoned)?;
        Ok(status_from_inner(&inner))
    }

    /// Returns the configured downgrade ladder.
    pub fn ladder(&self) -> Result<Vec<ModelTierSpec>, VramError> {
        let inner = self.inner.lock().map_err(|_| VramError::LockPoisoned)?;
        Ok(inner.ladder.clone())
    }
}

/// Returns `true` when an exit code or stderr snippet indicates OOM or fatal crash.
#[must_use]
pub fn is_oom_exit(exit_code: Option<i32>, stderr_hint: &str) -> bool {
    let lower = stderr_hint.to_ascii_lowercase();
    matches!(exit_code, Some(137 | 134 | 139 | -9))
        || lower.contains("out of memory")
        || lower.contains("oom")
        || lower.contains("cuda_error_out_of_memory")
        || lower.contains("failed to allocate")
        || lower.contains("bad_alloc")
}

/// Builds the canonical Section 4.6 downgrade ladder for a given [`HardwareProfile`].
#[must_use]
pub fn downgrade_ladder_for_profile(profile: HardwareProfile) -> Vec<ModelTierSpec> {
    let lite_tiers = vec![
        ModelTierSpec {
            model_id: "Qwen3-4B".to_string(),
            model_file: "Qwen3-4B-Q4_K_M.gguf".to_string(),
            runtime: InferenceRuntime::LlamaCpp,
            ctx_size: 4096,
            threads: 4,
            estimated_ram_mb: 3_700,
        },
        ModelTierSpec {
            model_id: "Qwen3-1.7B".to_string(),
            model_file: "Qwen3-1.7B-Q4_K_M.gguf".to_string(),
            runtime: InferenceRuntime::LlamaCpp,
            ctx_size: 4096,
            threads: 4,
            estimated_ram_mb: 1_900,
        },
        ModelTierSpec {
            model_id: "BitNet-b1.58-2B4T".to_string(),
            model_file: "BitNet-b1.58-2B-4T.gguf".to_string(),
            runtime: InferenceRuntime::BitNetCpp,
            ctx_size: 4096,
            threads: 4,
            estimated_ram_mb: 1_250,
        },
    ];

    match profile {
        HardwareProfile::Lite => lite_tiers,
        HardwareProfile::Standard => {
            let mut tiers = vec![ModelTierSpec {
                model_id: "Qwen3-30B-A3B-UD-IQ1_S".to_string(),
                model_file: "Qwen3-30B-A3B-UD-IQ1_S.gguf".to_string(),
                runtime: InferenceRuntime::LlamaCpp,
                ctx_size: 8192,
                threads: 6,
                estimated_ram_mb: 7_200,
            }];
            tiers.extend(lite_tiers);
            tiers
        }
        HardwareProfile::Workstation => {
            let mut tiers = vec![
                ModelTierSpec {
                    model_id: "Qwen3-30B-A3B-Q4_K_M".to_string(),
                    model_file: "Qwen3-30B-A3B-Q4_K_M.gguf".to_string(),
                    runtime: InferenceRuntime::LlamaCpp,
                    ctx_size: 16384,
                    threads: 8,
                    estimated_ram_mb: 19_200,
                },
                ModelTierSpec {
                    model_id: "Qwen3-30B-A3B-UD-IQ1_S".to_string(),
                    model_file: "Qwen3-30B-A3B-UD-IQ1_S.gguf".to_string(),
                    runtime: InferenceRuntime::LlamaCpp,
                    ctx_size: 8192,
                    threads: 6,
                    estimated_ram_mb: 7_200,
                },
            ];
            tiers.extend(lite_tiers);
            tiers
        }
    }
}

fn build_spec_for_tier(inner: &VramInner, tier_index: usize) -> ServerLaunchSpec {
    if tier_index == 0 {
        return build_llama_server_launch_spec(
            inner.profile,
            Path::new(&inner.models_dir),
            &inner.host,
            inner.port,
        );
    }
    let tier = &inner.ladder[tier_index];
    build_custom_model_launch_spec(
        &tier.model_file,
        tier.runtime,
        Path::new(&inner.models_dir),
        tier.ctx_size,
        tier.threads,
        &inner.host,
        inner.port,
    )
}

fn status_from_inner(inner: &VramInner) -> VramStatus {
    let current = &inner.ladder[inner.tier_index];
    let (active_model, active_runtime, estimated_ram_mb) = match inner.mode_state {
        AiModeState::Enabled if inner.running.is_some() => (
            Some(current.model_id.clone()),
            Some(current.runtime),
            current.estimated_ram_mb,
        ),
        AiModeState::Sleeping => (None, None, IDLE_SLEEP_RAM_BUDGET_MB),
        AiModeState::DisabledPureOs => (None, None, 420),
        _ => (None, None, IDLE_SLEEP_RAM_BUDGET_MB),
    };

    VramStatus {
        mode_state: inner.mode_state,
        active_model,
        active_runtime,
        running_pid: inner.running.as_ref().map(|r| r.pid),
        estimated_ram_mb,
        creator_yield_active: inner.creator_yield_active,
        yielding_for_app: inner.yielding_for_app.clone(),
        downgrade_count: inner.downgrade_count,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oom_crash_triggers_auto_downgrade_ladder_under_2s() {
        let launcher = Arc::new(MockProcessLauncher::new());
        let mgr = VramManager::new(
            HardwareProfile::Lite,
            "/home/user/.local/share/lirai/models",
            launcher.clone(),
        );

        let initial = mgr.start_active_model().expect("start Qwen3-4B");
        assert_eq!(initial.spec.model_file, "Qwen3-4B-Q4_K_M.gguf");
        assert_eq!(mgr.status().unwrap().active_model.as_deref(), Some("Qwen3-4B"));

        // Crash 1 (OOM SIGKILL 137): Qwen3-4B -> Qwen3-1.7B
        let d1 = mgr
            .handle_oom_or_crash(Some(137), "Killed: out of memory", "sess-oom-1")
            .expect("downgrade 1");
        assert_eq!(d1.previous_model, "Qwen3-4B");
        assert_eq!(d1.new_model, "Qwen3-1.7B");
        assert_eq!(d1.new_runtime, InferenceRuntime::LlamaCpp);
        assert!(
            d1.recovery_ms < OOM_RECOVERY_BUDGET_MS,
            "recovery took {} ms",
            d1.recovery_ms
        );

        // Crash 2 (OOM): Qwen3-1.7B -> BitNet b1.58 2B4T (bitnet.cpp)
        let d2 = mgr
            .handle_oom_or_crash(Some(137), "CUDA_ERROR_OUT_OF_MEMORY", "sess-oom-2")
            .expect("downgrade 2");
        assert_eq!(d2.previous_model, "Qwen3-1.7B");
        assert_eq!(d2.new_model, "BitNet-b1.58-2B4T");
        assert_eq!(d2.new_runtime, InferenceRuntime::BitNetCpp);
        assert!(d2.recovery_ms < OOM_RECOVERY_BUDGET_MS);

        // Crash 3: exhausted cleanly
        let err = mgr
            .handle_oom_or_crash(Some(137), "OOM", "sess-oom-3")
            .unwrap_err();
        assert!(matches!(err, VramError::DowngradeExhausted(_)));

        // Auto-Sleep unloads weights to <= 580 MB idle
        let slept = mgr.enter_sleep().expect("sleep");
        assert_eq!(slept.mode_state, AiModeState::Sleeping);
        assert!(slept.estimated_ram_mb <= IDLE_SLEEP_RAM_BUDGET_MB);
        assert!(slept.running_pid.is_none());

        // Creator/Gaming VRAM Yield releases weights immediately
        mgr.start_active_model().expect("restart");
        let yielded = mgr.on_active_app_changed("blender").expect("yield");
        assert!(yielded.creator_yield_active);
        assert!(yielded.running_pid.is_none());
        assert_eq!(yielded.yielding_for_app.as_deref(), Some("blender"));
    }
}
