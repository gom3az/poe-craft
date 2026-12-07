//! PoEDB-structured Path of Exile modifier database compiled from RePoE GGPK exports
//! (`base_items.min.json`, `mods.min.json`, `stat_translations.min.json`), plus
//! fuzzy search, `#tag` filtering, `ilvl` + influence spawn-weight odds estimation,
//! and 1-click `F9` scanned-item mod generalization.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::default_config_dir;
use crate::parser::{ModKind, ParsedItem, ParsedMod};

const BUNDLED_MOD_DB_JSON: &str = include_str!("../assets/mod_db.json");

pub const REPOE_BASE_URL: &str = "https://repoe-fork.github.io";

pub const POEDB_GROUPS: &[&str] = &[
    "All",
    "One Hand",
    "Two Hand",
    "Armour",
    "Jewellery",
    "Flasks",
    "Jewels",
    "Maps",
];

pub const INFLUENCE_KEYS: &[(&str, &str, &str)] = &[
    ("shaper", "Sh", "_shaper"),
    ("elder", "El", "_elder"),
    ("crusader", "Cr", "_crusader"),
    ("redeemer", "Re", "_eyrie"),
    ("hunter", "Hu", "_basilisk"),
    ("warlord", "Wa", "_adjudicator"),
];

pub fn default_mod_db_file() -> PathBuf {
    default_config_dir().join("mod_db.json")
}

#[derive(Debug, Clone)]
pub struct MapModConcept {
    pub key: String,
    pub label: String,
    pub full_label: String,
    pub kinds: Vec<String>,
    pub ids: Vec<String>,
    /// Lowercased haystack: label + mod tags + tier names (for strict text filtering).
    pub search_haystack: String,
}

fn normalize_map_mod_text(label: &str) -> String {
    label.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn is_map_header_boilerplate(line: &str, total_parts: usize) -> bool {
    let lp = line.to_ascii_lowercase();
    lp.contains("increased atlas drops in this area")
        || lp.contains("increased rarity of items found in this area")
        || lp.contains("chance to drop corrupted in area")
        || lp.contains("more currency found in area")
        || lp.contains("more maps found in area")
        || lp.contains("more scarabs found in area")
        || lp.contains("more threads found in area")
        || (lp.contains("increased pack size") && total_parts > 1)
}

fn map_mod_distinctive_parts(label: &str) -> Vec<String> {
    let parts: Vec<String> = label
        .split(" / ")
        .map(|s| normalize_map_mod_text(s.trim()))
        .filter(|s| !s.is_empty())
        .collect();
    let mut distinctive: Vec<String> = Vec::new();
    for p in &parts {
        if !is_map_header_boilerplate(p, parts.len()) {
            distinctive.push(p.clone());
        }
    }
    if distinctive.is_empty() {
        parts
    } else {
        distinctive
    }
}

fn normalize_map_mod_numbers(s: &str) -> String {
    // Replace runs of digits with '#' so numeric/value-tier variants collapse.
    // Keeps non-numeric text (and existing '#' placeholders) intact.
    let mut out = String::with_capacity(s.len());
    let mut in_digits = false;
    for ch in s.chars() {
        if ch.is_ascii_digit() {
            if !in_digits {
                out.push('#');
                in_digits = true;
            }
        } else {
            in_digits = false;
            out.push(ch);
        }
    }
    out
}

fn map_mod_concept_key(label: &str) -> String {
    let mut parts: Vec<String> = map_mod_distinctive_parts(label)
        .into_iter()
        .map(|p| normalize_map_mod_numbers(&p.to_ascii_lowercase()))
        .map(|p| p.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|p| !p.is_empty())
        .collect();
    parts.sort();
    parts.dedup();
    parts.join(" / ")
}

fn map_mod_concept_label(label: &str) -> String {
    let parts = map_mod_distinctive_parts(label);
    let mut out: Vec<String> = Vec::new();
    for p in parts {
        let norm = normalize_map_mod_numbers(&p);
        if !out.iter().any(|x| x.eq_ignore_ascii_case(&norm)) {
            out.push(norm);
        }
    }
    if out.is_empty() {
        normalize_map_mod_numbers(&normalize_map_mod_text(label))
    } else {
        out.join(" / ")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModDb {
    pub version: String,
    pub item_profiles: Vec<ItemProfile>,
    pub base_name_to_profile: BTreeMap<String, String>,
    pub mods: Vec<ModDbEntry>,
    #[serde(skip)]
    map_mod_concepts_cache: std::sync::OnceLock<Vec<MapModConcept>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ItemProfile {
    pub id: String,
    pub group: String,
    pub label: String,
    pub domain: String,
    pub tags: Vec<String>,
    pub influence_prefix: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModDbEntry {
    pub id: String,
    pub label: String,
    pub kind: String,   // "prefix" | "suffix"
    pub domain: String, // "item" | "flask" | "jewel" | "abyss_jewel" | "affliction_jewel" | "area" | "tincture"
    pub source: String, // "base" | "shaper" | "elder" | "crusader" | "redeemer" | "hunter" | "warlord"
    pub mod_tags: Vec<String>,
    pub regex: String,
    pub spawn_weights: Vec<(String, u32)>,
    pub tiers: Vec<ModTierInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elevated: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModTierInfo {
    pub tier: u32,
    pub name: String,
    pub ilvl: u32,
    pub weight: u32,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub values: String,
}

#[derive(Debug, Clone)]
pub struct ModQuery {
    pub group: String,
    pub profile_id: Option<String>,
    pub ilvl: Option<u32>,
    pub kind_filter: Option<String>, // None = All, Some("prefix"), Some("suffix")
    pub active_influences: Vec<String>,
    pub text: String,
    pub include_blocked: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModBlockedReason {
    Domain,
    Influence,
    NoSpawnWeight,
    Ilvl,
}

impl ModBlockedReason {
    pub fn badge(&self) -> &'static str {
        match self {
            Self::Domain => "domain",
            Self::Influence => "influence",
            Self::NoSpawnWeight => "base",
            Self::Ilvl => "ilvl",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Domain => "Domain mismatch for selected base/group",
            Self::Influence => "Influence not active for this mod",
            Self::NoSpawnWeight => "No spawn weight on selected base/profile tags",
            Self::Ilvl => "No tier available at selected item level",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ModSearchHit {
    pub entry_idx: usize,
    pub weight: u32,
    pub resolved_weight: Option<u32>,
    pub eligible_tiers: usize,
    pub top_tier_num: u32,
    pub top_tier_name: String,
    pub top_tier_ilvl: u32,
    pub top_tier_values: String,
    pub score: i32,
    pub available: bool,
    pub blocked_reason: Option<ModBlockedReason>,
}

#[derive(Debug, Clone)]
pub struct OddsEstimate {
    pub total_prefix_weight: u64,
    pub total_suffix_weight: u64,
    pub want_prefix_weight: u64,
    pub want_suffix_weight: u64,
    pub avg_alts_any1: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct ScannedModCandidate {
    pub label: String,
    pub regex: String,
    pub kind: String,
    pub tier: Option<u32>,
    pub mod_name: String,
}

#[derive(Debug, Clone)]
pub struct ModDbSummary {
    pub profiles: usize,
    pub base_names: usize,
    pub mods: usize,
    pub tiers: usize,
    pub path: PathBuf,
}

fn unordered_multiline_regex(lines: &[String]) -> String {
    match lines.len() {
        0 => String::new(),
        1 => lines[0].clone(),
        2 => format!(
            "(?:(?s:{}.*{})|(?s:{}.*{}))",
            lines[0], lines[1], lines[1], lines[0]
        ),
        3 => {
            let perms = [
                (0, 1, 2),
                (0, 2, 1),
                (1, 0, 2),
                (1, 2, 0),
                (2, 0, 1),
                (2, 1, 0),
            ];
            let alts: Vec<String> = perms
                .iter()
                .map(|&(a, b, c)| format!("(?s:{}.*{}.*{})", lines[a], lines[b], lines[c]))
                .collect();
            format!("(?:{})", alts.join("|"))
        }
        _ => format!("(?s:{})", lines.join(".*")),
    }
}

impl ModDb {
    pub fn load(path: &Path) -> Self {
        if let Ok(text) = fs::read_to_string(path)
            && let Ok(db) = serde_json::from_str::<ModDb>(&text)
            && !db.mods.is_empty()
        {
            return db;
        }
        serde_json::from_str::<ModDb>(BUNDLED_MOD_DB_JSON).unwrap_or(ModDb {
            version: "empty".into(),
            item_profiles: Vec::new(),
            base_name_to_profile: BTreeMap::new(),
            mods: Vec::new(),
            map_mod_concepts_cache: std::sync::OnceLock::new(),
        })
    }

    pub fn profile_by_id(&self, id: &str) -> Option<&ItemProfile> {
        self.item_profiles.iter().find(|p| p.id == id)
    }

    pub fn mod_by_id(&self, id: &str) -> Option<&ModDbEntry> {
        self.mods.iter().find(|m| m.id == id)
    }

    /// Split a (possibly composite) DB mod regex into independent line patterns.
    /// Map-mod entries bundle multiple stat lines joined by a regex `\n` separator; for
    /// exclusion (BAD) matching each line should be evaluated on its own so a single
    /// unwanted mod (e.g. `Players cannot inflict Exposure`) rejects the map even when
    /// sibling boilerplate lines fail to match the composite pattern.
    pub fn split_mod_regex_lines(regex: &str) -> Vec<String> {
        regex
            .split("\\n")
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect()
    }

    /// Return the distinctive (non-boilerplate) regex lines for a map mod.
    /// Strips map-header stats (`Atlas Drops`, `Item Rarity`, `drop Corrupted`, and
    /// `Pack size` when paired with other stats) that PoE aggregates into the top
    /// property block rather than explicit mod lines.
    pub fn distinctive_map_mod_regex_lines(regex: &str) -> Vec<String> {
        let parts = Self::split_mod_regex_lines(regex);
        let mut distinctive = Vec::new();
        for p in &parts {
            if !is_map_header_boilerplate(p, parts.len()) {
                distinctive.push(p.clone());
            }
        }
        if distinctive.is_empty() {
            parts
        } else {
            distinctive
        }
    }

    /// Build `(unwanted, wanted)` regex lists from selected map mod DB IDs.
    /// - `unwanted`: deduplicated distinctive lines (any match rejects the map).
    /// - `wanted`: grouped by concept (any variant within a concept satisfies it;
    ///   all selected concepts are required).
    pub fn build_map_mod_rules(
        &self,
        unwanted_ids: &[String],
        wanted_ids: &[String],
    ) -> (Vec<String>, Vec<String>) {
        let mut unwanted = Vec::new();
        for id in unwanted_ids {
            if let Some(m) = self.mod_by_id(id) {
                for line in Self::distinctive_map_mod_regex_lines(&m.regex) {
                    if !unwanted.contains(&line) {
                        unwanted.push(line);
                    }
                }
            }
        }

        let mut concept_order: Vec<String> = Vec::new();
        let mut by_concept: HashMap<String, Vec<String>> = HashMap::new();
        for id in wanted_ids {
            let Some(m) = self.mod_by_id(id) else { continue };
            let key = map_mod_concept_key(&m.label);
            let lines = Self::distinctive_map_mod_regex_lines(&m.regex);
            if lines.is_empty() {
                continue;
            }
            let pat = unordered_multiline_regex(&lines);
            if !by_concept.contains_key(&key) {
                concept_order.push(key.clone());
            }
            let alts = by_concept.entry(key).or_default();
            if !alts.contains(&pat) {
                alts.push(pat);
            }
        }

        let mut wanted = Vec::new();
        for key in concept_order {
            if let Some(mut alts) = by_concept.remove(&key) {
                if alts.len() == 1 {
                    wanted.push(alts.pop().unwrap());
                } else if !alts.is_empty() {
                    wanted.push(format!("(?:{})", alts.join("|")));
                }
            }
        }
        (unwanted, wanted)
    }

    /// Concept-grouped rules for both unwanted and wanted IDs (1 regex per concept).
    pub fn build_map_mod_rules_grouped(
        &self,
        unwanted_ids: &[String],
        wanted_ids: &[String],
    ) -> (Vec<String>, Vec<String>) {
        let (_, unwanted) = self.build_map_mod_rules(&[], unwanted_ids);
        let (_, wanted) = self.build_map_mod_rules(&[], wanted_ids);
        (unwanted, wanted)
    }

    /// Precomputed map-mod concepts (area mods only), cached once per DB instance.
    /// Groups numeric/tier variants of the same effect into one concept row.
    pub fn map_mod_concepts(&self) -> &[MapModConcept] {
        self.map_mod_concepts_cache
            .get_or_init(|| self.build_map_mod_concepts())
    }

    fn build_map_mod_concepts(&self) -> Vec<MapModConcept> {
        let mut concepts: Vec<MapModConcept> = Vec::new();
        let mut index: HashMap<String, usize> = HashMap::new();
        for e in &self.mods {
            if e.domain != "area" {
                continue;
            }
            let key = map_mod_concept_key(&e.label);
            let label = map_mod_concept_label(&e.label);
            let full_label = normalize_map_mod_text(&e.label);
            let mut hay_parts: Vec<String> = Vec::new();
            hay_parts.push(e.label.to_ascii_lowercase());
            for t in &e.mod_tags {
                hay_parts.push(t.to_ascii_lowercase());
            }
            for t in &e.tiers {
                if !t.name.is_empty() {
                    hay_parts.push(t.name.to_ascii_lowercase());
                }
            }
            let hay = hay_parts.join(" | ");

            if let Some(&idx) = index.get(&key) {
                let c = &mut concepts[idx];
                if !c.ids.iter().any(|id| id == &e.id) {
                    c.ids.push(e.id.clone());
                }
                if !c.kinds.iter().any(|k| k == &e.kind) {
                    c.kinds.push(e.kind.clone());
                }
                if full_label.len() < c.full_label.len() {
                    c.full_label = full_label.clone();
                }
                // Prefer a label that still shows '#' (generic) but keep shortest readable.
                if label.len() < c.label.len() {
                    c.label = label.clone();
                }
                let lhay = e.label.to_ascii_lowercase();
                if !c.search_haystack.contains(&lhay) {
                    c.search_haystack.push_str(" | ");
                    c.search_haystack.push_str(&hay);
                }
            } else {
                index.insert(key.clone(), concepts.len());
                concepts.push(MapModConcept {
                    key,
                    label,
                    full_label,
                    kinds: vec![e.kind.clone()],
                    ids: vec![e.id.clone()],
                    search_haystack: hay,
                });
            }
        }

        concepts.sort_by(|a, b| {
            a.label
                .to_ascii_lowercase()
                .cmp(&b.label.to_ascii_lowercase())
                .then_with(|| a.key.cmp(&b.key))
        });
        for c in &mut concepts {
            c.kinds.sort();
            c.kinds.dedup();
            c.ids.sort();
            c.ids.dedup();
        }
        concepts
    }

    pub fn profiles_in_group(&self, group: &str) -> Vec<&ItemProfile> {
        if group.eq_ignore_ascii_case("all") {
            self.item_profiles.iter().collect()
        } else {
            self.item_profiles
                .iter()
                .filter(|p| p.group.eq_ignore_ascii_case(group))
                .collect()
        }
    }

    /// List known base type names belonging to a profile id (sorted).
    pub fn base_names_for_profile(&self, profile_id: &str) -> Vec<String> {
        let mut names: Vec<String> = self
            .base_name_to_profile
            .iter()
            .filter_map(|(base, pid)| (pid == profile_id).then(|| base.clone()))
            .collect();
        names.sort();
        names.dedup();
        names
    }

    /// If a profile has exactly one known base name, return it.
    pub fn sole_base_name_for_profile(&self, profile_id: &str) -> Option<String> {
        let mut names = self.base_names_for_profile(profile_id);
        if names.len() == 1 {
            names.pop()
        } else {
            None
        }
    }

    /// List base names for a profile, expanding to a sensible family.
    /// - Split armour (boots/body/helmets/gloves/shields): all variants in that family.
    /// - Weapons/other: all bases in the same profile group (e.g. 2h_axes -> all Two Hand).
    pub fn base_names_for_profile_family(&self, profile_id: &str) -> Vec<String> {
        let armour_prefixes = [
            "boots_",
            "body_armours_",
            "helmets_",
            "gloves_",
            "shields_",
        ];
        if let Some(prefix) = armour_prefixes.iter().find(|p| profile_id.starts_with(**p)).copied() {
            let mut names: Vec<String> = self
                .base_name_to_profile
                .iter()
                .filter_map(|(base, pid)| pid.starts_with(prefix).then(|| base.clone()))
                .collect();
            names.sort();
            names.dedup();
            return names;
        }

        // For non-split profiles (weapons, jewellery, flasks, jewels...), expand to same group.
        if let Some(profile) = self.profile_by_id(profile_id) {
            let group = profile.group.clone();
            let names = self.base_names_for_group(&group);
            if !names.is_empty() {
                return names;
            }
        }

        self.base_names_for_profile(profile_id)
    }

    /// List base names for all profiles in a PoEDB group (e.g. "Armour", "Two Hand").
    pub fn base_names_for_group(&self, group: &str) -> Vec<String> {
        let profile_ids: std::collections::HashSet<String> = self
            .profiles_in_group(group)
            .into_iter()
            .map(|p| p.id.clone())
            .collect();
        let mut names: Vec<String> = self
            .base_name_to_profile
            .iter()
            .filter_map(|(base, pid)| profile_ids.contains(pid).then(|| base.clone()))
            .collect();
        names.sort();
        names.dedup();
        names
    }

    /// Resolve a scanned `ParsedItem` to its exact PoEDB `ItemProfile` (splitting armours by str/dex/int/hybrid).
    pub fn resolve_item_profile(&self, item: &ParsedItem) -> Option<&ItemProfile> {
        self.resolve_item_profile_with_exact(item).map(|(p, _)| p)
    }

    /// Resolve a scanned `ParsedItem` to its PoEDB `ItemProfile`, also returning whether the match
    /// came from an exact base-type name (`true`) vs. an `Item Class` fallback (`false`).
    pub fn resolve_item_profile_with_exact(
        &self,
        item: &ParsedItem,
    ) -> Option<(&ItemProfile, bool)> {
        if let Some(base_line) = item.base_type_line() {
            let cleaned = base_line
                .strip_prefix("Superior ")
                .unwrap_or(base_line)
                .trim();
            // Exact lookup first (Rare/Unique/Normal)
            if let Some(pid) = self.base_name_to_profile.get(cleaned)
                && let Some(p) = self.profile_by_id(pid)
            {
                return Some((p, true));
            }
            // Magic item: "Merciless Maelström Staff of Celebration" -> longest base_name substring match
            let mut best: Option<(&str, usize)> = None;
            for (bname, pid) in &self.base_name_to_profile {
                if bname.len() >= 4
                    && cleaned.contains(bname.as_str())
                    && best.is_none_or(|(_, blen)| bname.len() > blen)
                {
                    best = Some((pid.as_str(), bname.len()));
                }
            }
            if let Some((pid, _)) = best
                && let Some(p) = self.profile_by_id(pid)
            {
                return Some((p, true));
            }
        }

        // Fallback via Item Class string
        if let Some(ref cls) = item.item_class {
            let cl = cls.to_ascii_lowercase();
            for p in &self.item_profiles {
                if p.label.to_ascii_lowercase() == cl
                    || p.label.to_ascii_lowercase().starts_with(&cl)
                {
                    return Some((p, false));
                }
            }
        }
        None
    }

    /// Canonical class label stripped of attribute/tier parentheticals
    /// (e.g. `"Boots (str_int)"` → `"Boots"`, `"Body Armours (dex)"` → `"Body Armours"`).
    pub fn canonical_profile_class(label: &str) -> &str {
        label
            .split_once(" (")
            .map(|(head, _)| head.trim())
            .unwrap_or_else(|| label.trim())
    }

    /// Count how many non-fractured, non-crafted modifiers on `item` belong to `influence`
    /// (`"hunter"`, `"redeemer"`, `"warlord"`, `"crusader"`, `"shaper"`, `"elder"`).
    /// Handles both normal and Maven/Dominance Elevated modifier names (`"of the Elevated Hunt"`,
    /// `"Elevated Hunter's"`, `"of Elevation"`) as well as standard `Ctrl+C` regex fallback.
    pub fn count_influence_mods(&self, item: &ParsedItem, influence: &str) -> usize {
        let want = influence.trim().to_ascii_lowercase();
        if want.is_empty() {
            return 0;
        }
        let profile = self.resolve_item_profile(item);
        let domain_filter = profile.map(|p| p.domain.as_str());

        let inf_entries: Vec<&ModDbEntry> = self
            .mods
            .iter()
            .filter(|e| {
                e.source.eq_ignore_ascii_case(&want) && domain_filter.is_none_or(|d| e.domain == d)
            })
            .collect();
        if inf_entries.is_empty() {
            return 0;
        }

        let mut count = 0usize;
        for m in &item.mods {
            if m.is_fractured || m.is_crafted {
                continue;
            }
            let raw_name = m.name.trim();
            let norm_name = raw_name
                .strip_prefix("Elevated ")
                .unwrap_or(raw_name)
                .replace("of the Elevated ", "of the ")
                .replace("of Elevated ", "of ");
            let is_elev_name = m.is_elevated();

            let matched_by_name = !raw_name.is_empty()
                && inf_entries.iter().any(|e| {
                    let kind_ok = m.kind == ModKind::Other || e.kind == m.kind.as_str();
                    kind_ok
                        && e.tiers.iter().any(|t| {
                            !t.name.is_empty()
                                && (t.name.eq_ignore_ascii_case(raw_name)
                                    || t.name.eq_ignore_ascii_case(&norm_name))
                        })
                });
            if matched_by_name {
                count += 1;
                continue;
            }

            // Regex fallback for standard Ctrl+C copies or generic "of Elevation" headers
            if raw_name.is_empty() || is_elev_name {
                let clean_lines: Vec<&str> = m
                    .lines
                    .iter()
                    .map(|ln| {
                        ln.trim()
                            .trim_end_matches("(fractured)")
                            .trim_end_matches("(crafted)")
                            .trim()
                    })
                    .filter(|ln| !ln.is_empty())
                    .collect();
                let joined = clean_lines.join("\n");
                let matched_by_rx = inf_entries.iter().any(|e| {
                    let kind_ok = m.kind == ModKind::Other || e.kind == m.kind.as_str();
                    if !kind_ok || e.regex.is_empty() {
                        return false;
                    }
                    let Ok(rx) = Regex::new(&format!("(?im){}", e.regex)) else {
                        return false;
                    };
                    rx.is_match(&joined)
                        || (is_elev_name && clean_lines.iter().any(|ln| rx.is_match(ln)))
                });
                if matched_by_rx {
                    count += 1;
                }
            }
        }
        count
    }

    /// Evaluate RePoE ordered spawn weights for a mod against an item profile + active influences.
    /// Returns `Some(weight)` if rollable (`weight > 0`), or `None` if blocked.
    pub fn eval_entry_weight(
        &self,
        entry: &ModDbEntry,
        profile: &ItemProfile,
        active_influences: &[String],
    ) -> Option<u32> {
        if entry.domain != profile.domain {
            return None;
        }
        if entry.source != "base"
            && !active_influences
                .iter()
                .any(|inf| inf.eq_ignore_ascii_case(&entry.source))
        {
            return None;
        }

        let mut active_tags: HashSet<String> = profile.tags.iter().cloned().collect();
        if let Some(ref ipref) = profile.influence_prefix {
            for inf in active_influences {
                if let Some((_, _, suf)) = INFLUENCE_KEYS
                    .iter()
                    .find(|(k, _, _)| k.eq_ignore_ascii_case(inf))
                {
                    active_tags.insert(format!("{ipref}{suf}"));
                }
            }
        }

        for (tag, w) in &entry.spawn_weights {
            if active_tags.contains(tag.as_str()) {
                return if *w > 0 { Some(*w) } else { None };
            }
        }
        None
    }

    pub fn assess_mod_availability(
        &self,
        entry: &ModDbEntry,
        profile: Option<&ItemProfile>,
        active_influences: &[String],
        ilvl: Option<u32>,
        group: &str,
    ) -> (bool, Option<ModBlockedReason>, Option<u32>) {
        let resolved_weight: Option<u32>;

        if let Some(prof) = profile {
            if entry.domain != prof.domain {
                return (false, Some(ModBlockedReason::Domain), None);
            }
            if entry.source != "base"
                && !active_influences
                    .iter()
                    .any(|inf| inf.eq_ignore_ascii_case(&entry.source))
            {
                return (false, Some(ModBlockedReason::Influence), None);
            }
            resolved_weight = match self.eval_entry_weight(entry, prof, active_influences) {
                Some(w) => Some(w),
                None => {
                    // eval_entry_weight already validated domain/influence; remaining mismatch is spawn tags/weight.
                    if entry.domain != prof.domain {
                        return (false, Some(ModBlockedReason::Domain), None);
                    }
                    if entry.source != "base"
                        && !active_influences
                            .iter()
                            .any(|inf| inf.eq_ignore_ascii_case(&entry.source))
                    {
                        return (false, Some(ModBlockedReason::Influence), None);
                    }
                    return (false, Some(ModBlockedReason::NoSpawnWeight), None);
                }
            };
        } else {
            // No specific base selected: approximate availability by source/group domain.
            if entry.source != "base"
                && !active_influences
                    .iter()
                    .any(|i| i.eq_ignore_ascii_case(&entry.source))
            {
                return (false, Some(ModBlockedReason::Influence), None);
            }
            if !group.eq_ignore_ascii_case("all") {
                let allowed_domain = match group {
                    "Flasks" => entry.domain == "flask" || entry.domain == "tincture",
                    "Jewels" => {
                        entry.domain == "jewel"
                            || entry.domain == "abyss_jewel"
                            || entry.domain == "affliction_jewel"
                    }
                    "Maps" => entry.domain == "area",
                    _ => entry.domain == "item",
                };
                if !allowed_domain {
                    return (false, Some(ModBlockedReason::Domain), None);
                }
            }
            resolved_weight = Some(
                entry
                    .spawn_weights
                    .iter()
                    .map(|(_, w)| *w)
                    .max()
                    .unwrap_or(100),
            );
        }

        let ilvl_ok = entry
            .tiers
            .iter()
            .any(|t| ilvl.is_none_or(|il| t.ilvl <= il));
        if !ilvl_ok {
            return (false, Some(ModBlockedReason::Ilvl), resolved_weight);
        }

        (true, None, resolved_weight)
    }

    pub fn search(&self, q: &ModQuery) -> Vec<ModSearchHit> {
        let profile = q
            .profile_id
            .as_deref()
            .and_then(|id| self.profile_by_id(id));

        let mut tag_filters: Vec<String> = Vec::new();
        let mut text_terms: Vec<String> = Vec::new();
        for tok in q.text.split_whitespace() {
            let low = tok.to_ascii_lowercase();
            if let Some(tag) = low.strip_prefix('#') {
                if !tag.is_empty() {
                    tag_filters.push(tag.to_string());
                }
            } else if !low.is_empty() {
                text_terms.push(low);
            }
        }

        let mut hits = Vec::new();
        for (idx, entry) in self.mods.iter().enumerate() {
            if let Some(ref kf) = q.kind_filter
                && !entry.kind.eq_ignore_ascii_case(kf)
            {
                continue;
            }

            let (available, blocked_reason, resolved_weight) = self.assess_mod_availability(
                entry,
                profile,
                &q.active_influences,
                q.ilvl,
                &q.group,
            );
            if !available && !q.include_blocked {
                continue;
            }

            let eligible: Vec<&ModTierInfo> = entry
                .tiers
                .iter()
                .filter(|t| q.ilvl.is_none_or(|il| t.ilvl <= il))
                .collect();
            let display_tiers: Vec<&ModTierInfo> = if eligible.is_empty() {
                entry.tiers.iter().collect()
            } else {
                eligible.clone()
            };
            let Some(top) = display_tiers.first() else {
                continue;
            };

            // `#tag` filters (also supports `#elev` / `#elevated`)
            if !tag_filters.is_empty() {
                let all_tags_ok = tag_filters.iter().all(|tf| {
                    if tf == "elev" || tf == "elevated" {
                        return entry.elevated.is_some();
                    }
                    entry.mod_tags.iter().any(|mt| mt.contains(tf))
                        || entry.source.contains(tf)
                        || entry.kind.starts_with(tf)
                });
                if !all_tags_ok {
                    continue;
                }
            }

            // Text search across label, mod_tags, and tier names
            let mut score = if entry.source == "base" { 10 } else { 5 };
            if !text_terms.is_empty() {
                let label_low = entry.label.to_ascii_lowercase();
                let mut matched_all = true;
                for term in &text_terms {
                    if label_low.contains(term) {
                        score += 60;
                        if label_low.starts_with(term) {
                            score += 20;
                        }
                    } else if entry.mod_tags.iter().any(|mt| mt.contains(term)) {
                        score += 35;
                    } else if entry
                        .tiers
                        .iter()
                        .any(|t| t.name.to_ascii_lowercase().contains(term))
                    {
                        score += 45;
                    } else if (term == "elev" || term == "elevated") && entry.elevated.is_some() {
                        score += 55;
                    } else if fuzzy_subsequence(&label_low, term) {
                        score += 20;
                    } else {
                        matched_all = false;
                        break;
                    }
                }
                if !matched_all {
                    continue;
                }
            }

            // Prefer more commonly recognized multi-tier mods slightly when query is empty
            if text_terms.is_empty() {
                score += (eligible.len().min(10) as i32) * 2;
            }
            if !available {
                // Keep blocked rows discoverable but below available matches.
                score -= 1000;
            }

            hits.push(ModSearchHit {
                entry_idx: idx,
                weight: resolved_weight.unwrap_or(0),
                resolved_weight,
                eligible_tiers: eligible.len(),
                top_tier_num: top.tier,
                top_tier_name: top.name.clone(),
                top_tier_ilvl: top.ilvl,
                top_tier_values: top.values.clone(),
                score,
                available,
                blocked_reason,
            });
        }

        hits.sort_by(|a, b| {
            b.available
                .cmp(&a.available)
                .then_with(|| b.score.cmp(&a.score))
                .then_with(|| b.eligible_tiers.cmp(&a.eligible_tiers))
                .then_with(|| {
                    self.mods[a.entry_idx]
                        .label
                        .cmp(&self.mods[b.entry_idx].label)
                })
        });
        hits
    }

    /// Estimate roll probability & average Alts for hitting ANY 1 of the selected `Want` mods
    /// on the active base profile, ilvl, and influences.
    pub fn estimate_odds(
        &self,
        profile: &ItemProfile,
        active_influences: &[String],
        ilvl: Option<u32>,
        want_entries: &[(&str, Option<u32>)], // (entry_id, max_tier)
    ) -> Option<OddsEstimate> {
        let mut total_p: u64 = 0;
        let mut total_s: u64 = 0;
        let mut want_p: u64 = 0;
        let mut want_s: u64 = 0;

        let want_map: HashMap<&str, Option<u32>> = want_entries.iter().copied().collect();

        for entry in &self.mods {
            let Some(base_w) = self.eval_entry_weight(entry, profile, active_influences) else {
                continue;
            };
            let eligible_tiers: Vec<&ModTierInfo> = entry
                .tiers
                .iter()
                .filter(|t| ilvl.is_none_or(|il| t.ilvl <= il))
                .collect();
            if eligible_tiers.is_empty() {
                continue;
            }

            let entry_total_w: u64 = eligible_tiers
                .iter()
                .map(|t| {
                    if t.weight > 0 {
                        t.weight as u64
                    } else {
                        base_w as u64
                    }
                })
                .sum();
            if entry.kind == "prefix" {
                total_p += entry_total_w;
            } else {
                total_s += entry_total_w;
            }

            if let Some(&max_t) = want_map.get(entry.id.as_str()) {
                let want_w: u64 = eligible_tiers
                    .iter()
                    .filter(|t| max_t.is_none_or(|mt| t.tier <= mt))
                    .map(|t| {
                        if t.weight > 0 {
                            t.weight as u64
                        } else {
                            base_w as u64
                        }
                    })
                    .sum();
                if entry.kind == "prefix" {
                    want_p += want_w;
                } else {
                    want_s += want_w;
                }
            }
        }

        if total_p == 0 && total_s == 0 {
            return None;
        }
        if want_p == 0 && want_s == 0 {
            return Some(OddsEstimate {
                total_prefix_weight: total_p,
                total_suffix_weight: total_s,
                want_prefix_weight: 0,
                want_suffix_weight: 0,
                avg_alts_any1: None,
            });
        }

        // Single-Alt probability (50% 1-mod, 50% 2-mod; ~75% chance to roll prefix/suffix with smart Aug)
        let p_pref = if total_p > 0 {
            want_p as f64 / total_p as f64
        } else {
            0.0
        };
        let p_suf = if total_s > 0 {
            want_s as f64 / total_s as f64
        } else {
            0.0
        };
        let p_hit = 1.0 - (1.0 - p_pref) * (1.0 - p_suf);
        let avg = if p_hit > 1e-7 {
            Some((1.0 / p_hit).round().max(1.0) as u64)
        } else {
            None
        };

        Some(OddsEstimate {
            total_prefix_weight: total_p,
            total_suffix_weight: total_s,
            want_prefix_weight: want_p,
            want_suffix_weight: want_s,
            avg_alts_any1: avg,
        })
    }
}

fn fuzzy_subsequence(haystack: &str, needle: &str) -> bool {
    let mut nchars = needle.chars();
    let Some(mut cur) = nchars.next() else {
        return true;
    };
    for hc in haystack.chars() {
        if hc == cur {
            match nchars.next() {
                Some(nx) => cur = nx,
                None => return true,
            }
        }
    }
    false
}

static NUM_RANGE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\d+(?:\.\d+)?(?:\([^)]*\))?").expect("valid num range regex"));

/// Convert a live scanned `ParsedMod` (from `F9` `Ctrl+Alt+C`) into a reusable generalized matcher.
pub fn generalize_scanned_mod(m: &ParsedMod) -> ScannedModCandidate {
    let mut clean_lines = Vec::new();
    let mut regex_lines = Vec::new();

    for raw_ln in &m.lines {
        let stripped = raw_ln
            .trim()
            .trim_end_matches("(fractured)")
            .trim_end_matches("(crafted)")
            .trim();
        if stripped.is_empty() {
            continue;
        }
        // Display label replaces values/ranges with `#`
        let disp = NUM_RANGE_RE.replace_all(stripped, "#").to_string();
        clean_lines.push(disp);

        // Regex escapes literal punctuation and replaces numeric tokens with a value+range matcher
        let mut pat = String::new();
        let mut last = 0usize;
        for mat in NUM_RANGE_RE.find_iter(stripped) {
            pat.push_str(&regex::escape(&stripped[last..mat.start()]));
            pat.push_str(r"\d+(?:\.\d+)?(?:\([^)]*\))?");
            last = mat.end();
        }
        pat.push_str(&regex::escape(&stripped[last..]));
        // Allow optional leading + when present
        let pat = pat.replace(r"\+\d+", r"\+?\d+");
        regex_lines.push(pat);
    }

    let label = clean_lines.join(" / ");
    let regex = if regex_lines.len() == 1 {
        format!(r"\A[^\n]*{}\z", regex_lines[0])
    } else {
        regex_lines.join(r"\n")
    };
    let kind = match m.kind {
        ModKind::Prefix => "prefix".into(),
        ModKind::Suffix => "suffix".into(),
        ModKind::Other => "any".into(),
    };

    ScannedModCandidate {
        label,
        regex,
        kind,
        tier: m.tier,
        mod_name: m.name.clone(),
    }
}

// =========================================================================
// RePoE GGPK Compiler (`poe-craft sync-mods`)
// =========================================================================

fn normalize_poedb_tag(tag: &str) -> Option<&'static str> {
    match tag {
        "physical_damage" | "physical" => Some("phys"),
        "attack" => Some("atk"),
        "caster" | "caster_damage" => Some("caster"),
        "speed" => Some("spd"),
        "critical" => Some("crit"),
        "elemental_damage" | "elemental" => Some("ele"),
        "fire" => Some("fire"),
        "cold" => Some("cold"),
        "lightning" => Some("light"),
        "chaos_damage" | "chaos" => Some("chaos"),
        "life" => Some("life"),
        "mana" => Some("mana"),
        "defences" => Some("def"),
        "resistance" => Some("res"),
        "attribute" => Some("attr"),
        "gem" => Some("gem"),
        "minion" => Some("minion"),
        "ailment" | "bleed" | "poison" => Some("ailment"),
        "curse" => Some("curse"),
        "flask" => Some("flask"),
        "aura" => Some("aura"),
        _ => None,
    }
}

fn armour_defence_suffix(tags: &[String]) -> Option<(&'static str, &'static str)> {
    for (tag, id_s, lbl_s) in [
        ("str_dex_int_armour", "str_dex_int", "str_dex_int"),
        ("str_dex_armour", "str_dex", "str_dex"),
        ("str_int_armour", "str_int", "str_int"),
        ("dex_int_armour", "dex_int", "dex_int"),
        ("str_armour", "str", "str"),
        ("dex_armour", "dex", "dex"),
        ("int_armour", "int", "int"),
        ("ward_armour", "ward", "ward"),
        ("str_dex_shield", "str_dex", "str_dex"),
        ("str_int_shield", "str_int", "str_int"),
        ("dex_int_shield", "dex_int", "dex_int"),
        ("str_shield", "str", "str"),
        ("dex_shield", "dex", "dex"),
        ("int_shield", "int", "int"),
    ] {
        if tags.iter().any(|t| t == tag) {
            return Some((id_s, lbl_s));
        }
    }
    None
}

fn classify_base_item(
    domain: &str,
    item_class: &str,
    tags: &[String],
) -> Option<(String, String, String, Option<String>)> {
    // Returns (profile_id, group, label, influence_prefix)
    match (domain, item_class) {
        // One Hand Weapons
        ("item", "Claw") => Some((
            "claws".into(),
            "One Hand".into(),
            "Claws".into(),
            Some("claw".into()),
        )),
        ("item", "Dagger") => Some((
            "daggers".into(),
            "One Hand".into(),
            "Daggers".into(),
            Some("dagger".into()),
        )),
        ("item", "Rune Dagger") => Some((
            "rune_daggers".into(),
            "One Hand".into(),
            "Rune Daggers".into(),
            Some("rune_dagger".into()),
        )),
        ("item", "Wand") => Some((
            "wands".into(),
            "One Hand".into(),
            "Wands".into(),
            Some("wand".into()),
        )),
        ("item", "One Hand Sword") => Some((
            "1h_swords".into(),
            "One Hand".into(),
            "One Hand Swords".into(),
            Some("sword".into()),
        )),
        ("item", "Thrusting One Hand Sword") => Some((
            "thrusting_swords".into(),
            "One Hand".into(),
            "Thrusting Swords".into(),
            Some("sword".into()),
        )),
        ("item", "One Hand Axe") => Some((
            "1h_axes".into(),
            "One Hand".into(),
            "One Hand Axes".into(),
            Some("axe".into()),
        )),
        ("item", "One Hand Mace") => Some((
            "1h_maces".into(),
            "One Hand".into(),
            "One Hand Maces".into(),
            Some("mace".into()),
        )),
        ("item", "Sceptre") => Some((
            "sceptres".into(),
            "One Hand".into(),
            "Sceptres".into(),
            Some("sceptre".into()),
        )),

        // Two Hand Weapons
        ("item", "Bow") => Some((
            "bows".into(),
            "Two Hand".into(),
            "Bows".into(),
            Some("bow".into()),
        )),
        ("item", "Staff") => Some((
            "staves".into(),
            "Two Hand".into(),
            "Staves".into(),
            Some("staff".into()),
        )),
        ("item", "Warstaff") => Some((
            "warstaves".into(),
            "Two Hand".into(),
            "Warstaves".into(),
            Some("warstaff".into()),
        )),
        ("item", "Two Hand Sword") => Some((
            "2h_swords".into(),
            "Two Hand".into(),
            "Two Hand Swords".into(),
            Some("2h_sword".into()),
        )),
        ("item", "Two Hand Axe") => Some((
            "2h_axes".into(),
            "Two Hand".into(),
            "Two Hand Axes".into(),
            Some("2h_axe".into()),
        )),
        ("item", "Two Hand Mace") => Some((
            "2h_maces".into(),
            "Two Hand".into(),
            "Two Hand Maces".into(),
            Some("2h_mace".into()),
        )),

        // Armour (PoEDB str/dex/int/hybrid/ward sub-types!)
        ("item", "Body Armour") => {
            let (sid, slbl) = armour_defence_suffix(tags).unwrap_or(("str", "str"));
            Some((
                format!("body_armours_{sid}"),
                "Armour".into(),
                format!("Body Armours ({slbl})"),
                Some("body_armour".into()),
            ))
        }
        ("item", "Helmet") => {
            let (sid, slbl) = armour_defence_suffix(tags).unwrap_or(("str", "str"));
            Some((
                format!("helmets_{sid}"),
                "Armour".into(),
                format!("Helmets ({slbl})"),
                Some("helmet".into()),
            ))
        }
        ("item", "Gloves") => {
            let (sid, slbl) = armour_defence_suffix(tags).unwrap_or(("str", "str"));
            Some((
                format!("gloves_{sid}"),
                "Armour".into(),
                format!("Gloves ({slbl})"),
                Some("gloves".into()),
            ))
        }
        ("item", "Boots") => {
            let (sid, slbl) = armour_defence_suffix(tags).unwrap_or(("str", "str"));
            Some((
                format!("boots_{sid}"),
                "Armour".into(),
                format!("Boots ({slbl})"),
                Some("boots".into()),
            ))
        }
        ("item", "Shield") => {
            let (sid, slbl) = armour_defence_suffix(tags).unwrap_or(("str", "str"));
            Some((
                format!("shields_{sid}"),
                "Armour".into(),
                format!("Shields ({slbl})"),
                Some("shield".into()),
            ))
        }

        // Jewellery & Offhand
        ("item", "Amulet") => Some((
            "amulets".into(),
            "Jewellery".into(),
            "Amulets".into(),
            Some("amulet".into()),
        )),
        ("item", "Ring") => Some((
            "rings".into(),
            "Jewellery".into(),
            "Rings".into(),
            Some("ring".into()),
        )),
        ("item", "Belt") => Some((
            "belts".into(),
            "Jewellery".into(),
            "Belts".into(),
            Some("belt".into()),
        )),
        ("item", "Quiver") => Some((
            "quivers".into(),
            "Jewellery".into(),
            "Quivers".into(),
            Some("quiver".into()),
        )),

        // Flasks & Tinctures
        ("flask", "LifeFlask") => Some((
            "life_flasks".into(),
            "Flasks".into(),
            "Life Flasks".into(),
            None,
        )),
        ("flask", "ManaFlask") => Some((
            "mana_flasks".into(),
            "Flasks".into(),
            "Mana Flasks".into(),
            None,
        )),
        ("flask", "HybridFlask") => Some((
            "hybrid_flasks".into(),
            "Flasks".into(),
            "Hybrid Flasks".into(),
            None,
        )),
        ("flask", "UtilityFlask") => Some((
            "utility_flasks".into(),
            "Flasks".into(),
            "Utility Flasks".into(),
            None,
        )),
        ("tincture", "Tincture") => Some((
            "tinctures".into(),
            "Flasks".into(),
            "Tinctures".into(),
            None,
        )),

        // Jewels
        ("jewel", "Jewel") => {
            let (pid, lbl) = if tags.iter().any(|t| t == "strjewel") {
                ("crimson_jewel", "Crimson Jewel")
            } else if tags.iter().any(|t| t == "dexjewel") {
                ("viridian_jewel", "Viridian Jewel")
            } else if tags.iter().any(|t| t == "intjewel") {
                ("cobalt_jewel", "Cobalt Jewel")
            } else {
                ("base_jewel", "Base Jewel")
            };
            Some((pid.into(), "Jewels".into(), lbl.into(), None))
        }
        ("abyss_jewel", "AbyssJewel") => {
            let (pid, lbl) = if tags.iter().any(|t| t == "abyss_jewel_melee") {
                ("murderous_eye", "Murderous Eye Jewel")
            } else if tags.iter().any(|t| t == "abyss_jewel_ranged") {
                ("searching_eye", "Searching Eye Jewel")
            } else if tags.iter().any(|t| t == "abyss_jewel_caster") {
                ("hypnotic_eye", "Hypnotic Eye Jewel")
            } else {
                ("ghastly_eye", "Ghastly Eye Jewel")
            };
            Some((pid.into(), "Jewels".into(), lbl.into(), None))
        }
        ("affliction_jewel", "Jewel") => {
            let (pid, lbl) = if tags.iter().any(|t| t == "expansion_jewel_large") {
                ("cluster_large", "Large Cluster Jewel")
            } else if tags.iter().any(|t| t == "expansion_jewel_medium") {
                ("cluster_medium", "Medium Cluster Jewel")
            } else {
                ("cluster_small", "Small Cluster Jewel")
            };
            Some((pid.into(), "Jewels".into(), lbl.into(), None))
        }

        // Maps
        ("area", "Map") => Some(("maps".into(), "Maps".into(), "Maps (T1-T16)".into(), None)),
        _ => None,
    }
}

struct StatTransRule {
    ids: Vec<String>,
    english: Vec<Value>,
}

fn build_stat_translation_index(
    raw: &[Value],
) -> (Vec<StatTransRule>, HashMap<String, Vec<usize>>) {
    let mut rules = Vec::with_capacity(raw.len());
    let mut by_stat: HashMap<String, Vec<usize>> = HashMap::new();
    for item in raw {
        let Some(ids_arr) = item.get("ids").and_then(Value::as_array) else {
            continue;
        };
        let ids: Vec<String> = ids_arr
            .iter()
            .filter_map(|v| v.as_str().map(String::from))
            .collect();
        if ids.is_empty() {
            continue;
        }
        let english = item
            .get("English")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if english.is_empty() {
            continue;
        }
        let idx = rules.len();
        for sid in &ids {
            by_stat.entry(sid.clone()).or_default().push(idx);
        }
        rules.push(StatTransRule { ids, english });
    }
    (rules, by_stat)
}

fn cond_matches_val(cond: &Value, val: i64) -> bool {
    let Some(obj) = cond.as_object() else {
        return true;
    };
    if let Some(min_v) = obj.get("min").and_then(Value::as_i64)
        && val < min_v
    {
        return false;
    }
    if let Some(max_v) = obj.get("max").and_then(Value::as_i64)
        && val > max_v
    {
        return false;
    }
    if obj.get("negated").and_then(Value::as_bool).unwrap_or(false) && val >= 0 {
        return false;
    }
    true
}

static PLACEHOLDER_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\{(\d+)\}").expect("valid placeholder regex"));

static POE_MARKUP_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\[(?:[^\[\]|]*\|)?([^\[\]]+)\]").expect("valid markup regex"));

/// Strip PoE stat-translation tooltip markup such as `[Onslaught]` -> `Onslaught` and
/// `[PlayerItemRarity|Item Rarity]` -> `Item Rarity` so both labels and regexes match real items.
pub fn strip_poe_markup(s: &str) -> String {
    POE_MARKUP_RE.replace_all(s, "$1").into_owned()
}

fn translate_stat_group(
    stats: &[(String, i64, i64)],
    rules: &[StatTransRule],
    by_stat: &HashMap<String, Vec<usize>>,
) -> Option<(String, String)> {
    let mut stat_vals: HashMap<&str, i64> = HashMap::new();
    for (id, lo, hi) in stats {
        // Use midpoint (or max if non-zero) for condition matching
        let rep = if *lo == 0 && *hi == 0 {
            0
        } else if *hi != 0 {
            *hi
        } else {
            *lo
        };
        stat_vals.insert(id.as_str(), rep);
    }

    let mut used_stats: HashSet<String> = HashSet::new();
    let mut label_lines: Vec<String> = Vec::new();
    let mut regex_lines: Vec<String> = Vec::new();

    for (sid, _, _) in stats {
        if used_stats.contains(sid) {
            continue;
        }
        let Some(cand_indices) = by_stat.get(sid) else {
            continue;
        };

        // Pick the translation rule that covers the most of our mod's stats
        let mut best_rule: Option<&StatTransRule> = None;
        let mut best_cover = 0usize;
        for &ridx in cand_indices {
            let r = &rules[ridx];
            let cover = r
                .ids
                .iter()
                .filter(|id| stat_vals.contains_key(id.as_str()))
                .count();
            if cover > best_cover
                || (cover == best_cover && best_rule.is_some_and(|br| r.ids.len() < br.ids.len()))
            {
                best_cover = cover;
                best_rule = Some(r);
            }
        }
        let Some(rule) = best_rule else {
            continue;
        };
        for id in &rule.ids {
            if stat_vals.contains_key(id.as_str()) {
                used_stats.insert(id.clone());
            }
        }

        // Find first matching English template by condition
        let mut chosen: Option<&Value> = None;
        for eng in &rule.english {
            let conds = eng.get("condition").and_then(Value::as_array);
            let ok = match conds {
                None => true,
                Some(arr) => rule.ids.iter().enumerate().all(|(i, id)| {
                    let v = stat_vals.get(id.as_str()).copied().unwrap_or(0);
                    arr.get(i).is_none_or(|c| cond_matches_val(c, v))
                }),
            };
            if ok {
                chosen = Some(eng);
                break;
            }
        }
        let Some(eng) = chosen.or_else(|| rule.english.first()) else {
            continue;
        };
        let Some(tmpl) = eng.get("string").and_then(Value::as_str) else {
            continue;
        };
        let formats: Vec<&str> = eng
            .get("format")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();

        for raw_sub_line in tmpl.split('\n') {
            let cleaned_sub = strip_poe_markup(raw_sub_line.trim());
            let sub_line = cleaned_sub.as_str();
            if sub_line.is_empty() {
                continue;
            }
            // Build human label
            let mut lbl = String::new();
            let mut pat = String::new();
            let mut last = 0usize;
            for cap in PLACEHOLDER_RE.captures_iter(sub_line) {
                let m = cap.get(0).unwrap();
                let lit = &sub_line[last..m.start()];
                lbl.push_str(lit);
                pat.push_str(&regex::escape(lit));

                let idx: usize = cap[1].parse().unwrap_or(0);
                let fmt = formats.get(idx).copied().unwrap_or("#");
                if fmt == "+#" {
                    lbl.push_str("+#");
                    pat.push_str(r"\+?\d+(?:\.\d+)?(?:\([^)]*\))?");
                } else {
                    lbl.push('#');
                    pat.push_str(r"\d+(?:\.\d+)?(?:\([^)]*\))?");
                }
                last = m.end();
            }
            let tail = &sub_line[last..];
            lbl.push_str(tail);
            pat.push_str(&regex::escape(tail));

            if !lbl.trim().is_empty() {
                label_lines.push(lbl);
                regex_lines.push(pat);
            }
        }
    }

    if label_lines.is_empty() {
        return None;
    }

    let label = label_lines.join(" / ");
    let regex = if regex_lines.len() == 1 {
        format!(r"\A[^\n]*{}\z", regex_lines[0])
    } else {
        regex_lines.join(r"\n")
    };
    Some((label, regex))
}

fn format_stat_values(stats: &[(String, i64, i64)]) -> String {
    let mut parts = Vec::new();
    for (_, lo, hi) in stats {
        if *lo == 0 && *hi == 0 {
            continue;
        }
        if lo == hi {
            parts.push(lo.to_string());
        } else {
            parts.push(format!("{lo}-{hi}"));
        }
    }
    parts.join(" / ")
}

fn support_gem_display_name(granted_effect_id: &str) -> Option<String> {
    let rest = granted_effect_id.strip_prefix("Support")?;
    if rest.is_empty() || rest.ends_with("Triggered") {
        return None;
    }
    let exact = match rest {
        "CastOnCriticalStrike" => "Cast On Critical Strike",
        "CastWhileChannelling" => "Cast while Channelling",
        "CastOnMeleeKill" => "Cast on Melee Kill",
        "CastWhenDamageTaken" => "Cast when Damage Taken",
        "IncreasedAreaOfEffect" => "Increased Area of Effect",
        "EnduranceChargeOnMeleeStun" => "Endurance Charge on Melee Stun",
        "ElementalDamageWithAttacks" => "Elemental Damage with Attacks",
        "PowerChargeOnCritical" => "Power Charge On Critical",
        "TrapAndMineDamage" => "Trap and Mine Damage",
        "ChanceToBleed" => "Chance to Bleed",
        "ChanceToPoison" => "Chance to Poison",
        _ => "",
    };
    if !exact.is_empty() {
        return Some(exact.to_string());
    }
    let mut out = String::with_capacity(rest.len() + 4);
    for (i, ch) in rest.chars().enumerate() {
        if i > 0 && ch.is_uppercase() {
            out.push(' ');
        }
        out.push(ch);
    }
    Some(out)
}

fn extract_support_gems(m: &Value) -> Vec<(u64, String)> {
    let mut out = Vec::new();
    if let Some(arr) = m.get("grants_effects").and_then(Value::as_array) {
        for ge in arr {
            let Some(id) = ge.get("granted_effect_id").and_then(Value::as_str) else {
                continue;
            };
            let Some(name) = support_gem_display_name(id) else {
                continue;
            };
            let lvl = ge.get("level").and_then(Value::as_u64).unwrap_or(1);
            if !out.iter().any(|(_, n)| n == &name) {
                out.push((lvl, name));
            }
        }
    }
    out
}

fn clean_repoe_mod_lines(raw_text: &str, stats: &[(String, i64, i64)]) -> Vec<String> {
    let mut lines: Vec<String> = raw_text
        .split('\n')
        .map(|ln| strip_poe_markup(ln.trim()))
        .filter(|ln| !ln.is_empty())
        .collect();
    let has_nearby_display = stats
        .iter()
        .any(|(id, _, _)| id.starts_with("local_display_nearby_enemy"));
    if has_nearby_display
        && lines.len() >= 2
        && (lines[0].starts_with("Enemies within ") || lines[0].starts_with("Nearby Enemies "))
    {
        lines.truncate(1);
    }
    lines
}

static REPOE_VAL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"([+-]?)\((-?\d+(?:\.\d+)?)-(-?\d+(?:\.\d+)?)\)|([+-])(\d+(?:\.\d+)?)|(\d+(?:\.\d+)?)%",
    )
    .expect("valid repoe val regex")
});

fn format_range_pair(a: &str, b: &str) -> String {
    match (a.parse::<f64>(), b.parse::<f64>()) {
        (Ok(fa), Ok(fb)) if fa > fb => format!("{b}-{a}"),
        _ => format!("{a}-{b}"),
    }
}

/// Build `(label, regex, tier_values)` directly from RePoE's pre-translated `"text"` field
/// plus any `"Socketed Gems are Supported by Level # ..."` from `grants_effects`.
fn build_from_repoe_text(
    raw_text: &str,
    support_gems: &[(u64, String)],
    stats: &[(String, i64, i64)],
) -> Option<(String, String, String)> {
    let text_lines = clean_repoe_mod_lines(raw_text, stats);
    if text_lines.is_empty() && support_gems.is_empty() {
        return None;
    }

    let mut label_lines: Vec<String> = Vec::new();
    let mut regex_lines: Vec<String> = Vec::new();
    let mut val_parts: Vec<String> = Vec::new();

    let already_has_supported = text_lines.iter().any(|l| l.contains("Supported by"));
    if !already_has_supported {
        for (lvl, gem) in support_gems {
            label_lines.push(format!("Socketed Gems are Supported by Level # {gem}"));
            regex_lines.push(format!(
                r"Socketed Gems are Supported by Level \d+(?:\([^)]*\))? {}",
                regex::escape(gem)
            ));
            val_parts.push(format!("Lv {lvl}"));
        }
    }

    for line in &text_lines {
        let mut lbl = String::new();
        let mut pat = String::new();
        let mut last = 0usize;

        for cap in REPOE_VAL_RE.captures_iter(line) {
            let m = cap.get(0).unwrap();
            let lit = &line[last..m.start()];
            lbl.push_str(lit);
            pat.push_str(&regex::escape(lit));

            if let (Some(a), Some(b)) = (cap.get(2), cap.get(3)) {
                let sign = cap.get(1).map(|s| s.as_str()).unwrap_or("");
                if sign == "+" {
                    lbl.push_str("+#");
                    pat.push_str(r"\+?\d+(?:\.\d+)?(?:\([^)]*\))?");
                } else if sign == "-" {
                    lbl.push_str("-#");
                    pat.push_str(r"-\d+(?:\.\d+)?(?:\([^)]*\))?");
                } else {
                    lbl.push('#');
                    pat.push_str(r"\d+(?:\.\d+)?(?:\([^)]*\))?");
                }
                let rng = format_range_pair(a.as_str(), b.as_str());
                if sign == "-" {
                    val_parts.push(format!("-{rng}"));
                } else {
                    val_parts.push(rng);
                }
            } else if let (Some(sign_m), Some(num_m)) = (cap.get(4), cap.get(5)) {
                let sign = sign_m.as_str();
                if sign == "+" {
                    lbl.push_str("+#");
                    pat.push_str(r"\+?\d+(?:\.\d+)?(?:\([^)]*\))?");
                    val_parts.push(num_m.as_str().to_string());
                } else {
                    lbl.push_str("-#");
                    pat.push_str(r"-\d+(?:\.\d+)?(?:\([^)]*\))?");
                    val_parts.push(format!("-{}", num_m.as_str()));
                }
            } else if let Some(pct_num) = cap.get(6) {
                // Keep fixed "per 1%" ratio phrases literal (e.g. "per 1% Chance to Block")
                if lit.ends_with("per ") {
                    lbl.push_str(m.as_str());
                    pat.push_str(&regex::escape(m.as_str()));
                } else {
                    lbl.push_str("#%");
                    pat.push_str(r"\d+(?:\.\d+)?(?:\([^)]*\))?%");
                    val_parts.push(format!("{}%", pct_num.as_str()));
                }
            }
            last = m.end();
        }
        let tail = &line[last..];
        lbl.push_str(tail);
        pat.push_str(&regex::escape(tail));

        if !lbl.trim().is_empty() {
            label_lines.push(lbl);
            regex_lines.push(pat);
        }
    }

    if label_lines.is_empty() {
        return None;
    }

    let label = label_lines.join(" / ");
    let regex = if regex_lines.len() == 1 {
        format!(r"\A[^\n]*{}\z", regex_lines[0])
    } else {
        regex_lines.join(r"\n")
    };
    let values = val_parts.join(" / ");
    Some((label, regex, values))
}

fn format_elevated_desc(
    raw_text: &str,
    support_gems: &[(u64, String)],
    stats: &[(String, i64, i64)],
) -> Option<String> {
    let lines = clean_repoe_mod_lines(raw_text, stats);
    let mut parts: Vec<String> = Vec::new();
    let already_has_supported = lines.iter().any(|l| l.contains("Supported by"));
    if !already_has_supported {
        for (lvl, gem) in support_gems {
            parts.push(format!("Socketed Gems are Supported by Level {lvl} {gem}"));
        }
    }
    parts.extend(lines);
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" / "))
    }
}

fn detect_mod_source(spawn_weights: &[(String, u32)]) -> &'static str {
    let pos_tags: Vec<&str> = spawn_weights
        .iter()
        .filter(|(_, w)| *w > 0)
        .map(|(t, _)| t.as_str())
        .collect();
    if pos_tags.is_empty() {
        return "none";
    }
    for (inf_key, _, suf) in INFLUENCE_KEYS {
        if pos_tags.iter().all(|t| t.ends_with(suf)) {
            return inf_key;
        }
    }
    "base"
}

/// Compile RePoE's `base_items.min.json`, `mods.min.json`, and `stat_translations.min.json`
/// into a compact PoEDB-structured `ModDb`.
pub fn compile_repoe_files(
    base_items_path: &Path,
    mods_path: &Path,
    stat_translations_path: &Path,
) -> Result<ModDb, String> {
    let bi_text = fs::read_to_string(base_items_path)
        .map_err(|e| format!("Failed to read base_items: {e}"))?;
    let mods_text =
        fs::read_to_string(mods_path).map_err(|e| format!("Failed to read mods: {e}"))?;
    let st_text = fs::read_to_string(stat_translations_path)
        .map_err(|e| format!("Failed to read stat_translations: {e}"))?;

    let bi_val: Value =
        serde_json::from_str(&bi_text).map_err(|e| format!("Invalid base_items JSON: {e}"))?;
    let mods_val: Value =
        serde_json::from_str(&mods_text).map_err(|e| format!("Invalid mods JSON: {e}"))?;
    let st_val: Value = serde_json::from_str(&st_text)
        .map_err(|e| format!("Invalid stat_translations JSON: {e}"))?;

    // 1. Build PoEDB ItemProfiles + base_name_to_profile from base_items.min.json
    let mut profiles_map: BTreeMap<String, ItemProfile> = BTreeMap::new();
    let mut base_name_to_profile: BTreeMap<String, String> = BTreeMap::new();

    if let Some(bi_obj) = bi_val.as_object() {
        for v in bi_obj.values() {
            if v.get("release_state").and_then(Value::as_str) != Some("released") {
                continue;
            }
            let domain = v.get("domain").and_then(Value::as_str).unwrap_or("");
            let item_class = v.get("item_class").and_then(Value::as_str).unwrap_or("");
            let name = v.get("name").and_then(Value::as_str).unwrap_or("").trim();
            let tags: Vec<String> = v
                .get("tags")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|t| t.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default();

            let Some((pid, group, label, inf_pref)) = classify_base_item(domain, item_class, &tags)
            else {
                continue;
            };

            if !name.is_empty() && domain != "area" {
                base_name_to_profile.insert(name.to_string(), pid.clone());
            }

            // Use representative clean tags (drop per-item noise like `not_for_sale`, `top_tier_base_item_type`, `demigods`, `maraketh`)
            let clean_tags: Vec<String> = tags
                .into_iter()
                .filter(|t| {
                    !matches!(
                        t.as_str(),
                        "not_for_sale"
                            | "top_tier_base_item_type"
                            | "demigods"
                            | "maraketh"
                            | "atlas_base_type"
                            | "ritual_base_type"
                            | "expedition_base_type"
                            | "heist_base_type"
                    )
                })
                .collect();

            profiles_map
                .entry(pid.clone())
                .and_modify(|existing| {
                    // Keep the intersection-like cleanest canonical set (prefer shorter tag list without exotic base tags)
                    if !clean_tags.is_empty() && clean_tags.len() < existing.tags.len() {
                        existing.tags = clean_tags.clone();
                    }
                })
                .or_insert_with(|| ItemProfile {
                    id: pid,
                    group,
                    label,
                    domain: domain.to_string(),
                    tags: clean_tags,
                    influence_prefix: inf_pref,
                });
        }
    }

    // Order profiles cleanly by PoEDB group order, then label
    let mut item_profiles: Vec<ItemProfile> = profiles_map.into_values().collect();
    item_profiles.sort_by(|a, b| {
        let ga = POEDB_GROUPS
            .iter()
            .position(|g| *g == a.group)
            .unwrap_or(99);
        let gb = POEDB_GROUPS
            .iter()
            .position(|g| *g == b.group)
            .unwrap_or(99);
        ga.cmp(&gb).then_with(|| a.label.cmp(&b.label))
    });

    // 2. Build stat translation index
    let st_arr = st_val
        .as_array()
        .ok_or_else(|| "stat_translations.min.json must be an array".to_string())?;
    let (st_rules, st_by_stat) = build_stat_translation_index(st_arr);

    // 3. Group craftable mods into ModDbEntry buckets
    let allowed_domains: HashSet<&str> = [
        "item",
        "flask",
        "jewel",
        "abyss_jewel",
        "affliction_jewel",
        "area",
        "tincture",
    ]
    .into_iter()
    .collect();

    struct GroupAccum {
        id: String,
        label: String,
        kind: String,
        domain: String,
        source: String,
        grp_name: String,
        stat_ids: HashSet<String>,
        mod_tags: BTreeSet<String>,
        regex: String,
        spawn_weights: Vec<(String, u32)>,
        raw_tiers: Vec<(String, u32, u32, i64, String)>, // (name, ilvl, weight, sort_mag, values)
    }

    struct ElevatedCandidate {
        kind: String,
        grp_name: String,
        tags: HashSet<String>,
        stat_ids: HashSet<String>,
        desc: String,
    }

    let mut groups: HashMap<String, GroupAccum> = HashMap::new();
    let mut elevated_candidates: Vec<ElevatedCandidate> = Vec::new();

    if let Some(mods_obj) = mods_val.as_object() {
        for (mod_key, m) in mods_obj {
            let domain = m.get("domain").and_then(Value::as_str).unwrap_or("");
            if !allowed_domains.contains(domain) {
                continue;
            }
            let gen_type = m
                .get("generation_type")
                .and_then(Value::as_str)
                .unwrap_or("");
            if gen_type != "prefix" && gen_type != "suffix" {
                continue;
            }

            let stats: Vec<(String, i64, i64)> = m
                .get("stats")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|s| {
                            let id = s.get("id")?.as_str()?.to_string();
                            let lo = s.get("min")?.as_i64().unwrap_or(0);
                            let hi = s.get("max")?.as_i64().unwrap_or(0);
                            Some((id, lo, hi))
                        })
                        .collect()
                })
                .unwrap_or_default();
            if stats.is_empty() {
                continue;
            }

            let grp_name = m
                .get("groups")
                .and_then(Value::as_array)
                .and_then(|a| a.first())
                .and_then(Value::as_str)
                .unwrap_or("misc");
            let name = m
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let raw_text = m.get("text").and_then(Value::as_str).unwrap_or("");
            let support_gems = extract_support_gems(m);

            let spawn_weights: Vec<(String, u32)> = m
                .get("spawn_weights")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|sw| {
                            let tag = sw.get("tag")?.as_str()?.to_string();
                            let w = sw.get("weight")?.as_u64()? as u32;
                            Some((tag, w))
                        })
                        .collect()
                })
                .unwrap_or_default();

            // Capture Maven / Orb of Dominance Elevated tiers (they have weight 0 in spawn_weights
            // because they can only be created via Orb of Dominance on Armour slots).
            // Note: do NOT match `"Uber"` — RePoE names Shaper mods with `"Uber"`!
            let is_elevated = domain == "item"
                && (mod_key.contains("Maven")
                    || name.starts_with("Elevated ")
                    || name == "of Elevation");
            if is_elevated {
                let desc = format_elevated_desc(raw_text, &support_gems, &stats).or_else(|| {
                    translate_stat_group(&stats, &st_rules, &st_by_stat).map(|(el_lbl, _)| {
                        let vals = format_stat_values(&stats);
                        if vals.is_empty() {
                            el_lbl
                        } else {
                            format!("{el_lbl} ({vals})")
                        }
                    })
                });
                if let Some(desc) = desc {
                    let tags: HashSet<String> = spawn_weights
                        .iter()
                        .map(|(t, _)| t.clone())
                        .filter(|t| t != "default")
                        .collect();
                    let stat_ids: HashSet<String> =
                        stats.iter().map(|(s, _, _)| s.clone()).collect();
                    elevated_candidates.push(ElevatedCandidate {
                        kind: gen_type.to_string(),
                        grp_name: grp_name.to_string(),
                        tags,
                        stat_ids,
                        desc,
                    });
                }
                continue;
            }

            let source = detect_mod_source(&spawn_weights);
            if source == "none" {
                continue;
            }
            // Skip special vendor/essence/delve-only mods whose only positive tags are non-rollable
            let pos_tags: Vec<&str> = spawn_weights
                .iter()
                .filter(|(_, w)| *w > 0)
                .map(|(t, _)| t.as_str())
                .collect();
            if pos_tags.is_empty() {
                continue;
            }

            // Prefer RePoE's pre-translated `"text"` + `grants_effects` (has all index_handlers,
            // signs, decimals, and conditions already applied); fall back to stat_translations.
            let Some((label, regex, values)) =
                build_from_repoe_text(raw_text, &support_gems, &stats).or_else(|| {
                    translate_stat_group(&stats, &st_rules, &st_by_stat)
                        .map(|(l, r)| (l, r, format_stat_values(&stats)))
                })
            else {
                continue;
            };
            // Verify regex compiles cleanly
            if Regex::new(&regex).is_err() {
                continue;
            }

            let ilvl = m.get("required_level").and_then(Value::as_u64).unwrap_or(1) as u32;
            let rep_weight = spawn_weights
                .iter()
                .find(|(_, w)| *w > 0)
                .map(|(_, w)| *w)
                .unwrap_or(100);
            let sort_mag: i64 = stats.iter().map(|(_, lo, hi)| lo.abs().max(hi.abs())).sum();

            let mut stat_sig: Vec<&str> = stats.iter().map(|(s, _, _)| s.as_str()).collect();
            stat_sig.sort_unstable();
            let sw_sig: String = spawn_weights
                .iter()
                .map(|(t, w)| format!("{t}:{}", if *w > 0 { 1 } else { 0 }))
                .collect::<Vec<_>>()
                .join(",");

            let bucket_key = format!(
                "{domain}:{gen_type}:{source}:{grp_name}:{}:{sw_sig}",
                stat_sig.join("+")
            );

            let entry_tags: Vec<String> = m
                .get("implicit_tags")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|t| t.as_str().and_then(normalize_poedb_tag).map(String::from))
                        .collect()
                })
                .unwrap_or_default();

            let acc = groups
                .entry(bucket_key.clone())
                .or_insert_with(|| GroupAccum {
                    id: bucket_key,
                    label: label.clone(),
                    kind: gen_type.to_string(),
                    domain: domain.to_string(),
                    source: source.to_string(),
                    grp_name: grp_name.to_string(),
                    stat_ids: stats.iter().map(|(s, _, _)| s.clone()).collect(),
                    mod_tags: BTreeSet::new(),
                    regex,
                    spawn_weights: spawn_weights.clone(),
                    raw_tiers: Vec::new(),
                });
            for t in entry_tags {
                acc.mod_tags.insert(t);
            }
            acc.raw_tiers
                .push((name, ilvl, rep_weight, sort_mag, values));
        }
    }

    // Finalize entries with sorted T1..Tn tiers and deduped IDs
    let mut mods: Vec<ModDbEntry> = Vec::with_capacity(groups.len());
    for (_, mut acc) in groups {
        // Sort descending by required ilvl first (in PoE, T1 always has the highest ilvl),
        // then descending by stat magnitude as tiebreaker for equal-ilvl tiers.
        acc.raw_tiers
            .sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.3.cmp(&a.3)));
        // Dedup identical (name, ilvl) tiers
        let mut tiers: Vec<ModTierInfo> = Vec::new();
        for (name, ilvl, weight, _, values) in acc.raw_tiers {
            if tiers
                .last()
                .is_some_and(|prev| prev.name == name && prev.ilvl == ilvl)
            {
                continue;
            }
            let tier_num = (tiers.len() + 1) as u32;
            tiers.push(ModTierInfo {
                tier: tier_num,
                name,
                ilvl,
                weight,
                values,
            });
        }
        if tiers.is_empty() {
            continue;
        }
        // Attach Elevated description ONLY when a Maven mod matches (kind, group) AND shares
        // at least one positive influence slot tag (so weapons/jewellery never get false [ELEV]).
        let elevated = if acc.source != "base" {
            let pos_slot_tags: HashSet<&str> = acc
                .spawn_weights
                .iter()
                .filter(|(_, w)| *w > 0)
                .map(|(t, _)| t.as_str())
                .collect();
            let matching: Vec<&ElevatedCandidate> = elevated_candidates
                .iter()
                .filter(|el| {
                    el.kind == acc.kind
                        && el.grp_name == acc.grp_name
                        && el.tags.iter().any(|t| pos_slot_tags.contains(t.as_str()))
                })
                .collect();
            matching
                .iter()
                .copied()
                .find(|el| el.stat_ids.iter().any(|s| acc.stat_ids.contains(s)))
                .or_else(|| (matching.len() == 1).then(|| matching[0]))
                .map(|el| el.desc.clone())
        } else {
            None
        };
        mods.push(ModDbEntry {
            id: acc.id,
            label: acc.label,
            kind: acc.kind,
            domain: acc.domain,
            source: acc.source,
            mod_tags: acc.mod_tags.into_iter().collect(),
            regex: acc.regex,
            spawn_weights: acc.spawn_weights,
            tiers,
            elevated,
        });
    }

    mods.sort_by(|a, b| {
        a.domain
            .cmp(&b.domain)
            .then_with(|| a.source.cmp(&b.source))
            .then_with(|| a.kind.cmp(&b.kind))
            .then_with(|| a.label.cmp(&b.label))
    });

    Ok(ModDb {
        version: "repoe-live".into(),
        item_profiles,
        base_name_to_profile,
        mods,
        map_mod_concepts_cache: std::sync::OnceLock::new(),
    })
}

/// Download latest RePoE GGPK exports natively via `ureq` (zero `curl` dependency)
/// and compile into `dest` (`~/.config/poe-alt/mod_db.json`).
pub fn sync_mod_db_from_repoe(dest: &Path) -> Result<ModDbSummary, String> {
    let tmp = std::env::temp_dir().join(format!("poe-craft-repoe-{}", std::process::id()));
    let _ = fs::create_dir_all(&tmp);

    let files = [
        ("base_items.min.json", tmp.join("base_items.min.json")),
        ("mods.min.json", tmp.join("mods.min.json")),
        (
            "stat_translations.min.json",
            tmp.join("stat_translations.min.json"),
        ),
    ];

    let agent = ureq::AgentBuilder::new()
        .timeout(std::time::Duration::from_secs(45))
        .build();

    for (fname, out_path) in &files {
        let url = format!("{REPOE_BASE_URL}/{fname}");
        let resp = agent.get(&url).call().map_err(|e| {
            let _ = fs::remove_dir_all(&tmp);
            format!("Failed to download {url}: {e}")
        })?;
        let mut bytes = Vec::with_capacity(4 * 1024 * 1024);
        resp.into_reader()
            .take(64 * 1024 * 1024)
            .read_to_end(&mut bytes)
            .map_err(|e| {
                let _ = fs::remove_dir_all(&tmp);
                format!("Failed to read response from {url}: {e}")
            })?;
        fs::write(out_path, &bytes).map_err(|e| {
            let _ = fs::remove_dir_all(&tmp);
            format!("Failed to write temp file: {e}")
        })?;
    }

    let db = compile_repoe_files(&files[0].1, &files[1].1, &files[2].1);
    let _ = fs::remove_dir_all(&tmp);
    let db = db?;

    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("Failed to create config dir: {e}"))?;
    }
    let json_text =
        serde_json::to_string(&db).map_err(|e| format!("Failed to serialize mod DB: {e}"))?;
    fs::write(dest, json_text).map_err(|e| format!("Failed to write {}: {e}", dest.display()))?;

    let tiers: usize = db.mods.iter().map(|m| m.tiers.len()).sum();
    Ok(ModDbSummary {
        profiles: db.item_profiles.len(),
        base_names: db.base_name_to_profile.len(),
        mods: db.mods.len(),
        tiers,
        path: dest.to_path_buf(),
    })
}
