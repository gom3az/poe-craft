//! Visual Recipe Builder data model & declarative JSON rule compiler.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::matcher::compile_regex;
use crate::mod_db::{
    INFLUENCE_KEYS, ModDb, ModQuery, ModSearchHit, OddsEstimate, POEDB_GROUPS, ScannedModCandidate,
    generalize_scanned_mod,
};
use crate::parser::ParsedItem;
use crate::recipe::{MatcherKind, Recipe};

pub const PDPS_CHOICES: &[Option<u32>] =
    &[None, Some(500), Some(600), Some(700), Some(800), Some(900)];

pub const TIER_CHOICES: &[Option<u32>] =
    &[Some(1), Some(2), Some(3), Some(4), Some(5), Some(6), None];

pub const ILVL_CHOICES: &[Option<u32>] = &[
    None,
    Some(86),
    Some(85),
    Some(84),
    Some(83),
    Some(82),
    Some(75),
    Some(68),
];

pub fn format_tier(t: Option<u32>) -> String {
    match t {
        Some(0) => "T0 Elev".into(),
        Some(1) => "T1".into(),
        Some(n) => format!("T1-T{n}"),
        None => "Any".into(),
    }
}

pub fn next_tier(cur: Option<u32>) -> Option<u32> {
    let idx = TIER_CHOICES.iter().position(|x| *x == cur).unwrap_or(0);
    TIER_CHOICES[(idx + 1) % TIER_CHOICES.len()]
}

/// Returns the ordered list of valid `max_tier` options that actually exist for a mod at `ilvl`.
/// Includes `Some(0)` (`T0 Elev`) when the mod has an elevated tier, excludes non-existent tiers
/// and tiers blocked by `ilvl`, and folds the worst tier into `None` (`Any` / `1T`).
pub fn valid_tier_options_for_entry(
    entry: Option<&crate::mod_db::ModDbEntry>,
    ilvl: Option<u32>,
) -> Vec<Option<u32>> {
    let Some(e) = entry else {
        return TIER_CHOICES.to_vec();
    };
    let mut eligible: Vec<u32> = e
        .tiers
        .iter()
        .filter(|tr| ilvl.is_none_or(|il| tr.ilvl <= il))
        .map(|tr| tr.tier)
        .collect();
    if eligible.is_empty() {
        eligible = e.tiers.iter().map(|tr| tr.tier).collect();
    }
    eligible.sort_unstable();
    eligible.dedup();

    let mut opts = Vec::new();
    if e.elevated.is_some() {
        opts.push(Some(0));
    }
    if e.tiers.len() <= 1 {
        opts.push(None);
        return opts;
    }
    if eligible.len() <= 1 {
        if let Some(&only_t) = eligible.first() {
            opts.push(Some(only_t));
        }
        opts.push(None);
        return opts;
    }
    let max_valid = *eligible.last().unwrap_or(&1);
    for t in eligible {
        if t < max_valid {
            opts.push(Some(t));
        }
    }
    opts.push(None);
    opts
}

/// Cycle `max_tier` strictly across tiers that actually exist on `entry` (including `T0 Elev`).
pub fn next_tier_for_entry(
    cur: Option<u32>,
    entry: Option<&crate::mod_db::ModDbEntry>,
    ilvl: Option<u32>,
) -> Option<u32> {
    let opts = valid_tier_options_for_entry(entry, ilvl);
    if opts.is_empty() {
        return None;
    }
    if let Some(idx) = opts.iter().position(|x| *x == cur) {
        opts[(idx + 1) % opts.len()]
    } else if cur == Some(1) && opts.len() == 2 && opts[0] == Some(0) && opts[1].is_none() {
        // Legacy 1-tier elevated mod stored as `Some(1)`: clicking advances directly to `T0 Elev`.
        Some(0)
    } else if opts.contains(&Some(1)) {
        Some(1)
    } else {
        opts[0]
    }
}

/// Clamp a requested `max_tier` (e.g. from the global MaxTier default) to the closest valid tier
/// that actually exists on `entry` at `ilvl`.
pub fn clamp_tier_for_entry(
    target: Option<u32>,
    entry: Option<&crate::mod_db::ModDbEntry>,
    ilvl: Option<u32>,
) -> Option<u32> {
    let Some(e) = entry else {
        return target;
    };
    let t = target?;
    let opts = valid_tier_options_for_entry(Some(e), ilvl);
    if t == 0 {
        return if e.elevated.is_some() {
            Some(0)
        } else {
            opts.iter().copied().find(|x| x.is_some()).flatten()
        };
    }
    if opts.contains(&Some(t)) {
        return Some(t);
    }
    if let Some(next_up) = opts
        .iter()
        .filter_map(|&x| x.filter(|&v| v > 0 && v >= t))
        .min()
    {
        return Some(next_up);
    }
    None
}

/// Human-friendly tier label for a specific mod chip (`T0 Elev`, `1T`, `T1`, `T2-T4`, `Any`).
pub fn format_tier_for_entry(
    t: Option<u32>,
    entry: Option<&crate::mod_db::ModDbEntry>,
    ilvl: Option<u32>,
) -> String {
    if t == Some(0) {
        return "T0 Elev".into();
    }
    let Some(e) = entry else {
        return format_tier(t);
    };
    if e.tiers.len() <= 1 {
        return "1T".into();
    }
    let top_eligible = e
        .tiers
        .iter()
        .filter(|tr| ilvl.is_none_or(|il| tr.ilvl <= il))
        .map(|tr| tr.tier)
        .min()
        .unwrap_or(1);
    match t {
        None => "Any".into(),
        Some(n) if n <= top_eligible => format!("T{top_eligible}"),
        Some(n) => {
            let max_valid = e
                .tiers
                .iter()
                .filter(|tr| ilvl.is_none_or(|il| tr.ilvl <= il))
                .map(|tr| tr.tier)
                .max()
                .unwrap_or(e.tiers.len() as u32);
            if n >= max_valid {
                "Any".into()
            } else if top_eligible > 1 {
                format!("T{top_eligible}-T{n}")
            } else {
                format!("T1-T{n}")
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CraftOrb {
    Transmute,
    Alt,
    Aug,
    Regal,
    Exalt,
    Annul,
    Chaos,
    Alch,
    Scour,
    Essence,
}

impl CraftOrb {
    pub const ALL: &'static [CraftOrb] = &[
        CraftOrb::Transmute,
        CraftOrb::Alt,
        CraftOrb::Aug,
        CraftOrb::Regal,
        CraftOrb::Exalt,
        CraftOrb::Annul,
        CraftOrb::Chaos,
        CraftOrb::Alch,
        CraftOrb::Scour,
        CraftOrb::Essence,
    ];

    pub const DEFAULT_SET: &'static [CraftOrb] = &[
        CraftOrb::Transmute,
        CraftOrb::Alt,
        CraftOrb::Aug,
        CraftOrb::Scour,
    ];

    pub fn slot_key(self) -> &'static str {
        match self {
            Self::Transmute => "transmute",
            Self::Alt => "alt",
            Self::Aug => "aug",
            Self::Regal => "regal",
            Self::Exalt => "exalt",
            Self::Annul => "annul",
            Self::Chaos => "chaos",
            Self::Alch => "alch",
            Self::Scour => "scour",
            Self::Essence => "essence",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::Transmute => "Trans",
            Self::Alt => "Alt",
            Self::Aug => "Aug",
            Self::Regal => "Regal",
            Self::Exalt => "Exalt",
            Self::Annul => "Annul",
            Self::Chaos => "Chaos",
            Self::Alch => "Alch",
            Self::Scour => "Scour",
            Self::Essence => "Essence",
        }
    }

    pub fn tooltip(self) -> &'static str {
        match self {
            Self::Transmute => "Upgrade Normal items to Magic",
            Self::Alt => "Reroll Magic items with Orb of Alteration",
            Self::Aug => "Add a 2nd mod to 1-mod Magic items (respects SmartAug)",
            Self::Regal => "Upgrade a matching Magic item to Rare (sets Rare as craft goal)",
            Self::Exalt => "Slam an open wanted affix slot on a partial-hit Rare",
            Self::Annul => "Try removing an unwanted/excluded mod while keeping a wanted mod",
            Self::Chaos => "Reroll missed Rare items with Chaos Orb",
            Self::Alch => "Upgrade Normal items directly to Rare with Orb of Alchemy",
            Self::Scour => "Scour missed Rare (or Magic in Rare loops) back to Normal",
            Self::Essence => "Upgrade Normal or reroll missed Rare items with an Essence",
        }
    }

    pub fn default_limit(self) -> u32 {
        match self {
            Self::Transmute => 40,
            Self::Alt => 2000,
            Self::Aug => 800,
            Self::Regal => 40,
            Self::Exalt => 25,
            Self::Annul => 20,
            Self::Chaos => 500,
            Self::Alch => 500,
            Self::Scour => 500,
            Self::Essence => 200,
        }
    }

    pub fn from_slot_key(slot: &str) -> Option<Self> {
        match slot.trim().to_ascii_lowercase().as_str() {
            "transmute" | "trans" => Some(Self::Transmute),
            "alt" | "alteration" => Some(Self::Alt),
            "aug" | "augmentation" => Some(Self::Aug),
            "regal" => Some(Self::Regal),
            "exalt" | "exalted" => Some(Self::Exalt),
            "annul" | "annulment" => Some(Self::Annul),
            "chaos" => Some(Self::Chaos),
            "alch" | "alchemy" => Some(Self::Alch),
            "scour" | "scouring" => Some(Self::Scour),
            "essence" | "ess" => Some(Self::Essence),
            _ => None,
        }
    }
}

pub fn canonicalize_orbs(orbs: &[CraftOrb]) -> Vec<CraftOrb> {
    CraftOrb::ALL
        .iter()
        .copied()
        .filter(|o| orbs.contains(o))
        .collect()
}

/// Legacy preset enum retained solely to migrate older saved `recipes.json` specs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum LegacyCraftMethod {
    AltAug,
    AltRegal,
    RegalExalt,
    Chaos,
    AlchScour,
}

impl LegacyCraftMethod {
    fn into_orbs(self, scour_rare: bool, use_annul: bool) -> Vec<CraftOrb> {
        let mut out = match self {
            Self::AltAug => {
                let mut v = vec![CraftOrb::Transmute, CraftOrb::Alt, CraftOrb::Aug];
                if scour_rare {
                    v.push(CraftOrb::Scour);
                }
                v
            }
            Self::AltRegal => vec![
                CraftOrb::Transmute,
                CraftOrb::Alt,
                CraftOrb::Aug,
                CraftOrb::Regal,
                CraftOrb::Scour,
            ],
            Self::RegalExalt => vec![
                CraftOrb::Transmute,
                CraftOrb::Alt,
                CraftOrb::Aug,
                CraftOrb::Regal,
                CraftOrb::Exalt,
                CraftOrb::Scour,
            ],
            Self::Chaos => vec![CraftOrb::Chaos],
            Self::AlchScour => vec![CraftOrb::Alch, CraftOrb::Scour],
        };
        if use_annul && !out.contains(&CraftOrb::Annul) {
            out.push(CraftOrb::Annul);
        }
        canonicalize_orbs(&out)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum MatchLogic {
    #[default]
    Any1,
    AtLeast2,
    AtLeast3,
    All,
}

impl MatchLogic {
    pub const ALL: &'static [MatchLogic] = &[
        MatchLogic::Any1,
        MatchLogic::All,
        MatchLogic::AtLeast2,
        MatchLogic::AtLeast3,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Any1 => "OR (Any 1)",
            Self::All => "AND (All)",
            Self::AtLeast2 => "2+ Mods",
            Self::AtLeast3 => "3+ Mods",
        }
    }

    pub fn label_for_groups(self, multi_group: bool) -> &'static str {
        if !multi_group {
            return self.label();
        }
        match self {
            Self::Any1 => "(A|…) AND (B|…)",
            Self::All => "(A&…) OR (B&…)",
            Self::AtLeast2 => "2+/grp AND",
            Self::AtLeast3 => "3+/grp AND",
        }
    }

    pub fn next(self) -> Self {
        let idx = Self::ALL.iter().position(|m| *m == self).unwrap_or(0);
        Self::ALL[(idx + 1) % Self::ALL.len()]
    }
}

pub const MOD_GROUPS: &[char] = &['A', 'B', 'C'];

pub fn next_mod_group(cur: char) -> char {
    match cur {
        'A' => 'B',
        'B' => 'C',
        _ => 'A',
    }
}

fn default_mod_group() -> char {
    'A'
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ModRole {
    #[default]
    Want,
    Exclude,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BuilderModChoice {
    pub id: String,
    pub label: String,
    pub regex: String,
    pub kind: String, // "any" | "prefix" | "suffix"
    pub max_tier: Option<u32>,
    #[serde(default)]
    pub role: ModRole,
    #[serde(default = "default_mod_group")]
    pub group: char,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(from = "BuilderSpecSerde")]
pub struct BuilderSpec {
    pub id: String,
    pub name: String,
    pub group: String,
    pub profile_id: Option<String>,
    /// Specific base type name for trade search (e.g. "Sorcerer Boots"). Optional.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_name: Option<String>,
    pub ilvl: Option<u32>,
    pub influences: Vec<String>,
    pub orbs: Vec<CraftOrb>,
    pub match_logic: MatchLogic,
    pub default_max_tier: Option<u32>,
    pub min_pdps: Option<u32>,
    pub smart_aug: bool,
    pub include_fractured: bool,
    pub mods: Vec<BuilderModChoice>,
}

#[derive(Debug, Clone, Deserialize)]
struct BuilderSpecSerde {
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default = "default_group")]
    group: String,
    #[serde(default)]
    profile_id: Option<String>,
    #[serde(default)]
    base_name: Option<String>,
    #[serde(default)]
    ilvl: Option<u32>,
    #[serde(default)]
    influences: Vec<String>,
    #[serde(default)]
    orbs: Option<Vec<CraftOrb>>,
    #[serde(default)]
    method: Option<LegacyCraftMethod>,
    #[serde(default)]
    match_logic: MatchLogic,
    #[serde(default = "default_tier")]
    default_max_tier: Option<u32>,
    #[serde(default)]
    min_pdps: Option<u32>,
    #[serde(default = "default_true")]
    smart_aug: bool,
    #[serde(default = "default_true")]
    scour_rare: bool,
    #[serde(default)]
    use_annul: bool,
    #[serde(default)]
    include_fractured: bool,
    #[serde(default)]
    mods: Vec<BuilderModChoice>,
}

impl From<BuilderSpecSerde> for BuilderSpec {
    fn from(raw: BuilderSpecSerde) -> Self {
        let orbs = match raw.orbs {
            Some(list) => canonicalize_orbs(&list),
            None => match raw.method {
                Some(legacy) => legacy.into_orbs(raw.scour_rare, raw.use_annul),
                None => CraftOrb::DEFAULT_SET.to_vec(),
            },
        };
        let base_name = raw
            .base_name
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        Self {
            id: raw.id,
            name: raw.name,
            group: raw.group,
            profile_id: raw.profile_id,
            base_name,
            ilvl: raw.ilvl,
            influences: raw.influences,
            orbs,
            match_logic: raw.match_logic,
            default_max_tier: raw.default_max_tier,
            min_pdps: raw.min_pdps,
            smart_aug: raw.smart_aug,
            include_fractured: raw.include_fractured,
            mods: raw.mods,
        }
    }
}

fn default_group() -> String {
    "All".into()
}
fn default_tier() -> Option<u32> {
    Some(1)
}
fn default_true() -> bool {
    true
}

impl Default for BuilderSpec {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            group: "All".into(),
            profile_id: None,
            base_name: None,
            ilvl: None,
            influences: Vec::new(),
            orbs: CraftOrb::DEFAULT_SET.to_vec(),
            match_logic: MatchLogic::Any1,
            default_max_tier: Some(1),
            min_pdps: None,
            smart_aug: true,
            include_fractured: false,
            mods: Vec::new(),
        }
    }
}

pub fn slugify_id(name: &str) -> String {
    let mut out = String::new();
    let mut prev_us = false;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_us = false;
        } else if !prev_us && !out.is_empty() {
            out.push('_');
            prev_us = true;
        }
    }
    let trimmed = out.trim_matches('_').to_string();
    if trimmed.is_empty() {
        "custom_recipe".into()
    } else {
        trimmed
    }
}

pub fn short_mod_label(label: &str) -> String {
    let cleaned = label
        .replace("#% increased ", "% ")
        .replace("+#% to ", "+% ")
        .replace("+# to ", "+ ")
        .replace("Adds # to # ", "Flat ");
    let chars: Vec<char> = cleaned.chars().collect();
    if chars.len() <= 56 {
        cleaned
    } else {
        let s: String = chars[..55].iter().collect();
        format!("{s}…")
    }
}

impl BuilderSpec {
    pub fn has_orb(&self, orb: CraftOrb) -> bool {
        self.orbs.contains(&orb)
    }

    pub fn toggle_orb(&mut self, orb: CraftOrb) {
        if let Some(pos) = self.orbs.iter().position(|o| *o == orb) {
            self.orbs.remove(pos);
        } else {
            self.orbs.push(orb);
            self.orbs = canonicalize_orbs(&self.orbs);
        }
    }

    pub fn is_rare_target(&self) -> bool {
        self.has_orb(CraftOrb::Regal)
            || (!self.has_orb(CraftOrb::Alt)
                && (self.has_orb(CraftOrb::Chaos)
                    || self.has_orb(CraftOrb::Alch)
                    || self.has_orb(CraftOrb::Essence)
                    || self.has_orb(CraftOrb::Exalt)))
    }

    pub fn is_magic_loop(&self) -> bool {
        self.has_orb(CraftOrb::Alt)
            || (self.has_orb(CraftOrb::Transmute)
                && !self.has_orb(CraftOrb::Alch)
                && !self.has_orb(CraftOrb::Essence)
                && !self.has_orb(CraftOrb::Chaos))
    }

    pub fn orbs_label(&self) -> String {
        if self.orbs.is_empty() {
            return "No Orbs".into();
        }
        canonicalize_orbs(&self.orbs)
            .into_iter()
            .map(|o| o.short_label())
            .collect::<Vec<_>>()
            .join("+")
    }

    pub fn flow_summary(&self) -> String {
        if self.orbs.is_empty() {
            return "Flow: select at least one orb".into();
        }
        let has = |o: CraftOrb| self.has_orb(o);
        let magic_loop = self.is_magic_loop();

        let normal_step = if has(CraftOrb::Transmute)
            && (magic_loop || (!has(CraftOrb::Alch) && !has(CraftOrb::Essence)))
        {
            "Trans"
        } else if has(CraftOrb::Essence) {
            "Essence"
        } else if has(CraftOrb::Alch) {
            "Alch"
        } else if has(CraftOrb::Transmute) {
            "Trans"
        } else {
            "Stop"
        };

        let mut magic_steps: Vec<&str> = Vec::new();
        if has(CraftOrb::Regal) {
            magic_steps.push("Regal");
        }
        if has(CraftOrb::Annul) && (!has(CraftOrb::Regal) || !self.exclude_mods().is_empty()) {
            magic_steps.push("Annul");
        }
        if has(CraftOrb::Aug) {
            magic_steps.push(if self.smart_aug { "SmartAug" } else { "Aug" });
        }
        if has(CraftOrb::Alt) {
            magic_steps.push("Alt");
        } else if has(CraftOrb::Scour) {
            magic_steps.push("Scour");
        }
        let magic_step = if magic_steps.is_empty() {
            "Stop".to_string()
        } else {
            magic_steps.join("/")
        };

        let mut rare_steps: Vec<&str> = Vec::new();
        if has(CraftOrb::Exalt) {
            rare_steps.push("Exalt");
        }
        if has(CraftOrb::Annul) {
            rare_steps.push("Annul");
        }
        if has(CraftOrb::Essence) {
            rare_steps.push("Essence");
        } else if has(CraftOrb::Chaos) {
            rare_steps.push("Chaos");
        } else if has(CraftOrb::Scour) {
            rare_steps.push("Scour");
        }
        let rare_step = if rare_steps.is_empty() {
            "Stop".to_string()
        } else {
            rare_steps.join("/")
        };

        format!("Flow: Normal→{normal_step} · Magic→{magic_step} · Rare→{rare_step}")
    }

    pub fn combo_warning(&self) -> Option<&'static str> {
        if self.orbs.is_empty() {
            return Some("Select at least one crafting orb");
        }
        if self.has_orb(CraftOrb::Alt)
            && (self.has_orb(CraftOrb::Chaos) || self.has_orb(CraftOrb::Essence))
            && !self.has_orb(CraftOrb::Regal)
        {
            return Some(
                "Alt + Chaos/Essence without Regal: Magic hits stop on Magic; Rare misses reroll Rare",
            );
        }
        None
    }

    pub fn effective_name(&self) -> String {
        let t = self.name.trim();
        if !t.is_empty() {
            return t.to_string();
        }
        let orbs_lbl = self.orbs_label();
        let want: Vec<&BuilderModChoice> = self
            .mods
            .iter()
            .filter(|m| m.role == ModRole::Want)
            .collect();
        if !want.is_empty() {
            let parts: Vec<String> = want
                .iter()
                .take(2)
                .map(|m| short_mod_label(&m.label))
                .collect();
            let more = if want.len() > 2 {
                format!(" +{}", want.len() - 2)
            } else {
                String::new()
            };
            format!("{orbs_lbl} ({}{})", parts.join(" / "), more)
        } else if let Some(dps) = self.min_pdps {
            format!("{orbs_lbl} ({dps}+ pDPS)")
        } else {
            format!("Custom {orbs_lbl}")
        }
    }

    pub fn effective_id(&self) -> String {
        let t = self.id.trim();
        if !t.is_empty() {
            return t.to_string();
        }
        format!("custom_{}", slugify_id(&self.effective_name()))
    }

    pub fn want_mods(&self) -> Vec<&BuilderModChoice> {
        self.mods
            .iter()
            .filter(|m| m.role == ModRole::Want)
            .collect()
    }

    pub fn exclude_mods(&self) -> Vec<&BuilderModChoice> {
        self.mods
            .iter()
            .filter(|m| m.role == ModRole::Exclude)
            .collect()
    }

    pub fn distinct_want_groups(&self) -> Vec<char> {
        let mut out = Vec::new();
        for &g in MOD_GROUPS {
            if self
                .mods
                .iter()
                .any(|m| m.role == ModRole::Want && m.group == g)
            {
                out.push(g);
            }
        }
        out
    }

    pub fn preview_stop_text(&self) -> String {
        let want = self.want_mods();
        let excl = self.exclude_mods();
        let mut pieces = Vec::new();
        if let Some(dps) = self.min_pdps {
            pieces.push(format!("pDPS >= {dps}"));
        }
        if !want.is_empty() {
            let groups = self.distinct_want_groups();
            if groups.len() >= 2 {
                let inner_op = match self.match_logic {
                    MatchLogic::All => " AND ",
                    _ => " OR ",
                };
                let outer_op = match self.match_logic {
                    MatchLogic::All => " OR ",
                    _ => " AND ",
                };
                let grp_strs: Vec<String> = groups
                    .iter()
                    .map(|&g| {
                        let items: Vec<String> = want
                            .iter()
                            .filter(|m| m.group == g)
                            .map(|m| format!("{} ({})", m.label, format_tier(m.max_tier)))
                            .collect();
                        let prefix = match self.match_logic {
                            MatchLogic::AtLeast2 if items.len() >= 2 => "2+ of ",
                            MatchLogic::AtLeast3 if items.len() >= 3 => "3+ of ",
                            _ => "",
                        };
                        format!("({prefix}{})", items.join(inner_op))
                    })
                    .collect();
                pieces.push(grp_strs.join(outer_op));
            } else {
                let names: Vec<String> = want
                    .iter()
                    .map(|m| format!("{} ({})", m.label, format_tier(m.max_tier)))
                    .collect();
                let expr = match self.match_logic {
                    MatchLogic::Any1 => names.join(" OR "),
                    MatchLogic::All => names.join(" AND "),
                    MatchLogic::AtLeast2 => format!("2+ of ({})", names.join(", ")),
                    MatchLogic::AtLeast3 => format!("3+ of ({})", names.join(", ")),
                };
                pieces.push(expr);
            }
        }
        if pieces.is_empty() {
            return "Select at least 1 Want mod (or set pDPS)".into();
        }
        let mut text = format!("Stops on: {}", pieces.join(" OR "));
        if !excl.is_empty() {
            text.push_str(&format!(" · NOT {} brick(s)", excl.len()));
        }
        text
    }
}

fn matcher_key(idx: usize, role: ModRole, id: &str) -> String {
    let prefix = match role {
        ModRole::Want => "w",
        ModRole::Exclude => "x",
    };
    let slug: String = id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(18)
        .collect::<String>()
        .to_ascii_lowercase();
    format!(
        "{prefix}{}_{}",
        idx + 1,
        if slug.is_empty() { "mod" } else { &slug }
    )
}

fn add_not_matches(cond: &mut Map<String, Value>, exclude_keys: &[String]) {
    if !exclude_keys.is_empty() {
        cond.insert("not_matches".into(), json!(exclude_keys));
    }
}

fn emit_goal_stop_rules(
    rules: &mut Vec<Value>,
    want_keys: &[(String, &BuilderModChoice)],
    exclude_keys: &[String],
    logic: MatchLogic,
    rarity_filter: Option<&str>,
    hit_msg: &str,
    per_mod_single_or: bool,
) {
    if want_keys.is_empty() {
        return;
    }
    let mut grouped: Vec<(char, Vec<String>)> = Vec::new();
    for &g in MOD_GROUPS {
        let ks: Vec<String> = want_keys
            .iter()
            .filter(|(_, m)| m.group == g)
            .map(|(k, _)| k.clone())
            .collect();
        if !ks.is_empty() {
            grouped.push((g, ks));
        }
    }

    if grouped.len() >= 2 {
        match logic {
            MatchLogic::All => {
                // DNF: (A1 AND A2 ...) OR (B1 AND B2 ...) -> one stop_hit rule per group
                for (g, ks) in &grouped {
                    let mut cond = Map::new();
                    if let Some(rar) = rarity_filter {
                        cond.insert("rarity".into(), json!(rar));
                    }
                    cond.insert("matches".into(), json!(ks));
                    add_not_matches(&mut cond, exclude_keys);
                    rules.push(json!({
                        "name": format!("Hit Group {g} (AND)"),
                        "if": cond,
                        "do": format!("stop_hit:Matched Group {g}!"),
                    }));
                }
            }
            MatchLogic::Any1 | MatchLogic::AtLeast2 | MatchLogic::AtLeast3 => {
                // CNF: (A1 OR A2 ...) AND (B1 OR B2 ...) via all_groups
                let target_cnt = match logic {
                    MatchLogic::AtLeast2 => 2,
                    MatchLogic::AtLeast3 => 3,
                    _ => 1,
                };
                let ag: Vec<Value> = grouped
                    .iter()
                    .map(|(_, ks)| {
                        let cnt = target_cnt.min(ks.len()).max(1);
                        json!({ "from": ks, "count": cnt })
                    })
                    .collect();
                let mut cond = Map::new();
                if let Some(rar) = rarity_filter {
                    cond.insert("rarity".into(), json!(rar));
                }
                cond.insert("all_groups".into(), Value::Array(ag));
                add_not_matches(&mut cond, exclude_keys);
                rules.push(json!({
                    "name": "Hit all mod groups",
                    "if": cond,
                    "do": format!("stop_hit:{hit_msg}"),
                }));
            }
        }
        return;
    }

    // Single-group rules
    let want_names: Vec<String> = want_keys.iter().map(|(k, _)| k.clone()).collect();
    if per_mod_single_or && logic == MatchLogic::Any1 {
        for (k, m) in want_keys {
            let mut cond = Map::new();
            if let Some(rar) = rarity_filter {
                cond.insert("rarity".into(), json!(rar));
            }
            cond.insert("matches".into(), json!([k]));
            add_not_matches(&mut cond, exclude_keys);
            let tlbl = format_tier(m.max_tier);
            let slbl = short_mod_label(&m.label);
            rules.push(json!({
                "name": format!("Hit {slbl} ({tlbl})"),
                "if": cond,
                "do": format!("stop_hit:Hit {slbl} ({tlbl})!"),
            }));
        }
    } else {
        let mut cond = Map::new();
        if let Some(rar) = rarity_filter {
            cond.insert("rarity".into(), json!(rar));
        }
        add_goal_clause(&mut cond, &want_names, logic);
        add_not_matches(&mut cond, exclude_keys);
        rules.push(json!({
            "name": "Hit target mods",
            "if": cond,
            "do": format!("stop_hit:{hit_msg}"),
        }));
    }
}

fn add_goal_clause(cond: &mut Map<String, Value>, want_keys: &[String], logic: MatchLogic) {
    match logic {
        MatchLogic::Any1 => {
            if want_keys.len() == 1 {
                cond.insert("matches".into(), json!(want_keys));
            } else {
                cond.insert("matches_any".into(), json!(want_keys));
            }
        }
        MatchLogic::AtLeast2 => {
            let need = 2.min(want_keys.len()).max(1);
            if need == 1 {
                cond.insert("matches_any".into(), json!(want_keys));
            } else {
                cond.insert(
                    "min_matches".into(),
                    json!({ "from": want_keys, "count": need }),
                );
            }
        }
        MatchLogic::AtLeast3 => {
            let need = 3.min(want_keys.len()).max(1);
            if need == 1 {
                cond.insert("matches_any".into(), json!(want_keys));
            } else {
                cond.insert(
                    "min_matches".into(),
                    json!({ "from": want_keys, "count": need }),
                );
            }
        }
        MatchLogic::All => {
            cond.insert("matches".into(), json!(want_keys));
        }
    }
}

/// Compile a `BuilderSpec` into a valid declarative recipe JSON object (embedding `"builder"` metadata).
pub fn compile_builder_recipe(spec: &BuilderSpec) -> Result<Value, String> {
    let want = spec.want_mods();
    if want.is_empty() && spec.min_pdps.is_none() {
        return Err("Select at least 1 Want mod or a pDPS threshold".into());
    }
    let active_orbs = canonicalize_orbs(&spec.orbs);
    if active_orbs.is_empty() {
        return Err("Select at least one crafting orb".into());
    }

    let mut matchers = Map::new();
    let mut want_keys: Vec<(String, &BuilderModChoice)> = Vec::new();
    let mut exclude_keys: Vec<String> = Vec::new();
    let mut used_keys: HashSet<String> = HashSet::new();

    for (idx, m) in spec.mods.iter().enumerate() {
        if m.regex.trim().is_empty() {
            return Err(format!("Mod {:?} has an empty regex", m.label));
        }
        compile_regex(&m.regex, false)
            .map_err(|e| format!("Invalid regex for {:?}: {e}", m.label))?;

        let mut key = matcher_key(idx, m.role, &m.id);
        while used_keys.contains(&key) {
            key.push('_');
        }
        used_keys.insert(key.clone());

        let mut mo = Map::new();
        mo.insert("regex".into(), json!(m.regex));
        let kind = match m.kind.as_str() {
            "prefix" => "prefix",
            "suffix" => "suffix",
            _ => "any",
        };
        if kind != "any" {
            mo.insert("kind".into(), json!(kind));
        } else {
            mo.insert("mode".into(), json!("mods"));
        }
        if let Some(mt) = m.max_tier {
            mo.insert("max_tier".into(), json!(mt));
        }
        if spec.include_fractured {
            mo.insert("include_fractured".into(), json!(true));
        }
        matchers.insert(key.clone(), Value::Object(mo));

        match m.role {
            ModRole::Want => want_keys.push((key, m)),
            ModRole::Exclude => exclude_keys.push(key),
        }
    }

    let want_names: Vec<String> = want_keys.iter().map(|(k, _)| k.clone()).collect();
    let all_want_prefix =
        !want_keys.is_empty() && want_keys.iter().all(|(_, m)| m.kind == "prefix");
    let all_want_suffix =
        !want_keys.is_empty() && want_keys.iter().all(|(_, m)| m.kind == "suffix");
    let has_want_prefix = want_keys.iter().any(|(_, m)| m.kind == "prefix");
    let has_want_suffix = want_keys.iter().any(|(_, m)| m.kind == "suffix");

    let has = |orb: CraftOrb| active_orbs.contains(&orb);
    let rare_target = spec.is_rare_target();
    let magic_loop = spec.is_magic_loop();

    let needs_advanced = spec
        .mods
        .iter()
        .any(|m| m.max_tier.is_some() || m.kind == "prefix" || m.kind == "suffix")
        || (has(CraftOrb::Aug) && spec.smart_aug)
        || has(CraftOrb::Exalt)
        || has(CraftOrb::Annul);
    let copy_mode = if needs_advanced {
        "advanced"
    } else {
        "standard"
    };

    let mut rules: Vec<Value> = Vec::new();
    let orbs: Vec<&str> = active_orbs.iter().map(|o| o.slot_key()).collect();
    let mut limits = Map::new();
    for &orb in &active_orbs {
        limits.insert(orb.slot_key().into(), json!(orb.default_limit()));
    }

    // 1. Goal stop rules
    if let Some(pdps) = spec.min_pdps {
        let mut cond = Map::new();
        if rare_target {
            cond.insert("rarity".into(), json!("Rare"));
        }
        cond.insert("min_pdps".into(), json!(pdps));
        add_not_matches(&mut cond, &exclude_keys);
        rules.push(json!({
            "name": format!("Hit >= {pdps} pDPS"),
            "if": cond,
            "do": format!("stop_hit:Hit {pdps}+ pDPS!"),
        }));
    }

    emit_goal_stop_rules(
        &mut rules,
        &want_keys,
        &exclude_keys,
        spec.match_logic,
        if rare_target { Some("Rare") } else { None },
        if rare_target {
            "Rare matched recipe goal!"
        } else {
            "Matched target mods!"
        },
        !rare_target,
    );

    // 2. Rare state rules: Exalt -> Annul -> Essence / Chaos / Scour / stop_error
    if has(CraftOrb::Exalt) && !want_names.is_empty() {
        let mut cond = Map::new();
        cond.insert("rarity".into(), json!("Rare"));
        cond.insert("matches_any".into(), json!(want_names));
        add_not_matches(&mut cond, &exclude_keys);
        if all_want_prefix {
            cond.insert("min_open_prefixes".into(), json!(1));
        } else if all_want_suffix {
            cond.insert("min_open_suffixes".into(), json!(1));
        } else {
            cond.insert("min_open_affixes".into(), json!(1));
        }
        rules.push(json!({
            "name": "Rare hit mod w/ open slot -> Exalt",
            "if": cond,
            "do": "use:exalt",
        }));
    }

    if has(CraftOrb::Annul) && !want_names.is_empty() {
        rules.push(json!({
            "name": "Rare kept target -> try Annul",
            "if": {
                "rarity": "Rare",
                "matches_any": want_names,
                "min_explicit_mods": 2,
            },
            "do": "use:annul",
        }));
    }

    if has(CraftOrb::Essence) {
        rules.push(json!({
            "name": "Rare missed -> Essence",
            "if": { "rarity": "Rare" },
            "do": "use:essence",
        }));
    } else if has(CraftOrb::Chaos) {
        rules.push(json!({
            "name": "Rare missed -> Chaos",
            "if": { "rarity": "Rare" },
            "do": "use:chaos",
        }));
    } else if has(CraftOrb::Scour) {
        rules.push(json!({
            "name": "Rare missed -> Scour",
            "if": { "rarity": "Rare" },
            "do": "use:scour",
        }));
    } else {
        rules.push(json!({
            "name": "Stop on Rare",
            "if": { "rarity": "Rare" },
            "do": "stop_error:Item is Rare (enable Chaos, Scour, or Essence)",
        }));
    }

    // 3. Normal state rules: Transmute (in Magic loop) / Essence / Alch / Transmute / stop_error
    if has(CraftOrb::Transmute) && (magic_loop || (!has(CraftOrb::Alch) && !has(CraftOrb::Essence)))
    {
        rules.push(json!({
            "name": "Normal -> Transmute",
            "if": { "rarity": "Normal" },
            "do": "use:transmute",
        }));
    } else if has(CraftOrb::Essence) {
        rules.push(json!({
            "name": "Normal -> Essence",
            "if": { "rarity": "Normal" },
            "do": "use:essence",
        }));
    } else if has(CraftOrb::Alch) {
        rules.push(json!({
            "name": "Normal -> Alch",
            "if": { "rarity": "Normal" },
            "do": "use:alch",
        }));
    } else if has(CraftOrb::Transmute) {
        rules.push(json!({
            "name": "Normal -> Transmute",
            "if": { "rarity": "Normal" },
            "do": "use:transmute",
        }));
    } else {
        rules.push(json!({
            "name": "Stop on Normal",
            "if": { "rarity": "Normal" },
            "do": "stop_error:Item is Normal (enable Transmute, Alch, or Essence)",
        }));
    }

    // 4. Magic state rules: Regal (+SmartAug) -> Annul -> Aug -> Alt -> Scour -> stop_error
    if has(CraftOrb::Regal) && !want_names.is_empty() {
        if has(CraftOrb::Aug) {
            if spec.smart_aug && has_want_prefix && has_want_suffix {
                rules.push(json!({
                    "name": "Magic hit mod (1-mod) -> Aug",
                    "if": { "rarity": "Magic", "matches_any": want_names, "max_mods": 1 },
                    "do": "use:aug",
                }));
            } else if spec.smart_aug && all_want_prefix {
                rules.push(json!({
                    "name": "Magic hit prefix w/ open suffix -> Aug",
                    "if": { "rarity": "Magic", "matches_any": want_names, "min_open_suffixes": 1 },
                    "do": "use:aug",
                }));
            }
        }
        let mut reg_cond = Map::new();
        reg_cond.insert("rarity".into(), json!("Magic"));
        reg_cond.insert("matches_any".into(), json!(want_names));
        add_not_matches(&mut reg_cond, &exclude_keys);
        rules.push(json!({
            "name": "Magic hit target -> Regal",
            "if": reg_cond,
            "do": "use:regal",
        }));
    }

    if has(CraftOrb::Annul)
        && !want_names.is_empty()
        && (!has(CraftOrb::Regal) || !exclude_keys.is_empty())
    {
        rules.push(json!({
            "name": "Magic kept target -> try Annul",
            "if": {
                "rarity": "Magic",
                "matches_any": want_names,
                "min_explicit_mods": 2,
            },
            "do": "use:annul",
        }));
    }

    if has(CraftOrb::Aug) {
        if spec.smart_aug && all_want_prefix {
            rules.push(json!({
                "name": "Magic open prefix -> Aug",
                "if": { "rarity": "Magic", "min_open_prefixes": 1 },
                "do": "use:aug",
            }));
        } else if spec.smart_aug && all_want_suffix {
            rules.push(json!({
                "name": "Magic open suffix -> Aug",
                "if": { "rarity": "Magic", "min_open_suffixes": 1 },
                "do": "use:aug",
            }));
        } else {
            rules.push(json!({
                "name": "Magic 1-mod -> Aug",
                "if": { "rarity": "Magic", "max_mods": 1 },
                "do": "use:aug",
            }));
        }
    }

    if has(CraftOrb::Alt) {
        rules.push(json!({
            "name": "Reroll Magic -> Alt",
            "if": { "rarity": "Magic" },
            "do": "use:alt",
        }));
    } else if has(CraftOrb::Scour) {
        rules.push(json!({
            "name": "Magic -> Scour",
            "if": { "rarity": "Magic" },
            "do": "use:scour",
        }));
    } else {
        rules.push(json!({
            "name": "Stop on Magic",
            "if": { "rarity": "Magic" },
            "do": "stop_error:Item is Magic (enable Alt, Scour, or Regal)",
        }));
    }

    let mut stored_spec = spec.clone();
    stored_spec.orbs = active_orbs;
    stored_spec.id = stored_spec.effective_id();
    stored_spec.name = stored_spec.effective_name();

    let description = stored_spec.preview_stop_text();
    let builder_val = serde_json::to_value(&stored_spec)
        .map_err(|e| format!("Failed to serialize builder spec: {e}"))?;

    Ok(json!({
        "id": stored_spec.id,
        "name": stored_spec.name,
        "description": description,
        "copy_mode": copy_mode,
        "orbs": orbs,
        "limits": limits,
        "matchers": matchers,
        "rules": rules,
        "builder": builder_val,
    }))
}

// =========================================================================
// Interactive Visual Builder UI State
// =========================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuilderTextField {
    Name,
    Search,
    CustomRegex,
}

#[derive(Debug, Clone)]
pub struct BuilderUi {
    pub spec: BuilderSpec,
    pub editing_field: Option<BuilderTextField>,
    pub text_buf: String,
    pub text_cursor: usize,
    pub search_query: String,
    pub kind_filter: Option<String>, // None | Some("prefix") | Some("suffix")
    pub show_blocked: bool,
    pub active_mod_group: char, // 'A' | 'B' | 'C'
    pub custom_kind: String,    // "any" | "prefix" | "suffix"
    pub custom_is_regex: bool,
    pub scanned_item_label: Option<String>,
    pub scanned_mods: Vec<ScannedModCandidate>,
    pub scroll: usize,
    pub selected_row: usize,
    pub cached_hits: Vec<ModSearchHit>,
    pub cache_dirty: bool,
    pub msg: String,
    pub is_error: bool,
    pub scanning: bool,
    pub syncing_db: bool,
}

impl BuilderUi {
    pub fn new(spec: BuilderSpec) -> Self {
        Self {
            spec,
            editing_field: None,
            text_buf: String::new(),
            text_cursor: 0,
            search_query: String::new(),
            kind_filter: None,
            show_blocked: false,
            active_mod_group: 'A',
            custom_kind: "any".into(),
            custom_is_regex: false,
            scanned_item_label: None,
            scanned_mods: Vec::new(),
            scroll: 0,
            selected_row: 0,
            cached_hits: Vec::new(),
            cache_dirty: true,
            msg: String::new(),
            is_error: false,
            scanning: false,
            syncing_db: false,
        }
    }

    pub fn ensure_search(&mut self, db: &ModDb) {
        if !self.cache_dirty {
            return;
        }
        let q = ModQuery {
            group: self.spec.group.clone(),
            profile_id: self.spec.profile_id.clone(),
            ilvl: self.spec.ilvl,
            kind_filter: self.kind_filter.clone(),
            active_influences: self.spec.influences.clone(),
            text: self.search_query.clone(),
            include_blocked: self.show_blocked,
        };
        self.cached_hits = db.search(&q);
        self.cache_dirty = false;
        let total = self.total_list_rows();
        if total == 0 {
            self.selected_row = 0;
            self.scroll = 0;
        } else {
            self.selected_row = self.selected_row.min(total - 1);
        }
    }

    pub fn total_list_rows(&self) -> usize {
        self.scanned_mods.len() + self.cached_hits.len()
    }

    pub fn cycle_group(&mut self, db: &ModDb, step: isize) {
        let cur = POEDB_GROUPS
            .iter()
            .position(|g| g.eq_ignore_ascii_case(&self.spec.group))
            .unwrap_or(0);
        let n = POEDB_GROUPS.len() as isize;
        let next = ((cur as isize + step).rem_euclid(n)) as usize;
        self.spec.group = POEDB_GROUPS[next].to_string();
        if self.spec.group == "All" {
            self.spec.profile_id = None;
        } else {
            let profs = db.profiles_in_group(&self.spec.group);
            self.spec.profile_id = profs.first().map(|p| p.id.clone());
        }
        self.scroll = 0;
        self.selected_row = 0;
        self.cache_dirty = true;
    }

    pub fn cycle_profile(&mut self, db: &ModDb, step: isize) {
        let profs = db.profiles_in_group(&self.spec.group);
        if profs.is_empty() {
            self.spec.profile_id = None;
            return;
        }
        // Include a `None` ("Any Base") slot at index 0 when group == "All"
        if self.spec.group == "All" {
            let cur_pos = self
                .spec
                .profile_id
                .as_deref()
                .and_then(|id| profs.iter().position(|p| p.id == id).map(|i| i + 1))
                .unwrap_or(0);
            let total = (profs.len() + 1) as isize;
            let next = ((cur_pos as isize + step).rem_euclid(total)) as usize;
            self.spec.profile_id = if next == 0 {
                None
            } else {
                Some(profs[next - 1].id.clone())
            };
        } else {
            let cur_pos = self
                .spec
                .profile_id
                .as_deref()
                .and_then(|id| profs.iter().position(|p| p.id == id))
                .unwrap_or(0);
            let total = profs.len() as isize;
            let next = ((cur_pos as isize + step).rem_euclid(total)) as usize;
            self.spec.profile_id = Some(profs[next].id.clone());
        }
        self.scroll = 0;
        self.selected_row = 0;
        self.cache_dirty = true;
    }

    pub fn cycle_ilvl(&mut self, step: isize) {
        let cur = ILVL_CHOICES
            .iter()
            .position(|x| *x == self.spec.ilvl)
            .unwrap_or(0);
        let total = ILVL_CHOICES.len() as isize;
        let next = ((cur as isize + step).rem_euclid(total)) as usize;
        self.spec.ilvl = ILVL_CHOICES[next];
        self.cache_dirty = true;
    }

    pub fn cycle_default_tier(&mut self, db: &ModDb) {
        let next = next_tier(self.spec.default_max_tier);
        self.spec.default_max_tier = next;
        // Keep existing Want chips in sync with the top Tier control, clamped to each mod's real tiers.
        for m in &mut self.spec.mods {
            if m.role == ModRole::Want {
                let entry = db.mod_by_id(&m.id);
                m.max_tier = clamp_tier_for_entry(next, entry, self.spec.ilvl);
            }
        }
    }

    pub fn cycle_pdps(&mut self) {
        let cur = PDPS_CHOICES
            .iter()
            .position(|x| *x == self.spec.min_pdps)
            .unwrap_or(0);
        self.spec.min_pdps = PDPS_CHOICES[(cur + 1) % PDPS_CHOICES.len()];
    }

    pub fn cycle_kind_filter(&mut self) {
        self.kind_filter = match self.kind_filter.as_deref() {
            None => Some("prefix".into()),
            Some("prefix") => Some("suffix".into()),
            _ => None,
        };
        self.scroll = 0;
        self.selected_row = 0;
        self.cache_dirty = true;
    }

    pub fn toggle_influence(&mut self, inf_key: &str) {
        if let Some(pos) = self
            .spec
            .influences
            .iter()
            .position(|x| x.eq_ignore_ascii_case(inf_key))
        {
            self.spec.influences.remove(pos);
        } else if INFLUENCE_KEYS.iter().any(|(k, _, _)| *k == inf_key) {
            self.spec.influences.push(inf_key.to_string());
        }
        self.cache_dirty = true;
    }

    pub fn toggle_db_mod(&mut self, db: &ModDb, entry_idx: usize, role: ModRole) {
        let Some(entry) = db.mods.get(entry_idx) else {
            return;
        };
        if let Some(pos) = self.spec.mods.iter().position(|m| m.id == entry.id) {
            if self.spec.mods[pos].role == role {
                self.spec.mods.remove(pos);
            } else {
                self.spec.mods[pos].role = role;
                self.spec.mods[pos].max_tier = match role {
                    ModRole::Want => clamp_tier_for_entry(
                        self.spec.default_max_tier,
                        Some(entry),
                        self.spec.ilvl,
                    ),
                    ModRole::Exclude => None,
                };
            }
            return;
        }
        let max_tier = match role {
            ModRole::Want => {
                clamp_tier_for_entry(self.spec.default_max_tier, Some(entry), self.spec.ilvl)
            }
            ModRole::Exclude => None,
        };
        self.spec.mods.push(BuilderModChoice {
            id: entry.id.clone(),
            label: entry.label.clone(),
            regex: entry.regex.clone(),
            kind: entry.kind.clone(),
            max_tier,
            role,
            group: self.active_mod_group,
        });
        self.msg.clear();
        self.is_error = false;
    }

    pub fn toggle_scanned_mod(&mut self, scan_idx: usize, role: ModRole) {
        let Some(cand) = self.scanned_mods.get(scan_idx).cloned() else {
            return;
        };
        let sid = format!("scan:{}", slugify_id(&cand.label));
        if let Some(pos) = self.spec.mods.iter().position(|m| m.id == sid) {
            if self.spec.mods[pos].role == role {
                self.spec.mods.remove(pos);
            } else {
                self.spec.mods[pos].role = role;
                if role == ModRole::Exclude {
                    self.spec.mods[pos].max_tier = None;
                }
            }
            return;
        }
        let max_tier = match role {
            ModRole::Want => cand.tier.or(self.spec.default_max_tier),
            ModRole::Exclude => None,
        };
        self.spec.mods.push(BuilderModChoice {
            id: sid,
            label: cand.label,
            regex: cand.regex,
            kind: cand.kind,
            max_tier,
            role,
            group: self.active_mod_group,
        });
        self.msg.clear();
        self.is_error = false;
    }

    pub fn add_custom_mod(&mut self, raw: &str) -> Result<(), String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("Custom mod text cannot be empty".into());
        }
        let regex = if self.custom_is_regex {
            compile_regex(trimmed, false).map_err(|e| format!("Invalid regex: {e}"))?;
            trimmed.to_string()
        } else {
            regex::escape(trimmed)
        };
        let cid = format!(
            "custom:{}:{}",
            self.spec.mods.len() + 1,
            slugify_id(trimmed)
        );
        self.spec.mods.push(BuilderModChoice {
            id: cid,
            label: trimmed.to_string(),
            regex,
            kind: self.custom_kind.clone(),
            max_tier: self.spec.default_max_tier,
            role: ModRole::Want,
            group: self.active_mod_group,
        });
        self.msg = format!("Added custom mod: {trimmed}");
        self.is_error = false;
        Ok(())
    }

    pub fn apply_scanned_item(&mut self, db: &ModDb, item: &ParsedItem) {
        if let Some(prof) = db.resolve_item_profile(item) {
            self.spec.group = prof.group.clone();
            self.spec.profile_id = Some(prof.id.clone());
        }
        if let Some(base_line) = item.base_type_line() {
            let cleaned = base_line
                .strip_prefix("Superior ")
                .unwrap_or(base_line)
                .trim();
            if !cleaned.is_empty() {
                self.spec.base_name = Some(cleaned.to_string());
            }
        }
        if let Some(ilvl) = item.item_level {
            self.spec.ilvl = Some(ilvl);
        }
        self.spec.influences = item.influences.clone();

        self.scanned_mods = item
            .mods
            .iter()
            .filter(|m| !m.is_crafted)
            .map(generalize_scanned_mod)
            .collect();

        let prof_lbl = self
            .spec
            .profile_id
            .as_deref()
            .and_then(|id| db.profile_by_id(id))
            .map(|p| p.label.clone())
            .or_else(|| item.item_class.clone())
            .unwrap_or_else(|| "Item".into());
        let ilvl_s = item
            .item_level
            .map(|i| format!(" · ilvl {i}"))
            .unwrap_or_default();
        self.scanned_item_label = Some(format!("{} ({prof_lbl}{ilvl_s})", item.name()));
        self.msg = format!(
            "Scanned {} ({} mods captured — click [Scan] rows to pick)",
            item.name(),
            self.scanned_mods.len()
        );
        self.is_error = false;
        self.scroll = 0;
        self.selected_row = 0;
        self.cache_dirty = true;
    }

    pub fn estimate_odds(&self, db: &ModDb) -> Option<OddsEstimate> {
        let prof = self
            .spec
            .profile_id
            .as_deref()
            .and_then(|id| db.profile_by_id(id))?;
        let wants: Vec<(&str, Option<u32>)> = self
            .spec
            .mods
            .iter()
            .filter(|m| m.role == ModRole::Want)
            .map(|m| (m.id.as_str(), m.max_tier))
            .collect();
        db.estimate_odds(prof, &self.spec.influences, self.spec.ilvl, &wants)
    }
}

/// Convert any existing (built-in or hand-written JSON) `Recipe` into an editable `BuilderSpec`.
pub fn infer_builder_spec_from_recipe(rec: &Recipe) -> BuilderSpec {
    if let Some(ref existing) = rec.builder_spec {
        return existing.clone();
    }

    let mapped: Vec<CraftOrb> = rec
        .orbs
        .iter()
        .filter_map(|o| CraftOrb::from_slot_key(o))
        .collect();
    let orbs = if mapped.is_empty() {
        CraftOrb::DEFAULT_SET.to_vec()
    } else {
        canonicalize_orbs(&mapped)
    };

    let min_pdps = rec
        .rules
        .iter()
        .filter_map(|r| r.cond.min_pdps.or(r.cond.min_dps))
        .map(|v| v.round() as u32)
        .min();

    // Detect excluded matcher keys from `not_matches`
    let mut excluded_names: HashSet<String> = HashSet::new();
    for r in &rec.rules {
        for nm in &r.cond.not_matches {
            excluded_names.insert(nm.clone());
        }
    }

    let mut match_logic = MatchLogic::Any1;
    for r in &rec.rules {
        if r.action.starts_with("stop_hit") {
            if let Some(ref mm) = r.cond.min_matches {
                match_logic = if mm.count >= 3 {
                    MatchLogic::AtLeast3
                } else {
                    MatchLogic::AtLeast2
                };
                break;
            } else if r.cond.matches.len() > 1 {
                match_logic = MatchLogic::All;
                break;
            }
        }
    }

    let mut mods = Vec::new();
    for (mkey, m) in &rec.matchers {
        if m.uses_target() {
            let expanded = if !rec.default_target.is_empty() {
                m.regex.replace("{{target}}", &rec.default_target)
            } else {
                continue;
            };
            let kind = match m.kind {
                MatcherKind::Prefix => "prefix",
                MatcherKind::Suffix => "suffix",
                MatcherKind::Any => "any",
            };
            mods.push(BuilderModChoice {
                id: mkey.clone(),
                label: rec.default_target.clone(),
                regex: expanded,
                kind: kind.into(),
                max_tier: m.max_tier,
                role: if excluded_names.contains(mkey) {
                    ModRole::Exclude
                } else {
                    ModRole::Want
                },
                group: 'A',
            });
            continue;
        }
        let kind = match m.kind {
            MatcherKind::Prefix => "prefix",
            MatcherKind::Suffix => "suffix",
            MatcherKind::Any => "any",
        };
        let label = mkey.replace('_', " ");
        mods.push(BuilderModChoice {
            id: mkey.clone(),
            label,
            regex: m.regex.clone(),
            kind: kind.into(),
            max_tier: m.max_tier,
            role: if excluded_names.contains(mkey) {
                ModRole::Exclude
            } else {
                ModRole::Want
            },
            group: 'A',
        });
    }

    let default_max_tier = mods.iter().find_map(|m| m.max_tier).or(Some(1));
    let include_fractured = rec.matchers.values().any(|m| m.include_fractured);
    let lower_id = format!("{} {}", rec.id, rec.name).to_ascii_lowercase();
    let (group, profile_id) = if lower_id.contains("warstaff") || lower_id.contains("maelstr") {
        ("Two Hand".into(), Some("warstaves".into()))
    } else {
        ("All".into(), None)
    };

    let ilvl = if profile_id.is_some() { Some(86) } else { None };
    BuilderSpec {
        id: rec.id.clone(),
        name: rec.name.clone(),
        group,
        profile_id,
        base_name: None,
        ilvl,
        influences: Vec::new(),
        orbs,
        match_logic,
        default_max_tier,
        min_pdps,
        smart_aug: true,
        include_fractured,
        mods,
    }
}
