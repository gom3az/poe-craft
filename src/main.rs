//! Cross-platform native Rust CLI, native egui GUI & system tray launcher for poe-craft.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use clap::{Args, Parser, Subcommand};
use serde_json::Value;

use poe_craft::app::{IpcRequest, default_control_socket, launch_or_control, send_ipc};
use poe_craft::clipboard::{Clipboard, ClipboardLike};
use poe_craft::config::{
    CoordProfile, default_coords_file, default_recipes_file, load_profile, orb_display_name,
    required_orb_slots, save_profile,
};
use poe_craft::engine::{AltSpamEngine, EngineConfig, RunStatus};
use poe_craft::gui::{GuiOptions, run_native_gui};
#[cfg(target_os = "linux")]
use poe_craft::hud::{HudOptions, run_interactive_hud};
use poe_craft::hypr::{DEFAULT_POE_WINDOW_REGEX, HyprLike, Point};
use poe_craft::matcher::{MatchMode, MatchRule, evaluate};
use poe_craft::mod_db::{compile_repoe_files, default_mod_db_file, sync_mod_db_from_repoe};
use poe_craft::notify::Notifier;
use poe_craft::parser::{CurrencyKind, parse_item};
use poe_craft::platform::Platform;
use poe_craft::recipe::{
    DecisionKind, Recipe, decide_next_action, load_recipes, parse_recipe_value,
    validate_recipe_target,
};
use poe_craft::recipe_engine::{RecipeEngine, RecipeEngineConfig};
use poe_craft::uinput::VirtualInputLike;

fn register_term_signals(flag_ref: &Arc<AtomicBool>) {
    #[cfg(target_os = "linux")]
    {
        let _ = signal_hook::flag::register(signal_hook::consts::SIGINT, Arc::clone(flag_ref));
        let _ = signal_hook::flag::register(signal_hook::consts::SIGTERM, Arc::clone(flag_ref));
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = flag_ref;
    }
}

const GREEN: &str = "\x1b[32m";
const YELLOW: &str = "\x1b[33m";
const RED: &str = "\x1b[31m";
const CYAN: &str = "\x1b[36m";
const BOLD: &str = "\x1b[1m";
const DIM: &str = "\x1b[2m";
const RESET: &str = "\x1b[0m";

fn c(color: &str, text: &str) -> String {
    if std::io::stdout().is_terminal() {
        format!("{color}{text}{RESET}")
    } else {
        text.to_string()
    }
}

#[derive(Parser, Debug)]
#[command(
    name = "poe-craft",
    about = "Standalone native Rust Path of Exile multi-currency & recipe auto-crafter with interactive HUD & tray"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Launch standalone tray app or show/focus the HUD window (default when run with no args)
    Show {
        #[arg(long, default_value = "default")]
        profile: String,
    },
    /// Toggle the HUD window (minimize to tray / restore), starting the standalone app if not running
    Toggle {
        #[arg(long, default_value = "default")]
        profile: String,
    },
    /// Minimize the running HUD window to the system tray
    Hide,
    /// Cleanly quit the running standalone app and remove its tray icon
    Quit,
    /// Run the native cross-platform egui GUI directly in the foreground
    Gui {
        #[arg(long, default_value = "default")]
        profile: String,
        #[arg(long, default_value = "f7")]
        toggle_key: String,
        #[arg(long, default_value = "f9")]
        capture_key: String,
        #[arg(long, default_value = DEFAULT_POE_WINDOW_REGEX)]
        window: String,
        #[arg(long)]
        no_window_check: bool,
        #[arg(long)]
        no_sound: bool,
        #[arg(long)]
        no_notify: bool,
        #[arg(long)]
        hidden: bool,
    },
    /// Open the optional Linux terminal TUI crafting HUD (legacy/headless fallback)
    #[cfg(target_os = "linux")]
    #[command(alias = "hud")]
    Tui {
        #[arg(long, default_value = "default")]
        profile: String,
        #[arg(long, default_value = "f7")]
        toggle_key: String,
        #[arg(long, default_value = "f9")]
        capture_key: String,
        #[arg(long, default_value = DEFAULT_POE_WINDOW_REGEX)]
        window: String,
        #[arg(long)]
        no_window_check: bool,
        #[arg(long)]
        no_sound: bool,
        #[arg(long)]
        no_notify: bool,
        #[arg(long, hide = true)]
        tray_sock: Option<PathBuf>,
    },
    /// Check platform backend, clipboard, and input permissions
    Doctor,
    /// Download and compile the full PoE modifier database from RePoE GGPK exports
    SyncMods {
        /// Optional output file path (defaults to ~/.config/poe-alt/mod_db.json)
        #[arg(long)]
        out: Option<PathBuf>,
        /// Optional local directory containing pre-downloaded RePoE JSON files
        #[arg(long)]
        from_dir: Option<PathBuf>,
    },
    /// Capture & save currency orb and Item coordinates via hotkey
    Calibrate {
        #[arg(long, default_value = "default")]
        profile: String,
        #[arg(long, default_value = "alt")]
        currency: String,
        #[arg(long, default_value = "f9")]
        capture_key: String,
    },
    /// Dry-run regex or socket spec against an item (no currency clicks)
    Test {
        #[command(flatten)]
        match_args: MatchArgs,
        #[arg(long)]
        from_clipboard: bool,
        #[arg(long, default_value = "f9")]
        capture_key: String,
    },
    /// Arm and run single-currency / Alch+Scour crafting
    Run {
        #[command(flatten)]
        match_args: MatchArgs,
        #[arg(long, default_value = "default")]
        profile: String,
        #[arg(long)]
        calibrate: bool,
        #[arg(long, default_value_t = 500)]
        max_rolls: usize,
        #[arg(long, default_value_t = 120)]
        delay: u64,
        #[arg(long, default_value_t = 35)]
        jitter: u64,
        #[arg(long, default_value_t = 18)]
        hover_settle: u64,
        #[arg(long, default_value_t = 350)]
        copy_timeout: u64,
        #[arg(long, default_value_t = 4)]
        stale_retries: usize,
        #[arg(long, default_value_t = 3)]
        max_stale: usize,
        #[arg(long, default_value = "f7")]
        toggle_key: String,
        #[arg(long, default_value = "f9")]
        capture_key: String,
        #[arg(long, default_value = DEFAULT_POE_WINDOW_REGEX)]
        window: String,
        #[arg(long)]
        no_window_check: bool,
        #[arg(long, default_value_t = 80)]
        cursor_radius: i32,
        #[arg(long)]
        no_nudge: bool,
        #[arg(long)]
        no_sound: bool,
        #[arg(long)]
        no_notify: bool,
    },
    /// Run or dry-run a multi-step JSON crafting recipe from recipes.json
    Craft {
        /// Recipe ID (from recipes.json) or path to a JSON file
        recipe: Option<String>,
        #[arg(long)]
        list: bool,
        #[arg(long, default_value = "")]
        target: String,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        from_clipboard: bool,
        #[arg(long, default_value = "default")]
        profile: String,
        #[arg(long)]
        calibrate: bool,
        #[arg(long, default_value_t = 500)]
        max_steps: usize,
        #[arg(long, default_value_t = 120)]
        delay: u64,
        #[arg(long, default_value = "f7")]
        toggle_key: String,
        #[arg(long, default_value = "f9")]
        capture_key: String,
        #[arg(long, default_value = DEFAULT_POE_WINDOW_REGEX)]
        window: String,
        #[arg(long)]
        no_window_check: bool,
        #[arg(long)]
        no_sound: bool,
        #[arg(long)]
        no_notify: bool,
    },
}

#[derive(Args, Debug, Clone)]
struct MatchArgs {
    /// Target regex (Alt/Chaos/Alch+Scour) or socket spec (Chrom/Fuse/Jewel)
    regex: String,
    #[arg(long, default_value = "alt")]
    currency: String,
    #[arg(long, default_value = "mods")]
    mode: String,
    #[arg(long = "and")]
    and_patterns: Vec<String>,
    #[arg(long = "exclude", alias = "not")]
    exclude_patterns: Vec<String>,
    #[arg(long)]
    case_sensitive: bool,
    #[arg(long)]
    include_fractured: bool,
    #[arg(long)]
    include_crafted: bool,
}

fn build_rule(args: &MatchArgs) -> Result<MatchRule, String> {
    let currency = CurrencyKind::parse(&args.currency)
        .ok_or_else(|| format!("Invalid currency {:?}", args.currency))?;
    let mode =
        MatchMode::parse(&args.mode).ok_or_else(|| format!("Invalid mode {:?}", args.mode))?;
    MatchRule::new(
        args.regex.clone(),
        mode,
        args.and_patterns.clone(),
        args.exclude_patterns.clone(),
        args.case_sensitive,
        args.include_fractured,
        args.include_crafted,
        currency,
    )
}

fn cmd_sync_mods(out: Option<PathBuf>, from_dir: Option<PathBuf>) -> i32 {
    let dest = out.unwrap_or_else(default_mod_db_file);
    if let Some(dir) = from_dir {
        println!(
            "{}",
            c(
                BOLD,
                &format!("Compiling RePoE mod database from {}...", dir.display())
            )
        );
        match compile_repoe_files(
            &dir.join("base_items.min.json"),
            &dir.join("mods.min.json"),
            &dir.join("stat_translations.min.json"),
        ) {
            Ok(db) => {
                if let Some(parent) = dest.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                match serde_json::to_string(&db)
                    .map_err(|e| e.to_string())
                    .and_then(|s| fs::write(&dest, s).map_err(|e| e.to_string()))
                {
                    Ok(()) => {
                        let tiers: usize = db.mods.iter().map(|m| m.tiers.len()).sum();
                        println!(
                            "{}",
                            c(
                                GREEN,
                                &format!(
                                    "Saved {} ({} item profiles, {} base names, {} mod groups, {} tiers)",
                                    dest.display(),
                                    db.item_profiles.len(),
                                    db.base_name_to_profile.len(),
                                    db.mods.len(),
                                    tiers
                                )
                            )
                        );
                        return 0;
                    }
                    Err(e) => {
                        eprintln!("{}", c(RED, &format!("Failed to write mod DB: {e}")));
                        return 1;
                    }
                }
            }
            Err(e) => {
                eprintln!("{}", c(RED, &e));
                return 1;
            }
        }
    }

    println!(
        "{}",
        c(
            BOLD,
            "Downloading & compiling PoE modifier database from RePoE..."
        )
    );
    match sync_mod_db_from_repoe(&dest) {
        Ok(sum) => {
            println!(
                "{}",
                c(
                    GREEN,
                    &format!(
                        "Synced {} ({} item profiles, {} base names, {} mod groups, {} tiers)",
                        sum.path.display(),
                        sum.profiles,
                        sum.base_names,
                        sum.mods,
                        sum.tiers
                    )
                )
            );
            0
        }
        Err(e) => {
            eprintln!("{}", c(RED, &e));
            1
        }
    }
}

fn cmd_doctor() -> i32 {
    println!(
        "{}\n",
        c(
            BOLD,
            "poe-craft environment check (cross-platform native Rust)"
        )
    );
    let mut ok_all = true;

    let mut check = |name: &str, passed: bool, detail: &str| {
        let tag = if passed {
            c(GREEN, "[OK]  ")
        } else {
            c(RED, "[FAIL]")
        };
        println!("  {tag} {name}: {detail}");
        if !passed {
            ok_all = false;
        }
    };

    println!(
        "  {} detected: {}",
        c(CYAN, "[INFO]"),
        Platform::detected_display_label()
    );

    match Platform::detect() {
        Ok(platform) => {
            let pos_s = platform
                .get_cursor_pos()
                .map(|p| format!("cursor at {}, {}", p.x, p.y))
                .unwrap_or_else(|_| "cursor query unavailable".into());
            check(
                "platform",
                true,
                &format!("{} ({pos_s})", platform.backend_name()),
            );
            check("input", true, platform.input_description());
        }
        Err(e) => check("platform", false, &e),
    }

    match Clipboard::detect() {
        Ok(clip) => check("clipboard", true, clip.backend().as_str()),
        Err(e) => check("clipboard", false, &e),
    }

    #[cfg(target_os = "linux")]
    {
        let (exists, writable) = poe_craft::uinput::check_uinput_access();
        println!(
            "  {} /dev/uinput: {} (only required on Wayland)",
            c(CYAN, "[INFO]"),
            if exists && writable {
                "writable"
            } else if exists {
                "present, not writable"
            } else {
                "not present"
            }
        );
    }

    if !ok_all {
        return 1;
    }
    println!("\n{}", c(GREEN, "All checks passed!"));
    0
}

fn capture_point(platform: &Platform, prompt: &str, key_name: &str) -> Option<Point> {
    let captured = Arc::new(AtomicBool::new(false));
    let aborted = Arc::new(AtomicBool::new(false));
    register_term_signals(&aborted);

    let cap_c = Arc::clone(&captured);
    let ab_c = Arc::clone(&aborted);

    println!(
        "  -> {prompt} then press {} (or {} to cancel)...",
        c(BOLD, &key_name.to_ascii_uppercase()),
        c(DIM, "Esc")
    );

    let _hk = match platform.bind_hotkeys(
        key_name,
        Arc::new(move || cap_c.store(true, Ordering::SeqCst)),
        Some("esc"),
        Some(Arc::new(move || ab_c.store(true, Ordering::SeqCst))),
    ) {
        Ok(h) => h,
        Err(e) => {
            eprintln!("{}", c(RED, &e));
            return None;
        }
    };

    while !captured.load(Ordering::Relaxed) && !aborted.load(Ordering::Relaxed) {
        thread::sleep(Duration::from_millis(30));
    }

    if aborted.load(Ordering::Relaxed) || !captured.load(Ordering::Relaxed) {
        return None;
    }
    platform.get_cursor_pos().ok()
}

fn run_calibrate_currency(
    profile_name: &str,
    capture_key: &str,
    currency: CurrencyKind,
) -> Option<CoordProfile> {
    let platform = match Platform::detect() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{}", c(RED, &e));
            return None;
        }
    };
    let slots = required_orb_slots(currency);
    println!(
        "{}",
        c(
            BOLD,
            &format!("Calibrating profile '{profile_name}' for {currency}")
        )
    );
    let mut captured: HashMap<String, Point> = HashMap::new();
    for slot in slots {
        let name = orb_display_name(slot);
        let pt = capture_point(&platform, &format!("Hover your {name} stack"), capture_key)?;
        println!(
            "     Saved {name} position: {}",
            c(GREEN, &format!("({}, {})", pt.x, pt.y))
        );
        captured.insert(slot.to_string(), pt);
    }
    let item_pos = capture_point(&platform, "Hover your target item", capture_key)?;
    println!(
        "     Saved Item position: {}",
        c(GREEN, &format!("({}, {})", item_pos.x, item_pos.y))
    );

    let path = default_coords_file();
    let prof = match load_profile(profile_name, &path) {
        Some(existing) => existing.with_slots(&captured, Some(item_pos)),
        None => {
            let mut map = BTreeMap::new();
            for (k, v) in captured {
                map.insert(k, v);
            }
            CoordProfile::new(item_pos, map)
        }
    };
    if let Err(e) = save_profile(&prof, profile_name, &path) {
        eprintln!("{}", c(RED, &format!("Failed to save profile: {e}")));
        return None;
    }
    println!(
        "{}",
        c(
            GREEN,
            &format!("Saved profile '{profile_name}' to {}", path.display())
        )
    );
    Some(prof)
}

fn cmd_test(match_args: &MatchArgs, from_clipboard: bool, capture_key: &str) -> i32 {
    let rule = match build_rule(match_args) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("{}", c(RED, &format!("Invalid target: {e}")));
            return 2;
        }
    };
    let clip = match Clipboard::detect() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{}", c(RED, &e));
            return 1;
        }
    };

    let raw = if from_clipboard {
        clip.get_text()
    } else {
        let platform = match Platform::detect() {
            Ok(p) => p,
            Err(e) => {
                eprintln!("{}", c(RED, &e));
                return 1;
            }
        };
        let triggered = Arc::new(AtomicBool::new(false));
        let aborted = Arc::new(AtomicBool::new(false));
        let t_c = Arc::clone(&triggered);
        let a_c = Arc::clone(&aborted);
        println!(
            "Hover item in PoE and press {} to test (Esc to cancel)...",
            c(BOLD, &capture_key.to_ascii_uppercase())
        );
        let _hk = match platform.bind_hotkeys(
            capture_key,
            Arc::new(move || t_c.store(true, Ordering::SeqCst)),
            Some("esc"),
            Some(Arc::new(move || a_c.store(true, Ordering::SeqCst))),
        ) {
            Ok(h) => h,
            Err(e) => {
                eprintln!("{}", c(RED, &e));
                return 1;
            }
        };
        while !triggered.load(Ordering::Relaxed) && !aborted.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(30));
        }
        if aborted.load(Ordering::Relaxed) {
            println!("{}", c(YELLOW, "Cancelled."));
            return 1;
        }
        let adv = rule.needs_advanced_copy();
        clip.copy_with_sentinel(&|| platform.press_ctrl_c(adv), 350, 15, 8)
            .unwrap_or_default()
    };

    let Some(item) = parse_item(&raw) else {
        eprintln!(
            "{}",
            c(RED, "Clipboard text is not a valid Path of Exile item.")
        );
        return 1;
    };
    let res = evaluate(&item, &rule);
    println!("Item:   {}", c(BOLD, &item.name()));
    println!("Status: {}", item.affix_summary());
    if !item.sockets_raw.is_empty() {
        println!("Socket: {}", item.sockets_summary());
    }
    if res.matched {
        println!("Result: {}", c(GREEN, "MATCH"));
        for ln in &res.matched_lines {
            println!("  + {ln}");
        }
        0
    } else {
        println!("Result: {}", c(RED, "NO MATCH"));
        1
    }
}

#[allow(clippy::too_many_arguments)]
fn cmd_run(
    match_args: &MatchArgs,
    profile_name: &str,
    calibrate: bool,
    max_rolls: usize,
    delay: u64,
    jitter: u64,
    hover_settle: u64,
    copy_timeout: u64,
    stale_retries: usize,
    max_stale: usize,
    toggle_key: &str,
    capture_key: &str,
    window: &str,
    no_window_check: bool,
    cursor_radius: i32,
    no_nudge: bool,
    no_sound: bool,
    no_notify: bool,
) -> i32 {
    let rule = match build_rule(match_args) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("{}", c(RED, &format!("Invalid target: {e}")));
            return 2;
        }
    };
    let currency = rule.currency;
    let coords_path = default_coords_file();
    let mut prof = load_profile(profile_name, &coords_path);
    if calibrate || prof.as_ref().is_none_or(|p| !p.has_currency(currency)) {
        prof = run_calibrate_currency(profile_name, capture_key, currency);
    }
    let Some(profile) = prof else {
        return 1;
    };

    let (primary_pos, secondary_pos) = if currency == CurrencyKind::AlchScour {
        (profile.get_slot("alch").unwrap(), profile.get_slot("scour"))
    } else {
        (profile.get_slot(currency.as_str()).unwrap(), None)
    };

    let clip = match Clipboard::detect() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{}", c(RED, &e));
            return 1;
        }
    };
    let platform = match Platform::detect() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{}", c(RED, &e));
            return 1;
        }
    };
    let notifier = Notifier::new(!no_sound, !no_notify);

    let mut cfg = EngineConfig::new(primary_pos, profile.item_pos, rule);
    cfg.currency = currency;
    cfg.secondary_pos = secondary_pos;
    cfg.max_rolls = max_rolls;
    cfg.post_click_delay_ms = delay;
    cfg.jitter_ms = jitter;
    cfg.hover_settle_ms = hover_settle;
    cfg.copy_timeout_ms = copy_timeout;
    cfg.stale_retries = stale_retries;
    cfg.max_stale_cycles = max_stale;
    cfg.check_window = !no_window_check;
    cfg.window_regex = window.to_string();
    cfg.cursor_abort_radius = cursor_radius;
    cfg.micro_nudge = !no_nudge;

    println!(
        "\n{}",
        c(
            BOLD,
            &format!(
                "poe-craft armed ({}): {}",
                currency.as_str(),
                match_args.regex
            )
        )
    );
    println!("  Coords: {}", profile.format_for_currency(currency));
    println!(
        "Focus Path of Exile and press {} to start/pause (Esc to quit).\n",
        c(GREEN, &toggle_key.to_ascii_uppercase())
    );

    let exit_ev = Arc::new(AtomicBool::new(false));
    let start_ev = Arc::new(AtomicBool::new(false));
    let run_stop = Arc::new(AtomicBool::new(false));
    let running = Arc::new(AtomicBool::new(false));
    register_term_signals(&exit_ev);

    let r_c = Arc::clone(&running);
    let rs_c = Arc::clone(&run_stop);
    let st_c = Arc::clone(&start_ev);
    let rs_a = Arc::clone(&run_stop);
    let ex_a = Arc::clone(&exit_ev);

    let _hk = match platform.bind_hotkeys(
        toggle_key,
        Arc::new(move || {
            if r_c.load(Ordering::Relaxed) {
                rs_c.store(true, Ordering::SeqCst);
            } else {
                st_c.store(true, Ordering::SeqCst);
            }
        }),
        Some("esc"),
        Some(Arc::new(move || {
            rs_a.store(true, Ordering::SeqCst);
            ex_a.store(true, Ordering::SeqCst);
        })),
    ) {
        Ok(h) => h,
        Err(e) => {
            eprintln!("{}", c(RED, &e));
            return 1;
        }
    };

    let engine = AltSpamEngine::new(cfg, &platform, &platform, &clip, &notifier);
    while !exit_ev.load(Ordering::Relaxed) {
        if !start_ev.swap(false, Ordering::SeqCst) {
            thread::sleep(Duration::from_millis(40));
            continue;
        }
        run_stop.store(false, Ordering::SeqCst);
        running.store(true, Ordering::SeqCst);
        let res = engine.run(&run_stop);
        running.store(false, Ordering::SeqCst);

        match res.status {
            RunStatus::Hit | RunStatus::PreHit => {
                println!(
                    "{}",
                    c(
                        GREEN,
                        &format!(
                            "HIT! {} ({} rolls, {:.1}s)",
                            res.message, res.rolls, res.elapsed_s
                        )
                    )
                );
                return 0;
            }
            RunStatus::Aborted => {
                if exit_ev.load(Ordering::Relaxed) {
                    return 0;
                }
                println!(
                    "{}",
                    c(
                        YELLOW,
                        &format!("Paused: {} ({} rolls)", res.message, res.rolls)
                    )
                );
            }
            _ => {
                eprintln!(
                    "{}",
                    c(
                        RED,
                        &format!("Stopped: {} ({} rolls)", res.message, res.rolls)
                    )
                );
                return 1;
            }
        }
    }
    0
}

#[allow(clippy::too_many_arguments)]
fn cmd_craft(
    recipe_arg: Option<&str>,
    list: bool,
    target_override: &str,
    dry_run: bool,
    from_clipboard: bool,
    profile_name: &str,
    calibrate: bool,
    max_steps: usize,
    delay: u64,
    toggle_key: &str,
    capture_key: &str,
    window: &str,
    no_window_check: bool,
    no_sound: bool,
    no_notify: bool,
) -> i32 {
    let recipes_path = default_recipes_file();
    let (recipes, errs) = load_recipes(&recipes_path, true, true);
    for err in errs {
        eprintln!("{}", c(YELLOW, &format!("Warning: {err}")));
    }

    if list || recipe_arg.is_none() {
        println!(
            "{}",
            c(BOLD, &format!("Recipes ({}):", recipes_path.display()))
        );
        for r in &recipes {
            let orbs = r.orbs.join(", ");
            println!(
                "  {:<28} {}  {}",
                c(CYAN, &r.id),
                r.name,
                c(DIM, &format!("[{orbs}]"))
            );
            if !r.description.is_empty() {
                println!("    {}", c(DIM, &r.description));
            }
        }
        return if list { 0 } else { 2 };
    }

    let r_arg = recipe_arg.unwrap();
    let candidate = Path::new(r_arg);
    let rec: Recipe = if candidate.is_file() {
        let text = match fs::read_to_string(candidate) {
            Ok(t) => t,
            Err(e) => {
                eprintln!("{}", c(RED, &format!("Failed to read recipe file: {e}")));
                return 2;
            }
        };
        let val: Value = match serde_json::from_str(&text) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("{}", c(RED, &format!("Invalid JSON in recipe file: {e}")));
                return 2;
            }
        };
        let target_val = val
            .get("recipes")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .unwrap_or(&val);
        match parse_recipe_value(target_val) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("{}", c(RED, &format!("Failed to parse recipe: {e}")));
                return 2;
            }
        }
    } else {
        match recipes
            .iter()
            .find(|r| r.id == r_arg || r.name.eq_ignore_ascii_case(r_arg))
            .cloned()
        {
            Some(r) => r,
            None => {
                eprintln!(
                    "{}",
                    c(
                        RED,
                        &format!("Recipe {r_arg:?} not found. Run `poe-craft craft --list`.")
                    )
                );
                return 2;
            }
        }
    };

    let target = if target_override.is_empty() {
        rec.default_target.clone()
    } else {
        target_override.to_string()
    };
    if let Some(err) = validate_recipe_target(&rec, &target) {
        eprintln!("{}", c(RED, &err));
        return 2;
    }

    let clip = match Clipboard::detect() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{}", c(RED, &e));
            return 1;
        }
    };

    if dry_run {
        let raw = if from_clipboard {
            clip.get_text()
        } else {
            let platform = match Platform::detect() {
                Ok(p) => p,
                Err(e) => {
                    eprintln!("{}", c(RED, &e));
                    return 1;
                }
            };
            let triggered = Arc::new(AtomicBool::new(false));
            let aborted = Arc::new(AtomicBool::new(false));
            let t_c = Arc::clone(&triggered);
            let a_c = Arc::clone(&aborted);
            println!(
                "Hover item in PoE and press {} to dry-run '{}'...",
                c(BOLD, &capture_key.to_ascii_uppercase()),
                rec.name
            );
            let _hk = match platform.bind_hotkeys(
                capture_key,
                Arc::new(move || t_c.store(true, Ordering::SeqCst)),
                Some("esc"),
                Some(Arc::new(move || a_c.store(true, Ordering::SeqCst))),
            ) {
                Ok(h) => h,
                Err(e) => {
                    eprintln!("{}", c(RED, &e));
                    return 1;
                }
            };
            while !triggered.load(Ordering::Relaxed) && !aborted.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_millis(30));
            }
            if aborted.load(Ordering::Relaxed) {
                println!("{}", c(YELLOW, "Cancelled."));
                return 1;
            }
            let adv = rec.needs_advanced_copy();
            clip.copy_with_sentinel(&|| platform.press_ctrl_c(adv), 350, 15, 8)
                .unwrap_or_default()
        };

        let Some(item) = parse_item(&raw) else {
            eprintln!(
                "{}",
                c(RED, "Clipboard text is not a valid Path of Exile item.")
            );
            return 1;
        };
        let dec = decide_next_action(&item, &rec, &target);
        println!(
            "Item:     {}  ({})",
            c(BOLD, &item.name()),
            item.affix_summary()
        );
        if !item.sockets_raw.is_empty() {
            println!("Sockets:  {}", item.sockets_summary());
        }
        println!("Rule:     {}", dec.rule_name);
        let col = if dec.kind == DecisionKind::StopHit {
            GREEN
        } else {
            CYAN
        };
        println!("Decision: {}", c(col, &dec.message));
        return 0;
    }

    let coords_path = default_coords_file();
    let mut profile_opt = load_profile(profile_name, &coords_path);
    let missing = match profile_opt {
        None => rec.orbs.clone(),
        Some(ref p) => p.missing_slots(rec.orbs.iter().map(String::as_str)),
    };
    if calibrate || profile_opt.is_none() || !missing.is_empty() {
        let to_capture = if calibrate || profile_opt.is_none() {
            rec.orbs.clone()
        } else {
            missing
        };
        let need_item = calibrate || profile_opt.is_none();
        let platform = match Platform::detect() {
            Ok(p) => p,
            Err(e) => {
                eprintln!("{}", c(RED, &e));
                return 1;
            }
        };
        let mut captured: HashMap<String, Point> = HashMap::new();
        for slot in &to_capture {
            let name = orb_display_name(slot);
            let Some(pt) =
                capture_point(&platform, &format!("Hover your {name} stack"), capture_key)
            else {
                println!("{}", c(YELLOW, "Calibration cancelled."));
                return 1;
            };
            println!("  Saved {name}: ({}, {})", pt.x, pt.y);
            captured.insert(slot.clone(), pt);
        }
        let item_pos = if need_item {
            let Some(pt) = capture_point(&platform, "Hover your target item", capture_key) else {
                println!("{}", c(YELLOW, "Calibration cancelled."));
                return 1;
            };
            println!("  Saved Item: ({}, {})", pt.x, pt.y);
            Some(pt)
        } else {
            None
        };
        let prof = match profile_opt {
            Some(existing) => existing.with_slots(&captured, item_pos),
            None => {
                let mut map = BTreeMap::new();
                for (k, v) in captured {
                    map.insert(k, v);
                }
                CoordProfile::new(item_pos.unwrap(), map)
            }
        };
        if let Err(e) = save_profile(&prof, profile_name, &coords_path) {
            eprintln!("{}", c(RED, &format!("Failed to save profile: {e}")));
            return 1;
        }
        profile_opt = Some(prof);
    }

    let profile = profile_opt.unwrap();
    let platform = match Platform::detect() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{}", c(RED, &e));
            return 1;
        }
    };
    let notifier = Notifier::new(!no_sound, !no_notify);

    let mut r_cfg = RecipeEngineConfig::new(
        rec.clone(),
        profile.currencies.clone(),
        profile.item_pos,
        target.clone(),
    );
    r_cfg.max_steps = max_steps;
    r_cfg.post_click_delay_ms = delay;
    r_cfg.check_window = !no_window_check;
    r_cfg.window_regex = window.to_string();

    println!(
        "\n{}",
        c(BOLD, &format!("poe-craft craft armed: {}", rec.name))
    );
    if !target.is_empty() {
        println!("  Target: {target}");
    }
    println!("  Orbs:   {}", profile.format_for_orbs(&rec.orbs));
    println!(
        "Focus Path of Exile and press {} to start/pause (Esc to quit).\n",
        c(GREEN, &toggle_key.to_ascii_uppercase())
    );

    let exit_ev = Arc::new(AtomicBool::new(false));
    let start_ev = Arc::new(AtomicBool::new(false));
    let run_stop = Arc::new(AtomicBool::new(false));
    let running = Arc::new(AtomicBool::new(false));
    register_term_signals(&exit_ev);

    let r_c = Arc::clone(&running);
    let rs_c = Arc::clone(&run_stop);
    let st_c = Arc::clone(&start_ev);
    let rs_a = Arc::clone(&run_stop);
    let ex_a = Arc::clone(&exit_ev);

    let _hk = match platform.bind_hotkeys(
        toggle_key,
        Arc::new(move || {
            if r_c.load(Ordering::Relaxed) {
                rs_c.store(true, Ordering::SeqCst);
            } else {
                st_c.store(true, Ordering::SeqCst);
            }
        }),
        Some("esc"),
        Some(Arc::new(move || {
            rs_a.store(true, Ordering::SeqCst);
            ex_a.store(true, Ordering::SeqCst);
        })),
    ) {
        Ok(h) => h,
        Err(e) => {
            eprintln!("{}", c(RED, &e));
            return 1;
        }
    };

    let engine = RecipeEngine::new(r_cfg, &platform, &platform, &clip, &notifier);
    while !exit_ev.load(Ordering::Relaxed) {
        if !start_ev.swap(false, Ordering::SeqCst) {
            thread::sleep(Duration::from_millis(40));
            continue;
        }
        run_stop.store(false, Ordering::SeqCst);
        running.store(true, Ordering::SeqCst);
        let res = engine.run(&run_stop);
        running.store(false, Ordering::SeqCst);

        match res.status {
            RunStatus::Hit | RunStatus::PreHit => {
                println!(
                    "{}",
                    c(
                        GREEN,
                        &format!(
                            "HIT! {} ({}, {:.1}s)",
                            res.message,
                            res.format_spent(),
                            res.elapsed_s
                        )
                    )
                );
                return 0;
            }
            RunStatus::Aborted => {
                if exit_ev.load(Ordering::Relaxed) {
                    return 0;
                }
                println!(
                    "{}",
                    c(
                        YELLOW,
                        &format!("Paused: {} ({})", res.message, res.format_spent())
                    )
                );
            }
            _ => {
                eprintln!(
                    "{}",
                    c(
                        RED,
                        &format!("Stopped: {} ({})", res.message, res.format_spent())
                    )
                );
                return 1;
            }
        }
    }
    0
}

fn main() {
    let cli = Cli::parse();
    let code = match cli.command {
        None => launch_or_control("default", false),
        Some(Commands::Show { profile }) => launch_or_control(&profile, false),
        Some(Commands::Toggle { profile }) => launch_or_control(&profile, true),
        Some(Commands::Hide) => {
            let sock = default_control_socket();
            let _ = send_ipc(&sock, &IpcRequest::Hide);
            0
        }
        Some(Commands::Quit) => {
            let sock = default_control_socket();
            let _ = send_ipc(&sock, &IpcRequest::Quit);
            0
        }
        Some(Commands::Gui {
            profile,
            toggle_key,
            capture_key,
            window,
            no_window_check,
            no_sound,
            no_notify,
            hidden,
        }) => run_native_gui(GuiOptions {
            profile_name: profile,
            toggle_key,
            capture_key,
            window_regex: window,
            check_window: !no_window_check,
            sound: !no_sound,
            desktop_notify: !no_notify,
            start_hidden: hidden,
        }),
        #[cfg(target_os = "linux")]
        Some(Commands::Tui {
            profile,
            toggle_key,
            capture_key,
            window,
            no_window_check,
            no_sound,
            no_notify,
            tray_sock,
        }) => run_interactive_hud(HudOptions {
            profile_name: profile,
            toggle_key,
            capture_key,
            window_regex: window,
            check_window: !no_window_check,
            sound: !no_sound,
            desktop_notify: !no_notify,
            tray_sock,
        }),
        Some(Commands::Doctor) => cmd_doctor(),
        Some(Commands::SyncMods { out, from_dir }) => cmd_sync_mods(out, from_dir),
        Some(Commands::Calibrate {
            profile,
            currency,
            capture_key,
        }) => match CurrencyKind::parse(&currency) {
            Some(curr) => {
                if run_calibrate_currency(&profile, &capture_key, curr).is_some() {
                    0
                } else {
                    1
                }
            }
            None => {
                eprintln!("{}", c(RED, &format!("Invalid currency {currency:?}")));
                2
            }
        },
        Some(Commands::Test {
            match_args,
            from_clipboard,
            capture_key,
        }) => cmd_test(&match_args, from_clipboard, &capture_key),
        Some(Commands::Run {
            match_args,
            profile,
            calibrate,
            max_rolls,
            delay,
            jitter,
            hover_settle,
            copy_timeout,
            stale_retries,
            max_stale,
            toggle_key,
            capture_key,
            window,
            no_window_check,
            cursor_radius,
            no_nudge,
            no_sound,
            no_notify,
        }) => cmd_run(
            &match_args,
            &profile,
            calibrate,
            max_rolls,
            delay,
            jitter,
            hover_settle,
            copy_timeout,
            stale_retries,
            max_stale,
            &toggle_key,
            &capture_key,
            &window,
            no_window_check,
            cursor_radius,
            no_nudge,
            no_sound,
            no_notify,
        ),
        Some(Commands::Craft {
            recipe,
            list,
            target,
            dry_run,
            from_clipboard,
            profile,
            calibrate,
            max_steps,
            delay,
            toggle_key,
            capture_key,
            window,
            no_window_check,
            no_sound,
            no_notify,
        }) => cmd_craft(
            recipe.as_deref(),
            list,
            &target,
            dry_run,
            from_clipboard,
            &profile,
            calibrate,
            max_steps,
            delay,
            &toggle_key,
            &capture_key,
            &window,
            no_window_check,
            no_sound,
            no_notify,
        ),
    };
    std::process::exit(code);
}
