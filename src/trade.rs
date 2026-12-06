use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{json, Value};

use crate::config::default_config_dir;
use crate::recipe_builder::{BuilderSpec, MatchLogic, ModRole};

/// Percent-encode a string for use as a URL query parameter value (RFC 3986 unreserved kept).
pub fn url_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            b' ' => out.push_str("%20"),
            _ => {
                out.push('%');
                out.push(hex_upper((b >> 4) & 0xF));
                out.push(hex_upper(b & 0xF));
            }
        }
    }
    out
}

fn hex_upper(n: u8) -> char {
    match n {
        0..=9 => (b'0' + n) as char,
        10..=15 => (b'A' + (n - 10)) as char,
        _ => '0',
    }
}

pub fn normalize_league(league: &str) -> String {
    let trimmed = league.trim();
    if trimmed.is_empty() {
        "Standard".to_string()
    } else {
        trimmed.to_string()
    }
}

pub fn poe_trade_search_base(league: &str) -> String {
    format!(
        "https://www.pathofexile.com/trade/search/{}",
        url_encode(&normalize_league(league))
    )
}

/// Build a PoE trade query JSON for buying a specific base type.
pub fn build_buy_base_query(base_name: &str, ilvl: Option<u32>) -> Value {
    let mut q = json!({
        "status": { "option": "securable" },
        "type": base_name.trim(),
        "stats": [{ "type": "and", "filters": [] }]
    });
    if let Some(ilvl) = ilvl {
        q["filters"] = json!({
            "misc_filters": { "filters": { "ilvl": { "min": ilvl } } },
            "type_filters": { "filters": { "rarity": { "option": "nonunique" } } }
        });
    } else {
        q["filters"] = json!({
            "type_filters": { "filters": { "rarity": { "option": "nonunique" } } }
        });
    }
    json!({ "query": q, "sort": { "price": "asc" } })
}

/// Build a trade URL for the given league and query object.
pub fn trade_search_url(league: &str, query: &Value) -> String {
    let q = serde_json::to_string(query).unwrap_or_else(|_| "{}".to_string());
    format!("{}?q={}", poe_trade_search_base(league), url_encode(&q))
}

/// Build a "buy base" trade URL.
pub fn buy_base_trade_url(league: &str, base_name: &str, ilvl: Option<u32>) -> String {
    trade_search_url(league, &build_buy_base_query(base_name, ilvl))
}

/// Best-effort: extract a plain-text mod phrase from a builder mod regex/label for trade stat matching.
pub fn human_mod_text(label: &str, regex: &str) -> String {
    let l = label.trim();
    if !l.is_empty() {
        return l.to_string();
    }
    let s = regex.trim();
    let s = s.strip_prefix("\\A").unwrap_or(s);
    let s = s.strip_suffix("\\z").unwrap_or(s);
    s.replace("\\d+(?:\\.\\d+)?(?:\\([^)]*\\))?", "#")
        .replace("\\s+", " ")
        .replace("\\.", ".")
        .replace("\\+", "+")
        .replace("\\-", "-")
        .replace("\\%", "%")
        .replace('[', "")
        .replace(']', "")
        .replace('^', "")
        .replace('$', "")
        .trim()
        .to_string()
}

#[derive(Debug, Clone)]
pub struct TradeModFilter {
    /// Trade stat id, e.g. "explicit.stat_123"
    pub id: String,
    /// Human label for status/debug.
    pub text: String,
    pub min: Option<f64>,
    pub max: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct TradeQueryBuild {
    pub url: String,
    pub mapped_mods: Vec<String>,
    pub unmapped_mods: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct RoiModQuery {
    pub label: String,
    pub regex: String,
}

/// Build a best-effort ROI trade query from an explicit desired-output mod list.
pub fn build_roi_trade_url_from_mods<F>(
    league: &str,
    base_name: Option<&str>,
    ilvl: Option<u32>,
    mods: &[RoiModQuery],
    mut stat_id_resolver: F,
) -> TradeQueryBuild
where
    F: FnMut(&str, &str) -> Option<TradeModFilter>,
{
    let mut mapped: Vec<String> = Vec::new();
    let mut unmapped: Vec<String> = Vec::new();
    let mut filters: Vec<Value> = Vec::new();

    for m in mods {
        let text = human_mod_text(&m.label, &m.regex);
        if let Some(f) = stat_id_resolver(&m.label, &m.regex) {
            let mut filter = json!({ "id": f.id, "disabled": false });
            let mut value_obj = serde_json::Map::new();
            if let Some(min) = f.min { value_obj.insert("min".into(), json!(min)); }
            if let Some(max) = f.max { value_obj.insert("max".into(), json!(max)); }
            if !value_obj.is_empty() { filter["value"] = Value::Object(value_obj); }
            filters.push(filter);
            mapped.push(text);
        } else {
            unmapped.push(text);
        }
    }

    let mut q = serde_json::Map::new();
    q.insert("status".into(), json!({ "option": "securable" }));
    if let Some(base) = base_name.map(str::trim).filter(|s| !s.is_empty()) {
        q.insert("type".into(), json!(base));
    }
    if !filters.is_empty() {
        q.insert("stats".into(), json!([{ "type": "and", "filters": filters }]));
    } else {
        q.insert("stats".into(), json!([{ "type": "and", "filters": [] }]));
    }

    let mut misc = serde_json::Map::new();
    if let Some(ilvl) = ilvl { misc.insert("ilvl".into(), json!({ "min": ilvl })); }
    let mut filters_root = serde_json::Map::new();
    if !misc.is_empty() { filters_root.insert("misc_filters".into(), json!({ "filters": misc })); }
    filters_root.insert("type_filters".into(), json!({ "filters": { "rarity": { "option": "nonunique" } } }));
    q.insert("filters".into(), Value::Object(filters_root));

    let query = json!({ "query": Value::Object(q), "sort": { "price": "asc" } });
    TradeQueryBuild { url: trade_search_url(league, &query), mapped_mods: mapped, unmapped_mods: unmapped }
}

/// Build a best-effort ROI trade query from a builder spec.
/// `stat_id_resolver` maps (label, regex) to a trade stat filter.
pub fn build_roi_trade_url<F>(
    league: &str,
    base_name: Option<&str>,
    spec: &BuilderSpec,
    mut stat_id_resolver: F,
) -> TradeQueryBuild
where
    F: FnMut(&str, &str) -> Option<TradeModFilter>,
{
    let wanted: Vec<_> = spec.mods.iter().filter(|m| m.role == ModRole::Want).collect();

    let mut mapped: Vec<String> = Vec::new();
    let mut unmapped: Vec<String> = Vec::new();
    let mut filters: Vec<Value> = Vec::new();

    for m in &wanted {
        let text = human_mod_text(&m.label, &m.regex);
        if let Some(f) = stat_id_resolver(&m.label, &m.regex) {
            let mut filter = json!({ "id": f.id, "disabled": false });
            let mut value_obj = serde_json::Map::new();
            if let Some(min) = f.min {
                value_obj.insert("min".into(), json!(min));
            }
            if let Some(max) = f.max {
                value_obj.insert("max".into(), json!(max));
            }
            if !value_obj.is_empty() {
                filter["value"] = Value::Object(value_obj);
            }
            filters.push(filter);
            mapped.push(text);
        } else {
            unmapped.push(text);
        }
    }

    let distinct_groups = spec.distinct_want_groups();
    let use_count = distinct_groups.len() >= 2
        || matches!(
            spec.match_logic,
            MatchLogic::Any1 | MatchLogic::AtLeast2 | MatchLogic::AtLeast3
        );
    let min_count = match spec.match_logic {
        MatchLogic::Any1 => 1usize,
        MatchLogic::AtLeast2 => 2usize,
        MatchLogic::AtLeast3 => 3usize,
        MatchLogic::All => wanted.len().max(1),
    };

    let mut q = serde_json::Map::new();
    q.insert("status".into(), json!({ "option": "securable" }));
    if let Some(base) = base_name.map(str::trim).filter(|s| !s.is_empty()) {
        q.insert("type".into(), json!(base));
    }
    if !filters.is_empty() {
        let stats_entry = if use_count {
            json!({
                "type": "count",
                "filters": filters,
                "value": { "min": min_count.min(filters.len().max(1)) }
            })
        } else {
            json!({ "type": "and", "filters": filters })
        };
        q.insert("stats".into(), json!([stats_entry]));
    } else {
        q.insert("stats".into(), json!([{ "type": "and", "filters": [] }]));
    }

    let mut misc = serde_json::Map::new();
    if let Some(ilvl) = spec.ilvl {
        misc.insert("ilvl".into(), json!({ "min": ilvl }));
    }
    let mut filters_root = serde_json::Map::new();
    if !misc.is_empty() {
        filters_root.insert("misc_filters".into(), json!({ "filters": misc }));
    }
    filters_root.insert(
        "type_filters".into(),
        json!({ "filters": { "rarity": { "option": "nonunique" } } }),
    );
    q.insert("filters".into(), Value::Object(filters_root));

    let query = json!({ "query": Value::Object(q), "sort": { "price": "asc" } });
    TradeQueryBuild {
        url: trade_search_url(league, &query),
        mapped_mods: mapped,
        unmapped_mods: unmapped,
    }
}

/// Open a URL in the user's default browser (cross-platform, detached).
pub fn open_url(url: &str) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        Command::new("cmd")
            .args(["/C", "start", "", url])
            .spawn()
            .map_err(|e| format!("Failed to open browser: {e}"))?;
        return Ok(());
    }

    #[cfg(target_os = "macos")]
    {
        Command::new("open")
            .arg(url)
            .spawn()
            .map_err(|e| format!("Failed to open browser: {e}"))?;
        return Ok(());
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        let mut last_err: Option<String> = None;
        for cmd in ["xdg-open", "gio", "sensible-browser", "x-www-browser"] {
            let mut c = Command::new(cmd);
            if cmd == "gio" {
                c.args(["open", url]);
            } else {
                c.arg(url);
            }
            match c.spawn() {
                Ok(_) => return Ok(()),
                Err(e) => {
                    last_err = Some(format!("{cmd}: {e}"));
                }
            }
        }
        Err(format!(
            "Failed to open browser: {}",
            last_err.unwrap_or_else(|| "no browser command found".into())
        ))
    }
}

// ---------------------------------------------------------------------
// Trade stat cache (PoE1 official trade stats) for mod->stat-id mapping
// ---------------------------------------------------------------------

pub fn default_trade_stats_file() -> PathBuf {
    default_config_dir().join("trade_stats.json")
}

#[derive(Debug, Clone)]
pub struct TradeStatEntry {
    pub id: String,
    pub text: String,
    pub normalized: String,
}

#[derive(Debug, Clone, Default)]
pub struct TradeStatsIndex {
    pub entries: Vec<TradeStatEntry>,
}

pub fn normalize_stat_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '#' => out.push('#'),
            '\n' | '\r' | '\t' => out.push(' '),
            _ => {
                for lc in ch.to_lowercase() {
                    out.push(lc);
                }
            }
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn canonical_trade_text(s: &str) -> String {
    let mut t = normalize_stat_text(s);
    t = t.replace("+#", "#").replace("-#", "#").replace("±#", "#");
    // normalize number/article words used by mod DB vs trade wording
    t = t.replace(" an additional ", " # additional ");
    t = t.replace(" a additional ", " # additional ");
    t = t.replace(" 1 additional ", " # additional ");
    // singular/plural
    t = t.replace("curses", "curse");
    t = t.replace("charges", "charge");
    t = t.split_whitespace().collect::<Vec<_>>().join(" ");
    t
}

impl TradeStatsIndex {
    pub fn load_from_file(path: &Path) -> Option<Self> {
        let text = fs::read_to_string(path).ok()?;
        Self::from_json_str(&text)
    }

    pub fn from_json_str(text: &str) -> Option<Self> {
        let raw: Value = serde_json::from_str(text).ok()?;
        let result = raw.get("result").and_then(Value::as_array)?;
        let mut entries = Vec::new();
        for group in result {
            let Some(arr) = group.get("entries").and_then(Value::as_array) else {
                continue;
            };
            let label = group.get("label").and_then(Value::as_str).unwrap_or("");
            // Prefer explicit/pseudo/fractured/desecrated/implicit/enchant etc.
            let _ = label;
            for e in arr {
                let Some(id) = e.get("id").and_then(Value::as_str) else {
                    continue;
                };
                let Some(text) = e.get("text").and_then(Value::as_str) else {
                    continue;
                };
                // Skip obviously non-mod options
                if text.trim().is_empty() {
                    continue;
                }
                entries.push(TradeStatEntry {
                    id: id.to_string(),
                    text: text.to_string(),
                    normalized: normalize_stat_text(text),
                });
            }
        }
        if entries.is_empty() {
            None
        } else {
            Some(Self { entries })
        }
    }

    /// Resolve a mod label (from mod DB / builder) to a trade stat id.
    /// Uses normalized exact match first, then conservative contains match.
    pub fn resolve(&self, label: &str, regex: &str) -> Option<TradeModFilter> {
        let needle_raw = normalize_stat_text(label);
        let needle = canonical_trade_text(label);
        if needle.is_empty() || needle == "#" {
            return None;
        }

        // Exact canonical match (best).
        for e in &self.entries {
            if e.normalized == needle_raw || canonical_trade_text(&e.text) == needle {
                return Some(TradeModFilter { id: e.id.clone(), text: e.text.clone(), min: None, max: None });
            }
        }

        // Try to derive a phrase from regex if label is vague.
        let alt = canonical_trade_text(&human_mod_text(label, regex));
        let needles: Vec<String> = {
            let mut v = vec![needle.clone()];
            if !alt.is_empty() && alt != needle { v.push(alt); }
            v
        };

        // Prefer explicit, then pseudo, then other.
        let pref = |id: &str| -> i32 {
            if id.starts_with("explicit.") { 0 }
            else if id.starts_with("pseudo.") { 1 }
            else if id.starts_with("fractured.") { 2 }
            else if id.starts_with("crafted.") { 3 }
            else if id.starts_with("implicit.") { 4 }
            else if id.starts_with("enchant.") { 5 }
            else { 6 }
        };

        let mut candidates: Vec<(i32, usize, &TradeStatEntry)> = Vec::new();
        for n in &needles {
            if n.len() < 4 { continue; }
            for e in &self.entries {
                let en = canonical_trade_text(&e.text);
                if en == *n {
                    candidates.push((pref(&e.id), 0, e));
                    continue;
                }
                // label contained in stat text (e.g. "movement speed" in "#% increased movement speed")
                if n.len() >= 6 && en.contains(n.as_str()) {
                    let dist = en.len().saturating_sub(n.len());
                    candidates.push((pref(&e.id), dist, e));
                    continue;
                }
                // stat text contained in label (less common)
                if en.len() >= 6 && n.contains(en.as_str()) {
                    let dist = n.len().saturating_sub(en.len());
                    candidates.push((pref(&e.id), dist + 2, e));
                }
            }
        }
        candidates.sort_by_key(|(p, dist, e)| (*p, *dist, e.normalized.len(), e.id.clone()));
        candidates.dedup_by(|a, b| a.2.id == b.2.id);

        if let Some((_, dist, best)) = candidates.first() {
            let best_norm = best.normalized.to_ascii_lowercase();
            let best_canon = canonical_trade_text(&best.text);
            let conditional = ["while ", "during ", "if you", "when you", "for each", "per ", "against "]
                .iter()
                .any(|w| best_norm.contains(w) && !needles.iter().any(|n| n.contains(w)));
            // Exact canonical match already handled, but keep safe.
            if best_canon == needle || *dist == 0 {
                return Some(TradeModFilter { id: best.id.clone(), text: best.text.clone(), min: None, max: None });
            }
            if *dist <= 40 && !conditional {
                return Some(TradeModFilter { id: best.id.clone(), text: best.text.clone(), min: None, max: None });
            }
        }
        None
    }
}

pub fn fetch_trade_stats_json() -> Result<String, String> {
    let url = "https://www.pathofexile.com/api/trade/data/stats";
    let resp = ureq::get(url)
        .set("User-Agent", "poe-craft/0.3 (trade-stats-cache)")
        .set("Accept", "application/json")
        .call()
        .map_err(|e| format!("Trade stats request failed: {e}"))?;
    resp.into_string()
        .map_err(|e| format!("Trade stats read failed: {e}"))
}

pub fn sync_trade_stats_to_file(path: &Path) -> Result<usize, String> {
    let text = fetch_trade_stats_json()?;
    // Validate before saving.
    let idx = TradeStatsIndex::from_json_str(&text).ok_or_else(|| "Invalid trade stats JSON".to_string())?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("Failed to create trade stats dir: {e}"))?;
    }
    fs::write(path, &text).map_err(|e| format!("Failed to write trade stats cache: {e}"))?;
    Ok(idx.entries.len())
}

// ---------------------------------------------------------------------
// Trade leagues (auto-detect current challenge SC)
// ---------------------------------------------------------------------

pub fn default_trade_leagues_file() -> PathBuf {
    default_config_dir().join("trade_leagues.json")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TradeLeague {
    pub id: String,
    pub text: String,
    pub realm: String,
}

pub fn fetch_trade_leagues_json() -> Result<String, String> {
    let url = "https://www.pathofexile.com/api/trade/data/leagues";
    let resp = ureq::get(url)
        .set("User-Agent", "poe-craft/0.3 (trade-leagues-cache)")
        .set("Accept", "application/json")
        .call()
        .map_err(|e| format!("Trade leagues request failed: {e}"))?;
    resp.into_string()
        .map_err(|e| format!("Trade leagues read failed: {e}"))
}

pub fn parse_trade_leagues_json(text: &str) -> Option<Vec<TradeLeague>> {
    let raw: Value = serde_json::from_str(text).ok()?;
    let arr = raw.get("result").and_then(Value::as_array)?;
    let mut out = Vec::new();
    for e in arr {
        let id = e.get("id").and_then(Value::as_str).unwrap_or("").trim();
        if id.is_empty() {
            continue;
        }
        let text = e
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or(id)
            .trim()
            .to_string();
        let realm = e
            .get("realm")
            .and_then(Value::as_str)
            .unwrap_or("pc")
            .trim()
            .to_string();
        out.push(TradeLeague {
            id: id.to_string(),
            text,
            realm,
        });
    }
    if out.is_empty() { None } else { Some(out) }
}

pub fn load_cached_trade_leagues(path: &Path) -> Vec<TradeLeague> {
    let text = match fs::read_to_string(path) {
        Ok(t) => t,
        Err(_) => return Vec::new(),
    };
    parse_trade_leagues_json(&text).unwrap_or_default()
}

pub fn sync_trade_leagues_to_file(path: &Path) -> Result<Vec<TradeLeague>, String> {
    let text = fetch_trade_leagues_json()?;
    let leagues = parse_trade_leagues_json(&text).ok_or_else(|| "Invalid trade leagues JSON".to_string())?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("Failed to create trade leagues dir: {e}"))?;
    }
    fs::write(path, &text).map_err(|e| format!("Failed to write trade leagues cache: {e}"))?;
    Ok(leagues)
}

fn is_standard_or_hardcore(id: &str) -> bool {
    matches!(id.trim().to_ascii_lowercase().as_str(), "standard" | "hardcore")
}

fn is_ssf_or_ruthless_or_hc_variant(id: &str, text: &str) -> bool {
    let hay = format!("{} {}", id, text).to_ascii_lowercase();
    hay.contains("ruthless")
        || hay.contains("hardcore")
        || hay.contains("solo self-found")
        || hay.contains("ssf")
        || hay.contains("hc")
}

/// Pick current challenge Softcore league from PoE trade leagues.
/// Heuristic: PC realm, not Standard/Hardcore, not SSF/HC/Ruthless variants.
pub fn pick_current_challenge_sc(leagues: &[TradeLeague]) -> Option<String> {
    // Prefer PC realm entries in given order (trade API usually lists current first).
    let mut candidates = leagues.iter().filter(|l| {
        let realm = l.realm.to_ascii_lowercase();
        (realm.is_empty() || realm == "pc")
            && !is_standard_or_hardcore(&l.id)
            && !is_ssf_or_ruthless_or_hc_variant(&l.id, &l.text)
    });
    candidates.next().map(|l| l.id.clone())
}

pub fn league_ids_for_dropdown(leagues: &[TradeLeague]) -> Vec<String> {
    let mut out = Vec::new();
    for l in leagues {
        let realm = l.realm.to_ascii_lowercase();
        if !realm.is_empty() && realm != "pc" {
            continue;
        }
        if !out.iter().any(|x: &String| x.eq_ignore_ascii_case(&l.id)) {
            out.push(l.id.clone());
        }
    }
    // Ensure common defaults exist.
    for def in ["Standard", "Hardcore"] {
        if !out.iter().any(|x| x.eq_ignore_ascii_case(def)) {
            out.push(def.to_string());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_query() {
        assert_eq!(url_encode("a b+c"), "a%20b%2Bc");
    }

    #[test]
    fn buy_base_url_has_league_and_type() {
        let url = buy_base_trade_url("Standard", "Sorcerer Boots", None);
        assert!(url.starts_with("https://www.pathofexile.com/trade/search/Standard?q="));
        assert!(url.contains("%22type%22"));
        assert!(url.contains("Sorcerer%20Boots"));
    }

    #[test]
    fn normalize_stat_text_collapses_hashes() {
        assert_eq!(normalize_stat_text("+# to maximum Life"), "+# to maximum life");
    }

    #[test]
    fn picks_current_challenge_sc() {
        let json = r#"{"result":[
            {"id":"Standard","text":"Standard","realm":"pc"},
            {"id":"Hardcore","text":"Hardcore","realm":"pc"},
            {"id":"Necropolis","text":"Necropolis","realm":"pc"},
            {"id":"Hardcore Necropolis","text":"Hardcore Necropolis","realm":"pc"},
            {"id":"SSF Necropolis","text":"SSF Necropolis","realm":"pc"}
        ]}"#;
        let leagues = parse_trade_leagues_json(json).unwrap();
        assert_eq!(pick_current_challenge_sc(&leagues).as_deref(), Some("Necropolis"));
    }
}
