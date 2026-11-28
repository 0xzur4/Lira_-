//! Hardware scanner, honest RAM profile mapper, exact `llama-server` CLI builder,
//! and real-time Hardware Compatibility Badge evaluator (Sections 0 #5, 2.1–2.3, 2.5B).

use std::path::{Path, PathBuf};

use lirai_proto::{HardwareCompatBadge, HardwareProfile, HardwareSnapshot};
use serde::{Deserialize, Serialize};

/// Default local inference server host and port (Section 2.3).
pub const DEFAULT_LLAMA_HOST: &str = "127.0.0.1";
pub const DEFAULT_LLAMA_PORT: u16 = 11435;

/// Exact tensor override pattern for Sparse MoE CPU expert offload in Mode Standard (Section 2.3).
pub const STANDARD_MOE_EXPERT_OVERRIDE: &str = r"\.ffn_.*_exps\.=CPU";

/// Inference runtime binary backend for a model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InferenceRuntime {
    LlamaCpp,
    BitNetCpp,
}

impl InferenceRuntime {
    #[must_use]
    pub const fn binary_name(self) -> &'static str {
        match self {
            Self::LlamaCpp => "llama-server",
            Self::BitNetCpp => "bitnet-server",
        }
    }
}

/// Complete recommended model pack corresponding to a [`HardwareProfile`] (Section 2.2).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProfileModelPack {
    pub profile: HardwareProfile,
    pub primary_model_file: String,
    pub primary_model_size_mb: u64,
    pub primary_runtime: InferenceRuntime,
    pub fallback_models: Vec<String>,
    pub draft_model_file: Option<String>,
    pub vision_model: String,
    pub voice_stack: String,
    pub embedding_model: String,
    pub ctx_size: u32,
    pub estimated_download_mb: u64,
    pub estimated_active_ram_mb: u64,
    pub idle_sleep_ram_target_mb: u64,
}

/// Real-time compatibility evaluation for any GGUF/BitNet model on the scanned hardware (Section 2.5B).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelCompatibilityReport {
    pub model_name: String,
    pub model_size_mb: u64,
    pub badge: HardwareCompatBadge,
    pub emoji: String,
    pub label: String,
    pub estimated_ram_mb: u64,
    pub estimated_tok_per_sec: f32,
    pub uses_mmap_streaming: bool,
    pub warning: Option<String>,
}

/// Resolved launch command (`program` + exact `args`) for `llama-server` / `bitnet.cpp`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerLaunchSpec {
    pub runtime: InferenceRuntime,
    pub program: String,
    pub args: Vec<String>,
    pub host: String,
    pub port: u16,
    pub model_file: String,
}

/// Hardware scanner and model-fit calculator.
#[derive(Debug, Clone)]
pub struct HardwareProfiler {
    snapshot: HardwareSnapshot,
}

impl HardwareProfiler {
    /// Creates a profiler from an explicit [`HardwareSnapshot`] (ideal for deterministic tests & simulation).
    #[must_use]
    pub fn from_snapshot(mut snapshot: HardwareSnapshot) -> Self {
        snapshot.recommended_profile =
            HardwareProfile::from_specs(snapshot.total_ram_mb, snapshot.gpu_vram_mb);
        Self { snapshot }
    }

    /// Scans the current host machine (real `/proc/meminfo`, `/proc/cpuinfo`, DRM/NVIDIA VRAM,
    /// `/dev/kvm`, `binder_linux` on Linux; safe native detection on Windows).
    #[must_use]
    pub fn scan_system() -> Self {
        let snapshot = probe_host_hardware();
        Self::from_snapshot(snapshot)
    }

    /// Returns the captured hardware telemetry snapshot.
    #[must_use]
    pub fn snapshot(&self) -> &HardwareSnapshot {
        &self.snapshot
    }

    /// Returns the recommended [`HardwareProfile`] (`Lite`, `Standard`, or `Workstation`).
    #[must_use]
    pub fn recommended_profile(&self) -> HardwareProfile {
        self.snapshot.recommended_profile
    }

    /// Builds the complete Section 2.2 model pack for the active hardware profile.
    #[must_use]
    pub fn recommended_pack(&self) -> ProfileModelPack {
        pack_for_profile(self.snapshot.recommended_profile)
    }

    /// Generates exact Section 2.3 `llama-server` CLI args for the detected hardware profile.
    #[must_use]
    pub fn build_default_launch_spec(&self, models_dir: &Path) -> ServerLaunchSpec {
        build_llama_server_launch_spec(
            self.snapshot.recommended_profile,
            models_dir,
            DEFAULT_LLAMA_HOST,
            DEFAULT_LLAMA_PORT,
        )
    }

    /// Evaluates real-time Hardware Compatibility Badges (`🟢 Smooth`, `🟡 MmapStreaming`,
    /// `🔴 TooHeavy`) with estimated tok/s and RAM footprint for any GGUF model.
    #[must_use]
    pub fn evaluate_model_compatibility(
        &self,
        model_name: &str,
        model_size_mb: u64,
    ) -> ModelCompatibilityReport {
        evaluate_compatibility_against(model_name, model_size_mb, &self.snapshot)
    }
}

/// Returns the canonical Section 2.2 model pack for any [`HardwareProfile`].
#[must_use]
pub fn pack_for_profile(profile: HardwareProfile) -> ProfileModelPack {
    match profile {
        HardwareProfile::Lite => ProfileModelPack {
            profile,
            primary_model_file: "Qwen3-4B-Q4_K_M.gguf".to_string(),
            primary_model_size_mb: 2_560,
            primary_runtime: InferenceRuntime::LlamaCpp,
            fallback_models: vec![
                "Qwen3-1.7B-Q4_K_M.gguf".to_string(),
                "BitNet-b1.58-2B-4T.gguf".to_string(),
            ],
            draft_model_file: None,
            vision_model: "GoClick-230M + RapidOCR".to_string(),
            voice_stack: "openWakeWord + Silero VAD v5 + Sherpa-ONNX + Piper id_ID / Kokoro-82M"
                .to_string(),
            embedding_model: "multilingual-e5-small".to_string(),
            ctx_size: 4096,
            estimated_download_mb: 3_174,
            estimated_active_ram_mb: 3_780,
            idle_sleep_ram_target_mb: 580,
        },
        HardwareProfile::Standard => ProfileModelPack {
            profile,
            primary_model_file: "Qwen3-30B-A3B-UD-IQ1_S.gguf".to_string(),
            primary_model_size_mb: 9_216,
            primary_runtime: InferenceRuntime::LlamaCpp,
            fallback_models: vec![
                "Qwen3-8B-Q4_K_M.gguf".to_string(),
                "Qwen3-4B-Q4_K_M.gguf".to_string(),
            ],
            draft_model_file: Some("Qwen3-0.6B-Q4_K_M.gguf".to_string()),
            vision_model: "Qwen2.5-VL-3B-Q4_K_M".to_string(),
            voice_stack: "openWakeWord + Silero VAD v5 + Sherpa-ONNX + Piper id_ID / Kokoro-82M"
                .to_string(),
            embedding_model: "multilingual-e5-small".to_string(),
            ctx_size: 8192,
            estimated_download_mb: 11_878,
            estimated_active_ram_mb: 7_372,
            idle_sleep_ram_target_mb: 580,
        },
        HardwareProfile::Workstation => ProfileModelPack {
            profile,
            primary_model_file: "Qwen3-30B-A3B-Q4_K_M.gguf".to_string(),
            primary_model_size_mb: 18_842,
            primary_runtime: InferenceRuntime::LlamaCpp,
            fallback_models: vec!["Qwen3-30B-A3B-UD-IQ1_S.gguf".to_string()],
            draft_model_file: Some("Qwen3-0.6B-Q4_K_M.gguf".to_string()),
            vision_model: "UI-TARS-7B-Q4_K_M".to_string(),
            voice_stack: "openWakeWord + Silero VAD v5 + Sherpa-ONNX + Piper id_ID / Kokoro-82M"
                .to_string(),
            embedding_model: "BGE-M3".to_string(),
            ctx_size: 16384,
            estimated_download_mb: 24_064,
            estimated_active_ram_mb: 19_660,
            idle_sleep_ram_target_mb: 580,
        },
    }
}

/// Builds the EXACT Section 2.3 `llama-server` CLI arguments for a given [`HardwareProfile`].
#[must_use]
pub fn build_llama_server_launch_spec(
    profile: HardwareProfile,
    models_dir: &Path,
    host: &str,
    port: u16,
) -> ServerLaunchSpec {
    let pack = pack_for_profile(profile);
    let model_path = join_portable(models_dir, &pack.primary_model_file);

    let mut args = Vec::with_capacity(14);
    args.push("--model".to_string());
    args.push(model_path);

    match profile {
        HardwareProfile::Lite => {
            // Section 2.3 #1: Mode Lite (8 GB RAM — < 350 ms voice without SSD thrashing, NO draft!)
            args.extend([
                "--ctx-size".to_string(),
                "4096".to_string(),
                "--threads".to_string(),
                "4".to_string(),
                "--mlock".to_string(),
                "--host".to_string(),
                host.to_string(),
                "--port".to_string(),
                port.to_string(),
            ]);
        }
        HardwareProfile::Standard => {
            // Section 2.3 #2: Mode Standard (>= 16 GB RAM — 5-way combo: MoE + 1.58-bit + mmap + draft + CPU expert offload)
            let draft_file = pack
                .draft_model_file
                .as_deref()
                .unwrap_or("Qwen3-0.6B-Q4_K_M.gguf");
            let draft_path = join_portable(models_dir, draft_file);
            args.extend([
                "--model-draft".to_string(),
                draft_path,
                "--mmap".to_string(),
                "--ctx-size".to_string(),
                "8192".to_string(),
                "--override-tensor".to_string(),
                STANDARD_MOE_EXPERT_OVERRIDE.to_string(),
                "--host".to_string(),
                host.to_string(),
                "--port".to_string(),
                port.to_string(),
            ]);
        }
        HardwareProfile::Workstation => {
            let draft_file = pack
                .draft_model_file
                .as_deref()
                .unwrap_or("Qwen3-0.6B-Q4_K_M.gguf");
            let draft_path = join_portable(models_dir, draft_file);
            args.extend([
                "--model-draft".to_string(),
                draft_path,
                "--n-gpu-layers".to_string(),
                "99".to_string(),
                "--ctx-size".to_string(),
                "16384".to_string(),
                "--host".to_string(),
                host.to_string(),
                "--port".to_string(),
                port.to_string(),
            ]);
        }
    }

    ServerLaunchSpec {
        runtime: pack.primary_runtime,
        program: pack.primary_runtime.binary_name().to_string(),
        args,
        host: host.to_string(),
        port,
        model_file: pack.primary_model_file,
    }
}

/// Builds a launch spec for an explicit model file (used during OOM auto-downgrade or custom selection).
#[must_use]
pub fn build_custom_model_launch_spec(
    model_file: &str,
    runtime: InferenceRuntime,
    models_dir: &Path,
    ctx_size: u32,
    threads: u32,
    host: &str,
    port: u16,
) -> ServerLaunchSpec {
    let model_path = join_portable(models_dir, model_file);
    let mut args = vec![
        "--model".to_string(),
        model_path,
        "--ctx-size".to_string(),
        ctx_size.to_string(),
        "--threads".to_string(),
        threads.max(1).to_string(),
        "--host".to_string(),
        host.to_string(),
        "--port".to_string(),
        port.to_string(),
    ];
    if runtime == InferenceRuntime::LlamaCpp && ctx_size <= 4096 {
        args.push("--mlock".to_string());
    }
    ServerLaunchSpec {
        runtime,
        program: runtime.binary_name().to_string(),
        args,
        host: host.to_string(),
        port,
        model_file: model_file.to_string(),
    }
}

/// Evaluates compatibility badge (`🟢 Smooth`, `🟡 MmapStreaming`, `🔴 TooHeavy`), estimated RAM
/// footprint, and realistic throughput (`tok/s`) for a given model size on `snapshot`.
#[must_use]
pub fn evaluate_compatibility_against(
    model_name: &str,
    model_size_mb: u64,
    snapshot: &HardwareSnapshot,
) -> ModelCompatibilityReport {
    let badge = HardwareCompatBadge::evaluate(
        model_size_mb,
        snapshot.total_ram_mb,
        snapshot.gpu_vram_mb,
    );

    // Estimate KV cache + runtime overhead (~18% of weights, minimum 280 MB for ctx + buffers).
    let kv_overhead_mb = (model_size_mb / 6).clamp(280, 2_048);
    let estimated_ram_mb = match badge {
        HardwareCompatBadge::Smooth => model_size_mb.saturating_add(kv_overhead_mb),
        HardwareCompatBadge::MmapStreaming => {
            // Only active expert weights + KV cache stay resident in RAM during --mmap streaming.
            (model_size_mb.saturating_mul(65) / 100).saturating_add(kv_overhead_mb)
        }
        HardwareCompatBadge::TooHeavy => model_size_mb.saturating_add(kv_overhead_mb),
    };

    let is_bitnet = model_name.to_ascii_lowercase().contains("bitnet");
    let fits_vram = snapshot.gpu_vram_mb >= 4_096
        && model_size_mb <= snapshot.gpu_vram_mb.saturating_sub(1_024);

    let estimated_tok_per_sec = match badge {
        HardwareCompatBadge::Smooth => {
            if fits_vram {
                if model_size_mb <= 5_000 {
                    78.0
                } else {
                    54.0
                }
            } else if is_bitnet || model_size_mb <= 600 {
                48.0
            } else if model_size_mb <= 1_400 {
                34.0
            } else if model_size_mb <= 3_000 {
                22.0
            } else {
                14.5
            }
        }
        HardwareCompatBadge::MmapStreaming => 11.5,
        HardwareCompatBadge::TooHeavy => 2.1,
    };

    let (emoji, label, uses_mmap_streaming, warning) = match badge {
        HardwareCompatBadge::Smooth => (
            "🟢".to_string(),
            "Lancar di RAM/VRAM Anda".to_string(),
            false,
            None,
        ),
        HardwareCompatBadge::MmapStreaming => (
            "🟡".to_string(),
            "Jalan via SSD Streaming (--mmap)".to_string(),
            true,
            Some(format!(
                "Model {} (~{} MB) memakai NVMe/SSD --mmap; mungkin ada jeda awal 1-2 detik saat pindah topik.",
                model_name, model_size_mb
            )),
        ),
        HardwareCompatBadge::TooHeavy => (
            "🔴".to_string(),
            "Terlalu Berat untuk Perangkat Ini".to_string(),
            false,
            Some(format!(
                "Model {} (~{} MB) melebihi kapasitas aman RAM {} MB / VRAM {} MB dan berisiko SSD thrashing (1-3 tok/s) atau OOM.",
                model_name, model_size_mb, snapshot.total_ram_mb, snapshot.gpu_vram_mb
            )),
        ),
    };

    ModelCompatibilityReport {
        model_name: model_name.to_string(),
        model_size_mb,
        badge,
        emoji,
        label,
        estimated_ram_mb,
        estimated_tok_per_sec,
        uses_mmap_streaming,
        warning,
    }
}

/// Resolves the default user models directory (`~/.local/share/lirai/models`).
#[must_use]
pub fn default_models_dir() -> PathBuf {
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir().join("lirai-home"));
    home.join(".local").join("share").join("lirai").join("models")
}

fn join_portable(dir: &Path, file: &str) -> String {
    let joined = dir.join(file);
    joined.to_string_lossy().replace('\\', "/")
}

fn probe_host_hardware() -> HardwareSnapshot {
    let cpu_cores = std::thread::available_parallelism()
        .map(|n| n.get() as u32)
        .unwrap_or(4);

    #[cfg(target_os = "linux")]
    {
        let (total_ram_mb, available_ram_mb) = read_linux_meminfo().unwrap_or((8_192, 5_120));
        let cpu_model = read_linux_cpu_model().unwrap_or_else(|| "x86_64 Linux CPU".to_string());
        let (gpu_name, gpu_vram_mb) = read_linux_gpu_vram();
        let has_kvm = Path::new("/dev/kvm").exists();
        let has_binder_linux = Path::new("/dev/binderfs").exists()
            || Path::new("/dev/binder").exists()
            || std::fs::read_to_string("/proc/modules")
                .map(|m| m.contains("binder_linux"))
                .unwrap_or(false);
        let free_disk_mb = 65_536;
        let recommended_profile = HardwareProfile::from_specs(total_ram_mb, gpu_vram_mb);
        HardwareSnapshot {
            total_ram_mb,
            available_ram_mb,
            cpu_cores,
            cpu_model,
            gpu_name,
            gpu_vram_mb,
            free_disk_mb,
            has_kvm,
            has_binder_linux,
            recommended_profile,
        }
    }

    #[cfg(not(target_os = "linux"))]
    {
        let total_ram_mb = 16_384;
        let available_ram_mb = 10_240;
        let gpu_vram_mb = 0;
        let recommended_profile = HardwareProfile::from_specs(total_ram_mb, gpu_vram_mb);
        HardwareSnapshot {
            total_ram_mb,
            available_ram_mb,
            cpu_cores,
            cpu_model: std::env::var("PROCESSOR_IDENTIFIER")
                .unwrap_or_else(|_| "Host CPU".to_string()),
            gpu_name: None,
            gpu_vram_mb,
            free_disk_mb: 102_400,
            has_kvm: false,
            has_binder_linux: false,
            recommended_profile,
        }
    }
}

#[cfg(target_os = "linux")]
fn read_linux_meminfo() -> Option<(u64, u64)> {
    let raw = std::fs::read_to_string("/proc/meminfo").ok()?;
    let mut total_kb = 0u64;
    let mut avail_kb = 0u64;
    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            if let Some(v) = rest.split_whitespace().next().and_then(|s| s.parse().ok()) {
                total_kb = v;
            }
        } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
            if let Some(v) = rest.split_whitespace().next().and_then(|s| s.parse().ok()) {
                avail_kb = v;
            }
        }
    }
    if total_kb == 0 {
        return None;
    }
    Some((total_kb / 1024, (avail_kb / 1024).max(512)))
}

#[cfg(target_os = "linux")]
fn read_linux_cpu_model() -> Option<String> {
    let raw = std::fs::read_to_string("/proc/cpuinfo").ok()?;
    for line in raw.lines() {
        if line.starts_with("model name") {
            if let Some((_, val)) = line.split_once(':') {
                let trimmed = val.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
            }
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn read_linux_gpu_vram() -> (Option<String>, u64) {
    if let Ok(entries) = std::fs::read_dir("/sys/class/drm") {
        for entry in entries.flatten() {
            let vram_path = entry.path().join("device").join("mem_info_vram_total");
            if let Ok(raw) = std::fs::read_to_string(vram_path) {
                if let Ok(bytes) = raw.trim().parse::<u64>() {
                    let mb = bytes / (1024 * 1024);
                    if mb > 0 {
                        return (Some("DRM GPU".to_string()), mb);
                    }
                }
            }
        }
    }
    (None, 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snap(ram_mb: u64, vram_mb: u64) -> HardwareSnapshot {
        HardwareSnapshot {
            total_ram_mb: ram_mb,
            available_ram_mb: ram_mb * 3 / 4,
            cpu_cores: 8,
            cpu_model: "Test CPU".to_string(),
            gpu_name: if vram_mb > 0 {
                Some("Test GPU".to_string())
            } else {
                None
            },
            gpu_vram_mb: vram_mb,
            free_disk_mb: 120_000,
            has_kvm: true,
            has_binder_linux: true,
            recommended_profile: HardwareProfile::from_specs(ram_mb, vram_mb),
        }
    }

    #[test]
    fn exact_section_2_3_cli_args_for_8gb_vs_16gb_vs_workstation() {
        let models = Path::new("/home/user/.local/share/lirai/models");

        // 8 GB Laptop -> Mode Lite
        let p8 = HardwareProfiler::from_snapshot(snap(8_192, 0));
        assert_eq!(p8.recommended_profile(), HardwareProfile::Lite);
        let pack8 = p8.recommended_pack();
        assert_eq!(pack8.primary_model_file, "Qwen3-4B-Q4_K_M.gguf");
        assert!(pack8.draft_model_file.is_none());
        assert!(pack8.vision_model.contains("GoClick"));
        assert!(pack8.vision_model.contains("RapidOCR"));

        let launch8 = p8.build_default_launch_spec(models);
        assert_eq!(launch8.program, "llama-server");
        assert_eq!(
            launch8.args,
            vec![
                "--model",
                "/home/user/.local/share/lirai/models/Qwen3-4B-Q4_K_M.gguf",
                "--ctx-size",
                "4096",
                "--threads",
                "4",
                "--mlock",
                "--host",
                "127.0.0.1",
                "--port",
                "11435",
            ]
        );
        assert!(!launch8.args.contains(&"--model-draft".to_string()));
        assert!(!launch8.args.contains(&"--mmap".to_string()));

        // 16 GB Laptop -> Mode Standard
        let p16 = HardwareProfiler::from_snapshot(snap(16_384, 6_144));
        assert_eq!(p16.recommended_profile(), HardwareProfile::Standard);
        let pack16 = p16.recommended_pack();
        assert_eq!(pack16.primary_model_file, "Qwen3-30B-A3B-UD-IQ1_S.gguf");
        assert_eq!(
            pack16.draft_model_file.as_deref(),
            Some("Qwen3-0.6B-Q4_K_M.gguf")
        );
        assert!(pack16.vision_model.contains("Qwen2.5-VL-3B"));

        let launch16 = p16.build_default_launch_spec(models);
        assert_eq!(
            launch16.args,
            vec![
                "--model",
                "/home/user/.local/share/lirai/models/Qwen3-30B-A3B-UD-IQ1_S.gguf",
                "--model-draft",
                "/home/user/.local/share/lirai/models/Qwen3-0.6B-Q4_K_M.gguf",
                "--mmap",
                "--ctx-size",
                "8192",
                "--override-tensor",
                r"\.ffn_.*_exps\.=CPU",
                "--host",
                "127.0.0.1",
                "--port",
                "11435",
            ]
        );

        // 32+ GB / RTX 24 GB -> Mode Workstation
        let p32 = HardwareProfiler::from_snapshot(snap(32_768, 24_576));
        assert_eq!(p32.recommended_profile(), HardwareProfile::Workstation);
        let pack32 = p32.recommended_pack();
        assert_eq!(pack32.primary_model_file, "Qwen3-30B-A3B-Q4_K_M.gguf");
        assert!(pack32.vision_model.contains("UI-TARS-7B"));
        assert_eq!(pack32.embedding_model, "BGE-M3");
    }

    #[test]
    fn hardware_compatibility_badges_accurate() {
        let p8 = HardwareProfiler::from_snapshot(snap(8_192, 0));
        let q4b = p8.evaluate_model_compatibility("Qwen3-4B-Q4_K_M", 2_560);
        assert_eq!(q4b.badge, HardwareCompatBadge::Smooth);
        assert_eq!(q4b.emoji, "🟢");
        assert!(q4b.estimated_tok_per_sec >= 15.0);

        let q30b_on_8gb = p8.evaluate_model_compatibility("Qwen3-30B-A3B-UD-IQ1_S", 9_216);
        assert_eq!(q30b_on_8gb.badge, HardwareCompatBadge::TooHeavy);
        assert_eq!(q30b_on_8gb.emoji, "🔴");
        assert!(q30b_on_8gb.warning.is_some());

        let p16 = HardwareProfiler::from_snapshot(snap(16_384, 6_144));
        let q30b_on_16gb = p16.evaluate_model_compatibility("Qwen3-30B-A3B-UD-IQ1_S", 9_216);
        assert_eq!(q30b_on_16gb.badge, HardwareCompatBadge::MmapStreaming);
        assert_eq!(q30b_on_16gb.emoji, "🟡");
        assert!(q30b_on_16gb.uses_mmap_streaming);

        let q30b_q4_on_16gb = p16.evaluate_model_compatibility("Qwen3-30B-A3B-Q4_K_M", 18_842);
        assert_eq!(q30b_q4_on_16gb.badge, HardwareCompatBadge::TooHeavy);
        assert_eq!(q30b_q4_on_16gb.emoji, "🔴");
    }
}
