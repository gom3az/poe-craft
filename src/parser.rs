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
    "Item Quantity:",
    "Item Rarity:",
    "Monster Pack Size:",
    "More Maps:",
    "More Scarabs:",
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
    "Cluster Jewel",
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
        r#"(?i)^\{\s*(?:(?:Fractured|Master\s+Crafted|Synthesised)\s+)*(Prefix|Suffix)\s+Modifier\s+"([^"]*)"(?:.*?\((?:Tier|Rank):\s*(\d+)\))?"#,
    )
    .expect("valid adv mod header regex")
});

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
    pub item_level: Option<u32>,
    pub influences: Vec<String>,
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
                if self.socket_count() == 0
                    && !matches!(
                        self.rarity.as_deref(),
                        Some("Normal" | "Magic" | "Rare" | "Unique")
                    )
                {
                    return Err("Item cannot be socketed".into());
                }
                Ok(())
            }
        }
    }
}

fn split_explicit_section(lines: &[String], item: &mut ParsedItem) {
    let has_adv = lines.iter().any(|ln| is_adv_header(ln));
    if has_adv {
        item.is_advanced = true;
    }

    if !has_adv {
        for ln in lines {
            if is_reminder_line(ln) {
                continue;
            }
            if ln.ends_with("(fractured)") {
                item.fractured_lines.push(ln.clone());
                item.fractured_advanced_lines.push(ln.clone());
                item.mods.push(ParsedMod {
                    kind: ModKind::Other,
                    name: String::new(),
                    tier: None,
                    lines: vec![ln.clone()],
                    is_fractured: true,
                    is_crafted: false,
                });
            } else if ln.ends_with("(crafted)") {
                item.crafted_lines.push(ln.clone());
                item.crafted_advanced_lines.push(ln.clone());
                item.mods.push(ParsedMod {
                    kind: ModKind::Other,
                    name: String::new(),
                    tier: None,
                    lines: vec![ln.clone()],
                    is_fractured: false,
                    is_crafted: true,
                });
            } else {
                item.explicit_lines.push(ln.clone());
                item.explicit_advanced_lines.push(ln.clone());
                item.mods.push(ParsedMod {
                    kind: ModKind::Other,
                    name: String::new(),
                    tier: None,
                    lines: vec![ln.clone()],
                    is_fractured: false,
                    is_crafted: false,
                });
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
        let mod_lines: Vec<String> = grp
            .iter()
            .filter(|ln| !is_adv_header(ln) && !is_reminder_line(ln))
            .cloned()
            .collect();
        let is_frac =
            mod_lines.iter().any(|ln| ln.ends_with("(fractured)")) || header.contains("Fractured ");
        let is_craft = mod_lines.iter().any(|ln| ln.ends_with("(crafted)"))
            || header.contains("Master Crafted");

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

        if !mod_lines.is_empty() {
            item.mods.push(ParsedMod {
                kind,
                name: mname,
                tier,
                lines: mod_lines.clone(),
                is_fractured: is_frac,
                is_crafted: is_craft,
            });
        }

        if is_frac {
            item.fractured_advanced_lines.extend(grp);
            item.fractured_lines.extend(mod_lines);
        } else if is_craft {
            item.crafted_advanced_lines.extend(grp);
            item.crafted_lines.extend(mod_lines);
        } else {
            item.explicit_advanced_lines.extend(grp);
            item.explicit_lines.extend(mod_lines);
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

    if let Some(first_explicit) = explicit_candidates.first() {
        split_explicit_section(first_explicit, &mut item);
    }

    Some(item)
}
