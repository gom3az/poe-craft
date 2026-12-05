//! Declarative JSON crafting recipe schema, loader, and decision evaluator.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::Path;

use regex::Regex;
use serde_json::{Value, json};

use crate::matcher::{
    MatchMode, compile_regex, extract_target_text, parse_chromatic_spec, parse_fusing_spec,
};
use crate::mod_db::ModDb;
use crate::parser::{ModKind, ParsedItem, ParsedMod};
use crate::recipe_builder::BuilderSpec;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyMode {
    Auto,
    Standard,
    Advanced,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatcherKind {
    Any,
    Prefix,
    Suffix,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecisionKind {
    Use,
    StopHit,
    StopError,
}

#[derive(Debug, Clone)]
pub struct MatcherSpec {
    pub name: String,
    pub regex: String,
    pub mode: MatchMode,
    pub kind: MatcherKind,
    pub max_tier: Option<u32>,
    pub include_fractured: bool,
    pub include_crafted: bool,
    pub case_sensitive: bool,
    compiled_static: Option<Regex>,
    compiled_sublines: Vec<Regex>,
}

impl MatcherSpec {
    pub fn uses_target(&self) -> bool {
        self.regex.contains("{{target}}")
    }

    pub fn needs_advanced(&self) -> bool {
        self.mode == MatchMode::Advanced || self.kind != MatcherKind::Any || self.max_tier.is_some()
    }
}

#[derive(Debug, Clone)]
pub struct MinMatchesSpec {
    pub names: Vec<String>,
    pub count: usize,
}

#[derive(Debug, Clone, Default)]
pub struct RuleCondition {
    pub rarity: Vec<String>,
    pub not_rarity: Vec<String>,
    pub min_mods: Option<usize>,
    pub max_mods: Option<usize>,
    pub min_explicit_mods: Option<usize>,
    pub max_explicit_mods: Option<usize>,
    pub min_prefixes: Option<usize>,
    pub max_prefixes: Option<usize>,
    pub min_suffixes: Option<usize>,
    pub max_suffixes: Option<usize>,
    pub min_open_prefixes: Option<usize>,
    pub min_open_suffixes: Option<usize>,
    pub min_open_affixes: Option<usize>,
    pub matches: Vec<String>,
    pub matches_any: Vec<String>,
    pub not_matches: Vec<String>,
    pub min_matches: Option<MinMatchesSpec>,
    pub all_groups: Vec<MinMatchesSpec>,
    pub min_sockets: Option<usize>,
    pub max_sockets: Option<usize>,
    pub links: Option<String>,
    pub colors: Option<String>,
    pub min_dps: Option<f64>,
    pub min_pdps: Option<f64>,
    pub min_edps: Option<f64>,
    pub min_aps: Option<f64>,
    pub min_crit: Option<f64>,
    pub has_influence: Vec<String>,
    pub not_influence: Vec<String>,
    pub uninfluenced: Option<bool>,
    pub min_ilvl: Option<u32>,
    pub has_crafted_mod: Option<bool>,
    pub max_influence_mods: Option<(String, usize)>,
    pub min_influence_mods: Option<(String, usize)>,
}

impl RuleCondition {
    pub fn uses_target(&self) -> bool {
        self.links
            .as_deref()
            .is_some_and(|s| s.contains("{{target}}"))
            || self
                .colors
                .as_deref()
                .is_some_and(|s| s.contains("{{target}}"))
    }

    pub fn needs_advanced(&self) -> bool {
        self.min_prefixes.is_some()
            || self.max_prefixes.is_some()
            || self.min_suffixes.is_some()
            || self.max_suffixes.is_some()
            || self.min_open_prefixes.is_some()
            || self.min_open_suffixes.is_some()
            || self.min_open_affixes.is_some()
            || self.max_influence_mods.is_some()
            || self.min_influence_mods.is_some()
    }
}

#[derive(Debug, Clone)]
pub struct RecipeRule {
    pub name: String,
    pub cond: RuleCondition,
    pub action: String,
}

#[derive(Debug, Clone)]
pub struct Recipe {
    pub id: String,
    pub name: String,
    pub description: String,
    pub copy_mode: CopyMode,
    pub default_target: String,
    pub orbs: Vec<String>,
    pub limits: BTreeMap<String, usize>,
    pub matchers: BTreeMap<String, MatcherSpec>,
    pub rules: Vec<RecipeRule>,
    pub builder_spec: Option<BuilderSpec>,
    pub is_builtin: bool,
}

impl Recipe {
    pub fn uses_target(&self) -> bool {
        self.matchers.values().any(MatcherSpec::uses_target)
            || self.rules.iter().any(|r| r.cond.uses_target())
    }

    pub fn needs_advanced_copy(&self) -> bool {
        match self.copy_mode {
            CopyMode::Advanced => true,
            CopyMode::Standard => false,
            CopyMode::Auto => {
                self.matchers.values().any(MatcherSpec::needs_advanced)
                    || self.rules.iter().any(|r| r.cond.needs_advanced())
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct RecipeDecision {
    pub kind: DecisionKind,
    pub rule_name: String,
    pub orb: Option<String>,
    pub message: String,
    pub matched_names: Vec<String>,
}

fn as_str_vec(val: Option<&Value>, field: &str) -> Result<Vec<String>, String> {
    let Some(v) = val else {
        return Ok(Vec::new());
    };
    if v.is_null() {
        return Ok(Vec::new());
    }
    if let Some(s) = v.as_str() {
        return Ok(vec![s.to_string()]);
    }
    if let Some(arr) = v.as_array() {
        let mut out = Vec::with_capacity(arr.len());
        for item in arr {
            let Some(s) = item.as_str() else {
                return Err(format!(
                    "Field '{field}' must be a string or list of strings"
                ));
            };
            out.push(s.to_string());
        }
        return Ok(out);
    }
    Err(format!(
        "Field '{field}' must be a string or list of strings"
    ))
}

fn as_opt_usize(val: Option<&Value>, field: &str) -> Result<Option<usize>, String> {
    let Some(v) = val else {
        return Ok(None);
    };
    if v.is_null() {
        return Ok(None);
    }
    if v.is_boolean() {
        return Err(format!("Field '{field}' must be an integer"));
    }
    v.as_u64()
        .map(|n| Some(n as usize))
        .ok_or_else(|| format!("Field '{field}' must be a non-negative integer"))
}

fn as_opt_f64(val: Option<&Value>, field: &str) -> Result<Option<f64>, String> {
    let Some(v) = val else {
        return Ok(None);
    };
    if v.is_null() {
        return Ok(None);
    }
    if v.is_boolean() {
        return Err(format!("Field '{field}' must be a number"));
    }
    v.as_f64()
        .map(Some)
        .ok_or_else(|| format!("Field '{field}' must be a number"))
}

fn parse_inf_mod_bound(
    val: Option<&Value>,
    field: &str,
) -> Result<Option<(String, usize)>, String> {
    let Some(v) = val else {
        return Ok(None);
    };
    if v.is_null() {
        return Ok(None);
    }
    let obj = v
        .as_object()
        .ok_or_else(|| format!("Field '{field}' must be an object {{influence, count}}"))?;
    let inf = obj
        .get("influence")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("Field '{field}.influence' must be a non-empty string"))?;
    let cnt = as_opt_usize(obj.get("count"), &format!("{field}.count"))?
        .ok_or_else(|| format!("Field '{field}.count' must be a non-negative integer"))?;
    Ok(Some((inf, cnt)))
}

pub fn parse_recipe_value(raw: &Value) -> Result<Recipe, String> {
    let obj = raw
        .as_object()
        .ok_or_else(|| "Recipe entry must be a JSON object".to_string())?;

    let rid = obj
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let name = obj
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or(&rid)
        .trim()
        .to_string();
    if rid.is_empty() || name.is_empty() {
        return Err("Recipe must specify non-empty 'id' and 'name'".into());
    }

    let copy_mode = match obj
        .get("copy_mode")
        .and_then(Value::as_str)
        .unwrap_or("auto")
    {
        "auto" => CopyMode::Auto,
        "standard" => CopyMode::Standard,
        "advanced" => CopyMode::Advanced,
        other => return Err(format!("Recipe '{rid}': invalid copy_mode {other:?}")),
    };

    let mut matchers = BTreeMap::new();
    if let Some(mval) = obj.get("matchers")
        && !mval.is_null()
    {
        let mobj = mval
            .as_object()
            .ok_or_else(|| format!("Recipe '{rid}': 'matchers' must be an object"))?;
        for (mname, mv) in mobj {
            let mo = mv
                .as_object()
                .ok_or_else(|| format!("Recipe '{rid}': matcher '{mname}' must be an object"))?;
            let regex_s = mo
                .get("regex")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if regex_s.is_empty() {
                return Err(format!(
                    "Recipe '{rid}': matcher '{mname}' requires 'regex'"
                ));
            }
            let mode_s = mo.get("mode").and_then(Value::as_str).unwrap_or("mods");
            let mode = MatchMode::parse(mode_s).ok_or_else(|| {
                format!("Recipe '{rid}': matcher '{mname}' invalid mode {mode_s:?}")
            })?;
            let kind = match mo.get("kind").and_then(Value::as_str).unwrap_or("any") {
                "any" => MatcherKind::Any,
                "prefix" => MatcherKind::Prefix,
                "suffix" => MatcherKind::Suffix,
                other => {
                    return Err(format!(
                        "Recipe '{rid}': matcher '{mname}' invalid kind {other:?}"
                    ));
                }
            };
            let max_tier = as_opt_usize(mo.get("max_tier"), &format!("matchers.{mname}.max_tier"))?
                .map(|n| n as u32);
            let case_sensitive = mo
                .get("case_sensitive")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let compiled_static =
                if !regex_s.contains("{{target}}") {
                    Some(compile_regex(&regex_s, case_sensitive).map_err(|e| {
                        format!("Recipe '{rid}': matcher '{mname}' invalid regex: {e}")
                    })?)
                } else {
                    None
                };
            // Pre-compile per-line regexes for multi-line hybrid mods (e.g. Shaper/Elder
            // "Socketed Gems are Supported by Level # ..." + secondary stat) so matching works
            // regardless of which order PoE renders the mod's lines.
            let compiled_sublines: Vec<Regex> = if !regex_s.contains("{{target}}")
                && mode != MatchMode::Advanced
                && !regex_s.starts_with(r"\A")
                && regex_s.contains(r"\n")
            {
                let parts: Vec<&str> = regex_s.split(r"\n").filter(|p| !p.is_empty()).collect();
                if parts.len() >= 2 {
                    let compiled: Vec<Regex> = parts
                        .iter()
                        .filter_map(|p| compile_regex(p, case_sensitive).ok())
                        .collect();
                    if compiled.len() == parts.len() {
                        compiled
                    } else {
                        Vec::new()
                    }
                } else {
                    Vec::new()
                }
            } else {
                Vec::new()
            };

            matchers.insert(
                mname.clone(),
                MatcherSpec {
                    name: mname.clone(),
                    regex: regex_s,
                    mode,
                    kind,
                    max_tier,
                    include_fractured: mo
                        .get("include_fractured")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    include_crafted: mo
                        .get("include_crafted")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    case_sensitive,
                    compiled_static,
                    compiled_sublines,
                },
            );
        }
    }

    let raw_rules = obj
        .get("rules")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
        .ok_or_else(|| format!("Recipe '{rid}': 'rules' must be a non-empty list"))?;

    let mut rules = Vec::with_capacity(raw_rules.len());
    let mut inferred_orbs = Vec::new();
    for (idx, rval) in raw_rules.iter().enumerate() {
        let ro = rval
            .as_object()
            .ok_or_else(|| format!("Recipe '{rid}': rule #{} must be an object", idx + 1))?;
        let rname = ro
            .get("name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .unwrap_or_else(|| format!("Rule {}", idx + 1));
        let mut action = ro
            .get("do")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if action.is_empty() {
            return Err(format!(
                "Recipe '{rid}': rule '{rname}' missing 'do' action"
            ));
        }
        if let Some(rest) = action.strip_prefix("use:") {
            let orb = rest.trim().to_ascii_lowercase();
            if orb.is_empty() {
                return Err(format!(
                    "Recipe '{rid}': rule '{rname}' has empty orb in 'use:'"
                ));
            }
            action = format!("use:{orb}");
            if !inferred_orbs.contains(&orb) {
                inferred_orbs.push(orb);
            }
        } else if action != "stop_hit"
            && !action.starts_with("stop_hit:")
            && !action.starts_with("stop_error:")
        {
            return Err(format!(
                "Recipe '{rid}': rule '{rname}' invalid action {action:?} (expected 'use:<orb>', 'stop_hit', or 'stop_error:<msg>')"
            ));
        }

        let empty_map = serde_json::Map::new();
        let co = match ro.get("if") {
            None | Some(Value::Null) => &empty_map,
            Some(Value::Object(m)) => m,
            _ => {
                return Err(format!(
                    "Recipe '{rid}': rule '{rname}' 'if' must be an object"
                ));
            }
        };

        let min_matches = if let Some(mmv) = co.get("min_matches") {
            if mmv.is_null() {
                None
            } else {
                let mmo = mmv.as_object().ok_or_else(|| {
                    format!("Recipe '{rid}': rule '{rname}' 'min_matches' must be an object")
                })?;
                let from = as_str_vec(mmo.get("from"), "min_matches.from")?;
                let count = as_opt_usize(mmo.get("count"), "min_matches.count")?;
                let Some(cnt) = count.filter(|&c| c >= 1) else {
                    return Err(format!(
                        "Recipe '{rid}': rule '{rname}' invalid 'min_matches'"
                    ));
                };
                if from.is_empty() {
                    return Err(format!(
                        "Recipe '{rid}': rule '{rname}' invalid 'min_matches'"
                    ));
                }
                Some(MinMatchesSpec {
                    names: from,
                    count: cnt,
                })
            }
        } else {
            None
        };

        let mut all_groups = Vec::new();
        if let Some(agv) = co.get("all_groups")
            && !agv.is_null()
        {
            let arr = agv.as_array().ok_or_else(|| {
                format!("Recipe '{rid}': rule '{rname}' 'all_groups' must be a list")
            })?;
            for gv in arr {
                let go = gv.as_object().ok_or_else(|| {
                    format!(
                        "Recipe '{rid}': rule '{rname}' each 'all_groups' entry must be an object"
                    )
                })?;
                let from = as_str_vec(go.get("from"), "all_groups.from")?;
                let cnt = as_opt_usize(go.get("count"), "all_groups.count")?.unwrap_or(1);
                if from.is_empty() || cnt == 0 {
                    return Err(format!(
                        "Recipe '{rid}': rule '{rname}' invalid 'all_groups' entry"
                    ));
                }
                all_groups.push(MinMatchesSpec {
                    names: from,
                    count: cnt,
                });
            }
        }

        let cond = RuleCondition {
            rarity: as_str_vec(co.get("rarity"), "rarity")?,
            not_rarity: as_str_vec(co.get("not_rarity"), "not_rarity")?,
            min_mods: as_opt_usize(co.get("min_mods"), "min_mods")?,
            max_mods: as_opt_usize(co.get("max_mods"), "max_mods")?,
            min_explicit_mods: as_opt_usize(co.get("min_explicit_mods"), "min_explicit_mods")?,
            max_explicit_mods: as_opt_usize(co.get("max_explicit_mods"), "max_explicit_mods")?,
            min_prefixes: as_opt_usize(co.get("min_prefixes"), "min_prefixes")?,
            max_prefixes: as_opt_usize(co.get("max_prefixes"), "max_prefixes")?,
            min_suffixes: as_opt_usize(co.get("min_suffixes"), "min_suffixes")?,
            max_suffixes: as_opt_usize(co.get("max_suffixes"), "max_suffixes")?,
            min_open_prefixes: as_opt_usize(co.get("min_open_prefixes"), "min_open_prefixes")?,
            min_open_suffixes: as_opt_usize(co.get("min_open_suffixes"), "min_open_suffixes")?,
            min_open_affixes: as_opt_usize(co.get("min_open_affixes"), "min_open_affixes")?,
            matches: as_str_vec(co.get("matches"), "matches")?,
            matches_any: as_str_vec(co.get("matches_any"), "matches_any")?,
            not_matches: as_str_vec(co.get("not_matches"), "not_matches")?,
            min_matches,
            all_groups,
            min_sockets: as_opt_usize(co.get("min_sockets"), "min_sockets")?,
            max_sockets: as_opt_usize(co.get("max_sockets"), "max_sockets")?,
            links: co.get("links").and_then(Value::as_str).map(String::from),
            colors: co.get("colors").and_then(Value::as_str).map(String::from),
            min_dps: as_opt_f64(co.get("min_dps"), "min_dps")?,
            min_pdps: as_opt_f64(co.get("min_pdps"), "min_pdps")?,
            min_edps: as_opt_f64(co.get("min_edps"), "min_edps")?,
            min_aps: as_opt_f64(co.get("min_aps"), "min_aps")?,
            min_crit: as_opt_f64(co.get("min_crit"), "min_crit")?,
            has_influence: as_str_vec(co.get("has_influence"), "has_influence")?,
            not_influence: as_str_vec(co.get("not_influence"), "not_influence")?,
            uninfluenced: co.get("uninfluenced").and_then(Value::as_bool),
            min_ilvl: as_opt_usize(co.get("min_ilvl"), "min_ilvl")?.map(|n| n as u32),
            has_crafted_mod: co.get("has_crafted_mod").and_then(Value::as_bool),
            max_influence_mods: parse_inf_mod_bound(
                co.get("max_influence_mods"),
                "max_influence_mods",
            )?,
            min_influence_mods: parse_inf_mod_bound(
                co.get("min_influence_mods"),
                "min_influence_mods",
            )?,
        };

        for mref in cond
            .matches
            .iter()
            .chain(cond.matches_any.iter())
            .chain(cond.not_matches.iter())
            .chain(cond.min_matches.iter().flat_map(|mm| mm.names.iter()))
            .chain(cond.all_groups.iter().flat_map(|g| g.names.iter()))
        {
            if !matchers.contains_key(mref) {
                return Err(format!(
                    "Recipe '{rid}': rule '{rname}' references unknown matcher '{mref}'"
                ));
            }
        }

        if let Some(ref l) = cond.links
            && !l.contains("{{target}}")
        {
            parse_fusing_spec(l)
                .map_err(|e| format!("Recipe '{rid}': rule '{rname}' invalid links: {e}"))?;
        }
        if let Some(ref c) = cond.colors
            && !c.contains("{{target}}")
        {
            parse_chromatic_spec(c)
                .map_err(|e| format!("Recipe '{rid}': rule '{rname}' invalid colors: {e}"))?;
        }

        rules.push(RecipeRule {
            name: rname,
            cond,
            action,
        });
    }

    let mut orbs = Vec::new();
    for o in as_str_vec(obj.get("orbs"), "orbs")? {
        let low = o.trim().to_ascii_lowercase();
        if !low.is_empty() && !orbs.contains(&low) {
            orbs.push(low);
        }
    }
    for o in inferred_orbs {
        if !orbs.contains(&o) {
            orbs.push(o);
        }
    }

    let mut limits = BTreeMap::new();
    if let Some(lval) = obj.get("limits")
        && !lval.is_null()
    {
        let lo = lval
            .as_object()
            .ok_or_else(|| format!("Recipe '{rid}': 'limits' must be an object"))?;
        for (ok, ov) in lo {
            if let Some(lim) = as_opt_usize(Some(ov), &format!("limits.{ok}"))?
                && lim > 0
            {
                limits.insert(ok.trim().to_ascii_lowercase(), lim);
            }
        }
    }

    let builder_spec = obj
        .get("builder")
        .and_then(|v| serde_json::from_value::<BuilderSpec>(v.clone()).ok());
    let is_builtin = false;

    Ok(Recipe {
        id: rid,
        name,
        description: obj
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string(),
        copy_mode,
        default_target: obj
            .get("default_target")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string(),
        orbs,
        limits,
        matchers,
        rules,
        builder_spec,
        is_builtin,
    })
}

pub fn is_builtin_recipe_id(id: &str) -> bool {
    matches!(
        id,
        "alt_aug"
            | "alt_aug_regal"
            | "alt_aug_regal_annul"
            | "socket_pipeline"
            | "chance_scour"
            | "maelstrom_staff_dps"
            | "maelstrom_staff_alt_regal"
            | "warstaff_t1_phys"
    )
}

pub fn validate_recipe_target(recipe: &Recipe, target: &str) -> Option<String> {
    if !recipe.uses_target() {
        return None;
    }
    let t = target.trim();
    if t.is_empty() {
        return Some("Target cannot be empty for this recipe".into());
    }
    for m in recipe.matchers.values() {
        if m.uses_target() {
            let pat = m.regex.replace("{{target}}", t);
            if let Err(e) = compile_regex(&pat, m.case_sensitive) {
                return Some(format!("Invalid regex in matcher '{}': {e}", m.name));
            }
        }
    }
    for r in &recipe.rules {
        if let Some(ref l) = r.cond.links
            && l.contains("{{target}}")
            && let Err(e) = parse_fusing_spec(&l.replace("{{target}}", t))
        {
            return Some(format!("Invalid link target: {e}"));
        }
        if let Some(ref c) = r.cond.colors
            && c.contains("{{target}}")
            && let Err(e) = parse_chromatic_spec(&c.replace("{{target}}", t))
        {
            return Some(format!("Invalid chromatic target: {e}"));
        }
    }
    None
}

fn mod_matches_spec(m: &ParsedMod, spec: &MatcherSpec, rx: &Regex) -> bool {
    if m.is_fractured && !spec.include_fractured {
        return false;
    }
    if m.is_crafted && !spec.include_crafted {
        return false;
    }
    match spec.kind {
        MatcherKind::Any => {}
        MatcherKind::Prefix if m.kind != ModKind::Prefix => return false,
        MatcherKind::Suffix if m.kind != ModKind::Suffix => return false,
        _ => {}
    }
    let is_elev_mod = m.is_elevated();
    if let Some(max_t) = spec.max_tier {
        let eff_tier = match m.tier {
            Some(t) => Some(t),
            // Elevated mods without explicit `(Tier: 0)` header still carry "Elevated ..." / "... of Elevation".
            None if is_elev_mod => Some(0),
            // In PoE `Ctrl+Alt+C`, single-tier mods (including 223 influenced mods such as
            // Tailwind, Elusive, +1 Socketed Gems, Additional Curse) omit `(Tier: 1)` even
            // though PoE printed the `{ Prefix/Suffix Modifier "..." }` header.
            None if m.kind != ModKind::Other => Some(1),
            None => None,
        };
        match eff_tier {
            Some(t) if t <= max_t => {}
            _ => return false,
        }
    }
    let clean_lines: Vec<String> = m
        .lines
        .iter()
        .map(|ln| crate::parser::clean_mod_line_for_matching(ln))
        .filter(|ln| !ln.is_empty())
        .collect();
    let text = clean_lines.join("\n");
    let haystack = if spec.mode == MatchMode::Advanced && !m.name.is_empty() {
        let tier_s = m
            .tier
            .map(|t| t.to_string())
            .unwrap_or_else(|| "None".into());
        format!("{} {} (Tier: {tier_s})\n{text}", m.kind.as_str(), m.name)
    } else {
        text
    };
    if rx.is_match(&haystack) {
        return true;
    }
    // Elevated T0 mods frequently append a second Maven bonus line onto a single-line base mod
    // (e.g. Redeemer Onslaught + Speed while you have Onslaught). Allow single-line regexes to
    // match any line of an Elevated mod without weakening normal hybrid-mod disambiguation.
    if is_elev_mod
        && spec.compiled_sublines.is_empty()
        && clean_lines.len() > 1
        && clean_lines.iter().any(|ln| rx.is_match(ln))
    {
        return true;
    }
    if !spec.compiled_sublines.is_empty() && clean_lines.len() >= spec.compiled_sublines.len() {
        let mut used = vec![false; clean_lines.len()];
        return spec.compiled_sublines.iter().all(|sub_rx| {
            if let Some(pos) = clean_lines
                .iter()
                .enumerate()
                .position(|(i, ln)| !used[i] && sub_rx.is_match(ln))
            {
                used[pos] = true;
                true
            } else {
                false
            }
        });
    }
    false
}

fn evaluate_matcher(item: &ParsedItem, spec: &MatcherSpec, target: &str) -> bool {
    let owned_rx;
    let rx = if let Some(ref static_rx) = spec.compiled_static {
        static_rx
    } else {
        let pat = spec.regex.replace("{{target}}", target);
        match compile_regex(&pat, spec.case_sensitive) {
            Ok(r) => {
                owned_rx = r;
                &owned_rx
            }
            Err(_) => return false,
        }
    };

    if spec.kind != MatcherKind::Any || spec.max_tier.is_some() {
        return item.mods.iter().any(|m| mod_matches_spec(m, spec, rx));
    }

    let text = extract_target_text(
        item,
        spec.mode,
        spec.include_fractured,
        spec.include_crafted,
    );
    rx.is_match(&text)
}

fn condition_holds(
    item: &ParsedItem,
    cond: &RuleCondition,
    matcher_results: &HashMap<String, bool>,
    target: &str,
    mod_db: Option<&ModDb>,
) -> bool {
    let rar = item.rarity.as_deref().unwrap_or("");
    if !cond.rarity.is_empty() && !cond.rarity.iter().any(|r| r.eq_ignore_ascii_case(rar)) {
        return false;
    }
    if !cond.not_rarity.is_empty() && cond.not_rarity.iter().any(|r| r.eq_ignore_ascii_case(rar)) {
        return false;
    }

    if cond.min_mods.is_some_and(|n| item.mod_count() < n) {
        return false;
    }
    if cond.max_mods.is_some_and(|n| item.mod_count() > n) {
        return false;
    }
    if cond
        .min_explicit_mods
        .is_some_and(|n| item.explicit_mod_count() < n)
    {
        return false;
    }
    if cond
        .max_explicit_mods
        .is_some_and(|n| item.explicit_mod_count() > n)
    {
        return false;
    }

    if cond.min_prefixes.is_some_and(|n| item.prefix_count() < n) {
        return false;
    }
    if cond.max_prefixes.is_some_and(|n| item.prefix_count() > n) {
        return false;
    }
    if cond.min_suffixes.is_some_and(|n| item.suffix_count() < n) {
        return false;
    }
    if cond.max_suffixes.is_some_and(|n| item.suffix_count() > n) {
        return false;
    }

    if cond
        .min_open_prefixes
        .is_some_and(|n| item.open_prefixes() < n)
    {
        return false;
    }
    if cond
        .min_open_suffixes
        .is_some_and(|n| item.open_suffixes() < n)
    {
        return false;
    }
    if cond
        .min_open_affixes
        .is_some_and(|n| item.open_affixes() < n)
    {
        return false;
    }

    if !cond.matches.is_empty()
        && !cond
            .matches
            .iter()
            .all(|n| matcher_results.get(n).copied().unwrap_or(false))
    {
        return false;
    }
    if !cond.matches_any.is_empty()
        && !cond
            .matches_any
            .iter()
            .any(|n| matcher_results.get(n).copied().unwrap_or(false))
    {
        return false;
    }
    if !cond.not_matches.is_empty()
        && cond
            .not_matches
            .iter()
            .any(|n| matcher_results.get(n).copied().unwrap_or(false))
    {
        return false;
    }
    if let Some(ref mm) = cond.min_matches {
        let hits = mm
            .names
            .iter()
            .filter(|n| matcher_results.get(*n).copied().unwrap_or(false))
            .count();
        if hits < mm.count {
            return false;
        }
    }
    for grp in &cond.all_groups {
        let hits = grp
            .names
            .iter()
            .filter(|n| matcher_results.get(*n).copied().unwrap_or(false))
            .count();
        if hits < grp.count {
            return false;
        }
    }

    if cond.min_sockets.is_some_and(|n| item.socket_count() < n) {
        return false;
    }
    if cond.max_sockets.is_some_and(|n| item.socket_count() > n) {
        return false;
    }

    if let Some(ref links) = cond.links {
        let link_spec = links.replace("{{target}}", target);
        let Ok(alts) = parse_fusing_spec(&link_spec) else {
            return false;
        };
        let avail = item.link_sizes();
        let link_ok = item.max_link() >= 6
            || alts.iter().any(|reqs| {
                avail.len() >= reqs.len() && reqs.iter().enumerate().all(|(i, &r)| avail[i] >= r)
            });
        if !link_ok {
            return false;
        }
    }

    if let Some(ref colors) = cond.colors {
        let col_spec = colors.replace("{{target}}", target);
        let Ok(alts) = parse_chromatic_spec(&col_spec) else {
            return false;
        };
        let counts = item.socket_counts();
        let col_ok = alts.iter().any(|alt| {
            alt.iter()
                .all(|(col, &need)| counts.get(col).copied().unwrap_or(0) >= need)
        });
        if !col_ok {
            return false;
        }
    }

    if cond.min_dps.is_some_and(|n| item.dps() < n) {
        return false;
    }
    if cond.min_pdps.is_some_and(|n| item.pdps() < n) {
        return false;
    }
    if cond.min_edps.is_some_and(|n| item.edps() < n) {
        return false;
    }
    if cond.min_aps.is_some_and(|n| item.attacks_per_second < n) {
        return false;
    }
    if cond.min_crit.is_some_and(|n| item.crit_chance < n) {
        return false;
    }

    if !cond.has_influence.is_empty()
        && !cond.has_influence.iter().all(|inf| item.has_influence(inf))
    {
        return false;
    }
    if !cond.not_influence.is_empty()
        && cond.not_influence.iter().any(|inf| item.has_influence(inf))
    {
        return false;
    }
    if let Some(want_uninf) = cond.uninfluenced
        && item.is_uninfluenced() != want_uninf
    {
        return false;
    }
    if let Some(min_ilvl) = cond.min_ilvl
        && item.item_level.is_none_or(|il| il < min_ilvl)
    {
        return false;
    }
    if let Some(want_crafted) = cond.has_crafted_mod
        && item.has_crafted_mod() != want_crafted
    {
        return false;
    }
    if let Some((ref inf, max_cnt)) = cond.max_influence_mods
        && let Some(db) = mod_db
        && db.count_influence_mods(item, inf) > max_cnt
    {
        return false;
    }
    if let Some((ref inf, min_cnt)) = cond.min_influence_mods
        && let Some(db) = mod_db
        && db.count_influence_mods(item, inf) < min_cnt
    {
        return false;
    }

    true
}

pub fn decide_next_action(item: &ParsedItem, recipe: &Recipe, target: &str) -> RecipeDecision {
    decide_next_action_with_db(item, recipe, target, None)
}

/// False-negative-free text pre-screen for a plain (`!item.is_advanced`) tooltip:
/// returns `true` if ANY recipe matcher's regex matches ANY mod line (ignoring Prefix/Suffix
/// `kind` and `max_tier`), so `RecipeEngine` knows it MUST release Shift and re-copy with pure
/// `Ctrl+Alt+C` before deciding!
pub fn any_matcher_text_matches(item: &ParsedItem, recipe: &Recipe, target: &str) -> bool {
    let eff_target = if target.trim().is_empty() {
        recipe.default_target.as_str()
    } else {
        target.trim()
    };
    for spec in recipe.matchers.values() {
        let owned_rx;
        let rx = if let Some(ref static_rx) = spec.compiled_static {
            static_rx
        } else {
            let pat = spec.regex.replace("{{target}}", eff_target);
            match compile_regex(&pat, spec.case_sensitive) {
                Ok(r) => {
                    owned_rx = r;
                    &owned_rx
                }
                Err(_) => continue,
            }
        };

        let text = extract_target_text(
            item,
            if spec.mode == MatchMode::Advanced {
                MatchMode::Mods
            } else {
                spec.mode
            },
            spec.include_fractured,
            spec.include_crafted,
        );
        if rx.is_match(&text) {
            return true;
        }
        let mut all_item_lines: Vec<String> = Vec::new();
        for m in &item.mods {
            if m.is_fractured && !spec.include_fractured {
                continue;
            }
            if m.is_crafted && !spec.include_crafted {
                continue;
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
            all_item_lines.extend(clean_lines);
        }
        // On plain `Ctrl+C` copies (e.g. while Shift is held), multi-line hybrid / Elevated mods
        // split into separate 1-line `ParsedMod` entries. Check compiled_sublines across ALL
        // cleaned item lines so Shift-fast skip never rolls over a multi-line hit!
        if !spec.compiled_sublines.is_empty()
            && spec
                .compiled_sublines
                .iter()
                .all(|sub_rx| all_item_lines.iter().any(|ln| sub_rx.is_match(ln)))
        {
            return true;
        }
    }
    false
}

/// Returns `true` ONLY when a plain (`!item.is_advanced`) tooltip obtained while holding Shift
/// is 100% provably a junk roll that should keep Shift held and fire the next `held_orb` click
/// (never risking an overroll on Tailwind / target mods / 1-mod Aug / DPS / sockets).
pub fn can_fast_skip_non_advanced(
    item: &ParsedItem,
    recipe: &Recipe,
    target: &str,
    held_orb: &str,
) -> bool {
    if any_matcher_text_matches(item, recipe, target) {
        return false;
    }
    // Never skip advanced check if any rule inspects DPS/crit/APS/sockets/links/colors
    let has_non_mod_stop = recipe.rules.iter().any(|r| {
        r.cond.min_dps.is_some()
            || r.cond.min_pdps.is_some()
            || r.cond.min_edps.is_some()
            || r.cond.min_aps.is_some()
            || r.cond.min_crit.is_some()
            || r.cond.min_sockets.is_some()
            || r.cond.max_sockets.is_some()
            || r.cond.links.is_some()
            || r.cond.colors.is_some()
    });
    if has_non_mod_stop {
        return false;
    }
    match held_orb {
        "alt" => {
            if item.rarity.as_deref() != Some("Magic") {
                return false;
            }
            // If recipe uses Aug, 1-mod Magic items need exact Prefix/Suffix check for SmartAug
            if recipe.orbs.iter().any(|o| o == "aug") && item.mod_count() < 2 {
                return false;
            }
            // Only fast-skip if there is actually a Magic -> use:alt rule in the recipe
            recipe.rules.iter().any(|r| r.action == "use:alt")
        }
        "chaos" | "essence" => {
            if item.rarity.as_deref() != Some("Rare") {
                return false;
            }
            let act = format!("use:{held_orb}");
            recipe.rules.iter().any(|r| r.action == act)
        }
        _ => false,
    }
}

pub fn decide_next_action_with_db(
    item: &ParsedItem,
    recipe: &Recipe,
    target: &str,
    mod_db: Option<&ModDb>,
) -> RecipeDecision {
    let eff_target = if target.trim().is_empty() {
        recipe.default_target.as_str()
    } else {
        target.trim()
    };

    let mut matcher_results = HashMap::new();
    let mut matched_names = Vec::new();
    for (mname, spec) in &recipe.matchers {
        let hit = evaluate_matcher(item, spec, eff_target);
        matcher_results.insert(mname.clone(), hit);
        if hit {
            matched_names.push(mname.clone());
        }
    }

    for rule in &recipe.rules {
        if !condition_holds(item, &rule.cond, &matcher_results, eff_target, mod_db) {
            continue;
        }
        let act = rule.action.as_str();
        if act == "stop_hit" {
            return RecipeDecision {
                kind: DecisionKind::StopHit,
                rule_name: rule.name.clone(),
                orb: None,
                message: format!("Matched rule: {}", rule.name),
                matched_names,
            };
        }
        if let Some(rest) = act.strip_prefix("stop_hit:") {
            let msg = rest.trim();
            return RecipeDecision {
                kind: DecisionKind::StopHit,
                rule_name: rule.name.clone(),
                orb: None,
                message: if msg.is_empty() {
                    format!("Matched rule: {}", rule.name)
                } else {
                    msg.to_string()
                },
                matched_names,
            };
        }
        if let Some(rest) = act.strip_prefix("stop_error:") {
            let msg = rest.trim();
            return RecipeDecision {
                kind: DecisionKind::StopError,
                rule_name: rule.name.clone(),
                orb: None,
                message: if msg.is_empty() {
                    format!("Stopped at rule: {}", rule.name)
                } else {
                    msg.to_string()
                },
                matched_names,
            };
        }
        if let Some(rest) = act.strip_prefix("use:") {
            let orb = rest.trim().to_ascii_lowercase();
            return RecipeDecision {
                kind: DecisionKind::Use,
                rule_name: rule.name.clone(),
                orb: Some(orb.clone()),
                message: format!("{} → use:{orb}", rule.name),
                matched_names,
            };
        }
    }

    RecipeDecision {
        kind: DecisionKind::StopError,
        rule_name: "(no rule matched)".into(),
        orb: None,
        message: format!("No rule matched ({})", item.affix_summary()),
        matched_names,
    }
}

pub fn default_recipes_raw() -> Vec<Value> {
    vec![
        json!({
            "id": "alt_aug",
            "name": "Alt + Aug",
            "description": "Transmute Normal, auto-Aug 1-mod Magic items, Alt reroll until {{target}}",
            "copy_mode": "standard",
            "default_target": "^35% increased movement|^30% increased movement",
            "orbs": ["transmute", "alt", "aug"],
            "limits": {"alt": 500, "aug": 250, "transmute": 5},
            "matchers": {
                "goal": {"regex": "{{target}}", "mode": "mods"},
            },
            "rules": [
                {"name": "Hit goal", "if": {"matches": ["goal"]}, "do": "stop_hit:Matched target!"},
                {"name": "Transmute Normal", "if": {"rarity": "Normal"}, "do": "use:transmute"},
                {"name": "Aug 1-mod Magic", "if": {"rarity": "Magic", "max_mods": 1}, "do": "use:aug"},
                {"name": "Reroll with Alt", "if": {"rarity": "Magic"}, "do": "use:alt"},
                {"name": "Unexpected rarity", "if": {}, "do": "stop_error:Expected Normal or Magic item"},
            ],
        }),
        json!({
            "id": "alt_aug_regal",
            "name": "Alt + Aug + Regal",
            "description": "Alt+Aug for {{target}}, Regal to Rare, Scour+Transmute if Rare misses",
            "copy_mode": "advanced",
            "default_target": "increased Movement Speed|increased Effect",
            "orbs": ["transmute", "alt", "aug", "regal", "scour"],
            "limits": {"alt": 500, "aug": 200, "regal": 25, "scour": 25, "transmute": 25},
            "matchers": {
                "primary": {"regex": "{{target}}", "mode": "mods"},
                "secondary": {
                    "regex": "to maximum Life|to maximum Energy Shield|to .* Resistance",
                    "mode": "mods",
                },
            },
            "rules": [
                {
                    "name": "Jackpot Rare (primary + secondary)",
                    "if": {"rarity": "Rare", "matches": ["primary", "secondary"]},
                    "do": "stop_hit:Rare hit primary + secondary!",
                },
                {"name": "Rare missed -> Scour", "if": {"rarity": "Rare"}, "do": "use:scour"},
                {"name": "Normal -> Transmute", "if": {"rarity": "Normal"}, "do": "use:transmute"},
                {
                    "name": "Magic hit primary -> Regal",
                    "if": {"rarity": "Magic", "matches": ["primary"]},
                    "do": "use:regal",
                },
                {
                    "name": "Magic 1-mod -> Aug",
                    "if": {"rarity": "Magic", "max_mods": 1},
                    "do": "use:aug",
                },
                {"name": "Reroll Magic -> Alt", "if": {"rarity": "Magic"}, "do": "use:alt"},
            ],
        }),
        json!({
            "id": "alt_aug_regal_annul",
            "name": "Alt + Aug + Regal + Annul",
            "description": "Alt+Aug -> Regal; tries Annul on missed Rare keeping {{target}} before Scour",
            "copy_mode": "advanced",
            "default_target": "increased Movement Speed|increased Effect",
            "orbs": ["transmute", "alt", "aug", "regal", "annul", "scour"],
            "limits": {"alt": 500, "aug": 200, "regal": 25, "annul": 10, "scour": 25, "transmute": 25},
            "matchers": {
                "primary": {"regex": "{{target}}", "mode": "mods"},
                "secondary": {
                    "regex": "to maximum Life|to maximum Energy Shield|to .* Resistance",
                    "mode": "mods",
                },
            },
            "rules": [
                {
                    "name": "Jackpot Rare (primary + secondary)",
                    "if": {"rarity": "Rare", "matches": ["primary", "secondary"]},
                    "do": "stop_hit:Rare hit primary + secondary!",
                },
                {
                    "name": "Rare kept primary -> try Annul",
                    "if": {"rarity": "Rare", "matches": ["primary"], "min_explicit_mods": 2},
                    "do": "use:annul",
                },
                {"name": "Rare missed -> Scour", "if": {"rarity": "Rare"}, "do": "use:scour"},
                {"name": "Normal -> Transmute", "if": {"rarity": "Normal"}, "do": "use:transmute"},
                {
                    "name": "Magic hit primary -> Regal",
                    "if": {"rarity": "Magic", "matches": ["primary"]},
                    "do": "use:regal",
                },
                {
                    "name": "Magic 1-mod -> Aug",
                    "if": {"rarity": "Magic", "max_mods": 1},
                    "do": "use:aug",
                },
                {"name": "Reroll Magic -> Alt", "if": {"rarity": "Magic"}, "do": "use:alt"},
            ],
        }),
        json!({
            "id": "socket_pipeline",
            "name": "6S -> 6L -> Colors",
            "description": "Jeweller to 6S, Fusing to 6L, Chromatic to {{target}}",
            "copy_mode": "standard",
            "default_target": "4R 2G",
            "orbs": ["jeweller", "fusing", "chromatic"],
            "limits": {"jeweller": 500, "fusing": 1500, "chromatic": 300},
            "rules": [
                {
                    "name": "Done (6L + colors)",
                    "if": {"min_sockets": 6, "links": "6L", "colors": "{{target}}"},
                    "do": "stop_hit:6-linked with target colors!",
                },
                {
                    "name": "Roll socket colors",
                    "if": {"min_sockets": 6, "links": "6L"},
                    "do": "use:chromatic",
                },
                {
                    "name": "Link to 6L",
                    "if": {"min_sockets": 6},
                    "do": "use:fusing",
                },
                {
                    "name": "Roll 6 sockets",
                    "if": {"max_sockets": 5},
                    "do": "use:jeweller",
                },
            ],
        }),
        json!({
            "id": "chance_scour",
            "name": "Chance + Scour",
            "description": "Scour non-Normal base and Chance until Unique",
            "copy_mode": "standard",
            "orbs": ["scour", "chance"],
            "limits": {"chance": 500, "scour": 500},
            "rules": [
                {"name": "Hit Unique!", "if": {"rarity": "Unique"}, "do": "stop_hit:Chanced Unique!"},
                {"name": "Chance Normal base", "if": {"rarity": "Normal"}, "do": "use:chance"},
                {"name": "Scour back to Normal", "if": {"rarity": ["Magic", "Rare"]}, "do": "use:scour"},
            ],
        }),
        json!({
            "id": "maelstrom_staff_dps",
            "name": "Maelström Staff (~700+ DPS)",
            "description": "Chaos/Essence spam Rare Maelström Staff (fractured or clean) for ~700+ DPS or 3+ phys/speed/crit mods",
            "copy_mode": "standard",
            "default_target": r"d physical damage$|Adds .*Physical Damage|\d+ ph|k speed$|hance$",
            "orbs": ["chaos"],
            "limits": {"chaos": 500},
            "matchers": {
                "pct_phys": {"regex": r"d physical damage$", "mode": "mods"},
                "flat_phys": {"regex": r"Adds .*Physical Damage|\d+ ph", "mode": "mods"},
                "atk_spd": {"regex": r"k speed$", "mode": "mods"},
                "crit": {"regex": r"hance$", "mode": "mods"},
            },
            "rules": [
                {
                    "name": "Hit >= 680 DPS",
                    "if": {"rarity": "Rare", "min_dps": 680},
                    "do": "stop_hit:Hit ~700+ DPS Maelström Staff!",
                },
                {
                    "name": "Hit >= 650 pDPS",
                    "if": {"rarity": "Rare", "min_pdps": 650},
                    "do": "stop_hit:Hit 650+ pDPS Maelström Staff!",
                },
                {
                    "name": "Hit 3+ phys/speed/crit mods",
                    "if": {
                        "rarity": "Rare",
                        "min_matches": {"from": ["pct_phys", "flat_phys", "atk_spd", "crit"], "count": 3},
                    },
                    "do": "stop_hit:Hit 3+ phys/speed/crit mods!",
                },
                {"name": "Reroll Rare with Chaos/Essence", "if": {"rarity": "Rare"}, "do": "use:chaos"},
                {
                    "name": "Magic needs 1 Regal first",
                    "if": {"rarity": "Magic"},
                    "do": "stop_error:Use a Regal Orb once to make it Rare (or use Maelström Alt+Aug+Regal recipe)",
                },
                {"name": "Expected Rare Warstaff", "if": {}, "do": "stop_error:Make Maelström Staff Rare first"},
            ],
        }),
        json!({
            "id": "maelstrom_staff_alt_regal",
            "name": "Maelström 700+ (Regal/Ex/An)",
            "description": "Alt+Aug T1-T3 phys -> Regal -> Exalt T1-T2 %/flat phys until prefixes full -> stop on 2+ phys prefixes or ~700+ pDPS",
            "copy_mode": "advanced",
            "default_target": r"d physical damage$|Adds .*Physical Damage|\d+ ph|k speed$|hance$",
            "orbs": ["transmute", "alt", "aug", "regal", "exalt", "annul", "scour"],
            "limits": {"alt": 1000, "aug": 300, "regal": 40, "exalt": 25, "annul": 15, "scour": 40, "transmute": 40},
            "matchers": {
                "pure_pct_phys": {
                    "regex": r"\A[^\n]*d physical damage\z",
                    "kind": "prefix",
                    "max_tier": 4,
                },
                "hybrid_phys": {
                    "regex": r"to Accuracy Rating",
                    "kind": "prefix",
                    "max_tier": 4,
                },
                "flat_phys": {
                    "regex": r"Adds .*Physical Damage|\d+ ph",
                    "kind": "prefix",
                    "max_tier": 4,
                },
                "phys_prefix_t3": {
                    "regex": r"d physical damage$|Adds .*Physical Damage|\d+ ph",
                    "kind": "prefix",
                    "max_tier": 3,
                },
                "phys_t2_pure_or_flat": {
                    "regex": r"\A[^\n]*d physical damage\z|Adds .*Physical Damage|\d+ ph",
                    "kind": "prefix",
                    "max_tier": 2,
                },
                "phys_prefix_t1": {
                    "regex": r"\A[^\n]*d physical damage\z|Adds .*Physical Damage|\d+ ph",
                    "kind": "prefix",
                    "max_tier": 1,
                },
            },
            "rules": [
                {
                    "name": "Hit >= 680 DPS",
                    "if": {"rarity": "Rare", "min_dps": 680},
                    "do": "stop_hit:Hit ~700+ DPS Maelström Staff!",
                },
                {
                    "name": "Hit >= 540 raw pDPS (~700+ w/ qual+AS)",
                    "if": {"rarity": "Rare", "min_pdps": 540},
                    "do": "stop_hit:Hit 540+ raw pDPS Maelström Staff!",
                },
                {
                    "name": "Double T1-T4 phys prefix (700+ pDPS base!)",
                    "if": {
                        "rarity": "Rare",
                        "min_matches": {"from": ["pure_pct_phys", "hybrid_phys", "flat_phys"], "count": 2},
                    },
                    "do": "stop_hit:Double phys prefix Maelström Staff!",
                },
                {
                    "name": "T1-T2 %/flat phys w/ open prefix -> Exalt slam",
                    "if": {
                        "rarity": "Rare",
                        "matches": ["phys_t2_pure_or_flat"],
                        "min_open_prefixes": 1,
                    },
                    "do": "use:exalt",
                },
                {
                    "name": "Prefixes full w/ T1 phys -> try Annul",
                    "if": {"rarity": "Rare", "matches": ["phys_prefix_t1"], "min_explicit_mods": 2},
                    "do": "use:annul",
                },
                {"name": "Rare missed (<2 phys prefixes) -> Scour", "if": {"rarity": "Rare"}, "do": "use:scour"},
                {"name": "Normal -> Transmute", "if": {"rarity": "Normal"}, "do": "use:transmute"},
                {
                    "name": "Magic hit T1-T3 phys w/ open suffix -> Aug",
                    "if": {"rarity": "Magic", "matches": ["phys_prefix_t3"], "min_open_suffixes": 1},
                    "do": "use:aug",
                },
                {
                    "name": "Magic hit T1-T3 phys -> Regal",
                    "if": {"rarity": "Magic", "matches": ["phys_prefix_t3"]},
                    "do": "use:regal",
                },
                {
                    "name": "Magic open prefix -> Aug",
                    "if": {"rarity": "Magic", "min_open_prefixes": 1},
                    "do": "use:aug",
                },
                {"name": "Reroll Magic -> Alt", "if": {"rarity": "Magic"}, "do": "use:alt"},
            ],
        }),
        json!({
            "id": "warstaff_t1_phys",
            "name": "Warstaff T1 Phys (Alt+Aug)",
            "description": "Alt+Aug Warstaff until T1 % phys (Merciless), T1 flat phys (Flaring), or T1 hybrid phys (Dictator's)",
            "copy_mode": "advanced",
            "orbs": ["transmute", "alt", "aug", "scour"],
            "limits": {"alt": 2000, "aug": 800, "transmute": 10, "scour": 10},
            "matchers": {
                "t1_pct_phys": {
                    "regex": r"\A[^\n]*% increased Physical Damage\z",
                    "kind": "prefix",
                    "max_tier": 1,
                },
                "t1_flat_phys": {
                    "regex": r"Adds .*Physical Damage",
                    "kind": "prefix",
                    "max_tier": 1,
                },
                "t1_hybrid_phys": {
                    "regex": r"% increased Physical Damage\n.*to Accuracy Rating",
                    "kind": "prefix",
                    "max_tier": 1,
                },
            },
            "rules": [
                {
                    "name": "Hit T1 % Physical Damage (Merciless)",
                    "if": {"matches": ["t1_pct_phys"]},
                    "do": "stop_hit:Hit T1 % Physical Damage (Merciless)!",
                },
                {
                    "name": "Hit T1 Flat Physical Damage (Flaring)",
                    "if": {"matches": ["t1_flat_phys"]},
                    "do": "stop_hit:Hit T1 Flat Physical Damage (Flaring)!",
                },
                {
                    "name": "Hit T1 Hybrid Physical Damage (Dictator's)",
                    "if": {"matches": ["t1_hybrid_phys"]},
                    "do": "stop_hit:Hit T1 Hybrid Physical Damage (Dictator's)!",
                },
                {"name": "Rare missed -> Scour", "if": {"rarity": "Rare"}, "do": "use:scour"},
                {"name": "Normal -> Transmute", "if": {"rarity": "Normal"}, "do": "use:transmute"},
                {
                    "name": "Magic open prefix -> Aug",
                    "if": {"rarity": "Magic", "min_open_prefixes": 1},
                    "do": "use:aug",
                },
                {"name": "Reroll Magic -> Alt", "if": {"rarity": "Magic"}, "do": "use:alt"},
            ],
        }),
    ]
}

pub fn ensure_default_recipes(path: &Path) -> std::io::Result<()> {
    if !path.exists() {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let payload = json!({ "recipes": [] });
        let text = serde_json::to_string_pretty(&payload).expect("serialize recipes") + "\n";
        fs::write(path, text)?;
    }
    Ok(())
}

pub fn load_recipes(
    path: &Path,
    create_if_missing: bool,
    _sync_builtins: bool,
) -> (Vec<Recipe>, Vec<String>) {
    if create_if_missing && !path.exists() && ensure_default_recipes(path).is_err() {
        return (Vec::new(), Vec::new());
    }
    if !path.exists() {
        return (Vec::new(), Vec::new());
    }

    let text = match fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) => {
            return (Vec::new(), vec![format!("recipes.json error: {e}")]);
        }
    };
    let raw: Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(e) => {
            return (Vec::new(), vec![format!("recipes.json error: {e}")]);
        }
    };

    let entries = if let Some(arr) = raw.get("recipes").and_then(Value::as_array) {
        arr.clone()
    } else if let Some(arr) = raw.as_array() {
        arr.clone()
    } else {
        return (
            Vec::new(),
            vec!["recipes.json must contain {\"recipes\": [...]}".into()],
        );
    };

    let mut recipes = Vec::new();
    let mut errors = Vec::new();

    for (idx, entry) in entries.iter().enumerate() {
        match parse_recipe_value(entry) {
            Ok(rec) => recipes.push(rec),
            Err(e) => errors.push(format!("#{}: {e}", idx + 1)),
        }
    }

    (recipes, errors)
}

/// Insert or update a recipe JSON object by `id` in `recipes.json`.
pub fn upsert_recipe_json(path: &Path, recipe_val: Value) -> Result<String, String> {
    let parsed = parse_recipe_value(&recipe_val)?;
    let target_id = parsed.id.clone();

    if !path.exists() {
        let _ = ensure_default_recipes(path);
    }

    let mut entries: Vec<Value> = if let Ok(text) = fs::read_to_string(path)
        && let Ok(raw) = serde_json::from_str::<Value>(&text)
    {
        if let Some(arr) = raw.get("recipes").and_then(Value::as_array) {
            arr.clone()
        } else if let Some(arr) = raw.as_array() {
            arr.clone()
        } else {
            Vec::new()
        }
    } else {
        Vec::new()
    };

    let mut replaced = false;
    for slot in &mut entries {
        if slot.get("id").and_then(Value::as_str) == Some(target_id.as_str()) {
            *slot = recipe_val.clone();
            replaced = true;
            break;
        }
    }
    if !replaced {
        entries.push(recipe_val);
    }

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("Failed to create config dir: {e}"))?;
    }
    let payload = json!({ "recipes": entries });
    let out = serde_json::to_string_pretty(&payload)
        .map_err(|e| format!("Failed to serialize recipes.json: {e}"))?
        + "\n";
    fs::write(path, out).map_err(|e| format!("Failed to write {}: {e}", path.display()))?;
    Ok(target_id)
}

/// Delete a recipe by `id` from `recipes.json`.
pub fn delete_recipe_json(path: &Path, recipe_id: &str) -> Result<bool, String> {
    let Ok(text) = fs::read_to_string(path) else {
        return Ok(false);
    };
    let raw: Value =
        serde_json::from_str(&text).map_err(|e| format!("Invalid recipes.json: {e}"))?;
    let mut entries = if let Some(arr) = raw.get("recipes").and_then(Value::as_array) {
        arr.clone()
    } else if let Some(arr) = raw.as_array() {
        arr.clone()
    } else {
        return Ok(false);
    };

    let before = entries.len();
    entries.retain(|v| v.get("id").and_then(Value::as_str) != Some(recipe_id));
    if entries.len() == before {
        return Ok(false);
    }
    let payload = json!({ "recipes": entries });
    let out = serde_json::to_string_pretty(&payload)
        .map_err(|e| format!("Failed to serialize recipes.json: {e}"))?
        + "\n";
    fs::write(path, out).map_err(|e| format!("Failed to write {}: {e}", path.display()))?;
    Ok(true)
}

fn is_non_craftable_item_class(cls: &str) -> bool {
    let cl = cls.trim().to_ascii_lowercase();
    cl.contains("currency")
        || cl.contains("skill gem")
        || cl.contains("divination card")
        || cl == "quest items"
        || cl == "map fragments"
        || cl == "incubators"
        || cl == "omens"
        || cl == "tattoos"
}

fn capitalize_inf(s: &str) -> String {
    let mut ch = s.chars();
    match ch.next() {
        Some(f) => format!("{}{}", f.to_uppercase(), ch.as_str()),
        None => String::new(),
    }
}

fn fractured_mod_already_matches(
    item: &ParsedItem,
    m: &crate::recipe_builder::BuilderModChoice,
) -> bool {
    let Ok(rx) = compile_regex(&m.regex, false) else {
        return false;
    };
    let want_kind = match m.kind.as_str() {
        "prefix" => MatcherKind::Prefix,
        "suffix" => MatcherKind::Suffix,
        _ => MatcherKind::Any,
    };
    for pm in &item.mods {
        if !pm.is_fractured {
            continue;
        }
        if want_kind == MatcherKind::Prefix && pm.kind != ModKind::Prefix {
            continue;
        }
        if want_kind == MatcherKind::Suffix && pm.kind != ModKind::Suffix {
            continue;
        }
        if let Some(mt) = m.max_tier
            && pm.tier.is_none_or(|t| t > mt)
        {
            continue;
        }
        let cleaned = pm
            .lines
            .iter()
            .map(|ln| ln.trim().trim_end_matches("(fractured)").trim())
            .collect::<Vec<_>>()
            .join("\n");
        if rx.is_match(&cleaned) || pm.lines.iter().any(|ln| rx.is_match(ln.trim())) {
            return true;
        }
    }
    false
}

/// Validate whether `item` can satisfy `spec` before spending orbs (Item Class / Domain,
/// required Influence(s), ModDb spawn weights, and exact minimum `Item Level` for target tiers).
/// `assumed_influences` lets `EnsureInfluence` pre-check an uninfluenced base *before* slamming a
/// Conqueror's Exalted Orb by simulating the influence that is about to be added.
pub fn validate_builder_spec_preconditions(
    item: &ParsedItem,
    spec: &BuilderSpec,
    mod_db: Option<&ModDb>,
    assumed_influences: &[&str],
) -> Result<(), String> {
    use crate::recipe_builder::{MOD_GROUPS, MatchLogic, format_tier_for_entry};

    if item
        .rarity
        .as_deref()
        .is_some_and(|r| r.eq_ignore_ascii_case("Unique"))
    {
        return Err("Cannot roll mods on a Unique item".into());
    }
    if let Some(ref cls) = item.item_class
        && is_non_craftable_item_class(cls)
    {
        return Err(format!(
            "Cannot craft item of class '{cls}' — hover a craftable gear, flask, jewel, or map"
        ));
    }

    // Build effective influence list (actual item influences + any assumed pending influence)
    let mut eff_influences: Vec<String> = item.influences.clone();
    for ei in &item.eldritch_influences {
        if !eff_influences.iter().any(|x| x.eq_ignore_ascii_case(ei)) {
            eff_influences.push(ei.clone());
        }
    }
    for &ai in assumed_influences {
        if !ai.trim().is_empty() && !eff_influences.iter().any(|x| x.eq_ignore_ascii_case(ai)) {
            eff_influences.push(ai.to_ascii_lowercase());
        }
    }
    let has_eff_inf = |inf: &str| eff_influences.iter().any(|x| x.eq_ignore_ascii_case(inf));
    let item_inf_desc = || {
        if eff_influences.is_empty() {
            "none".to_string()
        } else {
            eff_influences
                .iter()
                .map(|s| capitalize_inf(s))
                .collect::<Vec<_>>()
                .join(" + ")
        }
    };

    let want = spec.want_mods();
    let Some(db) = mod_db else {
        // Without ModDb, still verify explicit single influence when specified.
        if spec.influences.len() == 1 && !has_eff_inf(&spec.influences[0]) {
            return Err(format!(
                "Missing {} influence on item (item has {})",
                capitalize_inf(&spec.influences[0]),
                item_inf_desc()
            ));
        }
        return Ok(());
    };

    let resolved = db.resolve_item_profile_with_exact(item);
    let expected_prof = spec
        .profile_id
        .as_deref()
        .and_then(|pid| db.profile_by_id(pid));

    // 1. Coarse domain / category check
    if let Some((actual_prof, _)) = resolved {
        if let Some(exp) = expected_prof {
            if exp.domain != actual_prof.domain {
                return Err(format!(
                    "Wrong item type: recipe expects {}, but item is {} ({})",
                    ModDb::canonical_profile_class(&exp.label),
                    ModDb::canonical_profile_class(&actual_prof.label),
                    item.name()
                ));
            }
            // If no ModDb-backed want mods exist (custom regexes only), check canonical item class
            let has_db_mods = want.iter().any(|m| db.mod_by_id(&m.id).is_some());
            if !has_db_mods && exp.domain == "item" {
                let exp_cls = ModDb::canonical_profile_class(&exp.label);
                let act_cls = ModDb::canonical_profile_class(&actual_prof.label);
                if !exp_cls.eq_ignore_ascii_case(act_cls) {
                    return Err(format!(
                        "Wrong item class: recipe expects {exp_cls}, but item is {act_cls} ({})",
                        item.name()
                    ));
                }
            }
        } else if !spec.group.eq_ignore_ascii_case("all")
            && !actual_prof.group.eq_ignore_ascii_case(&spec.group)
        {
            return Err(format!(
                "Wrong item category: recipe expects {}, but item is {} ({})",
                spec.group,
                actual_prof.group,
                item.name()
            ));
        }

        if spec.min_pdps.is_some()
            && want.is_empty()
            && !actual_prof.tags.iter().any(|t| t == "weapon")
        {
            return Err(format!(
                "pDPS target requires a Weapon, but item is {} ({})",
                ModDb::canonical_profile_class(&actual_prof.label),
                item.name()
            ));
        }
    }

    if want.is_empty() {
        return Ok(());
    }

    // 2. Per-wanted-mod rollability check (influence + spawn weights + exact min iLvl)
    let check_mod = |m: &crate::recipe_builder::BuilderModChoice| -> Result<(), String> {
        if spec.include_fractured && fractured_mod_already_matches(item, m) {
            return Ok(());
        }
        let Some(entry) = db.mod_by_id(&m.id) else {
            // Custom regex mod: only enforce explicit single influence if set
            if spec.influences.len() == 1 && !has_eff_inf(&spec.influences[0]) {
                return Err(format!(
                    "'{}' requires {} influence (item has {})",
                    m.label,
                    capitalize_inf(&spec.influences[0]),
                    item_inf_desc()
                ));
            }
            return Ok(());
        };

        // 2a. Required influence for influenced mods
        if entry.source != "base" && !has_eff_inf(&entry.source) {
            return Err(format!(
                "'{}' requires {} influence (item has {})",
                m.label,
                capitalize_inf(&entry.source),
                item_inf_desc()
            ));
        }

        // 2b. Domain + RePoE spawn-weight rollability on actual item class/base
        if let Some((actual_prof, exact_base)) = resolved {
            if entry.domain != actual_prof.domain {
                return Err(format!(
                    "'{}' cannot roll on {} ({})",
                    m.label,
                    ModDb::canonical_profile_class(&actual_prof.label),
                    item.name()
                ));
            }
            // Cluster jewel enchant-specific mods depend on the jewel's implicit enchant tag
            // (not present on generic cluster_* profiles), so skip spawn-weight check for them.
            if entry.domain != "affliction_jewel" {
                let can_spawn = if exact_base {
                    db.eval_entry_weight(entry, actual_prof, &eff_influences)
                        .is_some()
                } else {
                    let cls = ModDb::canonical_profile_class(&actual_prof.label);
                    db.item_profiles.iter().any(|p| {
                        p.domain == actual_prof.domain
                            && ModDb::canonical_profile_class(&p.label).eq_ignore_ascii_case(cls)
                            && db.eval_entry_weight(entry, p, &eff_influences).is_some()
                    })
                };
                if !can_spawn {
                    let base_lbl = if exact_base {
                        actual_prof.label.as_str()
                    } else {
                        ModDb::canonical_profile_class(&actual_prof.label)
                    };
                    return Err(format!(
                        "'{}' cannot roll on {base_lbl} ({})",
                        m.label,
                        item.name()
                    ));
                }
            }
        }

        // 2c. Exact minimum Item Level for requested tier (when item_level is present)
        if let Some(actual_ilvl) = item.item_level
            && !entry.tiers.is_empty()
        {
            let req_ilvl = if m.max_tier == Some(0) {
                entry.tiers.iter().map(|t| t.ilvl).min()
            } else {
                let eligible = entry
                    .tiers
                    .iter()
                    .filter(|t| m.max_tier.is_none_or(|mt| t.tier <= mt))
                    .map(|t| t.ilvl)
                    .min();
                eligible.or_else(|| entry.tiers.iter().map(|t| t.ilvl).min())
            };
            if let Some(min_ilvl) = req_ilvl
                && actual_ilvl < min_ilvl
            {
                let tlbl = format_tier_for_entry(m.max_tier, Some(entry), None);
                return Err(format!(
                    "'{}' ({tlbl}) requires iLvl {min_ilvl}+ (item is iLvl {actual_ilvl})",
                    m.label
                ));
            }
        }

        Ok(())
    };

    // 3. Aggregate per-mod outcomes matching `emit_goal_stop_rules` AND/OR group semantics
    let mut grouped: Vec<(char, Vec<&crate::recipe_builder::BuilderModChoice>)> = Vec::new();
    for &g in MOD_GROUPS {
        let ms: Vec<&crate::recipe_builder::BuilderModChoice> =
            want.iter().copied().filter(|m| m.group == g).collect();
        if !ms.is_empty() {
            grouped.push((g, ms));
        }
    }

    if grouped.len() >= 2 {
        match spec.match_logic {
            MatchLogic::All => {
                // DNF: (A1 & A2 ...) OR (B1 & B2 ...) -> at least one group must be fully rollable
                let mut group_errs = Vec::new();
                for (g, ms) in &grouped {
                    let first_err = ms.iter().find_map(|m| check_mod(m).err());
                    match first_err {
                        None => return Ok(()),
                        Some(e) => group_errs.push(format!("Group {g}: {e}")),
                    }
                }
                return Err(format!(
                    "Item cannot satisfy any mod group ({})",
                    group_errs.join("; ")
                ));
            }
            MatchLogic::Any1 | MatchLogic::AtLeast2 | MatchLogic::AtLeast3 => {
                // CNF: every group must have at least `need` rollable mods
                let target_cnt = match spec.match_logic {
                    MatchLogic::AtLeast2 => 2,
                    MatchLogic::AtLeast3 => 3,
                    _ => 1,
                };
                for (g, ms) in &grouped {
                    let need = target_cnt.min(ms.len()).max(1);
                    let mut ok_cnt = 0usize;
                    let mut errs = Vec::new();
                    for m in ms {
                        match check_mod(m) {
                            Ok(()) => ok_cnt += 1,
                            Err(e) => errs.push(e),
                        }
                    }
                    if ok_cnt < need {
                        return Err(format!(
                            "Group {g} cannot be satisfied (need {need}, only {ok_cnt} rollable): {}",
                            errs.first().cloned().unwrap_or_default()
                        ));
                    }
                }
                return Ok(());
            }
        }
    }

    // Single-group evaluation
    let need = match spec.match_logic {
        MatchLogic::Any1 => 1,
        MatchLogic::AtLeast2 => 2.min(want.len()).max(1),
        MatchLogic::AtLeast3 => 3.min(want.len()).max(1),
        MatchLogic::All => want.len(),
    };
    let mut ok_cnt = 0usize;
    let mut errs = Vec::new();
    for m in &want {
        match check_mod(m) {
            Ok(()) => ok_cnt += 1,
            Err(e) => errs.push(e),
        }
    }
    if ok_cnt < need {
        if errs.len() == 1 || spec.match_logic == MatchLogic::All {
            return Err(errs
                .into_iter()
                .next()
                .unwrap_or_else(|| "Item cannot roll target mod".into()));
        }
        return Err(format!(
            "Item cannot satisfy goal (need {need} mod(s), only {ok_cnt} rollable): {}",
            errs.join("; ")
        ));
    }

    Ok(())
}

/// Pre-roll precondition check for any `Recipe` before `RecipeEngine` spends the first orb.
/// Verifies craftable item class, non-Unique (for mod-rolling recipes), explicit `stop_hit`
/// influence/iLvl requirements, and full `BuilderSpec` + `ModDb` rollability.
pub fn validate_item_preconditions(
    item: &ParsedItem,
    recipe: &Recipe,
    mod_db: Option<&ModDb>,
) -> Result<(), String> {
    let socket_only = !recipe.orbs.is_empty()
        && recipe
            .orbs
            .iter()
            .all(|o| matches!(o.as_str(), "jeweller" | "fusing" | "chromatic"));

    if !socket_only {
        if let Some(prot) = item.expensive_mod_protection() {
            return Err(prot);
        }
        if item
            .rarity
            .as_deref()
            .is_some_and(|r| r.eq_ignore_ascii_case("Unique"))
        {
            return Err("Cannot roll mods on a Unique item".into());
        }
        if let Some(ref cls) = item.item_class
            && is_non_craftable_item_class(cls)
        {
            return Err(format!(
                "Cannot craft item of class '{cls}' — hover a craftable gear, flask, jewel, or map"
            ));
        }
    }

    // Check universal stop_hit rule conditions (e.g. hand-written JSON recipes with has_influence / min_ilvl)
    let stop_hits: Vec<&RecipeRule> = recipe
        .rules
        .iter()
        .filter(|r| r.action == "stop_hit" || r.action.starts_with("stop_hit:"))
        .collect();
    if !stop_hits.is_empty() {
        // Any influence required by EVERY stop_hit rule must already be on the item
        for inf in &stop_hits[0].cond.has_influence {
            if stop_hits.iter().all(|r| {
                r.cond
                    .has_influence
                    .iter()
                    .any(|x| x.eq_ignore_ascii_case(inf))
            }) && !item.has_influence(inf)
            {
                return Err(format!(
                    "Item is missing required {} influence",
                    capitalize_inf(inf)
                ));
            }
        }
        // If EVERY stop_hit rule specifies a min_ilvl, item must meet the minimum across them
        if stop_hits.iter().all(|r| r.cond.min_ilvl.is_some())
            && let Some(req_ilvl) = stop_hits.iter().filter_map(|r| r.cond.min_ilvl).min()
            && let Some(actual_ilvl) = item.item_level
            && actual_ilvl < req_ilvl
        {
            return Err(format!(
                "Item Level {actual_ilvl} is below recipe minimum iLvl {req_ilvl}+"
            ));
        }
    }

    if let Some(ref spec) = recipe.builder_spec {
        validate_builder_spec_preconditions(item, spec, mod_db, &[])?;
    }

    Ok(())
}
