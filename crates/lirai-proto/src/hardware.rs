use serde::{Deserialize, Serialize};

/// Hardware tier automatically detected by `lirai-brain/src/profiler.rs` (Section 2.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HardwareProfile {
    /// 8–12 GB RAM, CPU/iGPU: Qwen3-4B (or Qwen3-1.7B / BitNet b1.58 2B4T), GoClick + RapidOCR.
    Lite,
    /// 16–24 GB RAM / 6–8 GB GPU: Qwen3-30B-A3B Dynamic 1.58-bit (`--mmap`) + Draft 0.6B, Qwen2.5-VL-3B.
    Standard,
    /// 32+ GB RAM / 16–24 GB RTX VRAM: Qwen3-30B-A3B Q4_K_M full VRAM, UI-TARS-7B, BGE-M3.
    Workstation,
}

impl HardwareProfile {
    /// Classifies hardware specs into the honest RAM-budgeted Lirai profile (Audit Fix #5).
    #[must_use]
    pub const fn from_specs(total_ram_mb: u64, gpu_vram_mb: u64) -> Self {
        if total_ram_mb >= 30_720 || gpu_vram_mb >= 15_360 {
            Self::Workstation
        } else if total_ram_mb >= 14_336 {
            Self::Standard
        } else {
            Self::Lite
        }
    }

    /// Default recommended primary LLM identifier for this profile (Section 2.2).
    #[must_use]
    pub const fn recommended_primary_model(self) -> &'static str {
        match self {
            Self::Lite => "Qwen3-4B-Q4_K_M",
            Self::Standard => "Qwen3-30B-A3B-UD-IQ1_S",
            Self::Workstation => "Qwen3-30B-A3B-Q4_K_M",
        }
    }

    /// Default recommended Tier 3 on-demand vision model for this profile (Section 2.2).
    #[must_use]
    pub const fn recommended_vision_model(self) -> &'static str {
        match self {
            Self::Lite => "GoClick-230M+RapidOCR",
            Self::Standard => "Qwen2.5-VL-3B-Q4_K_M",
            Self::Workstation => "UI-TARS-7B-Q4_K_M",
        }
    }

    /// Whether speculative draft decoding (`Qwen3-0.6B`) is allowed without causing SSD thrashing.
    #[must_use]
    pub const fn allows_speculative_draft(self) -> bool {
        matches!(self, Self::Standard | Self::Workstation)
    }
}

/// Real-time hardware compatibility badge shown in `ModelBrowserView.tsx` (Section 2.5B).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HardwareCompatBadge {
    /// 🟢 Lancar di RAM/VRAM Anda
    Smooth,
    /// 🟡 Jalan via SSD Streaming (`--mmap`)
    MmapStreaming,
    /// 🔴 Terlalu Berat untuk Perangkat Ini
    TooHeavy,
}

impl HardwareCompatBadge {
    /// Evaluates model fit against available memory and total system RAM/VRAM.
    #[must_use]
    pub const fn evaluate(model_size_mb: u64, total_ram_mb: u64, gpu_vram_mb: u64) -> Self {
        // Reserve ~2.5 GB for OS + desktop + user apps on 8-12 GB machines.
        let comfortable_budget_mb = if gpu_vram_mb >= 4_096 {
            gpu_vram_mb.saturating_sub(1_024)
        } else {
            total_ram_mb.saturating_sub(3_072)
        };
        if model_size_mb <= comfortable_budget_mb {
            Self::Smooth
        } else if total_ram_mb >= 14_336 && model_size_mb <= total_ram_mb.saturating_mul(3) / 4 {
            Self::MmapStreaming
        } else {
            Self::TooHeavy
        }
    }
}

/// Master AI lifecycle state supporting First-Boot Choice #3 (*Pure OS Mode*, Section 2.5B).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiModeState {
    /// AI daemons (`lirai-brain`, `lirai-voice`) active and loaded.
    Enabled,
    /// Pure OS Mode (`AI Off`): `lirai-brain` & `lirai-voice` stopped/disabled (`<= 450 MB RAM`).
    DisabledPureOs,
    /// Idle / Sleep: daemons standby with models unloaded (`<= 600 MB RAM`).
    Sleeping,
}

/// Hardware telemetry snapshot shared between `profiler.rs`, `app_hub.rs`, and `FirstBootWizard.tsx`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HardwareSnapshot {
    pub total_ram_mb: u64,
    pub available_ram_mb: u64,
    pub cpu_cores: u32,
    pub cpu_model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_name: Option<String>,
    pub gpu_vram_mb: u64,
    pub free_disk_mb: u64,
    pub has_kvm: bool,
    pub has_binder_linux: bool,
    pub recommended_profile: HardwareProfile,
}

impl HardwareSnapshot {
    /// Checks WinBoat eligibility gate (RAM >= 16 GB and `/dev/kvm`, Section 4.6 & Step 5).
    #[must_use]
    pub const fn supports_winboat(&self) -> bool {
        self.total_ram_mb >= 14_336 && self.has_kvm
    }

    /// Checks Waydroid eligibility (`binder_linux` from `linux-zen`, Audit Fix #8).
    #[must_use]
    pub const fn supports_waydroid(&self) -> bool {
        self.has_binder_linux
    }
}
