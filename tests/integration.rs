use std::collections::{BTreeMap, VecDeque};
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use poe_craft::clipboard::ClipboardLike;
use poe_craft::config::{CoordProfile, load_profile, save_profile};
use poe_craft::engine::{AltSpamEngine, EngineConfig, RunStatus};
use poe_craft::hypr::{HyprLike, Point};
use poe_craft::matcher::{
    MatchMode, MatchRule, evaluate, parse_chromatic_spec, parse_fusing_spec, parse_jeweller_spec,
};
use poe_craft::notify::NotifierLike;
use poe_craft::parser::{CurrencyKind, ModKind, ParsedItem, clean_mod_line_for_matching, parse_item};
use poe_craft::recipe::{
    DecisionKind, decide_next_action, default_recipes_raw, load_recipes, parse_recipe_value,
};
use poe_craft::recipe_engine::{RecipeEngine, RecipeEngineConfig};
#[cfg(target_os = "linux")]
use poe_craft::uinput::VirtualInput;
use poe_craft::uinput::VirtualInputLike;

const MAELSTROM_ONE_PREFIX: &str = "\
Item Class: Warstaves
Rarity: Rare
Rapture Cry
Maelström Staff
--------
Warstaff
Physical Damage: 100-203 (augmented)
Critical Strike Chance: 11.01% (augmented)
Attacks per Second: 1.25
Weapon Range: 1.3 metres
--------
Requirements:
Level: 64
Str: 113
Int: 113
--------
Sockets: W-W-W-W-W R
--------
Item Level: 86
--------
{ Implicit Modifier }
+25% Chance to Block Attack Damage
--------
{ Prefix Modifier \"Razor-sharp\" (Tier: 3) — Damage, Physical, Attack }
Adds 29(25-33) to 56(52-61) Physical Damage
{ Fractured Suffix Modifier \"of Destruction\" (Tier: 1) — Damage, Critical }
+37(35-38)% to Global Critical Strike Multiplier
{ Suffix Modifier \"of Incision\" (Tier: 1) — Attack, Critical }
36(35-38)% increased Critical Strike Chance
--------
Fractured Item";

const MAELSTROM_DOUBLE_PHYS: &str = "\
Item Class: Warstaves
Rarity: Rare
Spirit Song
Maelström Staff
--------
Warstaff
Quality: +20% (augmented)
Physical Damage: 201-391 (augmented)
Critical Strike Chance: 8.10%
Attacks per Second: 1.58 (augmented)
Weapon Range: 1.3 metres
--------
Sockets: W W-W-W-W
--------
Item Level: 86
--------
{ Implicit Modifier }
+25% Chance to Block Attack Damage
--------
{ Prefix Modifier \"Tempered\" (Tier: 2) — Damage, Physical, Attack }
Adds 40(30-40) to 69(63-73) Physical Damage
{ Prefix Modifier \"Champion's\" (Tier: 4) — Damage, Physical, Attack }
51(45-54)% increased Physical Damage
+119(98-123) to Accuracy Rating
{ Suffix Modifier \"of Celebration\" (Tier: 1) — Attack, Speed }
26(26-27)% increased Attack Speed";

const MAELSTROM_T2_FLAT_OPEN_PREFIX: &str = "\
Item Class: Warstaves
Rarity: Rare
Grim Spire
Maelström Staff
--------
Warstaff
Physical Damage: 120-230 (augmented)
Attacks per Second: 1.25
--------
Item Level: 86
--------
{ Prefix Modifier \"Tempered\" (Tier: 2) — Damage, Physical, Attack }
Adds 38(30-40) to 70(63-73) Physical Damage
{ Fractured Suffix Modifier \"of Destruction\" (Tier: 1) — Damage, Critical }
+37(35-38)% to Global Critical Strike Multiplier";

const MAGIC_BOOTS_MISS: &str = "\
Item Class: Boots
Rarity: Magic
Sprinter's Two-Toned Boots
--------
Item Level: 86
--------
+15% to Fire and Cold Resistances (implicit)
--------
15% increased Movement Speed";

const MAGIC_BOOTS_HIT: &str = "\
Item Class: Boots
Rarity: Magic
Cheetah's Two-Toned Boots
--------
Item Level: 86
--------
+15% to Fire and Cold Resistances (implicit)
--------
35% increased Movement Speed";

struct FakeHypr {
    pos: Mutex<Point>,
    active_window: Mutex<Value>,
}

impl FakeHypr {
    fn poe() -> Self {
        Self {
            pos: Mutex::new(Point { x: 500, y: 500 }),
            active_window: Mutex::new(
                json!({ "class": "steam_app_238960", "title": "Path of Exile" }),
            ),
        }
    }
}

impl HyprLike for FakeHypr {
    fn get_cursor_pos(&self) -> Result<Point, String> {
        Ok(*self.pos.lock().unwrap())
    }
    fn move_cursor(&self, pt: Point) -> Result<(), String> {
        *self.pos.lock().unwrap() = pt;
        Ok(())
    }
    fn get_active_window(&self) -> Result<Value, String> {
        Ok(self.active_window.lock().unwrap().clone())
    }
    fn focus_window_matching(&self, _window_regex: &str) -> Result<bool, String> {
        *self.active_window.lock().unwrap() =
            json!({ "class": "steam_app_238960", "title": "Path of Exile" });
        Ok(true)
    }
}

struct FakeInput {
    clicks: Mutex<Vec<&'static str>>,
}

impl FakeInput {
    fn new() -> Self {
        Self {
            clicks: Mutex::new(Vec::new()),
        }
    }
}

impl VirtualInputLike for FakeInput {
    fn left_click(&self) {
        self.clicks.lock().unwrap().push("left");
    }
    fn right_click(&self) {
        self.clicks.lock().unwrap().push("right");
    }
    fn micro_nudge(&self) {}
    fn press_ctrl_c(&self, _advanced: bool) {}
    fn shift_down(&self) {
        self.clicks.lock().unwrap().push("shift_down");
    }
    fn shift_up(&self) {
        self.clicks.lock().unwrap().push("shift_up");
    }
}

struct FakeClipboard {
    items: Mutex<VecDeque<String>>,
}

impl FakeClipboard {
    fn new(items: &[&str]) -> Self {
        Self {
            items: Mutex::new(items.iter().map(|s| (*s).to_string()).collect()),
        }
    }
}

impl ClipboardLike for FakeClipboard {
    fn copy_with_sentinel(
        &self,
        _emit_copy: &dyn Fn(),
        _timeout_ms: u64,
        _poll_ms: u64,
        _pre_copy_settle_ms: u64,
    ) -> Option<String> {
        let mut q = self.items.lock().unwrap();
        if q.len() > 1 {
            q.pop_front()
        } else {
            q.front().cloned()
        }
    }
}

struct NullNotifier;
impl NotifierLike for NullNotifier {
    fn notify_hit(&self, _: usize, _: f64, _: &[String]) {}
    fn notify_stop(&self, _: &str, _: usize) {}
}

#[test]
fn parses_weapon_dps_fractured_and_affixes() {
    let item = parse_item(MAELSTROM_ONE_PREFIX).expect("should parse");
    assert_eq!(item.rarity.as_deref(), Some("Rare"));
    assert!(item.is_advanced);
    assert_eq!(item.prefix_count(), 1);
    assert_eq!(item.suffix_count(), 2);
    assert_eq!(item.open_prefixes(), 2);
    assert_eq!(item.open_suffixes(), 1);
    assert_eq!(item.socket_count(), 6);
    assert_eq!(item.max_link(), 5);
    assert!((item.pdps() - 189.4).abs() < 0.2);
    assert_eq!(item.mods.iter().filter(|m| m.is_fractured).count(), 1);
    assert_eq!(item.mods[0].kind, ModKind::Prefix);
    assert_eq!(item.mods[0].tier, Some(3));
}

#[test]
fn socket_specs_and_6l_protection() {
    assert_eq!(parse_jeweller_spec("6S").unwrap(), 6);
    assert_eq!(parse_chromatic_spec("4R 2G").unwrap()[0]["R"], 4);
    assert_eq!(parse_fusing_spec("4L 2L").unwrap()[0], vec![4, 2]);

    let six_link = parse_item(
        "Item Class: Body Armours\nRarity: Rare\nTest Plate\n--------\nSockets: R-R-R-R-G-B",
    )
    .unwrap();
    let rule_5l = MatchRule::simple("5L", MatchMode::Mods, CurrencyKind::Fusing).unwrap();
    assert!(evaluate(&six_link, &rule_5l).matched);
}

#[test]
fn builtin_recipes_and_maelstrom_decisions() {
    let recipes: Vec<_> = default_recipes_raw()
        .iter()
        .map(|v| parse_recipe_value(v).expect("valid builtin recipe"))
        .collect();
    assert_eq!(recipes.len(), 8);

    let rec = recipes
        .iter()
        .find(|r| r.id == "maelstrom_staff_alt_regal")
        .unwrap();

    // 1 prefix T3 flat phys -> Scour (not worth exalt, can't reach 700 pDPS)
    let one_p = parse_item(MAELSTROM_ONE_PREFIX).unwrap();
    let d1 = decide_next_action(&one_p, rec, "");
    assert_eq!(d1.kind, DecisionKind::Use);
    assert_eq!(d1.orb.as_deref(), Some("scour"));

    // 1 prefix T2 flat phys with open prefix -> Exalt slam!
    let t2_open = parse_item(MAELSTROM_T2_FLAT_OPEN_PREFIX).unwrap();
    let d2 = decide_next_action(&t2_open, rec, "");
    assert_eq!(d2.kind, DecisionKind::Use);
    assert_eq!(d2.orb.as_deref(), Some("exalt"));

    // Double phys prefix (T2 flat + T4 hybrid) -> STOP HIT!
    let double_p = parse_item(MAELSTROM_DOUBLE_PHYS).unwrap();
    let d3 = decide_next_action(&double_p, rec, "");
    assert_eq!(d3.kind, DecisionKind::StopHit);
}

#[test]
fn python_uppercase_z_escape_compat() {
    // Existing Python-generated recipes.json uses `\Z`; ensure Rust compiles and matches it cleanly.
    let raw = json!({
        "id": "py_compat",
        "name": "Py Compat",
        "copy_mode": "advanced",
        "orbs": ["alt"],
        "matchers": {
            "pure_pct": { "regex": "\\A[^\\n]*d physical damage\\Z", "kind": "prefix", "max_tier": 4 }
        },
        "rules": [
            { "name": "Hit", "if": { "matches": ["pure_pct"] }, "do": "stop_hit:ok" },
            { "name": "Alt", "if": {}, "do": "use:alt" }
        ]
    });
    let rec = parse_recipe_value(&raw).expect("must accept Python \\Z escape");
    let double_p = parse_item(MAELSTROM_DOUBLE_PHYS).unwrap();
    // Hybrid phys has 2 lines (`...Physical Damage\n+119 to Accuracy Rating`), so pure_pct must NOT match it!
    let dec = decide_next_action(&double_p, &rec, "");
    assert_eq!(dec.kind, DecisionKind::Use);
}

#[test]
fn alt_spam_engine_rolls_until_hit() {
    let hypr = FakeHypr::poe();
    let vinput = FakeInput::new();
    let clip = FakeClipboard::new(&[MAGIC_BOOTS_MISS, MAGIC_BOOTS_HIT]);
    let notifier = NullNotifier;

    let rule = MatchRule::simple(
        "^35% increased movement",
        MatchMode::Mods,
        CurrencyKind::Alt,
    )
    .unwrap();
    let mut cfg = EngineConfig::new(Point { x: 100, y: 100 }, Point { x: 500, y: 500 }, rule);
    cfg.post_click_delay_ms = 0;
    cfg.jitter_ms = 0;
    cfg.hover_settle_ms = 0;
    cfg.micro_nudge = false;

    let engine = AltSpamEngine::new(cfg, &hypr, &vinput, &clip, &notifier);
    let stop = AtomicBool::new(false);
    let res = engine.run(&stop);
    assert_eq!(res.status, RunStatus::Hit);
    assert_eq!(res.rolls, 1);
}

#[test]
fn recipe_engine_executes_steps_to_hit() {
    let hypr = FakeHypr::poe();
    let vinput = FakeInput::new();
    let clip = FakeClipboard::new(&[MAELSTROM_T2_FLAT_OPEN_PREFIX, MAELSTROM_DOUBLE_PHYS]);
    let notifier = NullNotifier;

    let recipes: Vec<_> = default_recipes_raw()
        .iter()
        .map(|v| parse_recipe_value(v).unwrap())
        .collect();
    let rec = recipes
        .into_iter()
        .find(|r| r.id == "maelstrom_staff_alt_regal")
        .unwrap();

    let mut orbs = BTreeMap::new();
    for (i, o) in rec.orbs.iter().enumerate() {
        orbs.insert(
            o.clone(),
            Point {
                x: 100 + i as i32 * 20,
                y: 200,
            },
        );
    }
    let mut cfg = RecipeEngineConfig::new(rec, orbs, Point { x: 500, y: 500 }, String::new());
    cfg.post_click_delay_ms = 0;
    cfg.jitter_ms = 0;
    cfg.hover_settle_ms = 0;
    cfg.micro_nudge = false;

    let engine = RecipeEngine::new(cfg, &hypr, &vinput, &clip, &notifier);
    let stop = AtomicBool::new(false);
    let res = engine.run(&stop);
    assert_eq!(res.status, RunStatus::Hit);
    assert_eq!(res.steps, 1);
    assert_eq!(res.spent.get("exalt").copied(), Some(1));
}

#[cfg(target_os = "linux")]
#[test]
fn native_uinput_opens_in_under_50ms() {
    let t0 = Instant::now();
    if let Ok(vi) = VirtualInput::open(Duration::from_millis(250)) {
        let elapsed = t0.elapsed();
        assert!(
            elapsed < Duration::from_millis(50),
            "VirtualInput::open should be <50ms, took {elapsed:?}"
        );
        drop(vi);
    }
}

#[test]
fn tray_pixmap_and_hud_minimize_actions() {
    use poe_craft::app::{HudStatusUpdate, IpcRequest};
    use poe_craft::tray::{CraftTrayStatus, render_orb_pixmap};

    let (w, h, bytes) = render_orb_pixmap(CraftTrayStatus::Running, true);
    assert_eq!((w, h), (24, 24));
    assert_eq!(bytes.len(), (24 * 24 * 4) as usize);
    // Center pixel must be opaque
    let center_idx = ((12 * 24 + 12) * 4) as usize;
    assert_eq!(bytes[center_idx], 255);

    // IPC JSON roundtrip
    let req = IpcRequest::Status(HudStatusUpdate {
        pid: Some(1234),
        status: CraftTrayStatus::Hit,
        summary: "HIT!".into(),
        rolls: 42,
        closed: false,
    });
    let encoded = serde_json::to_string(&req).unwrap();
    let decoded: IpcRequest = serde_json::from_str(&encoded).unwrap();
    assert!(
        matches!(decoded, IpcRequest::Status(u) if u.rolls == 42 && u.status == CraftTrayStatus::Hit)
    );
}

#[test]
fn warstaff_t1_phys_recipe_decisions() {
    let recipes: Vec<_> = default_recipes_raw()
        .iter()
        .map(|v| parse_recipe_value(v).unwrap())
        .collect();
    let rec = recipes
        .iter()
        .find(|r| r.id == "warstaff_t1_phys")
        .expect("warstaff_t1_phys builtin");

    let make_staff = |rarity: &str, mods: &str| {
        format!(
            "Item Class: Warstaves\nRarity: {rarity}\nMaelström Staff\n--------\nItem Level: 86\n--------\n{mods}"
        )
    };

    // T1 % phys (Merciless) -> StopHit
    let t1_pct = parse_item(&make_staff(
        "Magic",
        "{ Prefix Modifier \"Merciless\" (Tier: 1) — Damage, Physical, Attack }\n174(170-179)% increased Physical Damage",
    ))
    .unwrap();
    let d = decide_next_action(&t1_pct, rec, "");
    assert_eq!(d.kind, DecisionKind::StopHit);
    assert!(d.message.contains("Merciless"));

    // T1 flat phys (Flaring) -> StopHit
    let t1_flat = parse_item(&make_staff(
        "Magic",
        "{ Prefix Modifier \"Flaring\" (Tier: 1) — Damage, Physical, Attack }\nAdds 45(42-48) to 85(82-89) Physical Damage",
    ))
    .unwrap();
    let d = decide_next_action(&t1_flat, rec, "");
    assert_eq!(d.kind, DecisionKind::StopHit);
    assert!(d.message.contains("Flaring"));

    // T1 hybrid phys (Dictator's) -> StopHit
    let t1_hyb = parse_item(&make_staff(
        "Magic",
        "{ Prefix Modifier \"Dictator's\" (Tier: 1) — Damage, Physical, Attack }\n77(75-79)% increased Physical Damage\n+188(175-200) to Accuracy Rating",
    ))
    .unwrap();
    let d = decide_next_action(&t1_hyb, rec, "");
    assert_eq!(d.kind, DecisionKind::StopHit);
    assert!(d.message.contains("Dictator's"));

    // T2 % phys (Tyrannical) with open suffix -> skip Aug, reroll with Alt
    let t2_pct = parse_item(&make_staff(
        "Magic",
        "{ Prefix Modifier \"Tyrannical\" (Tier: 2) — Damage, Physical, Attack }\n160(155-169)% increased Physical Damage",
    ))
    .unwrap();
    let d = decide_next_action(&t2_pct, rec, "");
    assert_eq!(d.kind, DecisionKind::Use);
    assert_eq!(d.orb.as_deref(), Some("alt"));

    // T2 hybrid (Emperor's) -> reroll with Alt
    let t2_hyb = parse_item(&make_staff(
        "Magic",
        "{ Prefix Modifier \"Emperor's\" (Tier: 2) — Damage, Physical, Attack }\n68(65-74)% increased Physical Damage\n+160(150-174) to Accuracy Rating",
    ))
    .unwrap();
    let d = decide_next_action(&t2_hyb, rec, "");
    assert_eq!(d.kind, DecisionKind::Use);
    assert_eq!(d.orb.as_deref(), Some("alt"));

    // Magic with fractured suffix only (open prefix) -> Aug
    let open_pref = parse_item(&make_staff(
        "Magic",
        "{ Fractured Suffix Modifier \"of Destruction\" (Tier: 1) — Damage, Critical }\n+37(35-38)% to Global Critical Strike Multiplier",
    ))
    .unwrap();
    let d = decide_next_action(&open_pref, rec, "");
    assert_eq!(d.kind, DecisionKind::Use);
    assert_eq!(d.orb.as_deref(), Some("aug"));

    // Rare without T1 phys -> Scour
    let rare_miss = parse_item(&make_staff(
        "Rare",
        "{ Prefix Modifier \"Tempered\" (Tier: 2) — Damage, Physical, Attack }\nAdds 38(30-40) to 68(63-73) Physical Damage",
    ))
    .unwrap();
    let d = decide_next_action(&rare_miss, rec, "");
    assert_eq!(d.kind, DecisionKind::Use);
    assert_eq!(d.orb.as_deref(), Some("scour"));
}

#[test]
fn mod_db_poedb_taxonomy_armour_subtypes_and_influences() {
    use poe_craft::mod_db::{ModDb, ModQuery};

    let db = ModDb::load(std::path::Path::new("/nonexistent/mod_db.json"));
    assert!(
        db.mods.len() > 1000,
        "bundled RePoE DB should have >1000 mod groups, got {}",
        db.mods.len()
    );
    assert!(db.item_profiles.len() >= 50);

    // Body Armours split by str/dex/int/hybrid: Spell Suppression on dex_int, NOT on str or int
    let q_di = ModQuery {
        group: "Armour".into(),
        profile_id: Some("body_armours_dex_int".into()),
        ilvl: Some(86),
        kind_filter: None,
        active_influences: Vec::new(),
        text: "suppress".into(),
        include_blocked: false,
    };
    let hits_di = db.search(&q_di);
    assert!(
        hits_di
            .iter()
            .any(|h| db.mods[h.entry_idx].label.contains("Suppress")),
        "Body Armours (dex_int) must include Spell Suppression"
    );

    let q_str = ModQuery {
        profile_id: Some("body_armours_str".into()),
        ..q_di.clone()
    };
    assert!(
        db.search(&q_str)
            .iter()
            .all(|h| !db.mods[h.entry_idx].label.contains("Suppress")),
        "Body Armours (str) must NOT include Spell Suppression"
    );

    // Warstaves excludes caster Runic spell damage, includes Merciless + Dictator's + Flaring
    let q_ws = ModQuery {
        group: "Two Hand".into(),
        profile_id: Some("warstaves".into()),
        ilvl: Some(86),
        kind_filter: Some("prefix".into()),
        active_influences: Vec::new(),
        text: "#phys".into(),
        include_blocked: false,
    };
    let ws_hits = db.search(&q_ws);
    assert!(ws_hits.iter().any(|h| h.top_tier_name == "Merciless"));
    assert!(ws_hits.iter().any(|h| h.top_tier_name == "Dictator's"));
    assert!(ws_hits.iter().any(|h| h.top_tier_name == "Flaring"));
    assert!(ws_hits.iter().all(|h| h.top_tier_name != "Runic"));

    // Shaper influence toggle surfaces Shaper Warstaff mods
    let q_sh = ModQuery {
        group: "Two Hand".into(),
        profile_id: Some("warstaves".into()),
        ilvl: Some(86),
        kind_filter: None,
        active_influences: vec!["shaper".into()],
        text: String::new(),
        include_blocked: false,
    };
    let sh_hits = db.search(&q_sh);
    assert!(
        sh_hits
            .iter()
            .any(|h| db.mods[h.entry_idx].source == "shaper")
    );

    // Odds estimation returns sensible estimate for Merciless on ilvl 86 Warstaff
    let merc = ws_hits
        .iter()
        .find(|h| h.top_tier_name == "Merciless")
        .unwrap();
    let ws_prof = db.profile_by_id("warstaves").unwrap();
    let odds = db
        .estimate_odds(
            ws_prof,
            &[],
            Some(86),
            &[(&db.mods[merc.entry_idx].id, Some(1))],
        )
        .unwrap();
    assert!(odds.avg_alts_any1.is_some_and(|n| n > 10));
}

#[test]
fn parser_extracts_ilvl_influences_and_generalizes_mods() {
    use poe_craft::mod_db::{ModDb, generalize_scanned_mod};

    let raw = "\
Item Class: Body Armours
Rarity: Rare
Grim Shroud
Necrotic Armour
--------
Item Level: 86
--------
{ Prefix Modifier \"Resplendent\" (Tier: 1) — Defences }
+142(135-150) to maximum Energy Shield
{ Suffix Modifier \"of Nullification\" (Tier: 1) — Defences }
+21(20-22)% chance to Suppress Spell Damage
--------
Shaper Item
Hunter Item";

    let item = parse_item(raw).unwrap();
    assert_eq!(item.item_level, Some(86));
    assert_eq!(item.influences, vec!["shaper", "hunter"]);

    let db = ModDb::load(std::path::Path::new("/nonexistent/mod_db.json"));
    let prof = db
        .resolve_item_profile(&item)
        .expect("resolve Necrotic Armour");
    assert_eq!(prof.id, "body_armours_dex_int");

    let cand = generalize_scanned_mod(&item.mods[1]);
    assert_eq!(cand.kind, "suffix");
    assert_eq!(cand.tier, Some(1));
    let rx = regex::Regex::new(&cand.regex).unwrap();
    assert!(rx.is_match("+21(20-22)% chance to Suppress Spell Damage"));
    assert!(rx.is_match("+19% chance to Suppress Spell Damage"));
}

#[test]
fn recipe_builder_compiles_want_and_exclude_and_persists_roundtrip() {
    use poe_craft::recipe::{delete_recipe_json, upsert_recipe_json};
    use poe_craft::recipe_builder::{
        BuilderModChoice, BuilderSpec, CraftOrb, MatchLogic, ModRole, compile_builder_recipe,
    };

    let spec = BuilderSpec {
        id: "custom_test_staff".into(),
        name: "My Test Warstaff".into(),
        group: "Two Hand".into(),
        profile_id: Some("warstaves".into()),
        ilvl: Some(86),
        orbs: vec![
            CraftOrb::Transmute,
            CraftOrb::Alt,
            CraftOrb::Aug,
            CraftOrb::Scour,
        ],
        match_logic: MatchLogic::Any1,
        default_max_tier: Some(1),
        smart_aug: true,
        mods: vec![
            BuilderModChoice {
                id: "pct_phys".into(),
                label: "#% increased Physical Damage".into(),
                regex: r"\A[^\n]*\d+(?:\.\d+)?(?:\([^)]*\))?% increased Physical Damage\z".into(),
                kind: "prefix".into(),
                max_tier: Some(1),
                role: ModRole::Want,
                group: 'A',
            },
            BuilderModChoice {
                id: "bad_stun".into(),
                label: "reduced Enemy Stun Threshold".into(),
                regex: "reduced Enemy Stun Threshold".into(),
                kind: "suffix".into(),
                max_tier: None,
                role: ModRole::Exclude,
                group: 'A',
            },
        ],
        ..Default::default()
    };

    let compiled = compile_builder_recipe(&spec).unwrap();
    let rec = parse_recipe_value(&compiled).unwrap();
    assert_eq!(rec.id, "custom_test_staff");
    assert!(!rec.is_builtin);
    assert_eq!(rec.builder_spec.as_ref().unwrap().mods.len(), 2);

    // T1 Merciless WITHOUT excluded mod -> StopHit
    let hit_item = parse_item(
        "Item Class: Warstaves\nRarity: Magic\nMaelström Staff\n--------\nItem Level: 86\n--------\n\
         { Prefix Modifier \"Merciless\" (Tier: 1) }\n175(170-179)% increased Physical Damage",
    )
    .unwrap();
    assert_eq!(
        decide_next_action(&hit_item, &rec, "").kind,
        DecisionKind::StopHit
    );

    // T1 Merciless WITH excluded brick mod -> NOT StopHit, rerolls with Alt!
    let brick_item = parse_item(
        "Item Class: Warstaves\nRarity: Magic\nMaelström Staff\n--------\nItem Level: 86\n--------\n\
         { Prefix Modifier \"Merciless\" (Tier: 1) }\n175(170-179)% increased Physical Damage\n\
         { Suffix Modifier \"of the Brawler\" (Tier: 4) }\n8(8-9)% reduced Enemy Stun Threshold",
    )
    .unwrap();
    let d = decide_next_action(&brick_item, &rec, "");
    assert_eq!(d.kind, DecisionKind::Use);
    assert_eq!(d.orb.as_deref(), Some("alt"));

    // Persistence roundtrip: upsert -> load -> delete
    let dir = std::env::temp_dir().join(format!("poe-craft-builder-rt-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let rpath = dir.join("recipes.json");

    upsert_recipe_json(&rpath, compiled).unwrap();
    let (recs, errs) = load_recipes(&rpath, true, false);
    assert!(errs.is_empty());
    assert_eq!(recs.len(), 1);
    assert!(
        recs.iter()
            .any(|r| r.id == "custom_test_staff" && r.builder_spec.is_some())
    );

    assert!(delete_recipe_json(&rpath, "custom_test_staff").unwrap());
    let (recs2, _) = load_recipes(&rpath, true, false);
    assert!(recs2.is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn recipe_builder_multi_group_and_or_logic() {
    use poe_craft::recipe_builder::{
        BuilderModChoice, BuilderSpec, CraftOrb, MatchLogic, ModRole, compile_builder_recipe,
    };

    // Group A: (% Phys OR Flat Phys)  AND  Group B: (Attack Speed OR Crit)
    let spec = BuilderSpec {
        id: "custom_and_or_staff".into(),
        name: "Phys AND Speed/Crit".into(),
        orbs: CraftOrb::DEFAULT_SET.to_vec(),
        match_logic: MatchLogic::Any1,
        mods: vec![
            BuilderModChoice {
                id: "pct".into(),
                label: "#% increased Physical Damage".into(),
                regex: r"\A[^\n]*% increased Physical Damage\z".into(),
                kind: "prefix".into(),
                max_tier: Some(1),
                role: ModRole::Want,
                group: 'A',
            },
            BuilderModChoice {
                id: "flat".into(),
                label: "Adds # to # Physical Damage".into(),
                regex: r"Adds .*Physical Damage".into(),
                kind: "prefix".into(),
                max_tier: Some(1),
                role: ModRole::Want,
                group: 'A',
            },
            BuilderModChoice {
                id: "spd".into(),
                label: "#% increased Attack Speed".into(),
                regex: r"% increased Attack Speed".into(),
                kind: "suffix".into(),
                max_tier: Some(1),
                role: ModRole::Want,
                group: 'B',
            },
            BuilderModChoice {
                id: "crit".into(),
                label: "#% increased Critical Strike Chance".into(),
                regex: r"% increased Critical Strike Chance".into(),
                kind: "suffix".into(),
                max_tier: Some(1),
                role: ModRole::Want,
                group: 'B',
            },
        ],
        ..Default::default()
    };

    assert!(spec.preview_stop_text().contains(" OR "));
    assert!(spec.preview_stop_text().contains(") AND ("));

    let rec = parse_recipe_value(&compile_builder_recipe(&spec).unwrap()).unwrap();

    // Only Group A (T1 Flat Phys, no speed/crit) -> NOT hit yet
    let only_a = parse_item(
        "Item Class: Warstaves\nRarity: Magic\nMaelström Staff\n--------\nItem Level: 86\n--------\n\
         { Prefix Modifier \"Flaring\" (Tier: 1) }\nAdds 45(42-48) to 85(82-89) Physical Damage",
    )
    .unwrap();
    assert_eq!(
        decide_next_action(&only_a, &rec, "").kind,
        DecisionKind::Use
    );

    // Group A (Flaring) AND Group B (of Celebration) -> StopHit!
    let both = parse_item(
        "Item Class: Warstaves\nRarity: Magic\nMaelström Staff\n--------\nItem Level: 86\n--------\n\
         { Prefix Modifier \"Flaring\" (Tier: 1) }\nAdds 45(42-48) to 85(82-89) Physical Damage\n\
         { Suffix Modifier \"of Celebration\" (Tier: 1) }\n27(26-27)% increased Attack Speed",
    )
    .unwrap();
    assert_eq!(
        decide_next_action(&both, &rec, "").kind,
        DecisionKind::StopHit
    );

    // Flip to MatchLogic::All -> (A1 AND A2) OR (B1 AND B2)
    let mut dnf = spec.clone();
    dnf.match_logic = MatchLogic::All;
    assert!(dnf.preview_stop_text().contains(") OR ("));
    let rec_dnf = parse_recipe_value(&compile_builder_recipe(&dnf).unwrap()).unwrap();
    // 1 from A + 1 from B does NOT satisfy (A1 AND A2) OR (B1 AND B2)
    assert_eq!(
        decide_next_action(&both, &rec_dnf, "").kind,
        DecisionKind::Use
    );
}

#[test]
fn platform_detection_and_config_dir_are_valid() {
    let label = poe_craft::platform::Platform::detected_display_label();
    assert!(!label.is_empty());

    let cfg_dir = poe_craft::config::default_config_dir();
    let tail = cfg_dir
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    #[cfg(target_os = "linux")]
    assert_eq!(tail, "poe-alt");
    #[cfg(not(target_os = "linux"))]
    assert_eq!(tail, "poe-craft");
}

#[test]
fn tray_orb_rgba_renders_nonempty_icon() {
    let (w, h, rgba) =
        poe_craft::tray::render_orb_rgba(poe_craft::tray::CraftTrayStatus::Idle, true);
    assert_eq!((w, h), (24, 24));
    assert_eq!(rgba.len(), (w * h * 4) as usize);
    // Center pixel must be opaque
    let center_idx = ((12 * w + 12) * 4) as usize;
    assert_eq!(rgba[center_idx + 3], 255);
    // Corner pixel outside circle must be transparent
    assert_eq!(rgba[3], 0);
}

#[test]
fn ipc_request_round_trips_json() {
    use poe_craft::app::{HudStatusUpdate, IpcRequest};
    use poe_craft::tray::CraftTrayStatus;
    for req in [
        IpcRequest::Show,
        IpcRequest::Hide,
        IpcRequest::Toggle,
        IpcRequest::Quit,
        IpcRequest::Status(HudStatusUpdate {
            pid: Some(42),
            status: CraftTrayStatus::Running,
            summary: "Rolling".into(),
            rolls: 12,
            closed: false,
        }),
    ] {
        let json = serde_json::to_string(&req).unwrap();
        let back: IpcRequest = serde_json::from_str(&json).unwrap();
        assert_eq!(serde_json::to_string(&back).unwrap(), json);
    }
}

#[test]
fn gui_options_default_and_theme_load() {
    let opts = poe_craft::gui::GuiOptions::default();
    assert_eq!(opts.profile_name, "default");
    assert_eq!(opts.toggle_key, "f7");
    assert_eq!(opts.capture_key, "f9");
    assert!(opts.check_window);
    assert!(!opts.start_hidden);

    let theme = poe_craft::theme::load_theme();
    assert_ne!(theme.primary, theme.surface_hi);
    assert_ne!(theme.text, theme.surface_edit);

    let win = poe_craft::hypr::WindowInfo {
        address: "0x1".into(),
        class: "poe-craft".into(),
        workspace_id: 1,
        workspace_name: "1".into(),
        floating: true,
        pinned: true,
        pid: 1,
        at: (950, 52),
        size: (660, 380),
    };
    assert!(win.contains_point(poe_craft::hypr::Point { x: 950, y: 52 }));
    assert!(win.contains_point(poe_craft::hypr::Point { x: 1200, y: 200 }));
    assert!(!win.contains_point(poe_craft::hypr::Point { x: 949, y: 200 }));
    assert!(!win.contains_point(poe_craft::hypr::Point { x: 1610, y: 200 }));
}

#[test]
fn influenced_mods_markup_tiers_and_builder_tier_sync() {
    use poe_craft::mod_db::{ModDb, ModQuery, strip_poe_markup};
    use poe_craft::parser::parse_item;
    use poe_craft::recipe::{DecisionKind, decide_next_action, parse_recipe_value};
    use poe_craft::recipe_builder::{BuilderSpec, BuilderUi, ModRole, compile_builder_recipe};

    assert_eq!(
        strip_poe_markup("#% chance to gain [Onslaught] for 4 seconds on Kill"),
        "#% chance to gain Onslaught for 4 seconds on Kill"
    );
    assert_eq!(
        strip_poe_markup("+#% to [PlayerItemRarity|Item Rarity]"),
        "+#% to Item Rarity"
    );

    let db = ModDb::load(std::path::Path::new("/nonexistent/mod_db.json"));
    // Bundled DB must have zero leaked [Tag|Display] markup and zero inverted ilvl tiers
    for m in &db.mods {
        assert!(
            !m.label.contains('['),
            "leaked markup in label: {}",
            m.label
        );
        assert!(
            !m.regex.contains(r"\["),
            "leaked escaped bracket in regex for {}: {}",
            m.label,
            m.regex
        );
        for w in m.tiers.windows(2) {
            assert!(
                w[0].ilvl >= w[1].ilvl,
                "inverted ilvl tier in {}: T{} i{} < T{} i{}",
                m.label,
                w[0].tier,
                w[0].ilvl,
                w[1].tier,
                w[1].ilvl
            );
        }
    }

    // Redeemer boots Onslaught: T1 (ilvl 80) + T2 (ilvl 75)
    let hits = db.search(&ModQuery {
        group: "Armour".into(),
        profile_id: Some("boots_str_int".into()),
        ilvl: Some(75),
        kind_filter: None,
        active_influences: vec!["redeemer".into()],
        text: "onslaught".into(),
        include_blocked: false,
    });
    assert!(!hits.is_empty(), "Redeemer boots should include Onslaught");
    let ons_hit = &hits[0];
    assert_eq!(
        ons_hit.top_tier_num, 2,
        "at ilvl 75 only T2 Onslaught rolls"
    );

    // Picking Onslaught at ilvl 75 with default T1 clamps to T2 instead of impossible T1
    let mut ui = BuilderUi::new(BuilderSpec::default());
    ui.spec.group = "Armour".into();
    ui.spec.profile_id = Some("boots_str_int".into());
    ui.spec.ilvl = Some(75);
    ui.spec.influences = vec!["redeemer".into()];
    ui.toggle_db_mod(&db, ons_hit.entry_idx, ModRole::Want);
    assert_eq!(ui.spec.mods[0].max_tier, Some(2));

    // Cycling top Tier propagates to existing Want chips, clamped to each mod's real tiers
    ui.cycle_default_tier(&db); // T1 -> T2
    assert_eq!(ui.spec.default_max_tier, Some(2));
    assert_eq!(ui.spec.mods[0].max_tier, Some(2));

    // Per-mod tier cycling ONLY visits tiers that actually exist on that mod (including T0 Elev)
    let ons_entry = db
        .mod_by_id(&ui.spec.mods[0].id)
        .expect("Onslaught in ModDb");
    assert!(
        ons_entry.elevated.is_some(),
        "Redeemer Onslaught has an elevated tier"
    );
    assert_eq!(
        poe_craft::recipe_builder::valid_tier_options_for_entry(Some(ons_entry), Some(86)),
        vec![Some(0), Some(1), None],
        "2-tier elevated mod at ilvl 86 should only offer T0 Elev, T1, and Any (never T3..T6)"
    );
    assert_eq!(
        poe_craft::recipe_builder::next_tier_for_entry(Some(1), Some(ons_entry), Some(86)),
        None
    );
    assert_eq!(
        poe_craft::recipe_builder::next_tier_for_entry(None, Some(ons_entry), Some(86)),
        Some(0)
    );
    assert_eq!(
        poe_craft::recipe_builder::next_tier_for_entry(Some(0), Some(ons_entry), Some(86)),
        Some(1)
    );
    assert_eq!(
        poe_craft::recipe_builder::format_tier_for_entry(Some(0), Some(ons_entry), Some(86)),
        "T0 Elev"
    );

    // 1-tier elevated mod (e.g. Tailwind) cycles strictly between 1T (None) and T0 Elev (Some(0))
    let tw_entry = db
        .mods
        .iter()
        .find(|m| m.source == "hunter" && m.label.contains("Tailwind") && m.tiers.len() == 1)
        .expect("Hunter Tailwind 1-tier mod");
    assert!(tw_entry.elevated.is_some());
    assert_eq!(
        poe_craft::recipe_builder::valid_tier_options_for_entry(Some(tw_entry), Some(86)),
        vec![Some(0), None]
    );
    assert_eq!(
        poe_craft::recipe_builder::format_tier_for_entry(None, Some(tw_entry), Some(86)),
        "1T"
    );

    // 1-tier non-elevated mod stays strictly at 1T (None) and never cycles into bogus tiers
    let one_t_plain = db
        .mods
        .iter()
        .find(|m| m.tiers.len() == 1 && m.elevated.is_none())
        .expect("1-tier non-elevated mod");
    assert_eq!(
        poe_craft::recipe_builder::valid_tier_options_for_entry(Some(one_t_plain), Some(86)),
        vec![None]
    );
    assert_eq!(
        poe_craft::recipe_builder::next_tier_for_entry(None, Some(one_t_plain), Some(86)),
        None
    );

    // T0 Elev (max_tier = 0) matches Elevated (Tier: 0) and rejects normal T1
    let mut spec_t0 = ui.spec.clone();
    spec_t0.mods[0].max_tier = Some(0);
    let rec_t0 = parse_recipe_value(&compile_builder_recipe(&spec_t0).unwrap()).unwrap();
    let elev_boots = parse_item(
        "Item Class: Boots\nRarity: Rare\nStorm Stride\nCrusader Boots\n--------\nItem Level: 86\n--------\n\
         { Suffix Modifier \"of Elevation\" (Tier: 0) — Speed }\n\
         9(8-10)% chance to gain Onslaught for 4 seconds on Kill\n\
         7(3-10)% increased Attack, Cast and Movement Speed while you have Onslaught\n--------\nRedeemer Item",
    )
    .unwrap();
    let normal_t1_boots = parse_item(
        "Item Class: Boots\nRarity: Magic\nCrusader Boots of Redemption\n--------\nItem Level: 86\n--------\n\
         { Suffix Modifier \"of Redemption\" (Tier: 1) — Speed }\n\
         25(21-35)% chance to gain Onslaught for 4 seconds on Kill\n--------\nRedeemer Item",
    )
    .unwrap();
    assert_eq!(
        decide_next_action(&elev_boots, &rec_t0, "").kind,
        DecisionKind::StopHit
    );
    assert_ne!(
        decide_next_action(&normal_t1_boots, &rec_t0, "").kind,
        DecisionKind::StopHit
    );

    // Compile Onslaught T1 vs T2 and match real PoE Ctrl+Alt+C item text
    let mut spec_t1 = ui.spec.clone();
    spec_t1.mods[0].max_tier = Some(1);
    let rec_t1 = parse_recipe_value(&compile_builder_recipe(&spec_t1).unwrap()).unwrap();

    let mut spec_t2 = ui.spec.clone();
    spec_t2.mods[0].max_tier = Some(2);
    let rec_t2 = parse_recipe_value(&compile_builder_recipe(&spec_t2).unwrap()).unwrap();

    let t2_boots = parse_item(
        "Item Class: Boots\nRarity: Magic\nCrusader Boots of Redemption\n--------\nItem Level: 86\n--------\n\
         { Suffix Modifier \"of Redemption\" (Tier: 2) — Speed }\n\
         18(11-20)% chance to gain Onslaught for 4 seconds on Kill\n--------\nRedeemer Item",
    )
    .unwrap();
    let t1_boots = parse_item(
        "Item Class: Boots\nRarity: Magic\nCrusader Boots of Redemption\n--------\nItem Level: 86\n--------\n\
         { Suffix Modifier \"of Redemption\" (Tier: 1) — Speed }\n\
         26(21-30)% chance to gain Onslaught for 4 seconds on Kill\n--------\nRedeemer Item",
    )
    .unwrap();

    assert_eq!(
        decide_next_action(&t2_boots, &rec_t1, "").kind,
        DecisionKind::Use
    );
    assert_eq!(
        decide_next_action(&t2_boots, &rec_t2, "").kind,
        DecisionKind::StopHit
    );
    assert_eq!(
        decide_next_action(&t1_boots, &rec_t1, "").kind,
        DecisionKind::StopHit
    );

    // Single-tier influenced mod (Hunter Tailwind): PoE omits `(Tier: 1)` in Ctrl+Alt+C!
    let tw_hits = db.search(&ModQuery {
        group: "Armour".into(),
        profile_id: Some("boots_str_int".into()),
        ilvl: Some(86),
        kind_filter: None,
        active_influences: vec!["hunter".into()],
        text: "tailwind".into(),
        include_blocked: false,
    });
    assert!(!tw_hits.is_empty(), "Hunter boots should include Tailwind");
    let mut ui_tw = BuilderUi::new(BuilderSpec::default());
    ui_tw.toggle_db_mod(&db, tw_hits[0].entry_idx, ModRole::Want);
    assert_eq!(
        ui_tw.spec.mods[0].max_tier, None,
        "single-tier mod should default to Any (None)"
    );

    // Even if a recipe explicitly sets max_tier = Some(1), headerless-tier advanced mod must match!
    let mut spec_tw = BuilderSpec::default();
    let mut tw_choice = ui_tw.spec.mods[0].clone();
    tw_choice.max_tier = Some(1);
    spec_tw.mods = vec![tw_choice];
    let rec_tw = parse_recipe_value(&compile_builder_recipe(&spec_tw).unwrap()).unwrap();
    let tw_boots = parse_item(
        "Item Class: Boots\nRarity: Magic\nTwo-Toned Boots of the Hunt\n--------\nItem Level: 86\n--------\n\
         { Suffix Modifier \"of the Hunt\" — Critical }\n\
         You have Tailwind if you have dealt a Critical Strike Recently\n\
         (Tailwind increases Action Speed by 8%)\n--------\nHunter Item",
    )
    .unwrap();
    assert_eq!(
        decide_next_action(&tw_boots, &rec_tw, "").kind,
        DecisionKind::StopHit
    );

    // Reminder text line below Onslaught must NOT break \z-anchored regex!
    let t1_boots_reminder = parse_item(
        "Item Class: Boots\nRarity: Magic\nCrusader Boots of Redemption\n--------\nItem Level: 86\n--------\n\
         { Suffix Modifier \"of Redemption\" (Tier: 1) — Speed }\n\
         9(8-10)% chance to gain Onslaught for 4 seconds on Kill\n\
         (Onslaught grants 20% increased Attack, Cast, and Movement Speed)\n--------\nRedeemer Item",
    )
    .unwrap();
    assert_eq!(
        decide_next_action(&t1_boots_reminder, &rec_t1, "").kind,
        DecisionKind::StopHit
    );
}

#[test]
fn all_six_influences_support_gems_nearby_auras_scaled_values_and_exact_elevated() {
    use poe_craft::mod_db::{ModDb, ModQuery};
    use poe_craft::parser::parse_item;
    use poe_craft::recipe::{DecisionKind, decide_next_action, parse_recipe_value};
    use poe_craft::recipe_builder::{BuilderSpec, BuilderUi, ModRole, compile_builder_recipe};

    let db = ModDb::load(std::path::Path::new("/nonexistent/mod_db.json"));

    // 1. Elder Helmet: "Socketed Gems are Supported by Level # Concentrated Effect / #% increased Area Damage"
    //    Must appear with support gem name + Lv 20/18/16 values + match real 2-line PoE item in EITHER line order!
    let conc_hits = db.search(&ModQuery {
        group: "Armour".into(),
        profile_id: Some("helmet_int".into()),
        ilvl: Some(86),
        kind_filter: Some("prefix".into()),
        active_influences: vec!["elder".into()],
        text: "concentrated effect".into(),
        include_blocked: false,
    });
    assert!(
        !conc_hits.is_empty(),
        "Elder helmet must include Concentrated Effect"
    );
    let conc_entry = &db.mods[conc_hits[0].entry_idx];
    assert!(conc_entry.label.contains("Concentrated Effect"));
    assert!(conc_entry.tiers[0].values.contains("Lv 20"));
    assert!(
        conc_entry
            .elevated
            .as_deref()
            .is_some_and(|e| e.contains("Level 25 Concentrated Effect"))
    );

    let mut ui_conc = BuilderUi::new(BuilderSpec::default());
    ui_conc.toggle_db_mod(&db, conc_hits[0].entry_idx, ModRole::Want);
    let rec_conc = parse_recipe_value(&compile_builder_recipe(&ui_conc.spec).unwrap()).unwrap();

    // Order A: Supported by first, Area Damage second
    let elder_helm_a = parse_item(
        "Item Class: Helmets\nRarity: Magic\nThe Elder's Hubris Circlet\n--------\nItem Level: 86\n--------\n\
         { Prefix Modifier \"The Elder's\" (Tier: 1) — Damage }\n\
         Socketed Gems are Supported by Level 20 Concentrated Effect\n\
         24(23-25)% increased Area Damage\n--------\nElder Item",
    )
    .unwrap();
    // Order B: Area Damage first, Supported by second
    let elder_helm_b = parse_item(
        "Item Class: Helmets\nRarity: Magic\nThe Elder's Hubris Circlet\n--------\nItem Level: 86\n--------\n\
         { Prefix Modifier \"The Elder's\" (Tier: 1) — Damage }\n\
         24(23-25)% increased Area Damage\n\
         Socketed Gems are Supported by Level 20 Concentrated Effect\n--------\nElder Item",
    )
    .unwrap();
    assert_eq!(
        decide_next_action(&elder_helm_a, &rec_conc, "").kind,
        DecisionKind::StopHit
    );
    assert_eq!(
        decide_next_action(&elder_helm_b, &rec_conc, "").kind,
        DecisionKind::StopHit
    );

    // 2. All 6 Nearby Enemy Helmet Auras: single-line label, correct sign, matches real PoE text
    let nearby_cases = [
        (
            "crusader",
            "lightning resistance",
            "{ Suffix Modifier \"of the Crusade\" — Elemental, Lightning, Resistance }\nEnemies within 6 metres have -9% to Lightning Resistance\n--------\nCrusader Item",
        ),
        (
            "redeemer",
            "cold resistance",
            "{ Suffix Modifier \"of Redemption\" — Elemental, Cold, Resistance }\nEnemies within 6 metres have -9% to Cold Resistance\n--------\nRedeemer Item",
        ),
        (
            "warlord",
            "fire resistance",
            "{ Suffix Modifier \"of the Conquest\" — Elemental, Fire, Resistance }\nEnemies within 6 metres have -9% to Fire Resistance\n--------\nWarlord Item",
        ),
        (
            "hunter",
            "chaos resistance",
            "{ Suffix Modifier \"of the Hunt\" — Chaos, Resistance }\nEnemies within 6 metres have -9% to Chaos Resistance\n--------\nHunter Item",
        ),
        (
            "shaper",
            "elemental damage",
            "{ Suffix Modifier \"of Shaping\" — Elemental, Damage }\nEnemies within 6 metres take 6% increased Elemental Damage\n--------\nShaper Item",
        ),
        (
            "elder",
            "physical damage",
            "{ Suffix Modifier \"of the Elder\" — Physical, Damage }\nEnemies within 6 metres take 9% increased Physical Damage\n--------\nElder Item",
        ),
    ];

    for (inf, q_txt, mod_block) in nearby_cases {
        let hits = db.search(&ModQuery {
            group: "Armour".into(),
            profile_id: Some("helmet_str".into()),
            ilvl: Some(86),
            kind_filter: Some("suffix".into()),
            active_influences: vec![inf.into()],
            text: format!("enemies within 6 metres {q_txt}"),
            include_blocked: false,
        });
        assert!(!hits.is_empty(), "missing nearby aura for {inf}");
        let mut ui = BuilderUi::new(BuilderSpec::default());
        ui.toggle_db_mod(&db, hits[0].entry_idx, ModRole::Want);
        let rec = parse_recipe_value(&compile_builder_recipe(&ui.spec).unwrap()).unwrap();
        let raw = format!(
            "Item Class: Helmets\nRarity: Magic\nRoyal Burgonet\n--------\nItem Level: 86\n--------\n{mod_block}"
        );
        let item = parse_item(&raw).unwrap();
        assert_eq!(
            decide_next_action(&item, &rec, "").kind,
            DecisionKind::StopHit,
            "nearby aura failed to match for {inf}"
        );
    }

    // 3. Scaled values (Hunter 15% regen instead of 900; Crusader 35-40 curse reduction instead of -40--35)
    let regen_hits = db.search(&ModQuery {
        group: "Armour".into(),
        profile_id: Some("body_armour_str".into()),
        ilvl: Some(86),
        kind_filter: None,
        active_influences: vec!["hunter".into()],
        text: "every 4 seconds regenerate".into(),
        include_blocked: false,
    });
    assert!(!regen_hits.is_empty());
    assert_eq!(db.mods[regen_hits[0].entry_idx].tiers[0].values, "15%");

    // 4. Zero non-armour false [ELEV] tags (weapons/jewellery cannot be elevated by Orb of Dominance)
    let armour_prefixes = ["body_armour_", "helmet_", "gloves_", "boots_"];
    for m in &db.mods {
        if m.elevated.is_some() {
            let has_armour_tag = m
                .spawn_weights
                .iter()
                .any(|(t, w)| *w > 0 && armour_prefixes.iter().any(|p| t.starts_with(p)));
            assert!(
                has_armour_tag,
                "non-armour mod falsely tagged [ELEV]: [{}] {}",
                m.source, m.label
            );
        }
    }
}

#[test]
fn orb_checklist_compilation_and_legacy_migration() {
    use poe_craft::recipe_builder::{
        BuilderModChoice, BuilderSpec, CraftOrb, MatchLogic, ModRole, compile_builder_recipe,
        infer_builder_spec_from_recipe,
    };

    let want_phys = BuilderModChoice {
        id: "pct_phys".into(),
        label: "#% increased Physical Damage".into(),
        regex: r"\A[^\n]*\d+(?:\.\d+)?(?:\([^)]*\))?% increased Physical Damage\z".into(),
        kind: "prefix".into(),
        max_tier: Some(1),
        role: ModRole::Want,
        group: 'A',
    };
    let want_spd = BuilderModChoice {
        id: "atk_spd".into(),
        label: "#% increased Attack Speed".into(),
        regex: r"% increased Attack Speed".into(),
        kind: "suffix".into(),
        max_tier: Some(1),
        role: ModRole::Want,
        group: 'A',
    };
    let excl_stun = BuilderModChoice {
        id: "bad_stun".into(),
        label: "reduced Enemy Stun Threshold".into(),
        regex: "reduced Enemy Stun Threshold".into(),
        kind: "suffix".into(),
        max_tier: None,
        role: ModRole::Exclude,
        group: 'A',
    };

    // 1. Legacy JSON migration from old `method` + `scour_rare` + `use_annul`
    let legacy_alt_aug: BuilderSpec = serde_json::from_value(serde_json::json!({
        "id": "legacy_1",
        "name": "Legacy AltAug",
        "method": "alt_aug",
        "scour_rare": true,
        "use_annul": false
    }))
    .unwrap();
    assert_eq!(
        legacy_alt_aug.orbs,
        vec![
            CraftOrb::Transmute,
            CraftOrb::Alt,
            CraftOrb::Aug,
            CraftOrb::Scour
        ]
    );

    let legacy_alt_no_scour: BuilderSpec = serde_json::from_value(serde_json::json!({
        "id": "legacy_2",
        "name": "Legacy Alt No Scour",
        "method": "alt_aug",
        "scour_rare": false
    }))
    .unwrap();
    assert_eq!(
        legacy_alt_no_scour.orbs,
        vec![CraftOrb::Transmute, CraftOrb::Alt, CraftOrb::Aug]
    );

    let legacy_regal_exalt: BuilderSpec = serde_json::from_value(serde_json::json!({
        "id": "legacy_3",
        "name": "Legacy RegalExalt",
        "method": "regal_exalt",
        "use_annul": true
    }))
    .unwrap();
    assert_eq!(
        legacy_regal_exalt.orbs,
        vec![
            CraftOrb::Transmute,
            CraftOrb::Alt,
            CraftOrb::Aug,
            CraftOrb::Regal,
            CraftOrb::Exalt,
            CraftOrb::Annul,
            CraftOrb::Scour
        ]
    );

    let legacy_chaos: BuilderSpec = serde_json::from_value(serde_json::json!({
        "id": "legacy_4",
        "name": "Legacy Chaos",
        "method": "chaos"
    }))
    .unwrap();
    assert_eq!(legacy_chaos.orbs, vec![CraftOrb::Chaos]);

    let legacy_alch_scour: BuilderSpec = serde_json::from_value(serde_json::json!({
        "id": "legacy_5",
        "name": "Legacy AlchScour",
        "method": "alch_scour"
    }))
    .unwrap();
    assert_eq!(
        legacy_alch_scour.orbs,
        vec![CraftOrb::Alch, CraftOrb::Scour]
    );

    // 2. Empty orbs validation fails with explicit error
    let empty_spec = BuilderSpec {
        orbs: vec![],
        mods: vec![want_phys.clone()],
        ..Default::default()
    };
    assert!(compile_builder_recipe(&empty_spec).is_err());

    // 3. Alt-only: requires ONLY "alt" orb; hits Magic -> StopHit; misses Magic -> Alt; Normal -> StopError
    let alt_only = BuilderSpec {
        orbs: vec![CraftOrb::Alt],
        mods: vec![want_phys.clone()],
        ..Default::default()
    };
    let rec_alt = parse_recipe_value(&compile_builder_recipe(&alt_only).unwrap()).unwrap();
    assert_eq!(rec_alt.orbs, vec!["alt"]);
    let magic_miss = parse_item(
        "Item Class: Warstaves\nRarity: Magic\nMaelström Staff\n--------\nItem Level: 86\n--------\n\
         { Prefix Modifier \"Heavy\" (Tier: 8) }\n50(40-49)% increased Physical Damage",
    )
    .unwrap();
    let d = decide_next_action(&magic_miss, &rec_alt, "");
    assert_eq!(d.kind, DecisionKind::Use);
    assert_eq!(d.orb.as_deref(), Some("alt"));
    let normal_item = parse_item(
        "Item Class: Warstaves\nRarity: Normal\nMaelström Staff\n--------\nItem Level: 86",
    )
    .unwrap();
    assert_eq!(
        decide_next_action(&normal_item, &rec_alt, "").kind,
        DecisionKind::StopError
    );

    // 4. Alt + Aug + Annul: Magic want + excluded brick -> Annul; clean Magic hit -> StopHit
    let alt_annul = BuilderSpec {
        orbs: vec![CraftOrb::Alt, CraftOrb::Aug, CraftOrb::Annul],
        mods: vec![want_phys.clone(), excl_stun.clone()],
        ..Default::default()
    };
    let rec_aa = parse_recipe_value(&compile_builder_recipe(&alt_annul).unwrap()).unwrap();
    assert_eq!(rec_aa.orbs, vec!["alt", "aug", "annul"]);
    let brick_magic = parse_item(
        "Item Class: Warstaves\nRarity: Magic\nMaelström Staff\n--------\nItem Level: 86\n--------\n\
         { Prefix Modifier \"Merciless\" (Tier: 1) }\n175(170-179)% increased Physical Damage\n\
         { Suffix Modifier \"of the Brawler\" (Tier: 4) }\n8(8-9)% reduced Enemy Stun Threshold",
    )
    .unwrap();
    let d_annul = decide_next_action(&brick_magic, &rec_aa, "");
    assert_eq!(d_annul.kind, DecisionKind::Use);
    assert_eq!(d_annul.orb.as_deref(), Some("annul"));

    let clean_magic = parse_item(
        "Item Class: Warstaves\nRarity: Magic\nMaelström Staff\n--------\nItem Level: 86\n--------\n\
         { Prefix Modifier \"Merciless\" (Tier: 1) }\n175(170-179)% increased Physical Damage",
    )
    .unwrap();
    assert_eq!(
        decide_next_action(&clean_magic, &rec_aa, "").kind,
        DecisionKind::StopHit
    );

    // 5. Chaos + Exalt + Annul: Rare partial hit w/ open slot -> Exalt; full/bricked -> Annul; miss -> Chaos
    let chaos_ex_annul = BuilderSpec {
        orbs: vec![CraftOrb::Chaos, CraftOrb::Exalt, CraftOrb::Annul],
        match_logic: MatchLogic::All,
        mods: vec![want_phys.clone(), want_spd.clone(), excl_stun.clone()],
        ..Default::default()
    };
    let rec_cea = parse_recipe_value(&compile_builder_recipe(&chaos_ex_annul).unwrap()).unwrap();
    assert_eq!(rec_cea.orbs, vec!["exalt", "annul", "chaos"]);

    let rare_partial_open = parse_item(
        "Item Class: Warstaves\nRarity: Rare\nDoom Pole\nMaelström Staff\n--------\nItem Level: 86\n--------\n\
         { Prefix Modifier \"Merciless\" (Tier: 1) }\n175(170-179)% increased Physical Damage\n\
         { Suffix Modifier \"of the Lynx\" (Tier: 4) }\n+25 to Dexterity",
    )
    .unwrap();
    let d_ex = decide_next_action(&rare_partial_open, &rec_cea, "");
    assert_eq!(d_ex.kind, DecisionKind::Use);
    assert_eq!(d_ex.orb.as_deref(), Some("exalt"));

    let rare_partial_bricked = parse_item(
        "Item Class: Warstaves\nRarity: Rare\nDoom Pole\nMaelström Staff\n--------\nItem Level: 86\n--------\n\
         { Prefix Modifier \"Merciless\" (Tier: 1) }\n175(170-179)% increased Physical Damage\n\
         { Suffix Modifier \"of the Brawler\" (Tier: 4) }\n8(8-9)% reduced Enemy Stun Threshold",
    )
    .unwrap();
    let d_an = decide_next_action(&rare_partial_bricked, &rec_cea, "");
    assert_eq!(d_an.kind, DecisionKind::Use);
    assert_eq!(d_an.orb.as_deref(), Some("annul"));

    let rare_miss = parse_item(
        "Item Class: Warstaves\nRarity: Rare\nDoom Pole\nMaelström Staff\n--------\nItem Level: 86\n--------\n\
         { Suffix Modifier \"of the Lynx\" (Tier: 4) }\n+25 to Dexterity",
    )
    .unwrap();
    let d_ch = decide_next_action(&rare_miss, &rec_cea, "");
    assert_eq!(d_ch.kind, DecisionKind::Use);
    assert_eq!(d_ch.orb.as_deref(), Some("chaos"));

    // 6. Alch + Scour + Exalt: Normal -> Alch, Magic -> Scour, Rare partial -> Exalt, Rare miss -> Scour
    let alch_scour_ex = BuilderSpec {
        orbs: vec![CraftOrb::Alch, CraftOrb::Scour, CraftOrb::Exalt],
        match_logic: MatchLogic::All,
        mods: vec![want_phys.clone(), want_spd.clone()],
        ..Default::default()
    };
    let rec_ase = parse_recipe_value(&compile_builder_recipe(&alch_scour_ex).unwrap()).unwrap();
    assert_eq!(
        decide_next_action(&normal_item, &rec_ase, "")
            .orb
            .as_deref(),
        Some("alch")
    );
    assert_eq!(
        decide_next_action(&magic_miss, &rec_ase, "").orb.as_deref(),
        Some("scour")
    );
    assert_eq!(
        decide_next_action(&rare_partial_open, &rec_ase, "")
            .orb
            .as_deref(),
        Some("exalt")
    );
    assert_eq!(
        decide_next_action(&rare_miss, &rec_ase, "").orb.as_deref(),
        Some("scour")
    );

    // 7. Essence + Exalt + Annul: Normal -> Essence, Rare miss -> Essence, Rare partial -> Exalt
    let ess_spec = BuilderSpec {
        orbs: vec![CraftOrb::Essence, CraftOrb::Exalt, CraftOrb::Annul],
        match_logic: MatchLogic::All,
        mods: vec![want_phys.clone(), want_spd.clone()],
        ..Default::default()
    };
    let rec_ess = parse_recipe_value(&compile_builder_recipe(&ess_spec).unwrap()).unwrap();
    assert_eq!(
        decide_next_action(&normal_item, &rec_ess, "")
            .orb
            .as_deref(),
        Some("essence")
    );
    assert_eq!(
        decide_next_action(&rare_miss, &rec_ess, "").orb.as_deref(),
        Some("essence")
    );
    assert_eq!(
        decide_next_action(&rare_partial_open, &rec_ess, "")
            .orb
            .as_deref(),
        Some("exalt")
    );

    // 8. Round-trip inference preserves custom orb checklist even without embedded builder metadata
    let mut rec_no_builder = rec_cea.clone();
    rec_no_builder.builder_spec = None;
    let inferred = infer_builder_spec_from_recipe(&rec_no_builder);
    assert_eq!(
        inferred.orbs,
        vec![CraftOrb::Exalt, CraftOrb::Annul, CraftOrb::Chaos]
    );
}

// =========================================================================
// Automated Multi-Step Crafting, Shift-Click, Stash Tabs & Dual-Item Tests
// =========================================================================

struct RecordingPlatform {
    pos: Mutex<Point>,
    events: Mutex<Vec<(String, Point)>>,
    shift_held: AtomicBool,
}

impl RecordingPlatform {
    fn new() -> Self {
        Self {
            pos: Mutex::new(Point { x: 500, y: 500 }),
            events: Mutex::new(Vec::new()),
            shift_held: AtomicBool::new(false),
        }
    }

    fn events(&self) -> Vec<(String, Point)> {
        self.events.lock().unwrap().clone()
    }
}

impl HyprLike for RecordingPlatform {
    fn get_cursor_pos(&self) -> Result<Point, String> {
        Ok(*self.pos.lock().unwrap())
    }
    fn move_cursor(&self, pt: Point) -> Result<(), String> {
        *self.pos.lock().unwrap() = pt;
        Ok(())
    }
    fn get_active_window(&self) -> Result<Value, String> {
        Ok(json!({ "class": "steam_app_238960", "title": "Path of Exile" }))
    }
    fn focus_window_matching(&self, _window_regex: &str) -> Result<bool, String> {
        Ok(true)
    }
}

impl VirtualInputLike for RecordingPlatform {
    fn left_click(&self) {
        let p = *self.pos.lock().unwrap();
        self.events.lock().unwrap().push(("left".into(), p));
    }
    fn right_click(&self) {
        let p = *self.pos.lock().unwrap();
        self.events.lock().unwrap().push(("right".into(), p));
    }
    fn micro_nudge(&self) {}
    fn press_ctrl_c(&self, _advanced: bool) {}
    fn shift_down(&self) {
        self.shift_held
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let p = *self.pos.lock().unwrap();
        self.events.lock().unwrap().push(("shift_down".into(), p));
    }
    fn shift_up(&self) {
        self.shift_held
            .store(false, std::sync::atomic::Ordering::SeqCst);
        let p = *self.pos.lock().unwrap();
        self.events.lock().unwrap().push(("shift_up".into(), p));
    }
}

#[test]
fn shift_click_fast_roll_and_raii_release() {
    let plat = RecordingPlatform::new();
    let alt_pos = Point { x: 100, y: 200 };
    let item_pos = Point { x: 800, y: 600 };

    let miss2 = "\
Item Class: Boots
Rarity: Magic
Fleet Two-Toned Boots
--------
Item Level: 86
--------
20% increased Movement Speed";

    let clip = FakeClipboard::new(&[MAGIC_BOOTS_MISS, miss2, MAGIC_BOOTS_HIT]);
    let rule = MatchRule::simple(
        "^35% increased movement",
        MatchMode::Mods,
        CurrencyKind::Alt,
    )
    .unwrap();
    let mut cfg = EngineConfig::new(alt_pos, item_pos, rule);
    cfg.post_click_delay_ms = 1;
    cfg.jitter_ms = 0;
    cfg.hover_settle_ms = 0;
    cfg.shift_click = true;

    let engine = AltSpamEngine::new(cfg, &plat, &plat, &clip, &NullNotifier);
    let stop = AtomicBool::new(false);
    let res = engine.run(&stop);
    assert_eq!(res.status, RunStatus::Hit);
    assert_eq!(res.rolls, 2);

    // Shift MUST be released after hitting!
    assert!(!plat.shift_held.load(std::sync::atomic::Ordering::SeqCst));

    let evs = plat.events();
    let right_clicks: Vec<_> = evs.iter().filter(|(k, _)| k == "right").collect();
    let left_clicks: Vec<_> = evs.iter().filter(|(k, _)| k == "left").collect();
    let shift_downs: Vec<_> = evs.iter().filter(|(k, _)| k == "shift_down").collect();
    let shift_ups: Vec<_> = evs.iter().filter(|(k, _)| k == "shift_up").collect();

    // Only ONE right-click on alt stack across 2 consecutive rolls thanks to Shift-click!
    assert_eq!(right_clicks.len(), 1);
    assert_eq!(right_clicks[0].1, alt_pos);
    assert_eq!(left_clicks.len(), 2);
    assert!(left_clicks.iter().all(|(_, p)| *p == item_pos));
    assert_eq!(shift_downs.len(), 1);
    assert_eq!(shift_ups.len(), 1);
}

#[test]
fn shift_click_copy_failure_falls_back_cleanly() {
    use std::sync::Arc;

    struct ShiftSensitiveClip<'a> {
        plat: &'a RecordingPlatform,
        items: Mutex<VecDeque<String>>,
    }
    impl ClipboardLike for ShiftSensitiveClip<'_> {
        fn copy_with_sentinel(
            &self,
            _emit_copy: &dyn Fn(),
            _timeout_ms: u64,
            _poll_ms: u64,
            _pre_copy_settle_ms: u64,
        ) -> Option<String> {
            // Simulate a WM/game setup where Ctrl+C returns None while Shift is held
            if self
                .plat
                .shift_held
                .load(std::sync::atomic::Ordering::SeqCst)
            {
                return None;
            }
            let mut q = self.items.lock().unwrap();
            if q.len() > 1 {
                q.pop_front()
            } else {
                q.front().cloned()
            }
        }
    }

    let plat = RecordingPlatform::new();
    let clip = ShiftSensitiveClip {
        plat: &plat,
        items: Mutex::new(VecDeque::from([
            MAGIC_BOOTS_MISS.to_string(),
            MAGIC_BOOTS_HIT.to_string(),
        ])),
    };
    let rule = MatchRule::simple(
        "^35% increased movement",
        MatchMode::Mods,
        CurrencyKind::Alt,
    )
    .unwrap();
    let mut cfg = EngineConfig::new(Point { x: 100, y: 100 }, Point { x: 700, y: 500 }, rule);
    cfg.post_click_delay_ms = 1;
    cfg.jitter_ms = 0;
    cfg.hover_settle_ms = 0;
    cfg.shift_click = true;

    let engine = AltSpamEngine::new(cfg, &plat, &plat, &clip, &NullNotifier);
    let stop = AtomicBool::new(false);
    let res = engine.run(&stop);
    assert_eq!(res.status, RunStatus::Hit);
    assert!(!plat.shift_held.load(std::sync::atomic::Ordering::SeqCst));
    let _ = Arc::new(0); // silence unused if needed
}

#[test]
fn coord_profile_stash_tabs_and_donor_roundtrip() {
    let dir = std::env::temp_dir().join("poe-craft-stash-test");
    let path = dir.join("coords.json");
    let _ = std::fs::remove_file(&path);

    let mut cur = BTreeMap::new();
    cur.insert("alt".into(), Point { x: 110, y: 210 });
    cur.insert("hunter_exalt".into(), Point { x: 310, y: 410 });
    cur.insert("essence".into(), Point { x: 250, y: 350 });

    let prof = CoordProfile::new(Point { x: 1200, y: 700 }, cur)
        .with_inventory_items(None, Some(Point { x: 1260, y: 700 }))
        .with_stash_tab("currency", Point { x: 50, y: 120 }, None)
        .with_stash_tab(
            "currency_exotic",
            Point { x: 200, y: 160 },
            Some("currency".into()),
        )
        .with_stash_tab("essence", Point { x: 50, y: 150 }, None)
        .with_orb_tab("alt", Some("currency".into()));

    save_profile(&prof, "default", &path).expect("save coords");
    let loaded = load_profile("default", &path).expect("load coords");
    assert_eq!(loaded.item_pos, Point { x: 1200, y: 700 });
    assert_eq!(loaded.donor_item_pos, Some(Point { x: 1260, y: 700 }));
    assert_eq!(loaded.stash_tabs.len(), 3);

    // Hunter Exalt defaults to currency_exotic with parent currency -> 2-click chain
    let chain = loaded.tab_click_chain_for_orb("hunter_exalt");
    assert_eq!(
        chain,
        vec![
            ("currency".to_string(), Point { x: 50, y: 120 }),
            ("currency_exotic".to_string(), Point { x: 200, y: 160 }),
        ]
    );
    // Essence defaults to essence tab
    assert_eq!(
        loaded.tab_click_chain_for_orb("essence"),
        vec![("essence".to_string(), Point { x: 50, y: 150 })]
    );
    // Setting explicit "none" disables tab switching for an orb (e.g. kept in inventory)
    let inv_prof = loaded.with_orb_tab("hunter_exalt", Some("none".into()));
    assert!(inv_prof.tab_click_chain_for_orb("hunter_exalt").is_empty());

    let _ = std::fs::remove_file(&path);
}

#[test]
fn parser_influences_and_mod_db_influence_mod_counting() {
    use poe_craft::mod_db::{ModDb, default_mod_db_file};

    let uninf_boots = "\
Item Class: Boots
Rarity: Normal
Two-Toned Boots
--------
Item Level: 86";
    let item_uninf = parse_item(uninf_boots).unwrap();
    assert!(item_uninf.is_uninfluenced());
    assert_eq!(item_uninf.can_apply_conqueror_exalt("hunter"), Ok(true));

    let frac_boots = "\
Item Class: Boots
Rarity: Rare
Test Boots
--------
Item Level: 86
--------
Fractured Item";
    let item_frac = parse_item(frac_boots).unwrap();
    assert!(item_frac.is_fractured_item);
    assert!(item_frac.can_apply_conqueror_exalt("hunter").is_err());

    let db = ModDb::load(&default_mod_db_file());

    // 1 Hunter mod (Tailwind only)
    let hunter_1 = "\
Item Class: Boots
Rarity: Magic
Two-Toned Boots of the Hunt
--------
Item Level: 86
--------
{ Suffix Modifier \"of the Hunt\" (Tier: 1) }
You have Tailwind if you have dealt a Critical Strike Recently
--------
Hunter Item";
    let it1 = parse_item(hunter_1).unwrap();
    assert_eq!(it1.can_apply_conqueror_exalt("hunter"), Ok(false));
    assert!(it1.can_apply_conqueror_exalt("redeemer").is_err());
    assert_eq!(db.count_influence_mods(&it1, "hunter"), 1);

    // 2 Hunter mods (Hunter's prefix + Tailwind suffix) -> MUST be detected as 2!
    let hunter_2 = "\
Item Class: Boots
Rarity: Magic
Hunter's Two-Toned Boots of the Hunt
--------
Item Level: 86
--------
{ Prefix Modifier \"Hunter's\" (Tier: 1) }
+25% to Chaos Resistance
{ Suffix Modifier \"of the Hunt\" (Tier: 1) }
You have Tailwind if you have dealt a Critical Strike Recently
--------
Hunter Item";
    let it2 = parse_item(hunter_2).unwrap();
    assert_eq!(db.count_influence_mods(&it2, "hunter"), 2);
}

#[test]
fn workflow_dual_item_recipe_engine_donor_and_target_merge_and_manual_verify() {
    use std::collections::BTreeSet;
    use std::sync::{Arc, mpsc};

    use poe_craft::guides::builtin_guides;
    use poe_craft::mod_db::{ModDb, default_mod_db_file};
    use poe_craft::workflow::{
        WorkflowCommand, WorkflowConfig, WorkflowEngine, WorkflowStepStatus,
    };

    let target_pos = Point { x: 1300, y: 700 };
    let donor_pos = Point { x: 1360, y: 700 };
    let tab_cur = Point { x: 40, y: 120 };
    let tab_exotic = Point { x: 200, y: 160 };
    let pos_alch = Point { x: 120, y: 220 };
    let pos_scour = Point { x: 140, y: 220 };
    let pos_trans = Point { x: 160, y: 220 };
    let pos_alt = Point { x: 180, y: 220 };
    let pos_aug = Point { x: 200, y: 220 };
    let pos_hunt_ex = Point { x: 300, y: 300 };
    let pos_red_ex = Point { x: 340, y: 300 };
    let pos_awak = Point { x: 380, y: 300 };

    let mut cur = BTreeMap::new();
    cur.insert("alch".into(), pos_alch);
    cur.insert("scour".into(), pos_scour);
    cur.insert("transmute".into(), pos_trans);
    cur.insert("alt".into(), pos_alt);
    cur.insert("aug".into(), pos_aug);
    cur.insert("hunter_exalt".into(), pos_hunt_ex);
    cur.insert("redeemer_exalt".into(), pos_red_ex);
    cur.insert("awakener".into(), pos_awak);

    let profile = CoordProfile::new(target_pos, cur)
        .with_inventory_items(None, Some(donor_pos))
        .with_stash_tab("currency", tab_cur, None)
        .with_stash_tab("currency_exotic", tab_exotic, Some("currency".into()));

    // Realistic dual-slot clipboard simulator keyed by current cursor position (donor_pos vs target_pos)!
    struct DualInventoryClip<'a> {
        plat: &'a RecordingPlatform,
        donor_pos: Point,
        target_pos: Point,
        donor_seq: Mutex<VecDeque<String>>,
        target_seq: Mutex<VecDeque<String>>,
        donor_cur: Mutex<String>,
        target_cur: Mutex<String>,
        donor_clicks: Mutex<usize>,
        target_clicks: Mutex<usize>,
    }

    impl<'a> DualInventoryClip<'a> {
        fn advance_for_click(&self, pt: Point) {
            if pt == self.donor_pos {
                *self.donor_clicks.lock().unwrap() += 1;
                if let Some(next) = self.donor_seq.lock().unwrap().pop_front() {
                    *self.donor_cur.lock().unwrap() = next;
                }
            } else if pt == self.target_pos {
                *self.target_clicks.lock().unwrap() += 1;
                if let Some(next) = self.target_seq.lock().unwrap().pop_front() {
                    *self.target_cur.lock().unwrap() = next;
                }
            }
        }
    }

    struct DualPlat<'a> {
        inner: &'a RecordingPlatform,
        on_left: Box<dyn Fn(Point) + Send + Sync + 'a>,
    }

    impl HyprLike for DualPlat<'_> {
        fn get_cursor_pos(&self) -> Result<Point, String> {
            self.inner.get_cursor_pos()
        }
        fn move_cursor(&self, pt: Point) -> Result<(), String> {
            self.inner.move_cursor(pt)
        }
        fn get_active_window(&self) -> Result<Value, String> {
            self.inner.get_active_window()
        }
        fn focus_window_matching(&self, window_regex: &str) -> Result<bool, String> {
            self.inner.focus_window_matching(window_regex)
        }
    }

    impl VirtualInputLike for DualPlat<'_> {
        fn left_click(&self) {
            self.inner.left_click();
            let p = self.inner.get_cursor_pos().unwrap();
            (self.on_left)(p);
        }
        fn right_click(&self) {
            self.inner.right_click();
        }
        fn micro_nudge(&self) {}
        fn press_ctrl_c(&self, advanced: bool) {
            self.inner.press_ctrl_c(advanced);
        }
        fn shift_down(&self) {
            self.inner.shift_down();
        }
        fn shift_up(&self) {
            self.inner.shift_up();
        }
    }

    impl ClipboardLike for DualInventoryClip<'_> {
        fn copy_with_sentinel(
            &self,
            _emit_copy: &dyn Fn(),
            _timeout_ms: u64,
            _poll_ms: u64,
            _pre_copy_settle_ms: u64,
        ) -> Option<String> {
            let p = self.plat.get_cursor_pos().unwrap();
            if p == self.donor_pos {
                Some(self.donor_cur.lock().unwrap().clone())
            } else if p == self.target_pos {
                Some(self.target_cur.lock().unwrap().clone())
            } else {
                None
            }
        }
    }

    // Donor sequence:
    // 0 (initial): Normal uninfluenced -> EnsureInfluence applies Alch -> Rare uninfluenced
    // -> EnsureInfluence applies Hunter Exalt -> Rare Hunter
    // -> RollBuilder (RecipeEngine on Donor): Scour -> Normal -> Transmute -> Magic (miss, no Tailwind) -> Alt -> Magic (1 Hunter mod: Tailwind ONLY -> HIT!)
    let donor_0_normal = "Item Class: Boots\nRarity: Normal\nSlink Boots\n--------\nItem Level: 86";
    let donor_1_rare = "Item Class: Boots\nRarity: Rare\nDoom Greaves\nSlink Boots\n--------\nItem Level: 86\n--------\n{ Prefix Modifier \"Vigorous\" (Tier: 3) }\n+60 to maximum Life";
    let donor_2_hunter_rare = "Item Class: Boots\nRarity: Rare\nDoom Greaves\nSlink Boots\n--------\nItem Level: 86\n--------\n{ Prefix Modifier \"Vigorous\" (Tier: 3) }\n+60 to maximum Life\n{ Suffix Modifier \"of the Hunt\" (Tier: 2) }\n10% increased Chaos Damage\n--------\nHunter Item";
    let donor_3_scoured = "Item Class: Boots\nRarity: Normal\nSlink Boots\n--------\nItem Level: 86\n--------\nHunter Item";
    let donor_4_two_hunter_mods = "Item Class: Boots\nRarity: Magic\nHunter's Slink Boots of the Bear\n--------\nItem Level: 86\n--------\n{ Prefix Modifier \"Hunter's\" (Tier: 1) }\n+25% to Chaos Resistance\n{ Suffix Modifier \"of the Bear\" (Tier: 5) }\n+20 to Strength\n--------\nHunter Item";
    let donor_5_tailwind_only = "Item Class: Boots\nRarity: Magic\nSlink Boots of the Hunt\n--------\nItem Level: 86\n--------\n{ Suffix Modifier \"of the Hunt\" (Tier: 1) }\nYou have Tailwind if you have dealt a Critical Strike Recently\n--------\nHunter Item";

    // Target sequence:
    // 0 (initial): Already Redeemer Magic miss -> EnsureInfluence SKIPS redeemer_exalt!
    // -> RollBuilder (RecipeEngine on Target): Alt -> Magic miss 2 -> Alt (Shift-click!) -> Redeemer Onslaught ONLY -> HIT!
    // -> CombineItems (Awakener's Orb): Merged Hunter+Redeemer Rare with Tailwind + Onslaught!
    let target_0_redeemer_miss1 = "Item Class: Boots\nRarity: Magic\nFleet Two-Toned Boots of the Polar Bear\n--------\nItem Level: 86\n--------\n{ Prefix Modifier \"Fleet\" (Tier: 4) }\n20% increased Movement Speed\n{ Suffix Modifier \"of the Polar Bear\" (Tier: 5) }\n+20% to Cold Resistance\n--------\nRedeemer Item";
    let target_1_redeemer_miss2 = "Item Class: Boots\nRarity: Magic\nStout Two-Toned Boots of the Bear\n--------\nItem Level: 86\n--------\n{ Prefix Modifier \"Stout\" (Tier: 5) }\n+30 to maximum Life\n{ Suffix Modifier \"of the Bear\" (Tier: 5) }\n+20 to Strength\n--------\nRedeemer Item";
    let target_2_onslaught_only = "Item Class: Boots\nRarity: Magic\nTwo-Toned Boots of Redemption\n--------\nItem Level: 86\n--------\n{ Suffix Modifier \"of Redemption\" (Tier: 1) }\n10% chance to gain Onslaught for 4 seconds on Kill\n--------\nRedeemer Item";
    let target_3_merged = "Item Class: Boots\nRarity: Rare\nViper Dash\nTwo-Toned Boots\n--------\nItem Level: 86\n--------\n{ Suffix Modifier \"of the Hunt\" (Tier: 1) }\nYou have Tailwind if you have dealt a Critical Strike Recently\n{ Suffix Modifier \"of Redemption\" (Tier: 1) }\n10% chance to gain Onslaught for 4 seconds on Kill\n--------\nHunter Item\nRedeemer Item";
    let target_4_with_elusive = "Item Class: Boots\nRarity: Rare\nViper Dash\nTwo-Toned Boots\n--------\nItem Level: 86\n--------\n{ Prefix Modifier \"Redeemer's\" (Tier: 1) }\n10% chance to gain Elusive on Critical Strike\n{ Suffix Modifier \"of the Hunt\" (Tier: 1) }\nYou have Tailwind if you have dealt a Critical Strike Recently\n{ Suffix Modifier \"of Redemption\" (Tier: 1) }\n10% chance to gain Onslaught for 4 seconds on Kill\n--------\nHunter Item\nRedeemer Item";
    let target_5_with_ms = "Item Class: Boots\nRarity: Rare\nViper Dash\nTwo-Toned Boots\n--------\nItem Level: 86\n--------\n{ Prefix Modifier \"Redeemer's\" (Tier: 1) }\n10% chance to gain Elusive on Critical Strike\n{ Prefix Modifier \"Cheetah's\" (Tier: 1) }\n30% increased Movement Speed\n{ Suffix Modifier \"of the Hunt\" (Tier: 1) }\nYou have Tailwind if you have dealt a Critical Strike Recently\n{ Suffix Modifier \"of Redemption\" (Tier: 1) }\n10% chance to gain Onslaught for 4 seconds on Kill\n--------\nHunter Item\nRedeemer Item";
    let target_6_with_bench_life = "Item Class: Boots\nRarity: Rare\nViper Dash\nTwo-Toned Boots\n--------\nItem Level: 86\n--------\n{ Prefix Modifier \"Redeemer's\" (Tier: 1) }\n10% chance to gain Elusive on Critical Strike\n{ Prefix Modifier \"Cheetah's\" (Tier: 1) }\n30% increased Movement Speed\n{ Master Crafted Prefix Modifier \"Upgraded\" }\n+70 to maximum Life (crafted)\n{ Suffix Modifier \"of the Hunt\" (Tier: 1) }\nYou have Tailwind if you have dealt a Critical Strike Recently\n{ Suffix Modifier \"of Redemption\" (Tier: 1) }\n10% chance to gain Onslaught for 4 seconds on Kill\n--------\nHunter Item\nRedeemer Item";

    let raw_plat = RecordingPlatform::new();
    let clip = Arc::new(DualInventoryClip {
        plat: &raw_plat,
        donor_pos,
        target_pos,
        donor_seq: Mutex::new(VecDeque::from([
            donor_1_rare.to_string(),
            donor_2_hunter_rare.to_string(),
            donor_3_scoured.to_string(),
            donor_4_two_hunter_mods.to_string(),
            donor_5_tailwind_only.to_string(),
        ])),
        target_seq: Mutex::new(VecDeque::from([
            target_1_redeemer_miss2.to_string(),
            target_2_onslaught_only.to_string(),
            target_3_merged.to_string(),
        ])),
        donor_cur: Mutex::new(donor_0_normal.to_string()),
        target_cur: Mutex::new(target_0_redeemer_miss1.to_string()),
        donor_clicks: Mutex::new(0),
        target_clicks: Mutex::new(0),
    });

    let clip_cb = Arc::clone(&clip);
    let plat = DualPlat {
        inner: &raw_plat,
        on_left: Box::new(move |pt| clip_cb.advance_for_click(pt)),
    };

    let guide = builtin_guides()
        .into_iter()
        .find(|g| g.id == "guide_tailwind_onslaught_boots")
        .expect("tailwind boots guide");
    assert!(guide.is_automatable());
    assert!(guide.needs_donor_item());

    let mut cfg = WorkflowConfig::new(
        guide.id.clone(),
        guide.title.clone(),
        guide.to_workflow_steps(),
        BTreeSet::new(),
        profile,
    );
    cfg.mod_db = Some(Arc::new(ModDb::load(&default_mod_db_file())));
    cfg.post_click_delay_ms = 1;
    cfg.jitter_ms = 0;
    cfg.hover_settle_ms = 0;
    cfg.tab_switch_delay_ms = 0;
    cfg.stale_retry_delay_ms = 1;
    cfg.shift_click = true;

    let (cmd_tx, cmd_rx) = mpsc::channel::<WorkflowCommand>();
    let clip_wait = Arc::clone(&clip);
    let harvest_failed_once = Mutex::new(false);
    let donor_dominance_seen = Arc::new(AtomicBool::new(false));
    let donor_dominance_seen_cb = Arc::clone(&donor_dominance_seen);
    let target_dominance_seen = Arc::new(AtomicBool::new(false));
    let target_dominance_seen_cb = Arc::clone(&target_dominance_seen);

    let engine =
        WorkflowEngine::new(cfg, &plat, &plat, &*clip, &NullNotifier).with_on_update(move |st| {
            if let Some(ref prompt) = st.manual_prompt {
                // Step 2 (idx 2): Optional donor Tailwind elevation (Dominance) - skip.
                if prompt.step_idx == 2 && prompt.last_error.is_none() {
                    donor_dominance_seen_cb.store(true, std::sync::atomic::Ordering::SeqCst);
                    let _ = cmd_tx.send(WorkflowCommand::VerifyAndContinue);
                // Step 5 (idx 5): Optional target Onslaught elevation (Dominance) - merge now.
                } else if prompt.step_idx == 5 && prompt.last_error.is_none() {
                    target_dominance_seen_cb.store(true, std::sync::atomic::Ordering::SeqCst);
                    let _ = cmd_tx.send(WorkflowCommand::VerifyAndContinue);
                } else if prompt.step_idx == 7 {
                    // Harvest Elusive -> first send Verify BEFORE Elusive is added so we test rejection!
                    let mut tried = harvest_failed_once.lock().unwrap();
                    if !*tried && prompt.last_error.is_none() {
                        *tried = true;
                        let _ = cmd_tx.send(WorkflowCommand::VerifyAndContinue);
                    } else if prompt.last_error.is_some() {
                        // Now user completed Harvest Elusive -> update target item and verify again!
                        *clip_wait.target_cur.lock().unwrap() = target_4_with_elusive.to_string();
                        let _ = cmd_tx.send(WorkflowCommand::VerifyAndContinue);
                    }
                } else if prompt.step_idx == 8 && prompt.last_error.is_none() {
                    // Veiled MS completed
                    *clip_wait.target_cur.lock().unwrap() = target_5_with_ms.to_string();
                    let _ = cmd_tx.send(WorkflowCommand::VerifyAndContinue);
                } else if prompt.step_idx == 9 && prompt.last_error.is_none() {
                    // Bench Life completed
                    *clip_wait.target_cur.lock().unwrap() = target_6_with_bench_life.to_string();
                    let _ = cmd_tx.send(WorkflowCommand::VerifyAndContinue);
                } else if prompt.awaiting_confirm {
                    let _ = cmd_tx.send(WorkflowCommand::Confirm);
                } else if prompt.last_error.is_some() {
                    let _ = cmd_tx.send(WorkflowCommand::VerifyAndContinue);
                }
            }
            // Sanity: steps vec stays aligned
            assert!(!st.steps.is_empty());
            let _ = WorkflowStepStatus::WaitingForUser;
        });

    let stop = AtomicBool::new(false);
    let res = engine.run(&stop, &cmd_rx);
    assert_eq!(
        res.status,
        RunStatus::Hit,
        "workflow failed: {}",
        res.message
    );
    assert!(
        donor_dominance_seen.load(std::sync::atomic::Ordering::SeqCst),
        "must pause after donor roll to ask user whether to elevate donor tailwind"
    );
    assert!(
        target_dominance_seen.load(std::sync::atomic::Ordering::SeqCst),
        "must pause after target roll to ask user whether to merge or elevate onslaught"
    );
    assert_eq!(res.completed_steps, vec![0, 1, 2, 3, 4, 5, 6, 7, 8, 9]);

    // Verify EnsureInfluence applied hunter_exalt to Donor, skipped redeemer_exalt on Target!
    assert_eq!(res.spent.get("hunter_exalt").copied(), Some(1));
    assert_eq!(res.spent.get("redeemer_exalt").copied(), None);
    // Verify RecipeEngine rolled BOTH Donor (scour + transmute + alt past 2-hunter-mod roll!) AND Target (2 alts!)
    assert_eq!(res.spent.get("scour").copied(), Some(1));
    assert_eq!(res.spent.get("transmute").copied(), Some(1));
    assert_eq!(res.spent.get("alt").copied(), Some(3)); // 1 on donor + 2 on target
    // Verify Awakener's Orb merged Donor -> Target!
    assert_eq!(res.spent.get("awakener").copied(), Some(1));
    // Verify Shift was cleanly released at the end!
    assert!(
        !raw_plat
            .shift_held
            .load(std::sync::atomic::Ordering::SeqCst)
    );

    // Verify exact Awakener's Orb click order: right(awakener) -> left(donor_pos) -> left(target_pos)
    let evs = raw_plat.events();
    let awak_idx = evs
        .iter()
        .position(|(k, p)| k == "right" && *p == pos_awak)
        .expect("awakener right click");
    assert_eq!(evs[awak_idx + 1], ("left".into(), donor_pos));
    assert_eq!(evs[awak_idx + 2], ("left".into(), target_pos));

    // Verify calibrated stash tab switches occurred (currency -> currency_exotic before hunter_exalt!)
    assert!(evs.iter().any(|(k, p)| k == "left" && *p == tab_cur));
    assert!(evs.iter().any(|(k, p)| k == "left" && *p == tab_exotic));
}

#[test]
fn recipe_engine_shift_click_switches_orbs_and_stash_tabs() {
    let plat = RecordingPlatform::new();
    let item_pos = Point { x: 900, y: 650 };
    let alt_pos = Point { x: 120, y: 200 };
    let aug_pos = Point { x: 160, y: 200 };
    let tab_cur = Point { x: 40, y: 110 };

    let raw_recipe = json!({
        "id": "shift_alt_aug_test",
        "name": "Shift Alt+Aug Test",
        "copy_mode": "standard",
        "orbs": ["alt", "aug"],
        "matchers": { "goal": { "regex": "^35% increased movement", "mode": "mods" } },
        "rules": [
            { "name": "Hit", "if": { "matches": ["goal"] }, "do": "stop_hit:ok" },
            { "name": "Aug 1-mod", "if": { "rarity": "Magic", "max_mods": 1 }, "do": "use:aug" },
            { "name": "Alt", "if": { "rarity": "Magic" }, "do": "use:alt" }
        ]
    });
    let rec = parse_recipe_value(&raw_recipe).unwrap();

    let two_mod_miss1 = "Item Class: Boots\nRarity: Magic\nFleet Boots of the Bear\n--------\n15% increased Movement Speed\n+10 to Strength";
    let two_mod_miss2 = "Item Class: Boots\nRarity: Magic\nStout Boots of the Fox\n--------\n+20 to maximum Life\n+12 to Dexterity";
    let one_mod_miss =
        "Item Class: Boots\nRarity: Magic\nStout Boots\n--------\n+20 to maximum Life";
    // Initial: 2-mod miss1 -> use:alt (pick up alt + shift_down + left)
    // Next:    2-mod miss2 -> use:alt (REUSE held shift! NO second right_click on alt!)
    // Next:    1-mod miss  -> use:aug (release shift -> right_click aug -> left)
    // Next:    MAGIC_BOOTS_HIT -> StopHit!
    let clip = FakeClipboard::new(&[two_mod_miss1, two_mod_miss2, one_mod_miss, MAGIC_BOOTS_HIT]);

    let mut orbs = BTreeMap::new();
    orbs.insert("alt".into(), alt_pos);
    orbs.insert("aug".into(), aug_pos);

    let mut cfg = RecipeEngineConfig::new(rec, orbs, item_pos, String::new());
    cfg.post_click_delay_ms = 1;
    cfg.jitter_ms = 0;
    cfg.hover_settle_ms = 0;
    cfg.tab_switch_delay_ms = 0;
    cfg.shift_click = true;
    cfg.stash_tabs.insert(
        "currency".into(),
        poe_craft::config::StashTabEntry {
            pos: tab_cur,
            parent_tab: None,
        },
    );

    let engine = RecipeEngine::new(cfg, &plat, &plat, &clip, &NullNotifier);
    let stop = AtomicBool::new(false);
    let res = engine.run(&stop);
    assert_eq!(res.status, RunStatus::Hit);
    assert_eq!(res.steps, 3);
    assert!(!plat.shift_held.load(std::sync::atomic::Ordering::SeqCst));

    let evs = plat.events();
    let alt_pickups = evs
        .iter()
        .filter(|(k, p)| k == "right" && *p == alt_pos)
        .count();
    let aug_pickups = evs
        .iter()
        .filter(|(k, p)| k == "right" && *p == aug_pos)
        .count();
    let tab_clicks = evs
        .iter()
        .filter(|(k, p)| k == "left" && *p == tab_cur)
        .count();
    // 2 consecutive alts needed only 1 right-click pickup; switching to aug released shift & picked up aug;
    // currency tab clicked only once across all 3 steps!
    assert_eq!(alt_pickups, 1);
    assert_eq!(aug_pickups, 1);
    assert_eq!(tab_clicks, 1);
}

#[test]
fn stash_navigator_sibling_general_atlas_league_switching() {
    use poe_craft::config::{StashNavigator, StashTabEntry};

    let tab_cur = Point { x: 40, y: 100 };
    let tab_gen = Point { x: 140, y: 145 };
    let tab_atlas = Point { x: 210, y: 145 };
    let tab_league = Point { x: 280, y: 145 };
    let tab_ess = Point { x: 40, y: 130 };

    let mut tabs = BTreeMap::new();
    tabs.insert(
        "currency".into(),
        StashTabEntry {
            pos: tab_cur,
            parent_tab: None,
        },
    );
    tabs.insert(
        "currency_general".into(),
        StashTabEntry {
            pos: tab_gen,
            parent_tab: Some("currency".into()),
        },
    );
    tabs.insert(
        "currency_atlas".into(),
        StashTabEntry {
            pos: tab_atlas,
            parent_tab: Some("currency".into()),
        },
    );
    tabs.insert(
        "currency_league".into(),
        StashTabEntry {
            pos: tab_league,
            parent_tab: Some("currency".into()),
        },
    );
    tabs.insert(
        "essence".into(),
        StashTabEntry {
            pos: tab_ess,
            parent_tab: None,
        },
    );
    let orb_tabs = BTreeMap::new();

    let plat = RecordingPlatform::new();
    let stop = AtomicBool::new(false);
    let mut nav = StashNavigator::new(0, 0, false);

    // 1. First switch to alt (General): clicks outer Currency THEN General
    assert!(
        !nav.ensure_tab_for_orb("alt", &tabs, &orb_tabs, &plat, &plat, &stop)
            .unwrap()
    );
    // 2. Sibling switch to hunter_exalt (Atlas): clicks ONLY Atlas (NOT outer Currency!)
    assert!(
        !nav.ensure_tab_for_orb("hunter_exalt", &tabs, &orb_tabs, &plat, &plat, &stop)
            .unwrap()
    );
    // 3. Sibling switch to enkindling (League): clicks ONLY League
    assert!(
        !nav.ensure_tab_for_orb("enkindling", &tabs, &orb_tabs, &plat, &plat, &stop)
            .unwrap()
    );
    // 4. Sibling switch back to scour (General): clicks ONLY General!
    assert!(
        !nav.ensure_tab_for_orb("scour", &tabs, &orb_tabs, &plat, &plat, &stop)
            .unwrap()
    );
    // 5. Switch to Essence (different parent): clicks Essence
    assert!(
        !nav.ensure_tab_for_orb("essence", &tabs, &orb_tabs, &plat, &plat, &stop)
            .unwrap()
    );
    // 6. Switch from Essence -> Awakener (Atlas): clicks Currency THEN Atlas!
    assert!(
        !nav.ensure_tab_for_orb("awakener", &tabs, &orb_tabs, &plat, &plat, &stop)
            .unwrap()
    );

    let clicked_pts: Vec<Point> = plat
        .events()
        .into_iter()
        .filter(|(k, _)| k == "left")
        .map(|(_, p)| p)
        .collect();
    assert_eq!(
        clicked_pts,
        vec![
            tab_cur, tab_gen,    // alt
            tab_atlas,  // hunter_exalt (sibling!)
            tab_league, // enkindling (sibling!)
            tab_gen,    // scour (sibling back to General!)
            tab_ess,    // essence
            tab_cur, tab_atlas, // awakener (from Essence -> Currency -> Atlas!)
        ]
    );

    // Custom tabs named "atlas" / "league" also auto-discover without explicit orb_tabs!
    let custom_prof = CoordProfile::new(Point { x: 900, y: 600 }, BTreeMap::new())
        .with_stash_tab("atlas", tab_atlas, None)
        .with_stash_tab("league", tab_league, None);
    assert_eq!(
        custom_prof.resolve_tab_for_orb("hunter_exalt"),
        Some("atlas")
    );
    assert_eq!(custom_prof.resolve_tab_for_orb("awakener"), Some("atlas"));
    assert_eq!(custom_prof.resolve_tab_for_orb("veiled"), Some("league"));
    assert_eq!(
        custom_prof.resolve_tab_for_orb("enkindling"),
        Some("league")
    );
}

#[test]
fn clipboard_orb_discovery_finds_hunter_exalt_on_atlas_subtab_and_aborts_when_missing() {
    use poe_craft::config::{StashNavigator, StashTabEntry};

    let tab_cur = Point { x: 40, y: 100 };
    let tab_gen = Point { x: 140, y: 145 };
    let tab_atlas = Point { x: 210, y: 145 };
    let tab_league = Point { x: 280, y: 145 };
    let orb_slot_pos = Point { x: 300, y: 300 };

    let mut tabs = BTreeMap::new();
    tabs.insert(
        "currency".into(),
        StashTabEntry {
            pos: tab_cur,
            parent_tab: None,
        },
    );
    tabs.insert(
        "currency_general".into(),
        StashTabEntry {
            pos: tab_gen,
            parent_tab: Some("currency".into()),
        },
    );
    tabs.insert(
        "currency_atlas".into(),
        StashTabEntry {
            pos: tab_atlas,
            parent_tab: Some("currency".into()),
        },
    );
    tabs.insert(
        "currency_league".into(),
        StashTabEntry {
            pos: tab_league,
            parent_tab: Some("currency".into()),
        },
    );

    // Simulated stash where the same pixel (300, 300) shows:
    // - Chaos Orb on General
    // - Hunter's Exalted Orb on Atlas
    // - Veiled Orb on League
    struct TabAwareStashClip<'a> {
        plat: &'a RecordingPlatform,
        tab_gen: Point,
        tab_atlas: Point,
        tab_league: Point,
        orb_pos: Point,
        open_subtab: Mutex<&'static str>,
    }

    impl TabAwareStashClip<'_> {
        fn on_left(&self, pt: Point) {
            if pt == self.tab_gen {
                *self.open_subtab.lock().unwrap() = "general";
            } else if pt == self.tab_atlas {
                *self.open_subtab.lock().unwrap() = "atlas";
            } else if pt == self.tab_league {
                *self.open_subtab.lock().unwrap() = "league";
            }
        }
    }

    impl ClipboardLike for TabAwareStashClip<'_> {
        fn copy_with_sentinel(
            &self,
            _emit_copy: &dyn Fn(),
            _timeout_ms: u64,
            _poll_ms: u64,
            _pre_copy_settle_ms: u64,
        ) -> Option<String> {
            if self.plat.get_cursor_pos().ok()? != self.orb_pos {
                return None;
            }
            match *self.open_subtab.lock().unwrap() {
                "general" => Some("Item Class: Stackable Currency\nRarity: Currency\nChaos Orb\n--------\nStack Size: 100/20".into()),
                "atlas" => Some("Item Class: Stackable Currency\nRarity: Currency\nHunter's Exalted Orb\n--------\nStack Size: 2/20".into()),
                "league" => Some("Item Class: Stackable Currency\nRarity: Currency\nVeiled Orb\n--------\nStack Size: 1/20".into()),
                _ => None,
            }
        }
    }

    struct HookPlat<'a> {
        inner: &'a RecordingPlatform,
        clip: &'a TabAwareStashClip<'a>,
    }
    impl HyprLike for HookPlat<'_> {
        fn get_cursor_pos(&self) -> Result<Point, String> {
            self.inner.get_cursor_pos()
        }
        fn move_cursor(&self, pt: Point) -> Result<(), String> {
            self.inner.move_cursor(pt)
        }
        fn get_active_window(&self) -> Result<Value, String> {
            self.inner.get_active_window()
        }
        fn focus_window_matching(&self, r: &str) -> Result<bool, String> {
            self.inner.focus_window_matching(r)
        }
    }
    impl VirtualInputLike for HookPlat<'_> {
        fn left_click(&self) {
            self.inner.left_click();
            self.clip.on_left(self.inner.get_cursor_pos().unwrap());
        }
        fn right_click(&self) {
            self.inner.right_click();
        }
        fn micro_nudge(&self) {}
        fn press_ctrl_c(&self, adv: bool) {
            self.inner.press_ctrl_c(adv);
        }
        fn shift_down(&self) {
            self.inner.shift_down();
        }
        fn shift_up(&self) {
            self.inner.shift_up();
        }
    }

    let raw_plat = RecordingPlatform::new();
    let clip = TabAwareStashClip {
        plat: &raw_plat,
        tab_gen,
        tab_atlas,
        tab_league,
        orb_pos: orb_slot_pos,
        open_subtab: Mutex::new("general"),
    };
    let plat = HookPlat {
        inner: &raw_plat,
        clip: &clip,
    };
    let stop = AtomicBool::new(false);
    let mut nav = StashNavigator::new(0, 0, false);

    // Currently on General (Chaos Orb at 300,300), looking for Hunter's Exalted Orb:
    // Auto-probes calibrated tabs -> discovers Hunter's Exalted Orb on currency_atlas!
    let aborted = nav
        .verify_and_discover_orb_on_tabs(
            "hunter_exalt",
            orb_slot_pos,
            &tabs,
            &plat,
            &plat,
            &clip,
            50,
            &stop,
        )
        .expect("should discover hunter_exalt on currency_atlas");
    assert!(!aborted);
    assert_eq!(nav.active_tab(), Some("currency_atlas"));
    assert_eq!(
        nav.discovered_tab_for_orb("hunter_exalt"),
        Some("currency_atlas")
    );

    // Looking for Veiled Orb -> discovers it on currency_league!
    let aborted2 = nav
        .verify_and_discover_orb_on_tabs(
            "veiled",
            orb_slot_pos,
            &tabs,
            &plat,
            &plat,
            &clip,
            50,
            &stop,
        )
        .expect("should discover veiled on currency_league");
    assert!(!aborted2);
    assert_eq!(nav.active_tab(), Some("currency_league"));
    assert_eq!(
        nav.discovered_tab_for_orb("veiled"),
        Some("currency_league")
    );

    // Looking for Awakener's Orb (not present on ANY tab!) -> errors safely BEFORE any right-click!
    let err = nav
        .verify_and_discover_orb_on_tabs(
            "awakener",
            orb_slot_pos,
            &tabs,
            &plat,
            &plat,
            &clip,
            50,
            &stop,
        )
        .unwrap_err();
    assert!(err.contains("Awakener's Orb"), "unexpected err: {err}");
    assert!(
        err.contains("Currency → Atlas"),
        "missing Atlas hint: {err}"
    );
    assert!(
        !raw_plat.events().iter().any(|(k, _)| k == "right"),
        "must never right-click wrong or missing orb"
    );
}

#[test]
fn recipe_engine_shift_suppressing_advanced_copy_never_rolls_over_tailwind() {
    use poe_craft::guides::builtin_guides;
    use poe_craft::mod_db::{ModDb, default_mod_db_file};
    use poe_craft::workflow::{WorkflowStepKind, compile_roll_builder_recipe};
    use std::sync::Arc;

    // Extract the EXACT Hunter Boots Tailwind recipe from the built-in guide!
    let guide = builtin_guides()
        .into_iter()
        .find(|g| g.id == "guide_tailwind_onslaught_boots")
        .unwrap();
    let recipe = guide
        .steps
        .iter()
        .find_map(|s| match &s.automation {
            Some(WorkflowStepKind::RollBuilder {
                spec,
                max_influence_mods,
                ..
            }) if spec.influences.iter().any(|i| i == "hunter") => {
                Some(compile_roll_builder_recipe(spec, *max_influence_mods).unwrap())
            }
            _ => None,
        })
        .expect("Hunter Tailwind step");

    // Simulate real PoE behavior:
    // - When Shift is NOT held: Ctrl+Alt+C returns full Advanced Mod Descriptions (`{ Prefix/Suffix Modifier ... }`).
    // - When Shift IS held: Ctrl+Alt+Shift+C degrades to plain Ctrl+C (NO `{ Prefix/Suffix Modifier ... }` headers!).
    struct PoEShiftDegradingClip<'a> {
        plat: &'a RecordingPlatform,
        roll_idx: Mutex<usize>,
        plain_states: Vec<String>,
        adv_states: Vec<String>,
    }

    impl ClipboardLike for PoEShiftDegradingClip<'_> {
        fn copy_with_sentinel(
            &self,
            _emit_copy: &dyn Fn(),
            _timeout_ms: u64,
            _poll_ms: u64,
            _pre_copy_settle_ms: u64,
        ) -> Option<String> {
            let idx = (*self.roll_idx.lock().unwrap()).min(self.adv_states.len() - 1);
            if self
                .plat
                .shift_held
                .load(std::sync::atomic::Ordering::SeqCst)
            {
                Some(self.plain_states[idx].clone())
            } else {
                Some(self.adv_states[idx].clone())
            }
        }
    }

    struct RollPlat<'a> {
        inner: &'a RecordingPlatform,
        item_pos: Point,
        clip: &'a PoEShiftDegradingClip<'a>,
    }
    impl HyprLike for RollPlat<'_> {
        fn get_cursor_pos(&self) -> Result<Point, String> {
            self.inner.get_cursor_pos()
        }
        fn move_cursor(&self, pt: Point) -> Result<(), String> {
            self.inner.move_cursor(pt)
        }
        fn get_active_window(&self) -> Result<Value, String> {
            self.inner.get_active_window()
        }
        fn focus_window_matching(&self, r: &str) -> Result<bool, String> {
            self.inner.focus_window_matching(r)
        }
    }
    impl VirtualInputLike for RollPlat<'_> {
        fn left_click(&self) {
            self.inner.left_click();
            if self.inner.get_cursor_pos().unwrap() == self.item_pos {
                *self.clip.roll_idx.lock().unwrap() += 1;
            }
        }
        fn right_click(&self) {
            self.inner.right_click();
        }
        fn micro_nudge(&self) {}
        fn press_ctrl_c(&self, adv: bool) {
            self.inner.press_ctrl_c(adv);
        }
        fn shift_down(&self) {
            self.inner.shift_down();
        }
        fn shift_up(&self) {
            self.inner.shift_up();
        }
    }

    let s0_plain = "Item Class: Boots\nRarity: Magic\nFleet Two-Toned Boots of the Bear\n--------\nItem Level: 86\n--------\n20% increased Movement Speed\n+20 to Strength\n--------\nHunter Item";
    let s0_adv = "Item Class: Boots\nRarity: Magic\nFleet Two-Toned Boots of the Bear\n--------\nItem Level: 86\n--------\n{ Prefix Modifier \"Fleet\" (Tier: 4) }\n20% increased Movement Speed\n{ Suffix Modifier \"of the Bear\" (Tier: 5) }\n+20 to Strength\n--------\nHunter Item";

    // Roll 1: 2-mod Magic junk (plain while Shift held -> must keep Shift held and fire Roll 2 fast!)
    let s1_plain = "Item Class: Boots\nRarity: Magic\nStout Two-Toned Boots of the Fox\n--------\nItem Level: 86\n--------\n+30 to maximum Life\n+18 to Dexterity\n--------\nHunter Item";
    let s1_adv = "Item Class: Boots\nRarity: Magic\nStout Two-Toned Boots of the Fox\n--------\nItem Level: 86\n--------\n{ Prefix Modifier \"Stout\" (Tier: 5) }\n+30 to maximum Life\n{ Suffix Modifier \"of the Fox\" (Tier: 5) }\n+18 to Dexterity\n--------\nHunter Item";

    // Roll 2: TAILWIND + normal Life prefix!
    // While Shift is held, PoE returns plain `s2_plain` (no `{ Suffix Modifier ... }`)!
    // Engine MUST catch Tailwind text via pre-screen, release Shift, re-copy `s2_adv`, and STOP HIT!
    let s2_plain = "Item Class: Boots\nRarity: Magic\nStout Two-Toned Boots of the Hunt\n--------\nItem Level: 86\n--------\n+30 to maximum Life\nYou have Tailwind if you have dealt a Critical Strike Recently\n--------\nHunter Item";
    let s2_adv = "Item Class: Boots\nRarity: Magic\nStout Two-Toned Boots of the Hunt\n--------\nItem Level: 86\n--------\n{ Prefix Modifier \"Stout\" (Tier: 5) }\n+30 to maximum Life\n{ Suffix Modifier \"of the Hunt\" — Speed, Critical }\nYou have Tailwind if you have dealt a Critical Strike Recently\n(Tailwind increases Action Speed by 8% for 4 seconds)\n--------\nHunter Item";

    // Roll 3 (should NEVER be reached — proves we did NOT roll over Tailwind!)
    let s3_plain = "Item Class: Boots\nRarity: Magic\nBricked Two-Toned Boots\n--------\nItem Level: 86\n--------\n+10 to maximum Mana\n--------\nHunter Item";

    let raw_plat = RecordingPlatform::new();
    let item_pos = Point { x: 1200, y: 700 };
    let alt_pos = Point { x: 150, y: 200 };
    let clip = PoEShiftDegradingClip {
        plat: &raw_plat,
        roll_idx: Mutex::new(0),
        plain_states: vec![
            s0_plain.into(),
            s1_plain.into(),
            s2_plain.into(),
            s3_plain.into(),
        ],
        adv_states: vec![s0_adv.into(), s1_adv.into(), s2_adv.into(), s3_plain.into()],
    };
    let plat = RollPlat {
        inner: &raw_plat,
        item_pos,
        clip: &clip,
    };

    let mut orbs = BTreeMap::new();
    orbs.insert("transmute".into(), Point { x: 110, y: 200 });
    orbs.insert("alt".into(), alt_pos);
    orbs.insert("aug".into(), Point { x: 190, y: 200 });
    orbs.insert("scour".into(), Point { x: 230, y: 200 });

    let mut cfg = RecipeEngineConfig::new(recipe, orbs, item_pos, String::new());
    cfg.post_click_delay_ms = 1;
    cfg.jitter_ms = 0;
    cfg.hover_settle_ms = 0;
    cfg.stale_retry_delay_ms = 1;
    cfg.shift_click = true;
    cfg.mod_db = Some(Arc::new(ModDb::load(&default_mod_db_file())));

    let engine = RecipeEngine::new(cfg, &plat, &plat, &clip, &NullNotifier);
    let stop = AtomicBool::new(false);
    let res = engine.run(&stop);

    assert_eq!(
        res.status,
        RunStatus::Hit,
        "must hit Tailwind, got: {}",
        res.message
    );
    assert_eq!(
        res.steps, 2,
        "must stop immediately on roll 2 without rolling over Tailwind!"
    );
    assert_eq!(
        *clip.roll_idx.lock().unwrap(),
        2,
        "must NOT click roll 3 over Tailwind!"
    );
    assert!(
        !raw_plat
            .shift_held
            .load(std::sync::atomic::Ordering::SeqCst)
    );

    // Verify fast Shift-click STILL worked: only 1 right-click on Alt across both rolls!
    let alt_pickups = raw_plat
        .events()
        .iter()
        .filter(|(k, p)| k == "right" && *p == alt_pos)
        .count();
    assert_eq!(alt_pickups, 1);
}

#[test]
fn recipe_engine_aborts_instead_of_overrolling_when_advanced_copy_unavailable() {
    let raw_recipe = json!({
        "id": "adv_only_test",
        "name": "Adv Only",
        "copy_mode": "advanced",
        "orbs": ["alt"],
        "matchers": { "tw": { "regex": "Tailwind", "kind": "suffix" } },
        "rules": [
            { "name": "Hit", "if": { "matches": ["tw"] }, "do": "stop_hit:ok" },
            { "name": "Alt", "if": { "rarity": "Magic" }, "do": "use:alt" }
        ]
    });
    let rec = parse_recipe_value(&raw_recipe).unwrap();

    // Plain Ctrl+C only (no `{ Suffix Modifier ... }` headers) even without Shift!
    let plain_boots = "Item Class: Boots\nRarity: Magic\nTwo-Toned Boots of the Hunt\n--------\nYou have Tailwind if you have dealt a Critical Strike Recently\n--------\nHunter Item";
    let clip = FakeClipboard::new(&[plain_boots]);
    let plat = RecordingPlatform::new();
    let mut orbs = BTreeMap::new();
    orbs.insert("alt".into(), Point { x: 100, y: 100 });

    let mut cfg = RecipeEngineConfig::new(rec, orbs, Point { x: 800, y: 600 }, String::new());
    cfg.post_click_delay_ms = 1;
    cfg.jitter_ms = 0;
    cfg.hover_settle_ms = 0;
    cfg.stale_retry_delay_ms = 1;

    let engine = RecipeEngine::new(cfg, &plat, &plat, &clip, &NullNotifier);
    let stop = AtomicBool::new(false);
    let res = engine.run(&stop);
    assert_eq!(res.status, RunStatus::Error);
    assert_eq!(
        res.steps, 0,
        "must refuse to roll when Ctrl+Alt+C lacks advanced headers!"
    );
    assert!(plat.events().is_empty(), "must never click currency!");
}

#[test]
fn parser_strips_multiline_parenthesized_reminder_on_tailwind() {
    let raw = "\
Item Class: Boots
Rarity: Magic
Slink Boots of the Hunt
--------
Item Level: 86
--------
{ Suffix Modifier \"of the Hunt\" — Speed, Critical }
You have Tailwind if you have dealt a Critical Strike Recently
(Tailwind increases Action Speed by 8% for 4 seconds.
Action Speed modifies the speed of all animations, including Attack, Cast, and Movement Speed)
(Recently refers to the past 4 seconds)
--------
Hunter Item";
    let item = parse_item(raw).expect("valid item");
    assert!(item.is_advanced);
    assert_eq!(item.mods.len(), 1);
    assert_eq!(
        item.mods[0].lines,
        vec!["You have Tailwind if you have dealt a Critical Strike Recently"]
    );
}

#[test]
fn alt_spam_engine_verifies_and_discovers_orb_across_subtabs() {
    use poe_craft::config::StashTabEntry;

    let tab_cur = Point { x: 40, y: 100 };
    let tab_gen = Point { x: 140, y: 145 };
    let tab_atlas = Point { x: 210, y: 145 };
    let alt_pos = Point { x: 120, y: 220 };
    let item_pos = Point { x: 900, y: 650 };

    struct AltSubtabClip<'a> {
        plat: &'a RecordingPlatform,
        tab_gen: Point,
        tab_atlas: Point,
        alt_pos: Point,
        item_pos: Point,
        open_subtab: Mutex<&'static str>,
        item_rolls: Mutex<VecDeque<String>>,
        cur_item: Mutex<String>,
    }
    impl AltSubtabClip<'_> {
        fn on_left(&self, pt: Point) {
            if pt == self.tab_gen {
                *self.open_subtab.lock().unwrap() = "general";
            } else if pt == self.tab_atlas {
                *self.open_subtab.lock().unwrap() = "atlas";
            } else if pt == self.item_pos
                && let Some(next) = self.item_rolls.lock().unwrap().pop_front()
            {
                *self.cur_item.lock().unwrap() = next;
            }
        }
    }
    impl ClipboardLike for AltSubtabClip<'_> {
        fn copy_with_sentinel(
            &self,
            _emit_copy: &dyn Fn(),
            _timeout_ms: u64,
            _poll_ms: u64,
            _pre_copy_settle_ms: u64,
        ) -> Option<String> {
            let p = self.plat.get_cursor_pos().ok()?;
            if p == self.item_pos {
                return Some(self.cur_item.lock().unwrap().clone());
            }
            if p == self.alt_pos {
                return match *self.open_subtab.lock().unwrap() {
                    "general" => Some("Item Class: Stackable Currency\nRarity: Currency\nOrb of Alteration\n--------\nStack Size: 500/20".into()),
                    "atlas" => Some("Item Class: Stackable Currency\nRarity: Currency\nHunter's Exalted Orb\n--------\nStack Size: 1/20".into()),
                    _ => None,
                };
            }
            None
        }
    }
    struct HookPlat<'a> {
        inner: &'a RecordingPlatform,
        clip: &'a AltSubtabClip<'a>,
    }
    impl HyprLike for HookPlat<'_> {
        fn get_cursor_pos(&self) -> Result<Point, String> {
            self.inner.get_cursor_pos()
        }
        fn move_cursor(&self, pt: Point) -> Result<(), String> {
            self.inner.move_cursor(pt)
        }
        fn get_active_window(&self) -> Result<Value, String> {
            self.inner.get_active_window()
        }
        fn focus_window_matching(&self, r: &str) -> Result<bool, String> {
            self.inner.focus_window_matching(r)
        }
    }
    impl VirtualInputLike for HookPlat<'_> {
        fn left_click(&self) {
            self.inner.left_click();
            self.clip.on_left(self.inner.get_cursor_pos().unwrap());
        }
        fn right_click(&self) {
            self.inner.right_click();
        }
        fn micro_nudge(&self) {}
        fn press_ctrl_c(&self, adv: bool) {
            self.inner.press_ctrl_c(adv);
        }
        fn shift_down(&self) {
            self.inner.shift_down();
        }
        fn shift_up(&self) {
            self.inner.shift_up();
        }
    }

    let raw_plat = RecordingPlatform::new();
    let clip = AltSubtabClip {
        plat: &raw_plat,
        tab_gen,
        tab_atlas,
        alt_pos,
        item_pos,
        open_subtab: Mutex::new("atlas"),
        item_rolls: Mutex::new(VecDeque::from([MAGIC_BOOTS_HIT.to_string()])),
        cur_item: Mutex::new(MAGIC_BOOTS_MISS.to_string()),
    };
    let plat = HookPlat {
        inner: &raw_plat,
        clip: &clip,
    };

    let rule = MatchRule::simple(
        "^35% increased movement",
        MatchMode::Mods,
        CurrencyKind::Alt,
    )
    .unwrap();
    let mut cfg = EngineConfig::new(alt_pos, item_pos, rule);
    cfg.post_click_delay_ms = 1;
    cfg.jitter_ms = 0;
    cfg.hover_settle_ms = 0;
    cfg.tab_switch_delay_ms = 0;
    cfg.verify_orb_before_pickup = true;
    cfg.stash_tabs.insert(
        "currency".into(),
        StashTabEntry {
            pos: tab_cur,
            parent_tab: None,
        },
    );
    cfg.stash_tabs.insert(
        "currency_general".into(),
        StashTabEntry {
            pos: tab_gen,
            parent_tab: Some("currency".into()),
        },
    );
    cfg.stash_tabs.insert(
        "currency_atlas".into(),
        StashTabEntry {
            pos: tab_atlas,
            parent_tab: Some("currency".into()),
        },
    );

    let engine = AltSpamEngine::new(cfg, &plat, &plat, &clip, &NullNotifier);
    let stop = AtomicBool::new(false);
    let res = engine.run(&stop);
    assert_eq!(
        res.status,
        RunStatus::Hit,
        "alt_spam failed: {}",
        res.message
    );
    assert_eq!(*clip.open_subtab.lock().unwrap(), "general");
}

#[test]
fn ctrl_alt_c_unscalable_value_and_inline_ranges_match_across_all_guides() {
    use poe_craft::guides::builtin_guides;
    use poe_craft::mod_db::{ModDb, default_mod_db_file};
    use poe_craft::recipe::decide_next_action_with_db;
    use poe_craft::workflow::{WorkflowStepKind, compile_roll_builder_recipe};

    let db = ModDb::load(&default_mod_db_file());
    let guides = builtin_guides();

    // 1. Guide 1 Step 2: Hunter Tailwind with real PoE `Ctrl+Alt+C` ` — Unscalable Value`,
    //    inline roll range `+32(30-39)`, multi-line nested-paren reminder, and PoE 3.26 `Memory Strands: 40`.
    let boots_guide = guides
        .iter()
        .find(|g| g.id == "guide_tailwind_onslaught_boots")
        .unwrap();
    let tailwind_recipe = boots_guide
        .steps
        .iter()
        .find_map(|s| match &s.automation {
            Some(WorkflowStepKind::RollBuilder {
                spec,
                max_influence_mods,
                ..
            }) if spec.influences.iter().any(|i| i == "hunter") => {
                Some(compile_roll_builder_recipe(spec, *max_influence_mods).unwrap())
            }
            _ => None,
        })
        .expect("tailwind step");

    let real_poe_tailwind = "\
Item Class: Boots
Rarity: Magic
Stout Two-Toned Boots of the Hunt
--------
Quality: +20% (augmented)
Armour: 151 (augmented)
Evasion Rating: 151 (augmented)
--------
Requirements:
Level: 70
Str: 62
Dex: 62
--------
Sockets: R-G-B-G
--------
Item Level: 86
--------
Memory Strands: 40
--------
{ Implicit Modifier — Elemental, Fire, Cold, Resistance }
+12(8-12)% to Fire and Cold Resistances (implicit)
--------
{ Prefix Modifier \"Stout\" (Tier: 5) — Life }
+32(30-39) to maximum Life
{ Suffix Modifier \"of the Hunt\" — Speed, Critical }
You have Tailwind if you have dealt a Critical Strike Recently — Unscalable Value
(Tailwind increases Action Speed by 8% (multiplicative)
for 4 seconds)
(Recently refers to the past 4 seconds)
--------
Hunter Item";

    let tw_item = parse_item(real_poe_tailwind).expect("parse tailwind");
    assert!(tw_item.is_advanced);
    assert_eq!(
        tw_item.explicit_lines,
        vec![
            "+32 to maximum Life",
            "You have Tailwind if you have dealt a Critical Strike Recently",
        ]
    );
    let dec = decide_next_action_with_db(&tw_item, &tailwind_recipe, "", Some(&db));
    assert_eq!(
        dec.kind,
        DecisionKind::StopHit,
        "Guide Step 2 must hit real Ctrl+Alt+C Tailwind with Unscalable Value, got: {dec:?}"
    );

    // 2. Guide 1 Step 4: Redeemer Onslaught with inline `(8-10)` AND ` — Unscalable Value`!
    let onslaught_recipe = boots_guide
        .steps
        .iter()
        .find_map(|s| match &s.automation {
            Some(WorkflowStepKind::RollBuilder {
                spec,
                max_influence_mods,
                ..
            }) if spec.influences.iter().any(|i| i == "redeemer") => {
                Some(compile_roll_builder_recipe(spec, *max_influence_mods).unwrap())
            }
            _ => None,
        })
        .expect("onslaught step");
    let real_poe_onslaught = "\
Item Class: Boots
Rarity: Magic
Two-Toned Boots of Redemption
--------
Item Level: 86
--------
{ Suffix Modifier \"of Redemption\" (Tier: 1) — Speed }
10(8-10)% chance to gain Onslaught for 4 seconds on Kill — Unscalable Value
(Onslaught grants 20% increased Attack, Cast, and Movement Speed)
--------
Redeemer Item";
    let ons_item = parse_item(real_poe_onslaught).expect("parse onslaught");
    let dec_ons = decide_next_action_with_db(&ons_item, &onslaught_recipe, "", Some(&db));
    assert_eq!(
        dec_ons.kind,
        DecisionKind::StopHit,
        "Guide Step 4 must hit Ctrl+Alt+C Onslaught with Unscalable Value, got: {dec_ons:?}"
    );

    // 3. Guide 1 Step 8 ModCheck (`\d+% increased Movement Speed`) with `30(30-35)%` inline roll range!
    let ms_spec = boots_guide
        .steps
        .iter()
        .find_map(|s| match &s.automation {
            Some(WorkflowStepKind::ManualWait {
                verify: Some(v), ..
            }) if v.required_mods.iter().any(|m| m.label == "Movement Speed") => Some(v.clone()),
            _ => None,
        })
        .expect("movement speed verify spec");
    let real_poe_merged_boots = "\
Item Class: Boots
Rarity: Rare
Viper Dash
Two-Toned Boots
--------
Item Level: 86
--------
{ Prefix Modifier \"Redeemer's\" (Tier: 1) }
10(8-10)% chance to gain Elusive on Critical Strike — Unscalable Value
{ Prefix Modifier \"Cheetah's\" (Tier: 2) }
30(30-35)% increased Movement Speed
{ Suffix Modifier \"of the Hunt\" — Speed, Critical }
You have Tailwind if you have dealt a Critical Strike Recently — Unscalable Value
{ Suffix Modifier \"of Redemption\" (Tier: 1) }
9(8-10)% chance to gain Onslaught for 4 seconds on Kill — Unscalable Value
--------
Hunter Item
Redeemer Item";
    let merged_item = parse_item(real_poe_merged_boots).expect("parse merged");
    let rep = ms_spec.evaluate(&merged_item, Some(&db));
    assert!(
        rep.passed,
        "Movement Speed ModCheck must pass on Ctrl+Alt+C `30(30-35)%` + Unscalable Value: {:?}",
        rep.failed_items
    );

    // 4. Guide 3: +1 to Level of all Skill Gems Amulet with ` — Unscalable Value`!
    let amulet_guide = guides
        .iter()
        .find(|g| g.id == "guide_plus2_amulet")
        .unwrap();
    let amulet_recipe = amulet_guide
        .steps
        .iter()
        .find_map(|s| match &s.automation {
            Some(WorkflowStepKind::RollBuilder {
                spec,
                max_influence_mods,
                ..
            }) => Some(compile_roll_builder_recipe(spec, *max_influence_mods).unwrap()),
            _ => None,
        })
        .expect("amulet +1 gems step");
    let real_poe_amulet = "\
Item Class: Amulets
Rarity: Magic
Exalter's Jade Amulet
--------
Item Level: 84
--------
{ Prefix Modifier \"Exalter's\" (Tier: 1) — Gem }
+1 to Level of all Skill Gems — Unscalable Value
--------";
    let amu_item = parse_item(real_poe_amulet).expect("parse amulet");
    let dec_amu = decide_next_action_with_db(&amu_item, &amulet_recipe, "", Some(&db));
    assert_eq!(
        dec_amu.kind,
        DecisionKind::StopHit,
        "+1 All Skill Gems with Unscalable Value must hit, got: {dec_amu:?}"
    );

    // 5. Guide 2: Warlord Chest -15 Mana Cost with ` — Unscalable Value`!
    let chest_guide = guides
        .iter()
        .find(|g| g.id == "guide_double_elevated_body_armour")
        .unwrap();
    let mana_recipe = chest_guide
        .steps
        .iter()
        .find_map(|s| match &s.automation {
            Some(WorkflowStepKind::RollBuilder {
                spec,
                max_influence_mods,
                ..
            }) if spec.influences.iter().any(|i| i == "warlord") => {
                Some(compile_roll_builder_recipe(spec, *max_influence_mods).unwrap())
            }
            _ => None,
        })
        .expect("warlord -15 mana step");
    let real_poe_chest = "\
Item Class: Body Armours
Rarity: Magic
Astral Plate of the Conquest
--------
Item Level: 85
--------
{ Suffix Modifier \"of the Conquest\" (Tier: 1) — Attack, Mana }
Socketed Attacks have -15 to Total Mana Cost — Unscalable Value
--------
Warlord Item";
    let chest_item = parse_item(real_poe_chest).expect("parse chest");
    let dec_chest = decide_next_action_with_db(&chest_item, &mana_recipe, "", Some(&db));
    assert_eq!(
        dec_chest.kind,
        DecisionKind::StopHit,
        "Warlord -15 Mana Cost with Unscalable Value must hit, got: {dec_chest:?}"
    );
}

#[test]
fn shift_fast_prescreen_catches_multiline_hybrid_mods_out_of_order() {
    use poe_craft::guides::builtin_guides;
    use poe_craft::recipe::{any_matcher_text_matches, can_fast_skip_non_advanced};
    use poe_craft::workflow::{WorkflowStepKind, compile_roll_builder_recipe};

    let flask_guide = builtin_guides()
        .into_iter()
        .find(|g| g.id == "guide_utility_flasks")
        .expect("mageblood flask guide");
    let flask_recipe = flask_guide
        .steps
        .iter()
        .find_map(|s| match &s.automation {
            Some(WorkflowStepKind::RollBuilder {
                spec,
                max_influence_mods,
                ..
            }) => Some(compile_roll_builder_recipe(spec, *max_influence_mods).unwrap()),
            _ => None,
        })
        .expect("flask roll step");

    // Plain `Ctrl+C` (what PoE returns when Shift is held!) with Alchemist's 2 lines separated
    // by a suffix line and in reverse order: must NEVER be fast-skipped!
    let plain_flask_hit = "\
Item Class: Utility Flasks
Rarity: Magic
Alchemist's Quicksilver Flask of the Armadillo
--------
Item Level: 84
--------
25% increased effect
55% increased Armour during Effect
25% reduced Duration";
    let item = parse_item(plain_flask_hit).expect("parse plain flask");
    assert!(!item.is_advanced);
    assert!(
        any_matcher_text_matches(&item, &flask_recipe, ""),
        "multi-line hybrid mod on plain Ctrl+C must trigger Shift-fast pre-screen!"
    );
    assert!(
        !can_fast_skip_non_advanced(&item, &flask_recipe, "", "alt"),
        "Shift-fast skip MUST refuse to skip a multi-line hybrid hit!"
    );
}

#[test]
fn poe_re_items_quoted_and_negated_queries_match_plain_and_advanced_items() {
    let adv_boots = "\
Item Class: Boots
Rarity: Magic
Cheetah's Two-Toned Boots of the Hunt
--------
Item Level: 86
--------
{ Prefix Modifier \"Cheetah's\" (Tier: 2) }
30(30-35)% increased Movement Speed
{ Suffix Modifier \"of the Hunt\" — Speed, Critical }
You have Tailwind if you have dealt a Critical Strike Recently — Unscalable Value
--------
Hunter Item";
    let item = parse_item(adv_boots).expect("parse adv boots");

    // Direct quoted `poe.re/items` output `"^y"` and `"^y|^y"`
    let r1 = MatchRule::simple("\"^y\"", MatchMode::Mods, CurrencyKind::Alt).unwrap();
    assert!(evaluate(&item, &r1).matched);

    let r2 = MatchRule::simple("\"^y|^y\"", MatchMode::Mods, CurrencyKind::Alt).unwrap();
    assert!(evaluate(&item, &r2).matched);

    // Combined poe.re AND + exclude query matching inline-range-stripped `30% increased Movement Speed`
    let r3 = MatchRule::simple(
        "\"3[05]% increased movement\" \"tailwind\" \"!reflect\"",
        MatchMode::Mods,
        CurrencyKind::Alt,
    )
    .unwrap();
    assert!(evaluate(&item, &r3).matched);

    // Negation properly excludes matching line
    let r4 = MatchRule::simple(
        "\"3[05]% increased movement\" \"!tailwind\"",
        MatchMode::Mods,
        CurrencyKind::Alt,
    )
    .unwrap();
    let m4 = evaluate(&item, &r4);
    assert!(!m4.matched);
    assert!(m4.excluded_by.is_some());
}

#[test]
fn map_unwanted_exclude_rejects_unscalable_and_positive_mod_lines() {
    // PoE tooltip lines render positive rolled values with a leading `+` (e.g. `+59% increased Atlas Drops in this Area`)
    // and trailing `— Unscalable Value` annotations. Cleaned mod lines must strip both so the stored
    // map-mod exclude regexes (which expect bare numbers / clean phrasing) actually match; otherwise the
    // map falls through to the primary `.*` rule and gets marked GOOD despite an unwanted mod.
    let atlas = clean_mod_line_for_matching("+59% increased Atlas Drops in this Area");
    let rarity = clean_mod_line_for_matching("+36% increased Rarity of Items found in this Area");
    let pack = clean_mod_line_for_matching("+23% increased Pack size");
    let exposure = clean_mod_line_for_matching("Players cannot inflict Exposure — Unscalable Value");

    assert_eq!(atlas, "59% increased Atlas Drops in this Area");
    assert_eq!(rarity, "36% increased Rarity of Items found in this Area");
    assert_eq!(pack, "23% increased Pack size");
    assert_eq!(exposure, "Players cannot inflict Exposure");

    let composite = "59% increased Atlas Drops in this Area\\n36% increased Rarity of Items found in this Area\\n23% increased Pack size\\nPlayers cannot inflict Exposure";
    let lines = poe_craft::mod_db::ModDb::split_mod_regex_lines(&composite);
    assert!(lines.iter().any(|l| l == "Players cannot inflict Exposure"));

    let rule = MatchRule::new(
        ".*".to_string(),
        MatchMode::Mods,
        Vec::new(),
        lines,
        false,
        false,
        false,
        CurrencyKind::Chaos,
    )
    .unwrap();
    let item = ParsedItem {
        explicit_lines: vec![atlas, rarity, pack, exposure],
        ..Default::default()
    };
    let result = evaluate(&item, &rule);
    assert!(!result.matched);
    assert!(result.excluded_by.is_some());
}

#[test]
fn parser_extracts_currency_stack_size_with_commas() {
    let alt_currency = "\
Item Class: Stackable Currency
Rarity: Currency
Orb of Alteration
--------
Stack Size: 1,250/5,000
--------
Reforges a magic item with new random modifiers";
    let item = parse_item(alt_currency).expect("parse currency");
    assert_eq!(item.stack_size, Some(1250));

    let single = "\
Item Class: Stackable Currency
Rarity: Currency
Awakener's Orb
--------
Stack Size: 1/20";
    let item2 = parse_item(single).expect("parse single");
    assert_eq!(item2.stack_size, Some(1));
}

#[test]
fn engines_detect_mid_roll_currency_depletion_as_insufficient_currency() {
    let alt_pos = Point { x: 120, y: 200 };
    let item_pos = Point { x: 900, y: 650 };
    let alt_tooltip = "Item Class: Stackable Currency\nRarity: Currency\nOrb of Alteration\n--------\nStack Size: 1/5,000";

    struct DepletingClip<'a> {
        plat: &'a RecordingPlatform,
        alt_pos: Point,
        item_pos: Point,
        remaining_alts: Mutex<usize>,
        cur_item: Mutex<String>,
        alt_tooltip: &'static str,
    }
    impl DepletingClip<'_> {
        fn on_left(&self, pt: Point) {
            if pt == self.item_pos {
                let mut rem = self.remaining_alts.lock().unwrap();
                if *rem > 0 {
                    *rem -= 1;
                    *self.cur_item.lock().unwrap() = format!(
                        "Item Class: Boots\nRarity: Magic\nStout Two-Toned Boots\n--------\n+{} to maximum Life",
                        20 + *rem
                    );
                }
            }
        }
    }
    impl ClipboardLike for DepletingClip<'_> {
        fn copy_with_sentinel(
            &self,
            _emit_copy: &dyn Fn(),
            _timeout_ms: u64,
            _poll_ms: u64,
            _pre_copy_settle_ms: u64,
        ) -> Option<String> {
            let pos = self.plat.get_cursor_pos().unwrap();
            if pos == self.alt_pos {
                if *self.remaining_alts.lock().unwrap() > 0 {
                    Some(self.alt_tooltip.to_string())
                } else {
                    None // empty currency slot!
                }
            } else if pos == self.item_pos {
                Some(self.cur_item.lock().unwrap().clone())
            } else {
                None
            }
        }
    }
    struct HookPlat<'a> {
        inner: &'a RecordingPlatform,
        clip: &'a DepletingClip<'a>,
    }
    impl HyprLike for HookPlat<'_> {
        fn get_cursor_pos(&self) -> Result<Point, String> {
            self.inner.get_cursor_pos()
        }
        fn move_cursor(&self, pt: Point) -> Result<(), String> {
            self.inner.move_cursor(pt)
        }
        fn get_active_window(&self) -> Result<Value, String> {
            self.inner.get_active_window()
        }
        fn focus_window_matching(&self, r: &str) -> Result<bool, String> {
            self.inner.focus_window_matching(r)
        }
    }
    impl VirtualInputLike for HookPlat<'_> {
        fn left_click(&self) {
            self.inner.left_click();
            self.clip.on_left(self.inner.get_cursor_pos().unwrap());
        }
        fn right_click(&self) {
            self.inner.right_click();
        }
        fn micro_nudge(&self) {}
        fn press_ctrl_c(&self, adv: bool) {
            self.inner.press_ctrl_c(adv);
        }
        fn shift_down(&self) {
            self.inner.shift_down();
        }
        fn shift_up(&self) {
            self.inner.shift_up();
        }
    }

    // 1. AltSpamEngine runs out after 2 rolls -> must stop immediately with InsufficientCurrency!
    let raw_plat = RecordingPlatform::new();
    let clip = DepletingClip {
        plat: &raw_plat,
        alt_pos,
        item_pos,
        remaining_alts: Mutex::new(2),
        cur_item: Mutex::new(MAGIC_BOOTS_MISS.to_string()),
        alt_tooltip,
    };
    let plat = HookPlat {
        inner: &raw_plat,
        clip: &clip,
    };
    let rule = MatchRule::simple("Tailwind", MatchMode::Mods, CurrencyKind::Alt).unwrap();
    let mut cfg = EngineConfig::new(alt_pos, item_pos, rule);
    cfg.post_click_delay_ms = 1;
    cfg.jitter_ms = 0;
    cfg.hover_settle_ms = 0;
    cfg.stale_retry_delay_ms = 1;
    cfg.shift_click = true;
    cfg.verify_orb_before_pickup = true;
    let res =
        AltSpamEngine::new(cfg, &plat, &plat, &clip, &NullNotifier).run(&AtomicBool::new(false));
    assert_eq!(
        res.status,
        RunStatus::InsufficientCurrency,
        "got: {}",
        res.message
    );
    assert_eq!(res.missing_orb.as_deref(), Some("alt"));
    assert!(
        !raw_plat
            .shift_held
            .load(std::sync::atomic::Ordering::SeqCst)
    );

    // 2. RecipeEngine runs out after 2 rolls -> must also stop immediately with InsufficientCurrency!
    let raw_plat2 = RecordingPlatform::new();
    let clip2 = DepletingClip {
        plat: &raw_plat2,
        alt_pos,
        item_pos,
        remaining_alts: Mutex::new(2),
        cur_item: Mutex::new(MAGIC_BOOTS_MISS.to_string()),
        alt_tooltip,
    };
    let plat2 = HookPlat {
        inner: &raw_plat2,
        clip: &clip2,
    };
    let recipe = parse_recipe_value(&json!({
        "id": "alt_only_deplete",
        "name": "Alt Only",
        "copy_mode": "standard",
        "orbs": ["alt"],
        "matchers": { "tw": { "regex": "Tailwind", "mode": "mods" } },
        "rules": [
            { "name": "Hit", "if": { "matches": ["tw"] }, "do": "stop_hit:ok" },
            { "name": "Alt", "if": { "rarity": "Magic" }, "do": "use:alt" }
        ]
    }))
    .unwrap();
    let mut orbs = BTreeMap::new();
    orbs.insert("alt".into(), alt_pos);
    let mut rcfg = RecipeEngineConfig::new(recipe, orbs, item_pos, String::new());
    rcfg.post_click_delay_ms = 1;
    rcfg.jitter_ms = 0;
    rcfg.hover_settle_ms = 0;
    rcfg.stale_retry_delay_ms = 1;
    rcfg.shift_click = true;
    rcfg.verify_orb_before_pickup = true;
    let rres =
        RecipeEngine::new(rcfg, &plat2, &plat2, &clip2, &NullNotifier).run(&AtomicBool::new(false));
    assert_eq!(
        rres.status,
        RunStatus::InsufficientCurrency,
        "got: {}",
        rres.message
    );
    assert_eq!(rres.missing_orb.as_deref(), Some("alt"));
    assert!(
        !raw_plat2
            .shift_held
            .load(std::sync::atomic::Ordering::SeqCst)
    );
}

#[test]
fn workflow_waits_for_insufficient_currency_and_resumes_after_restock() {
    use poe_craft::workflow::{
        ItemSlot, ManualStepKind, WorkflowCommand, WorkflowConfig, WorkflowEngine,
        WorkflowStepInput, WorkflowStepKind,
    };
    use std::collections::BTreeSet;
    use std::sync::{Arc, mpsc};

    let alt_pos = Point { x: 120, y: 200 };
    let item_pos = Point { x: 900, y: 650 };
    let alt_tooltip = "Item Class: Stackable Currency\nRarity: Currency\nOrb of Alteration\n--------\nStack Size: 50/5,000";

    struct RestockClip<'a> {
        plat: &'a RecordingPlatform,
        alt_pos: Point,
        item_pos: Point,
        stock: Mutex<usize>,
        rolls_done: Mutex<usize>,
        cur_item: Mutex<String>,
        alt_tooltip: &'static str,
    }
    impl RestockClip<'_> {
        fn on_left(&self, pt: Point) {
            if pt == self.item_pos {
                let mut stock = self.stock.lock().unwrap();
                if *stock > 0 {
                    *stock -= 1;
                    let mut r = self.rolls_done.lock().unwrap();
                    *r += 1;
                    if *r >= 2 {
                        *self.cur_item.lock().unwrap() = MAGIC_BOOTS_HIT.to_string();
                    } else {
                        *self.cur_item.lock().unwrap() = "Item Class: Boots\nRarity: Magic\nStout Two-Toned Boots\n--------\n+25 to maximum Life".into();
                    }
                }
            }
        }
    }
    impl ClipboardLike for RestockClip<'_> {
        fn copy_with_sentinel(
            &self,
            _emit_copy: &dyn Fn(),
            _timeout_ms: u64,
            _poll_ms: u64,
            _pre_copy_settle_ms: u64,
        ) -> Option<String> {
            let pos = self.plat.get_cursor_pos().unwrap();
            if pos == self.alt_pos {
                if *self.stock.lock().unwrap() > 0 {
                    Some(self.alt_tooltip.to_string())
                } else {
                    None
                }
            } else if pos == self.item_pos {
                Some(self.cur_item.lock().unwrap().clone())
            } else {
                None
            }
        }
    }
    struct HookPlat<'a> {
        inner: &'a RecordingPlatform,
        clip: Arc<RestockClip<'a>>,
    }
    impl HyprLike for HookPlat<'_> {
        fn get_cursor_pos(&self) -> Result<Point, String> {
            self.inner.get_cursor_pos()
        }
        fn move_cursor(&self, pt: Point) -> Result<(), String> {
            self.inner.move_cursor(pt)
        }
        fn get_active_window(&self) -> Result<Value, String> {
            self.inner.get_active_window()
        }
        fn focus_window_matching(&self, r: &str) -> Result<bool, String> {
            self.inner.focus_window_matching(r)
        }
    }
    impl VirtualInputLike for HookPlat<'_> {
        fn left_click(&self) {
            self.inner.left_click();
            self.clip.on_left(self.inner.get_cursor_pos().unwrap());
        }
        fn right_click(&self) {
            self.inner.right_click();
        }
        fn micro_nudge(&self) {}
        fn press_ctrl_c(&self, adv: bool) {
            self.inner.press_ctrl_c(adv);
        }
        fn shift_down(&self) {
            self.inner.shift_down();
        }
        fn shift_up(&self) {
            self.inner.shift_up();
        }
    }

    let make_steps = || {
        vec![WorkflowStepInput {
            index: 0,
            title: "Roll 35% Movement Speed".into(),
            detail: "Roll with Alts".into(),
            tip: None,
            kind: WorkflowStepKind::RollQuick {
                slot: ItemSlot::Target,
                currency_slot: "alt".into(),
                regex: "^35% increased movement".into(),
                mode: MatchMode::Mods,
                include_fractured: false,
            },
        }]
    };
    let mut profile = CoordProfile::new(item_pos, BTreeMap::new());
    profile.currencies.insert("alt".into(), alt_pos);

    // Case A: wait_on_insufficient_currency = true -> pauses in Restock wait, rejects early Verify,
    // then verifies stock after restock, resumes the same step, and finishes with RunStatus::Hit!
    let raw_plat = RecordingPlatform::new();
    let clip = Arc::new(RestockClip {
        plat: &raw_plat,
        alt_pos,
        item_pos,
        stock: Mutex::new(1), // only 1 Alt initially -> runs out before roll 2!
        rolls_done: Mutex::new(0),
        cur_item: Mutex::new(MAGIC_BOOTS_MISS.to_string()),
        alt_tooltip,
    });
    let plat = HookPlat {
        inner: &raw_plat,
        clip: Arc::clone(&clip),
    };

    let mut cfg = WorkflowConfig::new(
        "restock_test".into(),
        "Restock Test".into(),
        make_steps(),
        BTreeSet::new(),
        profile.clone(),
    );
    cfg.post_click_delay_ms = 1;
    cfg.jitter_ms = 0;
    cfg.hover_settle_ms = 0;
    cfg.stale_retry_delay_ms = 1;
    cfg.verify_orb_before_pickup = true;
    cfg.wait_on_insufficient_currency = true;

    let (cmd_tx, cmd_rx) = mpsc::channel::<WorkflowCommand>();
    let clip_cb = Arc::clone(&clip);
    let restock_prompt_seen = Arc::new(AtomicBool::new(false));
    let restock_prompt_seen_cb = Arc::clone(&restock_prompt_seen);
    let sent_early_verify = Mutex::new(false);

    let res = WorkflowEngine::new(cfg, &plat, &plat, &*clip, &NullNotifier)
        .with_on_update(move |st| {
            if let Some(ref prompt) = st.manual_prompt
                && prompt.kind == ManualStepKind::Restock
            {
                restock_prompt_seen_cb.store(true, std::sync::atomic::Ordering::SeqCst);
                let mut tried = sent_early_verify.lock().unwrap();
                if !*tried {
                    // First click Verify BEFORE restocking -> must stay paused!
                    *tried = true;
                    let _ = cmd_tx.send(WorkflowCommand::VerifyAndContinue);
                } else if *clip_cb.stock.lock().unwrap() == 0 {
                    // Now restock 10 Alts and verify again -> must resume and hit!
                    *clip_cb.stock.lock().unwrap() = 10;
                    let _ = cmd_tx.send(WorkflowCommand::VerifyAndContinue);
                }
            }
        })
        .run(&AtomicBool::new(false), &cmd_rx);

    assert!(restock_prompt_seen.load(std::sync::atomic::Ordering::SeqCst));
    assert_eq!(
        res.status,
        RunStatus::Hit,
        "expected Hit after restock, got: {}",
        res.message
    );
    assert_eq!(res.completed_steps, vec![0]);

    // Case B: wait_on_insufficient_currency = false -> stops immediately with InsufficientCurrency!
    let raw_plat_b = RecordingPlatform::new();
    let clip_b = Arc::new(RestockClip {
        plat: &raw_plat_b,
        alt_pos,
        item_pos,
        stock: Mutex::new(0),
        rolls_done: Mutex::new(0),
        cur_item: Mutex::new(MAGIC_BOOTS_MISS.to_string()),
        alt_tooltip,
    });
    let plat_b = HookPlat {
        inner: &raw_plat_b,
        clip: Arc::clone(&clip_b),
    };
    let mut cfg_b = WorkflowConfig::new(
        "restock_off_test".into(),
        "Restock Off".into(),
        make_steps(),
        BTreeSet::new(),
        profile,
    );
    cfg_b.post_click_delay_ms = 1;
    cfg_b.jitter_ms = 0;
    cfg_b.hover_settle_ms = 0;
    cfg_b.verify_orb_before_pickup = true;
    cfg_b.wait_on_insufficient_currency = false;
    let (_tx_b, rx_b) = mpsc::channel::<WorkflowCommand>();
    let res_b = WorkflowEngine::new(cfg_b, &plat_b, &plat_b, &*clip_b, &NullNotifier)
        .run(&AtomicBool::new(false), &rx_b);
    assert_eq!(
        res_b.status,
        RunStatus::InsufficientCurrency,
        "expected immediate InsufficientCurrency when wait is OFF, got: {}",
        res_b.message
    );
}

#[test]
fn elevation_hints_present_on_tailwind_boots_and_double_elevated_chest() {
    use poe_craft::guides::builtin_guides;
    use poe_craft::workflow::WorkflowLiveState;
    use std::collections::BTreeSet;

    let guides = builtin_guides();

    let boots = guides
        .iter()
        .find(|g| g.id == "guide_tailwind_onslaught_boots")
        .expect("tailwind boots guide");
    let boots_text: String = boots
        .steps
        .iter()
        .map(|s| {
            format!(
                "{}\n{}\n{}",
                s.title,
                s.detail,
                s.tip.as_deref().unwrap_or("")
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(boots_text.contains("of the Elevated Hunt"));
    assert!(boots_text.contains("no Harvest tags"));
    assert!(boots_text.contains("Reforge Chaos or Reforge Physical"));
    assert!(boots_text.contains("of Elevated Redemption"));
    assert!(boots_text.contains("Reforge Critical or Reforge Cold"));
    assert!(boots_text.contains("Start Over"));

    let boots_steps = boots.to_workflow_steps();
    let boots_live = WorkflowLiveState::new(
        boots.id.clone(),
        boots.title.clone(),
        &boots_steps,
        &BTreeSet::new(),
        true,
    );
    assert_eq!(boots_live.donor_roll_pos, Some(1));
    assert_eq!(boots_live.target_roll_pos, Some(4));

    let chest = guides
        .iter()
        .find(|g| g.id == "guide_double_elevated_body_armour")
        .expect("double-elevated body armour guide");
    let chest_text: String = chest
        .steps
        .iter()
        .map(|s| {
            format!(
                "{}\n{}\n{}",
                s.title,
                s.detail,
                s.tip.as_deref().unwrap_or("")
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(chest_text.contains("of the Elevated Conquest"));
    assert!(chest_text.contains("Ignore Stuns"));
    assert!(chest_text.contains("3 Warlord mods"));
    assert!(chest_text.contains("of the Elevated Hunt"));
    assert!(chest_text.contains("Harvest Reforge Caster"));
    assert!(chest_text.contains("additional Curse"));
    assert!(chest_text.contains("Start Over"));

    let chest_steps = chest.to_workflow_steps();
    let chest_live = WorkflowLiveState::new(
        chest.id.clone(),
        chest.title.clone(),
        &chest_steps,
        &BTreeSet::new(),
        true,
    );
    assert_eq!(chest_live.donor_roll_pos, Some(1));
    assert_eq!(chest_live.target_roll_pos, Some(4));
}

#[test]
fn workflow_restart_from_step_and_start_over_rerolls_after_failed_elevation() {
    use poe_craft::matcher::MatchMode;
    use poe_craft::workflow::{
        ItemCheckSpec, ItemSlot, ManualStepKind, WorkflowCommand, WorkflowConfig, WorkflowEngine,
        WorkflowLiveState, WorkflowStepInput, WorkflowStepKind,
    };
    use std::collections::BTreeSet;
    use std::sync::{Arc, mpsc};

    let target_pos = Point { x: 1300, y: 700 };
    let donor_pos = Point { x: 1360, y: 700 };
    let alt_pos = Point { x: 180, y: 220 };

    let mut cur = BTreeMap::new();
    cur.insert("alt".into(), alt_pos);
    let profile = CoordProfile::new(target_pos, cur).with_inventory_items(None, Some(donor_pos));

    let donor_miss = "Item Class: Boots\nRarity: Magic\nStout Slink Boots\n--------\nItem Level: 86\n--------\n+20 to maximum Life\n--------\nHunter Item";
    let donor_hit = "Item Class: Boots\nRarity: Magic\nSlink Boots of the Hunt\n--------\nItem Level: 86\n--------\nYou have Tailwind if you have dealt a Critical Strike Recently\n--------\nHunter Item";
    let target_hit = "Item Class: Boots\nRarity: Magic\nTwo-Toned Boots of Redemption\n--------\nItem Level: 86\n--------\n10% chance to gain Onslaught for 4 seconds on Kill\n--------\nRedeemer Item";

    struct TwoSlotClip<'a> {
        plat: &'a RecordingPlatform,
        donor_pos: Point,
        target_pos: Point,
        donor_cur: Mutex<String>,
        target_cur: Mutex<String>,
        donor_hit_text: String,
    }
    impl ClipboardLike for TwoSlotClip<'_> {
        fn copy_with_sentinel(
            &self,
            _emit_copy: &dyn Fn(),
            _timeout_ms: u64,
            _poll_ms: u64,
            _pre_copy_settle_ms: u64,
        ) -> Option<String> {
            let p = self.plat.get_cursor_pos().ok()?;
            if p == self.donor_pos {
                Some(self.donor_cur.lock().unwrap().clone())
            } else if p == self.target_pos {
                Some(self.target_cur.lock().unwrap().clone())
            } else {
                None
            }
        }
    }
    struct HookPlat<'a> {
        inner: &'a RecordingPlatform,
        donor_pos: Point,
        clip: Arc<TwoSlotClip<'a>>,
    }
    impl HyprLike for HookPlat<'_> {
        fn get_cursor_pos(&self) -> Result<Point, String> {
            self.inner.get_cursor_pos()
        }
        fn move_cursor(&self, pt: Point) -> Result<(), String> {
            self.inner.move_cursor(pt)
        }
        fn get_active_window(&self) -> Result<Value, String> {
            self.inner.get_active_window()
        }
        fn focus_window_matching(&self, r: &str) -> Result<bool, String> {
            self.inner.focus_window_matching(r)
        }
    }
    impl VirtualInputLike for HookPlat<'_> {
        fn left_click(&self) {
            self.inner.left_click();
            if self.inner.get_cursor_pos().ok() == Some(self.donor_pos) {
                let mut cur = self.clip.donor_cur.lock().unwrap();
                *cur = self.clip.donor_hit_text.clone();
            }
        }
        fn right_click(&self) {
            self.inner.right_click();
        }
        fn micro_nudge(&self) {}
        fn press_ctrl_c(&self, adv: bool) {
            self.inner.press_ctrl_c(adv);
        }
        fn shift_down(&self) {
            self.inner.shift_down();
        }
        fn shift_up(&self) {
            self.inner.shift_up();
        }
    }

    let steps = vec![
        WorkflowStepInput {
            index: 0,
            title: "Ensure Hunter Donor".into(),
            detail: String::new(),
            tip: None,
            kind: WorkflowStepKind::EnsureInfluence {
                slot: ItemSlot::Donor,
                influence: "hunter".into(),
            },
        },
        WorkflowStepInput {
            index: 1,
            title: "Roll Tailwind on Donor".into(),
            detail: String::new(),
            tip: None,
            kind: WorkflowStepKind::RollQuick {
                slot: ItemSlot::Donor,
                currency_slot: "alt".into(),
                regex: "You have Tailwind".into(),
                mode: MatchMode::Mods,
                include_fractured: false,
            },
        },
        WorkflowStepInput {
            index: 2,
            title: "Roll Onslaught on Target".into(),
            detail: String::new(),
            tip: None,
            kind: WorkflowStepKind::RollQuick {
                slot: ItemSlot::Target,
                currency_slot: "alt".into(),
                regex: "gain Onslaught".into(),
                mode: MatchMode::Mods,
                include_fractured: false,
            },
        },
        WorkflowStepInput {
            index: 3,
            title: "Orb of Dominance (50/50)".into(),
            detail: "Elevate or merge".into(),
            tip: None,
            kind: WorkflowStepKind::ManualWait {
                slot: ItemSlot::Donor,
                kind: ManualStepKind::Dominance,
                verify: Some(ItemCheckSpec::default()),
            },
        },
    ];

    let live_probe = WorkflowLiveState::new(
        "elev_restart_test".into(),
        "Elev Restart".into(),
        &steps,
        &BTreeSet::new(),
        false,
    );
    assert_eq!(live_probe.donor_roll_pos, Some(1));
    assert_eq!(live_probe.target_roll_pos, Some(2));

    let raw_plat = RecordingPlatform::new();
    let clip = Arc::new(TwoSlotClip {
        plat: &raw_plat,
        donor_pos,
        target_pos,
        donor_cur: Mutex::new(donor_hit.to_string()),
        target_cur: Mutex::new(target_hit.to_string()),
        donor_hit_text: donor_hit.to_string(),
    });
    let plat = HookPlat {
        inner: &raw_plat,
        donor_pos,
        clip: Arc::clone(&clip),
    };

    let mut cfg = WorkflowConfig::new(
        "elev_restart_test".into(),
        "Elev Restart".into(),
        steps,
        BTreeSet::new(),
        profile,
    );
    cfg.post_click_delay_ms = 1;
    cfg.jitter_ms = 0;
    cfg.hover_settle_ms = 0;
    cfg.stale_retry_delay_ms = 1;
    cfg.verify_orb_before_pickup = false;

    let (cmd_tx, cmd_rx) = mpsc::channel::<WorkflowCommand>();
    let reset_log: Arc<Mutex<Vec<Vec<usize>>>> = Arc::new(Mutex::new(Vec::new()));
    let reset_log_cb = Arc::clone(&reset_log);
    let clip_cb = Arc::clone(&clip);
    let visit_count = Mutex::new(0usize);

    let res = WorkflowEngine::new(cfg, &plat, &plat, &*clip, &NullNotifier)
        .with_on_steps_reset(move |indices| {
            reset_log_cb.lock().unwrap().push(indices.to_vec());
        })
        .with_on_update(move |st| {
            if let Some(ref prompt) = st.manual_prompt
                && prompt.step_idx == 3
            {
                let mut visits = visit_count.lock().unwrap();
                *visits += 1;
                match *visits {
                    1 => {
                        // Dominance 50/50 bricked Donor! User puts bricked Donor back & clicks Re-Roll Donor.
                        *clip_cb.donor_cur.lock().unwrap() = donor_miss.to_string();
                        let _ = cmd_tx.send(WorkflowCommand::RestartFromStep(1));
                    }
                    2 => {
                        // Second visit: Donor was re-rolled to Tailwind! Now test full Start Over (step 0).
                        let _ = cmd_tx.send(WorkflowCommand::RestartFromStep(0));
                    }
                    _ => {
                        // Third visit: complete cleanly!
                        let _ = cmd_tx.send(WorkflowCommand::VerifyAndContinue);
                    }
                }
            }
        })
        .run(&AtomicBool::new(false), &cmd_rx);

    assert_eq!(
        res.status,
        RunStatus::Hit,
        "expected Hit after restart, got: {}",
        res.message
    );
    assert_eq!(res.completed_steps, vec![0, 1, 2, 3]);
    // Donor was re-rolled once with 1 Alt after bricking! Target needed 0 orbs!
    assert_eq!(res.spent.get("alt").copied(), Some(1));
    // Verify on_steps_reset fired first for [1, 2, 3] (Re-Roll Donor) and then [0, 1, 2, 3] (Start Over)
    let resets = reset_log.lock().unwrap().clone();
    assert_eq!(resets, vec![vec![1, 2, 3], vec![0, 1, 2, 3]]);
}

#[test]
fn precondition_checks_block_wrong_class_low_ilvl_missing_influence_and_unique_before_rolling() {
    use poe_craft::guides::builtin_guides;
    use poe_craft::mod_db::{ModDb, default_mod_db_file};
    use poe_craft::recipe::validate_item_preconditions;
    use poe_craft::workflow::{
        WorkflowCommand, WorkflowConfig, WorkflowEngine, WorkflowStepKind,
        compile_roll_builder_recipe,
    };
    use std::collections::BTreeSet;
    use std::sync::{Arc, mpsc};

    let db = Arc::new(ModDb::load(&default_mod_db_file()));
    let guides = builtin_guides();

    let find_builder_recipe = |guide_id: &str, pred: &dyn Fn(&str) -> bool| {
        let g = guides.iter().find(|g| g.id == guide_id).unwrap();
        g.steps
            .iter()
            .find_map(|s| match &s.automation {
                Some(WorkflowStepKind::RollBuilder {
                    spec,
                    max_influence_mods,
                    ..
                }) if pred(&spec.name) => {
                    Some(compile_roll_builder_recipe(spec, *max_influence_mods).unwrap())
                }
                _ => None,
            })
            .expect("builder recipe")
    };

    let tw_recipe = find_builder_recipe("guide_tailwind_onslaught_boots", &|n| {
        n.contains("Tailwind")
    });
    let suppress_recipe = find_builder_recipe("guide_suppress_armour", &|_| true);
    let phys_recipe = find_builder_recipe("guide_phys_weapon_fractured", &|_| true);
    let cluster_recipe = find_builder_recipe("guide_cluster_35_effect", &|_| true);

    // 1. Unique item -> rejected
    let unique_boots = parse_item(
        "Item Class: Boots\nRarity: Unique\nSeven-League Step\nRawhide Boots\n--------\nItem Level: 86\n--------\n50% increased Movement Speed",
    )
    .unwrap();
    let err_u = validate_item_preconditions(&unique_boots, &tw_recipe, Some(&db)).unwrap_err();
    assert!(err_u.contains("Unique"), "unexpected err: {err_u}");

    // 2. Wrong item class (Hunter Ring for Hunter Boots Tailwind) -> rejected
    let hunter_ring = parse_item(
        "Item Class: Rings\nRarity: Magic\nDiamond Ring of the Bear\n--------\nItem Level: 86\n--------\n{ Suffix Modifier \"of the Bear\" (Tier: 5) }\n+20 to Strength\n--------\nHunter Item",
    )
    .unwrap();
    let err_cls = validate_item_preconditions(&hunter_ring, &tw_recipe, Some(&db)).unwrap_err();
    assert!(
        err_cls.contains("Wrong item category") || err_cls.contains("cannot roll on"),
        "unexpected err: {err_cls}"
    );

    // 3. Too-low iLvl (iLvl 74 Hunter Paladin Boots; Tailwind requires iLvl 75+) -> rejected
    let low_ilvl_boots = parse_item(
        "Item Class: Boots\nRarity: Magic\nPaladin Boots of the Bear\n--------\nItem Level: 74\n--------\n{ Suffix Modifier \"of the Bear\" (Tier: 5) }\n+20 to Strength\n--------\nHunter Item",
    )
    .unwrap();
    let err_ilvl = validate_item_preconditions(&low_ilvl_boots, &tw_recipe, Some(&db)).unwrap_err();
    assert!(
        err_ilvl.contains("iLvl 75+") && err_ilvl.contains("74"),
        "unexpected err: {err_ilvl}"
    );

    // 4. Missing Hunter influence (Redeemer Boots for Hunter Tailwind) -> rejected
    let redeemer_boots = parse_item(
        "Item Class: Boots\nRarity: Magic\nPaladin Boots of the Bear\n--------\nItem Level: 86\n--------\n{ Suffix Modifier \"of the Bear\" (Tier: 5) }\n+20 to Strength\n--------\nRedeemer Item",
    )
    .unwrap();
    let err_inf = validate_item_preconditions(&redeemer_boots, &tw_recipe, Some(&db)).unwrap_err();
    assert!(
        err_inf.contains("Hunter influence"),
        "unexpected err: {err_inf}"
    );

    // 5. Valid iLvl 85 Hunter Paladin Boots (different armour subtype from boots_dex, iLvl 85 >= 75) -> PASSES!
    let valid_boots = parse_item(
        "Item Class: Boots\nRarity: Magic\nPaladin Boots of the Bear\n--------\nItem Level: 85\n--------\n{ Suffix Modifier \"of the Bear\" (Tier: 5) }\n+20 to Strength\n--------\nHunter Item",
    )
    .unwrap();
    assert!(
        validate_item_preconditions(&valid_boots, &tw_recipe, Some(&db)).is_ok(),
        "iLvl 85 Hunter Paladin Boots must pass Tailwind pre-check"
    );

    // 6. Body Armour T1 Spell Suppression (iLvl 86+):
    //    - Dex Zodiac Leather iLvl 85 FAILS (T1 Body Armour suppress needs iLvl 86+)
    //    - Dex Zodiac Leather iLvl 86 PASSES
    //    - Pure-STR Astral Plate iLvl 86 FAILS (cannot roll Spell Suppression!)
    let mut suppress_only_spec = suppress_recipe.builder_spec.clone().unwrap();
    suppress_only_spec
        .mods
        .retain(|m| m.label.contains("Suppress"));
    let suppress_only_recipe = compile_roll_builder_recipe(&suppress_only_spec, None).unwrap();

    let dex_chest_85 = parse_item(
        "Item Class: Body Armours\nRarity: Rare\nDoom Garb\nZodiac Leather\n--------\nItem Level: 85\n--------\n{ Prefix Modifier \"Vigorous\" (Tier: 3) }\n+60 to maximum Life",
    )
    .unwrap();
    let err_sup_ilvl =
        validate_item_preconditions(&dex_chest_85, &suppress_only_recipe, Some(&db)).unwrap_err();
    assert!(
        err_sup_ilvl.contains("iLvl 86+"),
        "unexpected err: {err_sup_ilvl}"
    );

    let dex_chest_86 = parse_item(
        "Item Class: Body Armours\nRarity: Rare\nDoom Garb\nZodiac Leather\n--------\nItem Level: 86\n--------\n{ Prefix Modifier \"Vigorous\" (Tier: 3) }\n+60 to maximum Life",
    )
    .unwrap();
    assert!(
        validate_item_preconditions(&dex_chest_86, &suppress_only_recipe, Some(&db)).is_ok(),
        "iLvl 86 Dex Zodiac Leather must pass Body Armour T1 Spell Suppression pre-check"
    );

    let str_chest = parse_item(
        "Item Class: Body Armours\nRarity: Rare\nIron Plate\nAstral Plate\n--------\nItem Level: 86\n--------\n{ Prefix Modifier \"Vigorous\" (Tier: 3) }\n+60 to maximum Life",
    )
    .unwrap();
    let err_sup =
        validate_item_preconditions(&str_chest, &suppress_only_recipe, Some(&db)).unwrap_err();
    assert!(
        err_sup.contains("cannot roll on"),
        "unexpected err: {err_sup}"
    );

    // 7. Fractured Phys Weapon (built on 2h_axes) still allows Spine Bow (weapon:1)
    let spine_bow = parse_item(
        "Item Class: Bows\nRarity: Rare\nDread String\nSpine Bow\n--------\nItem Level: 86\n--------\n{ Prefix Modifier \"Heavy\" (Tier: 8) }\n45% increased Physical Damage",
    )
    .unwrap();
    assert!(validate_item_preconditions(&spine_bow, &phys_recipe, Some(&db)).is_ok());

    // 8. Cluster 35% Effect T1 requires iLvl 84+ (fails on iLvl 83, passes on iLvl 84)
    let cluster_83 = parse_item(
        "Item Class: Jewels\nRarity: Magic\nLarge Cluster Jewel\n--------\nItem Level: 83\n--------\n{ Prefix Modifier \"Shining\" (Tier: 3) }\nAdded Small Passive Skills have 25% increased Effect",
    )
    .unwrap();
    let err_cl = validate_item_preconditions(&cluster_83, &cluster_recipe, Some(&db)).unwrap_err();
    assert!(err_cl.contains("iLvl 84+"), "unexpected err: {err_cl}");

    let cluster_84 = parse_item(
        "Item Class: Jewels\nRarity: Magic\nLarge Cluster Jewel\n--------\nItem Level: 84\n--------\n{ Prefix Modifier \"Shining\" (Tier: 3) }\nAdded Small Passive Skills have 25% increased Effect",
    )
    .unwrap();
    assert!(validate_item_preconditions(&cluster_84, &cluster_recipe, Some(&db)).is_ok());

    // 9. RecipeEngine refuses to spend ANY orb on a low-iLvl item!
    let plat = RecordingPlatform::new();
    let clip = FakeClipboard::new(&[low_ilvl_boots.raw_text.as_str()]);
    let mut orbs = BTreeMap::new();
    orbs.insert("transmute".into(), Point { x: 100, y: 200 });
    orbs.insert("alt".into(), Point { x: 120, y: 200 });
    orbs.insert("aug".into(), Point { x: 140, y: 200 });
    orbs.insert("scour".into(), Point { x: 160, y: 200 });
    let mut rcfg =
        RecipeEngineConfig::new(tw_recipe, orbs, Point { x: 900, y: 650 }, String::new());
    rcfg.mod_db = Some(Arc::clone(&db));
    rcfg.hover_settle_ms = 0;
    rcfg.post_click_delay_ms = 1;
    let rres =
        RecipeEngine::new(rcfg, &plat, &plat, &clip, &NullNotifier).run(&AtomicBool::new(false));
    assert_eq!(rres.status, RunStatus::Error);
    assert!(rres.message.contains("Pre-check failed") && rres.message.contains("iLvl 75+"));
    assert_eq!(rres.steps, 0);
    assert!(rres.spent.is_empty());
    assert!(
        !plat
            .events()
            .iter()
            .any(|(k, _)| k == "right" || k == "left"),
        "must not click any orb when precondition fails"
    );

    // 10. WorkflowEngine EnsureInfluence blocks BEFORE slamming Hunter's Exalted Orb on an iLvl 72 boot!
    let boots_guide = guides
        .iter()
        .find(|g| g.id == "guide_tailwind_onslaught_boots")
        .unwrap();
    let low_uninf_boots = "Item Class: Boots\nRarity: Rare\nBad Greaves\nSlink Boots\n--------\nItem Level: 72\n--------\n{ Prefix Modifier \"Vigorous\" (Tier: 3) }\n+60 to maximum Life";
    let wf_plat = RecordingPlatform::new();
    let wf_clip = FakeClipboard::new(&[low_uninf_boots]);
    let mut wf_orbs = BTreeMap::new();
    wf_orbs.insert("hunter_exalt".into(), Point { x: 300, y: 300 });
    wf_orbs.insert("alch".into(), Point { x: 120, y: 220 });
    let wf_prof = CoordProfile::new(Point { x: 1300, y: 700 }, wf_orbs)
        .with_inventory_items(None, Some(Point { x: 1360, y: 700 }));
    let mut wf_cfg = WorkflowConfig::new(
        boots_guide.id.clone(),
        boots_guide.title.clone(),
        boots_guide.to_workflow_steps(),
        BTreeSet::new(),
        wf_prof,
    );
    wf_cfg.mod_db = Some(Arc::clone(&db));
    wf_cfg.hover_settle_ms = 0;
    wf_cfg.post_click_delay_ms = 1;
    let (_tx, rx) = mpsc::channel::<WorkflowCommand>();
    let wf_res = WorkflowEngine::new(wf_cfg, &wf_plat, &wf_plat, &wf_clip, &NullNotifier)
        .run(&AtomicBool::new(false), &rx);
    assert_eq!(wf_res.status, RunStatus::Error);
    assert!(
        wf_res
            .message
            .contains("Pre-check failed before Hunter's Exalted Orb")
            && wf_res.message.contains("iLvl 75+"),
        "unexpected wf_res: {}",
        wf_res.message
    );
    assert!(wf_res.spent.is_empty());
    assert!(
        !wf_plat
            .events()
            .iter()
            .any(|(k, _)| k == "right" || k == "left"),
        "must not spend Hunter's Exalted Orb on too-low iLvl base"
    );
}

#[test]
fn elevated_mods_prehit_when_matching_and_are_never_scoured_or_rerolled() {
    use poe_craft::guides::builtin_guides;
    use poe_craft::mod_db::{ModDb, default_mod_db_file};
    use poe_craft::workflow::{WorkflowStepKind, compile_roll_builder_recipe};
    use std::sync::Arc;

    let db = Arc::new(ModDb::load(&default_mod_db_file()));
    let guides = builtin_guides();

    let get_recipe = |guide_id: &str, name_part: &str| {
        let g = guides.iter().find(|g| g.id == guide_id).unwrap();
        g.steps
            .iter()
            .find_map(|s| match &s.automation {
                Some(WorkflowStepKind::RollBuilder {
                    spec,
                    max_influence_mods,
                    ..
                }) if spec.name.contains(name_part) => {
                    Some(compile_roll_builder_recipe(spec, *max_influence_mods).unwrap())
                }
                _ => None,
            })
            .expect("builder recipe")
    };

    let tw_recipe = get_recipe("guide_tailwind_onslaught_boots", "Tailwind");
    let ons_recipe = get_recipe("guide_tailwind_onslaught_boots", "Onslaught");
    let mana_recipe = get_recipe("guide_double_elevated_body_armour", "Mana Cost");

    let mut orbs = BTreeMap::new();
    orbs.insert("transmute".into(), Point { x: 100, y: 200 });
    orbs.insert("alt".into(), Point { x: 120, y: 200 });
    orbs.insert("aug".into(), Point { x: 140, y: 200 });
    orbs.insert("scour".into(), Point { x: 160, y: 200 });
    let item_pos = Point { x: 900, y: 650 };

    // 1. Rare Hunter Boots with "of the Elevated Hunt" (NO Tier: 0 header!) -> MUST PreHit (0 orbs)!
    let elev_tailwind_rare = "\
Item Class: Boots
Rarity: Rare
Phoenix Spur
Paladin Boots
--------
Item Level: 85
--------
{ Prefix Modifier \"Vigorous\" (Tier: 3) }
+60(55-64) to maximum Life
{ Suffix Modifier \"of the Elevated Hunt\" }
You have Tailwind if you have dealt a Critical Strike Recently — Unscalable Value
(Tailwind increases Action Speed by 8%)
18(10-25)% increased Effect of Tailwind on you
--------
Hunter Item";

    let it_tw = parse_item(elev_tailwind_rare).unwrap();
    assert!(it_tw.has_elevated_mod());
    assert_eq!(db.count_influence_mods(&it_tw, "hunter"), 1);

    let plat1 = RecordingPlatform::new();
    let clip1 = FakeClipboard::new(&[elev_tailwind_rare]);
    let mut cfg1 =
        RecipeEngineConfig::new(tw_recipe.clone(), orbs.clone(), item_pos, String::new());
    cfg1.mod_db = Some(Arc::clone(&db));
    cfg1.hover_settle_ms = 0;
    let res1 =
        RecipeEngine::new(cfg1, &plat1, &plat1, &clip1, &NullNotifier).run(&AtomicBool::new(false));
    assert_eq!(
        res1.status,
        RunStatus::PreHit,
        "Elevated Tailwind must PreHit, got: {}",
        res1.message
    );
    assert!(res1.spent.is_empty());
    assert!(
        !plat1
            .events()
            .iter()
            .any(|(k, _)| k == "right" || k == "left")
    );

    // 2. Rare Redeemer Boots with "of Elevated Redemption" (NO Tier: 0 header!) -> MUST PreHit (0 orbs)!
    let elev_onslaught_rare = "\
Item Class: Boots
Rarity: Rare
Viper Dash
Two-Toned Boots
--------
Item Level: 86
--------
{ Suffix Modifier \"of Elevated Redemption\" }
10(5-10)% chance to gain Onslaught for 4 seconds on Kill
8(3-10)% increased Attack, Cast and Movement Speed while you have Onslaught
--------
Redeemer Item";

    let it_ons = parse_item(elev_onslaught_rare).unwrap();
    assert!(it_ons.has_elevated_mod());
    assert_eq!(db.count_influence_mods(&it_ons, "redeemer"), 1);

    let plat2 = RecordingPlatform::new();
    let clip2 = FakeClipboard::new(&[elev_onslaught_rare]);
    let mut cfg2 = RecipeEngineConfig::new(ons_recipe, orbs.clone(), item_pos, String::new());
    cfg2.mod_db = Some(Arc::clone(&db));
    cfg2.hover_settle_ms = 0;
    let res2 =
        RecipeEngine::new(cfg2, &plat2, &plat2, &clip2, &NullNotifier).run(&AtomicBool::new(false));
    assert_eq!(
        res2.status,
        RunStatus::PreHit,
        "Elevated Onslaught must PreHit, got: {}",
        res2.message
    );
    assert!(res2.spent.is_empty());
    assert!(
        !plat2
            .events()
            .iter()
            .any(|(k, _)| k == "right" || k == "left")
    );

    // 3. Rare Warlord Chest with "of the Elevated Conquest" (-20 Mana + Ignore Stuns) -> MUST PreHit (0 orbs)!
    let elev_mana_rare = "\
Item Class: Body Armours
Rarity: Rare
Dread Shell
Conquest Lamellar
--------
Item Level: 86
--------
{ Suffix Modifier \"of the Elevated Conquest\" }
Socketed Attacks have -20 to Total Mana Cost — Unscalable Value
Ignore Stuns while using Socketed Attack Skills — Unscalable Value
--------
Warlord Item";

    let it_mana = parse_item(elev_mana_rare).unwrap();
    assert!(it_mana.has_elevated_mod());
    assert_eq!(db.count_influence_mods(&it_mana, "warlord"), 1);

    let plat3 = RecordingPlatform::new();
    let clip3 = FakeClipboard::new(&[elev_mana_rare]);
    let mut cfg3 = RecipeEngineConfig::new(mana_recipe, orbs.clone(), item_pos, String::new());
    cfg3.mod_db = Some(Arc::clone(&db));
    cfg3.hover_settle_ms = 0;
    let res3 =
        RecipeEngine::new(cfg3, &plat3, &plat3, &clip3, &NullNotifier).run(&AtomicBool::new(false));
    assert_eq!(
        res3.status,
        RunStatus::PreHit,
        "Elevated -20 Mana must PreHit, got: {}",
        res3.message
    );
    assert!(res3.spent.is_empty());
    assert!(
        !plat3
            .events()
            .iter()
            .any(|(k, _)| k == "right" || k == "left")
    );

    // 4. Elevated Tailwind + 2nd Hunter mod -> PreHits with 0 spent and 0 clicks (never scoured)!
    let elev_plus_second_hunter = "\
Item Class: Boots
Rarity: Rare
Phoenix Spur
Paladin Boots
--------
Item Level: 85
--------
{ Prefix Modifier \"Hunter's\" (Tier: 1) }
+30(26-30)% to Chaos Resistance
{ Suffix Modifier \"of the Elevated Hunt\" }
You have Tailwind if you have dealt a Critical Strike Recently — Unscalable Value
18(10-25)% increased Effect of Tailwind on you
--------
Hunter Item";

    let plat4 = RecordingPlatform::new();
    let clip4 = FakeClipboard::new(&[elev_plus_second_hunter]);
    let mut cfg4 =
        RecipeEngineConfig::new(tw_recipe.clone(), orbs.clone(), item_pos, String::new());
    cfg4.mod_db = Some(Arc::clone(&db));
    cfg4.hover_settle_ms = 0;
    let res4 =
        RecipeEngine::new(cfg4, &plat4, &plat4, &clip4, &NullNotifier).run(&AtomicBool::new(false));
    assert_eq!(res4.status, RunStatus::PreHit, "got: {}", res4.message);
    assert!(res4.spent.is_empty());
    assert!(
        !plat4
            .events()
            .iter()
            .any(|(k, _)| k == "right" || k == "left"),
        "MUST NEVER scour an item with an Elevated modifier!"
    );

    // 5. Different Elevated mod (no Tailwind) -> MUST REFUSE TO SCOUR with 0 clicks!
    let other_elev_hunter = "\
Item Class: Boots
Rarity: Rare
Phoenix Spur
Paladin Boots
--------
Item Level: 85
--------
{ Prefix Modifier \"Elevated Hunter's\" }
+35% to Chaos Resistance
--------
Hunter Item";

    let plat5 = RecordingPlatform::new();
    let clip5 = FakeClipboard::new(&[other_elev_hunter]);
    let mut cfg5 = RecipeEngineConfig::new(tw_recipe, orbs, item_pos, String::new());
    cfg5.mod_db = Some(Arc::clone(&db));
    cfg5.hover_settle_ms = 0;
    let res5 =
        RecipeEngine::new(cfg5, &plat5, &plat5, &clip5, &NullNotifier).run(&AtomicBool::new(false));
    assert_eq!(res5.status, RunStatus::Error);
    assert!(res5.message.contains("PROTECTED"), "got: {}", res5.message);
    assert!(res5.spent.is_empty());
    assert!(
        !plat5
            .events()
            .iter()
            .any(|(k, _)| k == "right" || k == "left")
    );

    // 6. AltSpamEngine (Chaos/AlchScour) starting from plain Ctrl+C on an influenced Rare ->
    //    probes Ctrl+Alt+C, detects Elevated mod, and REFUSES TO ROLL (0 clicks)!
    let plain_elev_boots = "\
Item Class: Boots
Rarity: Rare
Phoenix Spur
Paladin Boots
--------
Item Level: 85
--------
+35% to Chaos Resistance
--------
Hunter Item";
    let plat6 = RecordingPlatform::new();
    let clip6 = FakeClipboard::new(&[plain_elev_boots, other_elev_hunter]);
    let rule = MatchRule::new(
        "You have Tailwind".into(),
        poe_craft::matcher::MatchMode::Mods,
        Vec::new(),
        Vec::new(),
        false,
        false,
        false,
        CurrencyKind::Chaos,
    )
    .unwrap();
    let mut ecfg = EngineConfig::new(Point { x: 100, y: 200 }, item_pos, rule);
    ecfg.currency = CurrencyKind::Chaos;
    ecfg.hover_settle_ms = 0;
    let res6 = AltSpamEngine::new(ecfg, &plat6, &plat6, &clip6, &NullNotifier)
        .run(&AtomicBool::new(false));
    assert_eq!(res6.status, RunStatus::Error);
    assert!(res6.message.contains("PROTECTED"), "got: {}", res6.message);
    assert_eq!(res6.rolls, 0);
    assert!(
        !plat6
            .events()
            .iter()
            .any(|(k, _)| k == "right" || k == "left")
    );

    // 7. Double-Influenced (Awakener-Orbed Hunter + Redeemer) item -> HARD LOCKED (0 clicks)!
    let double_inf_boots = "\
Item Class: Boots
Rarity: Rare
Viper Dash
Two-Toned Boots
--------
Item Level: 86
--------
{ Prefix Modifier \"Vigorous\" (Tier: 3) }
+60 to maximum Life
--------
Hunter Item
Redeemer Item";
    let it_dbl = parse_item(double_inf_boots).unwrap();
    let dbl_err = it_dbl.expensive_mod_protection().unwrap();
    assert!(
        dbl_err.contains("Double-Influenced") && dbl_err.to_ascii_lowercase().contains("hunter"),
        "got: {dbl_err}"
    );

    let plat7 = RecordingPlatform::new();
    let clip7 = FakeClipboard::new(&[double_inf_boots]);
    let mut cfg7 = RecipeEngineConfig::new(
        get_recipe("guide_tailwind_onslaught_boots", "Tailwind"),
        {
            let mut m = BTreeMap::new();
            m.insert("transmute".into(), Point { x: 100, y: 200 });
            m.insert("alt".into(), Point { x: 120, y: 200 });
            m.insert("aug".into(), Point { x: 140, y: 200 });
            m.insert("scour".into(), Point { x: 160, y: 200 });
            m
        },
        item_pos,
        String::new(),
    );
    cfg7.mod_db = Some(Arc::clone(&db));
    cfg7.hover_settle_ms = 0;
    let res7 =
        RecipeEngine::new(cfg7, &plat7, &plat7, &clip7, &NullNotifier).run(&AtomicBool::new(false));
    assert_eq!(res7.status, RunStatus::Error);
    assert!(
        res7.message.contains("Double-Influenced"),
        "got: {}",
        res7.message
    );
    assert!(res7.spent.is_empty());
    assert!(
        !plat7
            .events()
            .iter()
            .any(|(k, _)| k == "right" || k == "left")
    );

    // 8. Divine bench metamod ("Suffixes Cannot Be Changed") -> HARD LOCKED on both RecipeEngine and AltSpamEngine!
    let metamod_boots = "\
Item Class: Boots
Rarity: Rare
Doom Greaves
Paladin Boots
--------
Item Level: 85
--------
{ Master Crafted Prefix Modifier \"of Crafting\" }
Suffixes Cannot Be Changed (crafted)
{ Suffix Modifier \"of the Bear\" (Tier: 5) }
+20 to Strength
--------
Hunter Item";
    let it_meta = parse_item(metamod_boots).unwrap();
    let meta_err = it_meta.expensive_mod_protection().unwrap();
    assert!(meta_err.contains("Suffixes Cannot Be Changed"));

    let plat8 = RecordingPlatform::new();
    let clip8 = FakeClipboard::new(&[metamod_boots]);
    let rule8 = MatchRule::new(
        "You have Tailwind".into(),
        poe_craft::matcher::MatchMode::Mods,
        Vec::new(),
        Vec::new(),
        false,
        false,
        false,
        CurrencyKind::AlchScour,
    )
    .unwrap();
    let mut ecfg8 = EngineConfig::new(Point { x: 100, y: 200 }, item_pos, rule8);
    ecfg8.currency = CurrencyKind::AlchScour;
    ecfg8.secondary_pos = Some(Point { x: 160, y: 200 });
    ecfg8.hover_settle_ms = 0;
    let res8 = AltSpamEngine::new(ecfg8, &plat8, &plat8, &clip8, &NullNotifier)
        .run(&AtomicBool::new(false));
    assert_eq!(res8.status, RunStatus::Error);
    assert!(
        res8.message.contains("Suffixes Cannot Be Changed"),
        "got: {}",
        res8.message
    );
    assert_eq!(res8.rolls, 0);
    assert!(
        !plat8
            .events()
            .iter()
            .any(|(k, _)| k == "right" || k == "left")
    );

    // 9. Normal Eldritch-implicit armour (Searing Exarch + Eater of Worlds, 0 Conqueror influences) is NOT falsely blocked!
    let eldritch_chest = "\
Item Class: Body Armours
Rarity: Rare
Doom Garb
Zodiac Leather
--------
Item Level: 86
--------
{ Prefix Modifier \"Vigorous\" (Tier: 3) }
+60 to maximum Life
--------
Searing Exarch Item
Eater of Worlds Item";
    let it_eld = parse_item(eldritch_chest).unwrap();
    assert!(it_eld.expensive_mod_protection().is_none());
}
// Bench craft automation
// ---------------------------------------------------------------------------

#[test]
fn bench_profile_roundtrips_and_char_mapping_covers_search_text() {
    use poe_craft::config::{BenchPoints, load_profile, save_profile};
    use poe_craft::uinput::char_to_evdev_key;

    let path = std::env::temp_dir().join(format!("poe-craft-bench-{}.json", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let bench = BenchPoints {
        station: Some(Point { x: 10, y: 20 }), // legacy, never clicked
        item_slot: Some(Point { x: 15, y: 25 }),
        search: Point { x: 30, y: 40 },
        first_result: Point { x: 50, y: 60 },
        craft: Point { x: 70, y: 80 },
        close: Point { x: 90, y: 100 },
    };
    let prof = CoordProfile::new(Point { x: 1, y: 2 }, BTreeMap::new())
        .with_bench(bench)
        .with_harvest_station(Point { x: 111, y: 222 });
    save_profile(&prof, "hideout_a", &path).unwrap();
    let loaded = load_profile("hideout_a", &path).unwrap();
    assert_eq!(loaded.bench, Some(bench));
    assert_eq!(loaded.harvest_station, Some(Point { x: 111, y: 222 }));

    // Legacy profiles without item_slot/station still load.
    let no_legacy = BenchPoints {
        station: None,
        item_slot: None,
        ..bench
    };
    save_profile(&prof.with_bench(no_legacy), "hideout_b", &path).unwrap();
    assert_eq!(
        load_profile("hideout_b", &path).unwrap().bench,
        Some(no_legacy)
    );
    let _ = std::fs::remove_file(&path);

    assert_eq!(char_to_evdev_key('a'), Some((30, false)));
    assert_eq!(char_to_evdev_key('A'), Some((30, true)));
    assert_eq!(char_to_evdev_key('%'), Some((6, true)));
    assert_eq!(char_to_evdev_key(' '), Some((57, false)));
    assert_eq!(char_to_evdev_key('é'), None);
}

mod harvest_open_flow {
    use super::*;
    use poe_craft::workflow::{
        ItemSlot, ManualStepKind, WorkflowCommand, WorkflowConfig, WorkflowEngine,
        WorkflowStepInput, WorkflowStepKind,
    };
    use std::collections::BTreeSet;
    use std::sync::mpsc;

    struct NoClip;
    impl ClipboardLike for NoClip {
        fn copy_with_sentinel(
            &self,
            _emit_copy: &dyn Fn(),
            _timeout_ms: u64,
            _poll_ms: u64,
            _pre_copy_settle_ms: u64,
        ) -> Option<String> {
            None
        }
    }

    /// Runs one HarvestOpen step. Returns (result, events, saw_manual_harvest_prompt).
    fn run(
        with_station: bool,
    ) -> (
        poe_craft::workflow::WorkflowRunResult,
        Vec<(String, Point)>,
        bool,
    ) {
        let mut profile = CoordProfile::new(Point { x: 900, y: 600 }, BTreeMap::new());
        let station = Point { x: 321, y: 654 };
        if with_station {
            profile = profile.with_harvest_station(station);
        }
        let steps = vec![WorkflowStepInput {
            index: 0,
            title: "Harvest reforge".into(),
            detail: String::new(),
            tip: None,
            kind: WorkflowStepKind::HarvestOpen {
                slot: ItemSlot::Target,
                verify: None,
            },
        }];
        let raw = RecordingPlatform::new();
        let clip = NoClip;
        let mut cfg = WorkflowConfig::new(
            "harvest_test".into(),
            "Harvest".into(),
            steps,
            BTreeSet::new(),
            profile,
        );
        cfg.post_click_delay_ms = 1;
        cfg.jitter_ms = 0;
        cfg.hover_settle_ms = 0;
        cfg.stale_retry_delay_ms = 1;

        let (cmd_tx, cmd_rx) = mpsc::channel::<WorkflowCommand>();
        let saw_manual = std::sync::atomic::AtomicBool::new(false);
        let saw_ref = &saw_manual;
        let res = WorkflowEngine::new(cfg, &raw, &raw, &clip, &NullNotifier)
            .with_on_update(move |st| {
                if let Some(ref p) = st.manual_prompt
                    && p.kind == ManualStepKind::Harvest
                {
                    saw_ref.store(true, std::sync::atomic::Ordering::SeqCst);
                    let _ = cmd_tx.send(WorkflowCommand::VerifyAndContinue);
                }
            })
            .run(&AtomicBool::new(false), &cmd_rx);
        (
            res,
            raw.events(),
            saw_manual.load(std::sync::atomic::Ordering::SeqCst),
        )
    }

    #[test]
    fn harvest_never_clicks_station_even_when_legacy_point_exists() {
        let (res, evs, manual) = run(true);
        assert_eq!(res.status, RunStatus::Hit, "{}", res.message);
        assert!(
            manual,
            "Harvest must still wait for the player's craft choice"
        );
        assert!(
            !evs.iter().any(|(k, _)| k == "left"),
            "automatic station opening is disabled for safety: {evs:?}"
        );
    }

    #[test]
    fn uncalibrated_harvest_station_still_hands_over_without_clicks() {
        let (res, evs, manual) = run(false);
        assert_eq!(res.status, RunStatus::Hit, "{}", res.message);
        assert!(manual);
        assert!(!evs.iter().any(|(k, _)| k == "left"));
    }
}

#[test]
fn map_ctrl_c_with_monster_level_and_atlas_drops_rejects_no_regen() {
    let ctrl_c_map = "\
Item Class: Maps
Rarity: Rare
Havoc Control
Map (Tier 16)
--------
Atlas Drops: +87% (augmented)
Item Rarity: +51% (augmented)
Monster Pack Size: +33% (augmented)
--------
Item Level: 85
--------
Monster Level: 83
--------
Monsters fire 2 additional Projectiles
Monsters deal 108% extra Physical Damage as Cold
Area contains many Totems
Monsters have 100% increased Area of Effect
Players cannot Regenerate Life, Mana or Energy Shield
Monsters gain a Power Charge on Hit
--------
Travel to a Map of this tier or lower by using this in a personal Map Device. Maps can only be used once.";

    let item = parse_item(ctrl_c_map).expect("map should parse");
    assert_eq!(item.explicit_lines.len(), 6, "got: {:?}", item.explicit_lines);
    assert!(
        !item.explicit_lines.iter().any(|l| l.contains("Monster Level")),
        "Monster Level must not leak into explicit_lines: {:?}",
        item.explicit_lines
    );
    assert!(
        item.explicit_lines
            .iter()
            .any(|l| l == "Players cannot Regenerate Life, Mana or Energy Shield"),
        "expected no-regen mod in explicit_lines: {:?}",
        item.explicit_lines
    );

    let db = poe_craft::mod_db::ModDb::load(std::path::Path::new("assets/mod_db.json"));
    let no_regen_concept = db
        .map_mod_concepts()
        .iter()
        .find(|c| c.label.contains("Players cannot Regenerate Life, Mana or Energy Shield"))
        .expect("no-regen concept in ModDb");

    let (unwanted, wanted) = db.build_map_mod_rules(&no_regen_concept.ids, &[]);
    assert!(wanted.is_empty());
    assert!(
        !unwanted.iter().any(|u| u.contains("Atlas Drops") || u.contains("Pack size")),
        "boilerplate lines must be stripped from unwanted rules: {unwanted:?}"
    );
    assert!(
        unwanted
            .iter()
            .any(|u| u == "Players cannot Regenerate Life, Mana or Energy Shield"),
        "distinctive line missing from unwanted: {unwanted:?}"
    );

    let rule = MatchRule::new(
        ".*".to_string(),
        MatchMode::Mods,
        wanted,
        unwanted,
        false,
        false,
        false,
        CurrencyKind::Chaos,
    )
    .unwrap();

    let res = evaluate(&item, &rule);
    assert!(!res.matched, "map with excluded no-regen mod must NOT pass");
    assert!(res.excluded_by.is_some());
}

#[test]
fn map_wanted_mod_concept_matches_with_boilerplate_stripped() {
    let ctrl_c_map = "\
Item Class: Maps
Rarity: Rare
Havoc Control
Map (Tier 16)
--------
Atlas Drops: +87% (augmented)
Item Rarity: +51% (augmented)
Monster Pack Size: +33% (augmented)
--------
Item Level: 85
--------
Monster Level: 83
--------
Monsters fire 2 additional Projectiles
Monsters deal 108% extra Physical Damage as Cold
Area contains many Totems
Monsters have 100% increased Area of Effect
Monsters gain a Power Charge on Hit
--------
Travel to a Map of this tier or lower by using this in a personal Map Device. Maps can only be used once.";

    let item = parse_item(ctrl_c_map).expect("map should parse");
    let db = poe_craft::mod_db::ModDb::load(std::path::Path::new("assets/mod_db.json"));
    let totems = db
        .map_mod_concepts()
        .iter()
        .find(|c| c.label.contains("Area contains many Totems"))
        .expect("totems concept in ModDb");

    let (unwanted, wanted) = db.build_map_mod_rules(&[], &totems.ids);
    assert_eq!(wanted.len(), 1, "wanted concept should collapse to 1 rule: {wanted:?}");
    let rule = MatchRule::new(
        ".*".to_string(),
        MatchMode::Mods,
        wanted,
        unwanted,
        false,
        false,
        false,
        CurrencyKind::Chaos,
    )
    .unwrap();

    let res = evaluate(&item, &rule);
    assert!(res.matched, "wanted map mod should match once boilerplate is stripped: {res:?}");
}

mod map_batch_tests {
    use super::*;
    use poe_craft::map_batch_engine::{MapBatchConfig, MapBatchEngine, MapSource, map_grid_points};
    use std::sync::atomic::Ordering as AtomicOrdering;

    const CHAOS_TIP: &str = "Item Class: Stackable Currency\nRarity: Currency\nChaos Orb\n--------\nStack Size: 500/20\n";
    const ALCH_TIP: &str = "Item Class: Stackable Currency\nRarity: Currency\nOrb of Alchemy\n--------\nStack Size: 500/20\n";
    const SCOUR_TIP: &str = "Item Class: Stackable Currency\nRarity: Currency\nOrb of Scouring\n--------\nStack Size: 500/20\n";
    const EXALT_TIP: &str = "Item Class: Stackable Currency\nRarity: Currency\nExalted Orb\n--------\nStack Size: 100/20\n";

    const MAP_RARE_BAD: &str = "\
Item Class: Maps
Rarity: Rare
Blighted Dread
Map (Tier 16)
--------
Item Level: 84
--------
Players cannot Regenerate Life, Mana or Energy Shield
Monsters have 100% increased Area of Effect";

    const MAP_RARE_BAD_2: &str = "\
Item Class: Maps
Rarity: Rare
Cursed Dread
Map (Tier 16)
--------
Item Level: 84
--------
Players cannot Regenerate Life, Mana or Energy Shield
Monsters' Attacks have 60% chance to Impale on Hit";

    const MAP_RARE_GOOD_4MOD: &str = "\
Item Class: Maps
Rarity: Rare
Mirage Paradise
Map (Tier 16)
--------
Item Level: 84
--------
{ Prefix Modifier \"Overrunning\" (Tier: 1) }
Area contains a Mirage
{ Suffix Modifier \"of Giants\" (Tier: 1) }
Monsters have 100% increased Area of Effect
{ Suffix Modifier \"of Toughness\" (Tier: 1) }
Monsters take 40% reduced Extra Damage from Critical Strikes
{ Prefix Modifier \"Impaling\" (Tier: 1) }
Monsters' Attacks have 60% chance to Impale on Hit";

    const MAP_RARE_GOOD_5MOD: &str = "\
Item Class: Maps
Rarity: Rare
Mirage Paradise
Map (Tier 16)
--------
Item Level: 84
--------
{ Prefix Modifier \"Overrunning\" (Tier: 1) }
Area contains a Mirage
{ Suffix Modifier \"of Giants\" (Tier: 1) }
Monsters have 100% increased Area of Effect
{ Suffix Modifier \"of Toughness\" (Tier: 1) }
Monsters take 40% reduced Extra Damage from Critical Strikes
{ Prefix Modifier \"Impaling\" (Tier: 1) }
Monsters' Attacks have 60% chance to Impale on Hit
{ Prefix Modifier \"Feral\" (Tier: 1) }
20% increased Monster Pack Size";

    const MAP_RARE_EXALT_BROKE: &str = "\
Item Class: Maps
Rarity: Rare
Mirage Paradise
Map (Tier 16)
--------
Item Level: 84
--------
{ Prefix Modifier \"Overrunning\" (Tier: 1) }
Area contains a Mirage
{ Suffix Modifier \"of Giants\" (Tier: 1) }
Monsters have 100% increased Area of Effect
{ Suffix Modifier \"of Toughness\" (Tier: 1) }
Monsters take 40% reduced Extra Damage from Critical Strikes
{ Prefix Modifier \"Impaling\" (Tier: 1) }
Monsters' Attacks have 60% chance to Impale on Hit
{ Suffix Modifier \"of Stasis\" (Tier: 1) }
Players cannot Regenerate Life, Mana or Energy Shield";

    const MAP_RARE_GOOD_6MOD: &str = "\
Item Class: Maps
Rarity: Rare
Mirage Paradise
Map (Tier 16)
--------
Item Level: 84
--------
{ Prefix Modifier \"Overrunning\" (Tier: 1) }
Area contains a Mirage
{ Suffix Modifier \"of Giants\" (Tier: 1) }
Monsters have 100% increased Area of Effect
{ Suffix Modifier \"of Toughness\" (Tier: 1) }
Monsters take 40% reduced Extra Damage from Critical Strikes
{ Prefix Modifier \"Impaling\" (Tier: 1) }
Monsters' Attacks have 60% chance to Impale on Hit
{ Prefix Modifier \"Feral\" (Tier: 1) }
20% increased Monster Pack Size
{ Suffix Modifier \"of Hordes\" (Tier: 1) }
Area contains many Totems";

    struct MockMapHarness {
        cursor: Mutex<Point>,
        shift_held: AtomicBool,
        alt_held: AtomicBool,
        suppress_shift_copy: AtomicBool,
        clicks: Mutex<Vec<(&'static str, Point, bool, bool)>>,
        orb_tips: BTreeMap<(i32, i32), &'static str>,
        cells: Mutex<BTreeMap<(i32, i32), VecDeque<String>>>,
    }

    impl MockMapHarness {
        fn new(orb_tips: BTreeMap<(i32, i32), &'static str>) -> Self {
            Self {
                cursor: Mutex::new(Point { x: 0, y: 0 }),
                shift_held: AtomicBool::new(false),
                alt_held: AtomicBool::new(false),
                suppress_shift_copy: AtomicBool::new(false),
                clicks: Mutex::new(Vec::new()),
                orb_tips,
                cells: Mutex::new(BTreeMap::new()),
            }
        }

        fn set_cell(&self, pt: Point, states: Vec<&str>) {
            self.cells.lock().unwrap().insert(
                (pt.x, pt.y),
                states.into_iter().map(str::to_string).collect(),
            );
        }

        fn click_count_at(&self, pt: Point, kind: &str) -> usize {
            self.clicks
                .lock()
                .unwrap()
                .iter()
                .filter(|(k, p, _, _)| *k == kind && *p == pt)
                .count()
        }

        fn left_clicks_at(&self, pt: Point) -> Vec<(bool, bool)> {
            self.clicks
                .lock()
                .unwrap()
                .iter()
                .filter(|(k, p, _, _)| *k == "left" && *p == pt)
                .map(|(_, _, s, a)| (*s, *a))
                .collect()
        }
    }

    impl HyprLike for MockMapHarness {
        fn move_cursor(&self, pt: Point) -> Result<(), String> {
            *self.cursor.lock().unwrap() = pt;
            Ok(())
        }
        fn get_cursor_pos(&self) -> Result<Point, String> {
            Ok(*self.cursor.lock().unwrap())
        }
        fn get_active_window(&self) -> Result<Value, String> {
            Ok(json!({"class": "steam_app_238960", "title": "Path of Exile"}))
        }
        fn is_window_matching(&self, _regex: &str) -> Result<bool, String> {
            Ok(true)
        }
        fn focus_window_matching(&self, _regex: &str) -> Result<bool, String> {
            Ok(true)
        }
    }

    impl VirtualInputLike for MockMapHarness {
        fn left_click(&self) {
            let pt = *self.cursor.lock().unwrap();
            let shift = self.shift_held.load(AtomicOrdering::SeqCst);
            let alt = self.alt_held.load(AtomicOrdering::SeqCst);
            self.clicks.lock().unwrap().push(("left", pt, shift, alt));
            let mut cells = self.cells.lock().unwrap();
            if let Some(q) = cells.get_mut(&(pt.x, pt.y))
                && q.len() > 1
            {
                q.pop_front();
            }
            if alt
                && let Some(q) = cells.get_mut(&(140, 100))
                && q.len() > 1
            {
                q.pop_front();
            }
        }
        fn right_click(&self) {
            let pt = *self.cursor.lock().unwrap();
            let shift = self.shift_held.load(AtomicOrdering::SeqCst);
            let alt = self.alt_held.load(AtomicOrdering::SeqCst);
            self.clicks.lock().unwrap().push(("right", pt, shift, alt));
        }
        fn micro_nudge(&self) {}
        fn press_ctrl_c(&self, _advanced: bool) {}
        fn shift_down(&self) {
            self.shift_held.store(true, AtomicOrdering::SeqCst);
        }
        fn shift_up(&self) {
            self.shift_held.store(false, AtomicOrdering::SeqCst);
        }
        fn alt_down(&self) {
            self.alt_held.store(true, AtomicOrdering::SeqCst);
        }
        fn alt_up(&self) {
            self.alt_held.store(false, AtomicOrdering::SeqCst);
        }
    }

    impl ClipboardLike for MockMapHarness {
        fn copy_with_sentinel(
            &self,
            _emit_copy: &dyn Fn(),
            _timeout_ms: u64,
            _poll_ms: u64,
            _pre_copy_settle_ms: u64,
        ) -> Option<String> {
            if self.suppress_shift_copy.load(AtomicOrdering::SeqCst)
                && self.shift_held.load(AtomicOrdering::SeqCst)
            {
                return None;
            }
            let pt = *self.cursor.lock().unwrap();
            if let Some(tip) = self.orb_tips.get(&(pt.x, pt.y)) {
                return Some((*tip).to_string());
            }
            self.cells
                .lock()
                .unwrap()
                .get(&(pt.x, pt.y))
                .and_then(|q| q.front().cloned())
        }
    }

    fn map_rule() -> MatchRule {
        MatchRule::new(
            ".*".into(),
            MatchMode::Mods,
            vec!["Area contains a Mirage".into()],
            vec!["Players cannot Regenerate Life, Mana or Energy Shield".into()],
            false,
            false,
            false,
            CurrencyKind::Chaos,
        )
        .unwrap()
    }

    fn base_profile() -> CoordProfile {
        let mut cur = BTreeMap::new();
        cur.insert("chaos".into(), Point { x: 100, y: 100 });
        cur.insert("alch".into(), Point { x: 120, y: 100 });
        cur.insert("scour".into(), Point { x: 140, y: 100 });
        cur.insert("exalt".into(), Point { x: 160, y: 100 });
        CoordProfile::new(Point { x: 500, y: 500 }, cur)
            .with_stash_tab("currency", Point { x: 50, y: 50 }, None)
            .with_stash_tab("maps", Point { x: 80, y: 50 }, None)
            .with_map_grid(
                Point { x: 200, y: 200 },
                Point { x: 420, y: 200 },
                Point { x: 200, y: 300 },
            )
            .with_map_tier_button(16, Point { x: 300, y: 150 })
            .with_inv_grid(
                Point { x: 600, y: 200 },
                Point { x: 820, y: 200 },
                Point { x: 600, y: 280 },
            )
    }

    #[test]
    fn map_batch_chaos_holds_shift_and_skips_redundant_tab_clicks() {
        let profile = base_profile();
        let inv_pts = map_grid_points(
            profile.inv_grid_tl.unwrap(),
            profile.inv_grid_tr.unwrap(),
            profile.inv_grid_bl.unwrap(),
            poe_craft::config::INV_GRID_COLS,
            poe_craft::config::INV_GRID_ROWS,
        );
        let mut tips = BTreeMap::new();
        tips.insert((100, 100), CHAOS_TIP);
        let harness = MockMapHarness::new(tips);
        // Cell 0 needs 3 chaos rolls; Cell 1 needs 1 chaos roll.
        harness.set_cell(inv_pts[0], vec![MAP_RARE_BAD, MAP_RARE_BAD_2, MAP_RARE_BAD, MAP_RARE_GOOD_4MOD]);
        harness.set_cell(inv_pts[1], vec![MAP_RARE_BAD, MAP_RARE_GOOD_4MOD]);

        let cfg = MapBatchConfig {
            window_regex: ".*".into(),
            check_window: false,
            max_rolls_per_map: 10,
            max_maps: 2,
            delay_ms: 0,
            copy_timeout_ms: 50,
            hover_settle_ms: 0,
            post_click_settle_ms: 0,
            shift_click: true,
            rule: map_rule(),
            currency: CurrencyKind::Chaos,
            source: MapSource::Inventory,
            selected_tiers: vec![],
            wisdom_pos: None,
            exalt_pos: None,
            use_exalt_slam: false,
        };
        let engine = MapBatchEngine {
            hypr: &harness,
            vinput: &harness,
            clipboard: &harness,
            profile: &profile,
            cfg: &cfg,
        };
        let stop = AtomicBool::new(false);
        let res = engine.run(&stop, |_| {});
        assert!(!res.stopped);
        assert_eq!(res.maps_good, 2, "res={res:?}");
        // Chaos orb picked up only ONCE across both maps (4 total rolls)!
        assert_eq!(harness.click_count_at(Point { x: 100, y: 100 }, "right"), 1);
        assert_eq!(harness.click_count_at(Point { x: 50, y: 50 }, "left"), 1);
        assert!(!harness.shift_held.load(AtomicOrdering::SeqCst));
    }

    #[test]
    fn map_batch_stash_alch_scour_batches_by_pass() {
        let profile = base_profile();
        let stash_pts = map_grid_points(
            profile.map_grid_tl.unwrap(),
            profile.map_grid_tr.unwrap(),
            profile.map_grid_bl.unwrap(),
            poe_craft::config::MAP_GRID_COLS,
            poe_craft::config::MAP_GRID_ROWS,
        );
        let mut tips = BTreeMap::new();
        tips.insert((120, 100), ALCH_TIP);
        tips.insert((140, 100), SCOUR_TIP);
        let harness = MockMapHarness::new(tips);
        // 2 rare bad maps -> each scoured then alched -> both hit GOOD on pass 1.
        harness.set_cell(stash_pts[0], vec![MAP_RARE_BAD, MAP_RARE_BAD, MAP_RARE_GOOD_4MOD]);
        harness.set_cell(stash_pts[1], vec![MAP_RARE_BAD, MAP_RARE_BAD, MAP_RARE_GOOD_4MOD]);

        let cfg = MapBatchConfig {
            window_regex: ".*".into(),
            check_window: false,
            max_rolls_per_map: 5,
            max_maps: 2,
            delay_ms: 0,
            copy_timeout_ms: 50,
            hover_settle_ms: 0,
            post_click_settle_ms: 0,
            shift_click: false,
            rule: map_rule(),
            currency: CurrencyKind::AlchScour,
            source: MapSource::Stash,
            selected_tiers: vec![16],
            wisdom_pos: None,
            exalt_pos: None,
            use_exalt_slam: false,
        };
        let engine = MapBatchEngine {
            hypr: &harness,
            vinput: &harness,
            clipboard: &harness,
            profile: &profile,
            cfg: &cfg,
        };
        let stop = AtomicBool::new(false);
        let res = engine.run(&stop, |_| {});
        assert_eq!(res.maps_good, 2, "res={res:?}");
        // Tier button clicked only at start (2 clicks), NOT per orb!
        assert_eq!(harness.click_count_at(Point { x: 300, y: 150 }, "left"), 2);
        // Scour & Alch each picked up only ONCE for both maps!
        assert_eq!(harness.click_count_at(Point { x: 140, y: 100 }, "right"), 1);
        assert_eq!(harness.click_count_at(Point { x: 120, y: 100 }, "right"), 1);
    }

    #[test]
    fn map_batch_exalt_slam_rerolls_on_unwanted_mod() {
        let profile = base_profile();
        let inv_pts = map_grid_points(
            profile.inv_grid_tl.unwrap(),
            profile.inv_grid_tr.unwrap(),
            profile.inv_grid_bl.unwrap(),
            poe_craft::config::INV_GRID_COLS,
            poe_craft::config::INV_GRID_ROWS,
        );
        let mut tips = BTreeMap::new();
        tips.insert((100, 100), CHAOS_TIP);
        tips.insert((160, 100), EXALT_TIP);
        let harness = MockMapHarness::new(tips);
        // Starts GOOD (4 mods) -> Exalt hits unwanted mod -> Chaos rerolls to GOOD (4 mods) -> Exalt slams to 5 -> 6 mods.
        harness.set_cell(
            inv_pts[0],
            vec![
                MAP_RARE_GOOD_4MOD,
                MAP_RARE_EXALT_BROKE,
                MAP_RARE_GOOD_4MOD,
                MAP_RARE_GOOD_5MOD,
                MAP_RARE_GOOD_6MOD,
            ],
        );

        let cfg = MapBatchConfig {
            window_regex: ".*".into(),
            check_window: false,
            max_rolls_per_map: 5,
            max_maps: 1,
            delay_ms: 0,
            copy_timeout_ms: 50,
            hover_settle_ms: 0,
            post_click_settle_ms: 0,
            shift_click: true,
            rule: map_rule(),
            currency: CurrencyKind::Chaos,
            source: MapSource::Inventory,
            selected_tiers: vec![],
            wisdom_pos: None,
            exalt_pos: Some(Point { x: 160, y: 100 }),
            use_exalt_slam: true,
        };
        let engine = MapBatchEngine {
            hypr: &harness,
            vinput: &harness,
            clipboard: &harness,
            profile: &profile,
            cfg: &cfg,
        };
        let stop = AtomicBool::new(false);
        let res = engine.run(&stop, |_| {});
        assert_eq!(res.maps_good, 1, "res={res:?}");
        assert_eq!(res.maps_bad, 0);
    }

    #[test]
    fn map_batch_shift_copy_fallback() {
        let profile = base_profile();
        let inv_pts = map_grid_points(
            profile.inv_grid_tl.unwrap(),
            profile.inv_grid_tr.unwrap(),
            profile.inv_grid_bl.unwrap(),
            poe_craft::config::INV_GRID_COLS,
            poe_craft::config::INV_GRID_ROWS,
        );
        let mut tips = BTreeMap::new();
        tips.insert((100, 100), CHAOS_TIP);
        let harness = MockMapHarness::new(tips);
        harness.suppress_shift_copy.store(true, AtomicOrdering::SeqCst);
        harness.set_cell(inv_pts[0], vec![MAP_RARE_BAD, MAP_RARE_GOOD_4MOD]);

        let cfg = MapBatchConfig {
            window_regex: ".*".into(),
            check_window: false,
            max_rolls_per_map: 5,
            max_maps: 1,
            delay_ms: 0,
            copy_timeout_ms: 50,
            hover_settle_ms: 0,
            post_click_settle_ms: 0,
            shift_click: true,
            rule: map_rule(),
            currency: CurrencyKind::Chaos,
            source: MapSource::Inventory,
            selected_tiers: vec![],
            wisdom_pos: None,
            exalt_pos: None,
            use_exalt_slam: false,
        };
        let engine = MapBatchEngine {
            hypr: &harness,
            vinput: &harness,
            clipboard: &harness,
            profile: &profile,
            cfg: &cfg,
        };
        let stop = AtomicBool::new(false);
        let res = engine.run(&stop, |_| {});
        assert_eq!(res.maps_good, 1, "res={res:?}");
        assert!(!harness.shift_held.load(AtomicOrdering::SeqCst));
    }

    #[test]
    fn map_batch_stash_alch_scour_uses_alt_toggle_without_moving_to_scour() {
        let profile = base_profile();
        let stash_pts = map_grid_points(
            profile.map_grid_tl.unwrap(),
            profile.map_grid_tr.unwrap(),
            profile.map_grid_bl.unwrap(),
            poe_craft::config::MAP_GRID_COLS,
            poe_craft::config::MAP_GRID_ROWS,
        );
        let mut tips = BTreeMap::new();
        tips.insert((120, 100), ALCH_TIP);
        tips.insert((140, 100), SCOUR_TIP);
        let harness = MockMapHarness::new(tips);
        // Cell 0: Rare bad -> Alt+Click (Scour) -> Normal -> Click (Alch) -> Rare good
        harness.set_cell(stash_pts[0], vec![MAP_RARE_BAD, MAP_RARE_BAD_2, MAP_RARE_GOOD_4MOD]);
        // Cell 1: Rare bad -> Alt+Click (Scour) -> Normal -> Click (Alch) -> Rare good
        harness.set_cell(stash_pts[1], vec![MAP_RARE_BAD, MAP_RARE_BAD_2, MAP_RARE_GOOD_4MOD]);

        let cfg = MapBatchConfig {
            window_regex: ".*".into(),
            check_window: false,
            max_rolls_per_map: 5,
            max_maps: 2,
            delay_ms: 0,
            copy_timeout_ms: 50,
            hover_settle_ms: 0,
            post_click_settle_ms: 0,
            shift_click: true,
            rule: map_rule(),
            currency: CurrencyKind::AlchScour,
            source: MapSource::Stash,
            selected_tiers: vec![16],
            wisdom_pos: None,
            exalt_pos: None,
            use_exalt_slam: false,
        };
        let engine = MapBatchEngine {
            hypr: &harness,
            vinput: &harness,
            clipboard: &harness,
            profile: &profile,
            cfg: &cfg,
        };
        let stop = AtomicBool::new(false);
        let res = engine.run(&stop, |_| {});
        assert_eq!(res.maps_good, 2, "res={res:?}");
        // Alch picked up ONCE, Scour NEVER right-clicked!
        assert_eq!(harness.click_count_at(Point { x: 120, y: 100 }, "right"), 1);
        assert_eq!(harness.click_count_at(Point { x: 140, y: 100 }, "right"), 0);
        // Currency tab clicked only ONCE for the entire batch!
        assert_eq!(harness.click_count_at(Point { x: 50, y: 50 }, "left"), 1);
        // Each map cell received [(shift=true, alt=true) for Scour, (shift=true, alt=false) for Alch].
        assert_eq!(harness.left_clicks_at(stash_pts[0]), vec![(true, true), (true, false)]);
        assert_eq!(harness.left_clicks_at(stash_pts[1]), vec![(true, true), (true, false)]);
        assert!(!harness.alt_held.load(AtomicOrdering::SeqCst));
        assert!(!harness.shift_held.load(AtomicOrdering::SeqCst));
    }

    #[test]
    fn map_batch_inventory_alch_scour_uses_alt_toggle() {
        let profile = base_profile();
        let inv_pts = map_grid_points(
            profile.inv_grid_tl.unwrap(),
            profile.inv_grid_tr.unwrap(),
            profile.inv_grid_bl.unwrap(),
            poe_craft::config::INV_GRID_COLS,
            poe_craft::config::INV_GRID_ROWS,
        );
        let mut tips = BTreeMap::new();
        tips.insert((120, 100), ALCH_TIP);
        tips.insert((140, 100), SCOUR_TIP);
        let harness = MockMapHarness::new(tips);
        harness.set_cell(inv_pts[0], vec![MAP_RARE_BAD, MAP_RARE_BAD_2, MAP_RARE_GOOD_4MOD]);

        let cfg = MapBatchConfig {
            window_regex: ".*".into(),
            check_window: false,
            max_rolls_per_map: 5,
            max_maps: 1,
            delay_ms: 0,
            copy_timeout_ms: 50,
            hover_settle_ms: 0,
            post_click_settle_ms: 0,
            shift_click: true,
            rule: map_rule(),
            currency: CurrencyKind::AlchScour,
            source: MapSource::Inventory,
            selected_tiers: vec![],
            wisdom_pos: None,
            exalt_pos: None,
            use_exalt_slam: false,
        };
        let engine = MapBatchEngine {
            hypr: &harness,
            vinput: &harness,
            clipboard: &harness,
            profile: &profile,
            cfg: &cfg,
        };
        let stop = AtomicBool::new(false);
        let res = engine.run(&stop, |_| {});
        assert_eq!(res.maps_good, 1, "res={res:?}");
        assert_eq!(harness.click_count_at(Point { x: 120, y: 100 }, "right"), 1);
        assert_eq!(harness.click_count_at(Point { x: 140, y: 100 }, "right"), 0);
        assert_eq!(harness.left_clicks_at(inv_pts[0]), vec![(true, true), (true, false)]);
        assert!(!harness.alt_held.load(AtomicOrdering::SeqCst));
        assert!(!harness.shift_held.load(AtomicOrdering::SeqCst));
    }

    #[test]
    fn map_batch_alch_scour_stops_immediately_when_scour_insufficient() {
        let profile = base_profile();
        let inv_pts = map_grid_points(
            profile.inv_grid_tl.unwrap(),
            profile.inv_grid_tr.unwrap(),
            profile.inv_grid_bl.unwrap(),
            poe_craft::config::INV_GRID_COLS,
            poe_craft::config::INV_GRID_ROWS,
        );
        let mut tips = BTreeMap::new();
        tips.insert((120, 100), ALCH_TIP);
        tips.insert(
            (140, 100),
            "Item Class: Stackable Currency\nRarity: Currency\nOrb of Scouring\n--------\nStack Size: 0/20\n",
        );
        let harness = MockMapHarness::new(tips);
        harness.set_cell(inv_pts[0], vec![MAP_RARE_BAD]);
        harness.set_cell(inv_pts[1], vec![MAP_RARE_BAD]);

        let cfg = MapBatchConfig {
            window_regex: ".*".into(),
            check_window: false,
            max_rolls_per_map: 5,
            max_maps: 2,
            delay_ms: 0,
            copy_timeout_ms: 50,
            hover_settle_ms: 0,
            post_click_settle_ms: 0,
            shift_click: true,
            rule: map_rule(),
            currency: CurrencyKind::AlchScour,
            source: MapSource::Inventory,
            selected_tiers: vec![],
            wisdom_pos: None,
            exalt_pos: None,
            use_exalt_slam: false,
        };
        let engine = MapBatchEngine {
            hypr: &harness,
            vinput: &harness,
            clipboard: &harness,
            profile: &profile,
            cfg: &cfg,
        };
        let stop = AtomicBool::new(false);
        let res = engine.run(&stop, |_| {});
        assert_eq!(res.errors, 1, "batch must stop after first insufficient scour: {res:?}");
        assert_eq!(res.maps_done, 1, "must not continue to second map: {res:?}");
        assert!(res.message.to_ascii_lowercase().contains("scour"), "res={res:?}");
    }

    #[test]
    fn map_batch_alch_scour_detects_mid_batch_scour_depletion() {
        let profile = base_profile();
        let inv_pts = map_grid_points(
            profile.inv_grid_tl.unwrap(),
            profile.inv_grid_tr.unwrap(),
            profile.inv_grid_bl.unwrap(),
            poe_craft::config::INV_GRID_COLS,
            poe_craft::config::INV_GRID_ROWS,
        );
        let mut tips = BTreeMap::new();
        tips.insert((120, 100), ALCH_TIP);
        let harness = MockMapHarness::new(tips);
        // Simulate scour starting with stock 10, then depleting to 0 after first map.
        harness.set_cell(
            Point { x: 140, y: 100 },
            vec![
                SCOUR_TIP,
                "Item Class: Stackable Currency\nRarity: Currency\nOrb of Scouring\n--------\nStack Size: 0/20\n",
            ],
        );
        // Cell 0 rolls once to GOOD; Cell 1 stays unchanged (scour ran out!).
        harness.set_cell(inv_pts[0], vec![MAP_RARE_BAD, MAP_RARE_BAD_2, MAP_RARE_GOOD_4MOD]);
        harness.set_cell(inv_pts[1], vec![MAP_RARE_BAD]);

        let cfg = MapBatchConfig {
            window_regex: ".*".into(),
            check_window: false,
            max_rolls_per_map: 5,
            max_maps: 3,
            delay_ms: 0,
            copy_timeout_ms: 50,
            hover_settle_ms: 0,
            post_click_settle_ms: 0,
            shift_click: true,
            rule: map_rule(),
            currency: CurrencyKind::AlchScour,
            source: MapSource::Inventory,
            selected_tiers: vec![],
            wisdom_pos: None,
            exalt_pos: None,
            use_exalt_slam: false,
        };
        let engine = MapBatchEngine {
            hypr: &harness,
            vinput: &harness,
            clipboard: &harness,
            profile: &profile,
            cfg: &cfg,
        };
        let stop = AtomicBool::new(false);
        let res = engine.run(&stop, |_| {});
        assert_eq!(res.maps_good, 1, "res={res:?}");
        assert_eq!(res.errors, 1, "must detect mid-batch scour depletion: {res:?}");
        assert!(res.message.to_ascii_lowercase().contains("scour"), "res={res:?}");
        assert!(!harness.alt_held.load(AtomicOrdering::SeqCst));
        assert!(!harness.shift_held.load(AtomicOrdering::SeqCst));
    }

    #[test]
    fn map_batch_alch_scour_keeps_alt_toggle_across_empty_cell() {
        let profile = base_profile();
        let inv_pts = map_grid_points(
            profile.inv_grid_tl.unwrap(),
            profile.inv_grid_tr.unwrap(),
            profile.inv_grid_bl.unwrap(),
            poe_craft::config::INV_GRID_COLS,
            poe_craft::config::INV_GRID_ROWS,
        );
        let mut tips = BTreeMap::new();
        tips.insert((120, 100), ALCH_TIP);
        tips.insert((140, 100), SCOUR_TIP);
        let harness = MockMapHarness::new(tips);
        // Cell 0 rolls to GOOD; Cell 1 is empty; Cell 2 must STILL use Shift+Alch & Alt-toggle Scour!
        harness.set_cell(inv_pts[0], vec![MAP_RARE_BAD, MAP_RARE_BAD_2, MAP_RARE_GOOD_4MOD]);
        harness.set_cell(inv_pts[2], vec![MAP_RARE_BAD, MAP_RARE_BAD_2, MAP_RARE_GOOD_4MOD]);

        let cfg = MapBatchConfig {
            window_regex: ".*".into(),
            check_window: false,
            max_rolls_per_map: 5,
            max_maps: 2,
            delay_ms: 0,
            copy_timeout_ms: 50,
            hover_settle_ms: 0,
            post_click_settle_ms: 0,
            shift_click: true,
            rule: map_rule(),
            currency: CurrencyKind::AlchScour,
            source: MapSource::Inventory,
            selected_tiers: vec![],
            wisdom_pos: None,
            exalt_pos: None,
            use_exalt_slam: false,
        };
        let engine = MapBatchEngine {
            hypr: &harness,
            vinput: &harness,
            clipboard: &harness,
            profile: &profile,
            cfg: &cfg,
        };
        let stop = AtomicBool::new(false);
        let res = engine.run(&stop, |_| {});
        assert_eq!(res.maps_good, 2, "res={res:?}");
        assert_eq!(harness.click_count_at(Point { x: 140, y: 100 }, "right"), 0);
        assert_eq!(harness.left_clicks_at(inv_pts[0]), vec![(true, true), (true, false)]);
        assert_eq!(harness.left_clicks_at(inv_pts[2]), vec![(true, true), (true, false)]);
        assert!(!harness.alt_held.load(AtomicOrdering::SeqCst));
        assert!(!harness.shift_held.load(AtomicOrdering::SeqCst));
    }

    #[test]
    fn map_wanted_mod_and_vs_or_mode() {
        let map_with_totems = parse_item(
            "Item Class: Maps\nRarity: Rare\nHavoc Control\nMap (Tier 16)\n--------\nArea contains many Totems\nMonsters have 100% increased Area of Effect",
        )
        .unwrap();
        let map_with_totems_and_noregen = parse_item(
            "Item Class: Maps\nRarity: Rare\nHavoc Control\nMap (Tier 16)\n--------\nArea contains many Totems\nPlayers cannot Regenerate Life, Mana or Energy Shield",
        )
        .unwrap();
        let wanted = vec![
            "Area contains a Mirage".to_string(),
            "Area contains many Totems".to_string(),
        ];
        let unwanted = vec!["Players cannot Regenerate Life, Mana or Energy Shield".to_string()];

        let and_rule = MatchRule::for_map_mods(
            wanted.clone(),
            unwanted.clone(),
            "and",
            CurrencyKind::Chaos,
        )
        .unwrap();
        assert!(!evaluate(&map_with_totems, &and_rule).matched, "AND must require both Mirage and Totems");

        let or_rule = MatchRule::for_map_mods(wanted, unwanted, "or", CurrencyKind::Chaos).unwrap();
        assert!(evaluate(&map_with_totems, &or_rule).matched, "OR must pass when Totems matches");
        assert!(!evaluate(&map_with_totems_and_noregen, &or_rule).matched, "OR must still reject excluded mods");
    }

    #[test]
    fn map_excluded_and_vs_or_mode() {
        let map_one_bad = parse_item(
            "Item Class: Maps\nRarity: Rare\nHavoc Control\nMap (Tier 16)\n--------\nArea contains many Totems\nPlayers cannot Regenerate Life, Mana or Energy Shield",
        )
        .unwrap();
        let map_both_bad = parse_item(
            "Item Class: Maps\nRarity: Rare\nHavoc Control\nMap (Tier 16)\n--------\nArea contains many Totems\nPlayers cannot Regenerate Life, Mana or Energy Shield\nMonsters cannot be Leeched from",
        )
        .unwrap();
        let wanted = vec!["Area contains many Totems".to_string()];
        let unwanted = vec![
            "Players cannot Regenerate Life, Mana or Energy Shield".to_string(),
            "Monsters cannot be Leeched from".to_string(),
        ];

        // Exclude OR: 1 excluded mod is enough to reject.
        let ex_or = MatchRule::for_map_mods_with_modes(
            wanted.clone(),
            unwanted.clone(),
            "or",
            "and",
            CurrencyKind::Chaos,
        )
        .unwrap();
        assert!(!evaluate(&map_one_bad, &ex_or).matched);
        assert!(!evaluate(&map_both_bad, &ex_or).matched);

        // Exclude AND: only reject if BOTH excluded mods are present together.
        let ex_and = MatchRule::for_map_mods_with_modes(
            wanted,
            unwanted,
            "and",
            "and",
            CurrencyKind::Chaos,
        )
        .unwrap();
        assert!(evaluate(&map_one_bad, &ex_and).matched, "Exclude AND must allow map with only one excluded mod");
        assert!(!evaluate(&map_both_bad, &ex_and).matched, "Exclude AND must reject map with all excluded mods");
    }

    #[test]
    fn nightmare_map_uber_mod_boilerplate_stripped() {
        let db = poe_craft::mod_db::ModDb::load(std::path::Path::new("/nonexistent/mod_db.json"));
        let unwanted_ids = vec![
            "area:prefix:base:MapUberModLessFlaskEffect:map_currency_drop_chance_+%_final_from_uber_mod+map_drop_scaling_+%+map_item_drop_rarity_+%+map_pack_size_+%+map_player_flask_effect_+%_final:uber_tier_map:1,default:0".to_string(),
            "area:suffix:base:MapUberModGlobalDefences:map_drop_scaling_+%+map_item_drop_rarity_+%+map_pack_size_+%+map_player_global_defences_+%+map_scarab_drop_chance_+%_final_from_uber_mod:uber_tier_map:1,default:0".to_string(),
        ];
        let (unwanted, wanted) = db.build_map_mod_rules_grouped(&unwanted_ids, &[]);
        let rule = MatchRule::for_map_mods_with_modes(wanted, unwanted, "or", "and", CurrencyKind::Chaos).unwrap();

        let item = parse_item(
            "Item Class: Maps\nRarity: Rare\nDestiny Hustle\nNightmare Map\n--------\nAtlas Drops: +84% (augmented)\nItem Rarity: +51% (augmented)\nMonster Pack Size: +45% (augmented)\nMore Maps: +40% (augmented)\nMore Threads: +35% (augmented)\nMore Currency: +47% (augmented)\n--------\nItem Level: 84\n--------\nMonster Level: 83\n--------\nMonsters inflict 2 Grasping Vines on Hit\n25% more Monster Life\nMonsters cannot be Stunned\nPlayers have 40% less effect of Flasks applied to them\nArea contains Unstable Tentacle Fiends\nPlayers have 30% less Defences\nPlayers are Cursed with Enfeeble\n--------\nTravel to a Map of this tier or lower by using this in a personal Map Device. Maps can only be used once.\n--------\nModifiable with Limited Currency",
        ).unwrap();

        assert!(
            !evaluate(&item, &rule).matched,
            "Nightmare Map with uber less flask effect / less defences must be rejected in Exclude OR mode"
        );
    }

    #[test]
    fn map_multiline_mod_matches_regardless_of_line_order() {
        let db = poe_craft::mod_db::ModDb::load(std::path::Path::new("/nonexistent/mod_db.json"));
        let unwanted_ids = vec![
            "area:suffix:base:MapPlayersBlockAndArmour:map_drop_scaling_+%+map_item_drop_rarity_+%+map_pack_size_+%+map_players_armour_+%_final+map_players_block_chance_+%:uber_tier_map:0,top_tier_map:1,maven_map:0,expedition_logbook:0,primordial_map:0,default:0".to_string(),
        ];
        let (unwanted, wanted) = db.build_map_mod_rules_grouped(&unwanted_ids, &[]);
        let rule = MatchRule::for_map_mods_with_modes(wanted, unwanted, "or", "and", CurrencyKind::Chaos).unwrap();

        let item = parse_item(
            "Item Class: Maps\nRarity: Rare\nDoomed Nexus\nMap (Tier 16)\n--------\nAtlas Drops: +84% (augmented)\nItem Rarity: +50% (augmented)\nMonster Pack Size: +32% (augmented)\n--------\nItem Level: 83\n--------\nMonster Level: 83\n--------\nMap contains Al-Hezmin's Citadel (implicit)\n--------\nArea is inhabited by Solaris fanatics\nUnique Boss deals 25% increased Damage\nUnique Boss has 30% increased Attack and Cast Speed\nMonsters gain 47% of Maximum Life as Extra Maximum Energy Shield\nMonsters have 388% increased Critical Strike Chance\n+42% to Monster Critical Strike Multiplier\nPlayers have 30% less Armour\nPlayers have 40% reduced Chance to Block\nArea contains a Mirage\n--------\nTravel to a Map of this tier or lower by using this in a personal Map Device. Maps can only be used once.",
        ).unwrap();

        assert!(
            !evaluate(&item, &rule).matched,
            "Map with less Armour before reduced Chance to Block must be rejected even when DB lists Block before Armour"
        );
    }
}



