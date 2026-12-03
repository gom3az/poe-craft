//! Execution engine for declarative JSON crafting recipes.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::clipboard::ClipboardLike;
use crate::config::{orb_display_name, orb_short_name};
use crate::engine::{FastRng, RunStatus, check_poe_window, sleep_interruptible};
use crate::hypr::{DEFAULT_OVERLAY_WINDOW_REGEX, DEFAULT_POE_WINDOW_REGEX, HyprLike, Point};
use crate::notify::NotifierLike;
use crate::parser::{ParsedItem, parse_item};
use crate::recipe::{
    DecisionKind, Recipe, RecipeDecision, decide_next_action, validate_recipe_target,
};
use crate::uinput::VirtualInputLike;

fn is_socket_orb(orb: &str) -> bool {
    matches!(orb, "chromatic" | "fusing" | "jeweller")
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
            };
        };

        let Some(item) = parse_item(&raw) else {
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
            };
        };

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
                };
            }
        }

        let mut last_item = item;
        let mut decision = decide_next_action(&last_item, recipe, &self.cfg.target);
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
            };
        }

        let mut prev_raw = raw;
        let mut stale_cycles = 0usize;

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
                };
            }

            let orb = decision.orb.clone().expect("use decision must have orb");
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
                };
            }

            // Pick up orb and apply to item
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
                };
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
                    };
                }
                Ok(false) => {}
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
                    };
                }

                new_raw = self.copy_item();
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
                    };
                }
            }

            let Some(nr) = new_raw else {
                let msg =
                    "Stopped: clipboard copy failed after step (preventing potential overroll)"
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
                };
            };

            if nr == prev_raw {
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
                    };
                }
                continue;
            }

            stale_cycles = 0;
            prev_raw = nr;

            let Some(item) = parse_item(&prev_raw) else {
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
                };
            };

            last_item = item;
            if last_item.is_corrupted || last_item.is_mirrored || last_item.is_unmodifiable {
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
                };
            }

            decision = decide_next_action(&last_item, recipe, &self.cfg.target);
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
        }
    }
}
