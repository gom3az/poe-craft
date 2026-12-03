//! Persistent coordinate, tab, & preset storage (~/.config/poe-alt/).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::hypr::Point;
use crate::matcher::MatchMode;
use crate::parser::CurrencyKind;

pub const VALID_TABS: &[&str] = &["mods", "sockets", "recipes"];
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
        "mods" => "Mods",
        "sockets" => "Sockets",
        "recipes" => "Recipes",
        _ => "Mods",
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
    pub last_targets: BTreeMap<String, String>,
    pub recipe_targets: BTreeMap<String, String>,
    pub presets: Vec<Preset>,
}

impl Default for PoePresetsConfig {
    fn default() -> Self {
        Self {
            active_regex: default_target(CurrencyKind::Alt).into(),
            active_tab: "mods".into(),
            currency: CurrencyKind::Alt,
            mod_currency: CurrencyKind::Alt,
            socket_currency: CurrencyKind::Chromatic,
            active_recipe_id: "alt_aug".into(),
            mode: MatchMode::Mods,
            max_rolls: 500,
            delay_ms: 120,
            include_fractured: false,
            last_targets: default_last_targets(),
            recipe_targets: BTreeMap::new(),
            presets: default_presets(),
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
        .filter(|t| VALID_TABS.contains(t))
        .map(String::from)
        .unwrap_or_else(|| {
            if currency.is_socket() {
                "sockets".into()
            } else {
                "mods".into()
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

    if active_tab == "mods" {
        currency = mod_currency;
    } else if active_tab == "sockets" {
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

    if (active_tab == "mods" || active_tab == "sockets") && !active_regex.trim().is_empty() {
        last_targets.insert(currency.as_str().into(), active_regex.clone());
    }

    let include_fractured = obj
        .get("include_fractured")
        .and_then(Value::as_bool)
        .unwrap_or(false);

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
        last_targets,
        recipe_targets,
        presets,
    }
}

pub fn save_presets_config(cfg: &PoePresetsConfig, path: &Path) -> std::io::Result<()> {
    let mut targets = default_last_targets();
    for (k, v) in &cfg.last_targets {
        targets.insert(k.clone(), v.clone());
    }
    if (cfg.active_tab == "mods" || cfg.active_tab == "sockets")
        && !cfg.active_regex.trim().is_empty()
    {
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
        "last_targets": targets,
        "recipe_targets": cfg.recipe_targets,
        "presets": presets_json,
    });

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let text = serde_json::to_string_pretty(&payload).expect("serialize presets") + "\n";
    fs::write(path, text)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoordProfile {
    pub item_pos: Point,
    pub currencies: BTreeMap<String, Point>,
}

impl CoordProfile {
    pub fn new(item_pos: Point, currencies: BTreeMap<String, Point>) -> Self {
        Self {
            item_pos,
            currencies,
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
        Self {
            item_pos: item_pos.unwrap_or(self.item_pos),
            currencies: merged,
        }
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
        if currencies.is_empty() {
            continue;
        }
        profiles.insert(name.clone(), CoordProfile::new(item_pt, currencies));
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
        entry.insert("currencies".into(), Value::Object(cur_map));
        if let Some(alt) = v.currencies.get("alt") {
            entry.insert("alt_pos".into(), json!([alt.x, alt.y]));
        }
        root.insert(k, Value::Object(entry));
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let text = serde_json::to_string_pretty(&Value::Object(root)).expect("serialize coords") + "\n";
    fs::write(path, text)
}
