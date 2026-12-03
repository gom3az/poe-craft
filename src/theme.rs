//! Standalone OLED Dark + Emerald & Amber theme with optional `POE_CRAFT_THEME_FILE` override.

use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

pub type Rgb = (u8, u8, u8);

pub const RESET: &str = "\x1b[0m";
pub const BOLD: &str = "\x1b[1m";
pub const REV: &str = "\x1b[7m";

pub fn fg(rgb: Rgb) -> String {
    format!("\x1b[38;2;{};{};{}m", rgb.0, rgb.1, rgb.2)
}

pub fn bg(rgb: Rgb) -> String {
    format!("\x1b[48;2;{};{};{}m", rgb.0, rgb.1, rgb.2)
}

fn parse_hex(val: &str) -> Option<Rgb> {
    let s = val.trim().trim_start_matches('#');
    let s = if s.len() == 8 { &s[..6] } else { s };
    if s.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&s[0..2], 16).ok()?;
    let g = u8::from_str_radix(&s[2..4], 16).ok()?;
    let b = u8::from_str_radix(&s[4..6], 16).ok()?;
    Some((r, g, b))
}

fn load_raw_colors(path: &Path) -> HashMap<String, Rgb> {
    let Ok(text) = fs::read_to_string(path) else {
        return HashMap::new();
    };
    let mut colors = HashMap::new();
    if path.extension().and_then(|e| e.to_str()) == Some("json") {
        let Ok(doc) = serde_json::from_str::<Value>(&text) else {
            return colors;
        };
        if let Some(raw) = doc.get("colors").and_then(Value::as_object) {
            for (k, v) in raw {
                if let Some(rgb) = v.as_str().and_then(parse_hex) {
                    colors.insert(k.clone(), rgb);
                }
            }
        }
    } else {
        for line in text.lines() {
            let s = line.trim();
            let Some(rest) = s.strip_prefix("@define-color ") else {
                continue;
            };
            let rest = rest.trim_end_matches(';').trim();
            let mut parts = rest.splitn(2, char::is_whitespace);
            if let (Some(k), Some(v)) = (parts.next(), parts.next())
                && let Some(rgb) = parse_hex(v)
            {
                colors.insert(k.to_string(), rgb);
            }
        }
    }
    colors
}

#[derive(Debug, Clone, Copy)]
pub struct HudTheme {
    pub bg: Rgb,
    pub header_bg: Rgb,
    pub extreme_bg: Rgb,
    pub surface_edit: Rgb,
    pub surface_hi: Rgb,
    pub border: Rgb,
    pub border_hi: Rgb,
    pub primary: Rgb,
    pub secondary: Rgb,
    pub tertiary: Rgb,
    pub warning: Rgb,
    pub elevated: Rgb,
    pub error: Rgb,
    pub text: Rgb,
    pub muted: Rgb,
}

impl Default for HudTheme {
    fn default() -> Self {
        // Deep OLED obsidian surfaces + crisp slate borders + emerald & amber accents
        Self {
            bg: (12, 13, 16),           // #0C0D10 — OLED canvas
            header_bg: (18, 20, 24),    // #121418 — top/bottom bars
            extreme_bg: (9, 10, 12),    // #090A0C — sunken text inputs
            surface_edit: (23, 26, 32), // #171A20 — cards, banners, neutral buttons
            surface_hi: (32, 37, 46),   // #20252E — selected rows & hover fills
            border: (38, 43, 53),       // #262B35 — crisp subtle 1px dividers
            border_hi: (56, 64, 78),    // #38404E — hover stroke & scroll handle
            primary: (52, 211, 153),    // #34D399 — emerald accent & active state
            secondary: (74, 222, 128),  // #4ADE80 — bright emerald success / Hit / Want
            tertiary: (94, 194, 198),   // #5EC2C6 — muted teal info / Suffix / Rolling
            warning: (245, 176, 65),    // #F5B041 — warm amber highlight / warning
            elevated: (251, 191, 36),   // #FBBF24 — gold-amber elevated tag
            error: (239, 107, 115),     // #EF6B73 — coral crimson error / Exclude
            text: (232, 236, 241),      // #E8ECF1 — crisp high-contrast off-white
            muted: (127, 138, 154),     // #7F8A9A — neutral slate metadata
        }
    }
}

/// Loads the standalone built-in OLED Emerald & Amber theme by default.
/// Set `POE_CRAFT_THEME_FILE` to override individual tokens from a JSON or CSS theme file.
pub fn load_theme() -> HudTheme {
    let base = HudTheme::default();
    let Some(env_file) = env::var("POE_CRAFT_THEME_FILE")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        return base;
    };

    let raw = load_raw_colors(&PathBuf::from(env_file));
    if raw.is_empty() {
        return base;
    }

    let pick = |keys: &[&str], default: Rgb| -> Rgb {
        for &k in keys {
            if let Some(&rgb) = raw.get(k) {
                return rgb;
            }
        }
        default
    };

    HudTheme {
        bg: pick(&["bg", "background", "surface", "base"], base.bg),
        header_bg: pick(
            &["header_bg", "surface_container_low", "mantle"],
            base.header_bg,
        ),
        extreme_bg: pick(
            &["extreme_bg", "surface_container_lowest", "crust"],
            base.extreme_bg,
        ),
        surface_edit: pick(
            &["surface_edit", "surface_container", "surface0", "card"],
            base.surface_edit,
        ),
        surface_hi: pick(
            &["surface_hi", "surface_container_high", "surface1"],
            base.surface_hi,
        ),
        border: pick(&["border", "outline_variant", "surface2"], base.border),
        border_hi: pick(&["border_hi", "outline", "overlay0"], base.border_hi),
        primary: pick(&["primary", "accent", "emerald", "green"], base.primary),
        secondary: pick(&["secondary", "success", "active", "green"], base.secondary),
        tertiary: pick(&["tertiary", "teal", "cyan", "info"], base.tertiary),
        warning: pick(&["warning", "amber", "yellow", "peach"], base.warning),
        elevated: pick(&["elevated", "gold", "amber", "warning"], base.elevated),
        error: pick(&["error", "red", "crimson", "danger"], base.error),
        text: pick(&["on_surface", "text", "foreground", "fg"], base.text),
        muted: pick(
            &["on_surface_variant", "muted", "subtext0", "overlay1"],
            base.muted,
        ),
    }
}
