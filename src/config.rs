//! Persistent coordinate, tab, & preset storage (~/.config/poe-alt/).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::clipboard::ClipboardLike;
use crate::engine::sleep_interruptible;
use crate::hypr::{HyprLike, Point};
use crate::matcher::MatchMode;
use crate::parser::{CurrencyKind, parse_item};
use crate::uinput::VirtualInputLike;

pub const VALID_TABS: &[&str] = &["sockets", "recipes"];
pub const GUI_TABS: &[&str] = &["sockets", "recipes", "guides", "maps"];
pub const MAX_ROLLS_CHOICES: &[usize] = &[100, 250, 500, 1000, 2000];
pub const DELAY_CHOICES: &[u64] = &[80, 120, 160, 200, 250];

pub fn default_config_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        if let Ok(appdata) = env::var("APPDATA")
            && !appdata.trim().is_empty()
        {
            return PathBuf::from(appdata).join("poe-craft");
        }
        return env::temp_dir().join("poe-craft");
    }
    #[cfg(target_os = "macos")]
    {
        let home = env::var("HOME").unwrap_or_else(|_| "/tmp".into());
        return PathBuf::from(home)
            .join("Library")
            .join("Application Support")
            .join("poe-craft");
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        if let Ok(xdg) = env::var("XDG_CONFIG_HOME")
            && !xdg.trim().is_empty()
        {
            return PathBuf::from(xdg).join("poe-alt");
        }
        let home = env::var("HOME").unwrap_or_else(|_| "/tmp".into());
        PathBuf::from(home).join(".config").join("poe-alt")
    }
}

pub fn default_coords_file() -> PathBuf {
    env::var("POE_ALT_COORDS")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| default_config_dir().join("coords.json"))
}

pub fn default_presets_file() -> PathBuf {
    env::var("POE_ALT_PRESETS")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| default_config_dir().join("presets.json"))
}

pub fn default_recipes_file() -> PathBuf {
    env::var("POE_ALT_RECIPES")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| default_config_dir().join("recipes.json"))
}

pub fn tab_label(tab: &str) -> &'static str {
    match tab {
        "sockets" => "Sockets",
        "craft plans" => "Craft Plans",
        "guides" => "Guides",
        "maps" => "Maps",
        _ => "Craft Plans",
    }
}

pub fn orb_display_name(slot: &str) -> String {
    match slot {
        "alt" => "Orb of Alteration".into(),
        "aug" => "Orb of Augmentation".into(),
        "transmute" => "Orb of Transmutation".into(),
        "regal" => "Regal Orb".into(),
        "annul" => "Orb of Annulment".into(),
        "chaos" => "Chaos Orb".into(),
        "alch" => "Orb of Alchemy".into(),
        "scour" => "Orb of Scouring".into(),
        "exalt" => "Exalted Orb".into(),
        "chance" => "Orb of Chance".into(),
        "chromatic" => "Chromatic Orb".into(),
        "fusing" => "Orb of Fusing".into(),
        "jeweller" => "Jeweller's Orb".into(),
        "divine" => "Divine Orb".into(),
        "blessed" => "Blessed Orb".into(),
        "essence" => "Essence".into(),
        "wisdom" => "Scroll of Wisdom".into(),
        "awakener" => "Awakener's Orb".into(),
        "hunter_exalt" => "Hunter's Exalted Orb".into(),
        "redeemer_exalt" => "Redeemer's Exalted Orb".into(),
        "warlord_exalt" => "Warlord's Exalted Orb".into(),
        "crusader_exalt" => "Crusader's Exalted Orb".into(),
        "dominance" => "Orb of Dominance".into(),
        "veiled" => "Veiled Orb".into(),
        "enkindling" => "Enkindling Orb".into(),
        "eldritch_chaos" => "Eldritch Chaos Orb".into(),
        "eldritch_exalt" => "Eldritch Exalted Orb".into(),
        "eldritch_annul" => "Eldritch Orb of Annulment".into(),
        other => {
            let mut out = String::new();
            for (i, w) in other.split('_').enumerate() {
                if i > 0 {
                    out.push(' ');
                }
                let mut ch = w.chars();
                if let Some(f) = ch.next() {
                    out.extend(f.to_uppercase());
                    out.push_str(ch.as_str());
                }
            }
            out
        }
    }
}

pub fn orb_short_name(slot: &str) -> String {
    match slot {
        "alt" => "Alt".into(),
        "aug" => "Aug".into(),
        "transmute" => "Trans".into(),
        "regal" => "Regal".into(),
        "annul" => "Annul".into(),
        "chaos" => "Chaos".into(),
        "alch" => "Alch".into(),
        "scour" => "Scour".into(),
        "exalt" => "Exalt".into(),
        "chance" => "Chance".into(),
        "chromatic" => "Chrom".into(),
        "fusing" => "Fuse".into(),
        "jeweller" => "Jewel".into(),
        "divine" => "Divine".into(),
        "blessed" => "Bless".into(),
        "essence" => "Ess".into(),
        "wisdom" => "Wisdom".into(),
        "awakener" => "Awak".into(),
        "hunter_exalt" => "HuntEx".into(),
        "redeemer_exalt" => "RedEx".into(),
        "warlord_exalt" => "WarEx".into(),
        "crusader_exalt" => "CrusEx".into(),
        "dominance" => "Dom".into(),
        "veiled" => "Veil".into(),
        "enkindling" => "Enk".into(),
        "eldritch_chaos" => "EldCh".into(),
        "eldritch_exalt" => "EldEx".into(),
        "eldritch_annul" => "EldAn".into(),
        other => orb_display_name(other).chars().take(6).collect(),
    }
}

pub fn required_orb_slots(currency: CurrencyKind) -> Vec<&'static str> {
    match currency {
        CurrencyKind::AlchScour => vec!["scour", "alch"],
        other => vec![other.as_str()],
    }
}

pub fn default_target(currency: CurrencyKind) -> &'static str {
    match currency {
        CurrencyKind::Alt => "^35% increased movement|^30% increased movement",
        CurrencyKind::Chaos => "increased movement speed",
        CurrencyKind::AlchScour => r"Item Quantity: \+(?:[89]\d|1\d\d)%",
        CurrencyKind::Chromatic => "4R 2G",
        CurrencyKind::Fusing => "6L",
        CurrencyKind::Jeweller => "6S",
    }
}

pub fn default_last_targets() -> BTreeMap<String, String> {
    CurrencyKind::ALL
        .iter()
        .map(|&c| (c.as_str().to_string(), default_target(c).to_string()))
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Preset {
    pub name: String,
    pub regex: String,
    #[serde(default)]
    pub mode: MatchMode,
    #[serde(default = "default_preset_currency")]
    pub currency: CurrencyKind,
}

fn default_preset_currency() -> CurrencyKind {
    CurrencyKind::Alt
}

pub fn default_presets() -> Vec<Preset> {
    vec![
        Preset {
            name: "Boots MS (30-35%)".into(),
            regex: "^35% increased movement|^30% increased movement".into(),
            mode: MatchMode::Mods,
            currency: CurrencyKind::Alt,
        },
        Preset {
            name: "Boots MS (35% T1)".into(),
            regex: "^35% increased movement".into(),
            mode: MatchMode::Mods,
            currency: CurrencyKind::Alt,
        },
        Preset {
            name: "Flask: Effect / Movement".into(),
            regex: "increased effect|increased movement speed".into(),
            mode: MatchMode::Mods,
            currency: CurrencyKind::Alt,
        },
    ]
}

#[derive(Debug, Clone)]
pub struct PoePresetsConfig {
    pub active_regex: String,
    pub active_tab: String,
    pub currency: CurrencyKind,
    pub mod_currency: CurrencyKind,
    pub socket_currency: CurrencyKind,
    pub active_recipe_id: String,
    pub mode: MatchMode,
    pub max_rolls: usize,
    pub delay_ms: u64,
    pub include_fractured: bool,
    pub shift_click: bool,
    pub wait_on_insufficient_currency: bool,
    /// Ask for explicit confirmation before irreversible automated steps (bench/harvest crafts).
    pub confirm_irreversible: bool,
    /// PoE trade league name used for "Buy Base" / ROI search links (e.g. "Standard", "Necropolis").
    pub trade_league: String,
    /// Check GitHub Releases for updates on startup / periodically.
    pub auto_check_updates: bool,
    pub last_targets: BTreeMap<String, String>,
    pub recipe_targets: BTreeMap<String, String>,
    pub presets: Vec<Preset>,
    // Bulk map craft (special Map Stash Tab / inventory)
    pub map_source: String, // "stash" | "inventory"
    pub map_selected_tiers: Vec<u8>,
    pub map_unwanted_regex: String,
    pub map_wanted_regex: String,
    pub map_unwanted_mod_ids: Vec<String>,
    pub map_wanted_mod_ids: Vec<String>,
    pub map_unwanted_mode: String, // "or" | "and"
    pub map_wanted_mode: String,   // "and" | "or"
    pub map_currency: CurrencyKind,
    pub map_use_exalt_slam: bool,
    pub map_max_rolls: usize,
    pub map_max_maps: usize,
}

impl Default for PoePresetsConfig {
    fn default() -> Self {
        Self {
            active_regex: default_target(CurrencyKind::Alt).into(),
            active_tab: "recipes".into(),
            currency: CurrencyKind::Alt,
            mod_currency: CurrencyKind::Alt,
            socket_currency: CurrencyKind::Chromatic,
            active_recipe_id: "alt_aug".into(),
            mode: MatchMode::Mods,
            max_rolls: 500,
            delay_ms: 120,
            include_fractured: false,
            shift_click: true,
            wait_on_insufficient_currency: true,
            confirm_irreversible: true,
            trade_league: "Standard".into(),
            auto_check_updates: true,
            last_targets: default_last_targets(),
            recipe_targets: BTreeMap::new(),
            presets: default_presets(),
            map_source: "stash".into(),
            map_selected_tiers: Vec::new(),
            map_unwanted_regex: String::new(),
            map_wanted_regex: String::new(),
            map_unwanted_mod_ids: Vec::new(),
            map_wanted_mod_ids: Vec::new(),
            map_unwanted_mode: "or".into(),
            map_wanted_mode: "and".into(),
            map_currency: CurrencyKind::Chaos,
            map_use_exalt_slam: true,
            map_max_rolls: 60,
            map_max_maps: 0,
        }
    }
}

pub fn load_presets_config(path: &Path) -> PoePresetsConfig {
    let text = match fs::read_to_string(path) {
        Ok(t) => t,
        Err(_) => return PoePresetsConfig::default(),
    };
    let raw: Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(_) => return PoePresetsConfig::default(),
    };
    let Some(obj) = raw.as_object() else {
        return PoePresetsConfig::default();
    };

    let mut currency = obj
        .get("currency")
        .and_then(Value::as_str)
        .and_then(CurrencyKind::parse)
        .unwrap_or(CurrencyKind::Alt);

    let active_tab = obj
        .get("active_tab")
        .and_then(Value::as_str)
        .filter(|t| GUI_TABS.contains(t))
        .map(String::from)
        .unwrap_or_else(|| {
            if currency.is_socket() {
                "sockets".into()
            } else {
                "recipes".into()
            }
        });

    let mod_currency = obj
        .get("mod_currency")
        .and_then(Value::as_str)
        .and_then(CurrencyKind::parse)
        .filter(|c| !c.is_socket())
        .unwrap_or_else(|| {
            if !currency.is_socket() {
                currency
            } else {
                CurrencyKind::Alt
            }
        });

    let socket_currency = obj
        .get("socket_currency")
        .and_then(Value::as_str)
        .and_then(CurrencyKind::parse)
        .filter(|c| c.is_socket())
        .unwrap_or_else(|| {
            if currency.is_socket() {
                currency
            } else {
                CurrencyKind::Chromatic
            }
        });

    if active_tab == "sockets" {
        currency = socket_currency;
    }

    let active_recipe_id = obj
        .get("active_recipe_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("alt_aug")
        .to_string();

    let mode = obj
        .get("mode")
        .and_then(Value::as_str)
        .and_then(MatchMode::parse)
        .unwrap_or(MatchMode::Mods);

    let presets = if let Some(arr) = obj.get("presets").and_then(Value::as_array) {
        let mut out = Vec::new();
        for entry in arr {
            let Some(e) = entry.as_object() else {
                continue;
            };
            let name = e
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            let regex = e
                .get("regex")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            let pmode = e
                .get("mode")
                .and_then(Value::as_str)
                .and_then(MatchMode::parse)
                .unwrap_or(MatchMode::Mods);
            let pcurr = e
                .get("currency")
                .and_then(Value::as_str)
                .and_then(CurrencyKind::parse)
                .unwrap_or(CurrencyKind::Alt);
            if !name.is_empty() && !regex.is_empty() {
                out.push(Preset {
                    name,
                    regex,
                    mode: pmode,
                    currency: pcurr,
                });
            }
        }
        out
    } else {
        default_presets()
    };

    let max_rolls = obj
        .get("max_rolls")
        .and_then(Value::as_u64)
        .map(|n| (n as usize).max(1))
        .unwrap_or(500);

    let delay_ms = obj
        .get("delay_ms")
        .and_then(Value::as_u64)
        .map(|n| n.max(20))
        .unwrap_or(120);

    let mut last_targets = default_last_targets();
    if let Some(map) = obj.get("last_targets").and_then(Value::as_object) {
        for (k, v) in map {
            if CurrencyKind::parse(k).is_some()
                && let Some(s) = v.as_str()
                && !s.trim().is_empty()
            {
                last_targets.insert(k.clone(), s.to_string());
            }
        }
    }

    let mut recipe_targets = BTreeMap::new();
    if let Some(map) = obj.get("recipe_targets").and_then(Value::as_object) {
        for (k, v) in map {
            if let Some(s) = v.as_str() {
                recipe_targets.insert(k.clone(), s.to_string());
            }
        }
    }

    let active_regex = obj
        .get("active_regex")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .or_else(|| last_targets.get(currency.as_str()).cloned())
        .unwrap_or_else(|| default_target(CurrencyKind::Alt).into());

    if active_tab == "sockets" && !active_regex.trim().is_empty() {
        last_targets.insert(currency.as_str().into(), active_regex.clone());
    }

    let include_fractured = obj
        .get("include_fractured")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let shift_click = obj
        .get("shift_click")
        .and_then(Value::as_bool)
        .unwrap_or(true);

    let wait_on_insufficient_currency = obj
        .get("wait_on_insufficient_currency")
        .and_then(Value::as_bool)
        .unwrap_or(true);

    let confirm_irreversible = obj
        .get("confirm_irreversible")
        .and_then(Value::as_bool)
        .unwrap_or(true);

    let trade_league = obj
        .get("trade_league")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Standard")
        .to_string();

    let auto_check_updates = obj
        .get("auto_check_updates")
        .and_then(Value::as_bool)
        .unwrap_or(true);

    let map_source = obj
        .get("map_source")
        .and_then(Value::as_str)
        .map(|s| if s.eq_ignore_ascii_case("inventory") { "inventory".into() } else { "stash".into() })
        .unwrap_or_else(|| "stash".into());
    let mut map_selected_tiers: Vec<u8> = obj
        .get("map_selected_tiers")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_u64().map(|n| n as u8))
                .filter(|t| *t >= MAP_TIER_MIN && *t <= MAP_TIER_MAX)
                .collect()
        })
        .unwrap_or_default();
    map_selected_tiers.sort_unstable();
    map_selected_tiers.dedup();
    let map_unwanted_regex = obj
        .get("map_unwanted_regex")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let map_wanted_regex = obj
        .get("map_wanted_regex")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let map_unwanted_mod_ids: Vec<String> = obj
        .get("map_unwanted_mod_ids")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).filter(|s| !s.is_empty()).collect())
        .unwrap_or_default();
    let map_wanted_mod_ids: Vec<String> = obj
        .get("map_wanted_mod_ids")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).filter(|s| !s.is_empty()).collect())
        .unwrap_or_default();
    let map_unwanted_mode = obj
        .get("map_unwanted_mode")
        .and_then(Value::as_str)
        .map(|s| if s.eq_ignore_ascii_case("and") { "and".to_string() } else { "or".to_string() })
        .unwrap_or_else(|| "or".to_string());
    let map_wanted_mode = obj
        .get("map_wanted_mode")
        .and_then(Value::as_str)
        .map(|s| if s.eq_ignore_ascii_case("or") { "or".to_string() } else { "and".to_string() })
        .unwrap_or_else(|| "and".to_string());
    let map_currency = obj
        .get("map_currency")
        .and_then(Value::as_str)
        .and_then(CurrencyKind::parse)
        .filter(|c| matches!(c, CurrencyKind::Chaos | CurrencyKind::AlchScour))
        .unwrap_or(CurrencyKind::Chaos);
    let map_use_exalt_slam = obj
        .get("map_use_exalt_slam")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let map_max_rolls = obj
        .get("map_max_rolls")
        .and_then(Value::as_u64)
        .map(|n| (n as usize).clamp(1, 5000))
        .unwrap_or(60);
    let map_max_maps = obj
        .get("map_max_maps")
        .and_then(Value::as_u64)
        .map(|n| n as usize)
        .unwrap_or(0);

    PoePresetsConfig {
        active_regex,
        active_tab,
        currency,
        mod_currency,
        socket_currency,
        active_recipe_id,
        mode,
        max_rolls,
        delay_ms,
        include_fractured,
        shift_click,
        wait_on_insufficient_currency,
        confirm_irreversible,
        trade_league,
        auto_check_updates,
        last_targets,
        recipe_targets,
        presets,
        map_source,
        map_selected_tiers,
        map_unwanted_regex,
        map_wanted_regex,
        map_unwanted_mod_ids,
        map_wanted_mod_ids,
        map_unwanted_mode,
        map_wanted_mode,
        map_currency,
        map_use_exalt_slam,
        map_max_rolls,
        map_max_maps,
    }
}

pub fn save_presets_config(cfg: &PoePresetsConfig, path: &Path) -> std::io::Result<()> {
    let mut targets = default_last_targets();
    for (k, v) in &cfg.last_targets {
        targets.insert(k.clone(), v.clone());
    }
    if cfg.active_tab == "sockets" && !cfg.active_regex.trim().is_empty() {
        targets.insert(cfg.currency.as_str().into(), cfg.active_regex.clone());
    }

    let presets_json: Vec<Value> = cfg
        .presets
        .iter()
        .map(|p| {
            json!({
                "name": p.name,
                "regex": p.regex,
                "mode": p.mode.as_str(),
                "currency": p.currency.as_str(),
            })
        })
        .collect();

    let payload = json!({
        "active_regex": cfg.active_regex,
        "active_tab": cfg.active_tab,
        "currency": cfg.currency.as_str(),
        "mod_currency": cfg.mod_currency.as_str(),
        "socket_currency": cfg.socket_currency.as_str(),
        "active_recipe_id": cfg.active_recipe_id,
        "mode": cfg.mode.as_str(),
        "max_rolls": cfg.max_rolls,
        "delay_ms": cfg.delay_ms,
        "include_fractured": cfg.include_fractured,
        "shift_click": cfg.shift_click,
        "wait_on_insufficient_currency": cfg.wait_on_insufficient_currency,
        "confirm_irreversible": cfg.confirm_irreversible,
        "trade_league": cfg.trade_league,
        "auto_check_updates": cfg.auto_check_updates,
        "last_targets": targets,
        "recipe_targets": cfg.recipe_targets,
        "presets": presets_json,
        "map_source": cfg.map_source,
        "map_selected_tiers": cfg.map_selected_tiers,
        "map_unwanted_regex": cfg.map_unwanted_regex,
        "map_wanted_regex": cfg.map_wanted_regex,
        "map_unwanted_mod_ids": cfg.map_unwanted_mod_ids,
        "map_wanted_mod_ids": cfg.map_wanted_mod_ids,
        "map_unwanted_mode": cfg.map_unwanted_mode,
        "map_wanted_mode": cfg.map_wanted_mode,
        "map_currency": cfg.map_currency.as_str(),
        "map_use_exalt_slam": cfg.map_use_exalt_slam,
        "map_max_rolls": cfg.map_max_rolls,
        "map_max_maps": cfg.map_max_maps,
    });

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let text = serde_json::to_string_pretty(&payload).expect("serialize presets") + "\n";
    fs::write(path, text)
}

/// Built-in optional stash tab slots: `(id, label, default_parent_tab)`.
/// Path of Exile's Currency Stash Tab has 3 inner sub-tabs: General, Atlas, and League.
pub const DEFAULT_STASH_TABS: &[(&str, &str, Option<&str>)] = &[
    ("currency", "Currency", None),
    ("currency_general", "Currency → General", Some("currency")),
    ("currency_atlas", "Currency → Atlas", Some("currency")),
    ("currency_league", "Currency → League", Some("currency")),
    ("essence", "Essence", None),
    ("special", "Special / Craft", None),
    ("maps", "Maps", None),
];

pub fn stash_tab_display_name(tab_id: &str) -> String {
    for &(id, label, _) in DEFAULT_STASH_TABS {
        if id == tab_id {
            return label.to_string();
        }
    }
    if tab_id == "currency_exotic" {
        return "Currency → Exotic".into();
    }
    orb_display_name(tab_id)
}

pub fn stash_tab_short_name(tab_id: &str) -> String {
    match tab_id {
        "currency" => "Cur".into(),
        "currency_general" | "general" => "General".into(),
        "currency_atlas" | "atlas" => "Atlas".into(),
        "currency_league" | "league" => "League".into(),
        "currency_exotic" | "exotic" => "Exotic".into(),
        "essence" => "Ess".into(),
        "special" => "Spec".into(),
        "maps" => "Maps".into(),
        other => orb_display_name(other).chars().take(7).collect(),
    }
}

pub fn default_parent_for_stash_tab(tab_id: &str) -> Option<&'static str> {
    if tab_id == "currency_exotic" {
        return Some("currency");
    }
    DEFAULT_STASH_TABS
        .iter()
        .find(|&&(id, _, _)| id == tab_id)
        .and_then(|&(_, _, parent)| parent)
}

pub fn is_atlas_orb(orb: &str) -> bool {
    matches!(
        orb.trim().to_ascii_lowercase().as_str(),
        "awakener"
            | "hunter_exalt"
            | "redeemer_exalt"
            | "warlord_exalt"
            | "crusader_exalt"
            | "dominance"
            | "eldritch_chaos"
            | "eldritch_exalt"
            | "eldritch_annul"
    )
}

pub fn is_league_orb(orb: &str) -> bool {
    matches!(
        orb.trim().to_ascii_lowercase().as_str(),
        "veiled" | "enkindling"
    )
}

/// Optional calibrated stash tab position (supports nested sub-tabs such as Currency → Exotic).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StashTabEntry {
    pub pos: Point,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_tab: Option<String>,
}

/// Calibrated crafting-bench screen points (per hideout profile).
///
/// The bench must be opened manually. `item_slot` is the bench panel's item slot and is copied
/// with `Ctrl+C` to verify the placed item before any panel click. `station` is a legacy raw
/// world-space point kept for backward compatibility; it is loaded and saved but never clicked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BenchPoints {
    pub station: Option<Point>,
    pub item_slot: Option<Point>,
    pub search: Point,
    pub first_result: Point,
    pub craft: Point,
    pub close: Point,
}

pub const MAP_GRID_COLS: usize = 12;
pub const MAP_GRID_ROWS: usize = 6;
pub const INV_GRID_COLS: usize = 12;
pub const INV_GRID_ROWS: usize = 5;
pub const MAP_TIER_MIN: u8 = 1;
pub const MAP_TIER_MAX: u8 = 16;

pub fn map_tier_key(tier: u8) -> String {
    format!("t{tier}")
}

#[derive(Debug, Clone, PartialEq)]
pub struct CoordProfile {
    pub item_pos: Point,
    /// Optional second inventory item position (Donor item for Awakener's Orb / merges).
    pub donor_item_pos: Option<Point>,
    pub currencies: BTreeMap<String, Point>,
    /// Optional calibrated stash tabs (e.g. "currency", "currency_exotic", "essence", "special", or custom).
    pub stash_tabs: BTreeMap<String, StashTabEntry>,
    /// Optional explicit mapping from orb slot key -> stash tab ID (or "none" for inventory/no switch).
    pub orb_tabs: BTreeMap<String, String>,
    /// Optional calibrated crafting-bench points for automated bench crafts.
    pub bench: Option<BenchPoints>,
    /// Optional Horticrafting Station click target (Harvest stage 1: open the station only).
    pub harvest_station: Option<Point>,
    /// Map stash tab tier selector buttons (keys: "t1".."t16").
    pub map_tier_buttons: BTreeMap<String, Point>,
    /// 12x6 map grid calibration corners (special Map Stash Tab subtab).
    pub map_grid_tl: Option<Point>,
    pub map_grid_tr: Option<Point>,
    pub map_grid_bl: Option<Point>,
    /// 12x5 inventory grid calibration corners (for bulk inventory map crafting).
    pub inv_grid_tl: Option<Point>,
    pub inv_grid_tr: Option<Point>,
    pub inv_grid_bl: Option<Point>,
}

impl CoordProfile {
    pub fn new(item_pos: Point, currencies: BTreeMap<String, Point>) -> Self {
        Self {
            item_pos,
            donor_item_pos: None,
            currencies,
            stash_tabs: BTreeMap::new(),
            orb_tabs: BTreeMap::new(),
            bench: None,
            harvest_station: None,
            map_tier_buttons: BTreeMap::new(),
            map_grid_tl: None,
            map_grid_tr: None,
            map_grid_bl: None,
            inv_grid_tl: None,
            inv_grid_tr: None,
            inv_grid_bl: None,
        }
    }

    pub fn get_slot(&self, slot: &str) -> Option<Point> {
        self.currencies.get(slot).copied()
    }

    pub fn has_currency(&self, currency: CurrencyKind) -> bool {
        required_orb_slots(currency)
            .into_iter()
            .all(|s| self.currencies.contains_key(s))
    }

    pub fn missing_slots<'a>(&self, orbs: impl IntoIterator<Item = &'a str>) -> Vec<String> {
        let mut seen = HashSet::new();
        let mut missing = Vec::new();
        for slot in orbs {
            if seen.insert(slot) && !self.currencies.contains_key(slot) {
                missing.push(slot.to_string());
            }
        }
        missing
    }

    pub fn with_slots(&self, slots: &HashMap<String, Point>, item_pos: Option<Point>) -> Self {
        let mut merged = self.currencies.clone();
        for (k, &v) in slots {
            merged.insert(k.clone(), v);
        }
        let mut out = self.clone();
        out.currencies = merged;
        if let Some(p) = item_pos {
            out.item_pos = p;
        }
        out
    }

    pub fn with_map_tier_button(&self, tier: u8, pos: Point) -> Self {
        let mut out = self.clone();
        out.map_tier_buttons.insert(map_tier_key(tier), pos);
        out
    }

    pub fn with_map_grid(&self, tl: Point, tr: Point, bl: Point) -> Self {
        let mut out = self.clone();
        out.map_grid_tl = Some(tl);
        out.map_grid_tr = Some(tr);
        out.map_grid_bl = Some(bl);
        out
    }

    pub fn with_inv_grid(&self, tl: Point, tr: Point, bl: Point) -> Self {
        let mut out = self.clone();
        out.inv_grid_tl = Some(tl);
        out.inv_grid_tr = Some(tr);
        out.inv_grid_bl = Some(bl);
        out
    }

    pub fn map_tier_button(&self, tier: u8) -> Option<Point> {
        self.map_tier_buttons.get(&map_tier_key(tier)).copied()
    }

    pub fn has_map_grid(&self) -> bool {
        self.map_grid_tl.is_some() && self.map_grid_tr.is_some() && self.map_grid_bl.is_some()
    }

    pub fn has_inv_grid(&self) -> bool {
        self.inv_grid_tl.is_some() && self.inv_grid_tr.is_some() && self.inv_grid_bl.is_some()
    }

    pub fn with_bench(&self, bench: BenchPoints) -> Self {
        let mut out = self.clone();
        out.bench = Some(bench);
        out
    }

    pub fn with_harvest_station(&self, station: Point) -> Self {
        let mut out = self.clone();
        out.harvest_station = Some(station);
        out
    }

    pub fn with_inventory_items(&self, target: Option<Point>, donor: Option<Point>) -> Self {
        let mut out = self.clone();
        if let Some(t) = target {
            out.item_pos = t;
        }
        if let Some(d) = donor {
            out.donor_item_pos = Some(d);
        }
        out
    }

    pub fn with_stash_tab(
        &self,
        tab_id: impl Into<String>,
        pos: Point,
        parent_tab: Option<String>,
    ) -> Self {
        let mut out = self.clone();
        out.stash_tabs
            .insert(tab_id.into(), StashTabEntry { pos, parent_tab });
        out
    }

    pub fn without_stash_tab(&self, tab_id: &str) -> Self {
        let mut out = self.clone();
        out.stash_tabs.remove(tab_id);
        out.orb_tabs.retain(|_, v| v != tab_id);
        out
    }

    pub fn with_orb_tab(&self, orb: impl Into<String>, tab_id: Option<String>) -> Self {
        let mut out = self.clone();
        let key = orb.into();
        match tab_id {
            Some(tid) if !tid.is_empty() => {
                out.orb_tabs.insert(key, tid);
            }
            _ => {
                out.orb_tabs.remove(&key);
            }
        }
        out
    }

    /// Resolve which calibrated stash tab ID should be selected before picking up `orb`.
    /// Returns `None` if no applicable stash tab is calibrated or the orb is set to `"none"`.
    pub fn resolve_tab_for_orb<'a>(&'a self, orb: &str) -> Option<&'a str> {
        resolve_tab_for_orb_maps(orb, &self.stash_tabs, &self.orb_tabs)
    }

    /// Return ordered `(tab_id, Point)` clicks needed to navigate to `orb`'s stash tab
    /// (e.g. `[("currency", pt1), ("currency_exotic", pt2)]` for a sub-tab).
    pub fn tab_click_chain_for_orb(&self, orb: &str) -> Vec<(String, Point)> {
        tab_click_chain_for_orb_maps(orb, &self.stash_tabs, &self.orb_tabs)
    }

    pub fn format_for_currency(&self, currency: CurrencyKind) -> String {
        let slots = required_orb_slots(currency);
        if !slots.iter().all(|s| self.currencies.contains_key(*s)) {
            return format!("uncalibrated ({})", currency.short_tag());
        }
        let mut parts: Vec<String> = slots
            .iter()
            .map(|s| {
                let pt = self.currencies[*s];
                format!("{} {},{}", orb_short_name(s), pt.x, pt.y)
            })
            .collect();
        parts.push(format!("Item {},{}", self.item_pos.x, self.item_pos.y));
        parts.join(" · ")
    }

    pub fn format_for_orbs(&self, orbs: &[String]) -> String {
        let mut unique = Vec::new();
        for o in orbs {
            if !unique.contains(o) {
                unique.push(o.clone());
            }
        }
        let missing = self.missing_slots(unique.iter().map(String::as_str));
        if !missing.is_empty() {
            let mut txt = missing
                .iter()
                .take(3)
                .map(|s| orb_short_name(s))
                .collect::<Vec<_>>()
                .join(",");
            if missing.len() > 3 {
                txt.push_str(&format!("+{}", missing.len() - 3));
            }
            return format!("missing: {txt}");
        }
        format!(
            "{} orbs ready · Item {},{}",
            unique.len(),
            self.item_pos.x,
            self.item_pos.y
        )
    }
}

fn parse_point(val: &Value) -> Option<Point> {
    let arr = val.as_array()?;
    if arr.len() != 2 {
        return None;
    }
    let x = arr[0].as_i64()? as i32;
    let y = arr[1].as_i64()? as i32;
    Some(Point { x, y })
}

pub fn load_all_profiles(path: &Path) -> BTreeMap<String, CoordProfile> {
    let text = match fs::read_to_string(path) {
        Ok(t) => t,
        Err(_) => return BTreeMap::new(),
    };
    let raw: Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(_) => return BTreeMap::new(),
    };
    let Some(obj) = raw.as_object() else {
        return BTreeMap::new();
    };

    let mut profiles = BTreeMap::new();
    for (name, entry) in obj {
        let Some(e) = entry.as_object() else {
            continue;
        };
        let Some(item_pt) = e.get("item_pos").and_then(parse_point) else {
            continue;
        };
        let mut currencies = BTreeMap::new();
        if let Some(cur_map) = e.get("currencies").and_then(Value::as_object) {
            for (slot, pt_val) in cur_map {
                if let Some(pt) = parse_point(pt_val) {
                    currencies.insert(slot.clone(), pt);
                }
            }
        }
        if let Some(alt_pt) = e.get("alt_pos").and_then(parse_point) {
            currencies.entry("alt".into()).or_insert(alt_pt);
        }
        let donor_item_pos = e.get("donor_item_pos").and_then(parse_point);
        let bench = e.get("bench").and_then(Value::as_object).and_then(|b| {
            Some(BenchPoints {
                station: b.get("station").and_then(parse_point),
                item_slot: b.get("item_slot").and_then(parse_point),
                search: b.get("search").and_then(parse_point)?,
                first_result: b.get("first_result").and_then(parse_point)?,
                craft: b.get("craft").and_then(parse_point)?,
                close: b.get("close").and_then(parse_point)?,
            })
        });
        let harvest_station = e.get("harvest_station").and_then(parse_point);
        // legacy nav field ignored (auto-navigation removed)
        let _ = e.get("nav");

        let mut stash_tabs = BTreeMap::new();
        if let Some(tab_map) = e.get("stash_tabs").and_then(Value::as_object) {
            for (tid, tv) in tab_map {
                if let Some(pt) = parse_point(tv) {
                    stash_tabs.insert(
                        tid.clone(),
                        StashTabEntry {
                            pos: pt,
                            parent_tab: default_parent_for_stash_tab(tid).map(String::from),
                        },
                    );
                } else if let Some(to) = tv.as_object()
                    && let Some(pt) = to.get("pos").and_then(parse_point)
                {
                    let parent = to
                        .get("parent_tab")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(String::from);
                    stash_tabs.insert(
                        tid.clone(),
                        StashTabEntry {
                            pos: pt,
                            parent_tab: parent,
                        },
                    );
                }
            }
        }

        let mut orb_tabs = BTreeMap::new();
        if let Some(ot_map) = e.get("orb_tabs").and_then(Value::as_object) {
            for (orb, tv) in ot_map {
                if let Some(s) = tv.as_str()
                    && !s.is_empty()
                {
                    orb_tabs.insert(orb.clone(), s.to_string());
                }
            }
        }

        let mut map_tier_buttons = BTreeMap::new();
        if let Some(m) = e.get("map_tier_buttons").and_then(Value::as_object) {
            for (k, v) in m {
                if let Some(pt) = parse_point(v) {
                    map_tier_buttons.insert(k.clone(), pt);
                }
            }
        }
        let map_grid_tl = e.get("map_grid_tl").and_then(parse_point);
        let map_grid_tr = e.get("map_grid_tr").and_then(parse_point);
        let map_grid_bl = e.get("map_grid_bl").and_then(parse_point);
        let inv_grid_tl = e.get("inv_grid_tl").and_then(parse_point);
        let inv_grid_tr = e.get("inv_grid_tr").and_then(parse_point);
        let inv_grid_bl = e.get("inv_grid_bl").and_then(parse_point);

        if currencies.is_empty()
            && stash_tabs.is_empty()
            && donor_item_pos.is_none()
            && bench.is_none()
            && harvest_station.is_none()
            && map_tier_buttons.is_empty()
            && map_grid_tl.is_none()
            && map_grid_tr.is_none()
            && map_grid_bl.is_none()
            && inv_grid_tl.is_none()
            && inv_grid_tr.is_none()
            && inv_grid_bl.is_none()
        {
            continue;
        }
        profiles.insert(
            name.clone(),
            CoordProfile {
                item_pos: item_pt,
                donor_item_pos,
                currencies,
                stash_tabs,
                orb_tabs,
                bench,
                harvest_station,
                map_tier_buttons,
                map_grid_tl,
                map_grid_tr,
                map_grid_bl,
                inv_grid_tl,
                inv_grid_tr,
                inv_grid_bl,
            },
        );
    }
    profiles
}

pub fn load_profile(name: &str, path: &Path) -> Option<CoordProfile> {
    load_all_profiles(path).remove(name)
}

pub fn save_profile(profile: &CoordProfile, name: &str, path: &Path) -> std::io::Result<()> {
    let mut all = load_all_profiles(path);
    all.insert(name.to_string(), profile.clone());
    let mut root = Map::new();
    for (k, v) in all {
        let mut cur_map = Map::new();
        for (slot, pt) in &v.currencies {
            cur_map.insert(slot.clone(), json!([pt.x, pt.y]));
        }
        let mut entry = Map::new();
        entry.insert("item_pos".into(), json!([v.item_pos.x, v.item_pos.y]));
        if let Some(donor) = v.donor_item_pos {
            entry.insert("donor_item_pos".into(), json!([donor.x, donor.y]));
        }
        if let Some(station) = v.harvest_station {
            entry.insert("harvest_station".into(), json!([station.x, station.y]));
        }
        if let Some(b) = v.bench {
            let mut bm = Map::new();
            if let Some(s) = b.station {
                bm.insert("station".into(), json!([s.x, s.y]));
            }
            if let Some(s) = b.item_slot {
                bm.insert("item_slot".into(), json!([s.x, s.y]));
            }
            bm.insert("search".into(), json!([b.search.x, b.search.y]));
            bm.insert(
                "first_result".into(),
                json!([b.first_result.x, b.first_result.y]),
            );
            bm.insert("craft".into(), json!([b.craft.x, b.craft.y]));
            bm.insert("close".into(), json!([b.close.x, b.close.y]));
            entry.insert("bench".into(), Value::Object(bm));
        }
        entry.insert("currencies".into(), Value::Object(cur_map));
        if let Some(alt) = v.currencies.get("alt") {
            entry.insert("alt_pos".into(), json!([alt.x, alt.y]));
        }
        if !v.stash_tabs.is_empty() {
            let mut st_map = Map::new();
            for (tid, te) in &v.stash_tabs {
                let mut obj = Map::new();
                obj.insert("pos".into(), json!([te.pos.x, te.pos.y]));
                if let Some(ref parent) = te.parent_tab {
                    obj.insert("parent_tab".into(), json!(parent));
                }
                st_map.insert(tid.clone(), Value::Object(obj));
            }
            entry.insert("stash_tabs".into(), Value::Object(st_map));
        }
        if !v.orb_tabs.is_empty() {
            let mut ot_map = Map::new();
            for (orb, tid) in &v.orb_tabs {
                ot_map.insert(orb.clone(), json!(tid));
            }
            entry.insert("orb_tabs".into(), Value::Object(ot_map));
        }
        if !v.map_tier_buttons.is_empty() {
            let mut m = Map::new();
            for (k2, pt) in &v.map_tier_buttons {
                m.insert(k2.clone(), json!([pt.x, pt.y]));
            }
            entry.insert("map_tier_buttons".into(), Value::Object(m));
        }
        if let Some(p) = v.map_grid_tl {
            entry.insert("map_grid_tl".into(), json!([p.x, p.y]));
        }
        if let Some(p) = v.map_grid_tr {
            entry.insert("map_grid_tr".into(), json!([p.x, p.y]));
        }
        if let Some(p) = v.map_grid_bl {
            entry.insert("map_grid_bl".into(), json!([p.x, p.y]));
        }
        if let Some(p) = v.inv_grid_tl {
            entry.insert("inv_grid_tl".into(), json!([p.x, p.y]));
        }
        if let Some(p) = v.inv_grid_tr {
            entry.insert("inv_grid_tr".into(), json!([p.x, p.y]));
        }
        if let Some(p) = v.inv_grid_bl {
            entry.insert("inv_grid_bl".into(), json!([p.x, p.y]));
        }
        root.insert(k, Value::Object(entry));
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let text = serde_json::to_string_pretty(&Value::Object(root)).expect("serialize coords") + "\n";
    fs::write(path, text)
}

/// Resolve which calibrated stash tab ID applies to `orb`.
pub fn resolve_tab_for_orb_maps<'a>(
    orb: &str,
    stash_tabs: &'a BTreeMap<String, StashTabEntry>,
    orb_tabs: &'a BTreeMap<String, String>,
) -> Option<&'a str> {
    if stash_tabs.is_empty() {
        return None;
    }
    let key = orb.trim().to_ascii_lowercase();
    if let Some(explicit) = orb_tabs.get(&key) {
        if explicit == "none" {
            return None;
        }
        return stash_tabs.get_key_value(explicit).map(|(k, _)| k.as_str());
    }

    // Smart defaults (only active if that tab is calibrated in `stash_tabs`):
    if key == "essence" {
        if let Some((k, _)) = stash_tabs.get_key_value("essence") {
            return Some(k.as_str());
        }
        return None;
    }
    if is_atlas_orb(&key) {
        for cand in [
            "currency_atlas",
            "atlas",
            "currency_exotic",
            "exotic",
            "special",
            "currency",
        ] {
            if let Some((k, _)) = stash_tabs.get_key_value(cand) {
                return Some(k.as_str());
            }
        }
        return None;
    }
    if is_league_orb(&key) {
        for cand in [
            "currency_league",
            "league",
            "currency_atlas",
            "atlas",
            "currency_exotic",
            "exotic",
            "special",
            "currency",
        ] {
            if let Some((k, _)) = stash_tabs.get_key_value(cand) {
                return Some(k.as_str());
            }
        }
        return None;
    }
    for cand in ["currency_general", "general", "currency"] {
        if let Some((k, _)) = stash_tabs.get_key_value(cand) {
            return Some(k.as_str());
        }
    }
    None
}

/// Build the ordered click chain `(tab_id, Point)` to reach a specific calibrated `target_id`.
pub fn tab_click_chain_for_tab_id(
    target_id: &str,
    stash_tabs: &BTreeMap<String, StashTabEntry>,
) -> Vec<(String, Point)> {
    let Some(entry) = stash_tabs.get(target_id) else {
        return Vec::new();
    };
    let mut chain = Vec::new();
    if let Some(ref parent_id) = entry.parent_tab
        && parent_id != target_id
        && let Some(parent_entry) = stash_tabs.get(parent_id)
    {
        chain.push((parent_id.clone(), parent_entry.pos));
    }
    chain.push((target_id.to_string(), entry.pos));
    chain
}

/// Build the ordered click chain `(tab_id, Point)` to reach `orb`'s calibrated stash tab
/// (clicking parent tab first if the target is a sub-tab like `currency_atlas` / `currency_general` / `currency_league`).
pub fn tab_click_chain_for_orb_maps(
    orb: &str,
    stash_tabs: &BTreeMap<String, StashTabEntry>,
    orb_tabs: &BTreeMap<String, String>,
) -> Vec<(String, Point)> {
    let Some(target_id) = resolve_tab_for_orb_maps(orb, stash_tabs, orb_tabs) else {
        return Vec::new();
    };
    tab_click_chain_for_tab_id(target_id, stash_tabs)
}

/// Check if a PoE `Ctrl+C` clipboard tooltip corresponds to the expected currency `orb` slot.
pub fn currency_tooltip_matches_orb(raw: &str, orb: &str) -> bool {
    let Some(item) = parse_item(raw) else {
        return false;
    };
    let is_currency = item
        .rarity
        .as_deref()
        .is_some_and(|r| r.eq_ignore_ascii_case("currency"));
    if !is_currency {
        return false;
    }
    let name = item.name();
    let lower_name = name.trim().to_ascii_lowercase();
    let key = orb.trim().to_ascii_lowercase();
    if key == "essence" {
        return lower_name.contains("essence of ") || lower_name == "remnant of corruption";
    }
    let expected = orb_display_name(&key).to_ascii_lowercase();
    lower_name == expected
}

/// Stateful stash tab navigator shared by `RecipeEngine` and `WorkflowEngine`.
/// Supports sibling sub-tab switching (`Currency → General ↔ Atlas ↔ League`) without
/// re-clicking the outer parent tab, plus zero-OCR `Ctrl+C` currency discovery & verification.
#[derive(Debug, Clone, Default)]
pub struct StashNavigator {
    active_tab: Option<String>,
    active_parent: Option<String>,
    discovered_orb_tabs: BTreeMap<String, String>,
    pub switch_delay_ms: u64,
    pub hover_settle_ms: u64,
    pub micro_nudge: bool,
}

impl StashNavigator {
    pub fn new(switch_delay_ms: u64, hover_settle_ms: u64, micro_nudge: bool) -> Self {
        Self {
            active_tab: None,
            active_parent: None,
            discovered_orb_tabs: BTreeMap::new(),
            switch_delay_ms,
            hover_settle_ms,
            micro_nudge,
        }
    }

    pub fn active_tab(&self) -> Option<&str> {
        self.active_tab.as_deref()
    }

    pub fn discovered_tab_for_orb(&self, orb: &str) -> Option<&str> {
        self.discovered_orb_tabs
            .get(&orb.trim().to_ascii_lowercase())
            .map(String::as_str)
    }

    /// Clear tracked tab state (e.g. after returning from a manual wait step).
    pub fn reset(&mut self) {
        self.active_tab = None;
        self.active_parent = None;
    }

    /// Switch directly to a specific calibrated `target_id`.
    /// When switching between sibling sub-tabs under the same parent (e.g. `currency_general` →
    /// `currency_atlas` → `currency_league`), skips re-clicking the outer `currency` tab.
    pub fn ensure_tab_id(
        &mut self,
        target_id: &str,
        stash_tabs: &BTreeMap<String, StashTabEntry>,
        hypr: &dyn HyprLike,
        vinput: &dyn VirtualInputLike,
        stop: &AtomicBool,
    ) -> Result<bool, String> {
        let chain = tab_click_chain_for_tab_id(target_id, stash_tabs);
        if chain.is_empty() {
            return Ok(false);
        }
        if self.active_tab.as_deref() == Some(target_id) {
            return Ok(false);
        }

        for (idx, (tid, pt)) in chain.iter().enumerate() {
            if idx == 0
                && chain.len() > 1
                && (self.active_tab.as_deref() == Some(tid.as_str())
                    || self.active_parent.as_deref() == Some(tid.as_str()))
            {
                continue;
            }
            hypr.move_cursor(*pt)?;
            if self.micro_nudge {
                vinput.micro_nudge();
            }
            if sleep_interruptible(Duration::from_millis(self.hover_settle_ms), stop) {
                return Ok(true);
            }
            vinput.left_click();
            if sleep_interruptible(Duration::from_millis(self.switch_delay_ms), stop) {
                return Ok(true);
            }
            self.active_tab = Some(tid.clone());
            self.active_parent = stash_tabs
                .get(tid)
                .and_then(|e| e.parent_tab.clone())
                .or_else(|| Some(tid.clone()));
        }
        Ok(false)
    }

    /// Ensure the calibrated stash tab for `orb` is active (honoring any previously discovered tab).
    /// Returns `Ok(true)` if aborted via `stop`, `Ok(false)` otherwise.
    pub fn ensure_tab_for_orb(
        &mut self,
        orb: &str,
        stash_tabs: &BTreeMap<String, StashTabEntry>,
        orb_tabs: &BTreeMap<String, String>,
        hypr: &dyn HyprLike,
        vinput: &dyn VirtualInputLike,
        stop: &AtomicBool,
    ) -> Result<bool, String> {
        let key = orb.trim().to_ascii_lowercase();
        let discovered = self
            .discovered_orb_tabs
            .get(&key)
            .filter(|tid| stash_tabs.contains_key(*tid))
            .map(String::as_str);
        let default = resolve_tab_for_orb_maps(&key, stash_tabs, orb_tabs);
        let target_id = match (discovered, default) {
            (Some(d), Some(def)) => {
                let d_is_special = matches!(d, "currency_atlas" | "atlas" | "currency_league" | "league" | "currency_exotic" | "exotic");
                let def_is_general = matches!(def, "currency_general" | "general" | "currency");
                let orb_is_general = !is_atlas_orb(&key) && !is_league_orb(&key) && key != "essence";
                if orb_is_general && def_is_general && d_is_special {
                    Some(def)
                } else {
                    Some(d)
                }
            }
            (Some(d), None) => Some(d),
            (None, Some(def)) => Some(def),
            (None, None) => None,
        };
        let Some(tid) = target_id else {
            return Ok(false);
        };
        let tid = tid.to_string();
        self.ensure_tab_id(&tid, stash_tabs, hypr, vinput, stop)
    }

    /// Structured error distinguishing an empty/missing currency slot (`Insufficient`) from
    /// an OS/IPC cursor failure (`Transport`).
    #[allow(clippy::too_many_arguments)]
    pub fn verify_orb_with_kind(
        &mut self,
        orb: &str,
        orb_pos: Point,
        stash_tabs: &BTreeMap<String, StashTabEntry>,
        hypr: &dyn HyprLike,
        vinput: &dyn VirtualInputLike,
        clipboard: &dyn ClipboardLike,
        copy_timeout_ms: u64,
        stop: &AtomicBool,
    ) -> Result<bool, OrbVerifyError> {
        let micro_nudge = self.micro_nudge;
        let hover_settle_ms = self.hover_settle_ms;
        let orb_has_stock = |raw: &str| -> bool {
            currency_tooltip_matches_orb(raw, orb)
                && parse_item(raw).and_then(|i| i.stack_size) != Some(0)
        };
        let copy_slot =
            || -> Result<Option<String>, OrbVerifyError> {
                hypr.move_cursor(orb_pos)
                    .map_err(OrbVerifyError::Transport)?;
                if micro_nudge {
                    vinput.micro_nudge();
                }
                if sleep_interruptible(Duration::from_millis(hover_settle_ms), stop) {
                    return Err(OrbVerifyError::Transport("Stopped by user".into()));
                }
                Ok(clipboard.copy_with_sentinel(
                    &|| vinput.press_ctrl_c(false),
                    copy_timeout_ms,
                    15,
                    8,
                ))
            };

        let first_raw = match copy_slot() {
            Ok(r) => r,
            Err(_) if stop.load(std::sync::atomic::Ordering::Relaxed) => return Ok(true),
            Err(e) => return Err(e),
        };
        if let Some(ref raw) = first_raw
            && orb_has_stock(raw)
        {
            if let Some(ref cur_tab) = self.active_tab {
                self.discovered_orb_tabs
                    .insert(orb.trim().to_ascii_lowercase(), cur_tab.clone());
            }
            return Ok(false);
        }

        // Not found on the current tab — probe other calibrated stash tabs to auto-discover!
        let mut tried: HashSet<String> = HashSet::new();
        if let Some(ref cur) = self.active_tab {
            tried.insert(cur.clone());
        }

        let priority = [
            "currency_general",
            "general",
            "currency_atlas",
            "atlas",
            "currency_league",
            "league",
            "currency_exotic",
            "exotic",
            "essence",
            "special",
            "currency",
        ];
        let mut candidates: Vec<String> = Vec::new();
        for p in priority {
            if stash_tabs.contains_key(p) && !tried.contains(p) {
                candidates.push(p.to_string());
            }
        }
        for k in stash_tabs.keys() {
            if !tried.contains(k) && !candidates.contains(k) {
                candidates.push(k.clone());
            }
        }

        for cand in candidates {
            if self
                .ensure_tab_id(&cand, stash_tabs, hypr, vinput, stop)
                .map_err(OrbVerifyError::Transport)?
            {
                return Ok(true);
            }
            let probe_raw = match copy_slot() {
                Ok(r) => r,
                Err(_) if stop.load(std::sync::atomic::Ordering::Relaxed) => return Ok(true),
                Err(e) => return Err(e),
            };
            if let Some(ref raw) = probe_raw
                && orb_has_stock(raw)
            {
                self.discovered_orb_tabs
                    .insert(orb.trim().to_ascii_lowercase(), cand);
                return Ok(false);
            }
        }

        let found_desc = first_raw
            .as_deref()
            .and_then(parse_item)
            .map(|i| {
                let stack = i
                    .stack_size
                    .map(|n| format!(", stack {n}"))
                    .unwrap_or_default();
                format!("'{}'{stack}", i.name())
            })
            .unwrap_or_else(|| "empty slot / no item tooltip".into());
        let active_tab = self
            .active_tab
            .as_deref()
            .map(stash_tab_display_name)
            .unwrap_or_else(|| "unknown".into());
        let hint = if is_atlas_orb(orb) {
            "Calibrate/check 'Currency → Atlas' sub-tab and orb position, or restock."
        } else if is_league_orb(orb) {
            "Calibrate/check 'Currency → League' sub-tab and orb position, or restock."
        } else {
            "Check the active currency sub-tab and orb coordinates, or restock."
        };
        Err(OrbVerifyError::Insufficient {
            orb: orb.trim().to_ascii_lowercase(),
            message: format!(
                "Insufficient currency: expected {} at ({}, {}) but found {found_desc}. Active tab: {active_tab}. {hint}",
                orb_display_name(orb),
                orb_pos.x,
                orb_pos.y
            ),
        })
    }

    /// Hover `orb_pos`, copy its PoE tooltip (`Ctrl+C`), and verify it matches `orb`.
    /// If the current tab has empty space or a different currency at `orb_pos`, automatically
    /// probes all other calibrated stash tabs (`Atlas`, `League`, `General`, `Exotic`, `Special`,
    /// etc.) to discover which tab holds `orb`, caches it, and stops safely if never found.
    /// Returns `Ok(true)` if aborted via `stop`, `Ok(false)` if verified/discovered.
    #[allow(clippy::too_many_arguments)]
    pub fn verify_and_discover_orb_on_tabs(
        &mut self,
        orb: &str,
        orb_pos: Point,
        stash_tabs: &BTreeMap<String, StashTabEntry>,
        hypr: &dyn HyprLike,
        vinput: &dyn VirtualInputLike,
        clipboard: &dyn ClipboardLike,
        copy_timeout_ms: u64,
        stop: &AtomicBool,
    ) -> Result<bool, String> {
        self.verify_orb_with_kind(
            orb,
            orb_pos,
            stash_tabs,
            hypr,
            vinput,
            clipboard,
            copy_timeout_ms,
            stop,
        )
        .map_err(|e| e.to_string())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OrbVerifyError {
    Insufficient { orb: String, message: String },
    Transport(String),
}

impl std::fmt::Display for OrbVerifyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Insufficient { message, .. } => f.write_str(message),
            Self::Transport(msg) => f.write_str(msg),
        }
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn tmp(name: &str) -> std::path::PathBuf {
        let mut p = std::env::temp_dir();
        p.push(format!("poe_craft_test_{}_{}", name, std::process::id()));
        p
    }

    #[test]
    fn profile_roundtrip_preserves_chromatic_and_slots() {
        let mut currencies = BTreeMap::new();
        currencies.insert("chromatic".into(), Point { x: 817, y: 445 });
        currencies.insert("alc".into(), Point { x: 100, y: 200 });
        let mut profile = CoordProfile::new(Point { x: 10, y: 20 }, currencies);
        profile.stash_tabs.insert(
            "currency_general".into(),
            StashTabEntry {
                pos: Point { x: 1, y: 2 },
                parent_tab: Some("currency".into()),
            },
        );

        let path = tmp("coords_roundtrip.json");
        let _ = std::fs::remove_file(&path);
        save_profile(&profile, "default", &path).unwrap();
        let loaded = load_profile("default", &path).unwrap();
        let _ = std::fs::remove_file(&path);

        assert_eq!(loaded.get_slot("chromatic"), Some(Point { x: 817, y: 445 }));
        assert_eq!(loaded.get_slot("alc"), Some(Point { x: 100, y: 200 }));
        assert_eq!(loaded.item_pos, Point { x: 10, y: 20 });
        assert!(loaded.stash_tabs.contains_key("currency_general"));
    }
}
