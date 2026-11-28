use serde::{Deserialize, Serialize};

/// Minimum WCAG 2.1 Level AA normal-text contrast ratio required by Lirai OS (Section 3 & Step 5).
pub const WCAG_AA_MIN_RATIO: f32 = 4.5;

/// Atomic theme tokens synchronized across KWin, `lirai-hud`, Qt6 `KColorScheme`, and GTK4 `< 200 ms`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ThemeTokens {
    pub name: String,
    /// Primary background surface hex color (`#RRGGBB`).
    pub surface: String,
    /// Glass translucency alpha (`0.0..=1.0`).
    pub surface_alpha: f32,
    /// Primary accent hex color (`#RRGGBB`).
    pub accent: String,
    /// Soft/muted accent hex color (`#RRGGBB`).
    pub accent_soft: String,
    /// Primary foreground text hex color (`#RRGGBB`).
    pub text_primary: String,
    /// Secondary foreground text hex color (`#RRGGBB`).
    pub text_secondary: String,
    /// Glass border stroke hex color (`#RRGGBB`).
    pub border: String,
    /// Danger / alert hex color (`#RRGGBB`).
    pub danger: String,
    /// Success / healthy hex color (`#RRGGBB`).
    pub success: String,
    /// Warning / caution hex color (`#RRGGBB`).
    pub warning: String,
    /// KWin blur radius in pixels.
    pub blur_radius: u32,
    /// Panel corner radius in pixels.
    pub corner_radius: u32,
    /// Optional wallpaper source path used for palette extraction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wallpaper_path: Option<String>,
    /// Minimum computed WCAG 2.1 contrast ratio across audited foreground/surface pairs.
    pub wcag_min_ratio: f32,
    /// Primary text (`text_primary`) vs `surface` WCAG 2.1 contrast ratio.
    pub wcag_primary_ratio: f32,
    /// Secondary text (`text_secondary`) vs `surface` WCAG 2.1 contrast ratio.
    pub wcag_secondary_ratio: f32,
    /// True when `wcag_min_ratio >= WCAG_AA_MIN_RATIO` (`4.5:1`).
    pub wcag_aa_compliant: bool,
}

impl Default for ThemeTokens {
    fn default() -> Self {
        Self::default_midnight()
    }
}

impl ThemeTokens {
    /// Default high-contrast Lirai Midnight Glass theme (WCAG AA/AAA compliant).
    #[must_use]
    pub fn default_midnight() -> Self {
        let mut tokens = Self {
            name: "Lirai Midnight".to_string(),
            surface: "#10141F".to_string(),
            surface_alpha: 0.80,
            accent: "#60A5FA".to_string(),
            accent_soft: "#93C5FD".to_string(),
            text_primary: "#F4F7FF".to_string(),
            text_secondary: "#B8C4DD".to_string(),
            border: "#2A344B".to_string(),
            danger: "#FF6B7F".to_string(),
            success: "#4ADE80".to_string(),
            warning: "#FACC15".to_string(),
            blur_radius: 24,
            corner_radius: 14,
            wallpaper_path: None,
            wcag_min_ratio: 0.0,
            wcag_primary_ratio: 0.0,
            wcag_secondary_ratio: 0.0,
            wcag_aa_compliant: false,
        };
        tokens.recompute_wcag();
        tokens
    }

    /// Recomputes `wcag_primary_ratio`, `wcag_secondary_ratio`, `wcag_min_ratio`,
    /// and `wcag_aa_compliant` from the current hex colors.
    ///
    /// Returns `true` if all colors parsed cleanly and satisfy WCAG AA (`>= 4.5:1`).
    pub fn recompute_wcag(&mut self) -> bool {
        let primary = wcag_contrast_ratio(&self.text_primary, &self.surface).unwrap_or(0.0);
        let secondary = wcag_contrast_ratio(&self.text_secondary, &self.surface).unwrap_or(0.0);
        let accent = wcag_contrast_ratio(&self.accent, &self.surface).unwrap_or(0.0);

        self.wcag_primary_ratio = round_2(primary);
        self.wcag_secondary_ratio = round_2(secondary);
        let min_ratio = primary.min(secondary).min(accent);
        self.wcag_min_ratio = round_2(min_ratio);
        self.wcag_aa_compliant = min_ratio >= WCAG_AA_MIN_RATIO;
        self.wcag_aa_compliant
    }

    /// Validates that the primary and secondary text colors and accent pass WCAG AA (`>= 4.5:1`).
    #[must_use]
    pub fn is_wcag_aa_valid(&self) -> bool {
        let Some(primary) = wcag_contrast_ratio(&self.text_primary, &self.surface) else {
            return false;
        };
        let Some(secondary) = wcag_contrast_ratio(&self.text_secondary, &self.surface) else {
            return false;
        };
        let Some(accent) = wcag_contrast_ratio(&self.accent, &self.surface) else {
            return false;
        };
        primary >= WCAG_AA_MIN_RATIO
            && secondary >= WCAG_AA_MIN_RATIO
            && accent >= WCAG_AA_MIN_RATIO
    }
}

/// Parses a `#RRGGBB` (or `RRGGBB`) hex string into RGB byte components.
#[must_use]
pub fn parse_hex_rgb(hex: &str) -> Option<(u8, u8, u8)> {
    let trimmed = hex.trim().strip_prefix('#').unwrap_or(hex.trim());
    if trimmed.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&trimmed[0..2], 16).ok()?;
    let g = u8::from_str_radix(&trimmed[2..4], 16).ok()?;
    let b = u8::from_str_radix(&trimmed[4..6], 16).ok()?;
    Some((r, g, b))
}

/// Computes the WCAG 2.1 relative luminance for an sRGB color.
#[must_use]
pub fn relative_luminance(r: u8, g: u8, b: u8) -> f32 {
    fn channel(v: u8) -> f32 {
        let s = f32::from(v) / 255.0;
        if s <= 0.03928 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    }
    0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b)
}

/// Computes the WCAG 2.1 contrast ratio (`1.0..=21.0`) between two `#RRGGBB` colors.
#[must_use]
pub fn wcag_contrast_ratio(fg_hex: &str, bg_hex: &str) -> Option<f32> {
    let (fr, fg, fb) = parse_hex_rgb(fg_hex)?;
    let (br, bg, bb) = parse_hex_rgb(bg_hex)?;
    let l1 = relative_luminance(fr, fg, fb);
    let l2 = relative_luminance(br, bg, bb);
    let (lighter, darker) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
    Some((lighter + 0.05) / (darker + 0.05))
}

fn round_2(v: f32) -> f32 {
    (v * 100.0).round() / 100.0
}
