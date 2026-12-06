//! Path of Exile Crafting Guides data model, curated built-in guides,
//! persistent checklist progress, and user-authored custom guide storage (`guides.json`).

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::config::default_config_dir;
use crate::matcher::MatchMode;
use crate::parser::CurrencyKind;
use crate::recipe_builder::{BuilderModChoice, BuilderSpec, CraftOrb, MatchLogic, ModRole};
use crate::workflow::{
    ItemCheckSpec, ItemSlot, ManualStepKind, ModCheck, WorkflowStepInput, WorkflowStepKind,
};

pub fn default_guides_file() -> PathBuf {
    env::var("POE_ALT_GUIDES")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| default_config_dir().join("guides.json"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuideCategory {
    Endgame,
    Gear,
    Weapons,
    Jewels,
    Flasks,
    Reference,
    Custom,
}

impl GuideCategory {
    pub const FILTER_ALL: &'static [Option<GuideCategory>] = &[
        None,
        Some(GuideCategory::Endgame),
        Some(GuideCategory::Gear),
        Some(GuideCategory::Weapons),
        Some(GuideCategory::Jewels),
        Some(GuideCategory::Flasks),
        Some(GuideCategory::Reference),
        Some(GuideCategory::Custom),
    ];

    pub const EDITABLE: &'static [GuideCategory] = &[
        GuideCategory::Custom,
        GuideCategory::Endgame,
        GuideCategory::Gear,
        GuideCategory::Weapons,
        GuideCategory::Jewels,
        GuideCategory::Flasks,
        GuideCategory::Reference,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Endgame => "Endgame",
            Self::Gear => "Gear",
            Self::Weapons => "Weapons",
            Self::Jewels => "Jewels",
            Self::Flasks => "Flasks",
            Self::Reference => "Ref",
            Self::Custom => "Custom",
        }
    }

    pub fn long_label(self) -> &'static str {
        match self {
            Self::Endgame => "Endgame",
            Self::Gear => "Gear",
            Self::Weapons => "Weapons",
            Self::Jewels => "Jewels",
            Self::Flasks => "Flasks",
            Self::Reference => "Reference",
            Self::Custom => "Custom",
        }
    }
}

/// Optional one-click handoff from a guide step directly into `poe-craft`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GuideStepAction {
    /// Open the Visual Recipe Builder pre-filled with this step's base, orbs, and target mods.
    OpenBuilder {
        button_label: String,
        spec: BuilderSpec,
    },
    /// Load a single-currency target directly into the Mods or Sockets tab.
    LoadQuickRoll {
        button_label: String,
        currency: CurrencyKind,
        regex: String,
        #[serde(default)]
        mode: MatchMode,
        #[serde(default)]
        include_fractured: bool,
    },
}

impl GuideStepAction {
    pub fn button_label(&self) -> &str {
        match self {
            Self::OpenBuilder { button_label, .. } => button_label,
            Self::LoadQuickRoll { button_label, .. } => button_label,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GuideStep {
    pub title: String,
    pub detail: String,
    #[serde(default)]
    pub tip: Option<String>,
    #[serde(default)]
    pub orbs: Vec<String>,
    #[serde(default)]
    pub action: Option<GuideStepAction>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub automation: Option<WorkflowStepKind>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct RoiModSpec {
    pub label: String,
    pub regex: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CraftingGuide {
    pub id: String,
    pub title: String,
    pub category: GuideCategory,
    pub summary: String,
    #[serde(default)]
    pub base_info: String,
    #[serde(default)]
    pub estimated_cost: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub steps: Vec<GuideStep>,
    /// Explicit desired-output mods for ROI/trade search.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub roi_mods: Vec<RoiModSpec>,
    #[serde(skip)]
    pub is_builtin: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoiMod {
    pub label: String,
    pub regex: String,
}

impl CraftingGuide {
    /// Desired-output mods for ROI/trade search.
    /// Prefers explicit guide.roi_mods, then final CombineItems outcome, then builder wants.
    pub fn roi_trade_mods(&self) -> Vec<RoiMod> {
        fn push_mod(out: &mut Vec<RoiMod>, label: &str, regex: &str) {
            let label = label.trim();
            let regex = regex.trim();
            if label.is_empty() && regex.is_empty() {
                return;
            }
            let key = if !regex.is_empty() { regex.to_ascii_lowercase() } else { label.to_ascii_lowercase() };
            if out.iter().any(|m: &RoiMod| {
                let k = if !m.regex.is_empty() { m.regex.to_ascii_lowercase() } else { m.label.to_ascii_lowercase() };
                k == key
            }) {
                return;
            }
            out.push(RoiMod { label: label.to_string(), regex: regex.to_string() });
        }
        fn push_check(out: &mut Vec<RoiMod>, c: &crate::workflow::ModCheck) {
            push_mod(out, &c.label, &c.regex);
        }
        fn push_spec_mods(out: &mut Vec<RoiMod>, spec: &BuilderSpec) {
            for m in &spec.mods {
                if m.role == ModRole::Want {
                    push_mod(out, &m.label, &m.regex);
                }
            }
        }

        let mut out: Vec<RoiMod> = Vec::new();

        // 1) Explicit ROI mods (source of truth).
        for m in &self.roi_mods {
            push_mod(&mut out, &m.label, &m.regex);
        }
        if !out.is_empty() {
            return out;
        }

        // 2) Fallback: final merge outcome, then builder wants.
        let mut has_combine = false;
        for step in &self.steps {
            if let Some(WorkflowStepKind::CombineItems { donor_verify, target_verify, post_verify, .. }) = &step.automation {
                has_combine = true;
                for v in [post_verify, target_verify, donor_verify].into_iter().flatten() {
                    for c in &v.required_mods { push_check(&mut out, c); }
                }
            }
        }
        if has_combine {
            // Include elevated verify mods too (may add missing final mods).
            for step in &self.steps {
                if let Some(WorkflowStepKind::ManualWait { verify: Some(v), .. }) = &step.automation {
                    for c in &v.required_mods {
                        let l = c.label.to_ascii_lowercase();
                        if l.contains("elevated") || c.max_tier == Some(0) {
                            push_check(&mut out, c);
                        }
                    }
                }
            }
            return out;
        }

        // No combine: use builder wanted mods.
        for step in &self.steps {
            if let Some(GuideStepAction::OpenBuilder { spec, .. }) = &step.action {
                push_spec_mods(&mut out, spec);
            }
        }
        if out.is_empty() {
            for step in &self.steps {
                if let Some(WorkflowStepKind::ManualWait { verify: Some(v), .. }) = &step.automation {
                    for c in &v.required_mods { push_check(&mut out, c); }
                }
            }
        }
        out
    }

    pub fn matches_query(&self, query: &str) -> bool {
        let q = query.trim().to_ascii_lowercase();
        if q.is_empty() {
            return true;
        }
        let haystack = format!(
            "{} {} {} {} {} {} {}",
            self.title,
            self.summary,
            self.base_info,
            self.estimated_cost,
            self.category.long_label(),
            self.tags.join(" "),
            self.steps
                .iter()
                .map(|s| format!(
                    "{} {} {}",
                    s.title,
                    s.detail,
                    s.tip.as_deref().unwrap_or("")
                ))
                .collect::<Vec<_>>()
                .join(" ")
        )
        .to_ascii_lowercase();
        q.split_whitespace().all(|tok| haystack.contains(tok))
    }

    pub fn is_automatable(&self) -> bool {
        self.steps.iter().any(|s| s.automation.is_some())
    }

    pub fn needs_donor_item(&self) -> bool {
        self.steps.iter().any(|s| {
            s.automation
                .as_ref()
                .is_some_and(WorkflowStepKind::uses_donor)
        })
    }

    pub fn required_orbs(&self) -> Vec<String> {
        let mut out = Vec::new();
        for step in &self.steps {
            if let Some(ref auto) = step.automation {
                for orb in auto.required_orbs() {
                    if !out.contains(&orb) {
                        out.push(orb);
                    }
                }
            }
        }
        out
    }

    pub fn to_workflow_steps(&self) -> Vec<WorkflowStepInput> {
        self.steps
            .iter()
            .enumerate()
            .map(|(index, step)| {
                let kind = step
                    .automation
                    .clone()
                    .unwrap_or(WorkflowStepKind::ManualWait {
                        slot: ItemSlot::Target,
                        kind: ManualStepKind::Other,
                        verify: None,
                    });
                WorkflowStepInput {
                    index,
                    title: step.title.clone(),
                    detail: step.detail.clone(),
                    tip: step.tip.clone(),
                    kind,
                }
            })
            .collect()
    }
}

/// Persistent user state for guides: checked steps per guide + user-created custom guides.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GuidesStore {
    #[serde(default)]
    pub completed_steps: BTreeMap<String, BTreeSet<usize>>,
    #[serde(default)]
    pub custom_guides: Vec<CraftingGuide>,
}

impl GuidesStore {
    pub fn is_step_done(&self, guide_id: &str, step_idx: usize) -> bool {
        self.completed_steps
            .get(guide_id)
            .is_some_and(|s| s.contains(&step_idx))
    }

    pub fn completed_count(&self, guide: &CraftingGuide) -> usize {
        self.completed_steps
            .get(&guide.id)
            .map(|s| s.iter().filter(|&&i| i < guide.steps.len()).count())
            .unwrap_or(0)
    }

    pub fn toggle_step(&mut self, guide_id: &str, step_idx: usize) {
        let set = self
            .completed_steps
            .entry(guide_id.to_string())
            .or_default();
        if !set.insert(step_idx) {
            set.remove(&step_idx);
        }
        if set.is_empty() {
            self.completed_steps.remove(guide_id);
        }
    }

    pub fn reset_guide(&mut self, guide_id: &str) {
        self.completed_steps.remove(guide_id);
    }

    pub fn upsert_custom_guide(&mut self, mut guide: CraftingGuide) {
        guide.is_builtin = false;
        if guide.id.trim().is_empty() {
            guide.id = slugify_guide_id(&guide.title, &self.custom_guides);
        }
        if let Some(existing) = self.custom_guides.iter_mut().find(|g| g.id == guide.id) {
            *existing = guide;
        } else {
            self.custom_guides.push(guide);
        }
    }

    pub fn delete_custom_guide(&mut self, guide_id: &str) -> bool {
        let before = self.custom_guides.len();
        self.custom_guides.retain(|g| g.id != guide_id);
        self.completed_steps.remove(guide_id);
        self.custom_guides.len() != before
    }

    /// Returns all guides: user custom guides first (so personal notes are immediately visible),
    /// followed by curated built-in guides.
    pub fn all_guides(&self) -> Vec<CraftingGuide> {
        let mut out = Vec::new();
        for mut cg in self.custom_guides.clone() {
            cg.is_builtin = false;
            out.push(cg);
        }
        out.extend(builtin_guides());
        out
    }
}

pub fn slugify_guide_id(title: &str, existing: &[CraftingGuide]) -> String {
    let mut base = String::new();
    let mut prev_us = false;
    for ch in title.chars() {
        if ch.is_ascii_alphanumeric() {
            base.push(ch.to_ascii_lowercase());
            prev_us = false;
        } else if !prev_us && !base.is_empty() {
            base.push('_');
            prev_us = true;
        }
    }
    let base = base.trim_matches('_');
    let stem = if base.is_empty() {
        "custom_guide".to_string()
    } else {
        format!("custom_{base}")
    };
    if !existing.iter().any(|g| g.id == stem) {
        return stem;
    }
    for n in 2..999 {
        let cand = format!("{stem}_{n}");
        if !existing.iter().any(|g| g.id == cand) {
            return cand;
        }
    }
    format!("{stem}_x")
}

pub fn load_guides_store(path: &Path) -> GuidesStore {
    let Ok(text) = fs::read_to_string(path) else {
        return GuidesStore::default();
    };
    let Ok(mut store) = serde_json::from_str::<GuidesStore>(&text) else {
        return GuidesStore::default();
    };
    for g in &mut store.custom_guides {
        g.is_builtin = false;
    }
    store
}

pub fn save_guides_store(store: &GuidesStore, path: &Path) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let payload: Value = json!({
        "completed_steps": store.completed_steps,
        "custom_guides": store.custom_guides,
    });
    let text = serde_json::to_string_pretty(&payload).expect("serialize guides") + "\n";
    fs::write(path, text)
}

fn mod_choice(
    id: &str,
    label: &str,
    regex: &str,
    kind: &str,
    max_tier: Option<u32>,
    group: char,
) -> BuilderModChoice {
    BuilderModChoice {
        id: id.into(),
        label: label.into(),
        regex: regex.into(),
        kind: kind.into(),
        role: ModRole::Want,
        max_tier,
        group,
    }
}

/// Curated built-in Path of Exile crafting guides with verified RePoE Builder presets
/// and end-to-end automated crafting workflows.
pub fn builtin_guides() -> Vec<CraftingGuide> {
    let hunter_tailwind_spec = BuilderSpec {
        name: "Hunter Boots Tailwind".into(),
        group: "Armour".into(),
        profile_id: Some("boots_dex".into()),
        ilvl: Some(86),
        influences: vec!["hunter".into()],
        orbs: vec![
            CraftOrb::Transmute,
            CraftOrb::Alt,
            CraftOrb::Aug,
            CraftOrb::Scour,
        ],
        match_logic: MatchLogic::Any1,
        default_max_tier: Some(1),
        smart_aug: true,
        mods: vec![mod_choice(
            "item:suffix:hunter:TailwindOnCriticalStrike:tailwind_if_have_crit_recently:boots_basilisk:1,default:0",
            "You have Tailwind if you have dealt a Critical Strike Recently",
            r"\A[^\n]*You have Tailwind if you have dealt a Critical Strike Recently\z",
            "suffix",
            None,
            'A',
        )],
        ..Default::default()
    };

    let redeemer_onslaught_spec = BuilderSpec {
        name: "Redeemer Boots Onslaught".into(),
        group: "Armour".into(),
        profile_id: Some("boots_dex".into()),
        ilvl: Some(86),
        influences: vec!["redeemer".into()],
        orbs: vec![
            CraftOrb::Transmute,
            CraftOrb::Alt,
            CraftOrb::Aug,
            CraftOrb::Scour,
        ],
        match_logic: MatchLogic::Any1,
        default_max_tier: Some(1),
        smart_aug: true,
        mods: vec![mod_choice(
            "item:suffix:redeemer:ChanceToGainOnslaughtOnKill:chance_to_gain_onslaught_on_kill_%:boots_eyrie:1,quiver_eyrie:1,default:0",
            "#% chance to gain Onslaught for 4 seconds on Kill",
            r"\A[^\n]*\d+(?:\.\d+)?(?:\([^)]*\))?% chance to gain Onslaught for 4 seconds on Kill\z",
            "suffix",
            Some(1),
            'A',
        )],
        ..Default::default()
    };

    let warlord_mana_chest_spec = BuilderSpec {
        name: "Warlord Chest -15 Mana Cost".into(),
        group: "Armour".into(),
        profile_id: Some("body_armours_str_dex".into()),
        ilvl: Some(85),
        influences: vec!["warlord".into()],
        orbs: vec![
            CraftOrb::Transmute,
            CraftOrb::Alt,
            CraftOrb::Aug,
            CraftOrb::Scour,
        ],
        match_logic: MatchLogic::Any1,
        default_max_tier: Some(1),
        smart_aug: true,
        mods: vec![mod_choice(
            "item:suffix:warlord:SocketedAttacksManaCost:local_display_socketed_attacks_mana_cost_+:body_armour_adjudicator:1,default:0",
            "Socketed Attacks have -# to Total Mana Cost",
            r"\A[^\n]*Socketed Attacks have -\d+(?:\.\d+)?(?:\([^)]*\))? to Total Mana Cost\z",
            "suffix",
            None,
            'A',
        )],
        ..Default::default()
    };

    let hunter_crit_chest_spec = BuilderSpec {
        name: "Hunter Chest T1 Attack Crit".into(),
        group: "Armour".into(),
        profile_id: Some("body_armours_str_dex".into()),
        ilvl: Some(86),
        influences: vec!["hunter".into()],
        orbs: vec![
            CraftOrb::Transmute,
            CraftOrb::Alt,
            CraftOrb::Aug,
            CraftOrb::Scour,
        ],
        match_logic: MatchLogic::Any1,
        default_max_tier: Some(1),
        smart_aug: true,
        mods: vec![mod_choice(
            "item:suffix:hunter:AdditionalCriticalStrikeChanceWithAttacks:attack_additional_critical_strike_chance_permyriad:body_armour_basilisk:1,default:0",
            "Attacks have +#% to Critical Strike Chance",
            r"\A[^\n]*Attacks have \+?\d+(?:\.\d+)?(?:\([^)]*\))?% to Critical Strike Chance\z",
            "suffix",
            Some(1),
            'A',
        )],
        ..Default::default()
    };

    let plus1_amulet_spec = BuilderSpec {
        name: "Amulet +1 All Skill Gems".into(),
        group: "Jewellery".into(),
        profile_id: Some("amulets".into()),
        ilvl: Some(82),
        orbs: vec![
            CraftOrb::Transmute,
            CraftOrb::Alt,
            CraftOrb::Aug,
            CraftOrb::Scour,
        ],
        match_logic: MatchLogic::Any1,
        default_max_tier: None,
        smart_aug: true,
        mods: vec![mod_choice(
            "item:prefix:base:GlobalSkillGemLevel:all_skill_gem_level_+:amulet:1,default:0",
            "+# to Level of all Skill Gems",
            r"\A[^\n]*\+?\d+(?:\.\d+)?(?:\([^)]*\))? to Level of all Skill Gems\z",
            "prefix",
            None,
            'A',
        )],
        ..Default::default()
    };

    let phys_weapon_spec = BuilderSpec {
        name: "Phys Weapon Contempt Spam".into(),
        group: "Two Hand".into(),
        profile_id: Some("2h_axes".into()),
        ilvl: Some(83),
        orbs: vec![CraftOrb::Essence],
        match_logic: MatchLogic::Any1,
        default_max_tier: Some(3),
        include_fractured: false,
        mods: vec![
            mod_choice(
                "item:prefix:base:LocalIncreasedPhysicalDamagePercentAndAccuracyRating:local_accuracy_rating+local_physical_damage_+%:weapon:1,default:0",
                "#% increased Physical Damage / +# to Accuracy Rating",
                r"\d+(?:\.\d+)?(?:\([^)]*\))?% increased Physical Damage\n\+?\d+(?:\.\d+)?(?:\([^)]*\))? to Accuracy Rating",
                "prefix",
                Some(3),
                'A',
            ),
            mod_choice(
                "item:prefix:base:LocalPhysicalDamagePercent:local_physical_damage_+%:weapon:1,default:0",
                "#% increased Physical Damage",
                r"\A[^\n]*\d+(?:\.\d+)?(?:\([^)]*\))?% increased Physical Damage\z",
                "prefix",
                Some(3),
                'A',
            ),
        ],
        ..Default::default()
    };

    let suppress_armour_spec = BuilderSpec {
        name: "Armour Chaos Res + Suppress".into(),
        group: "Armour".into(),
        profile_id: Some("body_armours_dex".into()),
        ilvl: Some(85),
        orbs: vec![CraftOrb::Essence],
        match_logic: MatchLogic::All,
        default_max_tier: Some(2),
        include_fractured: true,
        mods: vec![
            mod_choice(
                "item:suffix:base:ChanceToSuppressSpells:base_spell_suppression_chance_%:weapon:0,quiver:0,ring:0,amulet:0,belt:0,gloves:0,boots:0,helmet:0,dex_armour:1,dex_int_armour:1,str_dex_armour:1,str_dex_int_armour:1,default:0",
                "+#% chance to Suppress Spell Damage",
                r"\A[^\n]*\+?\d+(?:\.\d+)?(?:\([^)]*\))?% chance to Suppress Spell Damage\z",
                "suffix",
                Some(1),
                'A',
            ),
            mod_choice(
                "item:suffix:base:ChaosResistance:base_chaos_damage_resistance_%:armour:1,ring:1,amulet:1,belt:1,quiver:1,default:0",
                "+#% to Chaos Resistance",
                r"\A[^\n]*\+?\d+(?:\.\d+)?(?:\([^)]*\))?% to Chaos Resistance\z",
                "suffix",
                Some(2),
                'B',
            ),
        ],
        ..Default::default()
    };

    let cluster_35_spec = BuilderSpec {
        name: "Cluster 35% Effect + T1".into(),
        group: "Jewels".into(),
        profile_id: Some("cluster_large".into()),
        ilvl: Some(84),
        orbs: vec![
            CraftOrb::Transmute,
            CraftOrb::Alt,
            CraftOrb::Aug,
            CraftOrb::Scour,
        ],
        match_logic: MatchLogic::All,
        default_max_tier: Some(1),
        smart_aug: true,
        mods: vec![
            mod_choice(
                "affliction_jewel:prefix:base:AfflictionJewelSmallPassivesHaveIncreasedEffect:local_affliction_jewel_small_nodes_have_effect_+%:default:1",
                "Added Small Passive Skills have #% increased Effect",
                r"\A[^\n]*Added Small Passive Skills have \d+(?:\.\d+)?(?:\([^)]*\))?% increased Effect\z",
                "prefix",
                Some(1),
                'A',
            ),
            mod_choice(
                "affliction_jewel:suffix:base:AfflictionJewelSmallPassivesGrantChaosRes:local_affliction_jewel_small_nodes_grant_chaos_resistance_%:expansion_jewel_large:1,expansion_jewel_medium:1,default:0",
                "Added Small Passive Skills also grant: +#% to Chaos Resistance",
                r"\A[^\n]*Added Small Passive Skills also grant: \+?\d+(?:\.\d+)?(?:\([^)]*\))?% to Chaos Resistance\z",
                "suffix",
                Some(1),
                'B',
            ),
            mod_choice(
                "affliction_jewel:suffix:base:AfflictionJewelAttackOrCastSpeed:local_affliction_jewel_small_nodes_grant_attack_speed_+%:affliction_axe_and_sword_damage:1,affliction_mace_and_staff_damage:1,affliction_dagger_and_claw_damage:1,affliction_bow_damage:1,affliction_wand_damage:1,affliction_damage_with_two_handed_melee_weapons:1,affliction_attack_damage_while_dual_wielding_:1,affliction_attack_damage_while_holding_a_shield:1,affliction_attack_damage_:1,default:0",
                "Added Small Passive Skills also grant: #% increased Attack Speed",
                r"\A[^\n]*Added Small Passive Skills also grant: \d+(?:\.\d+)?(?:\([^)]*\))?% increased Attack Speed\z",
                "suffix",
                Some(1),
                'B',
            ),
        ],
        ..Default::default()
    };

    let flask_25_spec = BuilderSpec {
        name: "Mageblood 25% Effect + T1 Suffix".into(),
        group: "Flasks".into(),
        profile_id: Some("utility_flasks".into()),
        ilvl: Some(85),
        orbs: vec![
            CraftOrb::Transmute,
            CraftOrb::Alt,
            CraftOrb::Aug,
            CraftOrb::Scour,
        ],
        match_logic: MatchLogic::All,
        default_max_tier: Some(1),
        smart_aug: true,
        mods: vec![
            mod_choice(
                "flask:prefix:base:FlaskRecoverySpeed:local_flask_duration_+%+local_flask_effect_+%:utility_flask:1,default:0",
                "#% reduced Duration / #% increased effect",
                r"\d+(?:\.\d+)?(?:\([^)]*\))?% reduced Duration\n\d+(?:\.\d+)?(?:\([^)]*\))?% increased effect",
                "prefix",
                Some(1),
                'A',
            ),
            mod_choice(
                "flask:suffix:base:FlaskBuffWhileHealing:local_flask_movement_speed_+%_while_healing:utility_flask:1,default:0",
                "#% increased Movement Speed during Effect",
                r"\A[^\n]*\d+(?:\.\d+)?(?:\([^)]*\))?% increased Movement Speed during Effect\z",
                "suffix",
                Some(1),
                'B',
            ),
            mod_choice(
                "flask:suffix:base:FlaskBuffWhileHealing:local_flask_armour_+%_while_healing:expedition_flask:0,utility_flask:1,default:0",
                "#% increased Armour during Effect",
                r"\A[^\n]*\d+(?:\.\d+)?(?:\([^)]*\))?% increased Armour during Effect\z",
                "suffix",
                Some(1),
                'B',
            ),
            mod_choice(
                "flask:suffix:base:FlaskBuffWhileHealing:local_flask_evasion_+%_while_healing:expedition_flask:0,utility_flask:1,default:0",
                "#% increased Evasion Rating during Effect",
                r"\A[^\n]*\d+(?:\.\d+)?(?:\([^)]*\))?% increased Evasion Rating during Effect\z",
                "suffix",
                Some(1),
                'B',
            ),
            mod_choice(
                "flask:suffix:base:FlaskBuffWhileHealing:local_self_curse_effect_+%_during_flask_effect:utility_flask:1,default:0",
                "#% reduced Effect of Curses on you during Effect",
                r"\A[^\n]*\d+(?:\.\d+)?(?:\([^)]*\))?% reduced Effect of Curses on you during Effect\z",
                "suffix",
                Some(1),
                'B',
            ),
        ],
        ..Default::default()
    };

    vec![
        // 1. Tailwind + Onslaught / Elusive Endgame Boots
        CraftingGuide {
            id: "guide_tailwind_onslaught_boots".into(),
            title: "Tailwind + Onslaught + Elusive Boots (Awakener's Orb)".into(),
            category: GuideCategory::Endgame,
            summary: "Double-influenced endgame boots with Tailwind, Onslaught on Kill, guaranteed Elusive, Veiled/T1 Movement Speed, and Life.".into(),
            base_info: "ilvl 86+ Boots (Two-Toned / Sorcerer / Slink) · Hunter + Redeemer".into(),
            estimated_cost: "~10–20 Div".into(),
            tags: vec![
                "boots".into(),
                "tailwind".into(),
                "onslaught".into(),
                "elusive".into(),
                "hunter".into(),
                "redeemer".into(),
                "awakener".into(),
                "veiled".into(),
                "harvest".into(),
            ],
            steps: vec![
                GuideStep {
                    title: "Ensure Hunter Influence on Donor Boots".into(),
                    detail: "Checks your Donor boots in inventory. If already Hunter-influenced, skips automatically; if uninfluenced, prepares Rare + open affix and slams Hunter's Exalted Orb.".into(),
                    tip: Some("Donor boots only need ilvl 75+ for Tailwind — they will be destroyed by Awakener's Orb.".into()),
                    orbs: vec!["HuntEx".into()],
                    action: None,
                    automation: Some(WorkflowStepKind::EnsureInfluence {
                        slot: ItemSlot::Donor,
                        influence: "hunter".into(),
                    }),
                },
                GuideStep {
                    title: "Roll Tailwind on Hunter Boots (Donor)".into(),
                    detail: "Auto-rolls your Donor Hunter boots via RecipeEngine (Shift-click Alt+Aug+Scour) until 'of the Hunt' (You have Tailwind if you have dealt a Critical Strike Recently) is the ONLY Hunter influence modifier.".into(),
                    tip: Some("Note: Tailwind has no Harvest tags (weight: 100), so do not try to Harvest-reforge for it. Auto-checks Hunter mod count so a 2-Hunter-mod roll never falsely stops before Awakener's Orb.".into()),
                    orbs: vec!["Trans".into(), "Alt".into(), "Aug".into(), "Scour".into()],
                    action: Some(GuideStepAction::OpenBuilder {
                        button_label: "→ Builder: Hunter Tailwind".into(),
                        spec: hunter_tailwind_spec.clone(),
                    }),
                    automation: Some(WorkflowStepKind::RollBuilder {
                        slot: ItemSlot::Donor,
                        spec: hunter_tailwind_spec,
                        max_influence_mods: Some(1),
                    }),
                },
                GuideStep {
                    title: "Optional: Elevate Donor Tailwind (Orb of Dominance)".into(),
                    detail: "Optional pause before touching the Target. The app does nothing automatically here.\n\
If you want to keep normal Tailwind, click 'Verify & Continue (F7)' to skip this step.\n\
If you want Elevated Tailwind on the DONOR boots:\n\
  • Regal the Donor to Rare. Donor must have EXACTLY 2 Hunter mods (Tailwind + 1 other Hunter mod).\n\
  • If Donor has only 1 Hunter mod (Tailwind), and has an open prefix + ≤2 suffixes: bench-craft 'Suffixes Cannot Be Changed' (2 Div), then Harvest Reforge Chaos or Reforge Physical (150 Yellow). This forces a 2nd Hunter prefix.\n\
  • Slam Orb of Dominance (50/50). Success = 'of the Elevated Hunt' remains as the ONLY Hunter mod.\n\
  • If the 50/50 failed and Tailwind was removed: use '↺ Re-Roll Donor' / '↺ Start Over'.".into(),
                    tip: Some("Donor boots will be destroyed later by Awakener's Orb. Tailwind has no Harvest tag/weight, so never Harvest-reforge for Tailwind itself.".into()),
                    orbs: vec!["Regal".into(), "Bench".into(), "Harvest".into(), "Dom".into()],
                    action: None,
                    automation: Some(WorkflowStepKind::ManualWait {
                        slot: ItemSlot::Donor,
                        kind: ManualStepKind::Dominance,
                        verify: Some(ItemCheckSpec {
                            required_influences: vec!["hunter".into()],
                            max_influence_mods: Some(("hunter".into(), 1)),
                            required_mods: vec![ModCheck::simple(
                                "Tailwind on Critical Strike (Normal or Elevated)",
                                r"You have Tailwind if you have dealt a Critical Strike Recently",
                            )],
                            ..Default::default()
                        }),
                    }),
                },
                GuideStep {
                    title: "Ensure Redeemer Influence on Target Boots".into(),
                    detail: "Checks your ilvl 86+ Target boots in inventory. If already Redeemer-influenced, skips automatically; if uninfluenced, applies Redeemer's Exalted Orb.".into(),
                    tip: Some("Use your desired final base (e.g. ilvl 86+ Two-Toned / Sorcerer / Slink Boots) — this base is kept.".into()),
                    orbs: vec!["RedEx".into()],
                    action: None,
                    automation: Some(WorkflowStepKind::EnsureInfluence {
                        slot: ItemSlot::Target,
                        influence: "redeemer".into(),
                    }),
                },
                GuideStep {
                    title: "Roll Onslaught on Kill on Redeemer Boots (Target)".into(),
                    detail: "Auto-rolls your iLvl 86+ Target Redeemer boots via RecipeEngine (Shift-click Alt+Aug+Scour) — or Harvest Reforge Speed (150 Yellow Lifeforce) — until 'of Redemption' ((5–10)% chance to gain Onslaught for 4 seconds on Kill) is the ONLY Redeemer influence modifier.".into(),
                    tip: Some("The next step pauses so you can optionally elevate Onslaught with Orb of Dominance before the merge.".into()),
                    orbs: vec!["Trans".into(), "Alt".into(), "Aug".into(), "Scour".into()],
                    action: Some(GuideStepAction::OpenBuilder {
                        button_label: "→ Builder: Redeemer Onslaught".into(),
                        spec: redeemer_onslaught_spec.clone(),
                    }),
                    automation: Some(WorkflowStepKind::RollBuilder {
                        slot: ItemSlot::Target,
                        spec: redeemer_onslaught_spec,
                        max_influence_mods: Some(1),
                    }),
                },
                GuideStep {
                    title: "Optional: Elevate Target Onslaught (Orb of Dominance)".into(),
                    detail: "Optional pause before the Awakener's Orb merge. The app does nothing automatically here.\n\
If you want to keep normal Onslaught, click 'Verify & Continue (F7)' to skip this step.\n\
If you want Elevated Onslaught on the TARGET boots:\n\
  • Target must have EXACTLY 2 Redeemer mods (Onslaught on Kill + 1 other Redeemer mod).\n\
  • If Target has only 1 Redeemer mod, and has an open prefix + ≤2 suffixes: bench-craft 'Suffixes Cannot Be Changed' (2 Div), then Harvest Reforge Critical or Reforge Cold (150 Yellow) to force a 2nd Redeemer prefix.\n\
  • Slam Orb of Dominance (50/50). Success = 'of Elevated Redemption' remains as the ONLY Redeemer mod.\n\
  • If the 50/50 failed and Onslaught was removed: use '↺ Re-Roll Target' / '↺ Start Over'.".into(),
                    tip: Some("Next step is the Awakener's Orb merge: Donor will be destroyed, Target will be kept. Normal or Elevated mods both work.".into()),
                    orbs: vec!["Regal".into(), "Bench".into(), "Harvest".into(), "Dom".into()],
                    action: None,
                    automation: Some(WorkflowStepKind::ManualWait {
                        slot: ItemSlot::Target,
                        kind: ManualStepKind::Dominance,
                        verify: Some(ItemCheckSpec {
                            required_influences: vec!["redeemer".into()],
                            max_influence_mods: Some(("redeemer".into(), 1)),
                            required_mods: vec![ModCheck::simple(
                                "Onslaught on Kill (Normal or Elevated)",
                                r"% chance to gain Onslaught for 4 seconds on Kill",
                            )],
                            ..Default::default()
                        }),
                    }),
                },
                GuideStep {
                    title: "Combine with Awakener's Orb".into(),
                    detail: "Pre-verifies both inventory bases (≤1 influence mod each), then right-clicks Awakener's Orb -> clicks Hunter Donor boots (destroyed) -> clicks Redeemer Target boots (kept) and verifies both Tailwind & Onslaught.".into(),
                    tip: Some("Check open prefix & 3rd suffix after merge. If all 3 prefixes are full, you must Annul before Harvest Reforge Critical.".into()),
                    orbs: vec!["Awak".into()],
                    action: None,
                    automation: Some(WorkflowStepKind::CombineItems {
                        orb: "awakener".into(),
                        donor_verify: Some(ItemCheckSpec {
                            required_influences: vec!["hunter".into()],
                            max_influence_mods: Some(("hunter".into(), 1)),
                            required_mods: vec![ModCheck::simple(
                                "Tailwind on Critical Strike",
                                r"You have Tailwind if you have dealt a Critical Strike Recently",
                            )],
                            ..Default::default()
                        }),
                        target_verify: Some(ItemCheckSpec {
                            required_influences: vec!["redeemer".into()],
                            max_influence_mods: Some(("redeemer".into(), 1)),
                            required_mods: vec![ModCheck::simple(
                                "Onslaught on Kill",
                                r"% chance to gain Onslaught for 4 seconds on Kill",
                            )],
                            ..Default::default()
                        }),
                        post_verify: Some(ItemCheckSpec {
                            rarity: vec!["Rare".into()],
                            required_influences: vec!["hunter".into(), "redeemer".into()],
                            required_mods: vec![
                                ModCheck::simple(
                                    "Tailwind on Critical Strike",
                                    r"You have Tailwind if you have dealt a Critical Strike Recently",
                                ),
                                ModCheck::simple(
                                    "Onslaught on Kill",
                                    r"% chance to gain Onslaught for 4 seconds on Kill",
                                ),
                            ],
                            ..Default::default()
                        }),
                    }),
                },
                GuideStep {
                    title: "Guarantee Elusive on Critical Strike (Bench + Harvest)".into(),
                    detail: "• Ensure at least 1 open Prefix (if 3/3 prefixes are full, Annul once — 4-in-6 safe).\n• Bench-craft 'Suffixes Cannot Be Changed' (2 Divines) → Harvest Reforge Critical (150 Yellow Lifeforce).\n• Because Elusive on Critical Strike is the only Critical prefix on Hunter/Redeemer boots, it is 100% guaranteed while keeping both suffixes locked.".into(),
                    tip: Some("Critical Rule: Never use Harvest Reforge unless Suffixes Cannot Be Changed is crafted on the item!".into()),
                    orbs: vec!["Bench".into(), "Harvest".into(), "Annul".into()],
                    action: None,
                    automation: Some(WorkflowStepKind::ManualWait {
                        slot: ItemSlot::Target,
                        kind: ManualStepKind::Harvest,
                        verify: Some(ItemCheckSpec {
                            rarity: vec!["Rare".into()],
                            required_influences: vec!["hunter".into(), "redeemer".into()],
                            required_mods: vec![
                                ModCheck::simple(
                                    "Tailwind on Critical Strike",
                                    r"You have Tailwind if you have dealt a Critical Strike Recently",
                                ),
                                ModCheck::simple(
                                    "Onslaught on Kill",
                                    r"% chance to gain Onslaught for 4 seconds on Kill",
                                ),
                                ModCheck::simple(
                                    "Elusive on Critical Strike",
                                    r"chance to gain Elusive on Critical Strike",
                                ),
                            ],
                            ..Default::default()
                        }),
                    }),
                },
                GuideStep {
                    title: "Add Movement Speed (Veiled Orb or Harvest Speed)".into(),
                    detail: "Option A — Veiled Orb route (Chill Immunity / Onslaught):\n  • With Elusive as your only prefix, craft 'Suffixes Cannot Be Changed' (2 Divines).\n  • Apply Veiled Orb (50% to add a Veiled prefix alongside Elusive; if it removes Elusive, repeat the previous 'Slam Exalted Orb for Elusive Prefix' step).\n  • Block +maximum Mana before unveiling: 30% Movement Speed + Cannot be Chilled.\nOption B — Harvest Speed route (T1 35% Movement Speed):\n  • Craft 'Suffixes Cannot Be Changed'.\n  • Harvest Reforge Speed until Elusive + 30–35% Movement Speed land together.".into(),
                    tip: Some("Wild Bristle Matron beastcraft adds 'Suffixes Cannot Be Changed' for ~1 Div whenever all 3 suffixes are full.".into()),
                    orbs: vec!["Bench".into(), "Veil".into(), "Harvest".into()],
                    action: None,
                    automation: Some(WorkflowStepKind::ManualWait {
                        slot: ItemSlot::Target,
                        kind: ManualStepKind::Veiled,
                        verify: Some(ItemCheckSpec {
                            rarity: vec!["Rare".into()],
                            required_mods: vec![
                                ModCheck::simple(
                                    "Tailwind on Critical Strike",
                                    r"You have Tailwind if you have dealt a Critical Strike Recently",
                                ),
                                ModCheck::simple(
                                    "Onslaught on Kill",
                                    r"% chance to gain Onslaught for 4 seconds on Kill",
                                ),
                                ModCheck::simple(
                                    "Elusive on Critical Strike",
                                    r"chance to gain Elusive on Critical Strike",
                                ),
                                ModCheck::simple(
                                    "Movement Speed",
                                    r"\d+% increased Movement Speed",
                                ),
                            ],
                            ..Default::default()
                        }),
                    }),
                },
                GuideStep {
                    title: "Finish Life Prefix & Open 3rd Suffix".into(),
                    detail: "• Bench-craft +(56–70) to maximum Life on the final open prefix.\n• If the 3rd suffix is open, simply slam 1× Exalted Orb.".into(),
                    tip: Some("100% safe — never Reforge Chaos with unlocked suffixes, or you will wipe both suffixes.".into()),
                    orbs: vec!["Bench".into(), "Exalt".into()],
                    action: None,
                    automation: Some(WorkflowStepKind::ManualWait {
                        slot: ItemSlot::Target,
                        kind: ManualStepKind::Benchcraft,
                        verify: Some(ItemCheckSpec {
                            rarity: vec!["Rare".into()],
                            require_crafted_mod: Some(true),
                            required_mods: vec![ModCheck {
                                label: "+# to maximum Life (crafted)".into(),
                                regex: r"\+?\d+ to maximum Life".into(),
                                kind: None,
                                max_tier: None,
                                include_crafted: true,
                                include_fractured: false,
                            }],
                            ..Default::default()
                        }),
                    }),
                },
            ],
            roi_mods: vec![
                RoiModSpec { label: "You have Tailwind if you have dealt a Critical Strike Recently".into(), regex: r"You have Tailwind if you have dealt a Critical Strike Recently".into() },
                RoiModSpec { label: "#% chance to gain Onslaught for 4 seconds on Kill".into(), regex: r"chance to gain Onslaught for \\d+ seconds on Kill".into() },
                RoiModSpec { label: "#% chance to gain Elusive on Critical Strike".into(), regex: r"chance to gain Elusive on Critical Strike".into() },
                RoiModSpec { label: "#% increased Movement Speed".into(), regex: r"increased Movement Speed".into() },
            ],
            is_builtin: true,
        },
        // 2. Double-Elevated Body Armour (Attack Crit + -20 Mana Cost + Additional Curse)
        CraftingGuide {
            id: "guide_double_elevated_body_armour".into(),
            title: "Double-Elevated Body Armour (Crit + -20 Mana + Curse)".into(),
            category: GuideCategory::Endgame,
            summary: "Hunter + Warlord Conquest Lamellar with of the Elevated Conquest (-20 Mana + Ignore Stuns), of the Elevated Hunt (+1.6–2.0% Attack Crit), and guaranteed +1 Additional Curse.".into(),
            base_info: "Target: iLvl 86+ Hunter Conquest Lamellar (26%+ qual, 6W) · Donor: iLvl 85+ Warlord Body Armour".into(),
            estimated_cost: "~25–50 Div".into(),
            tags: vec![
                "body armour".into(),
                "conquest lamellar".into(),
                "hunter".into(),
                "warlord".into(),
                "elevated".into(),
                "attack crit".into(),
                "mana cost".into(),
                "curse".into(),
                "awakener".into(),
                "dominance".into(),
                "harvest".into(),
                "beast".into(),
            ],
            steps: vec![
                GuideStep {
                    title: "Ensure Warlord Influence on Donor Body Armour".into(),
                    detail: "Checks your iLvl 85+ Donor Body Armour in inventory. Skips if already Warlord-influenced; otherwise applies Warlord's Exalted Orb.".into(),
                    tip: Some("iLvl 85+ is required on the Donor for T1 'Socketed Attacks have -15 to Total Mana Cost'.".into()),
                    orbs: vec!["WarEx".into()],
                    action: None,
                    automation: Some(WorkflowStepKind::EnsureInfluence {
                        slot: ItemSlot::Donor,
                        influence: "warlord".into(),
                    }),
                },
                GuideStep {
                    title: "Warlord Donor: Roll -15 Mana Cost (of the Conquest Tier 1)".into(),
                    detail: "Auto-rolls your iLvl 85+ Donor Warlord Body Armour via RecipeEngine (Shift-click Alt+Aug+Scour) until 'of the Conquest' (Tier 1) — 'Socketed Attacks have -15 to Total Mana Cost' hits.".into(),
                    tip: Some("Prep quality (26%+) and 6W on your Target Conquest Lamellar beforehand so Black Morrigan 6-links safely at the end.".into()),
                    orbs: vec!["Trans".into(), "Alt".into(), "Aug".into(), "Scour".into()],
                    action: Some(GuideStepAction::OpenBuilder {
                        button_label: "→ Builder: Warlord -15 Mana".into(),
                        spec: warlord_mana_chest_spec.clone(),
                    }),
                    automation: Some(WorkflowStepKind::RollBuilder {
                        slot: ItemSlot::Donor,
                        spec: warlord_mana_chest_spec,
                        max_influence_mods: None,
                    }),
                },
                GuideStep {
                    title: "Warlord Donor: Elevate to -20 Mana Cost + Ignore Stuns (Orb of Dominance)".into(),
                    detail: "Elevate the Donor now (before the final Awakener's Orb merge). The Donor will be destroyed later.\n\
• Make sure the Donor has EXACTLY 2 Warlord mods.\n\
  • Required: -15 Mana Cost (of the Conquest) + 1 other Warlord mod.\n\
  • No 3rd Warlord mod. Normal non-Warlord mods are OK.\n\
  • If it has 3 Warlord mods: Annul down to 2 first.\n\
• Slam Orb of Dominance (50/50).\n\
  • Success: -15 Mana Cost becomes Elevated 'of the Elevated Conquest' (-20 Mana Cost + Ignore Stuns while using Socketed Attack Skills).\n\
• Verify before continuing.\n\
  • Hold Alt: 'of the Elevated Conquest' must be the ONLY Warlord mod remaining.\n\
  • Then click '✓ Verify & Next (F7)'.\n\
If Dominance removed -15 Mana Cost: click '↺ Re-Roll Donor' or '↺ Start Over'.".into(),
                    tip: Some("If you slam Orb of Dominance with 3 Warlord mods and a 2nd Warlord mod survives, Awakener's Orb can transfer the wrong Warlord mod (50/50).".into()),
                    orbs: vec!["Regal".into(), "Exalt".into(), "Dom".into()],
                    action: None,
                    automation: Some(WorkflowStepKind::ManualWait {
                        slot: ItemSlot::Donor,
                        kind: ManualStepKind::Dominance,
                        verify: Some(ItemCheckSpec {
                            rarity: vec!["Rare".into()],
                            required_influences: vec!["warlord".into()],
                            max_influence_mods: Some(("warlord".into(), 1)),
                            required_mods: vec![ModCheck {
                                label: "Elevated -20 Mana Cost (T0)".into(),
                                regex: r"Socketed Attacks have -20 to Total Mana Cost".into(),
                                kind: Some("suffix".into()),
                                max_tier: Some(0),
                                include_crafted: false,
                                include_fractured: false,
                            }],
                            ..Default::default()
                        }),
                    }),
                },
                GuideStep {
                    title: "Ensure Hunter Influence on Target Conquest Lamellar".into(),
                    detail: "Checks your iLvl 86+ Target Body Armour in inventory. Skips if already Hunter-influenced; otherwise applies Hunter's Exalted Orb.".into(),
                    tip: Some("iLvl 86 unlocks T1 Spell Suppression and top life/defence tiers on the final base.".into()),
                    orbs: vec!["HuntEx".into()],
                    action: None,
                    automation: Some(WorkflowStepKind::EnsureInfluence {
                        slot: ItemSlot::Target,
                        influence: "hunter".into(),
                    }),
                },
                GuideStep {
                    title: "Hunter Target: Roll T1 Attack Crit (of the Hunt Tier 1)".into(),
                    detail: "Auto-rolls your iLvl 86+ Target Hunter Conquest Lamellar via RecipeEngine (Shift-click Alt+Aug+Scour) until 'of the Hunt' (Tier 1) — 'Attacks have +(1.1–1.5)% to Critical Strike Chance' hits.".into(),
                    tip: None,
                    orbs: vec!["Trans".into(), "Alt".into(), "Aug".into(), "Scour".into()],
                    action: Some(GuideStepAction::OpenBuilder {
                        button_label: "→ Builder: Hunter T1 Attack Crit".into(),
                        spec: hunter_crit_chest_spec.clone(),
                    }),
                    automation: Some(WorkflowStepKind::RollBuilder {
                        slot: ItemSlot::Target,
                        spec: hunter_crit_chest_spec,
                        max_influence_mods: None,
                    }),
                },
                GuideStep {
                    title: "Hunter Target: Elevate Attack Crit to +1.6–2.0% (Bench + Harvest + Dominance)".into(),
                    detail: "Elevate the Target now (before the final Awakener's Orb merge).\n\
• Add a 2nd Hunter mod deterministically.\n\
  • Regal to Rare.\n\
  • You need ≥1 open Prefix and ≤2 Suffixes.\n\
  • Bench-craft 'Suffixes Cannot Be Changed' (2 Divines), then Harvest Reforge Caster (150 Yellow Lifeforce).\n\
  • Why this works: 'You can apply an additional Curse' (Hunter) is the ONLY Caster prefix on Hunter body armours, so it forces a 2nd Hunter mod.\n\
• Slam Orb of Dominance (50/50).\n\
  • Goal: remove +1 Curse and upgrade Attack Crit to Elevated 'of the Elevated Hunt' (Attacks have +(1.6–2.0)% to Critical Strike Chance).\n\
• Verify before continuing.\n\
  • Hold Alt: 'of the Elevated Hunt' must be the ONLY Hunter mod remaining.\n\
  • Then click '✓ Verify & Next (F7)'.\n\
If Dominance hit the wrong mod: click '↺ Re-Roll Target' or '↺ Start Over'.".into(),
                    tip: Some("If Orb of Dominance elevates +1 Curse instead of Attack Crit, you can sell that Elevated +1 Curse base to fund the next attempt.".into()),
                    orbs: vec!["Regal".into(), "Bench".into(), "Harvest".into(), "Dom".into()],
                    action: None,
                    automation: Some(WorkflowStepKind::ManualWait {
                        slot: ItemSlot::Target,
                        kind: ManualStepKind::Dominance,
                        verify: Some(ItemCheckSpec {
                            rarity: vec!["Rare".into()],
                            required_influences: vec!["hunter".into()],
                            max_influence_mods: Some(("hunter".into(), 1)),
                            required_mods: vec![ModCheck {
                                label: "Elevated Attack Crit (T0)".into(),
                                regex: r"Attacks have \+?\d+(?:\.\d+)?(?:\([^)]*\))?% to Critical Strike Chance".into(),
                                kind: Some("suffix".into()),
                                max_tier: Some(0),
                                include_crafted: false,
                                include_fractured: false,
                            }],
                            ..Default::default()
                        }),
                    }),
                },
                GuideStep {
                    title: "Combine with Awakener's Orb".into(),
                    detail: "Pre-verifies both Elevated bases (≤1 influence mod each), then right-clicks Awakener's Orb -> clicks Warlord Donor FIRST (destroyed) -> clicks Hunter Target SECOND (kept) and verifies both Elevated suffixes.".into(),
                    tip: Some("Both bases are verified automatically before Awakener's Orb is ever clicked.".into()),
                    orbs: vec!["Awak".into()],
                    action: None,
                    automation: Some(WorkflowStepKind::CombineItems {
                        orb: "awakener".into(),
                        donor_verify: Some(ItemCheckSpec {
                            required_influences: vec!["warlord".into()],
                            max_influence_mods: Some(("warlord".into(), 1)),
                            required_mods: vec![ModCheck::simple(
                                "Elevated -20 Mana Cost",
                                r"Socketed Attacks have -20 to Total Mana Cost",
                            )],
                            ..Default::default()
                        }),
                        target_verify: Some(ItemCheckSpec {
                            required_influences: vec!["hunter".into()],
                            max_influence_mods: Some(("hunter".into(), 1)),
                            required_mods: vec![ModCheck::simple(
                                "Elevated Attack Crit",
                                r"Attacks have \+?\d+(?:\.\d+)?(?:\([^)]*\))?% to Critical Strike Chance",
                            )],
                            ..Default::default()
                        }),
                        post_verify: Some(ItemCheckSpec {
                            rarity: vec!["Rare".into()],
                            required_influences: vec!["hunter".into(), "warlord".into()],
                            required_mods: vec![
                                ModCheck::simple(
                                    "Elevated -20 Mana Cost",
                                    r"Socketed Attacks have -20 to Total Mana Cost",
                                ),
                                ModCheck::simple(
                                    "Elevated Attack Crit",
                                    r"Attacks have \+?\d+(?:\.\d+)?(?:\([^)]*\))?% to Critical Strike Chance",
                                ),
                            ],
                            ..Default::default()
                        }),
                    }),
                },
                GuideStep {
                    title: "Check Prefixes & Avoid the 6-Mod Annul Trap".into(),
                    detail: "Check prefix state before continuing.\n\
Option A — ≥1 Prefix is open (good):\n  • Click 'Verify & Continue (F7)' to proceed.\n\
Option B — 3 Prefixes / 2 Suffixes (prefixes full, 3rd suffix open):\n  • Use Beastcraft: Farric Wolf Alpha (Remove random Prefix, add random Suffix).\n  • This is 100% risk-free for opening a prefix.\n\
Option C — 6/6 mods only:\n  • Use 1× Orb of Annulment (4-in-6 to hit a prefix).\n  • Do NOT use this on 3P/2S.".into(),
                    tip: Some("Never Annul a 3P/2S merge — Farric Wolf Alpha is deterministic and safer.".into()),
                    orbs: vec!["Beast".into(), "Annul".into()],
                    action: None,
                    automation: Some(WorkflowStepKind::ManualWait {
                        slot: ItemSlot::Target,
                        kind: ManualStepKind::Beastcraft,
                        verify: Some(ItemCheckSpec {
                            rarity: vec!["Rare".into()],
                            min_open_prefixes: Some(1),
                            required_mods: vec![
                                ModCheck::simple(
                                    "Elevated -20 Mana Cost",
                                    r"Socketed Attacks have -20 to Total Mana Cost",
                                ),
                                ModCheck::simple(
                                    "Elevated Attack Crit",
                                    r"Attacks have \+?\d+(?:\.\d+)?(?:\([^)]*\))?% to Critical Strike Chance",
                                ),
                            ],
                            ..Default::default()
                        }),
                    }),
                },
                GuideStep {
                    title: "Force +1 Additional Curse (Bench + Harvest Reforge Caster)".into(),
                    detail: "1. Bench-craft 'Suffixes Cannot Be Changed' (2 Divines).\n• Use Horticrafting Station → 'Reforge Caster' (150 Yellow Lifeforce).\n• Confirm 'You can apply an additional Curse' is present while both elevated suffixes remain.".into(),
                    tip: Some("If Reforge Caster fills all 3 prefixes, accept +1 Curse as-is — do not risk an Annul on both elevated suffixes.".into()),
                    orbs: vec!["Bench".into(), "Harvest".into()],
                    action: None,
                    automation: Some(WorkflowStepKind::ManualWait {
                        slot: ItemSlot::Target,
                        kind: ManualStepKind::Harvest,
                        verify: Some(ItemCheckSpec {
                            rarity: vec!["Rare".into()],
                            required_mods: vec![
                                ModCheck::simple(
                                    "+1 Additional Curse",
                                    r"You can apply an additional Curse",
                                ),
                                ModCheck::simple(
                                    "Elevated -20 Mana Cost",
                                    r"Socketed Attacks have -20 to Total Mana Cost",
                                ),
                                ModCheck::simple(
                                    "Elevated Attack Crit",
                                    r"Attacks have \+?\d+(?:\.\d+)?(?:\([^)]*\))?% to Critical Strike Chance",
                                ),
                            ],
                            ..Default::default()
                        }),
                    }),
                },
                GuideStep {
                    title: "Divine Attack Crit, Final Bench Craft & 6-Link".into(),
                    detail: "1. Optional: craft 'Prefixes Cannot Be Changed', Divine Attack Crit to 1.9–2.0%, then replace it with your final +(70–85) Life / Defence bench craft.\n• 6-Link via Black Morrigan + Craicic Sand Spitter beastcraft to preserve all white sockets.\n• When finished, click 'Verify & Continue (F7)'.".into(),
                    tip: Some("Replace 'Prefixes Cannot Be Changed' with your final prefix bench craft right after hitting 1.9–2.0% Crit.".into()),
                    orbs: vec!["Bench".into(), "Divine".into(), "Beast".into()],
                    action: None,
                    automation: Some(WorkflowStepKind::ManualWait {
                        slot: ItemSlot::Target,
                        kind: ManualStepKind::Benchcraft,
                        verify: None,
                    }),
                },
            ],
            roi_mods: vec![
                RoiModSpec { label: "Socketed Attacks have -# to Total Mana Cost".into(), regex: r"Socketed Attacks have -\\d+ to Total Mana Cost".into() },
                RoiModSpec { label: "Attacks have +#% to Critical Strike Chance".into(), regex: r"Attacks have \\+?\\d+(?:\\.\\d+)?% to Critical Strike Chance".into() },
                RoiModSpec { label: "You can apply an additional Curse".into(), regex: r"You can apply an additional Curse".into() },
            ],
            is_builtin: true,
        },
        // 3. +2 All / Elemental Skill Gems Amulet
        CraftingGuide {
            id: "guide_plus2_amulet".into(),
            title: "+2 Skill Gems Amulet (Deterministic Harvest)".into(),
            category: GuideCategory::Endgame,
            summary: "Deterministic +# to Level of all Skill Gems + +1 Elemental/Physical/Chaos Skill Gems amulet via Alt spam and Harvest Add/Remove.".into(),
            base_info: "ilvl 82+ Uninfluenced Amulet (or Fractured Suffix base)".into(),
            estimated_cost: "~6–12 Div".into(),
            tags: vec![
                "amulet".into(),
                "+2".into(),
                "gems".into(),
                "harvest".into(),
                "metamods".into(),
            ],
            steps: vec![
                GuideStep {
                    title: "Alt + Aug Spam for +# to Level of all Skill Gems".into(),
                    detail: "Auto-rolls an ilvl 82+ uninfluenced amulet via RecipeEngine (Shift-click Alt+Aug) until '+# to Level of all Skill Gems' hits (~1,400–1,900 Alts avg).".into(),
                    tip: Some("Use an ilvl 82–84 base if possible so higher-ilvl junk mods don't dilute the pool. Fractured DoT Multi or Crit Multi suffix saves huge money later!".into()),
                    orbs: vec!["Trans".into(), "Alt".into(), "Aug".into()],
                    action: Some(GuideStepAction::OpenBuilder {
                        button_label: "→ Builder: +1 All Gems".into(),
                        spec: plus1_amulet_spec.clone(),
                    }),
                    automation: Some(WorkflowStepKind::RollBuilder {
                        slot: ItemSlot::Target,
                        spec: plus1_amulet_spec,
                        max_influence_mods: None,
                    }),
                },
                GuideStep {
                    title: "Isolate +1 All Gems on a Rare Amulet".into(),
                    detail: "Regal to Rare. If Regal added a prefix, Annul off the extra prefix (or Imprint first on non-fractured bases) so '+1 to all Skill Gems' is the ONLY prefix (2 open prefixes).".into(),
                    tip: Some("If you're crafting on a non-fractured base, Imprint with Craicic Chimeral before Regaling!".into()),
                    orbs: vec!["Regal".into(), "Annul".into()],
                    action: None,
                    automation: Some(WorkflowStepKind::ManualWait {
                        slot: ItemSlot::Target,
                        kind: ManualStepKind::Prep,
                        verify: Some(ItemCheckSpec {
                            rarity: vec!["Rare".into()],
                            min_open_prefixes: Some(2),
                            required_mods: vec![ModCheck::simple(
                                "+# to Level of all Skill Gems",
                                r"\+# to Level of all Skill Gems",
                            )],
                            ..Default::default()
                        }),
                    }),
                },
                GuideStep {
                    title: "Craft Metamod Lock for Guaranteed +1 Tag Gem".into(),
                    detail: "Fill all 3 suffixes with bench crafts: 'Can have up to 3 Crafted Modifiers' + 'Prefixes Cannot Be Changed' + 'Cannot Roll Attack Modifiers' (leaving ≥1 open prefix!).".into(),
                    tip: Some("For Chaos gems you only need full suffixes + 'Prefixes Cannot Be Changed'.".into()),
                    orbs: vec!["Bench".into()],
                    action: None,
                    automation: Some(WorkflowStepKind::ManualWait {
                        slot: ItemSlot::Target,
                        kind: ManualStepKind::Benchcraft,
                        verify: Some(ItemCheckSpec {
                            rarity: vec!["Rare".into()],
                            min_open_prefixes: Some(1),
                            require_crafted_mod: Some(true),
                            required_mods: vec![ModCheck {
                                label: "Prefixes Cannot Be Changed".into(),
                                regex: r"Prefixes Cannot Be Changed".into(),
                                kind: Some("suffix".into()),
                                max_tier: None,
                                include_crafted: true,
                                include_fractured: false,
                            }],
                            ..Default::default()
                        }),
                    }),
                },
                GuideStep {
                    title: "Harvest Add/Remove Your Element (or Phys/Chaos)".into(),
                    detail: "At the Horticrafting Station, use 'Add a new [Fire/Cold/Lightning/Physical/Chaos] modifier and remove another random modifier'. With Prefixes locked and full suffixes, it deterministically adds +1 to your tagged Skill Gems!".into(),
                    tip: Some("Verify ≥1 open prefix and 3 filled suffixes before clicking Harvest!".into()),
                    orbs: vec!["Harvest".into()],
                    action: None,
                    automation: Some(WorkflowStepKind::HarvestOpen {
                        slot: ItemSlot::Target,
                        verify: Some(ItemCheckSpec {
                            rarity: vec!["Rare".into()],
                            required_mods: vec![
                                ModCheck::simple(
                                    "+# to Level of all Skill Gems",
                                    r"\+# to Level of all Skill Gems",
                                ),
                                ModCheck::simple(
                                    "+1 to Level of all Tagged Skill Gems",
                                    r"\+1 to Level of all (?:Fire|Cold|Lightning|Physical|Chaos) Skill Gems",
                                ),
                            ],
                            ..Default::default()
                        }),
                    }),
                },
                GuideStep {
                    title: "Clean Crafted Mods & Finish Suffixes/Life".into(),
                    detail: "Remove crafted mods at the bench. Budget finish: 'Can have up to 3 Crafted Modifiers' + Life (prefix) + Resistance/Min Charges/Attribute (suffix). Endgame finish: 'Prefixes Cannot Be Changed' -> Veiled Orb or Harvest Reforge Crit/Speed/Chaos -> bench final mod.".into(),
                    tip: None,
                    orbs: vec!["Bench".into(), "Harvest".into()],
                    action: None,
                    automation: Some(WorkflowStepKind::ManualWait {
                        slot: ItemSlot::Target,
                        kind: ManualStepKind::Benchcraft,
                        verify: None,
                    }),
                },
            ],
            roi_mods: vec![
                RoiModSpec { label: "+# to Level of all Skill Gems".into(), regex: r"\\+# to Level of all Skill Gems".into() },
                RoiModSpec { label: "+# to Level of all Chaos Skill Gems".into(), regex: r"\\+1 to Level of all (?:Chaos|Fire|Cold|Lightning|Physical) Skill Gems".into() },
            ],
            is_builtin: true,
        },
        // 4. High-pDPS Physical Weapon (Fractured Base)
        CraftingGuide {
            id: "guide_phys_weapon_fractured".into(),
            title: "High-pDPS Physical Weapon (Fractured Base)".into(),
            category: GuideCategory::Weapons,
            summary: "Reliable league-start to endgame 700–1000+ pDPS weapon using a fractured % Phys or Hybrid Phys base + Contempt Essence spam.".into(),
            base_info: "ilvl 83+ Axe / Bow / Claw / Warstaff with Fractured T1-T2 % Phys or Hybrid Phys".into(),
            estimated_cost: "~4–15 Div".into(),
            tags: vec![
                "weapon".into(),
                "phys".into(),
                "pdps".into(),
                "essence".into(),
                "fractured".into(),
                "axe".into(),
                "bow".into(),
                "staff".into(),
            ],
            steps: vec![
                GuideStep {
                    title: "Prepare 20–30% Quality Fractured Base (ilvl 83+)".into(),
                    detail: "Ensure your base is ilvl 83+ with fractured T1/T2 '% increased Physical Damage' or Hybrid '% Phys + Accuracy' and 20%+ quality before rolling.".into(),
                    tip: Some("ilvl 83 unlocks Merciless (T1 % Phys) and Dictator's (T1 Hybrid). ilvl 77 is enough for Flaring (T1 Flat Phys).".into()),
                    orbs: vec!["Fossil".into()],
                    action: None,
                    automation: Some(WorkflowStepKind::ManualWait {
                        slot: ItemSlot::Target,
                        kind: ManualStepKind::Prep,
                        verify: Some(ItemCheckSpec {
                            min_ilvl: Some(83),
                            ..Default::default()
                        }),
                    }),
                },
                GuideStep {
                    title: "Spam Deafening Essence of Contempt for 3rd Phys Prefix".into(),
                    detail: "Place Deafening Essence of Contempt in your Essence slot and calibrate it. Auto-spams via RecipeEngine (Shift-click) until T1–T3 complementary Hybrid or % Phys prefix hits.".into(),
                    tip: Some("'Frac' is unchecked so the matcher only stops on a freshly rolled complementary phys prefix, not your fractured mod!".into()),
                    orbs: vec!["Ess".into()],
                    action: Some(GuideStepAction::OpenBuilder {
                        button_label: "→ Builder: Contempt Spam".into(),
                        spec: phys_weapon_spec.clone(),
                    }),
                    automation: Some(WorkflowStepKind::RollBuilder {
                        slot: ItemSlot::Target,
                        spec: phys_weapon_spec,
                        max_influence_mods: None,
                    }),
                },
                GuideStep {
                    title: "Clean Suffixes & Lock Prefixes".into(),
                    detail: "Once all 3 prefixes are locked in (% Phys + Hybrid Phys + Flat Phys), ensure you have an open suffix (Annul if 3 junk suffixes). Craft 'Prefixes Cannot Be Changed' (2 Div).".into(),
                    tip: Some("If suffixes are already strong (e.g. T1 Attack Speed + open suffix), skip straight to bench-crafting Crit/Double Damage!".into()),
                    orbs: vec!["Bench".into(), "Annul".into()],
                    action: None,
                    automation: Some(WorkflowStepKind::ManualWait {
                        slot: ItemSlot::Target,
                        kind: ManualStepKind::Benchcraft,
                        verify: Some(ItemCheckSpec {
                            rarity: vec!["Rare".into()],
                            require_crafted_mod: Some(true),
                            required_mods: vec![ModCheck {
                                label: "Prefixes Cannot Be Changed".into(),
                                regex: r"Prefixes Cannot Be Changed".into(),
                                kind: Some("suffix".into()),
                                max_tier: None,
                                include_crafted: true,
                                include_fractured: false,
                            }],
                            ..Default::default()
                        }),
                    }),
                },
                GuideStep {
                    title: "Finish Suffixes (Harvest Speed/Crit or Veiled Orb)".into(),
                    detail: "Option A (Budget): Harvest 'Reforge Speed' (guarantees Attack Speed) or 'Reforge Crit' while Prefixes Cannot Be Changed is crafted. Option B (High-end): 'Prefixes Cannot Be Changed' -> Scour -> Multimod or Veiled Orb -> block Damage per Charge -> unveil Attack Speed / Double Damage / Crit+Quality.".into(),
                    tip: Some("Watch out: Harvest Reforge can occasionally fill all 3 suffixes! Use Harvest 'Add/Remove Speed' for zero risk of filling suffixes.".into()),
                    orbs: vec!["Harvest".into(), "Veil".into(), "Bench".into()],
                    action: None,
                    automation: Some(WorkflowStepKind::ManualWait {
                        slot: ItemSlot::Target,
                        kind: ManualStepKind::Harvest,
                        verify: None,
                    }),
                },
            ],
            roi_mods: vec![
                RoiModSpec { label: "#% increased Physical Damage".into(), regex: r"increased Physical Damage".into() },
                RoiModSpec { label: "Adds # to # Physical Damage".into(), regex: r"Adds \\d+ to \\d+ Physical Damage".into() },
                RoiModSpec { label: "#% increased Attack Speed".into(), regex: r"increased Attack Speed".into() },
            ],
            is_builtin: true,
        },
        // 5. Spell Suppression + Life + Res Armour
        CraftingGuide {
            id: "guide_suppress_armour".into(),
            title: "Spell Suppression + Chaos Res + Life Armour".into(),
            category: GuideCategory::Gear,
            summary: "Fast, deterministic endgame Helmet, Gloves, Boots, or Body Armour using Fractured Suppression + Essence + Eldritch Currency.".into(),
            base_info: "ilvl 85+ Dex or Hybrid Armour (Boots/Gloves/Helmet/Body) · Fractured T1 Suppress".into(),
            estimated_cost: "~1–5 Div".into(),
            tags: vec![
                "armour".into(),
                "suppression".into(),
                "life".into(),
                "chaos res".into(),
                "eldritch".into(),
                "essence".into(),
            ],
            steps: vec![
                GuideStep {
                    title: "Essence Spam Until T1 Suppression + T1–T2 Chaos Res".into(),
                    detail: "Auto-spams Essence via RecipeEngine (Shift-click) on your ilvl 85+ Dex/Hybrid base until T1 Spell Suppression + T1–T2 Chaos Resistance land together (works on fractured or clean bases).".into(),
                    tip: Some("On Boots/Gloves/Helm/Body, NEVER worry about prefixes during Essence spam — Eldritch currency lets you reroll prefixes cheaply without touching suffixes!".into()),
                    orbs: vec!["Ess".into()],
                    action: Some(GuideStepAction::OpenBuilder {
                        button_label: "→ Builder: Suppress + Chaos Res".into(),
                        spec: suppress_armour_spec.clone(),
                    }),
                    automation: Some(WorkflowStepKind::RollBuilder {
                        slot: ItemSlot::Target,
                        spec: suppress_armour_spec,
                        max_influence_mods: None,
                    }),
                },
                GuideStep {
                    title: "Set Searing Exarch Dominant Implicit".into(),
                    detail: "Apply 1 Lesser Eldritch Ember (Searing Exarch) — and NO Eater implicit (or ensure Exarch tier > Eater tier). While Searing Exarch is dominant, Eldritch Chaos/Exalt/Annul ONLY modify PREFIXES!".into(),
                    tip: Some("Red (Searing Exarch) dominant = modifies PREFIXES. Blue (Eater of Worlds) dominant = modifies SUFFIXES.".into()),
                    orbs: vec!["Eldritch".into()],
                    action: None,
                    automation: Some(WorkflowStepKind::ManualWait {
                        slot: ItemSlot::Target,
                        kind: ManualStepKind::Eldritch,
                        verify: Some(ItemCheckSpec {
                            required_influences: vec!["searing_exarch".into()],
                            ..Default::default()
                        }),
                    }),
                },
                GuideStep {
                    title: "Craft Prefixes with Eldritch Chaos / Exalt / Annul + Bench".into(),
                    detail: "Use Eldritch Chaos Orbs (or Eldritch Annul + bench-block Mana + Eldritch Exalt) until you hit T1/T2 Maximum Life + a strong defense/movement prefix, leaving 1 open prefix for a final bench craft.".into(),
                    tip: Some("Before Eldritch Exalting, bench-craft a high-weight junk prefix like Mana so it cannot roll, slam, then swap to your final mod!".into()),
                    orbs: vec!["EldCh".into(), "EldEx".into(), "Bench".into()],
                    action: None,
                    automation: Some(WorkflowStepKind::ManualWait {
                        slot: ItemSlot::Target,
                        kind: ManualStepKind::Benchcraft,
                        verify: Some(ItemCheckSpec {
                            rarity: vec!["Rare".into()],
                            require_crafted_mod: Some(true),
                            ..Default::default()
                        }),
                    }),
                },
            ],
            roi_mods: vec![
                RoiModSpec { label: "#% chance to Suppress Spell Damage".into(), regex: r"chance to Suppress Spell Damage".into() },
                RoiModSpec { label: "+#% to Chaos Resistance".into(), regex: r"to Chaos Resistance".into() },
                RoiModSpec { label: "+# to maximum Life".into(), regex: r"to maximum Life".into() },
            ],
            is_builtin: true,
        },
        // 6. 35% Increased Effect Cluster Jewel
        CraftingGuide {
            id: "guide_cluster_35_effect".into(),
            title: "35% Effect / 12-Passive Cluster Jewel".into(),
            category: GuideCategory::Jewels,
            summary: "Endgame 12-passive Large (or 6-passive Medium) Cluster Jewel with 35% Increased Effect + T1 Life/ES/Attack Speed/Chaos Res.".into(),
            base_info: "ilvl 84+ Large / Medium Cluster Jewel".into(),
            estimated_cost: "~1–6 Div (Alts + Regals + Exalts)".into(),
            tags: vec![
                "cluster".into(),
                "jewel".into(),
                "35%".into(),
                "effect".into(),
                "alt".into(),
                "regal".into(),
            ],
            steps: vec![
                GuideStep {
                    title: "Verify ilvl 84+ Base".into(),
                    detail: "'Added Small Passive Skills have 35% increased Effect' (T1) strictly requires ilvl 84+. An ilvl 83 or lower cluster jewel can only roll up to 25% increased Effect.".into(),
                    tip: Some("Buy the right passive count & enchant first (e.g., 12-passive Bow/Minion/Attack/Spell Large Cluster).".into()),
                    orbs: vec![],
                    action: None,
                    automation: Some(WorkflowStepKind::ManualWait {
                        slot: ItemSlot::Target,
                        kind: ManualStepKind::Prep,
                        verify: Some(ItemCheckSpec {
                            min_ilvl: Some(84),
                            ..Default::default()
                        }),
                    }),
                },
                GuideStep {
                    title: "Alt + Aug Spam for 35% Effect + 1 Good Mod".into(),
                    detail: "Auto-rolls via RecipeEngine (Shift-click Alt+Aug with SmartAug) for T1 '35% increased Effect' (prefix) paired with T1 Chaos Res or T1 Attack Speed suffix.".into(),
                    tip: Some("SmartAug ensures poe-craft only Augments when an open prefix or suffix can actually complete your combo!".into()),
                    orbs: vec!["Trans".into(), "Alt".into(), "Aug".into()],
                    action: Some(GuideStepAction::OpenBuilder {
                        button_label: "→ Builder: 35% Cluster".into(),
                        spec: cluster_35_spec.clone(),
                    }),
                    automation: Some(WorkflowStepKind::RollBuilder {
                        slot: ItemSlot::Target,
                        spec: cluster_35_spec,
                        max_influence_mods: None,
                    }),
                },
                GuideStep {
                    title: "Regal & Exalt Slam (or Fracturing Orb)".into(),
                    detail: "Regal the Magic 2-mod jewel. If it hits a 3rd good mod (Life, ES, Attributes, Resist, or Speed), Exalt slam the 4th mod! If the Regal misses, Annul (1-in-3) or Scour + Transmute and go again.".into(),
                    tip: Some("Sell 3-mod hits (35% + T1 + decent 3rd mod) to fund rolling your perfect 4-mod jewel.".into()),
                    orbs: vec!["Regal".into(), "Exalt".into(), "Annul".into()],
                    action: None,
                    automation: Some(WorkflowStepKind::ManualWait {
                        slot: ItemSlot::Target,
                        kind: ManualStepKind::Other,
                        verify: Some(ItemCheckSpec {
                            rarity: vec!["Rare".into()],
                            ..Default::default()
                        }),
                    }),
                },
            ],
            roi_mods: vec![
                RoiModSpec { label: "Added Small Passive Skills have #% increased Effect".into(), regex: r"Added Small Passive Skills have \\d+% increased Effect".into() },
            ],
            is_builtin: true,
        },
        // 7. Mageblood / Utility Flask Perfection
        CraftingGuide {
            id: "guide_utility_flasks".into(),
            title: "Mageblood / Endgame Utility Flasks (25% + T1)".into(),
            category: GuideCategory::Flasks,
            summary: "Roll perfect 25% Increased Effect + T1 Suffix utility flasks and 70% Enkindling Orb enchants for Mageblood or Flagellant setups.".into(),
            base_info: "ilvl 84+ Utility Flask (20% Quality via Glassblower's Baubles)".into(),
            estimated_cost: "~150–500 Alts + ~15 Enkindling".into(),
            tags: vec![
                "flask".into(),
                "mageblood".into(),
                "enkindling".into(),
                "25%".into(),
                "alt".into(),
            ],
            steps: vec![
                GuideStep {
                    title: "Quality to 20% While Normal & Check ilvl 84+".into(),
                    detail: "Apply 4 Glassblower's Baubles while the flask is Normal (5% per bauble instead of 2% on Magic). Verify ilvl 84+ so T1 25% Increased Effect and T1 suffixes can roll.".into(),
                    tip: Some("T1 Reduced Effect of Curses (65%) and T1 Movement Speed (14%) require ilvl 85; T1 Armour/Evasion (60%) require ilvl 84.".into()),
                    orbs: vec!["Bauble".into()],
                    action: None,
                    automation: Some(WorkflowStepKind::ManualWait {
                        slot: ItemSlot::Target,
                        kind: ManualStepKind::Prep,
                        verify: Some(ItemCheckSpec {
                            min_ilvl: Some(84),
                            ..Default::default()
                        }),
                    }),
                },
                GuideStep {
                    title: "Alt + Aug Spam for 25% Effect + T1 Suffix".into(),
                    detail: "Auto-rolls via RecipeEngine (Shift-click Alt+Aug) for Prefix '25% increased effect / reduced duration' paired with a T1 utility suffix (MS, Armour, Evasion, or Curse Reduction).".into(),
                    tip: Some("Sell off-spec hits! Any 25% Effect + T1 Armour/Evasion/MS/Curse flask sells quickly — swap in a fresh blank flask rather than rolling over a valuable T1 combo.".into()),
                    orbs: vec!["Trans".into(), "Alt".into(), "Aug".into()],
                    action: Some(GuideStepAction::OpenBuilder {
                        button_label: "→ Builder: 25% + T1 Flask".into(),
                        spec: flask_25_spec.clone(),
                    }),
                    automation: Some(WorkflowStepKind::RollBuilder {
                        slot: ItemSlot::Target,
                        spec: flask_25_spec,
                        max_influence_mods: None,
                    }),
                },
                GuideStep {
                    title: "Quick Roll 70% Enkindling Enchant (or Instilling)".into(),
                    detail: "Auto-spams Enkindling Orbs via RecipeEngine (Shift-click, Full match mode) until '70% increased effect' hits (~15–20 orbs avg).".into(),
                    tip: Some("Calibrate your Enkindling Orb stack in the Calibrate screen before running this step!".into()),
                    orbs: vec!["Enk".into(), "Bench".into()],
                    action: Some(GuideStepAction::LoadQuickRoll {
                        button_label: "→ Quick Roll (70% Effect)".into(),
                        currency: CurrencyKind::Alt,
                        regex: r"70% increased effect".into(),
                        mode: MatchMode::Full,
                        include_fractured: false,
                    }),
                    automation: Some(WorkflowStepKind::RollQuick {
                        slot: ItemSlot::Target,
                        currency_slot: "enkindling".into(),
                        regex: r"70% increased effect".into(),
                        mode: MatchMode::Full,
                        include_fractured: false,
                    }),
                },
            ],
            roi_mods: vec![
                RoiModSpec { label: "#% increased effect".into(), regex: r"increased effect".into() },
            ],
            is_builtin: true,
        },
        // 7. Eldritch Currency Rules & Safe Finishing
        CraftingGuide {
            id: "guide_eldritch_ref".into(),
            title: "Eldritch Currency & Dominance Rules".into(),
            category: GuideCategory::Reference,
            summary: "Quick reference for Searing Exarch vs Eater of Worlds dominance, Eldritch Chaos/Exalt/Annul, and Orb of Conflict elevating.".into(),
            base_info: "Applies to: Uninfluenced Boots, Gloves, Helmets, Body Armours".into(),
            estimated_cost: "Reference".into(),
            tags: vec![
                "eldritch".into(),
                "exarch".into(),
                "eater".into(),
                "conflict".into(),
                "implicit".into(),
                "reference".into(),
            ],
            steps: vec![
                GuideStep {
                    title: "Searing Exarch (Red) Dominant -> Modifies PREFIXES".into(),
                    detail: "When the Searing Exarch implicit has a strictly higher tier than the Eater of Worlds implicit (or Eater is absent), Eldritch Chaos, Eldritch Exalt, and Eldritch Annul ONLY touch PREFIXES — suffixes are 100% protected.".into(),
                    tip: Some("Memory trick: Exarch starts with E-x -> wait, better trick: Red = P-red-ixes (Prefixes), Blue = S-blue-ffixes (Suffixes)!".into()),
                    orbs: vec!["Eldritch".into()],
                    action: None,
                    automation: None,
                },
                GuideStep {
                    title: "Eater of Worlds (Blue) Dominant -> Modifies SUFFIXES".into(),
                    detail: "When the Eater of Worlds implicit has a strictly higher tier than the Searing Exarch implicit (or Exarch is absent), Eldritch Chaos, Eldritch Exalt, and Eldritch Annul ONLY touch SUFFIXES — prefixes are 100% protected.".into(),
                    tip: Some("If both implicits are equal tier, Eldritch currency CANNOT be used until one is upgraded higher.".into()),
                    orbs: vec!["Eldritch".into()],
                    action: None,
                    automation: None,
                },
                GuideStep {
                    title: "Bench-Block Before Every Eldritch Exalt".into(),
                    detail: "If you have 2 open prefixes (or suffixes), always bench-craft a high-weight undesirable mod (such as Maximum Mana or Hybrid Life/Armour) before clicking an Eldritch Exalted Orb. If it misses, Eldritch Annul and repeat.".into(),
                    tip: Some("Note: Eldritch Annul CAN remove your bench craft — if it does, just re-bench it for a few Transmutes/Alchs.".into()),
                    orbs: vec!["Bench".into(), "Eldritch".into()],
                    action: None,
                    automation: None,
                },
                GuideStep {
                    title: "Elevating Implicits with Orb of Conflict".into(),
                    detail: "Orb of Conflict raises one Eldritch implicit by 1 tier and lowers the other by 1 tier. It is weighted toward raising the LOWER-tier implicit. To push a target mod to Tier 5/6 (Exceptional/Exquisite), roll the OTHER implicit up to Grand/Exceptional first before conflicting.".into(),
                    tip: Some("Never use Orb of Conflict when your wanted implicit is already higher tier than the sacrificial implicit — upgrade the sacrificial one with Grand/Exceptional currency first!".into()),
                    orbs: vec!["Conflict".into()],
                    action: None,
                    automation: None,
                },
            ],
            roi_mods: vec![],
            is_builtin: true,
        },
        // 8. Metamods, Bench Blocking & ilvl Breakpoints
        CraftingGuide {
            id: "guide_metamods_breakpoints".into(),
            title: "Metamods, Beast Locks & Key ilvl Breakpoints".into(),
            category: GuideCategory::Reference,
            summary: "Essential Path of Exile crafting rules: metamod interactions, Wild Bristle Matron savings, and must-know item level thresholds.".into(),
            base_info: "General PoE Crafting Cheat Sheet".into(),
            estimated_cost: "Reference".into(),
            tags: vec![
                "metamods".into(),
                "ilvl".into(),
                "breakpoints".into(),
                "beast".into(),
                "blocking".into(),
                "reference".into(),
            ],
            steps: vec![
                GuideStep {
                    title: "Prefixes / Suffixes Cannot Be Changed (2 Div or ~1 Div Beast)".into(),
                    detail: "Protects existing prefixes/suffixes from Scouring, Chaos, Harvest Reforge/Add-Remove, and Veiled Orbs. Does NOT protect from Essences, Fossils, or Eldritch Chaos!".into(),
                    tip: Some("Wild Bristle Matron (Einhar beastcraft) adds a random meta-mod to a Rare item. If all 3 suffixes are full, the ONLY possible meta-mod is 'Suffixes Cannot Be Changed' (prefix) — saving ~1 Div every roll!".into()),
                    orbs: vec!["Bench".into(), "Beast".into()],
                    action: None,
                    automation: None,
                },
                GuideStep {
                    title: "Cannot Roll Attack / Caster Modifiers (1 Div)".into(),
                    detail: "Respects Exalted Orbs, Annulment Orbs, and Harvest Add/Remove! An Annulment Orb CANNOT remove any mod that has the Attack (or Caster) tag while that metamod is crafted — making targeted Annuls 100% safe for tagged mods.".into(),
                    tip: Some("Does NOT work with Chaos Orbs, Harvest Reforge, Essences, or Fossils — only Exalt, Annul, and Harvest Add/Remove.".into()),
                    orbs: vec!["Bench".into(), "Annul".into(), "Exalt".into()],
                    action: None,
                    automation: None,
                },
                GuideStep {
                    title: "Key Item Level (ilvl) Breakpoints".into(),
                    detail: "• ilvl 75: Hunter Tailwind boots, basic influenced mods\n• ilvl 82: +# to Level of all Skill Gems (Amulet), T1 Mana/Flat Ele\n• ilvl 83: T1 % Phys (Merciless) & T1 Hybrid Phys (Dictator's) on weapons\n• ilvl 84: 35% Effect Cluster Jewels, T1 Elemental Resistances (46–48%), T1 Flask Armour/Evasion\n• ilvl 85: T1 Spell Suppression, T1 Flask MS & Curse Reduction, T1 Chaos Res (31–35% on some slots)\n• ilvl 86: T1 Movement Speed (35% Boots), T1 Flat/Percent Energy Shield, T1 Life (Body Armour), +2 Arrows (Bow)".into(),
                    tip: Some("Going above your target ilvl unnecessarily can add unwanted high-ilvl mods to the pool (e.g. keep Cluster Jewels at ilvl 84 unless you specifically want an ilvl 85+ mod).".into()),
                    orbs: vec![],
                    action: None,
                    automation: None,
                },
                GuideStep {
                    title: "Socket Coloring Trick (Vorici Bench Method)".into(),
                    detail: "For hard off-color sockets (e.g. 4B on a pure STR chest): bench-craft '2 Sockets' -> color 2 off-colors -> craft '3 Sockets' -> if the 3rd socket isn't the color you want, craft '2 Sockets' again (keeps the first 2 sockets!) -> repeat up to 4/5/6 sockets.".into(),
                    tip: Some("For normal chromatic rolling (3–4 off-colors), use the Sockets tab in poe-craft with Chromatic Orbs (e.g. target '4B 2R').".into()),
                    orbs: vec!["Chrom".into(), "Jewel".into(), "Bench".into()],
                    action: Some(GuideStepAction::LoadQuickRoll {
                        button_label: "→ Open Sockets Tab".into(),
                        currency: CurrencyKind::Chromatic,
                        regex: "4R 2G".into(),
                        mode: MatchMode::Mods,
                        include_fractured: false,
                    }),
                    automation: None,
                },
            ],
            roi_mods: vec![],
            is_builtin: true,
        },
        // 9. Ghastly Eye - Minion Poison + Life (low effort, Covens AW meta)
        CraftingGuide {
            id: "guide_ghastly_poison_life".into(),
            title: "Ghastly Eye: Minion Poison + Life".into(),
            category: GuideCategory::Jewels,
            summary: "Cheap alt/aug jewel for Animate Weapon/minion poison builds: hit poison chance + minion life, then stop or regal.".into(),
            base_info: "Ghastly Eye Jewel (abyss), ilvl 50+ (higher ilvl only if you need specific high-tier suffixes)".into(),
            estimated_cost: "~5–30c (alts/augs)".into(),
            tags: vec![
                "jewel".into(),
                "ghastly".into(),
                "abyss".into(),
                "minion".into(),
                "poison".into(),
                "animate weapon".into(),
                "life".into(),
            ],
            steps: vec![
                GuideStep {
                    title: "Prepare Ghastly Eye Base".into(),
                    detail: "Buy a Ghastly Eye Jewel (Abyss). Place it in inventory/stash as normal for manual rolling.\n• ilvl 50+ is enough for the common poison-on-hit roll.\n• Keep the base cheap; this is a volume/low-risk craft.".into(),
                    tip: Some("Animate Weapon of Ranged Arms poison setups value this mod highly (Mobalytics/Odealo). Good 2-mod jewels sell fast early league.".into()),
                    orbs: vec![],
                    action: None,
                    automation: Some(WorkflowStepKind::ManualWait {
                        slot: ItemSlot::Target,
                        kind: ManualStepKind::Prep,
                        verify: None,
                    }),
                },
                GuideStep {
                    title: "Alt/Aug Spam for Poison + Minion Life".into(),
                    detail: "Manual roll (no app automation for abyss jewels here): use Orbs of Alteration + Augmentation until you hit both mods.\n• Must-have: 'Minions have #% chance to Poison on Hit'.\n• Pair with: 'Minions have +# to maximum Life' (or another useful minion suffix).\n• If you hit poison chance but wrong second mod, keep rolling (Aug only when it can complete the pair).".into(),
                    tip: Some("Do not over-invest. A clean 2-mod poison+life jewel is usually the profit/utility stop point; Regal only if the jewel is already excellent.".into()),
                    orbs: vec!["Alt".into(), "Aug".into(), "Regal".into()],
                    action: None,
                    automation: Some(WorkflowStepKind::ManualWait {
                        slot: ItemSlot::Target,
                        kind: ManualStepKind::Other,
                        verify: Some(ItemCheckSpec {
                            required_mods: vec![
                                ModCheck::simple(
                                    "Minions chance to Poison on Hit",
                                    r"Minions have .*chance to Poison on Hit",
                                ),
                                ModCheck::simple(
                                    "Minions maximum Life",
                                    r"Minions have .*(maximum Life|to maximum Life)",
                                ),
                            ],
                            ..Default::default()
                        }),
                    }),
                },
                GuideStep {
                    title: "Optional Regal / Keep or Sell".into(),
                    detail: "Decision point once poison + minion life are hit.\n• Keep/sell as a strong 2-mod Magic jewel (lowest risk).\n• Optional: Regal for a 3rd useful mod (minion damage/attack speed/res as available).\n• If Regal bricks the value, do not sink more currency.".into(),
                    tip: Some("For Darkness Enthroned stacking, multiple good 2-mod jewels are often better value than one risky over-crafted jewel.".into()),
                    orbs: vec!["Regal".into()],
                    action: None,
                    automation: Some(WorkflowStepKind::ManualWait {
                        slot: ItemSlot::Target,
                        kind: ManualStepKind::Other,
                        verify: Some(ItemCheckSpec {
                            required_mods: vec![
                                ModCheck::simple(
                                    "Minions chance to Poison on Hit",
                                    r"Minions have .*chance to Poison on Hit",
                                ),
                                ModCheck::simple(
                                    "Minions maximum Life",
                                    r"Minions have .*(maximum Life|to maximum Life)",
                                ),
                            ],
                            ..Default::default()
                        }),
                    }),
                },
            ],
            roi_mods: vec![
                RoiModSpec { label: "Minions have +#% to Damage over Time Multiplier".into(), regex: r"Minions deal \\d+% increased Damage over Time".into() },
                RoiModSpec { label: "+# to maximum Life".into(), regex: r"to maximum Life".into() },
            ],
            is_builtin: true,
        },
        // 10. Essence of Zeal MS boots (low effort, universal)
        CraftingGuide {
            id: "guide_essence_zeal_ms_boots".into(),
            title: "Essence of Zeal Movement Speed Boots".into(),
            category: GuideCategory::Gear,
            summary: "Universal budget/endgame boots: guaranteed movement speed from Deafening Essence of Zeal, then hit life + resists.".into(),
            base_info: "ilvl 84+ boots base (Two-Toned for res, or Armour/Evasion/ES base that fits your build). 20%+ quality recommended.".into(),
            estimated_cost: "~20c–2 Div (base + Deafening Essences of Zeal)".into(),
            tags: vec![
                "boots".into(),
                "movement speed".into(),
                "essence".into(),
                "zeal".into(),
                "life".into(),
                "resistance".into(),
            ],
            steps: vec![
                GuideStep {
                    title: "Prepare Boots Base".into(),
                    detail: "Buy an ilvl 84+ boots base with the right defense type.\n• Two-Toned Boots are great for easy resist pressure.\n• Quality to 20%+ before rolling.\n• Place the base in the crafting slot/inventory you will roll.".into(),
                    tip: Some("Movement speed cannot be bench-crafted; rolling it via Essence of Zeal is the low-effort path.".into()),
                    orbs: vec![],
                    action: None,
                    automation: Some(WorkflowStepKind::ManualWait {
                        slot: ItemSlot::Target,
                        kind: ManualStepKind::Prep,
                        verify: Some(ItemCheckSpec {
                            min_ilvl: Some(84),
                            ..Default::default()
                        }),
                    }),
                },
                GuideStep {
                    title: "Spam Deafening Essence of Zeal".into(),
                    detail: "Spam Deafening Essence of Zeal until the item is usable.\n• Guaranteed mod: movement speed (Essence of Zeal).\n• Look for: high/max life + one or two resistances (or useful attribute/suppression on the right base).\n• Stop at a 'good enough' hit for your budget; do not chase perfect rolls.".into(),
                    tip: Some("If the base is influence-free, this is pure essence spam. Good hits are usually immediate upgrades for almost any build.".into()),
                    orbs: vec!["Ess".into()],
                    action: None,
                    automation: Some(WorkflowStepKind::ManualWait {
                        slot: ItemSlot::Target,
                        kind: ManualStepKind::Other,
                        verify: Some(ItemCheckSpec {
                            rarity: vec!["Rare".into()],
                            required_mods: vec![
                                ModCheck::simple(
                                    "Movement Speed",
                                    r"increased Movement Speed",
                                ),
                                ModCheck::simple(
                                    "Maximum Life",
                                    r"to maximum Life",
                                ),
                            ],
                            ..Default::default()
                        }),
                    }),
                },
                GuideStep {
                    title: "Bench Craft the Missing Stat".into(),
                    detail: "Finish with the crafting bench.\n• Craft missing resistance, life, or movement-speed-adjacent utility only if open and needed (movement speed itself is not bench-craftable).\n• If suffixes/prefixes are full, leave as-is or use a light annul only when the upside is worth the risk.".into(),
                    tip: Some("For most builds, MS + life + one crafted resistance is a strong, cheap result.".into()),
                    orbs: vec!["Bench".into()],
                    action: None,
                    automation: Some(WorkflowStepKind::ManualWait {
                        slot: ItemSlot::Target,
                        kind: ManualStepKind::Benchcraft,
                        verify: Some(ItemCheckSpec {
                            rarity: vec!["Rare".into()],
                            required_mods: vec![ModCheck::simple(
                                "Movement Speed",
                                r"increased Movement Speed",
                            )],
                            ..Default::default()
                        }),
                    }),
                },
            ],
            roi_mods: vec![
                RoiModSpec { label: "#% increased Movement Speed".into(), regex: r"increased Movement Speed".into() },
                RoiModSpec { label: "#% increased Action Speed".into(), regex: r"increased Action Speed".into() },
            ],
            is_builtin: true,
        },
        // 11. Essence of Horror Elder Helmet (RF / elemental builds)
        CraftingGuide {
            id: "guide_horror_elder_helmet".into(),
            title: "Essence of Horror Elder Helmet (30% More Ele)".into(),
            category: GuideCategory::Gear,
            summary: "Low-effort RF/elemental helmet: spam Essence of Horror on an Elder base for 'Socketed Gems deal 30% more Elemental Damage' plus life/res.".into(),
            base_info: "ilvl 82–85 Elder helmet base (Royal Burgonet / Eternal Burgonet / Hubris Circlet etc., based on build defenses)".into(),
            estimated_cost: "~1–6 Div (base + Essences of Horror, market dependent)".into(),
            tags: vec![
                "helmet".into(),
                "elder".into(),
                "essence".into(),
                "horror".into(),
                "rf".into(),
                "righteous fire".into(),
                "elemental".into(),
            ],
            steps: vec![
                GuideStep {
                    title: "Prepare Elder Helmet Base".into(),
                    detail: "Buy an Elder-influenced helmet base (ilvl 82+ recommended).\n• Pick the base for your defenses (armour/ES/evasion as needed).\n• Make sure the item is Elder-influenced (not Shaper/other).\n• Quality to 20% before rolling.".into(),
                    tip: Some("RF Chieftain is a top Covens build; a usable 30% more Elemental Damage helmet is a major damage upgrade.".into()),
                    orbs: vec![],
                    action: None,
                    automation: Some(WorkflowStepKind::ManualWait {
                        slot: ItemSlot::Target,
                        kind: ManualStepKind::Prep,
                        verify: Some(ItemCheckSpec {
                            min_ilvl: Some(82),
                            required_influences: vec!["elder".into()],
                            ..Default::default()
                        }),
                    }),
                },
                GuideStep {
                    title: "Spam Essence of Horror".into(),
                    detail: "Spam Essence of Horror until you hit a usable combination.\n• Priority mod: 'Socketed Gems deal 30% more Elemental Damage'.\n• Also want: maximum life and/or resistances (or another useful suffix).\n• Stop when the helmet is good enough for your build; perfect rolls are expensive.".into(),
                    tip: Some("This is intentionally low-effort: one essence type, no complex metamods. If the market price for a finished helmet is lower than your expected spam cost, buy instead.".into()),
                    orbs: vec!["Ess".into()],
                    action: None,
                    automation: Some(WorkflowStepKind::ManualWait {
                        slot: ItemSlot::Target,
                        kind: ManualStepKind::Other,
                        verify: Some(ItemCheckSpec {
                            rarity: vec!["Rare".into()],
                            required_mods: vec![ModCheck::simple(
                                "Socketed Gems deal more Elemental Damage",
                                r"Socketed Gems deal .*more Elemental Damage",
                            )],
                            ..Default::default()
                        }),
                    }),
                },
                GuideStep {
                    title: "Bench Craft Missing Defense/Life".into(),
                    detail: "Finish with a bench craft if there is an open useful affix.\n• Craft life, resistance, or armour/ES as needed.\n• If no good open affix exists, keep the helmet as-is.\n• Do not risk a heavy annul unless the hit is already very valuable.".into(),
                    tip: Some("A '30% more Ele Damage' + life + one resistance helmet is often enough to carry mapping and early bosses.".into()),
                    orbs: vec!["Bench".into()],
                    action: None,
                    automation: Some(WorkflowStepKind::ManualWait {
                        slot: ItemSlot::Target,
                        kind: ManualStepKind::Benchcraft,
                        verify: Some(ItemCheckSpec {
                            rarity: vec!["Rare".into()],
                            required_mods: vec![ModCheck::simple(
                                "Socketed Gems deal more Elemental Damage",
                                r"Socketed Gems deal .*more Elemental Damage",
                            )],
                            ..Default::default()
                        }),
                    }),
                },
            ],
            roi_mods: vec![
                RoiModSpec { label: "Socketed Gems are Supported by Level # Concentrated Effect".into(), regex: r"Supported by Level \\d+ Concentrated Effect".into() },
                RoiModSpec { label: "Socketed Gems are Supported by Level # Burning Damage".into(), regex: r"Supported by Level \\d+ Burning Damage".into() },
            ],
            is_builtin: true,
        },
        // 12. Budget +1 Physical Spell Wand (Jagged Fossil)
        CraftingGuide {
            id: "guide_jagged_wand_plus1_phys_spell".into(),
            title: "Budget +1 Physical Spell Wand (Jagged Fossil)".into(),
            category: GuideCategory::Weapons,
            summary: "Low-effort phys-spell wand: Jagged Fossil spam for +# to Level of all Physical Spell Skill Gems, then bench craft.".into(),
            base_info: "ilvl 84+ wand base (Convoking Wand/Prophecy Wand or other wand base you can use). Quality 20% before rolling.".into(),
            estimated_cost: "~5–40c (base + Jagged Fossils)".into(),
            tags: vec![
                "wand".into(),
                "weapon".into(),
                "phys".into(),
                "spell".into(),
                "jagged".into(),
                "fossil".into(),
                "+1".into(),
            ],
            steps: vec![
                GuideStep {
                    title: "Prepare Wand Base".into(),
                    detail: "Buy an ilvl 84+ wand base.\n• Use a base that fits your build (Convoking for minion/trigger utility, or a spell-damage base).\n• Quality to 20% before crafting.\n• Have Jagged Fossils and resonators ready (or use Horticrafting/fossil crafting method available to you).".into(),
                    tip: Some("+1 gem levels is a large DPS multiplier for physical spell skills and is valuable even on a budget wand.".into()),
                    orbs: vec!["Fossil".into()],
                    action: None,
                    automation: Some(WorkflowStepKind::ManualWait {
                        slot: ItemSlot::Target,
                        kind: ManualStepKind::Prep,
                        verify: Some(ItemCheckSpec {
                            min_ilvl: Some(84),
                            ..Default::default()
                        }),
                    }),
                },
                GuideStep {
                    title: "Spam Jagged Fossils for +1 Phys Spell Gems".into(),
                    detail: "Spam Jagged Fossils until you hit a usable wand.\n• Priority: '+# to Level of all Physical Spell Skill Gems'.\n• Also good: physical damage over time / spell damage / damage over time multiplier / open prefix for bench.\n• Stop when the wand is a clear upgrade; do not over-invest in a budget base.".into(),
                    tip: Some("Jagged Fossils bias physical mods, making +1 phys spell gems much easier than pure chaos spam.".into()),
                    orbs: vec!["Fossil".into()],
                    action: None,
                    automation: Some(WorkflowStepKind::ManualWait {
                        slot: ItemSlot::Target,
                        kind: ManualStepKind::Other,
                        verify: Some(ItemCheckSpec {
                            rarity: vec!["Rare".into()],
                            required_mods: vec![ModCheck::simple(
                                "+1 Physical Spell Skill Gems",
                                r"\+# to Level of all Physical Spell Skill Gems",
                            )],
                            ..Default::default()
                        }),
                    }),
                },
                GuideStep {
                    title: "Bench Craft and Use/Sell".into(),
                    detail: "Finish with a bench craft if there is an open useful affix.\n• Common finishes: trigger craft / spell damage / minion damage / non-chaos as chaos (only where relevant).\n• If no useful bench mod fits, use the wand as-is.\n• Price-check similar +1 phys spell wands before over-crafting.".into(),
                    tip: Some("A raw +1 phys spell gem wand with one decent damage mod is often enough to sell or carry early maps.".into()),
                    orbs: vec!["Bench".into()],
                    action: None,
                    automation: Some(WorkflowStepKind::ManualWait {
                        slot: ItemSlot::Target,
                        kind: ManualStepKind::Benchcraft,
                        verify: Some(ItemCheckSpec {
                            rarity: vec!["Rare".into()],
                            required_mods: vec![ModCheck::simple(
                                "+1 Physical Spell Skill Gems",
                                r"\+# to Level of all Physical Spell Skill Gems",
                            )],
                            ..Default::default()
                        }),
                    }),
                },
            ],
            roi_mods: vec![
                RoiModSpec { label: "+# to Level of all Physical Spell Skill Gems".into(), regex: r"\\+# to Level of all Physical Spell Skill Gems".into() },
                RoiModSpec { label: "#% increased Spell Damage".into(), regex: r"increased Spell Damage".into() },
            ],
            is_builtin: true,
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mod_db::{ModDb, default_mod_db_file};
    use crate::recipe::parse_recipe_value;
    use crate::recipe_builder::compile_builder_recipe;

    #[test]
    fn builtin_guides_builder_actions_compile_and_match_mod_db() {
        let db = ModDb::load(&default_mod_db_file());
        let guides = builtin_guides();
        assert!(guides.len() >= 8);

        let mut builder_actions = 0usize;
        for g in &guides {
            assert!(!g.id.is_empty());
            assert!(!g.title.is_empty());
            assert!(!g.steps.is_empty());
            for step in &g.steps {
                if let Some(GuideStepAction::OpenBuilder { spec, .. }) = &step.action {
                    builder_actions += 1;
                    if let Some(ref pid) = spec.profile_id {
                        assert!(
                            db.profile_by_id(pid).is_some(),
                            "guide '{}' references unknown profile_id '{}'",
                            g.id,
                            pid
                        );
                    }
                    for m in &spec.mods {
                        assert!(
                            db.mod_by_id(&m.id).is_some(),
                            "guide '{}' references unknown mod_id '{}'",
                            g.id,
                            m.id
                        );
                    }
                    let val = compile_builder_recipe(spec).unwrap_or_else(|e| {
                        panic!("guide '{}' builder spec failed to compile: {e}", g.id)
                    });
                    parse_recipe_value(&val).unwrap_or_else(|e| {
                        panic!("guide '{}' compiled recipe failed to parse: {e}", g.id)
                    });
                }
            }
        }
        assert!(builder_actions >= 5);
    }

    #[test]
    fn builtin_guides_do_not_use_benchcraft_automation() {
        let guides = builtin_guides();
        for g in &guides {
            for step in &g.steps {
                assert!(
                    !matches!(step.automation, Some(WorkflowStepKind::BenchCraft { .. })),
                    "guide '{}' should not use BenchCraft automation",
                    g.id
                );
            }
        }
    }

    #[test]
    fn guides_store_progress_and_custom_roundtrip() {
        let dir = env::temp_dir().join("poe-craft-guides-test");
        let path = dir.join("guides.json");
        let _ = fs::remove_file(&path);

        let mut store = GuidesStore::default();
        store.toggle_step("guide_plus2_amulet", 0);
        store.toggle_step("guide_plus2_amulet", 2);
        assert!(store.is_step_done("guide_plus2_amulet", 0));
        assert!(!store.is_step_done("guide_plus2_amulet", 1));

        store.upsert_custom_guide(CraftingGuide {
            id: String::new(),
            title: "My RF Helmet".into(),
            category: GuideCategory::Custom,
            summary: "Elder Burning Damage + Conc Effect helmet".into(),
            base_info: "ilvl 84+ Elder Royal Burgonet".into(),
            estimated_cost: "~8 Div".into(),
            tags: vec!["rf".into(), "helmet".into()],
            steps: vec![GuideStep {
                title: "Essence of Horror spam".into(),
                detail: "Spam Essence of Horror until Burning Damage".into(),
                tip: None,
                orbs: vec!["Ess".into()],
                action: None,
                automation: None,
            }],
            roi_mods: vec![],
            is_builtin: false,
        });
        assert_eq!(store.custom_guides.len(), 1);
        let cid = store.custom_guides[0].id.clone();
        assert_eq!(cid, "custom_my_rf_helmet");

        save_guides_store(&store, &path).expect("save guides");
        let loaded = load_guides_store(&path);
        assert!(loaded.is_step_done("guide_plus2_amulet", 0));
        assert!(loaded.is_step_done("guide_plus2_amulet", 2));
        assert_eq!(loaded.custom_guides.len(), 1);
        assert_eq!(loaded.custom_guides[0].title, "My RF Helmet");
        assert!(
            loaded
                .all_guides()
                .iter()
                .any(|g| g.matches_query("rf helmet"))
        );

        let mut loaded = loaded;
        loaded.reset_guide("guide_plus2_amulet");
        assert!(!loaded.is_step_done("guide_plus2_amulet", 0));
        assert!(loaded.delete_custom_guide(&cid));
        assert!(loaded.custom_guides.is_empty());

        let _ = fs::remove_file(&path);
    }
}
