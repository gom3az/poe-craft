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
    #[serde(skip)]
    pub is_builtin: bool,
}

impl CraftingGuide {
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
        self.steps
            .iter()
            .any(|s| s.automation.as_ref().is_some_and(WorkflowStepKind::uses_donor))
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
                let kind = step.automation.clone().unwrap_or(WorkflowStepKind::ManualWait {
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
        orbs: vec![CraftOrb::Transmute, CraftOrb::Alt, CraftOrb::Aug, CraftOrb::Scour],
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
        orbs: vec![CraftOrb::Transmute, CraftOrb::Alt, CraftOrb::Aug, CraftOrb::Scour],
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
        orbs: vec![CraftOrb::Transmute, CraftOrb::Alt, CraftOrb::Aug, CraftOrb::Scour],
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
        orbs: vec![CraftOrb::Transmute, CraftOrb::Alt, CraftOrb::Aug, CraftOrb::Scour],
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
        orbs: vec![CraftOrb::Transmute, CraftOrb::Alt, CraftOrb::Aug, CraftOrb::Scour],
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
        orbs: vec![CraftOrb::Transmute, CraftOrb::Alt, CraftOrb::Aug, CraftOrb::Scour],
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
        orbs: vec![CraftOrb::Transmute, CraftOrb::Alt, CraftOrb::Aug, CraftOrb::Scour],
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
                    tip: Some("Step 5 pauses before Awakener's Orb so you can either merge immediately or elevate Tailwind / Onslaught with Orb of Dominance first.".into()),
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
                    title: "Merge Now or Elevate Mod First? (Orb of Dominance)".into(),
                    detail: "Phase 1 — Choose before Awakener's Orb destroys the Donor:\n\
• Merge Now: Click 'Merge Now →' to immediately combine normal Tailwind + Onslaught.\n\
• Elevate Hunter Donor (of the Elevated Hunt — Tailwind):\n\
  1. Regal to Rare and ensure EXACTLY 2 Hunter mods (Tailwind + 1 other Hunter mod, no 3rd Hunter mod).\n\
  2. If you only have 1 Hunter mod (Tailwind) with an open prefix & ≤2 suffixes: bench-craft 'Suffixes Cannot Be Changed' (2 Div) → Harvest Reforge Chaos or Reforge Physical (150 Yellow). Normal boot prefixes have zero Chaos/Physical mods, guaranteeing a 2nd Hunter prefix.\n\
  3. Slam Orb of Dominance (50/50) and verify 'of the Elevated Hunt' (Tailwind + 10–25% increased Effect of Tailwind on you) is the ONLY Hunter mod remaining.\n\
• Elevate Redeemer Target (of Elevated Redemption — Onslaught):\n\
  1. Ensure EXACTLY 2 Redeemer mods (Onslaught on Kill + 1 other Redeemer mod).\n\
  2. If you only have 1 Redeemer mod with an open prefix & ≤2 suffixes: bench-craft 'Suffixes Cannot Be Changed' (2 Div) → Harvest Reforge Critical or Reforge Cold (150 Yellow), guaranteeing a 2nd Redeemer prefix.\n\
  3. Slam Orb of Dominance (50/50) and verify 'of Elevated Redemption' (Onslaught + 3–10% increased Attack, Cast and Movement Speed while you have Onslaught) is the ONLY Redeemer mod remaining.\n\
• Done? Click '✓ Verify & Merge (F7)'. Lost a 50/50? Use '↺ Re-Roll Donor', '↺ Re-Roll Target', or '↺ Start Over' below.".into(),
                    tip: Some("Tailwind has no Harvest tags (weight: 100), so never Harvest-reforge for Tailwind itself. Both normal and Elevated Tailwind/Onslaught pass the Awakener's Orb pre-merge check automatically.".into()),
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
                    detail: "• Veiled Orb Route (Chill Immunity / Onslaught): With Elusive as your only prefix, craft Suffixes Cannot Be Changed (2 Divines) → apply Veiled Orb (50% to add Veiled prefix alongside Elusive; if it removes Elusive, repeat Step 7). Block +maximum Mana before unveiling 30% Movement Speed + Cannot be Chilled.\n• Harvest Speed Route (T1 35% MS): Craft Suffixes Cannot Be Changed → Harvest Reforge Speed until Elusive + 30–35% Movement Speed land together.".into(),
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
                            ..Default::default()
                        }),
                    }),
                },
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
                    detail: "1. Ensure EXACTLY 2 Warlord Modifiers (No 3rd Warlord Mod): Regal to Rare (and Exalt if needed) so the Donor chest has exactly 2 Warlord mods (-15 Mana Cost + 1 other Warlord mod). Normal non-Warlord mods are fine and ignored by Orb of Dominance.\n\
2. Slam Orb of Dominance (50/50): Success upgrades -15 Mana Cost to 'of the Elevated Conquest' (Socketed Attacks have -20 to Total Mana Cost + Ignore Stuns while using Socketed Attack Skills).\n\
3. Verify: Hold Alt to confirm 'of the Elevated Conquest' is the ONLY Warlord modifier remaining on the donor chest, then click '✓ Verify & Next (F7)'. If Orb of Dominance removed -15 Mana Cost, click '↺ Re-Roll Donor' or '↺ Start Over'.".into(),
                    tip: Some("If you have 3 Warlord mods, Annul down to 2 Warlord mods first — if you slam Orb of Dominance with 3 Warlord mods and a 2nd Warlord mod survives, Awakener's Orb has a 50/50 chance to transfer the wrong Warlord mod.".into()),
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
                    detail: "1. Add a 2nd Hunter Modifier Deterministically (100% Guaranteed): Regal to Rare. As long as you have ≥1 open Prefix and ≤2 Suffixes, bench-craft 'Suffixes Cannot Be Changed' (2 Divines) → Harvest Reforge Caster (150 Yellow Lifeforce).\n\
   Why: 'You can apply an additional Curse' (Hunter's) is the ONLY Caster prefix on Hunter body armours, guaranteeing a 2nd Hunter modifier cleanly.\n\
2. Slam Orb of Dominance (50/50): Removes +1 Curse and upgrades Attack Crit to 'of the Elevated Hunt' (Attacks have +(1.6–2.0)% to Critical Strike Chance).\n\
3. Verify: Hold Alt to confirm 'of the Elevated Hunt' is the ONLY Hunter modifier remaining on your Conquest Lamellar, then click '✓ Verify & Next (F7)'. If Orb of Dominance missed, click '↺ Re-Roll Target' or '↺ Start Over'.".into(),
                    tip: Some("If Orb of Dominance elevates +1 Curse instead of Attack Crit, sell that Elevated +1 Curse base for high profit to fund the next attempt!".into()),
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
                    detail: "• If ≥1 Prefix is OPEN: click 'Mark Completed & Verify' immediately to proceed.\n• If 3P/2S (prefixes full, 3rd suffix open): Use Beastcraft Farric Wolf Alpha (Remove random Prefix, add random Suffix) — 100% risk-free!\n• Only if 6/6 mods: Use 1× Orb of Annulment (4-in-6 safe).".into(),
                    tip: Some("Never Annul a 3P/2S merge — Farric Wolf Alpha is 100% deterministic!".into()),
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
                    detail: "• Bench-craft 'Suffixes Cannot Be Changed' (2 Divines).\n• Use Horticrafting Station → 'Reforge Caster' (150 Yellow Lifeforce) to guarantee 'You can apply an additional Curse' while keeping both elevated suffixes.".into(),
                    tip: Some("If Reforge Caster fills all 3 prefixes, accept +1 Curse as-is — never risk an Annul on both elevated suffixes.".into()),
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
                    detail: "• Optional: Craft 'Prefixes Cannot Be Changed' and Divine Attack Crit to 1.9–2.0%, then replace with final +(70–85) Life / Defence bench craft.\n• 6-Link via Black Morrigan + Craicic Sand Spitter Beastcraft to preserve all white sockets.".into(),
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
            is_builtin: true,
        },
        // 3. +2 All / Elemental Skill Gems Amulet
        CraftingGuide {
            id: "guide_plus2_amulet".into(),
            title: "+2 Skill Gems Amulet (Deterministic Harvest)".into(),
            category: GuideCategory::Endgame,
            summary: "Deterministic +1 to Level of all Skill Gems + +1 Elemental/Physical/Chaos Skill Gems amulet via Alt spam and Harvest Add/Remove.".into(),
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
                    title: "Alt + Aug Spam for +1 to Level of all Skill Gems".into(),
                    detail: "Auto-rolls an ilvl 82+ uninfluenced amulet via RecipeEngine (Shift-click Alt+Aug) until '+1 to Level of all Skill Gems' hits (~1,400–1,900 Alts avg).".into(),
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
                                "+1 to Level of all Skill Gems",
                                r"\+1 to Level of all Skill Gems",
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
                    automation: Some(WorkflowStepKind::ManualWait {
                        slot: ItemSlot::Target,
                        kind: ManualStepKind::Harvest,
                        verify: Some(ItemCheckSpec {
                            rarity: vec!["Rare".into()],
                            required_mods: vec![
                                ModCheck::simple(
                                    "+1 to Level of all Skill Gems",
                                    r"\+1 to Level of all Skill Gems",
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
                        button_label: "→ Load in Mods (70% Effect)".into(),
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
                    detail: "• ilvl 75: Hunter Tailwind boots, basic influenced mods\n• ilvl 82: +1 to Level of all Skill Gems (Amulet), T1 Mana/Flat Ele\n• ilvl 83: T1 % Phys (Merciless) & T1 Hybrid Phys (Dictator's) on weapons\n• ilvl 84: 35% Effect Cluster Jewels, T1 Elemental Resistances (46–48%), T1 Flask Armour/Evasion\n• ilvl 85: T1 Spell Suppression, T1 Flask MS & Curse Reduction, T1 Chaos Res (31–35% on some slots)\n• ilvl 86: T1 Movement Speed (35% Boots), T1 Flat/Percent Energy Shield, T1 Life (Body Armour), +2 Arrows (Bow)".into(),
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
        assert!(loaded.all_guides().iter().any(|g| g.matches_query("rf helmet")));

        let mut loaded = loaded;
        loaded.reset_guide("guide_plus2_amulet");
        assert!(!loaded.is_step_done("guide_plus2_amulet", 0));
        assert!(loaded.delete_custom_guide(&cid));
        assert!(loaded.custom_guides.is_empty());

        let _ = fs::remove_file(&path);
    }
}
