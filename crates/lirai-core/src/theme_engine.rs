//! Step 5 (AI Living Aesthetic): K-Means wallpaper palette extractor, strict WCAG 2.1 AA
//! (`>= 4.5:1`) contrast auto-correction, atomic `< 200 ms` theme sync (KWin + Qt6 + GTK4 + HUD),
//! and full Theme History & Undo Theme stack.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Instant;

use chrono::Utc;
use lirai_proto::theme::{
    parse_hex_rgb, relative_luminance, wcag_contrast_ratio, ThemeTokens, WCAG_AA_MIN_RATIO,
};
use lirai_proto::HudEvent;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::sync::broadcast;
use uuid::Uuid;

use crate::kwin_wm::KWinManager;

/// Target contrast ratio when auto-correcting non-compliant foreground colors (safety margin above 4.50).
const WCAG_AUTO_CORRECT_TARGET: f32 = 4.65;

/// Dominant RGB cluster emitted by pure-Rust K-Means wallpaper extraction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaletteCluster {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub weight: usize,
}

impl PaletteCluster {
    #[must_use]
    pub fn to_hex(self) -> String {
        format_hex_rgb(self.r, self.g, self.b)
    }

    #[must_use]
    pub fn chroma(self) -> u8 {
        let max_c = self.r.max(self.g).max(self.b);
        let min_c = self.r.min(self.g).min(self.b);
        max_c.saturating_sub(min_c)
    }
}

/// Summary of WCAG 2.1 AA validation and any automatic color adjustments applied.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WcagCorrectionReport {
    pub originally_compliant: bool,
    pub adjusted_fields: Vec<String>,
    pub final_min_ratio: f32,
    pub final_primary_ratio: f32,
    pub final_secondary_ratio: f32,
}

/// Theme history entry matching Section 4.3 `theme_history` semantics.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ThemeHistoryEntry {
    pub id: String,
    pub name: String,
    pub tokens: ThemeTokens,
    pub applied_at: String,
}

/// Filesystem paths written during atomic `< 200 ms` theme synchronization.
#[derive(Debug, Clone)]
pub struct ThemeSyncPaths {
    pub kwinrc: PathBuf,
    pub qt_color_scheme: PathBuf,
    pub kdeglobals: PathBuf,
    pub gtk4_css: PathBuf,
    pub gtk3_css: PathBuf,
}

impl ThemeSyncPaths {
    /// Standard Linux user-session config locations (`~/.config` & `~/.local/share`).
    #[must_use]
    pub fn for_home(home: &Path) -> Self {
        let config = home.join(".config");
        let data = home.join(".local").join("share");
        Self {
            kwinrc: config.join("kwinrc"),
            qt_color_scheme: data
                .join("color-schemes")
                .join("LiraiDynamic.colors"),
            kdeglobals: config.join("kdeglobals"),
            gtk4_css: config.join("gtk-4.0").join("gtk.css"),
            gtk3_css: config.join("gtk-3.0").join("gtk.css"),
        }
    }

    /// Resolves default paths from `$HOME` / `$USERPROFILE` or a temp fallback.
    #[must_use]
    pub fn resolve_default() -> Self {
        let home = std::env::var("HOME")
            .or_else(|_| std::env::var("USERPROFILE"))
            .map(PathBuf::from)
            .unwrap_or_else(|_| std::env::temp_dir().join("lirai-theme-home"));
        Self::for_home(&home)
    }
}

/// Result emitted after applying or undoing a theme atomically.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ThemeSyncReport {
    pub entry_id: String,
    pub tokens: ThemeTokens,
    pub wcag_report: WcagCorrectionReport,
    pub synced_targets: Vec<String>,
    pub history_depth: usize,
    pub latency_ms: u64,
}

/// Errors returned by [`ThemeEngine`].
#[derive(Debug, Error)]
pub enum ThemeError {
    #[error("no previous theme available in history stack to undo")]
    NothingToUndo,

    #[error("invalid theme color or payload: {0}")]
    InvalidTheme(String),

    #[error("failed writing theme config files: {0}")]
    Io(#[from] std::io::Error),
}

/// Formats `(r, g, b)` as uppercase `#RRGGBB`.
#[must_use]
pub fn format_hex_rgb(r: u8, g: u8, b: u8) -> String {
    format!("#{r:02X}{g:02X}{b:02X}")
}

/// Deterministic pure-Rust K-Means dominant color extractor (Matugen-style palette clustering).
///
/// Uses deterministic furthest-first centroid seeding so results are reproducible across runs
/// and zero external image/ML crates are required.
#[must_use]
pub fn extract_palette_kmeans(
    pixels: &[(u8, u8, u8)],
    k: usize,
    max_iters: usize,
) -> Vec<PaletteCluster> {
    if pixels.is_empty() || k == 0 {
        return Vec::new();
    }
    let k = k.min(pixels.len());
    let max_iters = max_iters.max(1);

    // Deterministic furthest-first initialization (k-means++ style without RNG nondeterminism).
    let mut centroids: Vec<[f64; 3]> = Vec::with_capacity(k);
    let first = pixels[0];
    centroids.push([f64::from(first.0), f64::from(first.1), f64::from(first.2)]);

    while centroids.len() < k {
        let mut best_pixel = pixels[0];
        let mut best_dist = -1.0f64;
        for &(r, g, b) in pixels {
            let p = [f64::from(r), f64::from(g), f64::from(b)];
            let min_d = centroids
                .iter()
                .map(|c| rgb_dist_sq(p, *c))
                .fold(f64::INFINITY, f64::min);
            if min_d > best_dist {
                best_dist = min_d;
                best_pixel = (r, g, b);
            }
        }
        centroids.push([
            f64::from(best_pixel.0),
            f64::from(best_pixel.1),
            f64::from(best_pixel.2),
        ]);
    }

    let mut assignments = vec![0usize; pixels.len()];
    let mut counts = vec![0usize; k];

    for _ in 0..max_iters {
        let mut changed = false;
        let mut sums = vec![[0.0f64; 3]; k];
        counts.fill(0);

        for (i, &(r, g, b)) in pixels.iter().enumerate() {
            let p = [f64::from(r), f64::from(g), f64::from(b)];
            let mut best_idx = 0usize;
            let mut best_d = f64::INFINITY;
            for (ci, c) in centroids.iter().enumerate() {
                let d = rgb_dist_sq(p, *c);
                if d < best_d {
                    best_d = d;
                    best_idx = ci;
                }
            }
            if assignments[i] != best_idx {
                assignments[i] = best_idx;
                changed = true;
            }
            sums[best_idx][0] += p[0];
            sums[best_idx][1] += p[1];
            sums[best_idx][2] += p[2];
            counts[best_idx] += 1;
        }

        for ci in 0..k {
            if counts[ci] > 0 {
                let n = counts[ci] as f64;
                centroids[ci] = [sums[ci][0] / n, sums[ci][1] / n, sums[ci][2] / n];
            }
        }

        if !changed {
            break;
        }
    }

    let mut clusters: Vec<PaletteCluster> = centroids
        .into_iter()
        .zip(counts)
        .filter(|(_, w)| *w > 0)
        .map(|(c, weight)| PaletteCluster {
            r: c[0].round().clamp(0.0, 255.0) as u8,
            g: c[1].round().clamp(0.0, 255.0) as u8,
            b: c[2].round().clamp(0.0, 255.0) as u8,
            weight,
        })
        .collect();

    clusters.sort_by(|a, b| b.weight.cmp(&a.weight));
    clusters
}

fn rgb_dist_sq(a: [f64; 3], b: [f64; 3]) -> f64 {
    let dr = a[0] - b[0];
    let dg = a[1] - b[1];
    let db = a[2] - b[2];
    dr * dr + dg * dg + db * db
}

/// Derives a complete Matugen-style WCAG-compliant [`ThemeTokens`] palette from wallpaper pixels.
#[must_use]
pub fn derive_theme_from_wallpaper_pixels(
    name: impl Into<String>,
    pixels: &[(u8, u8, u8)],
    dark_mode: bool,
    wallpaper_path: Option<String>,
) -> ThemeTokens {
    let clusters = extract_palette_kmeans(pixels, 5, 16);
    if clusters.is_empty() {
        let mut fallback = ThemeTokens::default_midnight();
        fallback.name = name.into();
        fallback.wallpaper_path = wallpaper_path;
        return fallback;
    }

    // Accent: cluster with highest chromaticity (fallback to largest cluster).
    let accent_cluster = clusters
        .iter()
        .copied()
        .max_by_key(|c| (u32::from(c.chroma()) * 4) + (c.weight.min(1000) as u32 / 100))
        .unwrap_or(clusters[0]);

    // Base tint from dominant cluster.
    let dominant = clusters[0];
    let surface_rgb = if dark_mode {
        // Deep tinted glass surface preserving dominant hue while staying richly dark.
        (
            (u16::from(dominant.r) / 10 + 12).min(38) as u8,
            (u16::from(dominant.g) / 10 + 14).min(42) as u8,
            (u16::from(dominant.b) / 10 + 18).min(48) as u8,
        )
    } else {
        // Soft tinted light surface.
        (
            (235 + u16::from(dominant.r) / 14).min(252) as u8,
            (236 + u16::from(dominant.g) / 14).min(252) as u8,
            (238 + u16::from(dominant.b) / 14).min(252) as u8,
        )
    };

    let border_rgb = if dark_mode {
        blend_rgb(surface_rgb, (accent_cluster.r, accent_cluster.g, accent_cluster.b), 0.28)
    } else {
        blend_rgb(surface_rgb, (accent_cluster.r, accent_cluster.g, accent_cluster.b), 0.22)
    };

    let accent_soft_rgb = if dark_mode {
        blend_rgb((accent_cluster.r, accent_cluster.g, accent_cluster.b), (255, 255, 255), 0.35)
    } else {
        blend_rgb((accent_cluster.r, accent_cluster.g, accent_cluster.b), (0, 0, 0), 0.25)
    };

    let mut tokens = ThemeTokens {
        name: name.into(),
        surface: format_hex_rgb(surface_rgb.0, surface_rgb.1, surface_rgb.2),
        surface_alpha: if dark_mode { 0.80 } else { 0.86 },
        accent: accent_cluster.to_hex(),
        accent_soft: format_hex_rgb(accent_soft_rgb.0, accent_soft_rgb.1, accent_soft_rgb.2),
        text_primary: if dark_mode {
            "#F4F7FF".to_string()
        } else {
            "#10141F".to_string()
        },
        text_secondary: if dark_mode {
            "#B8C4DD".to_string()
        } else {
            "#3B465E".to_string()
        },
        border: format_hex_rgb(border_rgb.0, border_rgb.1, border_rgb.2),
        danger: if dark_mode { "#FF6B7F" } else { "#B91C1C" }.to_string(),
        success: if dark_mode { "#4ADE80" } else { "#15803D" }.to_string(),
        warning: if dark_mode { "#FACC15" } else { "#A16207" }.to_string(),
        blur_radius: 24,
        corner_radius: 14,
        wallpaper_path,
        wcag_min_ratio: 0.0,
        wcag_primary_ratio: 0.0,
        wcag_secondary_ratio: 0.0,
        wcag_aa_compliant: false,
    };

    let _ = enforce_wcag_aa(&mut tokens);
    tokens
}

fn blend_rgb(a: (u8, u8, u8), b: (u8, u8, u8), t: f32) -> (u8, u8, u8) {
    let t = t.clamp(0.0, 1.0);
    let mix = |c1: u8, c2: u8| -> u8 {
        ((f32::from(c1) * (1.0 - t) + f32::from(c2) * t).round()).clamp(0.0, 255.0) as u8
    };
    (mix(a.0, b.0), mix(a.1, b.1), mix(a.2, b.2))
}

/// Strictly validates and auto-corrects [`ThemeTokens`] so `text_primary`, `text_secondary`,
/// `accent`, and `accent_soft` ALL satisfy WCAG 2.1 Level AA (`>= 4.5:1`) against `surface`.
pub fn enforce_wcag_aa(tokens: &mut ThemeTokens) -> WcagCorrectionReport {
    let originally_compliant = tokens.is_wcag_aa_valid();
    let mut adjusted_fields = Vec::new();

    let surface_rgb = parse_hex_rgb(&tokens.surface).unwrap_or((16, 20, 31));
    tokens.surface = format_hex_rgb(surface_rgb.0, surface_rgb.1, surface_rgb.2);
    let surface_hex = tokens.surface.clone();

    for (field_name, field_val) in [
        ("text_primary", &mut tokens.text_primary),
        ("text_secondary", &mut tokens.text_secondary),
        ("accent", &mut tokens.accent),
        ("accent_soft", &mut tokens.accent_soft),
    ] {
        let ratio = wcag_contrast_ratio(field_val, &surface_hex).unwrap_or(0.0);
        if ratio < WCAG_AA_MIN_RATIO {
            let corrected = adjust_color_for_wcag(field_val, surface_rgb, WCAG_AUTO_CORRECT_TARGET);
            *field_val = corrected;
            adjusted_fields.push(field_name.to_string());
        }
    }

    tokens.recompute_wcag();

    WcagCorrectionReport {
        originally_compliant,
        adjusted_fields,
        final_min_ratio: tokens.wcag_min_ratio,
        final_primary_ratio: tokens.wcag_primary_ratio,
        final_secondary_ratio: tokens.wcag_secondary_ratio,
    }
}

fn adjust_color_for_wcag(fg_hex: &str, surface_rgb: (u8, u8, u8), target_ratio: f32) -> String {
    let surface_hex = format_hex_rgb(surface_rgb.0, surface_rgb.1, surface_rgb.2);
    let surface_luma = relative_luminance(surface_rgb.0, surface_rgb.1, surface_rgb.2);
    let fg_rgb = parse_hex_rgb(fg_hex).unwrap_or(if surface_luma < 0.25 {
        (244, 247, 255)
    } else {
        (16, 20, 31)
    });

    // Pick whichever pole (white or black) offers higher headroom against `surface`.
    let white_contrast = (1.0 + 0.05) / (surface_luma + 0.05);
    let black_contrast = (surface_luma + 0.05) / 0.05;
    let pole = if white_contrast >= black_contrast {
        (255u8, 255u8, 255u8)
    } else {
        (0u8, 0u8, 0u8)
    };

    // Binary search minimal blend factor toward the high-contrast pole to preserve hue.
    let mut lo = 0.0f32;
    let mut hi = 1.0f32;
    let mut best = pole;

    for _ in 0..24 {
        let mid = (lo + hi) * 0.5;
        let candidate = blend_rgb(fg_rgb, pole, mid);
        let hex = format_hex_rgb(candidate.0, candidate.1, candidate.2);
        let ratio = wcag_contrast_ratio(&hex, &surface_hex).unwrap_or(0.0);
        if ratio >= target_ratio {
            best = candidate;
            hi = mid;
        } else {
            lo = mid;
        }
    }

    format_hex_rgb(best.0, best.1, best.2)
}

/// Built-in aesthetic presets accessible by voice command ("tema senja", "emerald", "paper", etc.).
#[must_use]
pub fn preset_theme(name: &str) -> Option<ThemeTokens> {
    let mut tokens = match name.trim().to_ascii_lowercase().as_str() {
        "midnight" | "malam" | "default" => ThemeTokens::default_midnight(),
        "senja" | "sunset" | "dusk" => ThemeTokens {
            name: "Lirai Senja".to_string(),
            surface: "#1C1219".to_string(),
            surface_alpha: 0.82,
            accent: "#FF9E64".to_string(),
            accent_soft: "#F7C59F".to_string(),
            text_primary: "#FFF5EE".to_string(),
            text_secondary: "#DFC3B8".to_string(),
            border: "#4A2C3B".to_string(),
            danger: "#FF6B7F".to_string(),
            success: "#4ADE80".to_string(),
            warning: "#FACC15".to_string(),
            blur_radius: 26,
            corner_radius: 16,
            wallpaper_path: None,
            wcag_min_ratio: 0.0,
            wcag_primary_ratio: 0.0,
            wcag_secondary_ratio: 0.0,
            wcag_aa_compliant: false,
        },
        "emerald" | "forest" | "hutan" => ThemeTokens {
            name: "Lirai Emerald".to_string(),
            surface: "#0D1A16".to_string(),
            surface_alpha: 0.82,
            accent: "#34D399".to_string(),
            accent_soft: "#6EE7B7".to_string(),
            text_primary: "#ECFDF5".to_string(),
            text_secondary: "#A7F3D0".to_string(),
            border: "#1F4438".to_string(),
            danger: "#FF6B7F".to_string(),
            success: "#4ADE80".to_string(),
            warning: "#FACC15".to_string(),
            blur_radius: 22,
            corner_radius: 14,
            wallpaper_path: None,
            wcag_min_ratio: 0.0,
            wcag_primary_ratio: 0.0,
            wcag_secondary_ratio: 0.0,
            wcag_aa_compliant: false,
        },
        "paper" | "light" | "terang" => ThemeTokens {
            name: "Lirai Paper Light".to_string(),
            surface: "#F5F7FA".to_string(),
            surface_alpha: 0.90,
            accent: "#1D4ED8".to_string(),
            accent_soft: "#2563EB".to_string(),
            text_primary: "#0F172A".to_string(),
            text_secondary: "#334155".to_string(),
            border: "#CBD5E1".to_string(),
            danger: "#B91C1C".to_string(),
            success: "#15803D".to_string(),
            warning: "#A16207".to_string(),
            blur_radius: 18,
            corner_radius: 14,
            wallpaper_path: None,
            wcag_min_ratio: 0.0,
            wcag_primary_ratio: 0.0,
            wcag_secondary_ratio: 0.0,
            wcag_aa_compliant: false,
        },
        _ => return None,
    };
    let _ = enforce_wcag_aa(&mut tokens);
    Some(tokens)
}

/// Loads pixels from a binary PPM (`P6`) wallpaper file in pure Rust if present.
pub fn load_ppm_rgb_pixels(path: &Path) -> Result<Vec<(u8, u8, u8)>, ThemeError> {
    let bytes = std::fs::read(path)?;
    if !bytes.starts_with(b"P6") {
        return Err(ThemeError::InvalidTheme(
            "expected binary P6 PPM pixel stream".to_string(),
        ));
    }
    let mut idx = 2usize;
    let mut header_tokens = Vec::new();
    while header_tokens.len() < 3 && idx < bytes.len() {
        while idx < bytes.len() && bytes[idx].is_ascii_whitespace() {
            idx += 1;
        }
        if idx < bytes.len() && bytes[idx] == b'#' {
            while idx < bytes.len() && bytes[idx] != b'\n' {
                idx += 1;
            }
            continue;
        }
        let start = idx;
        while idx < bytes.len() && !bytes[idx].is_ascii_whitespace() {
            idx += 1;
        }
        if start < idx {
            let tok = std::str::from_utf8(&bytes[start..idx])
                .map_err(|e| ThemeError::InvalidTheme(e.to_string()))?;
            header_tokens.push(tok.to_string());
        }
    }
    if idx < bytes.len() && bytes[idx].is_ascii_whitespace() {
        idx += 1;
    }
    let rgb_data = &bytes[idx..];
    let mut pixels = Vec::with_capacity(rgb_data.len() / 3);
    // Stride-sample large wallpapers so extraction finishes well under 15 ms.
    let stride = (rgb_data.len() / (3 * 4096)).max(1);
    let mut p = 0usize;
    while p + 2 < rgb_data.len() {
        pixels.push((rgb_data[p], rgb_data[p + 1], rgb_data[p + 2]));
        p += 3 * stride;
    }
    Ok(pixels)
}

/// AI Living Aesthetic engine coordinating K-Means derivation, WCAG AA enforcement,
/// atomic `< 200 ms` KWin/Qt6/GTK4/HUD sync, and Undo Theme history.
pub struct ThemeEngine {
    paths: ThemeSyncPaths,
    kwin: KWinManager,
    hud_tx: Option<broadcast::Sender<HudEvent>>,
    history: Mutex<Vec<ThemeHistoryEntry>>,
}

impl ThemeEngine {
    /// Creates a new engine initialized with `ThemeTokens::default_midnight()` at the stack base.
    #[must_use]
    pub fn new(
        paths: ThemeSyncPaths,
        kwin: KWinManager,
        hud_tx: Option<broadcast::Sender<HudEvent>>,
    ) -> Self {
        let initial = ThemeTokens::default_midnight();
        let entry = ThemeHistoryEntry {
            id: format!("theme_{}", Uuid::new_v4().simple()),
            name: initial.name.clone(),
            tokens: initial,
            applied_at: Utc::now().to_rfc3339(),
        };
        Self {
            paths,
            kwin,
            hud_tx,
            history: Mutex::new(vec![entry]),
        }
    }

    /// Returns the currently active theme tokens.
    #[must_use]
    pub fn current_theme(&self) -> ThemeTokens {
        self.history
            .lock()
            .expect("theme history lock")
            .last()
            .map(|e| e.tokens.clone())
            .unwrap_or_else(ThemeTokens::default_midnight)
    }

    /// Returns a snapshot of the complete theme history stack.
    #[must_use]
    pub fn history(&self) -> Vec<ThemeHistoryEntry> {
        self.history.lock().expect("theme history lock").clone()
    }

    /// Parses a flexible `ToolCall::ThemeSet { tokens }` JSON payload into [`ThemeTokens`],
    /// enforces WCAG 2.1 AA (`>= 4.5:1`), pushes to history, and syncs all targets `< 200 ms`.
    pub async fn apply_from_json(
        &self,
        payload: &serde_json::Value,
    ) -> Result<ThemeSyncReport, ThemeError> {
        let mut candidate = if let Ok(full) = serde_json::from_value::<ThemeTokens>(payload.clone()) {
            full
        } else if let Some(preset_name) = payload.as_str() {
            preset_theme(preset_name).ok_or_else(|| {
                ThemeError::InvalidTheme(format!("unknown theme preset '{preset_name}'"))
            })?
        } else if let Some(obj) = payload.as_object() {
            // Support K-Means extraction from inline wallpaper_rgb or wallpaper_path.
            if let Some(arr) = obj.get("wallpaper_rgb").and_then(serde_json::Value::as_array) {
                let mut pixels = Vec::with_capacity(arr.len());
                for item in arr {
                    if let Some(triple) = item.as_array() {
                        if triple.len() == 3 {
                            let r = triple[0].as_u64().unwrap_or(0).min(255) as u8;
                            let g = triple[1].as_u64().unwrap_or(0).min(255) as u8;
                            let b = triple[2].as_u64().unwrap_or(0).min(255) as u8;
                            pixels.push((r, g, b));
                        }
                    }
                }
                let dark = obj
                    .get("dark_mode")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(true);
                let name = obj
                    .get("name")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("Wallpaper Dynamic");
                let wp = obj
                    .get("wallpaper_path")
                    .and_then(serde_json::Value::as_str)
                    .map(ToOwned::to_owned);
                derive_theme_from_wallpaper_pixels(name, &pixels, dark, wp)
            } else if let Some(wp) = obj.get("wallpaper_path").and_then(serde_json::Value::as_str) {
                let dark = obj
                    .get("dark_mode")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(true);
                let name = obj
                    .get("name")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("Wallpaper Dynamic");
                let pixels = load_ppm_rgb_pixels(Path::new(wp))?;
                derive_theme_from_wallpaper_pixels(name, &pixels, dark, Some(wp.to_string()))
            } else {
                let mut base = obj
                    .get("preset")
                    .and_then(serde_json::Value::as_str)
                    .and_then(preset_theme)
                    .unwrap_or_else(|| self.current_theme());

                if let Some(v) = obj.get("name").and_then(serde_json::Value::as_str) {
                    base.name = v.to_string();
                }
                if let Some(v) = obj.get("surface").and_then(serde_json::Value::as_str) {
                    base.surface = v.to_string();
                }
                if let Some(v) = obj.get("surface_alpha").and_then(serde_json::Value::as_f64) {
                    base.surface_alpha = (v as f32).clamp(0.1, 1.0);
                }
                if let Some(v) = obj.get("accent").and_then(serde_json::Value::as_str) {
                    base.accent = v.to_string();
                }
                if let Some(v) = obj.get("accent_soft").and_then(serde_json::Value::as_str) {
                    base.accent_soft = v.to_string();
                }
                if let Some(v) = obj.get("text_primary").and_then(serde_json::Value::as_str) {
                    base.text_primary = v.to_string();
                }
                if let Some(v) = obj.get("text_secondary").and_then(serde_json::Value::as_str) {
                    base.text_secondary = v.to_string();
                }
                if let Some(v) = obj.get("border").and_then(serde_json::Value::as_str) {
                    base.border = v.to_string();
                }
                if let Some(v) = obj.get("blur_radius").and_then(serde_json::Value::as_u64) {
                    base.blur_radius = v as u32;
                }
                if let Some(v) = obj.get("corner_radius").and_then(serde_json::Value::as_u64) {
                    base.corner_radius = v as u32;
                }
                base
            }
        } else {
            return Err(ThemeError::InvalidTheme(
                "ThemeSet expects a ThemeTokens object, partial override map, or preset name"
                    .to_string(),
            ));
        };

        let wcag_report = enforce_wcag_aa(&mut candidate);
        self.apply_verified_theme(candidate, wcag_report, true).await
    }

    /// Applies an explicit [`ThemeTokens`] struct after enforcing WCAG 2.1 AA (`>= 4.5:1`).
    pub async fn apply_theme(&self, mut tokens: ThemeTokens) -> Result<ThemeSyncReport, ThemeError> {
        let wcag_report = enforce_wcag_aa(&mut tokens);
        self.apply_verified_theme(tokens, wcag_report, true).await
    }

    /// Pops the current theme and atomically restores the exact prior theme tokens (`< 200 ms`).
    pub async fn undo_theme(&self) -> Result<ThemeSyncReport, ThemeError> {
        let prior = {
            let mut stack = self.history.lock().expect("theme history lock");
            if stack.len() <= 1 {
                return Err(ThemeError::NothingToUndo);
            }
            stack.pop();
            stack
                .last()
                .expect("stack has at least initial theme")
                .clone()
        };

        let wcag_report = WcagCorrectionReport {
            originally_compliant: prior.tokens.is_wcag_aa_valid(),
            adjusted_fields: Vec::new(),
            final_min_ratio: prior.tokens.wcag_min_ratio,
            final_primary_ratio: prior.tokens.wcag_primary_ratio,
            final_secondary_ratio: prior.tokens.wcag_secondary_ratio,
        };

        self.apply_verified_theme(prior.tokens, wcag_report, false)
            .await
    }

    async fn apply_verified_theme(
        &self,
        tokens: ThemeTokens,
        wcag_report: WcagCorrectionReport,
        push_history: bool,
    ) -> Result<ThemeSyncReport, ThemeError> {
        let start = Instant::now();

        let (entry_id, history_depth) = {
            let mut stack = self.history.lock().expect("theme history lock");
            if push_history {
                let id = format!("theme_{}", Uuid::new_v4().simple());
                stack.push(ThemeHistoryEntry {
                    id: id.clone(),
                    name: tokens.name.clone(),
                    tokens: tokens.clone(),
                    applied_at: Utc::now().to_rfc3339(),
                });
                (id, stack.len())
            } else {
                let id = stack
                    .last()
                    .map(|e| e.id.clone())
                    .unwrap_or_else(|| "theme_initial".to_string());
                (id, stack.len())
            }
        };

        // Render KWin, Qt6 KColorScheme, and GTK4/Flatpak CSS payloads.
        let kwin_cfg = render_kwin_config(&tokens);
        let qt_scheme = render_qt6_color_scheme(&tokens);
        let kdeglobals = render_kdeglobals(&tokens);
        let gtk_css = render_gtk4_css(&tokens);

        // Write all config files atomically in parallel so total sync stays well under 200 ms.
        let (r1, r2, r3, r4, r5) = tokio::join!(
            atomic_write(&self.paths.kwinrc, kwin_cfg.as_bytes()),
            atomic_write(&self.paths.qt_color_scheme, qt_scheme.as_bytes()),
            atomic_write(&self.paths.kdeglobals, kdeglobals.as_bytes()),
            atomic_write(&self.paths.gtk4_css, gtk_css.as_bytes()),
            atomic_write(&self.paths.gtk3_css, gtk_css.as_bytes()),
        );
        r1?;
        r2?;
        r3?;
        r4?;
        r5?;

        #[cfg(target_os = "linux")]
        {
            // Optional KDE Plasma 6 config sync when running on live Arch Linux KWin Minimal.
            let _ = tokio::process::Command::new("kwriteconfig6")
                .args([
                    "--file",
                    "kwinrc",
                    "--group",
                    "Effect-blur",
                    "--key",
                    "BlurStrength",
                    &((tokens.blur_radius / 2).clamp(1, 15)).to_string(),
                ])
                .status()
                .await;
        }

        // Notify KDE KWin via native D-Bus wire protocol (`org.kde.KWin.reconfigure`).
        let mut synced_targets = vec![
            "kwin_config".to_string(),
            "qt6_kcolorscheme".to_string(),
            "gtk4_flatpak_css".to_string(),
        ];
        if self.kwin.reconfigure().await.is_ok() {
            synced_targets.push("kwin_dbus_reconfigure".to_string());
        }

        if let Some(ref tx) = self.hud_tx {
            let _ = tx.send(HudEvent::ThemeUpdated(tokens.clone()));
            synced_targets.push("lirai_hud_event".to_string());
        }

        Ok(ThemeSyncReport {
            entry_id,
            tokens,
            wcag_report,
            synced_targets,
            history_depth,
            latency_ms: start.elapsed().as_millis() as u64,
        })
    }
}

async fn atomic_write(path: &Path, content: &[u8]) -> Result<(), std::io::Error> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            tokio::fs::create_dir_all(parent).await?;
        }
    }
    let tmp = path.with_extension(format!("tmp.{}", Uuid::new_v4().simple()));
    tokio::fs::write(&tmp, content).await?;
    // On Windows `rename` can fail if destination exists; remove prior target cleanly before rename.
    #[cfg(windows)]
    if path.exists() {
        let _ = tokio::fs::remove_file(path).await;
    }
    tokio::fs::rename(&tmp, path).await
}

fn hex_to_rgb_csv(hex: &str) -> String {
    let (r, g, b) = parse_hex_rgb(hex).unwrap_or((16, 20, 31));
    format!("{r},{g},{b}")
}

fn render_kwin_config(t: &ThemeTokens) -> String {
    format!(
        "[Effect-blur]\nBlurStrength={}\nNoiseStrength=2\n\n[org.kde.kdecoration2]\nBorderSize=None\nCornerRadius={}\n\n[WM]\nactiveBackground={}\nactiveForeground={}\n",
        (t.blur_radius / 2).clamp(1, 15),
        t.corner_radius,
        hex_to_rgb_csv(&t.surface),
        hex_to_rgb_csv(&t.text_primary),
    )
}

fn render_qt6_color_scheme(t: &ThemeTokens) -> String {
    format!(
        "[General]\nName={}\nColorScheme=LiraiDynamic\n\n[Colors:Window]\nBackgroundNormal={}\nForegroundNormal={}\nForegroundInactive={}\nDecorationFocus={}\nDecorationHover={}\n\n[Colors:Button]\nBackgroundNormal={}\nForegroundNormal={}\nDecorationFocus={}\n\n[Colors:Selection]\nBackgroundNormal={}\nForegroundNormal={}\n",
        t.name,
        hex_to_rgb_csv(&t.surface),
        hex_to_rgb_csv(&t.text_primary),
        hex_to_rgb_csv(&t.text_secondary),
        hex_to_rgb_csv(&t.accent),
        hex_to_rgb_csv(&t.accent_soft),
        hex_to_rgb_csv(&t.border),
        hex_to_rgb_csv(&t.text_primary),
        hex_to_rgb_csv(&t.accent),
        hex_to_rgb_csv(&t.accent),
        hex_to_rgb_csv(&t.surface),
    )
}

fn render_kdeglobals(t: &ThemeTokens) -> String {
    format!(
        "[General]\nColorScheme=LiraiDynamic\nAccentColor={}\n\n[KDE]\nwidgetStyle=Breeze\n",
        hex_to_rgb_csv(&t.accent)
    )
}

fn render_gtk4_css(t: &ThemeTokens) -> String {
    format!(
        "/* Lirai OS Dynamic Theme: {} (WCAG min {:.2}:1) */\n@define-color window_bg_color {};\n@define-color window_fg_color {};\n@define-color view_bg_color {};\n@define-color view_fg_color {};\n@define-color accent_bg_color {};\n@define-color accent_color {};\n@define-color card_bg_color {};\n@define-color popover_bg_color {};\n@define-color borders {};\n@define-color destructive_color {};\n@define-color success_color {};\n@define-color warning_color {};\nwindow, .background {{ border-radius: {}px; }}\n",
        t.name,
        t.wcag_min_ratio,
        t.surface,
        t.text_primary,
        t.surface,
        t.text_primary,
        t.accent,
        t.accent_soft,
        t.surface,
        t.surface,
        t.border,
        t.danger,
        t.success,
        t.warning,
        t.corner_radius,
    )
}
