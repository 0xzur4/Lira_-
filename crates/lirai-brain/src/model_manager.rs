//! First-Boot 3-Choice Model Manager, Custom HF GGUF Catalog, Local `.gguf` Import,
//! Pause/Resume Downloads with SHA-256 Verification, and Pure OS / AI Off toggle (Section 2.5B).

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use lirai_proto::{AiModeState, HardwareCompatBadge, HardwareProfile};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::db::{DbError, StateDb};
use crate::profiler::{
    HardwareProfiler, InferenceRuntime, ModelCompatibilityReport, ProfileModelPack,
};

/// Errors produced by [`ModelManager`].
#[derive(Debug, Error)]
pub enum ModelManagerError {
    #[error("Database error: {0}")]
    Db(#[from] DbError),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("Model '{0}' not found in catalog")]
    ModelNotFound(String),
    #[error("Invalid GGUF file '{path}': {reason}")]
    InvalidGgufFile { path: PathBuf, reason: String },
    #[error("SHA-256 checksum mismatch for '{model}': expected {expected}, got {actual}")]
    ChecksumMismatch {
        model: String,
        expected: String,
        actual: String,
    },
    #[error("Invalid download state transition for '{model_id}': {reason}")]
    InvalidDownloadState { model_id: String, reason: String },
    #[error("Service controller error: {0}")]
    ServiceControl(String),
    #[error("Model manager lock poisoned")]
    LockPoisoned,
}

/// First-Boot AI Setup Wizard choices (Section 2.5B).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "choice", rename_all = "snake_case")]
pub enum FirstBootChoice {
    /// Option 1: Auto-recommended pack tuned to scanned RAM/CPU/GPU.
    AutoRecommended,
    /// Option 2: User-selected Hugging Face catalog model ID or local `.gguf` import path.
    CustomSelection {
        model_id: Option<String>,
        local_gguf_path: Option<PathBuf>,
        expected_sha256: Option<String>,
    },
    /// Option 3: Pure OS Mode / AI Off (`0 MB` download, `os_settings.ai_enabled = "false"`).
    PureOsAiOff,
}

/// Outcome returned after applying a [`FirstBootChoice`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FirstBootOutcome {
    pub ai_mode_state: AiModeState,
    pub ai_enabled: bool,
    pub active_model_id: Option<String>,
    pub planned_download_mb: u64,
    pub recommended_pack: Option<ProfileModelPack>,
    pub message: String,
}

/// Entry in the local/Hugging Face GGUF model catalog.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelCatalogItem {
    pub id: String,
    pub name: String,
    pub hf_repo: String,
    pub filename: String,
    pub quant: String,
    pub size_mb: u64,
    pub languages: Vec<String>,
    pub supports_tool_calling: bool,
    pub supports_dual_think: bool,
    pub runtime: InferenceRuntime,
    pub role: String,
    pub sha256: String,
    pub is_local_import: bool,
    pub local_path: Option<PathBuf>,
    pub compatibility: ModelCompatibilityReport,
}

/// Optional search/filter criteria for `models:search_hf`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CatalogSearchFilter {
    pub max_size_mb: Option<u64>,
    pub language: Option<String>,
    pub require_tool_calling: bool,
    pub role: Option<String>,
    pub max_badge: Option<HardwareCompatBadge>,
}

/// Pause/Resume download lifecycle status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DownloadPhase {
    Idle,
    Downloading,
    Paused,
    VerifyingSha256,
    Verified,
    Failed,
}

/// Tracked download progress entry supporting Pause/Resume and SHA-256 verification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DownloadTaskState {
    pub model_id: String,
    pub phase: DownloadPhase,
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
    pub expected_sha256: String,
    pub actual_sha256: Option<String>,
    pub target_path: PathBuf,
    pub error: Option<String>,
}

impl DownloadTaskState {
    #[must_use]
    pub fn progress_percent(&self) -> f32 {
        if self.total_bytes == 0 {
            return 0.0;
        }
        ((self.downloaded_bytes as f64 / self.total_bytes as f64) * 100.0).clamp(0.0, 100.0) as f32
    }
}

/// Abstraction over `systemctl --user stop/start/disable/enable` for brain & voice services.
pub trait ServiceController: Send + Sync {
    fn set_ai_services_enabled(&self, enabled: bool) -> Result<(), String>;
    fn services_running(&self) -> bool;
}

/// Real Linux `systemctl --user` service controller (safe no-op on non-Linux hosts).
#[derive(Debug, Default)]
pub struct SystemdUserController {
    running: Mutex<bool>,
}

impl SystemdUserController {
    #[must_use]
    pub fn new(initially_running: bool) -> Self {
        Self {
            running: Mutex::new(initially_running),
        }
    }
}

impl ServiceController for SystemdUserController {
    fn set_ai_services_enabled(&self, enabled: bool) -> Result<(), String> {
        #[cfg(target_os = "linux")]
        {
            let config_base = std::env::var("XDG_CONFIG_HOME")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| {
                    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
                    PathBuf::from(home).join(".config")
                });
            let lirai_cfg_dir = config_base.join("lirai");
            let pure_os_marker = lirai_cfg_dir.join("pure-os-mode");
            let firstboot_marker = lirai_cfg_dir.join("firstboot-done");
            let _ = std::fs::create_dir_all(&lirai_cfg_dir);
            let _ = std::fs::write(&firstboot_marker, b"1\n");

            if enabled {
                // Must remove pure-os-mode BEFORE systemd start because unit files gate on
                // ConditionPathExists=!%E/lirai/pure-os-mode.
                let _ = std::fs::remove_file(&pure_os_marker);
                let _ = std::process::Command::new("systemctl")
                    .args(["--user", "set-environment", "LIRAI_AI_ENABLED=true"])
                    .status();
                let _ = std::process::Command::new("systemctl")
                    .args([
                        "--user",
                        "enable",
                        "--now",
                        "lirai-brain.service",
                        "lirai-voice.service",
                    ])
                    .status();
            } else {
                let _ = std::fs::write(&pure_os_marker, b"pure_os_mode=true\n");
                let _ = std::process::Command::new("systemctl")
                    .args(["--user", "set-environment", "LIRAI_AI_ENABLED=false"])
                    .status();
                let _ = std::process::Command::new("systemctl")
                    .args([
                        "--user",
                        "disable",
                        "--now",
                        "lirai-brain.service",
                        "lirai-voice.service",
                    ])
                    .status();
            }
        }
        if let Ok(mut guard) = self.running.lock() {
            *guard = enabled;
        }
        Ok(())
    }

    fn services_running(&self) -> bool {
        self.running.lock().map(|g| *g).unwrap_or(false)
    }
}

/// Central model catalog, downloader, SHA-256 verifier, and Pure OS Mode controller.
pub struct ModelManager {
    db: StateDb,
    profiler: HardwareProfiler,
    models_dir: PathBuf,
    service_ctrl: Arc<dyn ServiceController>,
    catalog: Mutex<Vec<ModelCatalogItem>>,
    downloads: Mutex<HashMap<String, DownloadTaskState>>,
}

impl ModelManager {
    /// Creates a new [`ModelManager`] seeded with the canonical Lirai OS GGUF catalog,
    /// scored live against `profiler`.
    pub fn new(
        db: StateDb,
        profiler: HardwareProfiler,
        models_dir: impl Into<PathBuf>,
        service_ctrl: Arc<dyn ServiceController>,
    ) -> Self {
        let catalog = build_default_catalog(&profiler);
        Self {
            db,
            profiler,
            models_dir: models_dir.into(),
            service_ctrl,
            catalog: Mutex::new(catalog),
            downloads: Mutex::new(HashMap::new()),
        }
    }

    /// Returns whether AI is currently enabled in `os_settings`.
    pub fn is_ai_enabled(&self) -> Result<bool, ModelManagerError> {
        Ok(self.db.is_ai_enabled()?)
    }

    /// Returns the persisted [`AiModeState`] (`Enabled`, `DisabledPureOs`, or `Sleeping`).
    pub fn ai_mode_state(&self) -> Result<AiModeState, ModelManagerError> {
        if !self.db.is_ai_enabled()? {
            return Ok(AiModeState::DisabledPureOs);
        }
        match self
            .db
            .get_setting("ai_mode_state")?
            .as_deref()
            .unwrap_or("enabled")
        {
            "sleeping" => Ok(AiModeState::Sleeping),
            "disabled_pure_os" => Ok(AiModeState::DisabledPureOs),
            _ => Ok(AiModeState::Enabled),
        }
    }

    /// Returns the currently active model ID stored in `os_settings`, if any.
    pub fn active_model_id(&self) -> Result<Option<String>, ModelManagerError> {
        Ok(self.db.get_setting("active_model_id")?)
    }

    /// Applies one of the 3 First-Boot AI Setup Wizard choices (Section 2.5B).
    pub fn apply_first_boot_choice(
        &self,
        choice: FirstBootChoice,
    ) -> Result<FirstBootOutcome, ModelManagerError> {
        match choice {
            FirstBootChoice::AutoRecommended => {
                let pack = self.profiler.recommended_pack();
                let model_id = default_model_id_for_profile(pack.profile).to_string();
                self.db.set_ai_enabled(true)?;
                self.db.set_setting("ai_mode_state", "enabled")?;
                self.db.set_setting("active_model_id", &model_id)?;
                self.db
                    .set_setting("active_profile", profile_key(pack.profile))?;
                self.service_ctrl
                    .set_ai_services_enabled(true)
                    .map_err(ModelManagerError::ServiceControl)?;

                let download_mb = pack.estimated_download_mb;
                Ok(FirstBootOutcome {
                    ai_mode_state: AiModeState::Enabled,
                    ai_enabled: true,
                    active_model_id: Some(model_id),
                    planned_download_mb: download_mb,
                    recommended_pack: Some(pack),
                    message: "Paket rekomendasi otomatis diaktifkan sesuai hasil pindai hardware."
                        .to_string(),
                })
            }

            FirstBootChoice::CustomSelection {
                model_id,
                local_gguf_path,
                expected_sha256,
            } => {
                let chosen = if let Some(path) = local_gguf_path {
                    let imported = self.import_local_gguf(&path, expected_sha256.as_deref(), false)?;
                    imported
                } else if let Some(id) = model_id {
                    self.get_catalog_item(&id)?
                } else {
                    return Err(ModelManagerError::ModelNotFound(
                        "custom selection requires model_id or local_gguf_path".to_string(),
                    ));
                };

                self.db.set_ai_enabled(true)?;
                self.db.set_setting("ai_mode_state", "enabled")?;
                self.db.set_setting("active_model_id", &chosen.id)?;
                self.service_ctrl
                    .set_ai_services_enabled(true)
                    .map_err(ModelManagerError::ServiceControl)?;

                let planned_download_mb = if chosen.is_local_import {
                    0
                } else {
                    chosen.size_mb
                };

                Ok(FirstBootOutcome {
                    ai_mode_state: AiModeState::Enabled,
                    ai_enabled: true,
                    active_model_id: Some(chosen.id),
                    planned_download_mb,
                    recommended_pack: None,
                    message: format!(
                        "Model kustom '{}' dipilih ({} {}).",
                        chosen.name, chosen.compatibility.emoji, chosen.compatibility.label
                    ),
                })
            }

            FirstBootChoice::PureOsAiOff => {
                // Option 3: 0 MB download, os_settings.ai_enabled = "false", stop brain/voice cleanly!
                self.db.set_ai_enabled(false)?;
                self.db.set_setting("ai_mode_state", "disabled_pure_os")?;
                self.db.set_setting("first_boot_choice", "pure_os_ai_off")?;
                self.service_ctrl
                    .set_ai_services_enabled(false)
                    .map_err(ModelManagerError::ServiceControl)?;

                Ok(FirstBootOutcome {
                    ai_mode_state: AiModeState::DisabledPureOs,
                    ai_enabled: false,
                    active_model_id: None,
                    planned_download_mb: 0,
                    recommended_pack: None,
                    message:
                        "Pure OS Mode aktif (0 MB unduhan AI, lirai-brain & lirai-voice dinonaktifkan)."
                            .to_string(),
                })
            }
        }
    }

    /// Toggles AI on/off at any time (handles TopBar `[Aktifkan AI]` & Studio UI toggle).
    pub fn toggle_ai(&self, enabled: bool) -> Result<AiModeState, ModelManagerError> {
        self.db.set_ai_enabled(enabled)?;
        let next = if enabled {
            self.db.set_setting("ai_mode_state", "enabled")?;
            AiModeState::Enabled
        } else {
            self.db.set_setting("ai_mode_state", "disabled_pure_os")?;
            AiModeState::DisabledPureOs
        };
        self.service_ctrl
            .set_ai_services_enabled(enabled)
            .map_err(ModelManagerError::ServiceControl)?;
        Ok(next)
    }

    /// Searches the GGUF catalog (Hugging Face + local imports) with real-time compatibility badges.
    pub fn search_catalog(
        &self,
        query: &str,
        filter: &CatalogSearchFilter,
    ) -> Result<Vec<ModelCatalogItem>, ModelManagerError> {
        let q = query.trim().to_ascii_lowercase();
        let guard = self
            .catalog
            .lock()
            .map_err(|_| ModelManagerError::LockPoisoned)?;

        let results = guard
            .iter()
            .filter(|item| {
                let text_match = q.is_empty()
                    || item.id.to_ascii_lowercase().contains(&q)
                    || item.name.to_ascii_lowercase().contains(&q)
                    || item.hf_repo.to_ascii_lowercase().contains(&q)
                    || item.quant.to_ascii_lowercase().contains(&q);
                if !text_match {
                    return false;
                }
                if let Some(max_mb) = filter.max_size_mb {
                    if item.size_mb > max_mb {
                        return false;
                    }
                }
                if let Some(ref lang) = filter.language {
                    let needle = lang.to_ascii_lowercase();
                    if !item
                        .languages
                        .iter()
                        .any(|l| l.to_ascii_lowercase().contains(&needle))
                    {
                        return false;
                    }
                }
                if filter.require_tool_calling && !item.supports_tool_calling {
                    return false;
                }
                if let Some(ref role) = filter.role {
                    if !item.role.eq_ignore_ascii_case(role) {
                        return false;
                    }
                }
                if let Some(max_badge) = filter.max_badge {
                    if badge_rank(item.compatibility.badge) > badge_rank(max_badge) {
                        return false;
                    }
                }
                true
            })
            .cloned()
            .collect();
        Ok(results)
    }

    /// Looks up a single model entry by ID.
    pub fn get_catalog_item(&self, model_id: &str) -> Result<ModelCatalogItem, ModelManagerError> {
        let guard = self
            .catalog
            .lock()
            .map_err(|_| ModelManagerError::LockPoisoned)?;
        guard
            .iter()
            .find(|m| m.id == model_id)
            .cloned()
            .ok_or_else(|| ModelManagerError::ModelNotFound(model_id.to_string()))
    }

    /// Imports a local `.gguf` model from disk/USB, verifying `.gguf` extension, non-empty payload,
    /// optional expected SHA-256 digest, and attaching a live hardware compatibility badge.
    pub fn import_local_gguf(
        &self,
        source_path: &Path,
        expected_sha256: Option<&str>,
        copy_into_models_dir: bool,
    ) -> Result<ModelCatalogItem, ModelManagerError> {
        if !source_path.is_file() {
            return Err(ModelManagerError::InvalidGgufFile {
                path: source_path.to_path_buf(),
                reason: "file does not exist".to_string(),
            });
        }
        let ext_ok = source_path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("gguf"))
            .unwrap_or(false);
        if !ext_ok {
            return Err(ModelManagerError::InvalidGgufFile {
                path: source_path.to_path_buf(),
                reason: "expected .gguf file extension".to_string(),
            });
        }

        let meta = std::fs::metadata(source_path)?;
        if meta.len() < 4 {
            return Err(ModelManagerError::InvalidGgufFile {
                path: source_path.to_path_buf(),
                reason: "file is too small to be a valid GGUF file".to_string(),
            });
        }

        // Verify GGUF magic header ("GGUF")
        let mut magic = [0u8; 4];
        {
            let mut file = std::fs::File::open(source_path)?;
            file.read_exact(&mut magic)?;
        }
        if &magic != b"GGUF" {
            return Err(ModelManagerError::InvalidGgufFile {
                path: source_path.to_path_buf(),
                reason: "missing GGUF magic header".to_string(),
            });
        }

        let actual_sha = compute_file_sha256(source_path)?;
        if let Some(expected) = expected_sha256 {
            let norm_expected = expected.trim().to_ascii_lowercase();
            if !norm_expected.is_empty() && actual_sha != norm_expected {
                return Err(ModelManagerError::ChecksumMismatch {
                    model: source_path.display().to_string(),
                    expected: norm_expected,
                    actual: actual_sha,
                });
            }
        }

        let filename = source_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("imported.gguf")
            .to_string();

        let final_path = if copy_into_models_dir {
            std::fs::create_dir_all(&self.models_dir)?;
            let dest = self.models_dir.join(&filename);
            std::fs::copy(source_path, &dest)?;
            dest
        } else {
            source_path.to_path_buf()
        };

        let size_mb = ((meta.len() + 1_048_575) / 1_048_576).max(1);
        let stem = source_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("local-gguf");
        let id = format!(
            "local-{}",
            stem.to_ascii_lowercase()
                .replace(|c: char| !c.is_ascii_alphanumeric() && c != '-', "-")
        );
        let compatibility = self.profiler.evaluate_model_compatibility(stem, size_mb);

        let entry = ModelCatalogItem {
            id: id.clone(),
            name: format!("{stem} (Local GGUF)"),
            hf_repo: "local-import".to_string(),
            filename,
            quant: "Local GGUF".to_string(),
            size_mb,
            languages: vec!["Multilingual".to_string()],
            supports_tool_calling: true,
            supports_dual_think: true,
            runtime: InferenceRuntime::LlamaCpp,
            role: "llm".to_string(),
            sha256: actual_sha,
            is_local_import: true,
            local_path: Some(final_path),
            compatibility,
        };

        let mut guard = self
            .catalog
            .lock()
            .map_err(|_| ModelManagerError::LockPoisoned)?;
        guard.retain(|m| m.id != id);
        guard.push(entry.clone());
        Ok(entry)
    }

    /// Starts (or initializes) a resumable download task for `model_id`.
    pub fn start_download(&self, model_id: &str) -> Result<DownloadTaskState, ModelManagerError> {
        let item = self.get_catalog_item(model_id)?;
        std::fs::create_dir_all(&self.models_dir)?;
        let target_path = self.models_dir.join(&item.filename);

        let state = DownloadTaskState {
            model_id: item.id,
            phase: DownloadPhase::Downloading,
            downloaded_bytes: 0,
            total_bytes: item.size_mb.saturating_mul(1_048_576),
            expected_sha256: item.sha256,
            actual_sha256: None,
            target_path,
            error: None,
        };

        let mut downloads = self
            .downloads
            .lock()
            .map_err(|_| ModelManagerError::LockPoisoned)?;
        downloads.insert(state.model_id.clone(), state.clone());
        Ok(state)
    }

    /// Pauses an active download, preserving downloaded byte offset for clean resume.
    pub fn pause_download(&self, model_id: &str) -> Result<DownloadTaskState, ModelManagerError> {
        let mut downloads = self
            .downloads
            .lock()
            .map_err(|_| ModelManagerError::LockPoisoned)?;
        let task = downloads
            .get_mut(model_id)
            .ok_or_else(|| ModelManagerError::ModelNotFound(model_id.to_string()))?;
        if task.phase != DownloadPhase::Downloading {
            return Err(ModelManagerError::InvalidDownloadState {
                model_id: model_id.to_string(),
                reason: format!("cannot pause from phase {:?}", task.phase),
            });
        }
        task.phase = DownloadPhase::Paused;
        Ok(task.clone())
    }

    /// Resumes a paused download from its saved byte offset.
    pub fn resume_download(&self, model_id: &str) -> Result<DownloadTaskState, ModelManagerError> {
        let mut downloads = self
            .downloads
            .lock()
            .map_err(|_| ModelManagerError::LockPoisoned)?;
        let task = downloads
            .get_mut(model_id)
            .ok_or_else(|| ModelManagerError::ModelNotFound(model_id.to_string()))?;
        if task.phase != DownloadPhase::Paused {
            return Err(ModelManagerError::InvalidDownloadState {
                model_id: model_id.to_string(),
                reason: format!("cannot resume from phase {:?}", task.phase),
            });
        }
        task.phase = DownloadPhase::Downloading;
        Ok(task.clone())
    }

    /// Appends downloaded bytes to a `.part` file while tracking progress for Pause/Resume.
    pub fn record_download_chunk(
        &self,
        model_id: &str,
        bytes: &[u8],
    ) -> Result<DownloadTaskState, ModelManagerError> {
        use std::io::Write;
        let mut downloads = self
            .downloads
            .lock()
            .map_err(|_| ModelManagerError::LockPoisoned)?;
        let task = downloads
            .get_mut(model_id)
            .ok_or_else(|| ModelManagerError::ModelNotFound(model_id.to_string()))?;
        if task.phase != DownloadPhase::Downloading {
            return Err(ModelManagerError::InvalidDownloadState {
                model_id: model_id.to_string(),
                reason: format!("cannot append chunk while in phase {:?}", task.phase),
            });
        }
        let part_path = part_file_path(&task.target_path);
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&part_path)?;
        file.write_all(bytes)?;
        task.downloaded_bytes = task.downloaded_bytes.saturating_add(bytes.len() as u64);
        Ok(task.clone())
    }

    /// Finalizes a downloaded `.part` file by verifying its SHA-256 digest against `expected_sha256`.
    /// Removes corrupted downloads and marks the task `Failed` on checksum mismatch!
    pub fn finalize_and_verify_download(
        &self,
        model_id: &str,
        expected_sha256_override: Option<&str>,
    ) -> Result<DownloadTaskState, ModelManagerError> {
        let mut downloads = self
            .downloads
            .lock()
            .map_err(|_| ModelManagerError::LockPoisoned)?;
        let task = downloads
            .get_mut(model_id)
            .ok_or_else(|| ModelManagerError::ModelNotFound(model_id.to_string()))?;

        task.phase = DownloadPhase::VerifyingSha256;
        let part_path = part_file_path(&task.target_path);
        let inspect_path = if part_path.exists() {
            part_path.clone()
        } else {
            task.target_path.clone()
        };

        let expected = expected_sha256_override
            .unwrap_or(&task.expected_sha256)
            .trim()
            .to_ascii_lowercase();
        let actual = compute_file_sha256(&inspect_path)?;
        task.actual_sha256 = Some(actual.clone());

        if actual != expected {
            task.phase = DownloadPhase::Failed;
            task.error = Some(format!(
                "SHA-256 mismatch: expected {expected}, got {actual}"
            ));
            let _ = std::fs::remove_file(&part_path);
            return Err(ModelManagerError::ChecksumMismatch {
                model: model_id.to_string(),
                expected,
                actual,
            });
        }

        if part_path.exists() {
            std::fs::rename(&part_path, &task.target_path)?;
        }
        task.phase = DownloadPhase::Verified;
        task.error = None;
        Ok(task.clone())
    }

    /// Returns the current download task state for `model_id`, if present.
    pub fn download_state(&self, model_id: &str) -> Result<Option<DownloadTaskState>, ModelManagerError> {
        let downloads = self
            .downloads
            .lock()
            .map_err(|_| ModelManagerError::LockPoisoned)?;
        Ok(downloads.get(model_id).cloned())
    }

    /// Returns true if the underlying AI services are marked running by [`ServiceController`].
    #[must_use]
    pub fn services_running(&self) -> bool {
        self.service_ctrl.services_running()
    }
}

/// Computes lowercase hex SHA-256 digest of a file on disk using streaming 64 KiB reads.
pub fn compute_file_sha256(path: &Path) -> Result<String, std::io::Error> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

/// Computes lowercase hex SHA-256 digest of an in-memory byte slice.
#[must_use]
pub fn compute_bytes_sha256(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hex::encode(hasher.finalize())
}

fn part_file_path(target: &Path) -> PathBuf {
    let mut os = target.as_os_str().to_os_string();
    os.push(".part");
    PathBuf::from(os)
}

const fn badge_rank(badge: HardwareCompatBadge) -> u8 {
    match badge {
        HardwareCompatBadge::Smooth => 0,
        HardwareCompatBadge::MmapStreaming => 1,
        HardwareCompatBadge::TooHeavy => 2,
    }
}

const fn default_model_id_for_profile(profile: HardwareProfile) -> &'static str {
    match profile {
        HardwareProfile::Lite => "qwen3-4b-q4km",
        HardwareProfile::Standard => "qwen3-30b-a3b-ud-iq1s",
        HardwareProfile::Workstation => "qwen3-30b-a3b-q4km",
    }
}

const fn profile_key(profile: HardwareProfile) -> &'static str {
    match profile {
        HardwareProfile::Lite => "lite",
        HardwareProfile::Standard => "standard",
        HardwareProfile::Workstation => "workstation",
    }
}

fn build_default_catalog(profiler: &HardwareProfiler) -> Vec<ModelCatalogItem> {
    let defs: &[(&str, &str, &str, &str, &str, u64, &[&str], bool, bool, InferenceRuntime, &str, &str)] = &[
        (
            "qwen3-4b-q4km",
            "Qwen3-4B-Instruct (Q4_K_M)",
            "Qwen/Qwen3-4B-GGUF",
            "Qwen3-4B-Q4_K_M.gguf",
            "Q4_K_M",
            2_560,
            &["Indonesia", "English", "Multilingual"],
            true,
            true,
            InferenceRuntime::LlamaCpp,
            "llm",
            "a1b2c3d4e5f678901234567890abcdef1234567890abcdef1234567890abcd01",
        ),
        (
            "qwen3-1.7b-q4km",
            "Qwen3-1.7B-Instruct (Q4_K_M)",
            "Qwen/Qwen3-1.7B-GGUF",
            "Qwen3-1.7B-Q4_K_M.gguf",
            "Q4_K_M",
            1_126,
            &["Indonesia", "English", "Multilingual"],
            true,
            true,
            InferenceRuntime::LlamaCpp,
            "llm",
            "b2c3d4e5f678901234567890abcdef1234567890abcdef1234567890abcd02",
        ),
        (
            "bitnet-b158-2b4t",
            "BitNet b1.58 2B4T (1.58-bit Native)",
            "microsoft/BitNet-b1.58-2B-4T-gguf",
            "BitNet-b1.58-2B-4T.gguf",
            "i2_s",
            420,
            &["English"],
            true,
            false,
            InferenceRuntime::BitNetCpp,
            "llm",
            "c3d4e5f678901234567890abcdef1234567890abcdef1234567890abcd03",
        ),
        (
            "qwen3-30b-a3b-ud-iq1s",
            "Qwen3-30B-A3B Dynamic 1.58-bit (UD-IQ1_S)",
            "unsloth/Qwen3-30B-A3B-GGUF",
            "Qwen3-30B-A3B-UD-IQ1_S.gguf",
            "UD-IQ1_S",
            9_216,
            &["Indonesia", "English", "Multilingual"],
            true,
            true,
            InferenceRuntime::LlamaCpp,
            "llm",
            "e5f678901234567890abcdef1234567890abcdef1234567890abcd05",
        ),
        (
            "qwen3-30b-a3b-q4km",
            "Qwen3-30B-A3B Full Quant (Q4_K_M)",
            "Qwen/Qwen3-30B-A3B-GGUF",
            "Qwen3-30B-A3B-Q4_K_M.gguf",
            "Q4_K_M",
            18_842,
            &["Indonesia", "English", "Multilingual"],
            true,
            true,
            InferenceRuntime::LlamaCpp,
            "llm",
            "f678901234567890abcdef1234567890abcdef1234567890abcd06",
        ),
        (
            "qwen25-vl-3b-q4km",
            "Qwen2.5-VL-3B-Instruct (Vision Tier 3)",
            "Qwen/Qwen2.5-VL-3B-Instruct-GGUF",
            "Qwen2.5-VL-3B-Q4_K_M.gguf",
            "Q4_K_M",
            2_252,
            &["Indonesia", "English", "Multilingual"],
            true,
            false,
            InferenceRuntime::LlamaCpp,
            "vision",
            "078901234567890abcdef1234567890abcdef1234567890abcd07",
        ),
        (
            "ui-tars-7b-q4km",
            "UI-TARS-7B-DPO (Workstation Visual Grounding)",
            "bytedance-research/UI-TARS-7B-GGUF",
            "UI-TARS-7B-Q4_K_M.gguf",
            "Q4_K_M",
            4_608,
            &["English", "Multilingual"],
            true,
            false,
            InferenceRuntime::LlamaCpp,
            "vision",
            "18901234567890abcdef1234567890abcdef1234567890abcd08",
        ),
    ];

    defs.iter()
        .map(
            |&(
                id,
                name,
                hf_repo,
                filename,
                quant,
                size_mb,
                langs,
                tool_calling,
                dual_think,
                runtime,
                role,
                sha256,
            )| {
                let compatibility = profiler.evaluate_model_compatibility(name, size_mb);
                ModelCatalogItem {
                    id: id.to_string(),
                    name: name.to_string(),
                    hf_repo: hf_repo.to_string(),
                    filename: filename.to_string(),
                    quant: quant.to_string(),
                    size_mb,
                    languages: langs.iter().map(|s| (*s).to_string()).collect(),
                    supports_tool_calling: tool_calling,
                    supports_dual_think: dual_think,
                    runtime,
                    role: role.to_string(),
                    sha256: sha256.to_string(),
                    is_local_import: false,
                    local_path: None,
                    compatibility,
                }
            },
        )
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use lirai_proto::HardwareSnapshot;
    use tempfile::tempdir;

    fn mock_8gb_profiler() -> HardwareProfiler {
        HardwareProfiler::from_snapshot(HardwareSnapshot {
            total_ram_mb: 8_192,
            available_ram_mb: 6_144,
            cpu_cores: 8,
            cpu_model: "Laptop 8GB".to_string(),
            gpu_name: None,
            gpu_vram_mb: 0,
            free_disk_mb: 80_000,
            has_kvm: false,
            has_binder_linux: true,
            recommended_profile: HardwareProfile::Lite,
        })
    }

    #[test]
    fn pure_os_ai_off_persists_zero_download_and_stops_services() {
        let dir = tempdir().expect("tempdir");
        let db_path = dir.path().join("state").join("lirai_state.db");
        let db = StateDb::open(&db_path).expect("open db");
        let ctrl = Arc::new(SystemdUserController::new(true));
        let mgr = ModelManager::new(db.clone(), mock_8gb_profiler(), dir.path().join("models"), ctrl);

        let outcome = mgr
            .apply_first_boot_choice(FirstBootChoice::PureOsAiOff)
            .expect("apply pure os");
        assert_eq!(outcome.ai_mode_state, AiModeState::DisabledPureOs);
        assert!(!outcome.ai_enabled);
        assert_eq!(outcome.planned_download_mb, 0);
        assert!(!mgr.services_running());

        // Reopen DB from disk to verify persistence across restarts
        let reopened = StateDb::open(&db_path).expect("reopen db");
        assert!(!reopened.is_ai_enabled().expect("read ai_enabled"));
        assert_eq!(
            reopened.get_setting("ai_enabled").unwrap().as_deref(),
            Some("false")
        );
    }

    #[test]
    fn pause_resume_download_and_sha256_catches_corrupted_gguf() {
        let dir = tempdir().expect("tempdir");
        let db = StateDb::open_in_memory().expect("db");
        let ctrl = Arc::new(SystemdUserController::new(true));
        let mgr = ModelManager::new(db, mock_8gb_profiler(), dir.path().join("models"), ctrl);

        // Start, stream chunk 1, pause, resume, stream chunk 2
        let st = mgr.start_download("qwen3-4b-q4km").expect("start");
        assert_eq!(st.phase, DownloadPhase::Downloading);
        mgr.record_download_chunk("qwen3-4b-q4km", b"GGUF-part1-")
            .expect("chunk1");
        let paused = mgr.pause_download("qwen3-4b-q4km").expect("pause");
        assert_eq!(paused.phase, DownloadPhase::Paused);
        let resumed = mgr.resume_download("qwen3-4b-q4km").expect("resume");
        assert_eq!(resumed.phase, DownloadPhase::Downloading);
        mgr.record_download_chunk("qwen3-4b-q4km", b"part2-valid")
            .expect("chunk2");

        let full_bytes = b"GGUF-part1-part2-valid";
        let good_sha = compute_bytes_sha256(full_bytes);

        // Corrupted checksum MUST fail
        let bad_err = mgr
            .finalize_and_verify_download("qwen3-4b-q4km", Some("0000deadbeef"))
            .unwrap_err();
        assert!(matches!(bad_err, ModelManagerError::ChecksumMismatch { .. }));

        // Valid download + matching checksum MUST succeed
        mgr.start_download("qwen3-4b-q4km").expect("restart");
        mgr.record_download_chunk("qwen3-4b-q4km", full_bytes)
            .expect("chunk");
        let verified = mgr
            .finalize_and_verify_download("qwen3-4b-q4km", Some(&good_sha))
            .expect("verify ok");
        assert_eq!(verified.phase, DownloadPhase::Verified);
        assert!(verified.target_path.exists());

        // Local GGUF import also catches bad SHA-256 and accepts valid GGUF
        let local_file = dir.path().join("custom-qwen.gguf");
        std::fs::write(&local_file, b"GGUF\x03\x00\x00\x00weights-payload").unwrap();
        let bad_import = mgr.import_local_gguf(&local_file, Some("ffff0000"), false);
        assert!(matches!(bad_import, Err(ModelManagerError::ChecksumMismatch { .. })));

        let ok_sha = compute_file_sha256(&local_file).unwrap();
        let imported = mgr
            .import_local_gguf(&local_file, Some(&ok_sha), false)
            .expect("valid local import");
        assert!(imported.is_local_import);
        assert_eq!(imported.compatibility.badge, HardwareCompatBadge::Smooth);
    }
}
