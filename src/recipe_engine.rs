//! Execution engine for declarative JSON crafting recipes.

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::clipboard::ClipboardLike;
use crate::config::{
    OrbVerifyError, StashNavigator, StashTabEntry, orb_display_name, orb_short_name,
};
use crate::engine::{FastRng, RunStatus, check_poe_window, sleep_interruptible};
use crate::hypr::{DEFAULT_OVERLAY_WINDOW_REGEX, DEFAULT_POE_WINDOW_REGEX, HyprLike, Point};
use crate::mod_db::ModDb;
use crate::notify::NotifierLike;
use crate::parser::{ParsedItem, parse_item};
use crate::recipe::{
    DecisionKind, Recipe, RecipeDecision, can_fast_skip_non_advanced, decide_next_action_with_db,
    validate_item_preconditions, validate_recipe_target,
};
use crate::uinput::{ShiftHoldGuard, VirtualInputLike};

fn is_socket_orb(orb: &str) -> bool {
    matches!(orb, "chromatic" | "fusing" | "jeweller")
}

/// Orbs that can be applied repeatedly in a row while holding Shift.
fn is_shift_repeatable_orb(orb: &str) -> bool {
    matches!(
        orb,
        "alt"
            | "chaos"
            | "chromatic"
            | "fusing"
            | "jeweller"
            | "essence"
            | "divine"
            | "annul"
            | "enkindling"
            | "eldritch_chaos"
            | "eldritch_annul"
    )
}

#[derive(Debug, Clone)]
pub struct RecipeEngineConfig {
    pub recipe: Recipe,
    pub orb_positions: BTreeMap<String, Point>,
    pub item_pos: Point,
    pub target: String,
    pub max_steps: usize,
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
    pub stash_tabs: BTreeMap<String, StashTabEntry>,
    pub orb_tabs: BTreeMap<String, String>,
    pub tab_switch_delay_ms: u64,
    pub mod_db: Option<Arc<ModDb>>,
    pub verify_orb_before_pickup: bool,
}

impl RecipeEngineConfig {
    pub fn new(
        recipe: Recipe,
        orb_positions: BTreeMap<String, Point>,
        item_pos: Point,
        target: String,
    ) -> Self {
        Self {
            recipe,
            orb_positions,
            item_pos,
            target,
            max_steps: 500,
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
            stash_tabs: BTreeMap::new(),
            orb_tabs: BTreeMap::new(),
            tab_switch_delay_ms: 90,
            mod_db: None,
            verify_orb_before_pickup: false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct RecipeRunResult {
    pub status: RunStatus,
    pub steps: usize,
    pub spent: BTreeMap<String, usize>,
    pub elapsed_s: f64,
    pub message: String,
    pub last_item: Option<ParsedItem>,
    pub last_decision: Option<RecipeDecision>,
    pub missing_orb: Option<String>,
}

impl RecipeRunResult {
    pub fn format_spent(&self) -> String {
        format_spent_map(&self.spent)
    }
}

pub fn format_spent_map(spent: &BTreeMap<String, usize>) -> String {
    let parts: Vec<String> = spent
        .iter()
        .filter(|(_, v)| **v > 0)
        .map(|(k, v)| format!("{}:{v}", orb_short_name(k).to_ascii_lowercase()))
        .collect();
    if parts.is_empty() {
        "0 orbs".into()
    } else {
        parts.join(" ")
    }
}

type OnStepCallback<'a> =
    Box<dyn Fn(usize, f64, &BTreeMap<String, usize>, &ParsedItem, &RecipeDecision) + 'a>;

pub struct RecipeEngine<'a> {
    pub cfg: RecipeEngineConfig,
    hypr: &'a dyn HyprLike,
    vinput: &'a dyn VirtualInputLike,
    clipboard: &'a dyn ClipboardLike,
    notifier: &'a dyn NotifierLike,
    on_step: Option<OnStepCallback<'a>>,
}

impl<'a> RecipeEngine<'a> {
    pub fn new(
        cfg: RecipeEngineConfig,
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
            on_step: None,
        }
    }

    pub fn with_on_step<F>(mut self, cb: F) -> Self
    where
        F: Fn(usize, f64, &BTreeMap<String, usize>, &ParsedItem, &RecipeDecision) + 'a,
    {
        self.on_step = Some(Box::new(cb));
        self
    }

    fn cursor_moved_away(&self, expected: Point) -> bool {
        if self.cfg.cursor_abort_radius <= 0 {
            return false;
        }
        match self.hypr.get_cursor_pos() {
            Ok(cur) => {
                (cur.x - expected.x).abs() > self.cfg.cursor_abort_radius
                    || (cur.y - expected.y).abs() > self.cfg.cursor_abort_radius
            }
            Err(_) => false,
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

    fn copy_item(&self) -> Option<String> {
        let advanced = self.cfg.recipe.needs_advanced_copy();
        self.clipboard.copy_with_sentinel(
            &|| self.vinput.press_ctrl_c(advanced),
            self.cfg.copy_timeout_ms,
            15,
            8,
        )
    }

    pub fn run(&self, stop: &AtomicBool) -> RecipeRunResult {
        let start_t = Instant::now();
        let elapsed = || start_t.elapsed().as_secs_f64();
        let mut rng = FastRng::from_time();
        let mut steps = 0usize;
        let mut spent: BTreeMap<String, usize> = BTreeMap::new();
        let recipe = &self.cfg.recipe;

        let eff_target = if self.cfg.target.is_empty() {
            recipe.default_target.as_str()
        } else {
            self.cfg.target.as_str()
        };
        if let Some(err) = validate_recipe_target(recipe, eff_target) {
            self.notifier.notify_stop(&err, 0);
            return RecipeRunResult {
                status: RunStatus::Error,
                steps: 0,
                spent,
                elapsed_s: elapsed(),
                message: err,
                last_item: None,
                last_decision: None,
                missing_orb: None,
            };
        }

        let missing: Vec<&String> = recipe
            .orbs
            .iter()
            .filter(|o| !self.cfg.orb_positions.contains_key(*o))
            .collect();
        if !missing.is_empty() {
            let names = missing
                .iter()
                .map(|o| orb_display_name(o))
                .collect::<Vec<_>>()
                .join(", ");
            let msg = format!("Missing calibrated orb(s): {names}");
            self.notifier.notify_stop(&msg, 0);
            return RecipeRunResult {
                status: RunStatus::Error,
                steps: 0,
                spent,
                elapsed_s: elapsed(),
                message: msg,
                last_item: None,
                last_decision: None,
                missing_orb: None,
            };
        }

        if stop.load(Ordering::Relaxed) {
            return RecipeRunResult {
                status: RunStatus::Aborted,
                steps: 0,
                spent,
                elapsed_s: elapsed(),
                message: "Aborted before start".into(),
                last_item: None,
                last_decision: None,
                missing_orb: None,
            };
        }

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
            let msg = format!("Path of Exile window is not active{suffix}");
            self.notifier.notify_stop(&msg, 0);
            return RecipeRunResult {
                status: RunStatus::Error,
                steps: 0,
                spent,
                elapsed_s: elapsed(),
                message: msg,
                last_item: None,
                last_decision: None,
                missing_orb: None,
            };
        }

        match self.move_and_hover(self.cfg.item_pos, stop) {
            Ok(true) => {
                return RecipeRunResult {
                    status: RunStatus::Aborted,
                    steps: 0,
                    spent,
                    elapsed_s: elapsed(),
                    message: "Aborted during initial hover".into(),
                    last_item: None,
                    last_decision: None,
                    missing_orb: None,
                };
            }
            Err(e) => {
                self.notifier.notify_stop(&e, 0);
                return RecipeRunResult {
                    status: RunStatus::Error,
                    steps: 0,
                    spent,
                    elapsed_s: elapsed(),
                    message: e,
                    last_item: None,
                    last_decision: None,
                    missing_orb: None,
                };
            }
            Ok(false) => {}
        }

        let Some(raw) = self.copy_item() else {
            let msg = "Initial copy returned no item text. Verify item coordinates and PoE focus."
                .to_string();
            self.notifier.notify_stop(&msg, 0);
            return RecipeRunResult {
                status: RunStatus::Error,
                steps: 0,
                spent,
                elapsed_s: elapsed(),
                message: msg,
                last_item: None,
                last_decision: None,
                missing_orb: None,
            };
        };

        let Some(mut item) = parse_item(&raw) else {
            let msg = "Copied clipboard text is not a valid Path of Exile item.".to_string();
            self.notifier.notify_stop(&msg, 0);
            return RecipeRunResult {
                status: RunStatus::Error,
                steps: 0,
                spent,
                elapsed_s: elapsed(),
                message: msg,
                last_item: None,
                last_decision: None,
                missing_orb: None,
            };
        };

        let mut prev_raw = raw;
        let needs_adv = recipe.needs_advanced_copy();
        if needs_adv && !item.mods.is_empty() && !item.is_advanced {
            // Retry pure Ctrl+Alt+C once before refusing to start (anti-overroll safety!)
            for _ in 0..2 {
                if sleep_interruptible(Duration::from_millis(self.cfg.stale_retry_delay_ms), stop) {
                    return RecipeRunResult {
                        status: RunStatus::Aborted,
                        steps: 0,
                        spent,
                        elapsed_s: elapsed(),
                        message: "Stopped by user".into(),
                        last_item: Some(item),
                        last_decision: None,
                        missing_orb: None,
                    };
                }
                if let Some(retry_raw) = self.copy_item()
                    && let Some(retry_item) = parse_item(&retry_raw)
                    && retry_item.is_advanced
                {
                    prev_raw = retry_raw;
                    item = retry_item;
                    break;
                }
            }
            if !item.is_advanced {
                let msg = "Stopped: Ctrl+Alt+C returned non-advanced item text (enable 'Advanced Mod Descriptions' in PoE UI settings) — refusing to roll to prevent overroll".to_string();
                self.notifier.notify_stop(&msg, 0);
                return RecipeRunResult {
                    status: RunStatus::Error,
                    steps: 0,
                    spent,
                    elapsed_s: elapsed(),
                    message: msg,
                    last_item: Some(item),
                    last_decision: None,
                    missing_orb: None,
                };
            }
        }

        for (flag, label) in [
            (item.is_corrupted, "Item is Corrupted"),
            (item.is_mirrored, "Item is Mirrored"),
            (item.is_unidentified, "Item is Unidentified"),
            (item.is_unmodifiable, "Item is Unmodifiable"),
        ] {
            if flag {
                let msg = format!("Cannot craft: {label}");
                self.notifier.notify_stop(&msg, 0);
                return RecipeRunResult {
                    status: RunStatus::Error,
                    steps: 0,
                    spent,
                    elapsed_s: elapsed(),
                    message: msg,
                    last_item: Some(item),
                    last_decision: None,
                    missing_orb: None,
                };
            }
        }

        let socket_only = !recipe.orbs.is_empty() && recipe.orbs.iter().all(|o| is_socket_orb(o));
        if !socket_only
            && item
                .rarity
                .as_deref()
                .is_some_and(|r| r.eq_ignore_ascii_case("Unique"))
        {
            let msg = "Pre-check failed: Cannot roll mods on a Unique item".to_string();
            self.notifier.notify_stop(&msg, 0);
            return RecipeRunResult {
                status: RunStatus::Error,
                steps: 0,
                spent,
                elapsed_s: elapsed(),
                message: msg,
                last_item: Some(item),
                last_decision: None,
                missing_orb: None,
            };
        }

        let mut last_item = item;
        let mut decision = decide_next_action_with_db(
            &last_item,
            recipe,
            &self.cfg.target,
            self.cfg.mod_db.as_deref(),
        );
        if let Some(ref cb) = self.on_step {
            cb(0, elapsed(), &spent, &last_item, &decision);
        }

        if decision.kind == DecisionKind::StopHit {
            self.notifier
                .notify_hit(0, elapsed(), std::slice::from_ref(&decision.message));
            let msg = decision.message.clone();
            return RecipeRunResult {
                status: RunStatus::PreHit,
                steps: 0,
                spent,
                elapsed_s: elapsed(),
                message: msg,
                last_item: Some(last_item),
                last_decision: Some(decision),
                missing_orb: None,
            };
        }
        // If this recipe used plain Ctrl+C on an influenced item, do ONE Ctrl+Alt+C probe
        // before spending any orb so we never accidentally scour/reroll an Elevated (T0) mod!
        if !socket_only
            && !last_item.is_advanced
            && !last_item.influences.is_empty()
            && let Some(adv_raw) = self.clipboard.copy_with_sentinel(
                &|| self.vinput.press_ctrl_c(true),
                self.cfg.copy_timeout_ms,
                15,
                8,
            )
            && let Some(adv_item) = parse_item(&adv_raw)
        {
            if let Some(prot) = adv_item.expensive_mod_protection() {
                let msg = format!("Pre-check failed: {prot}");
                self.notifier.notify_stop(&msg, 0);
                return RecipeRunResult {
                    status: RunStatus::Error,
                    steps: 0,
                    spent,
                    elapsed_s: elapsed(),
                    message: msg,
                    last_item: Some(adv_item),
                    last_decision: Some(decision),
                    missing_orb: None,
                };
            }
            last_item = adv_item;
            prev_raw = adv_raw;
        }
        if let Err(reason) =
            validate_item_preconditions(&last_item, recipe, self.cfg.mod_db.as_deref())
        {
            let msg = format!("Pre-check failed: {reason}");
            self.notifier.notify_stop(&msg, 0);
            return RecipeRunResult {
                status: RunStatus::Error,
                steps: 0,
                spent,
                elapsed_s: elapsed(),
                message: msg,
                last_item: Some(last_item),
                last_decision: Some(decision),
                missing_orb: None,
            };
        }
        if decision.kind == DecisionKind::StopError {
            self.notifier.notify_stop(&decision.message, 0);
            let msg = decision.message.clone();
            return RecipeRunResult {
                status: RunStatus::Error,
                steps: 0,
                spent,
                elapsed_s: elapsed(),
                message: msg,
                last_item: Some(last_item),
                last_decision: Some(decision),
                missing_orb: None,
            };
        }

        let mut stale_cycles = 0usize;
        let mut shift_guard = ShiftHoldGuard::new(self.vinput);
        let mut shift_enabled = self.cfg.shift_click;
        let mut held_orb: Option<String> = None;
        let mut stash_nav = StashNavigator::new(
            self.cfg.tab_switch_delay_ms,
            self.cfg.hover_settle_ms,
            self.cfg.micro_nudge,
        );
        let mut verified_orbs: HashSet<String> = HashSet::new();

        while steps < self.cfg.max_steps {
            if stop.load(Ordering::Relaxed) {
                return RecipeRunResult {
                    status: RunStatus::Aborted,
                    steps,
                    spent,
                    elapsed_s: elapsed(),
                    message: "Stopped by user".into(),
                    last_item: Some(last_item),
                    last_decision: Some(decision),
                    missing_orb: None,
                };
            }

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
                let msg = format!("Stopped: Path of Exile lost focus{suffix}");
                self.notifier.notify_stop(&msg, steps);
                return RecipeRunResult {
                    status: RunStatus::Aborted,
                    steps,
                    spent,
                    elapsed_s: elapsed(),
                    message: msg,
                    last_item: Some(last_item),
                    last_decision: Some(decision),
                    missing_orb: None,
                };
            }

            if self.cursor_moved_away(self.cfg.item_pos) {
                return RecipeRunResult {
                    status: RunStatus::Aborted,
                    steps,
                    spent,
                    elapsed_s: elapsed(),
                    message: "Stopped: cursor moved manually".into(),
                    last_item: Some(last_item),
                    last_decision: Some(decision),
                    missing_orb: None,
                };
            }

            let orb = decision.orb.clone().expect("use decision must have orb");
            if !is_socket_orb(&orb)
                && let Some(prot) = last_item.expensive_mod_protection()
            {
                shift_guard.release();
                self.notifier.notify_stop(&prot, steps);
                return RecipeRunResult {
                    status: RunStatus::Error,
                    steps,
                    spent,
                    elapsed_s: elapsed(),
                    message: prot,
                    last_item: Some(last_item),
                    last_decision: Some(decision),
                    missing_orb: None,
                };
            }
            let Some(&orb_pos) = self.cfg.orb_positions.get(&orb) else {
                let msg = format!("Orb '{orb}' is not calibrated");
                self.notifier.notify_stop(&msg, steps);
                return RecipeRunResult {
                    status: RunStatus::Error,
                    steps,
                    spent,
                    elapsed_s: elapsed(),
                    message: msg,
                    last_item: Some(last_item),
                    last_decision: Some(decision),
                    missing_orb: None,
                };
            };

            if let Some(&cap) = recipe.limits.get(&orb)
                && spent.get(&orb).copied().unwrap_or(0) >= cap
            {
                let msg = format!("Reached limit for {} ({cap})", orb_display_name(&orb));
                self.notifier.notify_stop(&msg, steps);
                return RecipeRunResult {
                    status: RunStatus::MaxRolls,
                    steps,
                    spent,
                    elapsed_s: elapsed(),
                    message: msg,
                    last_item: Some(last_item),
                    last_decision: Some(decision),
                    missing_orb: None,
                };
            }

            // Pick up orb (skipped when Shift-holding the exact same orb on item!)
            let reuse_held = shift_guard.is_held() && held_orb.as_deref() == Some(orb.as_str());
            if !reuse_held {
                shift_guard.release();
                held_orb = None;

                match stash_nav.ensure_tab_for_orb(
                    &orb,
                    &self.cfg.stash_tabs,
                    &self.cfg.orb_tabs,
                    self.hypr,
                    self.vinput,
                    stop,
                ) {
                    Ok(true) => {
                        return RecipeRunResult {
                            status: RunStatus::Aborted,
                            steps,
                            spent,
                            elapsed_s: elapsed(),
                            message: "Stopped by user".into(),
                            last_item: Some(last_item),
                            last_decision: Some(decision),
                            missing_orb: None,
                        };
                    }
                    Err(e) => {
                        self.notifier.notify_stop(&e, steps);
                        return RecipeRunResult {
                            status: RunStatus::Error,
                            steps,
                            spent,
                            elapsed_s: elapsed(),
                            message: e,
                            last_item: Some(last_item),
                            last_decision: Some(decision),
                            missing_orb: None,
                        };
                    }
                    Ok(false) => {}
                }

                if self.cfg.verify_orb_before_pickup && !verified_orbs.contains(&orb) {
                    match stash_nav.verify_orb_with_kind(
                        &orb,
                        orb_pos,
                        &self.cfg.stash_tabs,
                        self.hypr,
                        self.vinput,
                        self.clipboard,
                        self.cfg.copy_timeout_ms,
                        stop,
                    ) {
                        Ok(true) => {
                            return RecipeRunResult {
                                status: RunStatus::Aborted,
                                steps,
                                spent,
                                elapsed_s: elapsed(),
                                message: "Stopped by user".into(),
                                last_item: Some(last_item),
                                last_decision: Some(decision),
                                missing_orb: None,
                            };
                        }
                        Err(OrbVerifyError::Insufficient {
                            orb: miss_orb,
                            message,
                        }) => {
                            self.notifier.notify_stop(&message, steps);
                            return RecipeRunResult {
                                status: RunStatus::InsufficientCurrency,
                                steps,
                                spent,
                                elapsed_s: elapsed(),
                                message,
                                last_item: Some(last_item),
                                last_decision: Some(decision),
                                missing_orb: Some(miss_orb),
                            };
                        }
                        Err(OrbVerifyError::Transport(e)) => {
                            self.notifier.notify_stop(&e, steps);
                            return RecipeRunResult {
                                status: RunStatus::Error,
                                steps,
                                spent,
                                elapsed_s: elapsed(),
                                message: e,
                                last_item: Some(last_item),
                                last_decision: Some(decision),
                                missing_orb: None,
                            };
                        }
                        Ok(false) => {
                            verified_orbs.insert(orb.clone());
                        }
                    }
                }

                match self.move_and_hover(orb_pos, stop) {
                    Ok(true) => {
                        return RecipeRunResult {
                            status: RunStatus::Aborted,
                            steps,
                            spent,
                            elapsed_s: elapsed(),
                            message: "Stopped by user".into(),
                            last_item: Some(last_item),
                            last_decision: Some(decision),
                            missing_orb: None,
                        };
                    }
                    Err(e) => {
                        self.notifier.notify_stop(&e, steps);
                        return RecipeRunResult {
                            status: RunStatus::Error,
                            steps,
                            spent,
                            elapsed_s: elapsed(),
                            message: e,
                            last_item: Some(last_item),
                            last_decision: Some(decision),
                            missing_orb: None,
                        };
                    }
                    Ok(false) => {}
                }
                self.vinput.right_click();
                if sleep_interruptible(Duration::from_millis(15), stop) {
                    return RecipeRunResult {
                        status: RunStatus::Aborted,
                        steps,
                        spent,
                        elapsed_s: elapsed(),
                        message: "Stopped by user".into(),
                        last_item: Some(last_item),
                        last_decision: Some(decision),
                        missing_orb: None,
                    };
                }

                if shift_enabled && is_shift_repeatable_orb(&orb) {
                    shift_guard.hold();
                    held_orb = Some(orb.clone());
                }

                match self.move_and_hover(self.cfg.item_pos, stop) {
                    Ok(true) => {
                        return RecipeRunResult {
                            status: RunStatus::Aborted,
                            steps,
                            spent,
                            elapsed_s: elapsed(),
                            message: "Stopped by user".into(),
                            last_item: Some(last_item),
                            last_decision: Some(decision),
                            missing_orb: None,
                        };
                    }
                    Err(e) => {
                        self.notifier.notify_stop(&e, steps);
                        return RecipeRunResult {
                            status: RunStatus::Error,
                            steps,
                            spent,
                            elapsed_s: elapsed(),
                            message: e,
                            last_item: Some(last_item),
                            last_decision: Some(decision),
                            missing_orb: None,
                        };
                    }
                    Ok(false) => {}
                }
            }
            self.vinput.left_click();
            steps += 1;
            *spent.entry(orb.clone()).or_insert(0) += 1;

            let jitter = rng.gen_range_inclusive(self.cfg.jitter_ms);
            let wait_ms = self.cfg.post_click_delay_ms + jitter;
            if sleep_interruptible(Duration::from_millis(wait_ms), stop) {
                return RecipeRunResult {
                    status: RunStatus::Aborted,
                    steps,
                    spent,
                    elapsed_s: elapsed(),
                    message: "Stopped by user".into(),
                    last_item: Some(last_item),
                    last_decision: Some(decision),
                    missing_orb: None,
                };
            }

            let is_sock = is_socket_orb(&orb);
            let eff_retries = if is_sock {
                self.cfg.stale_retries.min(1)
            } else {
                self.cfg.stale_retries
            };
            let eff_max_stale = if is_sock {
                self.cfg.max_stale_cycles.max(15)
            } else {
                self.cfg.max_stale_cycles
            };

            let mut new_raw: Option<String> = None;
            for attempt in 0..=eff_retries {
                if stop.load(Ordering::Relaxed) {
                    return RecipeRunResult {
                        status: RunStatus::Aborted,
                        steps,
                        spent,
                        elapsed_s: elapsed(),
                        message: "Stopped by user".into(),
                        last_item: Some(last_item),
                        last_decision: Some(decision),
                        missing_orb: None,
                    };
                }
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
                    let msg = format!("Stopped: Path of Exile lost focus{suffix}");
                    self.notifier.notify_stop(&msg, steps);
                    return RecipeRunResult {
                        status: RunStatus::Aborted,
                        steps,
                        spent,
                        elapsed_s: elapsed(),
                        message: msg,
                        last_item: Some(last_item),
                        last_decision: Some(decision),
                        missing_orb: None,
                    };
                }

                new_raw = self.copy_item();
                // Auto-fallback: if Ctrl+C failed while Shift is held, release Shift, disable shift-hold, and retry.
                if new_raw.is_none() && shift_guard.is_held() {
                    shift_guard.release();
                    held_orb = None;
                    shift_enabled = false;
                    new_raw = self.copy_item();
                }
                if let Some(ref nr) = new_raw
                    && nr != &prev_raw
                {
                    break;
                }
                if attempt < eff_retries
                    && sleep_interruptible(
                        Duration::from_millis(self.cfg.stale_retry_delay_ms),
                        stop,
                    )
                {
                    return RecipeRunResult {
                        status: RunStatus::Aborted,
                        steps,
                        spent,
                        elapsed_s: elapsed(),
                        message: "Stopped by user".into(),
                        last_item: Some(last_item),
                        last_decision: Some(decision),
                        missing_orb: None,
                    };
                }
            }

            let Some(nr) = new_raw else {
                let msg = "Stopped: clipboard copy failed after applying an orb/click (could not read item). \
                     Stopped to prevent over-roll. The last click may have applied the orb; verify the item manually before continuing."
                    .to_string();
                self.notifier.notify_stop(&msg, steps);
                return RecipeRunResult {
                    status: RunStatus::Error,
                    steps,
                    spent,
                    elapsed_s: elapsed(),
                    message: msg,
                    last_item: Some(last_item),
                    last_decision: Some(decision),
                    missing_orb: None,
                };
            };

            if nr == prev_raw {
                shift_guard.release();
                held_orb = None;
                verified_orbs.remove(&orb);
                stale_cycles += 1;
                if stale_cycles >= eff_max_stale {
                    let msg = format!(
                        "Stopped: item did not change for {stale_cycles} consecutive steps \
                         (out of {}, wrong coords, or lag)",
                        orb_display_name(&orb)
                    );
                    self.notifier.notify_stop(&msg, steps);
                    return RecipeRunResult {
                        status: RunStatus::Error,
                        steps,
                        spent,
                        elapsed_s: elapsed(),
                        message: msg,
                        last_item: Some(last_item),
                        last_decision: Some(decision),
                        missing_orb: None,
                    };
                }
                continue;
            }

            stale_cycles = 0;
            prev_raw = nr;

            let Some(mut item) = parse_item(&prev_raw) else {
                let msg = "Stopped: clipboard text is no longer a valid PoE item".to_string();
                self.notifier.notify_stop(&msg, steps);
                return RecipeRunResult {
                    status: RunStatus::Error,
                    steps,
                    spent,
                    elapsed_s: elapsed(),
                    message: msg,
                    last_item: Some(last_item),
                    last_decision: Some(decision),
                    missing_orb: None,
                };
            };

            if item.is_corrupted || item.is_mirrored || item.is_unmodifiable {
                last_item = item;
                let msg = "Stopped: item became unmodifiable".to_string();
                self.notifier.notify_stop(&msg, steps);
                return RecipeRunResult {
                    status: RunStatus::Error,
                    steps,
                    spent,
                    elapsed_s: elapsed(),
                    message: msg,
                    last_item: Some(last_item),
                    last_decision: Some(decision),
                    missing_orb: None,
                };
            }

            // Anti-overroll Two-Stage Gate when `needs_advanced_copy()` is true:
            // Holding Shift while pressing Ctrl+Alt+C (`Ctrl+Alt+Shift+C`) causes PoE to degrade to
            // plain `Ctrl+C` (`!item.is_advanced`), where `m.kind == ModKind::Other` and `Prefix`/`Suffix`
            // matchers would ALWAYS fail!
            // - For 100% provably junk rolls (zero matcher regexes match anywhere on the item), keep
            //   Shift held and immediately take the next fast Shift-click.
            // - On ANY potential hit (e.g. Tailwind!), 1-mod Magic needing Aug, or non-Shift copy:
            //   release Shift, re-copy with pure `Ctrl+Alt+C`, verify `is_advanced == true`, and only
            //   then evaluate! If pure `Ctrl+Alt+C` still lacks headers, STOP WITH ERROR instead of rolling over.
            let mut fast_skipped_decision: Option<RecipeDecision> = None;
            if needs_adv && !item.mods.is_empty() && !item.is_advanced {
                if let Some(ref held) = held_orb
                    && shift_guard.is_held()
                    && can_fast_skip_non_advanced(&item, recipe, &self.cfg.target, held)
                {
                    fast_skipped_decision = Some(RecipeDecision {
                        kind: DecisionKind::Use,
                        rule_name: "Shift-fast reroll".into(),
                        orb: Some(held.clone()),
                        message: format!("Shift-fast → use:{held}"),
                        matched_names: Vec::new(),
                    });
                } else {
                    shift_guard.release();
                    held_orb = None;
                    let mut recovered = false;
                    for attempt in 0..=2 {
                        if stop.load(Ordering::Relaxed) {
                            last_item = item;
                            return RecipeRunResult {
                                status: RunStatus::Aborted,
                                steps,
                                spent,
                                elapsed_s: elapsed(),
                                message: "Stopped by user".into(),
                                last_item: Some(last_item),
                                last_decision: Some(decision),
                                missing_orb: None,
                            };
                        }
                        if let Some(adv_raw) = self.copy_item()
                            && let Some(adv_item) = parse_item(&adv_raw)
                            && adv_item.is_advanced
                        {
                            prev_raw = adv_raw;
                            item = adv_item;
                            recovered = true;
                            break;
                        }
                        if attempt < 2
                            && sleep_interruptible(
                                Duration::from_millis(self.cfg.stale_retry_delay_ms),
                                stop,
                            )
                        {
                            last_item = item;
                            return RecipeRunResult {
                                status: RunStatus::Aborted,
                                steps,
                                spent,
                                elapsed_s: elapsed(),
                                message: "Stopped by user".into(),
                                last_item: Some(last_item),
                                last_decision: Some(decision),
                                missing_orb: None,
                            };
                        }
                    }
                    if !recovered {
                        last_item = item;
                        let msg = "Stopped: Ctrl+Alt+C returned non-advanced item text (preventing potential overroll!)".to_string();
                        self.notifier.notify_stop(&msg, steps);
                        return RecipeRunResult {
                            status: RunStatus::Error,
                            steps,
                            spent,
                            elapsed_s: elapsed(),
                            message: msg,
                            last_item: Some(last_item),
                            last_decision: Some(decision),
                            missing_orb: None,
                        };
                    }
                }
            }

            last_item = item;
            decision = match fast_skipped_decision {
                Some(d) => d,
                None => decide_next_action_with_db(
                    &last_item,
                    recipe,
                    &self.cfg.target,
                    self.cfg.mod_db.as_deref(),
                ),
            };
            if let Some(ref cb) = self.on_step {
                cb(steps, elapsed(), &spent, &last_item, &decision);
            }

            if decision.kind == DecisionKind::StopHit {
                self.notifier
                    .notify_hit(steps, elapsed(), std::slice::from_ref(&decision.message));
                let msg = decision.message.clone();
                return RecipeRunResult {
                    status: RunStatus::Hit,
                    steps,
                    spent,
                    elapsed_s: elapsed(),
                    message: msg,
                    last_item: Some(last_item),
                    last_decision: Some(decision),
                    missing_orb: None,
                };
            }
            if decision.kind == DecisionKind::StopError {
                self.notifier.notify_stop(&decision.message, steps);
                let msg = decision.message.clone();
                return RecipeRunResult {
                    status: RunStatus::Error,
                    steps,
                    spent,
                    elapsed_s: elapsed(),
                    message: msg,
                    last_item: Some(last_item),
                    last_decision: Some(decision),
                    missing_orb: None,
                };
            }
        }

        let msg = format!("Reached max steps cap ({})", self.cfg.max_steps);
        self.notifier.notify_stop(&msg, steps);
        RecipeRunResult {
            status: RunStatus::MaxRolls,
            steps,
            spent,
            elapsed_s: elapsed(),
            message: msg,
            last_item: Some(last_item),
            last_decision: Some(decision),
            missing_orb: None,
        }
    }
}
