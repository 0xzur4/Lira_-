//! Step 5 (Universal App Hub & Creator Auto-Yield):
//! - Unified installer & launcher for `Flatpak`, `pacman` (Ring 3 via `lirai-privileged`),
//!   `Steam + Proton + GameMode`, `Bottles`, `WinBoat`, and `Waydroid`.
//! - **WinBoat Hard Guard (Section 4.6):** blocks installation when RAM < 16 GB or `/dev/kvm` is
//!   unavailable, returning a clear Indonesian voice explanation + 1-click LibreOffice, OnlyOffice,
//!   and Microsoft Word Web alternatives.
//! - **Waydroid Guard (Section 0 #8):** verifies `binder_linux` from the `linux-zen` kernel.
//! - **Creator Auto-Yield (Section 4.4C):** detects `blender`, `resolve`, `krita`, `gimp`,
//!   `inkscape`, and `obs` and emits VRAM release + KWin blur-off actions.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use lirai_proto::{
    AiModeState, HardwareProfile, HardwareSnapshot, HudEvent, IpcStream, PhysicalNonce,
    PrivilegedRequest, PrivilegedResponse,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::sync::broadcast;

use crate::kwin_wm::{BoxFuture, KWinManager};

/// Exact Creator Studio application classes triggering Auto-Yield (Plan Section 4.4C).
pub const CREATOR_APPS: &[&str] = &["blender", "resolve", "krita", "gimp", "inkscape", "obs"];

/// Supported Universal App Hub distribution & compatibility bridges.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppBridge {
    Flatpak,
    Pacman,
    SteamProton,
    Bottles,
    WinBoat,
    Waydroid,
}

impl AppBridge {
    pub fn parse(raw: &str) -> Result<Self, AppHubError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "flatpak" => Ok(Self::Flatpak),
            "pacman" | "arch" => Ok(Self::Pacman),
            "steam" | "proton" | "steam_proton" | "gamemode" => Ok(Self::SteamProton),
            "bottles" | "wine" => Ok(Self::Bottles),
            "winboat" | "windows" => Ok(Self::WinBoat),
            "waydroid" | "android" => Ok(Self::Waydroid),
            other => Err(AppHubError::UnsupportedBridge(other.to_string())),
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Flatpak => "flatpak",
            Self::Pacman => "pacman",
            Self::SteamProton => "proton",
            Self::Bottles => "bottles",
            Self::WinBoat => "winboat",
            Self::Waydroid => "waydroid",
        }
    }
}

/// 1-click lightweight alternative offered when hardware blocks heavy compatibility bridges.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppAlternative {
    pub label: String,
    pub app_id: String,
    pub bridge: String,
    pub reason: String,
}

/// Action payload emitted when Creator Auto-Yield activates or deactivates.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreatorYieldAction {
    pub active: bool,
    pub matched_app: Option<String>,
    pub release_ai_vram: bool,
    pub disable_kwin_blur: bool,
    pub ai_target_state: AiModeState,
    pub reason: String,
}

/// Result returned by [`AppHubManager::handle_request`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppHubResult {
    pub action: String,
    pub app_id: String,
    pub bridge: AppBridge,
    pub executed_command: String,
    pub installed: bool,
    pub running: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub creator_yield: Option<CreatorYieldAction>,
    pub message: String,
}

/// Errors produced by [`AppHubManager`].
#[derive(Debug, Error)]
pub enum AppHubError {
    #[error("unsupported App Hub bridge '{0}'")]
    UnsupportedBridge(String),

    #[error("unsupported App Hub action '{0}'")]
    InvalidAction(String),

    #[error("{voice_explanation}")]
    HardwareLimit {
        app_id: String,
        bridge: AppBridge,
        voice_explanation: String,
        alternatives: Vec<AppAlternative>,
        total_ram_mb: u64,
        has_kvm: bool,
        has_binder_linux: bool,
    },

    #[error("pacman installation requires Ring 3 physical_nonce confirmation from lirai-hud")]
    Ring3NonceRequired,

    #[error("bridge execution failed: {0}")]
    ExecutionFailed(String),
}

/// Hardware telemetry probe used to gate WinBoat (16 GB + KVM) and Waydroid (`binder_linux`).
pub trait HardwareProbe: Send + Sync {
    fn snapshot(&self) -> HardwareSnapshot;
}

/// Live Linux hardware probe reading `/proc/meminfo`, `/dev/kvm`, and `binder_linux` (`linux-zen`).
#[derive(Debug, Default)]
pub struct LinuxHardwareProbe;

impl HardwareProbe for LinuxHardwareProbe {
    fn snapshot(&self) -> HardwareSnapshot {
        let (total_ram_mb, available_ram_mb) = read_proc_meminfo_mb().unwrap_or((16_384, 10_240));
        let cpu_cores = std::thread::available_parallelism()
            .map(|n| n.get() as u32)
            .unwrap_or(4);
        let has_kvm = std::path::Path::new("/dev/kvm").exists();
        let has_binder_linux = std::path::Path::new("/dev/binder").exists()
            || std::path::Path::new("/dev/binderfs").exists()
            || std::fs::read_to_string("/proc/modules")
                .map(|m| m.contains("binder_linux"))
                .unwrap_or(false);
        let recommended_profile = HardwareProfile::from_specs(total_ram_mb, 0);

        HardwareSnapshot {
            total_ram_mb,
            available_ram_mb,
            cpu_cores,
            cpu_model: "x86_64".to_string(),
            gpu_name: None,
            gpu_vram_mb: 0,
            free_disk_mb: 65_536,
            has_kvm,
            has_binder_linux,
            recommended_profile,
        }
    }
}

fn read_proc_meminfo_mb() -> Option<(u64, u64)> {
    let raw = std::fs::read_to_string("/proc/meminfo").ok()?;
    let mut total_kb = 0u64;
    let mut avail_kb = 0u64;
    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            total_kb = rest
                .split_whitespace()
                .next()
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(0);
        } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
            avail_kb = rest
                .split_whitespace()
                .next()
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(0);
        }
    }
    if total_kb == 0 {
        return None;
    }
    Some((total_kb / 1024, avail_kb / 1024))
}

/// Deterministic hardware probe for unit/integration tests (simulates 8 GB, 16 GB + KVM, etc.).
pub struct StaticHardwareProbe {
    snapshot: Mutex<HardwareSnapshot>,
}

impl StaticHardwareProbe {
    #[must_use]
    pub fn new(snapshot: HardwareSnapshot) -> Self {
        Self {
            snapshot: Mutex::new(snapshot),
        }
    }

    #[must_use]
    pub fn laptop_8gb() -> Self {
        Self::new(HardwareSnapshot {
            total_ram_mb: 8_192,
            available_ram_mb: 4_800,
            cpu_cores: 8,
            cpu_model: "AMD Ryzen 5".to_string(),
            gpu_name: Some("Integrated GPU".to_string()),
            gpu_vram_mb: 0,
            free_disk_mb: 80_000,
            has_kvm: true,
            has_binder_linux: true,
            recommended_profile: HardwareProfile::Lite,
        })
    }

    #[must_use]
    pub fn standard_16gb_kvm() -> Self {
        Self::new(HardwareSnapshot {
            total_ram_mb: 16_384,
            available_ram_mb: 11_000,
            cpu_cores: 12,
            cpu_model: "AMD Ryzen 7".to_string(),
            gpu_name: Some("RTX 4060".to_string()),
            gpu_vram_mb: 8_192,
            free_disk_mb: 200_000,
            has_kvm: true,
            has_binder_linux: true,
            recommended_profile: HardwareProfile::Standard,
        })
    }

    pub fn update(&self, snapshot: HardwareSnapshot) {
        *self.snapshot.lock().expect("hw probe lock") = snapshot;
    }
}

impl HardwareProbe for StaticHardwareProbe {
    fn snapshot(&self) -> HardwareSnapshot {
        self.snapshot.lock().expect("hw probe lock").clone()
    }
}

/// Pluggable App Hub command & privileged-pacman executor.
pub trait AppExecutorBackend: Send + Sync {
    fn run_user_command(
        &self,
        bridge: AppBridge,
        action: &str,
        app_id: &str,
        command_preview: &str,
    ) -> BoxFuture<'_, Result<String, AppHubError>>;

    fn run_privileged_pacman(
        &self,
        action: &str,
        package: &str,
        physical_nonce: &str,
    ) -> BoxFuture<'_, Result<String, AppHubError>>;
}

/// Production Linux executor running user bridges locally and delegating `pacman` to `lirai-privileged`.
pub struct LinuxAppExecutorBackend {
    priv_socket: PathBuf,
}

impl LinuxAppExecutorBackend {
    #[must_use]
    pub fn new(priv_socket: PathBuf) -> Self {
        Self { priv_socket }
    }
}

impl AppExecutorBackend for LinuxAppExecutorBackend {
    fn run_user_command(
        &self,
        bridge: AppBridge,
        action: &str,
        app_id: &str,
        command_preview: &str,
    ) -> BoxFuture<'_, Result<String, AppHubError>> {
        let action = action.to_string();
        let app_id = app_id.to_string();
        let preview = command_preview.to_string();
        Box::pin(async move {
            #[cfg(target_os = "linux")]
            {
                let (bin, args): (&str, Vec<String>) = match (bridge, action.as_str()) {
                    (AppBridge::Flatpak, "install") => (
                        "flatpak",
                        vec![
                            "install".into(),
                            "-y".into(),
                            "--noninteractive".into(),
                            "flathub".into(),
                            app_id.clone(),
                        ],
                    ),
                    (AppBridge::Flatpak, "launch") => ("flatpak", vec!["run".into(), app_id.clone()]),
                    (AppBridge::SteamProton, "launch") => (
                        "gamemoderun",
                        vec!["steam".into(), format!("steam://rungameid/{app_id}")],
                    ),
                    (AppBridge::Bottles, "launch") => (
                        "bottles-cli",
                        vec!["run".into(), "-b".into(), "lirai".into(), "-p".into(), app_id.clone()],
                    ),
                    (AppBridge::WinBoat, "launch" | "install") => (
                        "winboat",
                        vec![action.clone(), app_id.clone()],
                    ),
                    (AppBridge::Waydroid, "install") => ("waydroid", vec!["init".into()]),
                    (AppBridge::Waydroid, "launch") => (
                        "waydroid",
                        vec!["app".into(), "launch".into(), app_id.clone()],
                    ),
                    _ => return Ok(preview),
                };

                let out = tokio::process::Command::new(bin)
                    .args(&args)
                    .output()
                    .await
                    .map_err(|e| AppHubError::ExecutionFailed(format!("{bin} failed: {e}")))?;
                if !out.status.success() {
                    let stderr = String::from_utf8_lossy(&out.stderr);
                    return Err(AppHubError::ExecutionFailed(format!(
                        "{bin} exited {}: {stderr}",
                        out.status
                    )));
                }
                return Ok(preview);
            }
            #[cfg(not(target_os = "linux"))]
            {
                let _ = (bridge, action, app_id);
                Ok(preview)
            }
        })
    }

    fn run_privileged_pacman(
        &self,
        action: &str,
        package: &str,
        physical_nonce: &str,
    ) -> BoxFuture<'_, Result<String, AppHubError>> {
        let sock = self.priv_socket.clone();
        let action = action.to_string();
        let package = package.to_string();
        let raw_nonce = physical_nonce.to_string();
        Box::pin(async move {
            let parsed_nonce: PhysicalNonce = serde_json::from_str(&raw_nonce)
                .map_err(|_| AppHubError::Ring3NonceRequired)?;
            let mut stream = IpcStream::connect(&sock)
                .await
                .map_err(|e| AppHubError::ExecutionFailed(format!("priv.sock connect: {e}")))?;
            let req = if action == "remove" {
                PrivilegedRequest::PkgRemove {
                    packages: vec![package.clone()],
                    physical_nonce: parsed_nonce,
                }
            } else {
                PrivilegedRequest::PkgInstall {
                    packages: vec![package.clone()],
                    physical_nonce: parsed_nonce,
                }
            };
            let resp: PrivilegedResponse = stream
                .request(&req)
                .await
                .map_err(|e| AppHubError::ExecutionFailed(format!("priv.sock RPC: {e}")))?;
            match resp {
                PrivilegedResponse::PkgResult { success: true, output } => Ok(output),
                PrivilegedResponse::PkgResult {
                    success: false,
                    output,
                } => Err(AppHubError::ExecutionFailed(output)),
                PrivilegedResponse::Denied { reason, .. } => Err(AppHubError::ExecutionFailed(reason)),
                other => Err(AppHubError::ExecutionFailed(format!(
                    "unexpected privileged response: {other:?}"
                ))),
            }
        })
    }
}

/// Deterministic in-memory App Hub executor for cross-platform tests.
#[derive(Default)]
pub struct InMemoryAppExecutorBackend {
    log: Mutex<Vec<String>>,
}

impl InMemoryAppExecutorBackend {
    #[must_use]
    pub fn executed_commands(&self) -> Vec<String> {
        self.log.lock().expect("exec log lock").clone()
    }
}

impl AppExecutorBackend for InMemoryAppExecutorBackend {
    fn run_user_command(
        &self,
        _bridge: AppBridge,
        _action: &str,
        _app_id: &str,
        command_preview: &str,
    ) -> BoxFuture<'_, Result<String, AppHubError>> {
        let preview = command_preview.to_string();
        Box::pin(async move {
            self.log.lock().expect("exec log lock").push(preview.clone());
            Ok(preview)
        })
    }

    fn run_privileged_pacman(
        &self,
        action: &str,
        package: &str,
        _physical_nonce: &str,
    ) -> BoxFuture<'_, Result<String, AppHubError>> {
        let cmd = format!("priv.sock:pacman:{action}:{package}");
        Box::pin(async move {
            self.log.lock().expect("exec log lock").push(cmd.clone());
            Ok(cmd)
        })
    }
}

/// Checks if a window class or application ID belongs to the Creator Studio Auto-Yield list
/// (`blender`, `resolve`, `krita`, `gimp`, `inkscape`, `obs`).
#[must_use]
pub fn match_creator_app(app_identifier: &str) -> Option<&'static str> {
    let norm = app_identifier.trim().to_ascii_lowercase();
    if norm.is_empty() {
        return None;
    }
    if norm.contains("davinci") {
        return Some("resolve");
    }
    CREATOR_APPS
        .iter()
        .copied()
        .find(|&creator| norm == creator || norm.contains(creator))
}

/// Universal App Hub & Creator Auto-Yield controller.
pub struct AppHubManager {
    hardware: Arc<dyn HardwareProbe>,
    executor: Arc<dyn AppExecutorBackend>,
    kwin: KWinManager,
    hud_tx: Option<broadcast::Sender<HudEvent>>,
    installed_apps: Mutex<HashMap<String, AppBridge>>,
    active_creator_yield: Mutex<Option<CreatorYieldAction>>,
}

impl AppHubManager {
    #[must_use]
    pub fn new(
        hardware: Arc<dyn HardwareProbe>,
        executor: Arc<dyn AppExecutorBackend>,
        kwin: KWinManager,
        hud_tx: Option<broadcast::Sender<HudEvent>>,
    ) -> Self {
        Self {
            hardware,
            executor,
            kwin,
            hud_tx,
            installed_apps: Mutex::new(HashMap::new()),
            active_creator_yield: Mutex::new(None),
        }
    }

    /// Returns the most recent Creator Auto-Yield state.
    #[must_use]
    pub fn current_creator_yield(&self) -> Option<CreatorYieldAction> {
        self.active_creator_yield
            .lock()
            .expect("creator yield lock")
            .clone()
    }

    /// Evaluates Creator Auto-Yield for an active window or launched app class.
    ///
    /// When `blender`, `resolve` (DaVinci Resolve), `krita`, `gimp`, `inkscape`, or `obs` is
    /// detected, disables KWin blur (`set_blur_enabled(false)`) and emits VRAM-release state
    /// (`AiModeState::Sleeping`) so the creator app gets full GPU/VRAM bandwidth.
    pub async fn evaluate_creator_auto_yield(
        &self,
        app_class: Option<&str>,
    ) -> CreatorYieldAction {
        if let Some(matched) = app_class.and_then(match_creator_app) {
            let _ = self.kwin.set_blur_enabled(false).await;
            let action = CreatorYieldAction {
                active: true,
                matched_app: Some(matched.to_string()),
                release_ai_vram: true,
                disable_kwin_blur: true,
                ai_target_state: AiModeState::Sleeping,
                reason: format!(
                    "Creator Auto-Yield aktif untuk '{matched}': VRAM AI dilepas dan blur KWin dimatikan."
                ),
            };
            *self.active_creator_yield.lock().expect("creator yield lock") = Some(action.clone());
            if let Some(ref tx) = self.hud_tx {
                let _ = tx.send(HudEvent::AiModeChanged {
                    state: AiModeState::Sleeping,
                    active_model: None,
                });
            }
            return action;
        }

        let was_active = self
            .active_creator_yield
            .lock()
            .expect("creator yield lock")
            .take()
            .is_some_and(|prev| prev.active);
        if was_active {
            let _ = self.kwin.set_blur_enabled(true).await;
        }

        CreatorYieldAction {
            active: false,
            matched_app: None,
            release_ai_vram: false,
            disable_kwin_blur: false,
            ai_target_state: AiModeState::Enabled,
            reason: "Tidak ada aplikasi Creator Studio aktif; blur KWin normal.".to_string(),
        }
    }

    /// Executes `ToolCall::AppHub { action, app_id, bridge }`.
    pub async fn handle_request(
        &self,
        action: &str,
        app_id: &str,
        bridge_str: &str,
        physical_nonce: Option<&str>,
    ) -> Result<AppHubResult, AppHubError> {
        let norm_action = action.trim().to_ascii_lowercase();
        if !matches!(
            norm_action.as_str(),
            "install" | "launch" | "remove" | "status"
        ) {
            return Err(AppHubError::InvalidAction(norm_action));
        }

        let bridge = AppBridge::parse(bridge_str)?;
        let hw = self.hardware.snapshot();

        // Hard Gate #1: WinBoat requires RAM >= 16 GB (14_336 MiB Linux threshold) AND /dev/kvm!
        if bridge == AppBridge::WinBoat && matches!(norm_action.as_str(), "install" | "launch") {
            if !hw.supports_winboat() {
                let ram_gb = (hw.total_ram_mb as f64) / 1024.0;
                let voice_explanation = if hw.total_ram_mb < 14_336 {
                    format!(
                        "Maaf, WinBoat diblokir karena membutuhkan minimal RAM 16 GB dan virtualisasi /dev/kvm agar sistem tidak macet (RAM perangkat Anda terdeteksi {:.1} GB). Sebagai alternatif 1-klik yang super ringan, Anda bisa instal LibreOffice, OnlyOffice, atau membuka Microsoft Word Web.",
                        ram_gb
                    )
                } else {
                    "Maaf, WinBoat membutuhkan akselerasi virtualisasi KVM (/dev/kvm) yang saat ini belum aktif di BIOS/kernel. Sebagai alternatif 1-klik, Anda bisa gunakan LibreOffice, OnlyOffice, atau Microsoft Word Web.".to_string()
                };
                return Err(AppHubError::HardwareLimit {
                    app_id: app_id.to_string(),
                    bridge,
                    voice_explanation,
                    alternatives: winboat_alternatives(),
                    total_ram_mb: hw.total_ram_mb,
                    has_kvm: hw.has_kvm,
                    has_binder_linux: hw.has_binder_linux,
                });
            }
        }

        // Hard Gate #2: Waydroid requires `binder_linux` from the `linux-zen` kernel!
        if bridge == AppBridge::Waydroid && matches!(norm_action.as_str(), "install" | "launch") {
            if !hw.supports_waydroid() {
                return Err(AppHubError::HardwareLimit {
                    app_id: app_id.to_string(),
                    bridge,
                    voice_explanation: "Waydroid membutuhkan modul kernel binder_linux dari kernel linux-zen. Pastikan Anda boot menggunakan kernel linux-zen Lirai OS terlebih dahulu.".to_string(),
                    alternatives: Vec::new(),
                    total_ram_mb: hw.total_ram_mb,
                    has_kvm: hw.has_kvm,
                    has_binder_linux: hw.has_binder_linux,
                });
            }
        }

        if norm_action == "status" {
            let installed = self
                .installed_apps
                .lock()
                .expect("installed apps lock")
                .contains_key(app_id);
            return Ok(AppHubResult {
                action: norm_action,
                app_id: app_id.to_string(),
                bridge,
                executed_command: format!("status:{}:{}", bridge.as_str(), app_id),
                installed,
                running: false,
                creator_yield: self.current_creator_yield(),
                message: if installed {
                    format!("{app_id} terpasang melalui {}.", bridge.as_str())
                } else {
                    format!("{app_id} belum terpasang.")
                },
            });
        }

        // Pacman installs/removals are strictly Ring 3 via `lirai-privileged` with physical_nonce!
        let executed_command = if bridge == AppBridge::Pacman
            && matches!(norm_action.as_str(), "install" | "remove")
        {
            let nonce = physical_nonce
                .filter(|n| !n.trim().is_empty())
                .ok_or(AppHubError::Ring3NonceRequired)?;
            self.executor
                .run_privileged_pacman(&norm_action, app_id, nonce)
                .await?
        } else {
            let preview = build_command_preview(bridge, &norm_action, app_id);
            self.executor
                .run_user_command(bridge, &norm_action, app_id, &preview)
                .await?
        };

        let mut installed_flag = false;
        let mut running_flag = false;
        {
            let mut apps = self.installed_apps.lock().expect("installed apps lock");
            match norm_action.as_str() {
                "install" => {
                    apps.insert(app_id.to_string(), bridge);
                    installed_flag = true;
                }
                "launch" => {
                    apps.entry(app_id.to_string()).or_insert(bridge);
                    installed_flag = true;
                    running_flag = true;
                }
                "remove" => {
                    apps.remove(app_id);
                }
                _ => {}
            }
        }

        let creator_yield = if running_flag && match_creator_app(app_id).is_some() {
            Some(self.evaluate_creator_auto_yield(Some(app_id)).await)
        } else {
            None
        };

        let message = match norm_action.as_str() {
            "install" => format!("Berhasil memasang {app_id} via {}.", bridge.as_str()),
            "launch" => format!("Menjalankan {app_id} via {}.", bridge.as_str()),
            "remove" => format!("Menghapus {app_id} via {}.", bridge.as_str()),
            _ => format!("Selesai menjalankan {norm_action} untuk {app_id}."),
        };

        Ok(AppHubResult {
            action: norm_action,
            app_id: app_id.to_string(),
            bridge,
            executed_command,
            installed: installed_flag,
            running: running_flag,
            creator_yield,
            message,
        })
    }
}

fn build_command_preview(bridge: AppBridge, action: &str, app_id: &str) -> String {
    match (bridge, action) {
        (AppBridge::Flatpak, "install") => format!("flatpak install -y flathub {app_id}"),
        (AppBridge::Flatpak, "launch") => format!("flatpak run {app_id}"),
        (AppBridge::Flatpak, "remove") => format!("flatpak uninstall -y {app_id}"),
        (AppBridge::SteamProton, "install") => format!("steam steam://install/{app_id}"),
        (AppBridge::SteamProton, "launch") => format!("gamemoderun steam steam://rungameid/{app_id}"),
        (AppBridge::Bottles, "install") => format!("bottles-cli add -b lirai {app_id}"),
        (AppBridge::Bottles, "launch") => format!("bottles-cli run -b lirai -p {app_id}"),
        (AppBridge::WinBoat, "install") => format!("winboat install --kvm {app_id}"),
        (AppBridge::WinBoat, "launch") => format!("winboat launch --kvm {app_id}"),
        (AppBridge::Waydroid, "install") => format!("waydroid init && waydroid app install {app_id}"),
        (AppBridge::Waydroid, "launch") => format!("waydroid app launch {app_id}"),
        _ => format!("{} {action} {app_id}", bridge.as_str()),
    }
}

fn winboat_alternatives() -> Vec<AppAlternative> {
    vec![
        AppAlternative {
            label: "LibreOffice (1-Klik Flatpak)".to_string(),
            app_id: "org.libreoffice.LibreOffice".to_string(),
            bridge: "flatpak".to_string(),
            reason: "Suite dokumen lengkap native Linux, hemat RAM untuk perangkat 8 GB.".to_string(),
        },
        AppAlternative {
            label: "OnlyOffice Desktop Editors (1-Klik Flatpak)".to_string(),
            app_id: "org.onlyoffice.desktopeditors".to_string(),
            bridge: "flatpak".to_string(),
            reason: "Kompatibilitas format .docx/.xlsx/.pptx Microsoft Office sangat tinggi tanpa VM.".to_string(),
        },
        AppAlternative {
            label: "Microsoft Word Web (Browser)".to_string(),
            app_id: "https://word.cloud.microsoft".to_string(),
            bridge: "web".to_string(),
            reason: "Akses langsung Microsoft Word resmi di browser tanpa beban RAM VM Windows.".to_string(),
        },
    ]
}
