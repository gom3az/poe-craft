//! Path of Exile clipboard item parser (supports Ctrl+C and Ctrl+Alt+C formats).

use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CurrencyKind {
    Alt,
    Chaos,
    AlchScour,
    Chromatic,
    Fusing,
    Jeweller,
}

impl CurrencyKind {
    pub const ALL: &'static [CurrencyKind] = &[
        CurrencyKind::Alt,
        CurrencyKind::Chaos,
        CurrencyKind::AlchScour,
        CurrencyKind::Chromatic,
        CurrencyKind::Fusing,
        CurrencyKind::Jeweller,
    ];

    pub const MOD_GROUP: &'static [CurrencyKind] = &[
        CurrencyKind::Alt,
        CurrencyKind::Chaos,
        CurrencyKind::AlchScour,
    ];

    pub const SOCKET_GROUP: &'static [CurrencyKind] = &[
        CurrencyKind::Chromatic,
        CurrencyKind::Fusing,
        CurrencyKind::Jeweller,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            CurrencyKind::Alt => "alt",
            CurrencyKind::Chaos => "chaos",
            CurrencyKind::AlchScour => "alch_scour",
            CurrencyKind::Chromatic => "chromatic",
            CurrencyKind::Fusing => "fusing",
            CurrencyKind::Jeweller => "jeweller",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "alt" => Some(CurrencyKind::Alt),
            "chaos" => Some(CurrencyKind::Chaos),
            "alch_scour" => Some(CurrencyKind::AlchScour),
            "chromatic" => Some(CurrencyKind::Chromatic),
            "fusing" => Some(CurrencyKind::Fusing),
            "jeweller" => Some(CurrencyKind::Jeweller),
            _ => None,
        }
    }

    pub fn is_socket(self) -> bool {
        matches!(
            self,
            CurrencyKind::Chromatic | CurrencyKind::Fusing | CurrencyKind::Jeweller
        )
    }

    pub fn tab_label(self) -> &'static str {
        match self {
            CurrencyKind::Alt => "Alt",
            CurrencyKind::Chaos => "Chaos",
            CurrencyKind::AlchScour => "Alch+Scour",
            CurrencyKind::Chromatic => "Chrom",
            CurrencyKind::Fusing => "Fuse",
            CurrencyKind::Jeweller => "Jewel",
        }
    }

    pub fn short_tag(self) -> &'static str {
        match self {
            CurrencyKind::Alt => "alt",
            CurrencyKind::Chaos => "chaos",
            CurrencyKind::AlchScour => "alch",
            CurrencyKind::Chromatic => "chrom",
            CurrencyKind::Fusing => "fuse",
            CurrencyKind::Jeweller => "jewel",
        }
    }
}

impl std::fmt::Display for CurrencyKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

const SECTION_SEP: &str = "--------";

const PROP_PREFIXES: &[&str] = &[
    "Quality:",
    "Armour:",
    "Evasion Rating:",
    "Energy Shield:",
    "Ward:",
    "Chance to Block:",
    "Physical Damage:",
    "Elemental Damage:",
    "Chaos Damage:",
    "Critical Strike Chance:",
    "Attacks per Second:",
    "Weapon Range:",
    "Stack Size:",
    "Map Tier:",
    "Monster Level:",
    "Atlas Drops:",
    "Item Quantity:",
    "Item Rarity:",
    "Monster Pack Size:",
    "More Maps:",
    "More Scarabs:",
    "More Threads:",
    "More Currency:",
    "Area Level:",
    "Limited to:",
    "Radius:",
    "Lasts ",
    "Recovers ",
    "Restores ",
    "Recharges ",
    "Consumes ",
    "Currently has ",
];

const SAFE_METADATA_PREFIXES: &[&str] = &[
    "Requirements:",
    "Sockets:",
    "Item Level:",
    "Talisman Tier:",
    "Note:",
    "Right click ",
    "Place into an allocated ",
    "Shift click ",
    "Can be used in ",
    "Travel to this Map",
    "Travel to a Map",
    "Cluster Jewel",
    "Memory Strands:",
];

const STATUS_EXACT: &[&str] = &[
    "Corrupted",
    "Mirrored",
    "Split",
    "Unidentified",
    "Unmodifiable",
    "Synthesised Item",
    "Fractured Item",
    "Shaper Item",
    "Elder Item",
    "Crusader Item",
    "Redeemer Item",
    "Hunter Item",
    "Warlord Item",
    "Searing Exarch Item",
    "Eater of Worlds Item",
    "Foil Unique",
    "Relic Unique",
];

static ADV_MOD_HEADER_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)^\{\s*(?:(?:Fractured|Master\s+Crafted|Synthesised|Shaper|Elder|Crusader|Redeemer|Hunter|Warlord|Searing\s+Exarch|Eater\s+of\s+Worlds)\s+)*(Prefix|Suffix)\s+Modifier\s+"([^"]*)"(?:.*?\((?:Tier|Rank):\s*(\d+)\))?"#,
    )
    .expect("valid adv mod header regex")
});

/// Matches PoE `Ctrl+Alt+C` inline numeric roll ranges attached immediately after a rolled value:
/// e.g. `+85(80-89)`, `30(30-35)%`, `10(8-10)%`, `-12(-12--9)%`, `1.45(1.30-1.50)%`.
static INLINE_ROLL_RANGE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(\d)\((-?\d+(?:\.\d+)?)\s*-\s*(-?\d+(?:\.\d+)?)\)")
        .expect("valid inline roll range regex")
});

static TRAILING_UNSCALABLE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:\s*—.*|\s+-\s+unscalable\s+value|\s*\(unscalable\))+$")
        .expect("valid trailing unscalable regex")
});

/// Normalize a Path of Exile `Ctrl+Alt+C` explicit/fractured/crafted line into its canonical
/// in-game mod text by stripping ` — Unscalable Value` annotations and inline numeric roll ranges
/// `(min-max)`, while leaving `(fractured)` / `(crafted)` tags intact for display if present.
pub fn strip_advanced_line_annotations(line: &str) -> String {
    let trimmed = line.trim();
    let no_unscalable = TRAILING_UNSCALABLE_RE.replace(trimmed, "");
    let no_ranges = INLINE_ROLL_RANGE_RE.replace_all(no_unscalable.trim_end(), "$1");
    no_ranges.trim().to_string()
}

/// Normalize a Path of Exile mod line for regex/text matching (strips `Ctrl+Alt+C` annotations,
/// inline numeric roll ranges, and trailing `(fractured)` / `(crafted)` / `(implicit)` / `(enchant)` tags).
pub fn clean_mod_line_for_matching(line: &str) -> String {
    let mut s = strip_advanced_line_annotations(line);
    loop {
        let before = s.len();
        for tag in [
            "(fractured)",
            "(crafted)",
            "(implicit)",
            "(enchant)",
            "(mutated)",
            "(unscalable)",
        ] {
            if s.len() >= tag.len() && s[s.len() - tag.len()..].eq_ignore_ascii_case(tag) {
                s.truncate(s.len() - tag.len());
                s = s.trim_end().to_string();
            }
        }
        // Re-strip any ` — Unscalable Value` that preceded a `(fractured)` / `(crafted)` tag.
        let again = strip_advanced_line_annotations(&s);
        s = again;
        if s.len() == before {
            break;
        }
    }
    // Normalize a leading `+` (positive sign) so cleaned lines are directly matchable by
    // numeric regexes (e.g. `\d+(?:\.\d+)?% increased Atlas Drops in this Area`). PoE tooltip
    // lines render positive values with a leading `+` (e.g. `+59% increased Atlas Drops...`),
    // while the DB match regexes expect the bare number. Without this, composite exclude/AND
    // regexes silently fail to match and the item falls through to the primary `.*` pattern
    // (marked GOOD) even though an unwanted mod was present.
    let cleaned = s.strip_prefix('+').unwrap_or(s.as_str()).trim().to_string();
    cleaned
}

static DMG_PAIR_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(\d+(?:\.\d+)?)\s*-\s*(\d+(?:\.\d+)?)").expect("valid dmg re"));

static FLOAT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(\d+(?:\.\d+)?)").expect("valid float re"));

fn avg_dmg_sum(val: &str) -> f64 {
    DMG_PAIR_RE
        .captures_iter(val)
        .filter_map(|c| {
            let lo: f64 = c.get(1)?.as_str().parse().ok()?;
            let hi: f64 = c.get(2)?.as_str().parse().ok()?;
            Some((lo + hi) / 2.0)
        })
        .sum()
}

fn first_float(val: &str) -> f64 {
    FLOAT_RE
        .captures(val)
        .and_then(|c| c.get(1)?.as_str().parse::<f64>().ok())
        .unwrap_or(0.0)
}

fn is_adv_header(line: &str) -> bool {
    line.starts_with("{ ") && line.ends_with(" }")
}

/// PoE `Ctrl+Alt+C` includes parenthesized keyword reminder lines such as
/// `(Onslaught grants 20% increased Attack, Cast, and Movement Speed)` right below the mod.
fn is_reminder_line(line: &str) -> bool {
    let t = line.trim();
    t.starts_with('(') && t.ends_with(')') && t.len() >= 2
}

fn strip_adv_headers(lines: &[String]) -> Vec<String> {
    lines
        .iter()
        .filter(|ln| !is_adv_header(ln))
        .cloned()
        .collect()
}

fn is_tagged_section(lines: &[String], tag: &str) -> bool {
    let content = strip_adv_headers(lines);
    if content.is_empty() {
        return false;
    }
    let adv_headers: Vec<&String> = lines.iter().filter(|ln| is_adv_header(ln)).collect();
    if !adv_headers.is_empty() {
        let stripped = tag.trim_matches(|c| c == '(' || c == ')');
        let mut chars = stripped.chars();
        let tag_word = match chars.next() {
            Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
            None => String::new(),
        };
        let needle = format!("{tag_word} Modifier");
        if adv_headers.iter().all(|h| h.contains(&needle)) {
            return true;
        }
    }
    let non_reminder: Vec<&String> = content
        .iter()
        .filter(|ln| !(ln.starts_with('(') && ln.ends_with(')')))
        .collect();
    !non_reminder.is_empty() && non_reminder.iter().all(|ln| ln.ends_with(tag))
}

fn is_property_section(lines: &[String]) -> bool {
    lines
        .iter()
        .any(|ln| PROP_PREFIXES.iter().any(|p| ln.starts_with(p)))
}

fn is_metadata_section(lines: &[String]) -> bool {
    if let Some(first) = lines.first()
        && SAFE_METADATA_PREFIXES.iter().any(|p| first.starts_with(p))
    {
        return true;
    }
    lines
        .iter()
        .all(|ln| STATUS_EXACT.contains(&ln.as_str()) || ln.ends_with(" Item"))
}

fn parse_sockets(raw: &str) -> Vec<Vec<String>> {
    let mut groups = Vec::new();
    for chunk in raw.split_whitespace() {
        let colors: Vec<String> = chunk
            .split('-')
            .map(|tok| tok.trim().to_uppercase())
            .filter(|tok| !tok.is_empty())
            .collect();
        if !colors.is_empty() {
            groups.push(colors);
        }
    }
    groups
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModKind {
    Prefix,
    Suffix,
    Other,
}

impl ModKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ModKind::Prefix => "prefix",
            ModKind::Suffix => "suffix",
            ModKind::Other => "other",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedMod {
    pub kind: ModKind,
    pub name: String,
    pub tier: Option<u32>,
    pub lines: Vec<String>,
    pub is_fractured: bool,
    pub is_crafted: bool,
}

impl ParsedMod {
    pub fn text(&self) -> String {
        self.lines.join("\n")
    }

    /// True when this modifier is a Maven / Orb of Dominance Elevated (`Tier: 0`) modifier,
    /// covering ALL PoE naming forms: `(Tier: 0)`, prefix `"Elevated Hunter's"`, suffixes
    /// `"of the Elevated Hunt"`, `"of Elevated Redemption"`, `"of the Elevated Conquest"`,
    /// `"of the Elevated Crusade"`, `"of Elevated Shaping"`, `"of the Elevated Elder"`,
    /// and `"of Elevation"`.
    pub fn is_elevated(&self) -> bool {
        if self.tier == Some(0) {
            return true;
        }
        let low = self.name.trim().to_ascii_lowercase();
        !low.is_empty()
            && (low.contains("elevated") || low == "of elevation" || low.ends_with(" of elevation"))
    }
}

#[derive(Debug, Clone, Default)]
pub struct ParsedItem {
    pub raw_text: String,
    pub item_class: Option<String>,
    pub rarity: Option<String>,
    pub name_lines: Vec<String>,
    pub enchant_lines: Vec<String>,
    pub implicit_lines: Vec<String>,
    pub explicit_lines: Vec<String>,
    pub fractured_lines: Vec<String>,
    pub crafted_lines: Vec<String>,
    pub explicit_advanced_lines: Vec<String>,
    pub fractured_advanced_lines: Vec<String>,
    pub crafted_advanced_lines: Vec<String>,
    pub mods: Vec<ParsedMod>,
    pub sockets_raw: String,
    pub socket_groups: Vec<Vec<String>>,
    pub phys_dmg_avg: f64,
    pub elem_dmg_avg: f64,
    pub chaos_dmg_avg: f64,
    pub attacks_per_second: f64,
    pub crit_chance: f64,
    pub is_advanced: bool,
    pub is_corrupted: bool,
    pub is_mirrored: bool,
    pub is_unidentified: bool,
    pub is_unmodifiable: bool,
    pub is_fractured_item: bool,
    pub is_synthesised: bool,
    pub item_level: Option<u32>,
    pub stack_size: Option<u32>,
    pub influences: Vec<String>,
    pub eldritch_influences: Vec<String>,
}

impl ParsedItem {
    pub fn name(&self) -> String {
        self.name_lines.join(" ")
    }

    /// Best-effort base item name line (exact for Rare/Unique/Normal; contains base for Magic).
    pub fn base_type_line(&self) -> Option<&str> {
        self.name_lines.last().map(|s| s.trim())
    }

    pub fn mod_count(&self) -> usize {
        self.mods.len()
    }

    pub fn explicit_mod_count(&self) -> usize {
        self.mods
            .iter()
            .filter(|m| !m.is_fractured && !m.is_crafted)
            .count()
    }

    pub fn prefix_count(&self) -> usize {
        self.mods
            .iter()
            .filter(|m| m.kind == ModKind::Prefix)
            .count()
    }

    pub fn suffix_count(&self) -> usize {
        self.mods
            .iter()
            .filter(|m| m.kind == ModKind::Suffix)
            .count()
    }

    pub fn max_prefixes(&self) -> usize {
        match self.rarity.as_deref() {
            Some("Magic") => 1,
            Some("Rare") => {
                let cls = self
                    .item_class
                    .as_deref()
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if cls.contains("jewel") { 2 } else { 3 }
            }
            _ => 0,
        }
    }

    pub fn max_suffixes(&self) -> usize {
        self.max_prefixes()
    }

    pub fn open_prefixes(&self) -> usize {
        let max_p = self.max_prefixes();
        if max_p == 0 {
            return 0;
        }
        if self.is_advanced {
            max_p.saturating_sub(self.prefix_count())
        } else {
            max_p.saturating_sub(self.mod_count().min(max_p))
        }
    }

    pub fn open_suffixes(&self) -> usize {
        let max_s = self.max_suffixes();
        if max_s == 0 {
            return 0;
        }
        if self.is_advanced {
            max_s.saturating_sub(self.suffix_count())
        } else {
            max_s.saturating_sub(self.mod_count().min(max_s))
        }
    }

    pub fn open_affixes(&self) -> usize {
        let total_max = self.max_prefixes() + self.max_suffixes();
        if total_max == 0 {
            return 0;
        }
        if self.is_advanced {
            self.open_prefixes() + self.open_suffixes()
        } else {
            total_max.saturating_sub(self.mod_count())
        }
    }

    pub fn pdps(&self) -> f64 {
        (self.phys_dmg_avg * self.attacks_per_second * 10.0).round() / 10.0
    }

    pub fn edps(&self) -> f64 {
        (self.elem_dmg_avg * self.attacks_per_second * 10.0).round() / 10.0
    }

    pub fn cdps(&self) -> f64 {
        (self.chaos_dmg_avg * self.attacks_per_second * 10.0).round() / 10.0
    }

    pub fn dps(&self) -> f64 {
        let total = self.phys_dmg_avg + self.elem_dmg_avg + self.chaos_dmg_avg;
        (total * self.attacks_per_second * 10.0).round() / 10.0
    }

    pub fn affix_summary(&self) -> String {
        let rar = self.rarity.as_deref().unwrap_or("Unknown");
        let base = if self.is_advanced && self.max_prefixes() > 0 {
            format!(
                "{rar} · {}P/{}S (open {}P/{}S)",
                self.prefix_count(),
                self.suffix_count(),
                self.open_prefixes(),
                self.open_suffixes()
            )
        } else if self.max_prefixes() > 0 {
            format!("{rar} · {} mod(s)", self.mod_count())
        } else {
            rar.to_string()
        };
        let total_dps = self.dps();
        if total_dps > 0.0 {
            if self.edps() > 0.0 || self.cdps() > 0.0 {
                format!("{base} · {total_dps:.0} DPS ({:.0} pDPS)", self.pdps())
            } else {
                format!("{base} · {:.0} pDPS", self.pdps())
            }
        } else {
            base
        }
    }

    pub fn socket_count(&self) -> usize {
        self.socket_groups.iter().map(Vec::len).sum()
    }

    pub fn socket_counts(&self) -> HashMap<String, usize> {
        let mut counts = HashMap::new();
        for grp in &self.socket_groups {
            for col in grp {
                *counts.entry(col.clone()).or_insert(0) += 1;
            }
        }
        counts
    }

    pub fn link_sizes(&self) -> Vec<usize> {
        let mut sizes: Vec<usize> = self.socket_groups.iter().map(Vec::len).collect();
        sizes.sort_unstable_by(|a, b| b.cmp(a));
        sizes
    }

    pub fn max_link(&self) -> usize {
        self.link_sizes().first().copied().unwrap_or(0)
    }

    pub fn sockets_summary(&self) -> String {
        if self.sockets_raw.is_empty() {
            return "(no sockets)".to_string();
        }
        let counts = self.socket_counts();
        let order = ["R", "G", "B", "W", "A"];
        let mut parts = Vec::new();
        for c in order {
            if let Some(&n) = counts.get(c)
                && n > 0
            {
                parts.push(format!("{n}{c}"));
            }
        }
        let mut extra: Vec<(&String, &usize)> = counts
            .iter()
            .filter(|(c, n)| !order.contains(&c.as_str()) && **n > 0)
            .collect();
        extra.sort_by_key(|(c, _)| *c);
        for (c, n) in extra {
            parts.push(format!("{n}{c}"));
        }
        format!(
            "Sockets: {}  ({} · max {}L)",
            self.sockets_raw,
            parts.join(" "),
            self.max_link()
        )
    }

    pub fn has_influence(&self, inf: &str) -> bool {
        let want = inf.trim().to_ascii_lowercase();
        self.influences
            .iter()
            .any(|i| i.eq_ignore_ascii_case(&want))
            || self
                .eldritch_influences
                .iter()
                .any(|i| i.eq_ignore_ascii_case(&want))
    }

    pub fn is_uninfluenced(&self) -> bool {
        self.influences.is_empty() && self.eldritch_influences.is_empty()
    }

    pub fn has_crafted_mod(&self) -> bool {
        !self.crafted_lines.is_empty() || self.mods.iter().any(|m| m.is_crafted)
    }

    /// True if this item contains any Maven / Orb of Dominance Elevated (`Tier: 0`) modifier
    /// (detected from `Ctrl+Alt+C` mod headers OR from Magic item title names in plain `Ctrl+C`).
    pub fn has_elevated_mod(&self) -> bool {
        if self.mods.iter().any(ParsedMod::is_elevated) {
            return true;
        }
        if self.rarity.as_deref() == Some("Magic") {
            for ln in &self.name_lines {
                let low = ln.to_ascii_lowercase();
                if low.starts_with("elevated ")
                    || low.contains(" of the elevated ")
                    || low.contains(" of elevated ")
                    || low.ends_with(" of elevation")
                {
                    return true;
                }
            }
        }
        false
    }

    /// Human-readable summary of the elevated modifier(s) on this item, if any.
    pub fn elevated_mod_summary(&self) -> Option<String> {
        let mut names: Vec<String> = self
            .mods
            .iter()
            .filter(|m| m.is_elevated())
            .map(|m| {
                if !m.name.is_empty() {
                    format!("\"{}\"", m.name)
                } else {
                    m.lines
                        .first()
                        .cloned()
                        .unwrap_or_else(|| "Elevated mod".into())
                }
            })
            .collect();
        if !names.is_empty() {
            names.dedup();
            return Some(names.join(", "));
        }
        if self.has_elevated_mod() {
            return Some(self.name());
        }
        None
    }

    /// Detect expensive Divine-tier crafting bench metamods on this item.
    pub fn expensive_metamod_name(&self) -> Option<&'static str> {
        const METAMODS: &[(&str, &str)] = &[
            ("suffixes cannot be changed", "Suffixes Cannot Be Changed"),
            ("prefixes cannot be changed", "Prefixes Cannot Be Changed"),
            (
                "can have up to 3 crafted modifiers",
                "Can have up to 3 Crafted Modifiers",
            ),
            (
                "cannot roll attack modifiers",
                "Cannot roll Attack Modifiers",
            ),
            (
                "cannot roll caster modifiers",
                "Cannot roll Caster Modifiers",
            ),
        ];
        for ln in self
            .crafted_lines
            .iter()
            .chain(self.explicit_lines.iter())
            .chain(self.mods.iter().flat_map(|m| m.lines.iter()))
        {
            let low = ln.to_ascii_lowercase();
            for &(needle, label) in METAMODS {
                if low.contains(needle) {
                    return Some(label);
                }
            }
        }
        None
    }

    /// Hard safety lock returning `Some(reason)` whenever this item holds a high-value crafting
    /// state that a mod-rolling/scouring engine must NEVER overwrite:
    /// 1. Any Maven / Orb of Dominance Elevated (`Tier: 0`) modifier
    /// 2. Any Double-Influenced (Awakener-Orbed, 2+ Conqueror/Shaper/Elder influences) base
    /// 3. Any Divine-tier Bench Metamod (`Suffixes/Prefixes Cannot Be Changed`, Multimod, etc.)
    pub fn expensive_mod_protection(&self) -> Option<String> {
        if self.has_elevated_mod() {
            let elev = self
                .elevated_mod_summary()
                .unwrap_or_else(|| "Elevated mod".into());
            return Some(format!(
                "PROTECTED: Item has an Elevated (T0) modifier ({elev}) — refusing to scour or reroll it! Scour manually in PoE if you intentionally want to wipe it."
            ));
        }
        if self.influences.len() >= 2 {
            let infs = self.influences.join(" + ");
            return Some(format!(
                "PROTECTED: Item is Double-Influenced ({infs}) — refusing to scour or reroll an Awakener-Orbed base!"
            ));
        }
        if let Some(meta) = self.expensive_metamod_name() {
            return Some(format!(
                "PROTECTED: Item has expensive bench metamod '{meta}' — refusing to scour or reroll it!"
            ));
        }
        None
    }

    /// Check whether a Conqueror's Exalted Orb (`hunter`/`redeemer`/`warlord`/`crusader`)
    /// can or should be applied to this item.
    /// - `Ok(false)`: item ALREADY has the desired influence (skip applying exalt).
    /// - `Ok(true)`: item is uninfluenced and eligible for Conqueror's Exalt (may need Rare/open affix prep).
    /// - `Err(reason)`: item cannot receive the desired influence (wrong influence, fractured, synthesised, corrupted, etc.).
    pub fn can_apply_conqueror_exalt(&self, desired_influence: &str) -> Result<bool, String> {
        let want = desired_influence.trim().to_ascii_lowercase();
        if self.is_corrupted {
            return Err("Item is Corrupted".into());
        }
        if self.is_mirrored {
            return Err("Item is Mirrored".into());
        }
        if self.is_unidentified {
            return Err("Item is Unidentified".into());
        }
        if self.is_unmodifiable {
            return Err("Item is Unmodifiable".into());
        }
        if self.has_influence(&want) {
            return Ok(false);
        }
        if self.is_fractured_item {
            return Err("Item is Fractured (cannot apply Conqueror's Exalted Orb)".into());
        }
        if self.is_synthesised {
            return Err("Item is Synthesised (cannot apply Conqueror's Exalted Orb)".into());
        }
        if !self.influences.is_empty() {
            return Err(format!(
                "Item already has {} influence (expected {want} or uninfluenced)",
                self.influences.join("/")
            ));
        }
        if !self.eldritch_influences.is_empty() {
            return Err(format!(
                "Item already has Eldritch influence ({})",
                self.eldritch_influences.join("/")
            ));
        }
        Ok(true)
    }

    pub fn can_use_currency(
        &self,
        currency: CurrencyKind,
        min_sockets: usize,
    ) -> Result<(), String> {
        if self.is_corrupted {
            return Err("Item is Corrupted".into());
        }
        if self.is_mirrored {
            return Err("Item is Mirrored".into());
        }
        if self.is_unidentified {
            return Err("Item is Unidentified".into());
        }
        if self.is_unmodifiable {
            return Err("Item is Unmodifiable".into());
        }

        match currency {
            CurrencyKind::Alt => {
                if self.rarity.as_deref() != Some("Magic") {
                    return Err(format!(
                        "Item rarity is {:?}, expected 'Magic'",
                        self.rarity.as_deref().unwrap_or("None")
                    ));
                }
                Ok(())
            }
            CurrencyKind::Chaos => {
                if self.rarity.as_deref() != Some("Rare") {
                    return Err(format!(
                        "Item rarity is {:?}, expected 'Rare'",
                        self.rarity.as_deref().unwrap_or("None")
                    ));
                }
                Ok(())
            }
            CurrencyKind::AlchScour => {
                if !matches!(self.rarity.as_deref(), Some("Normal" | "Magic" | "Rare")) {
                    return Err(format!(
                        "Item rarity is {:?}, expected Normal/Magic/Rare",
                        self.rarity.as_deref().unwrap_or("None")
                    ));
                }
                Ok(())
            }
            CurrencyKind::Chromatic => {
                let sc = self.socket_count();
                if sc == 0 {
                    return Err("Item has no sockets".into());
                }
                if min_sockets > 0 && sc < min_sockets {
                    return Err(format!(
                        "Item has {sc} socket(s), target needs at least {min_sockets}"
                    ));
                }
                Ok(())
            }
            CurrencyKind::Fusing => {
                let need = min_sockets.max(2);
                let sc = self.socket_count();
                if sc < need {
                    return Err(format!("Item has {sc} socket(s), need at least {need}"));
                }
                Ok(())
            }
            CurrencyKind::Jeweller => {
                if self.socket_count() == 0 {
                    if !matches!(
                        self.rarity.as_deref(),
                        Some("Normal" | "Magic" | "Rare" | "Unique")
                    ) {
                        return Err("Item cannot be socketed".into());
                    }
                    if let Some(ref cls) = self.item_class {
                        let cl = cls.to_ascii_lowercase();
                        if cl.contains("flask")
                            || cl.contains("jewel")
                            || cl.contains("map")
                            || cl.contains("tincture")
                            || cl.contains("amulet")
                            || cl.contains("quiver")
                            || cl.contains("currency")
                            || cl.contains("gem")
                            || cl.contains("divination")
                        {
                            return Err(format!("Item class '{cls}' cannot be socketed"));
                        }
                    }
                }
                Ok(())
            }
        }
    }
}

/// Strip single-line and multi-line parenthesized reminder blocks that PoE `Ctrl+Alt+C`
/// appends below mods (e.g. `(Tailwind increases Action Speed by 8%...)`), tracking paren depth
/// so nested parentheses inside reminder text are stripped cleanly too.
fn strip_reminder_lines(lines: &[String], skip_adv_headers: bool) -> Vec<String> {
    let mut out = Vec::with_capacity(lines.len());
    let mut open_parens: i32 = 0;
    for ln in lines {
        if skip_adv_headers && is_adv_header(ln) {
            open_parens = 0;
            continue;
        }
        let t = ln.trim();
        if open_parens > 0 {
            for ch in t.chars() {
                match ch {
                    '(' => open_parens += 1,
                    ')' => open_parens = (open_parens - 1).max(0),
                    _ => {}
                }
            }
            continue;
        }
        if t.starts_with('(') {
            let mut depth = 0i32;
            for ch in t.chars() {
                match ch {
                    '(' => depth += 1,
                    ')' => depth = (depth - 1).max(0),
                    _ => {}
                }
            }
            if depth > 0 {
                open_parens = depth;
                continue;
            }
            if is_reminder_line(t) {
                continue;
            }
        }
        out.push(ln.clone());
    }
    out
}

fn split_explicit_section(lines: &[String], item: &mut ParsedItem) {
    let has_adv = lines.iter().any(|ln| is_adv_header(ln));
    if has_adv {
        item.is_advanced = true;
    }

    if !has_adv {
        for raw_ln in strip_reminder_lines(lines, false) {
            let is_frac = raw_ln.contains("(fractured)");
            let is_craft = raw_ln.contains("(crafted)");
            let disp_ln = strip_advanced_line_annotations(&raw_ln);
            let match_ln = clean_mod_line_for_matching(&raw_ln);
            if is_frac {
                item.fractured_lines.push(disp_ln);
                item.fractured_advanced_lines.push(raw_ln);
                if !match_ln.is_empty() {
                    item.mods.push(ParsedMod {
                        kind: ModKind::Other,
                        name: String::new(),
                        tier: None,
                        lines: vec![match_ln],
                        is_fractured: true,
                        is_crafted: false,
                    });
                }
            } else if is_craft {
                item.crafted_lines.push(disp_ln);
                item.crafted_advanced_lines.push(raw_ln);
                if !match_ln.is_empty() {
                    item.mods.push(ParsedMod {
                        kind: ModKind::Other,
                        name: String::new(),
                        tier: None,
                        lines: vec![match_ln],
                        is_fractured: false,
                        is_crafted: true,
                    });
                }
            } else {
                item.explicit_lines.push(disp_ln);
                item.explicit_advanced_lines.push(raw_ln);
                if !match_ln.is_empty() {
                    item.mods.push(ParsedMod {
                        kind: ModKind::Other,
                        name: String::new(),
                        tier: None,
                        lines: vec![match_ln],
                        is_fractured: false,
                        is_crafted: false,
                    });
                }
            }
        }
        return;
    }

    let mut groups: Vec<Vec<String>> = Vec::new();
    for ln in lines {
        if is_adv_header(ln) || groups.is_empty() {
            groups.push(vec![ln.clone()]);
        } else if let Some(last) = groups.last_mut() {
            last.push(ln.clone());
        }
    }

    for grp in groups {
        let header = grp
            .first()
            .filter(|ln| is_adv_header(ln))
            .map(String::as_str)
            .unwrap_or("");
        let raw_mod_lines = strip_reminder_lines(&grp, true);
        let is_frac = raw_mod_lines.iter().any(|ln| ln.contains("(fractured)"))
            || header.contains("Fractured ");
        let is_craft = raw_mod_lines.iter().any(|ln| ln.contains("(crafted)"))
            || header.contains("Master Crafted");
        let disp_lines: Vec<String> = raw_mod_lines
            .iter()
            .map(|ln| strip_advanced_line_annotations(ln))
            .filter(|ln| !ln.is_empty())
            .collect();
        let clean_lines: Vec<String> = raw_mod_lines
            .iter()
            .map(|ln| clean_mod_line_for_matching(ln))
            .filter(|ln| !ln.is_empty())
            .collect();

        let mut kind = ModKind::Other;
        let mut mname = String::new();
        let mut tier = None;
        if !header.is_empty()
            && let Some(caps) = ADV_MOD_HEADER_RE.captures(header)
        {
            kind = if caps
                .get(1)
                .is_some_and(|m| m.as_str().eq_ignore_ascii_case("prefix"))
            {
                ModKind::Prefix
            } else {
                ModKind::Suffix
            };
            mname = caps
                .get(2)
                .map(|m| m.as_str().to_string())
                .unwrap_or_default();
            tier = caps.get(3).and_then(|m| m.as_str().parse::<u32>().ok());
        }

        if !clean_lines.is_empty() {
            item.mods.push(ParsedMod {
                kind,
                name: mname,
                tier,
                lines: clean_lines,
                is_fractured: is_frac,
                is_crafted: is_craft,
            });
        }

        if is_frac {
            item.fractured_advanced_lines.extend(grp);
            item.fractured_lines.extend(disp_lines);
        } else if is_craft {
            item.crafted_advanced_lines.extend(grp);
            item.crafted_lines.extend(disp_lines);
        } else {
            item.explicit_advanced_lines.extend(grp);
            item.explicit_lines.extend(disp_lines);
        }
    }
}

pub fn parse_item(raw_text: &str) -> Option<ParsedItem> {
    if raw_text.trim().is_empty() {
        return None;
    }
    let normalized = raw_text.replace("\r\n", "\n").replace('\r', "\n");
    let normalized = normalized.trim().to_string();

    let mut sections: Vec<Vec<String>> = Vec::new();
    let mut cur: Vec<String> = Vec::new();
    for raw_ln in normalized.split('\n') {
        let ln = raw_ln.trim_end();
        if ln == SECTION_SEP {
            if !cur.is_empty() {
                sections.push(std::mem::take(&mut cur));
            }
        } else if !ln.is_empty() {
            cur.push(ln.to_string());
        }
    }
    if !cur.is_empty() {
        sections.push(cur);
    }
    if sections.is_empty() {
        return None;
    }

    let mut item_class = None;
    let mut rarity = None;
    let mut name_lines = Vec::new();
    for ln in &sections[0] {
        if let Some(rest) = ln.strip_prefix("Item Class:") {
            item_class = Some(rest.trim().to_string());
        } else if let Some(rest) = ln.strip_prefix("Rarity:") {
            rarity = Some(rest.trim().to_string());
        } else {
            name_lines.push(ln.clone());
        }
    }
    if item_class.is_none() && rarity.is_none() {
        return None;
    }

    let mut item = ParsedItem {
        raw_text: normalized,
        item_class,
        rarity,
        name_lines,
        ..Default::default()
    };

    let mut explicit_candidates: Vec<&Vec<String>> = Vec::new();

    for sec in &sections[1..] {
        for ln in sec {
            if ln == "Corrupted" {
                item.is_corrupted = true;
            } else if ln == "Mirrored" {
                item.is_mirrored = true;
            } else if ln == "Unidentified" {
                item.is_unidentified = true;
            } else if ln == "Unmodifiable" {
                item.is_unmodifiable = true;
            } else if ln == "Fractured Item" {
                item.is_fractured_item = true;
            } else if ln == "Synthesised Item" {
                item.is_synthesised = true;
            } else if let Some(eld) = match ln.as_str() {
                "Searing Exarch Item" => Some("searing_exarch"),
                "Eater of Worlds Item" => Some("eater_of_worlds"),
                _ => None,
            } {
                if !item.eldritch_influences.iter().any(|x| x == eld) {
                    item.eldritch_influences.push(eld.to_string());
                }
            } else if let Some(inf) = match ln.as_str() {
                "Shaper Item" => Some("shaper"),
                "Elder Item" => Some("elder"),
                "Crusader Item" => Some("crusader"),
                "Redeemer Item" => Some("redeemer"),
                "Hunter Item" => Some("hunter"),
                "Warlord Item" => Some("warlord"),
                _ => None,
            } {
                if !item.influences.iter().any(|x| x == inf) {
                    item.influences.push(inf.to_string());
                }
            } else if let Some(rest) = ln.strip_prefix("Item Level:") {
                if let Ok(ilvl) = rest.trim().parse::<u32>() {
                    item.item_level = Some(ilvl);
                }
            } else if let Some(rest) = ln.strip_prefix("Stack Size:") {
                let count_part = rest.split('/').next().unwrap_or(rest).trim();
                let digits: String = count_part.chars().filter(|c| c.is_ascii_digit()).collect();
                if let Ok(sz) = digits.parse::<u32>() {
                    item.stack_size = Some(sz);
                }
            } else if let Some(rest) = ln.strip_prefix("Sockets:") {
                let raw_sock = rest.trim().to_string();
                item.socket_groups = parse_sockets(&raw_sock);
                item.sockets_raw = raw_sock;
            } else if let Some(rest) = ln.strip_prefix("Physical Damage:") {
                item.phys_dmg_avg = avg_dmg_sum(rest);
            } else if let Some(rest) = ln.strip_prefix("Elemental Damage:") {
                item.elem_dmg_avg = avg_dmg_sum(rest);
            } else if let Some(rest) = ln.strip_prefix("Chaos Damage:") {
                item.chaos_dmg_avg = avg_dmg_sum(rest);
            } else if let Some(rest) = ln.strip_prefix("Attacks per Second:") {
                item.attacks_per_second = first_float(rest);
            } else if let Some(rest) = ln.strip_prefix("Critical Strike Chance:") {
                item.crit_chance = first_float(rest);
            }
        }

        if sec.first().is_some_and(|s| s.starts_with("Item Level:")) {
            continue;
        }
        if is_property_section(sec) {
            continue;
        }
        if is_metadata_section(sec) {
            continue;
        }
        if is_tagged_section(sec, "(enchant)") {
            item.enchant_lines.extend(strip_adv_headers(sec));
            continue;
        }
        if is_tagged_section(sec, "(implicit)") {
            item.implicit_lines.extend(strip_adv_headers(sec));
            continue;
        }
        if is_tagged_section(sec, "(scourge)") || is_tagged_section(sec, "(crucible)") {
            continue;
        }

        explicit_candidates.push(sec);
    }

    let chosen_explicit = explicit_candidates
        .iter()
        .copied()
        .find(|sec| sec.iter().any(|ln| is_adv_header(ln)))
        .or_else(|| explicit_candidates.first().copied());
    if let Some(first_explicit) = chosen_explicit {
        split_explicit_section(first_explicit, &mut item);
    }

    Some(item)
}
