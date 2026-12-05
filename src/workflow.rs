//! End-to-end multi-step automated crafting workflow engine.
//!
//! Orchestrates full Path of Exile crafting pipelines (attached to Crafting Guides)
//! across **both Donor and Target** items in inventory:
//! - `EnsureInfluence`: inspects item influence; skips if already influenced or applies Conqueror's Exalt.
//! - `RollBuilder` / `RollQuick`: runs `RecipeEngine` uniformly on either Donor or Target with
//!   Shift-click fast rolling, calibrated stash tab switching, and `max_influence_mods` safety.
//! - `ApplyOnce`: single-orb application with optional verification.
//! - `CombineItems`: pre-verifies Donor & Target (including ≤1 influence mod each), applies
//!   Awakener's Orb (`Donor → Target`), and verifies the merged result.
//! - `ManualWait`: pauses for Benchcraft / Harvest / Veiled / Beastcraft / Dominance steps,
//!   notifies the user, waits for confirmation, and verifies post-conditions before advancing.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::clipboard::ClipboardLike;
use crate::config::{
    CoordProfile, OrbVerifyError, StashNavigator, orb_display_name, stash_tab_display_name,
};
use crate::engine::{RunStatus, check_poe_window, sleep_interruptible};
use crate::hypr::{DEFAULT_OVERLAY_WINDOW_REGEX, DEFAULT_POE_WINDOW_REGEX, HyprLike, Point};
use crate::matcher::{MatchMode, compile_regex};
use crate::mod_db::ModDb;
use crate::notify::NotifierLike;
use crate::parser::{ModKind, ParsedItem, parse_item};
use crate::recipe::{
    CopyMode, Recipe, parse_recipe_value, validate_builder_spec_preconditions,
};
use crate::recipe_builder::{BuilderSpec, compile_builder_recipe};
use crate::recipe_engine::{RecipeEngine, RecipeEngineConfig, format_spent_map};
use crate::uinput::VirtualInputLike;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ItemSlot {
    #[default]
    Target,
    Donor,
}

impl ItemSlot {
    pub fn label(self) -> &'static str {
        match self {
            Self::Target => "Target",
            Self::Donor => "Donor",
        }
    }

    pub fn tag(self) -> &'static str {
        match self {
            Self::Target => "TARGET",
            Self::Donor => "DONOR",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ManualStepKind {
    Benchcraft,
    Harvest,
    Veiled,
    Beastcraft,
    Dominance,
    Eldritch,
    Prep,
    Restock,
    #[default]
    Other,
}

impl ManualStepKind {
    pub const ALL: &'static [ManualStepKind] = &[
        ManualStepKind::Benchcraft,
        ManualStepKind::Harvest,
        ManualStepKind::Veiled,
        ManualStepKind::Beastcraft,
        ManualStepKind::Dominance,
        ManualStepKind::Eldritch,
        ManualStepKind::Prep,
        ManualStepKind::Restock,
        ManualStepKind::Other,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Benchcraft => "Benchcraft",
            Self::Harvest => "Harvest",
            Self::Veiled => "Veiled Orb",
            Self::Beastcraft => "Beastcraft",
            Self::Dominance => "Dominance",
            Self::Eldritch => "Eldritch",
            Self::Prep => "Prep",
            Self::Restock => "Restock Currency",
            Self::Other => "Manual",
        }
    }

    pub fn badge(self) -> &'static str {
        match self {
            Self::Benchcraft => "WAIT: BENCH",
            Self::Harvest => "WAIT: HARVEST",
            Self::Veiled => "WAIT: VEILED",
            Self::Beastcraft => "WAIT: BEAST",
            Self::Dominance => "WAIT: DOMINANCE",
            Self::Eldritch => "WAIT: ELDRITCH",
            Self::Prep => "WAIT: PREP",
            Self::Restock => "WAIT: RESTOCK",
            Self::Other => "WAIT: MANUAL",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModCheck {
    pub label: String,
    pub regex: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>, // "prefix" | "suffix"
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tier: Option<u32>,
    #[serde(default)]
    pub include_crafted: bool,
    #[serde(default)]
    pub include_fractured: bool,
}

impl ModCheck {
    pub fn simple(label: impl Into<String>, regex: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            regex: regex.into(),
            kind: None,
            max_tier: None,
            include_crafted: false,
            include_fractured: true,
        }
    }

    pub fn matches_item(&self, item: &ParsedItem) -> bool {
        let Ok(rx) = compile_regex(&self.regex, false) else {
            return false;
        };
        let want_kind = match self.kind.as_deref() {
            Some("prefix") => Some(ModKind::Prefix),
            Some("suffix") => Some(ModKind::Suffix),
            _ => None,
        };
        for m in &item.mods {
            if m.is_fractured && !self.include_fractured {
                continue;
            }
            if m.is_crafted && !self.include_crafted {
                continue;
            }
            if let Some(wk) = want_kind
                && m.kind != ModKind::Other
                && m.kind != wk
            {
                continue;
            }
            let lower_name = m.name.to_ascii_lowercase();
            let is_elev = m.tier == Some(0)
                || lower_name.starts_with("elevated ")
                || lower_name.contains(" elevated ")
                || lower_name.ends_with(" of elevation");
            if let Some(max_t) = self.max_tier {
                let eff_t = match m.tier {
                    Some(t) => Some(t),
                    None if is_elev => Some(0),
                    None if m.kind != ModKind::Other => Some(1),
                    None => None,
                };
                if eff_t.is_none_or(|t| t > max_t) {
                    continue;
                }
            }
            let clean_lines: Vec<String> = m
                .lines
                .iter()
                .map(|ln| crate::parser::clean_mod_line_for_matching(ln))
                .filter(|ln| !ln.is_empty())
                .collect();
            let joined = clean_lines.join("\n");
            if rx.is_match(&joined) || clean_lines.iter().any(|ln| rx.is_match(ln)) {
                return true;
            }
        }
        false
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ItemCheckSpec {
    #[serde(default)]
    pub rarity: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_ilvl: Option<u32>,
    #[serde(default)]
    pub required_influences: Vec<String>,
    #[serde(default)]
    pub forbidden_influences: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uninfluenced: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_influence_mods: Option<(String, usize)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_influence_mods: Option<(String, usize)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_open_prefixes: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_open_suffixes: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_open_affixes: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub require_crafted_mod: Option<bool>,
    #[serde(default)]
    pub required_mods: Vec<ModCheck>,
    #[serde(default)]
    pub forbidden_mods: Vec<ModCheck>,
}

#[derive(Debug, Clone, Default)]
pub struct CheckReport {
    pub passed: bool,
    pub passed_items: Vec<String>,
    pub failed_items: Vec<String>,
}

impl ItemCheckSpec {
    pub fn is_empty(&self) -> bool {
        self.rarity.is_empty()
            && self.min_ilvl.is_none()
            && self.required_influences.is_empty()
            && self.forbidden_influences.is_empty()
            && self.uninfluenced.is_none()
            && self.max_influence_mods.is_none()
            && self.min_influence_mods.is_none()
            && self.min_open_prefixes.is_none()
            && self.min_open_suffixes.is_none()
            && self.min_open_affixes.is_none()
            && self.require_crafted_mod.is_none()
            && self.required_mods.is_empty()
            && self.forbidden_mods.is_empty()
    }

    pub fn checklist_labels(&self) -> Vec<String> {
        let mut out = Vec::new();
        if !self.rarity.is_empty() {
            out.push(format!("Rarity: {}", self.rarity.join(" / ")));
        }
        if let Some(il) = self.min_ilvl {
            out.push(format!("Item Level ≥ {il}"));
        }
        if !self.required_influences.is_empty() {
            out.push(format!(
                "Influence: {}",
                self.required_influences.join(" + ")
            ));
        }
        if self.uninfluenced == Some(true) {
            out.push("Uninfluenced base".into());
        }
        if let Some((ref inf, max_n)) = self.max_influence_mods {
            out.push(format!("At most {max_n} {inf} mod(s)"));
        }
        if let Some((ref inf, min_n)) = self.min_influence_mods {
            out.push(format!("At least {min_n} {inf} mod(s)"));
        }
        if let Some(n) = self.min_open_prefixes {
            out.push(format!("At least {n} open Prefix(es)"));
        }
        if let Some(n) = self.min_open_suffixes {
            out.push(format!("At least {n} open Suffix(es)"));
        }
        if let Some(n) = self.min_open_affixes {
            out.push(format!("At least {n} open Affix(es)"));
        }
        if self.require_crafted_mod == Some(true) {
            out.push("Bench-crafted modifier present".into());
        } else if self.require_crafted_mod == Some(false) {
            out.push("No bench-crafted modifier".into());
        }
        for m in &self.required_mods {
            out.push(format!("Mod: {}", m.label));
        }
        for m in &self.forbidden_mods {
            out.push(format!("Must NOT have: {}", m.label));
        }
        out
    }

    pub fn evaluate(&self, item: &ParsedItem, mod_db: Option<&ModDb>) -> CheckReport {
        let mut passed_items = Vec::new();
        let mut failed_items = Vec::new();

        if !self.rarity.is_empty() {
            let rar = item.rarity.as_deref().unwrap_or("Unknown");
            if self.rarity.iter().any(|r| r.eq_ignore_ascii_case(rar)) {
                passed_items.push(format!("Rarity is {rar}"));
            } else {
                failed_items.push(format!(
                    "Expected rarity {}, found {rar}",
                    self.rarity.join("/")
                ));
            }
        }

        if let Some(min_il) = self.min_ilvl {
            match item.item_level {
                Some(il) if il >= min_il => passed_items.push(format!("iLvl {il} ≥ {min_il}")),
                Some(il) => failed_items.push(format!("Item Level is {il}, requires ≥ {min_il}")),
                None => failed_items.push(format!("Item Level unknown, requires ≥ {min_il}")),
            }
        }

        for inf in &self.required_influences {
            if item.has_influence(inf) {
                passed_items.push(format!("Has {inf} influence"));
            } else {
                failed_items.push(format!("Missing {inf} influence"));
            }
        }

        for inf in &self.forbidden_influences {
            if item.has_influence(inf) {
                failed_items.push(format!("Has forbidden {inf} influence"));
            } else {
                passed_items.push(format!("No {inf} influence"));
            }
        }

        if let Some(want_uninf) = self.uninfluenced {
            if item.is_uninfluenced() == want_uninf {
                passed_items.push(if want_uninf {
                    "Uninfluenced base".into()
                } else {
                    "Influenced base".into()
                });
            } else {
                failed_items.push(if want_uninf {
                    format!(
                        "Expected uninfluenced item, found {}",
                        item.influences.join("/")
                    )
                } else {
                    "Expected influenced item, found uninfluenced".into()
                });
            }
        }

        if let Some((ref inf, max_n)) = self.max_influence_mods
            && let Some(db) = mod_db
        {
            let cnt = db.count_influence_mods(item, inf);
            if cnt <= max_n {
                passed_items.push(format!("{cnt} {inf} mod(s) (≤ {max_n})"));
            } else {
                failed_items.push(format!(
                    "Found {cnt} {inf} mods — must have at most {max_n} (risk of wrong Awakener transfer)"
                ));
            }
        }

        if let Some((ref inf, min_n)) = self.min_influence_mods
            && let Some(db) = mod_db
        {
            let cnt = db.count_influence_mods(item, inf);
            if cnt >= min_n {
                passed_items.push(format!("{cnt} {inf} mod(s) (≥ {min_n})"));
            } else {
                failed_items.push(format!(
                    "Found {cnt} {inf} mod(s) — requires at least {min_n}"
                ));
            }
        }

        if let Some(n) = self.min_open_prefixes {
            let open = item.open_prefixes();
            if open >= n {
                passed_items.push(format!("{open} open Prefix(es)"));
            } else {
                failed_items.push(format!("Need ≥ {n} open Prefix(es), found {open}"));
            }
        }

        if let Some(n) = self.min_open_suffixes {
            let open = item.open_suffixes();
            if open >= n {
                passed_items.push(format!("{open} open Suffix(es)"));
            } else {
                failed_items.push(format!("Need ≥ {n} open Suffix(es), found {open}"));
            }
        }

        if let Some(n) = self.min_open_affixes {
            let open = item.open_affixes();
            if open >= n {
                passed_items.push(format!("{open} open Affix(es)"));
            } else {
                failed_items.push(format!("Need ≥ {n} open Affix(es), found {open}"));
            }
        }

        if let Some(want_c) = self.require_crafted_mod {
            let has_c = item.has_crafted_mod();
            if has_c == want_c {
                passed_items.push(if want_c {
                    "Crafted mod present".into()
                } else {
                    "No crafted mod".into()
                });
            } else {
                failed_items.push(if want_c {
                    "Missing expected bench-crafted modifier".into()
                } else {
                    "Unexpected bench-crafted modifier present".into()
                });
            }
        }

        for m in &self.required_mods {
            if m.matches_item(item) {
                passed_items.push(format!("Has: {}", m.label));
            } else {
                failed_items.push(format!("Missing: {}", m.label));
            }
        }

        for m in &self.forbidden_mods {
            if m.matches_item(item) {
                failed_items.push(format!("Found forbidden mod: {}", m.label));
            } else {
                passed_items.push(format!("No: {}", m.label));
            }
        }

        CheckReport {
            passed: failed_items.is_empty(),
            passed_items,
            failed_items,
        }
    }
}

fn default_awakener_orb() -> String {
    "awakener".into()
}

/// Structured automation specification for a single step in a Crafting Guide.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WorkflowStepKind {
    /// Inspect `slot` in inventory; if already `influence`, skip; if uninfluenced,
    /// prepare Rare + open affix and apply `<influence>_exalt`, then verify.
    EnsureInfluence {
        #[serde(default)]
        slot: ItemSlot,
        influence: String,
    },
    /// Execute `RecipeEngine` on `slot` (Target or Donor) using a `BuilderSpec`
    /// with Shift-click fast rolling, stash tab switching, and optional `max_influence_mods` safety.
    RollBuilder {
        #[serde(default)]
        slot: ItemSlot,
        spec: BuilderSpec,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_influence_mods: Option<usize>,
    },
    /// Execute `RecipeEngine` on `slot` (Target or Donor) for a single-currency target
    /// (e.g. Enkindling Orb, Chromatic, Alt, Chaos).
    RollQuick {
        #[serde(default)]
        slot: ItemSlot,
        currency_slot: String,
        regex: String,
        #[serde(default)]
        mode: MatchMode,
        #[serde(default)]
        include_fractured: bool,
    },
    /// Apply a single orb once to `slot`, then optionally verify `verify`.
    ApplyOnce {
        #[serde(default)]
        slot: ItemSlot,
        orb: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        verify: Option<ItemCheckSpec>,
    },
    /// Awakener's Orb merge: pre-verify Donor & Target in inventory, right-click `orb`,
    /// left-click Donor (destroyed), left-click Target (kept), then verify merged item.
    CombineItems {
        #[serde(default = "default_awakener_orb")]
        orb: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        donor_verify: Option<ItemCheckSpec>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target_verify: Option<ItemCheckSpec>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        post_verify: Option<ItemCheckSpec>,
    },
    /// Automated crafting-bench craft. The bench must be opened manually and the item placed
    /// in the slot; the workflow verifies the slot via Ctrl+C before clicking panel points.
    BenchCraft {
        #[serde(default)]
        slot: ItemSlot,
        mod_text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        verify: Option<ItemCheckSpec>,
    },
    /// Harvest hand-off: opens nothing automatically; waits for the player to open the
    /// Horticrafting Station and choose a craft.
    HarvestOpen {
        #[serde(default)]
        slot: ItemSlot,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        verify: Option<ItemCheckSpec>,
    },
    /// Pause in `WaitingForUser` state for Benchcraft / Harvest / Veiled / Beastcraft / Dominance,
    /// then copy and verify `slot` before advancing to the next step.
    ManualWait {
        #[serde(default)]
        slot: ItemSlot,
        #[serde(default)]
        kind: ManualStepKind,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        verify: Option<ItemCheckSpec>,
    },
}

impl WorkflowStepKind {
    pub fn badge_label(&self) -> String {
        match self {
            Self::EnsureInfluence { slot, influence } => {
                format!(
                    "INFLUENCE ({} · {})",
                    slot.label(),
                    capitalize_word(influence)
                )
            }
            Self::RollBuilder { slot, .. } | Self::RollQuick { slot, .. } => {
                format!("AUTO ROLL ({})", slot.label())
            }
            Self::ApplyOnce { slot, orb, .. } => {
                format!("APPLY {} ({})", orb.to_ascii_uppercase(), slot.label())
            }
            Self::CombineItems { .. } => "MERGE (DONOR → TARGET)".into(),
            Self::BenchCraft { slot, .. } => format!("AUTO BENCH ({})", slot.label()),
            Self::HarvestOpen { slot, .. } => format!("OPEN HARVEST ({})", slot.label()),
            Self::ManualWait { kind, .. } => kind.badge().into(),
        }
    }

    pub fn uses_donor(&self) -> bool {
        match self {
            Self::CombineItems { .. } => true,
            Self::EnsureInfluence { slot, .. }
            | Self::RollBuilder { slot, .. }
            | Self::RollQuick { slot, .. }
            | Self::ApplyOnce { slot, .. }
            | Self::BenchCraft { slot, .. }
            | Self::HarvestOpen { slot, .. }
            | Self::ManualWait { slot, .. } => *slot == ItemSlot::Donor,
        }
    }

    pub fn required_orbs(&self) -> Vec<String> {
        let mut out = Vec::new();
        let mut push = |s: String| {
            if !out.contains(&s) {
                out.push(s);
            }
        };
        match self {
            Self::EnsureInfluence { influence, .. } => {
                let inf = influence.trim().to_ascii_lowercase();
                if matches!(inf.as_str(), "hunter" | "redeemer" | "warlord" | "crusader") {
                    push(format!("{inf}_exalt"));
                }
            }
            Self::RollBuilder { spec, .. } => {
                for o in &spec.orbs {
                    push(o.slot_key().to_string());
                }
            }
            Self::RollQuick { currency_slot, .. } => {
                push(currency_slot.trim().to_ascii_lowercase());
            }
            Self::ApplyOnce { orb, .. } => {
                push(orb.trim().to_ascii_lowercase());
            }
            Self::CombineItems { orb, .. } => {
                push(orb.trim().to_ascii_lowercase());
            }
            Self::BenchCraft { .. } | Self::HarvestOpen { .. } | Self::ManualWait { .. } => {}
        }
        out
    }
}

fn capitalize_word(s: &str) -> String {
    let mut ch = s.chars();
    match ch.next() {
        Some(f) => format!("{}{}", f.to_uppercase(), ch.as_str()),
        None => String::new(),
    }
}

/// Compile a `RollBuilder` spec into a `Recipe`, injecting `max_influence_mods` directly into
/// every `stop_hit` rule so `RecipeEngine` automatically keeps rolling if 2+ influence mods hit.
pub fn compile_roll_builder_recipe(
    spec: &BuilderSpec,
    max_influence_mods: Option<usize>,
) -> Result<Recipe, String> {
    let val = compile_builder_recipe(spec)?;
    let mut recipe = parse_recipe_value(&val)?;
    if let Some(max_n) = max_influence_mods
        && spec.influences.len() == 1
    {
        let inf = spec.influences[0].trim().to_ascii_lowercase();
        for rule in &mut recipe.rules {
            if rule.action == "stop_hit" || rule.action.starts_with("stop_hit:") {
                rule.cond.max_influence_mods = Some((inf.clone(), max_n));
            }
        }
        recipe.copy_mode = CopyMode::Advanced;
    }
    Ok(recipe)
}

/// Compile a `RollQuick` step into a standard `Recipe` so ALL rolling (Target & Donor, multi-orb & single-orb)
/// executes uniformly through `RecipeEngine` with Shift-click and stash tab switching.
pub fn compile_roll_quick_recipe(
    title: &str,
    currency_slot: &str,
    regex: &str,
    mode: MatchMode,
    include_fractured: bool,
) -> Result<Recipe, String> {
    let orb = currency_slot.trim().to_ascii_lowercase();
    let copy_mode = match mode {
        MatchMode::Advanced => "advanced",
        _ => "standard",
    };
    let raw = json!({
        "id": format!("quick_{orb}"),
        "name": title,
        "copy_mode": copy_mode,
        "orbs": [orb],
        "matchers": {
            "goal": {
                "regex": regex,
                "mode": mode.as_str(),
                "include_fractured": include_fractured,
            }
        },
        "rules": [
            { "name": "Hit target", "if": { "matches": ["goal"] }, "do": "stop_hit:Matched target!" },
            { "name": format!("Use {}", orb_display_name(&orb)), "if": {}, "do": format!("use:{orb}") }
        ]
    });
    parse_recipe_value(&raw)
}

#[derive(Debug, Clone)]
pub struct WorkflowStepInput {
    pub index: usize,
    pub title: String,
    pub detail: String,
    pub tip: Option<String>,
    pub kind: WorkflowStepKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkflowStepStatus {
    Pending,
    Running,
    WaitingForUser,
    Done,
    Skipped,
    Error,
}

#[derive(Debug, Clone)]
pub struct ManualWaitPrompt {
    pub step_idx: usize,
    pub title: String,
    pub kind: ManualStepKind,
    pub slot: ItemSlot,
    pub detail: String,
    pub tip: Option<String>,
    pub checklist: Vec<String>,
    pub last_report: Option<CheckReport>,
    pub last_error: Option<String>,
    pub fallback_reason: Option<String>,
    pub awaiting_confirm: bool,
}

#[derive(Debug, Clone)]
pub struct WorkflowStepSummary {
    pub index: usize,
    pub title: String,
    pub badge: String,
    pub status: WorkflowStepStatus,
}

#[derive(Debug, Clone)]
pub struct WorkflowLiveState {
    pub guide_id: String,
    pub guide_title: String,
    pub steps: Vec<WorkflowStepSummary>,
    pub current_step_idx: Option<usize>,
    pub active_slot: ItemSlot,
    pub active_tab_label: Option<String>,
    pub shift_click_enabled: bool,
    pub rolls: usize,
    pub rate: f64,
    pub elapsed_s: f64,
    pub spent: BTreeMap<String, usize>,
    pub item_name: String,
    pub mod_lines: Vec<String>,
    pub status_msg: String,
    pub manual_prompt: Option<ManualWaitPrompt>,
    pub finished_status: Option<RunStatus>,
    pub donor_roll_pos: Option<usize>,
    pub target_roll_pos: Option<usize>,
}

impl WorkflowLiveState {
    pub fn new(guide_id: String, guide_title: String, steps: &[WorkflowStepInput], done: &BTreeSet<usize>, shift_click: bool) -> Self {
        let donor_roll_pos = steps.iter().position(|s| {
            matches!(
                s.kind,
                WorkflowStepKind::RollBuilder { slot: ItemSlot::Donor, .. }
                    | WorkflowStepKind::RollQuick { slot: ItemSlot::Donor, .. }
            )
        });
        let target_roll_pos = steps.iter().position(|s| {
            matches!(
                s.kind,
                WorkflowStepKind::RollBuilder { slot: ItemSlot::Target, .. }
                    | WorkflowStepKind::RollQuick { slot: ItemSlot::Target, .. }
            )
        });
        let summaries = steps
            .iter()
            .map(|s| WorkflowStepSummary {
                index: s.index,
                title: s.title.clone(),
                badge: s.kind.badge_label(),
                status: if done.contains(&s.index) {
                    WorkflowStepStatus::Done
                } else {
                    WorkflowStepStatus::Pending
                },
            })
            .collect();
        Self {
            guide_id,
            guide_title,
            steps: summaries,
            current_step_idx: None,
            active_slot: ItemSlot::Target,
            active_tab_label: None,
            shift_click_enabled: shift_click,
            rolls: 0,
            rate: 0.0,
            elapsed_s: 0.0,
            spent: BTreeMap::new(),
            item_name: String::new(),
            mod_lines: Vec::new(),
            status_msg: "Starting automated craft...".into(),
            manual_prompt: None,
            finished_status: None,
            donor_roll_pos,
            target_roll_pos,
        }
    }

    pub fn format_spent(&self) -> String {
        format_spent_map(&self.spent)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkflowCommand {
    Confirm,
    VerifyAndContinue,
    SkipAndContinue,
    /// Rewind the active workflow back to step position `pos_idx` (`0` = Start Over from Step 1),
    /// clearing completed progress for steps `pos_idx..` so a failed/bricked item can be re-rolled.
    RestartFromStep(usize),
    Abort,
}

#[derive(Debug, Clone)]
pub struct WorkflowConfig {
    pub guide_id: String,
    pub guide_title: String,
    pub steps: Vec<WorkflowStepInput>,
    pub completed_indices: BTreeSet<usize>,
    pub profile: CoordProfile,
    pub mod_db: Option<Arc<ModDb>>,
    pub max_rolls_per_step: usize,
    pub post_click_delay_ms: u64,
    pub jitter_ms: u64,
    pub hover_settle_ms: u64,
    pub copy_timeout_ms: u64,
    pub stale_retries: usize,
    pub stale_retry_delay_ms: u64,
    pub max_stale_cycles: usize,
    pub check_window: bool,
    pub window_regex: String,
    pub overlay_window_regex: String,
    pub cursor_abort_radius: i32,
    pub micro_nudge: bool,
    pub shift_click: bool,
    pub tab_switch_delay_ms: u64,
    pub verify_orb_before_pickup: bool,
    pub wait_on_insufficient_currency: bool,
    /// Ask before irreversible automated steps. Disable for hands-off crafting.
    pub confirm_irreversible: bool,
    /// Optional JSONL file receiving one record per step for this run.
    pub run_log_path: Option<PathBuf>,
}

impl WorkflowConfig {
    pub fn new(
        guide_id: String,
        guide_title: String,
        steps: Vec<WorkflowStepInput>,
        completed_indices: BTreeSet<usize>,
        profile: CoordProfile,
    ) -> Self {
        Self {
            guide_id,
            guide_title,
            steps,
            completed_indices,
            profile,
            mod_db: None,
            max_rolls_per_step: 500,
            post_click_delay_ms: 120,
            jitter_ms: 35,
            hover_settle_ms: 18,
            copy_timeout_ms: 350,
            stale_retries: 4,
            stale_retry_delay_ms: 60,
            max_stale_cycles: 3,
            check_window: true,
            window_regex: DEFAULT_POE_WINDOW_REGEX.into(),
            overlay_window_regex: DEFAULT_OVERLAY_WINDOW_REGEX.into(),
            cursor_abort_radius: 80,
            micro_nudge: true,
            shift_click: true,
            tab_switch_delay_ms: 90,
            verify_orb_before_pickup: false,
            wait_on_insufficient_currency: true,
            confirm_irreversible: true,
            run_log_path: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct WorkflowRunResult {
    pub status: RunStatus,
    pub completed_steps: Vec<usize>,
    pub spent: BTreeMap<String, usize>,
    pub elapsed_s: f64,
    pub message: String,
}

type OnWorkflowUpdate<'a> = Box<dyn Fn(&WorkflowLiveState) + 'a>;
type OnStepCompleted<'a> = Box<dyn Fn(usize) + 'a>;
type OnStepsReset<'a> = Box<dyn Fn(&[usize]) + 'a>;

enum StepErr {
    RestartAt(usize),
    Fail(RunStatus, String),
}

impl From<(RunStatus, String)> for StepErr {
    fn from((status, msg): (RunStatus, String)) -> Self {
        Self::Fail(status, msg)
    }
}

pub struct WorkflowEngine<'a> {
    pub cfg: WorkflowConfig,
    hypr: &'a dyn HyprLike,
    vinput: &'a dyn VirtualInputLike,
    clipboard: &'a dyn ClipboardLike,
    notifier: &'a dyn NotifierLike,
    on_update: Option<OnWorkflowUpdate<'a>>,
    on_step_done: Option<OnStepCompleted<'a>>,
    on_steps_reset: Option<OnStepsReset<'a>>,
}

impl<'a> WorkflowEngine<'a> {
    pub fn new(
        cfg: WorkflowConfig,
        hypr: &'a dyn HyprLike,
        vinput: &'a dyn VirtualInputLike,
        clipboard: &'a dyn ClipboardLike,
        notifier: &'a dyn NotifierLike,
    ) -> Self {
        Self {
            cfg,
            hypr,
            vinput,
            clipboard,
            notifier,
            on_update: None,
            on_step_done: None,
            on_steps_reset: None,
        }
    }

    pub fn with_on_update<F>(mut self, cb: F) -> Self
    where
        F: Fn(&WorkflowLiveState) + 'a,
    {
        self.on_update = Some(Box::new(cb));
        self
    }

    pub fn with_on_step_done<F>(mut self, cb: F) -> Self
    where
        F: Fn(usize) + 'a,
    {
        self.on_step_done = Some(Box::new(cb));
        self
    }

    pub fn with_on_steps_reset<F>(mut self, cb: F) -> Self
    where
        F: Fn(&[usize]) + 'a,
    {
        self.on_steps_reset = Some(Box::new(cb));
        self
    }

    fn slot_pos(&self, slot: ItemSlot) -> Result<Point, String> {
        match slot {
            ItemSlot::Target => Ok(self.cfg.profile.item_pos),
            ItemSlot::Donor => self.cfg.profile.donor_item_pos.ok_or_else(|| {
                "Donor item inventory position is not set — click 'Point Item(s) with F9'".into()
            }),
        }
    }

    fn move_and_hover(&self, pt: Point, stop: &AtomicBool) -> Result<bool, String> {
        self.hypr.move_cursor(pt)?;
        if self.cfg.micro_nudge {
            self.vinput.micro_nudge();
        }
        Ok(sleep_interruptible(
            Duration::from_millis(self.cfg.hover_settle_ms),
            stop,
        ))
    }

    fn copy_at(&self, pt: Point, advanced: bool, stop: &AtomicBool) -> Result<ParsedItem, String> {
        let (ok_win, active_lbl) = check_poe_window(
            self.hypr,
            self.cfg.check_window,
            &self.cfg.window_regex,
            &self.cfg.overlay_window_regex,
            stop,
        );
        if !ok_win {
            let suffix = if active_lbl.is_empty() {
                String::new()
            } else {
                format!(" ({active_lbl})")
            };
            return Err(format!("Path of Exile window is not active{suffix}"));
        }
        if self.move_and_hover(pt, stop)? {
            return Err("Stopped by user".into());
        }
        let raw = self
            .clipboard
            .copy_with_sentinel(
                &|| self.vinput.press_ctrl_c(advanced),
                self.cfg.copy_timeout_ms,
                15,
                8,
            )
            .ok_or_else(|| {
                "Clipboard copy returned no item text — verify inventory item position & PoE focus"
                    .to_string()
            })?;
        parse_item(&raw).ok_or_else(|| "Copied clipboard text is not a valid Path of Exile item".into())
    }

    #[allow(clippy::too_many_arguments)]
    fn wait_for_currency_restock(
        &self,
        pos_idx: usize,
        step_index: usize,
        slot: ItemSlot,
        orb: &str,
        orb_pos: Point,
        initial_err: String,
        stash_nav: &mut StashNavigator,
        live: &Arc<Mutex<WorkflowLiveState>>,
        emit: &impl Fn(&WorkflowLiveState),
        stop: &AtomicBool,
        cmd_rx: &Receiver<WorkflowCommand>,
    ) -> Result<(), StepErr> {
        if !self.cfg.wait_on_insufficient_currency {
            return Err(StepErr::Fail(RunStatus::InsufficientCurrency, initial_err));
        }

        let orb_name = orb_display_name(orb);
        let tab_hint = self
            .cfg
            .profile
            .resolve_tab_for_orb(orb)
            .map(stash_tab_display_name)
            .unwrap_or_else(|| "currently open stash tab".into());
        let title = format!("Insufficient Currency: {orb_name}");
        let detail = format!(
            "Out of {orb_name} (expected in {tab_hint} at {}, {}).\n\
             Restock {orb_name} in your stash (zero mouse/keyboard activity while waiting), \
             then click '✓ Restocked — Resume' or press F7 to verify stock and continue right where you left off.",
            orb_pos.x, orb_pos.y
        );
        let checklist = vec![format!(
            "{orb_name} stocked at ({}, {}) in {tab_hint}",
            orb_pos.x, orb_pos.y
        )];

        {
            let mut g = live.lock().unwrap();
            g.active_slot = slot;
            g.steps[pos_idx].status = WorkflowStepStatus::WaitingForUser;
            g.status_msg = format!("Waiting for restock: {orb_name} — press F7 once restocked");
            g.manual_prompt = Some(ManualWaitPrompt {
                step_idx: step_index,
                title,
                kind: ManualStepKind::Restock,
                slot,
                detail,
                tip: Some(
                    "Trading or using Faustus is 100% safe while paused — poe-craft will not move your cursor until you press F7."
                        .into(),
                ),
                checklist,
                last_report: None,
                last_error: Some(initial_err),
                fallback_reason: None,
                awaiting_confirm: false,
            });
            emit(&g);
        }

        self.notifier.notify_stop(
            &format!("Out of {orb_name} — restock in stash then press F7 to resume"),
            0,
        );

        loop {
            if stop.load(Ordering::Relaxed) {
                return Err(StepErr::Fail(RunStatus::Aborted, "Stopped by user".into()));
            }
            match cmd_rx.recv_timeout(Duration::from_millis(50)) {
                Ok(WorkflowCommand::Abort) => {
                    return Err(StepErr::Fail(RunStatus::Aborted, "Stopped by user".into()));
                }
                Ok(WorkflowCommand::RestartFromStep(target_pos)) => {
                    return Err(StepErr::RestartAt(target_pos));
                }
                Ok(WorkflowCommand::SkipAndContinue) => {
                    stash_nav.reset();
                    let mut g = live.lock().unwrap();
                    g.manual_prompt = None;
                    g.steps[pos_idx].status = WorkflowStepStatus::Running;
                    emit(&g);
                    return Ok(());
                }
                Ok(WorkflowCommand::VerifyAndContinue) => {
                    let _ = self.hypr.focus_window_matching(&self.cfg.window_regex);
                    let _ = sleep_interruptible(Duration::from_millis(60), stop);
                    stash_nav.reset();
                    match stash_nav.ensure_tab_for_orb(
                        orb,
                        &self.cfg.profile.stash_tabs,
                        &self.cfg.profile.orb_tabs,
                        self.hypr,
                        self.vinput,
                        stop,
                    ) {
                        Ok(true) => {
                            return Err(StepErr::Fail(
                                RunStatus::Aborted,
                                "Stopped by user".into(),
                            ));
                        }
                        Err(e) => {
                            let mut g = live.lock().unwrap();
                            if let Some(ref mut p) = g.manual_prompt {
                                p.last_error = Some(e);
                            }
                            emit(&g);
                            continue;
                        }
                        Ok(false) => {}
                    }
                    match stash_nav.verify_orb_with_kind(
                        orb,
                        orb_pos,
                        &self.cfg.profile.stash_tabs,
                        self.hypr,
                        self.vinput,
                        self.clipboard,
                        self.cfg.copy_timeout_ms,
                        stop,
                    ) {
                        Ok(true) => {
                            return Err(StepErr::Fail(
                                RunStatus::Aborted,
                                "Stopped by user".into(),
                            ));
                        }
                        Ok(false) => {
                            let mut g = live.lock().unwrap();
                            g.manual_prompt = None;
                            g.steps[pos_idx].status = WorkflowStepStatus::Running;
                            g.status_msg = format!("Restocked {orb_name} — resuming...");
                            emit(&g);
                            return Ok(());
                        }
                        Err(OrbVerifyError::Insufficient { message, .. }) => {
                            let mut g = live.lock().unwrap();
                            g.status_msg = format!("Still out of {orb_name} — restock and press F7");
                            if let Some(ref mut p) = g.manual_prompt {
                                p.last_error = Some(message);
                            }
                            emit(&g);
                        }
                        Err(OrbVerifyError::Transport(e)) => {
                            return Err(StepErr::Fail(RunStatus::Error, e));
                        }
                    }
                }
                Ok(WorkflowCommand::Confirm) => {
                    // Restock prompt: treat confirm as verify attempt by looping; user can press F7/Verify.
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(StepErr::Fail(
                        RunStatus::Aborted,
                        "Workflow controller disconnected".into(),
                    ));
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_single_orb(
        &self,
        pos_idx: usize,
        step_index: usize,
        slot: ItemSlot,
        orb: &str,
        item_pos: Point,
        prev_raw: &str,
        stash_nav: &mut StashNavigator,
        spent: &mut BTreeMap<String, usize>,
        live: &Arc<Mutex<WorkflowLiveState>>,
        emit: &impl Fn(&WorkflowLiveState),
        stop: &AtomicBool,
        cmd_rx: &Receiver<WorkflowCommand>,
    ) -> Result<ParsedItem, StepErr> {
        let orb_pos = self.cfg.profile.get_slot(orb).ok_or_else(|| {
            StepErr::Fail(
                RunStatus::Error,
                format!(
                    "Missing calibrated coordinate for {} — calibrate it first",
                    orb_display_name(orb)
                ),
            )
        })?;
        if stash_nav
            .ensure_tab_for_orb(
                orb,
                &self.cfg.profile.stash_tabs,
                &self.cfg.profile.orb_tabs,
                self.hypr,
                self.vinput,
                stop,
            )
            .map_err(|e| StepErr::Fail(RunStatus::Error, e))?
        {
            return Err(StepErr::Fail(RunStatus::Aborted, "Stopped by user".into()));
        }
        if self.cfg.verify_orb_before_pickup {
            match stash_nav.verify_orb_with_kind(
                orb,
                orb_pos,
                &self.cfg.profile.stash_tabs,
                self.hypr,
                self.vinput,
                self.clipboard,
                self.cfg.copy_timeout_ms,
                stop,
            ) {
                Ok(true) => return Err(StepErr::Fail(RunStatus::Aborted, "Stopped by user".into())),
                Ok(false) => {}
                Err(OrbVerifyError::Insufficient { message, .. }) => {
                    self.wait_for_currency_restock(
                        pos_idx,
                        step_index,
                        slot,
                        orb,
                        orb_pos,
                        message,
                        stash_nav,
                        live,
                        emit,
                        stop,
                        cmd_rx,
                    )?;
                }
                Err(OrbVerifyError::Transport(e)) => return Err(StepErr::Fail(RunStatus::Error, e)),
            }
        }
        if self
            .move_and_hover(orb_pos, stop)
            .map_err(|e| StepErr::Fail(RunStatus::Error, e))?
        {
            return Err(StepErr::Fail(RunStatus::Aborted, "Stopped by user".into()));
        }
        self.vinput.right_click();
        if sleep_interruptible(Duration::from_millis(25), stop) {
            return Err(StepErr::Fail(RunStatus::Aborted, "Stopped by user".into()));
        }
        if self
            .move_and_hover(item_pos, stop)
            .map_err(|e| StepErr::Fail(RunStatus::Error, e))?
        {
            return Err(StepErr::Fail(RunStatus::Aborted, "Stopped by user".into()));
        }
        self.vinput.left_click();
        *spent.entry(orb.to_string()).or_insert(0) += 1;

        if sleep_interruptible(Duration::from_millis(self.cfg.post_click_delay_ms.max(140)), stop) {
            return Err(StepErr::Fail(RunStatus::Aborted, "Stopped by user".into()));
        }

        let mut last_item = None;
        for attempt in 0..=self.cfg.stale_retries {
            if stop.load(Ordering::Relaxed) {
                return Err(StepErr::Fail(RunStatus::Aborted, "Stopped by user".into()));
            }
            if let Ok(item) = self.copy_at(item_pos, true, stop) {
                if item.raw_text != prev_raw {
                    return Ok(item);
                }
                last_item = Some(item);
            }
            if attempt < self.cfg.stale_retries
                && sleep_interruptible(Duration::from_millis(self.cfg.stale_retry_delay_ms), stop)
            {
                return Err(StepErr::Fail(RunStatus::Aborted, "Stopped by user".into()));
            }
        }
        Err(StepErr::Fail(
            RunStatus::Error,
            format!(
                "Item did not change after applying {} (out of currency, wrong coords, or item ineligible){}",
                orb_display_name(orb),
                last_item
                    .map(|i| format!(" [{}]", i.affix_summary()))
                    .unwrap_or_default()
            ),
        ))
    }

    pub fn run(
        &self,
        stop: &AtomicBool,
        cmd_rx: &Receiver<WorkflowCommand>,
    ) -> WorkflowRunResult {
        let start_t = Instant::now();
        let elapsed = || start_t.elapsed().as_secs_f64();

        let live = Arc::new(Mutex::new(WorkflowLiveState::new(
            self.cfg.guide_id.clone(),
            self.cfg.guide_title.clone(),
            &self.cfg.steps,
            &self.cfg.completed_indices,
            self.cfg.shift_click,
        )));
        let emit = |state: &WorkflowLiveState| {
            if let Some(ref cb) = self.on_update {
                cb(state);
            }
        };

        let mut newly_completed: Vec<usize> = Vec::new();
        let mut total_spent: BTreeMap<String, usize> = BTreeMap::new();
        let mut stash_nav = StashNavigator::new(
            self.cfg.tab_switch_delay_ms,
            self.cfg.hover_settle_ms,
            self.cfg.micro_nudge,
        );

        let mut completed_set = self.cfg.completed_indices.clone();
        let steps = self.cfg.steps.clone();
        let mut pos_idx = 0usize;
        while pos_idx < steps.len() {
            let step = &steps[pos_idx];
            if completed_set.contains(&step.index) {
                pos_idx += 1;
                continue;
            }
            if stop.load(Ordering::Relaxed) {
                let mut g = live.lock().unwrap();
                g.elapsed_s = elapsed();
                g.status_msg = "Stopped by user".into();
                g.finished_status = Some(RunStatus::Aborted);
                emit(&g);
                return WorkflowRunResult {
                    status: RunStatus::Aborted,
                    completed_steps: newly_completed,
                    spent: total_spent,
                    elapsed_s: elapsed(),
                    message: "Stopped by user".into(),
                };
            }

            {
                let mut g = live.lock().unwrap();
                g.current_step_idx = Some(pos_idx);
                g.steps[pos_idx].status = WorkflowStepStatus::Running;
                g.manual_prompt = None;
                g.elapsed_s = elapsed();
                g.spent = total_spent.clone();
                g.active_tab_label = stash_nav.active_tab().map(stash_tab_display_name);
                g.status_msg = format!("Step {}: {}", step.index + 1, step.title);
                emit(&g);
            }

            let step_outcome: Result<String, StepErr> = match &step.kind {
                WorkflowStepKind::EnsureInfluence { slot, influence } => {
                    self.run_ensure_influence(
                        pos_idx,
                        step.index,
                        *slot,
                        influence,
                        &mut stash_nav,
                        &mut total_spent,
                        &live,
                        &emit,
                        stop,
                        cmd_rx,
                    )
                }
                WorkflowStepKind::RollBuilder {
                    slot,
                    spec,
                    max_influence_mods,
                } => match compile_roll_builder_recipe(spec, *max_influence_mods) {
                    Ok(recipe) => self.run_recipe_on_slot(
                        pos_idx,
                        step.index,
                        *slot,
                        recipe,
                        &mut stash_nav,
                        &mut total_spent,
                        &live,
                        &emit,
                        stop,
                        cmd_rx,
                    ),
                    Err(e) => Err(StepErr::Fail(
                        RunStatus::Error,
                        format!("Invalid builder spec: {e}"),
                    )),
                },
                WorkflowStepKind::RollQuick {
                    slot,
                    currency_slot,
                    regex,
                    mode,
                    include_fractured,
                } => match compile_roll_quick_recipe(
                    &step.title,
                    currency_slot,
                    regex,
                    *mode,
                    *include_fractured,
                ) {
                    Ok(recipe) => self.run_recipe_on_slot(
                        pos_idx,
                        step.index,
                        *slot,
                        recipe,
                        &mut stash_nav,
                        &mut total_spent,
                        &live,
                        &emit,
                        stop,
                        cmd_rx,
                    ),
                    Err(e) => Err(StepErr::Fail(
                        RunStatus::Error,
                        format!("Invalid quick-roll spec: {e}"),
                    )),
                },
                WorkflowStepKind::ApplyOnce { slot, orb, verify } => self.run_apply_once(
                    pos_idx,
                    step.index,
                    *slot,
                    orb,
                    verify.as_ref(),
                    &mut stash_nav,
                    &mut total_spent,
                    &live,
                    &emit,
                    stop,
                    cmd_rx,
                ),
                WorkflowStepKind::CombineItems {
                    orb,
                    donor_verify,
                    target_verify,
                    post_verify,
                } => self.run_combine_items(
                    pos_idx,
                    step.index,
                    orb,
                    donor_verify.as_ref(),
                    target_verify.as_ref(),
                    post_verify.as_ref(),
                    &mut stash_nav,
                    &mut total_spent,
                    &live,
                    &emit,
                    stop,
                    cmd_rx,
                ),
                WorkflowStepKind::BenchCraft { slot, verify, .. } => {
                    stash_nav.reset();
                    self.run_manual_wait(
                        pos_idx,
                        step,
                        *slot,
                        ManualStepKind::Benchcraft,
                        verify.as_ref(),
                        Some("Bench automation removed — complete the bench craft manually".into()),
                        &live,
                        &emit,
                        stop,
                        cmd_rx,
                    )
                }
                WorkflowStepKind::HarvestOpen { slot, verify } => {
                    stash_nav.reset();
                    self.run_harvest_open(
                        pos_idx,
                        step,
                        *slot,
                        verify.as_ref(),
                        &live,
                        &emit,
                        stop,
                        cmd_rx,
                    )
                }
                WorkflowStepKind::ManualWait { slot, kind, verify } => {
                    stash_nav.reset();
                    self.run_manual_wait(
                        pos_idx,
                        step,
                        *slot,
                        *kind,
                        verify.as_ref(),
                        None,
                        &live,
                        &emit,
                        stop,
                        cmd_rx,
                    )
                }
            };

            match step_outcome {
                Ok(done_msg) => {
                    completed_set.insert(step.index);
                    if !newly_completed.contains(&step.index) {
                        newly_completed.push(step.index);
                    }
                    if let Some(ref cb) = self.on_step_done {
                        cb(step.index);
                    }
                    let mut g = live.lock().unwrap();
                    g.steps[pos_idx].status = WorkflowStepStatus::Done;
                    g.manual_prompt = None;
                    g.elapsed_s = elapsed();
                    g.spent = total_spent.clone();
                    g.status_msg = done_msg;
                    emit(&g);
                    pos_idx += 1;
                }
                Err(StepErr::RestartAt(target_pos)) => {
                    let target = target_pos.min(steps.len().saturating_sub(1));
                    let reset_indices: Vec<usize> =
                        steps[target..].iter().map(|s| s.index).collect();
                    for idx in &reset_indices {
                        completed_set.remove(idx);
                    }
                    newly_completed.retain(|idx| !reset_indices.contains(idx));
                    if let Some(ref cb) = self.on_steps_reset {
                        cb(&reset_indices);
                    }
                    stash_nav.reset();
                    {
                        let mut g = live.lock().unwrap();
                        for s in &mut g.steps[target..] {
                            s.status = WorkflowStepStatus::Pending;
                        }
                        g.manual_prompt = None;
                        g.finished_status = None;
                        g.elapsed_s = elapsed();
                        g.spent = total_spent.clone();
                        g.status_msg = format!(
                            "Restarting from Step {}: {}...",
                            steps[target].index + 1,
                            steps[target].title
                        );
                        emit(&g);
                    }
                    pos_idx = target;
                }
                Err(StepErr::Fail(status, msg)) => {
                    let mut g = live.lock().unwrap();
                    g.steps[pos_idx].status = if status == RunStatus::Aborted {
                        WorkflowStepStatus::Pending
                    } else {
                        WorkflowStepStatus::Error
                    };
                    g.manual_prompt = None;
                    g.elapsed_s = elapsed();
                    g.spent = total_spent.clone();
                    g.status_msg = msg.clone();
                    g.finished_status = Some(status);
                    emit(&g);
                    if status != RunStatus::Aborted {
                        self.notifier.notify_stop(&msg, g.rolls);
                    }
                    return WorkflowRunResult {
                        status,
                        completed_steps: newly_completed,
                        spent: total_spent,
                        elapsed_s: elapsed(),
                        message: msg,
                    };
                }
            }
        }

        let done_msg = format!("Automated craft complete: {}!", self.cfg.guide_title);
        {
            let mut g = live.lock().unwrap();
            g.current_step_idx = None;
            g.elapsed_s = elapsed();
            g.spent = total_spent.clone();
            g.status_msg = done_msg.clone();
            g.finished_status = Some(RunStatus::Hit);
            emit(&g);
        }
        self.notifier
            .notify_hit(newly_completed.len(), elapsed(), std::slice::from_ref(&done_msg));
        WorkflowRunResult {
            status: RunStatus::Hit,
            completed_steps: newly_completed,
            spent: total_spent,
            elapsed_s: elapsed(),
            message: done_msg,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn run_ensure_influence(
        &self,
        pos_idx: usize,
        step_index: usize,
        slot: ItemSlot,
        influence: &str,
        stash_nav: &mut StashNavigator,
        spent: &mut BTreeMap<String, usize>,
        live: &Arc<Mutex<WorkflowLiveState>>,
        emit: &impl Fn(&WorkflowLiveState),
        stop: &AtomicBool,
        cmd_rx: &Receiver<WorkflowCommand>,
    ) -> Result<String, StepErr> {
        let item_pos = self.slot_pos(slot).map_err(|e| (RunStatus::Error, e))?;
        let inf = influence.trim().to_ascii_lowercase();
        let exalt_slot = format!("{inf}_exalt");

        {
            let mut g = live.lock().unwrap();
            g.active_slot = slot;
            g.status_msg = format!(
                "[{}] Checking {} influence...",
                slot.tag(),
                capitalize_word(&inf)
            );
            emit(&g);
        }

        let mut item = self
            .copy_at(item_pos, true, stop)
            .map_err(|e| map_copy_err(e, stop))?;
        {
            let mut g = live.lock().unwrap();
            g.item_name = item.name();
            g.mod_lines = item_preview_lines(&item);
            emit(&g);
        }

        match item.can_apply_conqueror_exalt(&inf) {
            Ok(false) => {
                return Ok(format!(
                    "[{}] Already has {} influence — skipped exalt",
                    slot.tag(),
                    capitalize_word(&inf)
                ));
            }
            Err(reason) => {
                return Err(StepErr::Fail(
                    RunStatus::Error,
                    format!("[{}] {reason}", slot.tag()),
                ));
            }
            Ok(true) => {}
        }

        // Pre-check against the upcoming RollBuilder step on the same slot BEFORE slamming a
        // Conqueror's Exalted Orb (catches wrong item class or too-low iLvl before spending Divines!).
        if let Some(spec) = self.cfg.steps[pos_idx + 1..].iter().find_map(|s| match &s.kind {
            WorkflowStepKind::RollBuilder { slot: s_slot, spec, .. } if *s_slot == slot => {
                Some(spec)
            }
            _ => None,
        }) && let Err(reason) = validate_builder_spec_preconditions(
            &item,
            spec,
            self.cfg.mod_db.as_deref(),
            &[inf.as_str()],
        ) {
            return Err(StepErr::Fail(
                RunStatus::Error,
                format!(
                    "[{}] Pre-check failed before {}: {reason}",
                    slot.tag(),
                    orb_display_name(&exalt_slot)
                ),
            ));
        }

        if let Some(prot) = item.expensive_mod_protection() {
            return Err(StepErr::Fail(
                RunStatus::Error,
                format!("[{}] {prot}", slot.tag()),
            ));
        }

        // Prepare item to be Rare with at least 1 open affix (required by Conqueror's Exalted Orbs).
        if item.rarity.as_deref() == Some("Normal") {
            let prep_orb = if self.cfg.profile.get_slot("alch").is_some() {
                "alch"
            } else {
                "transmute"
            };
            {
                let mut g = live.lock().unwrap();
                g.status_msg = format!(
                    "[{}] Normal base — applying {} before {} Exalt...",
                    slot.tag(),
                    orb_display_name(prep_orb),
                    capitalize_word(&inf)
                );
                emit(&g);
            }
            let prev = item.raw_text.clone();
            item = self.apply_single_orb(
                pos_idx,
                step_index,
                slot,
                prep_orb,
                item_pos,
                &prev,
                stash_nav,
                spent,
                live,
                emit,
                stop,
                cmd_rx,
            )?;
        }

        if item.rarity.as_deref() == Some("Magic") {
            {
                let mut g = live.lock().unwrap();
                g.status_msg = format!(
                    "[{}] Magic base — applying Regal Orb before {} Exalt...",
                    slot.tag(),
                    capitalize_word(&inf)
                );
                emit(&g);
            }
            let prev = item.raw_text.clone();
            item = self.apply_single_orb(
                pos_idx,
                step_index,
                slot,
                "regal",
                item_pos,
                &prev,
                stash_nav,
                spent,
                live,
                emit,
                stop,
                cmd_rx,
            )?;
        }

        if item.rarity.as_deref() == Some("Rare") && item.open_affixes() == 0 {
            {
                let mut g = live.lock().unwrap();
                g.status_msg = format!(
                    "[{}] 6-mod Rare has no open affix — Scour + Alch before {} Exalt...",
                    slot.tag(),
                    capitalize_word(&inf)
                );
                emit(&g);
            }
            let prev = item.raw_text.clone();
            item = self.apply_single_orb(
                pos_idx,
                step_index,
                slot,
                "scour",
                item_pos,
                &prev,
                stash_nav,
                spent,
                live,
                emit,
                stop,
                cmd_rx,
            )?;
            let prev2 = item.raw_text.clone();
            item = self.apply_single_orb(
                pos_idx,
                step_index,
                slot,
                "alch",
                item_pos,
                &prev2,
                stash_nav,
                spent,
                live,
                emit,
                stop,
                cmd_rx,
            )?;
        }

        if item.rarity.as_deref() != Some("Rare") || item.open_affixes() == 0 {
            return Err(StepErr::Fail(
                RunStatus::Error,
                format!(
                    "[{}] Item must be Rare with ≥1 open affix for {} Exalt (got {})",
                    slot.tag(),
                    capitalize_word(&inf),
                    item.affix_summary()
                ),
            ));
        }

        {
            let mut g = live.lock().unwrap();
            g.active_tab_label = self
                .cfg
                .profile
                .resolve_tab_for_orb(&exalt_slot)
                .map(stash_tab_display_name);
            g.status_msg = format!(
                "[{}] Applying {}...",
                slot.tag(),
                orb_display_name(&exalt_slot)
            );
            emit(&g);
        }

        let prev = item.raw_text.clone();
        let after = self.apply_single_orb(
            pos_idx,
            step_index,
            slot,
            &exalt_slot,
            item_pos,
            &prev,
            stash_nav,
            spent,
            live,
            emit,
            stop,
            cmd_rx,
        )?;

        {
            let mut g = live.lock().unwrap();
            g.item_name = after.name();
            g.mod_lines = item_preview_lines(&after);
            g.spent = spent.clone();
            emit(&g);
        }

        if !after.has_influence(&inf) {
            return Err(StepErr::Fail(
                RunStatus::Error,
                format!(
                    "[{}] Applied {} but item does not show {} influence",
                    slot.tag(),
                    orb_display_name(&exalt_slot),
                    capitalize_word(&inf)
                ),
            ));
        }

        Ok(format!(
            "[{}] Verified {} influence applied!",
            slot.tag(),
            capitalize_word(&inf)
        ))
    }

    /// Execute `RecipeEngine` uniformly against either `ItemSlot::Donor` or `ItemSlot::Target`!
    #[allow(clippy::too_many_arguments)]
    fn run_recipe_on_slot(
        &self,
        pos_idx: usize,
        step_index: usize,
        slot: ItemSlot,
        recipe: Recipe,
        stash_nav: &mut StashNavigator,
        total_spent: &mut BTreeMap<String, usize>,
        live: &Arc<Mutex<WorkflowLiveState>>,
        emit: &impl Fn(&WorkflowLiveState),
        stop: &AtomicBool,
        cmd_rx: &Receiver<WorkflowCommand>,
    ) -> Result<String, StepErr> {
        let item_pos = self.slot_pos(slot).map_err(|e| (RunStatus::Error, e))?;
        let mut cumulative_steps = 0usize;

        loop {
            let remaining_steps = self.cfg.max_rolls_per_step.saturating_sub(cumulative_steps);
            if remaining_steps == 0 {
                return Err(StepErr::Fail(
                    RunStatus::MaxRolls,
                    format!(
                        "[{}] Reached max rolls ({})",
                        slot.tag(),
                        self.cfg.max_rolls_per_step
                    ),
                ));
            }
            let mut r_cfg = RecipeEngineConfig::new(
                recipe.clone(),
                self.cfg.profile.currencies.clone(),
                item_pos,
                recipe.default_target.clone(),
            );
            r_cfg.max_steps = remaining_steps;
            r_cfg.post_click_delay_ms = self.cfg.post_click_delay_ms;
            r_cfg.jitter_ms = self.cfg.jitter_ms;
            r_cfg.hover_settle_ms = self.cfg.hover_settle_ms;
            r_cfg.copy_timeout_ms = self.cfg.copy_timeout_ms;
            r_cfg.stale_retries = self.cfg.stale_retries;
            r_cfg.stale_retry_delay_ms = self.cfg.stale_retry_delay_ms;
            r_cfg.max_stale_cycles = self.cfg.max_stale_cycles;
            r_cfg.check_window = self.cfg.check_window;
            r_cfg.window_regex = self.cfg.window_regex.clone();
            r_cfg.overlay_window_regex = self.cfg.overlay_window_regex.clone();
            r_cfg.cursor_abort_radius = self.cfg.cursor_abort_radius;
            r_cfg.micro_nudge = self.cfg.micro_nudge;
            r_cfg.shift_click = self.cfg.shift_click;
            r_cfg.stash_tabs = self.cfg.profile.stash_tabs.clone();
            r_cfg.orb_tabs = self.cfg.profile.orb_tabs.clone();
            r_cfg.tab_switch_delay_ms = self.cfg.tab_switch_delay_ms;
            r_cfg.mod_db = self.cfg.mod_db.clone();
            r_cfg.verify_orb_before_pickup = self.cfg.verify_orb_before_pickup;

            // RecipeEngine manages its own StashNavigator during the roll loop; reset ours afterwards
            // so the next workflow step knows to re-verify tab if needed.
            stash_nav.reset();

            {
                let mut g = live.lock().unwrap();
                g.active_slot = slot;
                g.rolls = cumulative_steps;
                g.rate = 0.0;
                g.status_msg = format!("[{}] Rolling {}...", slot.tag(), recipe.name);
                emit(&g);
            }

            let live_cb = Arc::clone(live);
            let base_spent = total_spent.clone();
            let base_steps = cumulative_steps;
            let profile_ref = &self.cfg.profile;
            let engine =
                RecipeEngine::new(r_cfg, self.hypr, self.vinput, self.clipboard, self.notifier)
                    .with_on_step(move |step_n, elap, step_spent, item, dec| {
                        let mut merged = base_spent.clone();
                        for (k, v) in step_spent {
                            *merged.entry(k.clone()).or_insert(0) += *v;
                        }
                        let mut g = live_cb.lock().unwrap();
                        g.active_slot = slot;
                        g.rolls = base_steps + step_n;
                        g.rate = if elap > 0.05 {
                            step_n as f64 / elap
                        } else {
                            0.0
                        };
                        g.spent = merged;
                        g.item_name = item.name();
                        g.mod_lines = item_preview_lines(item);
                        if let Some(ref orb) = dec.orb {
                            g.active_tab_label = profile_ref
                                .resolve_tab_for_orb(orb)
                                .map(stash_tab_display_name);
                        }
                        g.status_msg = format!("[{}] {}", slot.tag(), dec.message);
                        emit(&g);
                    });

            let res = engine.run(stop);
            cumulative_steps += res.steps;
            for (k, v) in &res.spent {
                *total_spent.entry(k.clone()).or_insert(0) += *v;
            }
            match res.status {
                RunStatus::Hit | RunStatus::PreHit => {
                    return Ok(format!(
                        "[{}] HIT: {} ({} rolls)",
                        slot.tag(),
                        res.message,
                        cumulative_steps
                    ));
                }
                RunStatus::InsufficientCurrency => {
                    let miss_orb = res
                        .missing_orb
                        .as_deref()
                        .or_else(|| recipe.orbs.first().map(String::as_str))
                        .unwrap_or("alt");
                    let Some(orb_pos) = self.cfg.profile.get_slot(miss_orb) else {
                        return Err(StepErr::Fail(
                            RunStatus::InsufficientCurrency,
                            format!("[{}] {}", slot.tag(), res.message),
                        ));
                    };
                    self.wait_for_currency_restock(
                        pos_idx,
                        step_index,
                        slot,
                        miss_orb,
                        orb_pos,
                        res.message,
                        stash_nav,
                        live,
                        emit,
                        stop,
                        cmd_rx,
                    )?;
                    // Restocked and verified — loop to continue rolling seamlessly!
                    continue;
                }
                other => return Err(StepErr::Fail(other, format!("[{}] {}", slot.tag(), res.message))),
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn run_apply_once(
        &self,
        pos_idx: usize,
        step_index: usize,
        slot: ItemSlot,
        orb: &str,
        verify: Option<&ItemCheckSpec>,
        stash_nav: &mut StashNavigator,
        spent: &mut BTreeMap<String, usize>,
        live: &Arc<Mutex<WorkflowLiveState>>,
        emit: &impl Fn(&WorkflowLiveState),
        stop: &AtomicBool,
        cmd_rx: &Receiver<WorkflowCommand>,
    ) -> Result<String, StepErr> {
        let item_pos = self.slot_pos(slot).map_err(|e| (RunStatus::Error, e))?;
        let before = self
            .copy_at(item_pos, true, stop)
            .map_err(|e| map_copy_err(e, stop))?;
        {
            let mut g = live.lock().unwrap();
            g.active_slot = slot;
            g.active_tab_label = self
                .cfg
                .profile
                .resolve_tab_for_orb(orb)
                .map(stash_tab_display_name);
            g.status_msg = format!("[{}] Applying {}...", slot.tag(), orb_display_name(orb));
            emit(&g);
        }
        let after = self.apply_single_orb(
            pos_idx,
            step_index,
            slot,
            orb,
            item_pos,
            &before.raw_text,
            stash_nav,
            spent,
            live,
            emit,
            stop,
            cmd_rx,
        )?;
        {
            let mut g = live.lock().unwrap();
            g.item_name = after.name();
            g.mod_lines = item_preview_lines(&after);
            g.spent = spent.clone();
            emit(&g);
        }
        if let Some(spec) = verify {
            let rep = spec.evaluate(&after, self.cfg.mod_db.as_deref());
            if !rep.passed {
                return Err(StepErr::Fail(
                    RunStatus::Error,
                    format!(
                        "[{}] Verification failed after {}: {}",
                        slot.tag(),
                        orb_display_name(orb),
                        rep.failed_items.join("; ")
                    ),
                ));
            }
        }
        Ok(format!(
            "[{}] Applied {} successfully",
            slot.tag(),
            orb_display_name(orb)
        ))
    }

    #[allow(clippy::too_many_arguments)]
    fn run_combine_items(
        &self,
        pos_idx: usize,
        step_index: usize,
        orb: &str,
        donor_verify: Option<&ItemCheckSpec>,
        target_verify: Option<&ItemCheckSpec>,
        post_verify: Option<&ItemCheckSpec>,
        stash_nav: &mut StashNavigator,
        spent: &mut BTreeMap<String, usize>,
        live: &Arc<Mutex<WorkflowLiveState>>,
        emit: &impl Fn(&WorkflowLiveState),
        stop: &AtomicBool,
        cmd_rx: &Receiver<WorkflowCommand>,
    ) -> Result<String, StepErr> {
        let donor_pos = self
            .slot_pos(ItemSlot::Donor)
            .map_err(|e| (RunStatus::Error, e))?;
        let target_pos = self
            .slot_pos(ItemSlot::Target)
            .map_err(|e| (RunStatus::Error, e))?;

        if (donor_pos.x - target_pos.x).abs() < 12 && (donor_pos.y - target_pos.y).abs() < 12 {
            return Err(StepErr::Fail(
                RunStatus::Error,
                "Donor and Target inventory coordinates are identical — point to two distinct items first".into(),
            ));
        }

        let orb_pos = self.cfg.profile.get_slot(orb).ok_or_else(|| {
            StepErr::Fail(
                RunStatus::Error,
                format!("Missing calibrated coordinate for {}", orb_display_name(orb)),
            )
        })?;

        // 1. Pre-verify Donor item in inventory
        {
            let mut g = live.lock().unwrap();
            g.active_slot = ItemSlot::Donor;
            g.status_msg = "[DONOR] Verifying donor item before merge...".into();
            emit(&g);
        }
        let donor_item = self
            .copy_at(donor_pos, true, stop)
            .map_err(|e| map_copy_err(e, stop))?;
        if let Some(spec) = donor_verify {
            let rep = spec.evaluate(&donor_item, self.cfg.mod_db.as_deref());
            if !rep.passed {
                return Err(StepErr::Fail(
                    RunStatus::Error,
                    format!(
                        "[DONOR] Pre-merge safety check failed: {}",
                        rep.failed_items.join("; ")
                    ),
                ));
            }
        }

        // 2. Pre-verify Target item in inventory
        {
            let mut g = live.lock().unwrap();
            g.active_slot = ItemSlot::Target;
            g.status_msg = "[TARGET] Verifying target item before merge...".into();
            emit(&g);
        }
        let target_item = self
            .copy_at(target_pos, true, stop)
            .map_err(|e| map_copy_err(e, stop))?;
        if let Some(spec) = target_verify {
            let rep = spec.evaluate(&target_item, self.cfg.mod_db.as_deref());
            if !rep.passed {
                return Err(StepErr::Fail(
                    RunStatus::Error,
                    format!(
                        "[TARGET] Pre-merge safety check failed: {}",
                        rep.failed_items.join("; ")
                    ),
                ));
            }
        }

        // 3. Switch stash tab if calibrated for Awakener's Orb, then:
        //    Right-click Awakener's Orb -> Left-click Donor (destroyed) -> Left-click Target (kept)
        {
            let mut g = live.lock().unwrap();
            g.active_slot = ItemSlot::Target;
            g.active_tab_label = self
                .cfg
                .profile
                .resolve_tab_for_orb(orb)
                .map(stash_tab_display_name);
            g.status_msg = format!(
                "Combining Donor → Target with {}...",
                orb_display_name(orb)
            );
            emit(&g);
        }

        if stash_nav
            .ensure_tab_for_orb(
                orb,
                &self.cfg.profile.stash_tabs,
                &self.cfg.profile.orb_tabs,
                self.hypr,
                self.vinput,
                stop,
            )
            .map_err(|e| (RunStatus::Error, e))?
        {
            return Err(StepErr::Fail(RunStatus::Aborted, "Stopped by user".into()));
        }

        if self.cfg.verify_orb_before_pickup {
            match stash_nav.verify_orb_with_kind(
                orb,
                orb_pos,
                &self.cfg.profile.stash_tabs,
                self.hypr,
                self.vinput,
                self.clipboard,
                self.cfg.copy_timeout_ms,
                stop,
            ) {
                Ok(true) => return Err(StepErr::Fail(RunStatus::Aborted, "Stopped by user".into())),
                Ok(false) => {}
                Err(OrbVerifyError::Insufficient { message, .. }) => {
                    self.wait_for_currency_restock(
                        pos_idx,
                        step_index,
                        ItemSlot::Target,
                        orb,
                        orb_pos,
                        message,
                        stash_nav,
                        live,
                        emit,
                        stop,
                        cmd_rx,
                    )?;
                }
                Err(OrbVerifyError::Transport(e)) => return Err(StepErr::Fail(RunStatus::Error, e)),
            }
        }

        if self
            .move_and_hover(orb_pos, stop)
            .map_err(|e| (RunStatus::Error, e))?
        {
            return Err(StepErr::Fail(RunStatus::Aborted, "Stopped by user".into()));
        }
        self.vinput.right_click();
        if sleep_interruptible(Duration::from_millis(45), stop) {
            return Err(StepErr::Fail(RunStatus::Aborted, "Stopped by user".into()));
        }

        if self
            .move_and_hover(donor_pos, stop)
            .map_err(|e| (RunStatus::Error, e))?
        {
            return Err(StepErr::Fail(RunStatus::Aborted, "Stopped by user".into()));
        }
        self.vinput.left_click();
        if sleep_interruptible(Duration::from_millis(120), stop) {
            return Err(StepErr::Fail(RunStatus::Aborted, "Stopped by user".into()));
        }

        if self
            .move_and_hover(target_pos, stop)
            .map_err(|e| (RunStatus::Error, e))?
        {
            return Err(StepErr::Fail(RunStatus::Aborted, "Stopped by user".into()));
        }
        self.vinput.left_click();
        *spent.entry(orb.to_string()).or_insert(0) += 1;

        if sleep_interruptible(Duration::from_millis(self.cfg.post_click_delay_ms.max(250)), stop) {
            return Err(StepErr::Fail(RunStatus::Aborted, "Stopped by user".into()));
        }

        // 4. Copy & post-verify merged Target item
        let mut merged: Option<ParsedItem> = None;
        for attempt in 0..=self.cfg.stale_retries {
            if stop.load(Ordering::Relaxed) {
                return Err(StepErr::Fail(RunStatus::Aborted, "Stopped by user".into()));
            }
            if let Ok(item) = self.copy_at(target_pos, true, stop)
                && item.raw_text != target_item.raw_text
            {
                merged = Some(item);
                break;
            }
            if attempt < self.cfg.stale_retries
                && sleep_interruptible(Duration::from_millis(self.cfg.stale_retry_delay_ms), stop)
            {
                return Err(StepErr::Fail(RunStatus::Aborted, "Stopped by user".into()));
            }
        }

        let Some(merged_item) = merged else {
            return Err(StepErr::Fail(
                RunStatus::Error,
                format!(
                    "Target item did not change after {} (verify orb & inventory item coordinates)",
                    orb_display_name(orb)
                ),
            ));
        };

        {
            let mut g = live.lock().unwrap();
            g.item_name = merged_item.name();
            g.mod_lines = item_preview_lines(&merged_item);
            g.spent = spent.clone();
            emit(&g);
        }

        if let Some(spec) = post_verify {
            let rep = spec.evaluate(&merged_item, self.cfg.mod_db.as_deref());
            if !rep.passed {
                return Err(StepErr::Fail(
                    RunStatus::Error,
                    format!(
                        "Post-merge check failed: {}",
                        rep.failed_items.join("; ")
                    ),
                ));
            }
        }

        Ok(format!(
            "Merged Donor → Target ({})!",
            merged_item.affix_summary()
        ))
    }


    #[allow(clippy::too_many_arguments)]
    fn run_harvest_open(
        &self,
        pos_idx: usize,
        step: &WorkflowStepInput,
        slot: ItemSlot,
        verify: Option<&ItemCheckSpec>,
        live: &Arc<Mutex<WorkflowLiveState>>,
        emit: &impl Fn(&WorkflowLiveState),
        stop: &AtomicBool,
        cmd_rx: &Receiver<WorkflowCommand>,
    ) -> Result<String, StepErr> {
        let _ = &self.cfg.profile.harvest_station; // legacy, intentionally not clicked
        self.run_manual_wait(
            pos_idx,
            step,
            slot,
            ManualStepKind::Harvest,
            verify,
            Some("Automatic station opening is disabled — open the Horticrafting Station manually".to_string()),
            live,
            emit,
            stop,
            cmd_rx,
        )
    }
    #[allow(clippy::too_many_arguments)]
    fn run_manual_wait(
        &self,
        pos_idx: usize,
        step: &WorkflowStepInput,
        slot: ItemSlot,
        kind: ManualStepKind,
        verify: Option<&ItemCheckSpec>,
        fallback_reason: Option<String>,
        live: &Arc<Mutex<WorkflowLiveState>>,
        emit: &impl Fn(&WorkflowLiveState),
        stop: &AtomicBool,
        cmd_rx: &Receiver<WorkflowCommand>,
    ) -> Result<String, StepErr> {
        let checklist = verify.map(ItemCheckSpec::checklist_labels).unwrap_or_default();
        let wait_msg = match fallback_reason.as_deref() {
            Some(reason) => format!(
                "Manual step ({}) — automation stopped: {reason}. Complete in PoE, then click 'Mark Completed & Verify' (or press F7)",
                kind.label()
            ),
            None => format!(
                "Manual step ({}) — complete in PoE then click 'Mark Completed & Verify' (or press F7)",
                kind.label()
            ),
        };

        {
            let mut g = live.lock().unwrap();
            g.active_slot = slot;
            g.steps[pos_idx].status = WorkflowStepStatus::WaitingForUser;
            g.status_msg = wait_msg.clone();
            g.manual_prompt = Some(ManualWaitPrompt {
                step_idx: step.index,
                title: step.title.clone(),
                kind,
                slot,
                detail: step.detail.clone(),
                tip: step.tip.clone(),
                checklist: checklist.clone(),
                last_report: None,
                last_error: None,
                fallback_reason: fallback_reason.clone(),
                awaiting_confirm: false,
            });
            emit(&g);
        }

        // Alert the player that manual input (Benchcraft / Harvest / Veiled / Beast) is required.
        let notify_text = match fallback_reason.as_deref() {
            Some(reason) => format!(
                "Manual step ready: {} ({}) — automation stopped: {reason}",
                step.title,
                kind.label()
            ),
            None => format!("Manual step ready: {} ({})", step.title, kind.label()),
        };
        self.notifier.notify_stop(&notify_text, 0);

        loop {
            if stop.load(Ordering::Relaxed) {
                return Err(StepErr::Fail(RunStatus::Aborted, "Stopped by user".into()));
            }
            match cmd_rx.recv_timeout(Duration::from_millis(50)) {
                Ok(WorkflowCommand::Abort) => {
                    return Err(StepErr::Fail(RunStatus::Aborted, "Stopped by user".into()));
                }
                Ok(WorkflowCommand::RestartFromStep(target_pos)) => {
                    return Err(StepErr::RestartAt(target_pos));
                }
                Ok(WorkflowCommand::SkipAndContinue) => {
                    return Ok(format!(
                        "Skipped verification for '{}'",
                        step.title
                    ));
                }
                Ok(WorkflowCommand::VerifyAndContinue) | Ok(WorkflowCommand::Confirm) => {
                    let Some(spec) = verify.filter(|v| !v.is_empty()) else {
                        return Ok(format!("Marked '{}' completed", step.title));
                    };

                    let item_pos = match self.slot_pos(slot) {
                        Ok(pt) => pt,
                        Err(e) => {
                            let mut g = live.lock().unwrap();
                            if let Some(ref mut p) = g.manual_prompt {
                                p.last_error = Some(e);
                            }
                            emit(&g);
                            continue;
                        }
                    };

                    let _ = self.hypr.focus_window_matching(&self.cfg.window_regex);
                    let _ = sleep_interruptible(Duration::from_millis(60), stop);

                    match self.copy_at(item_pos, true, stop) {
                        Ok(item) => {
                            let rep = spec.evaluate(&item, self.cfg.mod_db.as_deref());
                            if rep.passed {
                                let mut g = live.lock().unwrap();
                                g.item_name = item.name();
                                g.mod_lines = item_preview_lines(&item);
                                g.manual_prompt = None;
                                emit(&g);
                                return Ok(format!(
                                    "Verified '{}' ({})",
                                    step.title,
                                    item.affix_summary()
                                ));
                            }
                            let mut g = live.lock().unwrap();
                            g.item_name = item.name();
                            g.mod_lines = item_preview_lines(&item);
                            let err_summary = format!(
                                "Check failed: {}",
                                rep.failed_items.join(" · ")
                            );
                            g.status_msg = err_summary.clone();
                            if let Some(ref mut p) = g.manual_prompt {
                                p.last_report = Some(rep);
                                p.last_error = Some(err_summary);
                            }
                            emit(&g);
                        }
                        Err(e) => {
                            if stop.load(Ordering::Relaxed) {
                                return Err(StepErr::Fail(
                                    RunStatus::Aborted,
                                    "Stopped by user".into(),
                                ));
                            }
                            let mut g = live.lock().unwrap();
                            g.status_msg = e.clone();
                            if let Some(ref mut p) = g.manual_prompt {
                                p.last_error = Some(e);
                            }
                            emit(&g);
                        }
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(StepErr::Fail(
                        RunStatus::Aborted,
                        "Workflow controller disconnected".into(),
                    ));
                }
            }
        }
    }
}

fn map_copy_err(err: String, stop: &AtomicBool) -> (RunStatus, String) {
    if stop.load(Ordering::Relaxed) || err == "Stopped by user" {
        (RunStatus::Aborted, "Stopped by user".into())
    } else {
        (RunStatus::Error, err)
    }
}

fn item_preview_lines(item: &ParsedItem) -> Vec<String> {
    let mut lines: Vec<String> = item
        .explicit_lines
        .iter()
        .chain(item.crafted_lines.iter())
        .take(5)
        .cloned()
        .collect();
    if lines.is_empty() {
        lines.push(item.affix_summary());
    }
    lines
}

/// Wait helper for F9 capture workflows without busy-spinning.
pub fn wait_for_trigger_or_stop(trigger: &AtomicBool, stop: &AtomicBool) -> bool {
    trigger.store(false, Ordering::SeqCst);
    while !trigger.load(Ordering::Relaxed) && !stop.load(Ordering::Relaxed) {
        thread::sleep(Duration::from_millis(25));
    }
    !stop.load(Ordering::Relaxed)
}
