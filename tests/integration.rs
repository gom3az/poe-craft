use std::collections::{BTreeMap, VecDeque};
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use poe_craft::clipboard::ClipboardLike;
use poe_craft::config::{
    CoordProfile, PoePresetsConfig, load_presets_config, load_profile, save_presets_config,
    save_profile,
};
use poe_craft::engine::{AltSpamEngine, EngineConfig, RunStatus};
use poe_craft::hud::{HudState, InputEvent, MouseEv, MouseKind, parse_input_events};
use poe_craft::hypr::{HyprLike, Point};
use poe_craft::matcher::{
    MatchMode, MatchRule, evaluate, parse_chromatic_spec, parse_fusing_spec, parse_jeweller_spec,
};
use poe_craft::notify::NotifierLike;
use poe_craft::parser::{CurrencyKind, ModKind, parse_item};
use poe_craft::recipe::{
    DecisionKind, decide_next_action, default_recipes_raw, load_recipes, parse_recipe_value,
};
use poe_craft::recipe_engine::{RecipeEngine, RecipeEngineConfig};
use poe_craft::theme::HudTheme;
use poe_craft::uinput::{VirtualInput, VirtualInputLike};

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

#[test]
fn hud_state_tabs_recipes_scroll_and_mouse() {
    let dir = std::env::temp_dir().join(format!("flex-poe-test-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let presets_p = dir.join("presets.json");
    let coords_p = dir.join("coords.json");
    let recipes_p = dir.join("recipes.json");

    let (empty_recipes, errs) = load_recipes(&recipes_p, true, false);
    assert!(errs.is_empty());
    assert!(empty_recipes.is_empty());

    // Populate 8 sample recipes to verify HUD list scrolling
    let recipes: Vec<_> = default_recipes_raw()
        .iter()
        .map(|v| parse_recipe_value(v).unwrap())
        .collect();
    assert_eq!(recipes.len(), 8);

    let mut st = HudState::new(
        PoePresetsConfig::default(),
        None,
        "default".into(),
        presets_p.clone(),
        coords_p.clone(),
        recipes_p.clone(),
        recipes,
        "f7".into(),
        "f9".into(),
        HudTheme::default(),
    );

    let _ = st.render(68, 16);
    st.set_tab("recipes");
    let frame = st.render(68, 16);
    assert!(frame.contains("1-5/8 ↕"));

    // Down arrow 7 times should auto-scroll to reveal recipe #8
    for _ in 0..7 {
        st.handle_key("down", "", 5);
    }
    let frame2 = st.render(68, 16);
    assert!(frame2.contains("4-8/8 ↕"));
    assert!(frame2.contains("Warstaff T1 Phys"));

    // Parse SGR mouse click
    let (evs, rem) = parse_input_events(b"\x1b[<0;10;4M");
    assert!(rem.is_empty());
    assert_eq!(
        evs,
        vec![InputEvent::Mouse(MouseEv {
            kind: MouseKind::Left,
            x: 9,
            y: 3
        })]
    );

    // Config roundtrip
    save_presets_config(&st.cfg, &presets_p).unwrap();
    let reloaded = load_presets_config(&presets_p);
    assert_eq!(reloaded.active_tab, "recipes");

    let mut cur = BTreeMap::new();
    cur.insert("alt".into(), Point { x: 10, y: 20 });
    let prof = CoordProfile::new(Point { x: 30, y: 40 }, cur);
    save_profile(&prof, "default", &coords_p).unwrap();
    let loaded_prof = load_profile("default", &coords_p).unwrap();
    assert_eq!(loaded_prof.item_pos, Point { x: 30, y: 40 });
    assert_eq!(loaded_prof.get_slot("alt"), Some(Point { x: 10, y: 20 }));

    let _ = std::fs::remove_dir_all(&dir);
}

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

    // HUD with tray enabled maps Esc -> minimize, Ctrl+Q -> quit_app, and renders minimize hitbox
    let dir = std::env::temp_dir().join(format!("poe-craft-tray-test-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let mut st = HudState::new(
        PoePresetsConfig::default(),
        None,
        "default".into(),
        dir.join("presets.json"),
        dir.join("coords.json"),
        dir.join("recipes.json"),
        Vec::new(),
        "f7".into(),
        "f9".into(),
        HudTheme::default(),
    );
    st.has_tray = true;
    let frame = st.render(68, 16);
    assert!(frame.contains(" ─ "));
    assert_eq!(st.handle_key("esc", "", 5).as_deref(), Some("minimize"));
    assert_eq!(st.handle_key("ctrl_q", "", 5).as_deref(), Some("quit_app"));

    let (evs, _) = parse_input_events(b"\x11");
    assert_eq!(evs, vec![InputEvent::Key("ctrl_q".into())]);

    let min_box = st
        .hitboxes
        .iter()
        .find(|b| b.id == "minimize")
        .cloned()
        .unwrap();
    let click_min = st.handle_mouse(
        MouseEv {
            kind: MouseKind::Left,
            x: min_box.x0,
            y: min_box.y,
        },
        5,
    );
    assert_eq!(click_min.as_deref(), Some("minimize"));

    let close_box = st
        .hitboxes
        .iter()
        .find(|b| b.id == "close")
        .cloned()
        .unwrap();
    let click_close = st.handle_mouse(
        MouseEv {
            kind: MouseKind::Left,
            x: close_box.x0,
            y: close_box.y,
        },
        5,
    );
    assert_eq!(click_close.as_deref(), Some("quit_app"));

    let _ = std::fs::remove_dir_all(&dir);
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
fn hud_visual_builder_search_select_save_and_edit() {
    let dir = std::env::temp_dir().join(format!("poe-craft-hud-builder-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let presets_p = dir.join("presets.json");
    let coords_p = dir.join("coords.json");
    let recipes_p = dir.join("recipes.json");
    let (recipes, _) = load_recipes(&recipes_p, true, true);

    let mut st = HudState::new(
        PoePresetsConfig::default(),
        None,
        "default".into(),
        presets_p,
        coords_p,
        recipes_p.clone(),
        recipes,
        "f7".into(),
        "f9".into(),
        HudTheme::default(),
    );
    st.set_tab("recipes");
    let _ = st.render(72, 16);

    // Click `+ new` chip on Recipes tab
    let new_box = st
        .hitboxes
        .iter()
        .find(|b| b.id == "chip_new_recipe")
        .cloned()
        .expect("+ new hitbox");
    let cmd = st.handle_mouse(
        MouseEv {
            kind: MouseKind::Left,
            x: new_box.x0,
            y: new_box.y,
        },
        5,
    );
    assert_eq!(cmd.as_deref(), Some("builder_open"));
    assert!(st.builder.is_some());

    // Render expanded builder & type "merciless" to search
    let frame = st.render(98, 26);
    assert!(frame.contains("Recipe Builder"));
    for ch in "merciless".chars() {
        st.handle_key(&ch.to_string(), "", 12);
    }
    let frame2 = st.render(98, 26);
    assert!(frame2.contains("Merciless"));

    // Press Enter to toggle top hit as Want, then Ctrl+S to save
    st.handle_key("enter", "", 12);
    assert_eq!(st.builder.as_ref().unwrap().spec.want_mods().len(), 1);
    let save_cmd = st.handle_key("ctrl_s", "", 12);
    assert_eq!(save_cmd.as_deref(), Some("builder_close"));
    assert!(st.builder.is_none());

    // New custom recipe should now be active and re-openable via edit
    let new_idx = st
        .recipes
        .iter()
        .position(|r| !r.is_builtin && r.builder_spec.is_some())
        .expect("saved custom recipe");
    assert!(st.open_edit_recipe_builder(new_idx));
    assert_eq!(st.builder.as_ref().unwrap().spec.want_mods().len(), 1);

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
