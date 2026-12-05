//! Core single-currency / Alch+Scour crafting state machine with anti-overroll safety guards.

use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::clipboard::ClipboardLike;
use crate::config::{OrbVerifyError, StashNavigator, StashTabEntry};
use crate::hypr::{
    DEFAULT_OVERLAY_WINDOW_REGEX, DEFAULT_POE_WINDOW_REGEX, HyprLike, Point, window_label,
    window_matches,
};
use crate::matcher::{MatchResult, MatchRule, evaluate};
use crate::notify::NotifierLike;
use crate::parser::{CurrencyKind, ParsedItem, parse_item};
use crate::uinput::{ShiftHoldGuard, VirtualInputLike};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunStatus {
    Hit,
    PreHit,
    Aborted,
    MaxRolls,
    InsufficientCurrency,
    Error,
}

#[derive(Debug, Clone)]
pub struct EngineConfig {
    pub alt_pos: Point,
    pub item_pos: Point,
    pub rule: MatchRule,
    pub currency: CurrencyKind,
    pub secondary_pos: Option<Point>,
    pub scour_alch_gap_ms: u64,
    pub max_rolls: usize,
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
    pub verify_orb_before_pickup: bool,
}

impl EngineConfig {
    pub fn new(alt_pos: Point, item_pos: Point, rule: MatchRule) -> Self {
        let currency = rule.currency;
        Self {
            alt_pos,
            item_pos,
            rule,
            currency,
            secondary_pos: None,
            scour_alch_gap_ms: 55,
            max_rolls: 500,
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
            verify_orb_before_pickup: false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct RunResult {
    pub status: RunStatus,
    pub rolls: usize,
    pub elapsed_s: f64,
    pub message: String,
    pub last_item: Option<ParsedItem>,
    pub match_result: Option<MatchResult>,
    pub missing_orb: Option<String>,
}

pub(crate) struct FastRng(u64);

impl FastRng {
    pub(crate) fn from_time() -> Self {
        let seed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x9e37_79b9_7f4a_7c15);
        Self(seed ^ 0x517c_c1b7_2722_0a95 | 1)
    }

    pub(crate) fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    pub(crate) fn gen_range_inclusive(&mut self, max: u64) -> u64 {
        if max == 0 {
            0
        } else {
            self.next_u64() % (max + 1)
        }
    }
}

pub(crate) fn sleep_interruptible(dur: Duration, stop: &AtomicBool) -> bool {
    if dur.is_zero() {
        return stop.load(Ordering::Relaxed);
    }
    let end = Instant::now() + dur;
    loop {
        if stop.load(Ordering::Relaxed) {
            return true;
        }
        let now = Instant::now();
        if now >= end {
            return false;
        }
        let rem = end.saturating_duration_since(now);
        thread::sleep(rem.min(Duration::from_millis(20)));
    }
}

pub(crate) fn check_poe_window(
    hypr: &dyn HyprLike,
    check_window: bool,
    window_regex: &str,
    overlay_regex: &str,
    stop: &AtomicBool,
) -> (bool, String) {
    if !check_window {
        return (true, String::new());
    }
    let mut win = match hypr.get_active_window() {
        Ok(w) => w,
        Err(e) => return (false, e),
    };
    if window_matches(&win, window_regex) {
        return (true, String::new());
    }

    let is_empty = win.as_object().is_none_or(|m| m.is_empty());
    let is_overlay = is_empty || window_matches(&win, overlay_regex);
    if is_overlay {
        for _ in 0..2 {
            if stop.load(Ordering::Relaxed) {
                return (false, window_label(&win));
            }
            let _ = hypr.focus_window_matching(window_regex);
            if sleep_interruptible(Duration::from_millis(50), stop) {
                return (false, window_label(&win));
            }
            if let Ok(w) = hypr.get_active_window() {
                win = w;
                if window_matches(&win, window_regex) {
                    return (true, String::new());
                }
            }
        }
    }

    (false, window_label(&win))
}

type OnRollCallback<'a> = Box<dyn Fn(usize, f64, &ParsedItem, &MatchResult) + 'a>;

pub struct AltSpamEngine<'a> {
    pub cfg: EngineConfig,
    hypr: &'a dyn HyprLike,
    vinput: &'a dyn VirtualInputLike,
    clipboard: &'a dyn ClipboardLike,
    notifier: &'a dyn NotifierLike,
    on_roll: Option<OnRollCallback<'a>>,
}

impl<'a> AltSpamEngine<'a> {
    pub fn new(
        cfg: EngineConfig,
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
            on_roll: None,
        }
    }

    pub fn with_on_roll<F>(mut self, cb: F) -> Self
    where
        F: Fn(usize, f64, &ParsedItem, &MatchResult) + 'a,
    {
        self.on_roll = Some(Box::new(cb));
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
        let advanced = self.cfg.rule.needs_advanced_copy();
        self.clipboard.copy_with_sentinel(
            &|| self.vinput.press_ctrl_c(advanced),
            self.cfg.copy_timeout_ms,
            15,
            8,
        )
    }

    pub fn run(&self, stop: &AtomicBool) -> RunResult {
        let start_t = Instant::now();
        let elapsed = || start_t.elapsed().as_secs_f64();
        let mut rng = FastRng::from_time();
        let mut rolls = 0usize;
        let currency = self.cfg.currency;
        let is_socket_mode = currency.is_socket();

        if currency == CurrencyKind::AlchScour && self.cfg.secondary_pos.is_none() {
            let msg = "Missing Scouring Orb coordinates — click Calibrate".to_string();
            self.notifier.notify_stop(&msg, 0);
            return RunResult {
                status: RunStatus::Error,
                rolls: 0,
                elapsed_s: elapsed(),
                message: msg,
                last_item: None,
                match_result: None,
                missing_orb: None,
            };
        }

        if stop.load(Ordering::Relaxed) {
            return RunResult {
                status: RunStatus::Aborted,
                rolls: 0,
                elapsed_s: elapsed(),
                message: "Aborted before start".into(),
                last_item: None,
                match_result: None,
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
            return RunResult {
                status: RunStatus::Error,
                rolls: 0,
                elapsed_s: elapsed(),
                message: msg,
                last_item: None,
                match_result: None,
                missing_orb: None,
            };
        }

        match self.move_and_hover(self.cfg.item_pos, stop) {
            Ok(true) => {
                return RunResult {
                    status: RunStatus::Aborted,
                    rolls: 0,
                    elapsed_s: elapsed(),
                    message: "Aborted during initial hover".into(),
                    last_item: None,
                    match_result: None,
                    missing_orb: None,
                };
            }
            Err(e) => {
                self.notifier.notify_stop(&e, 0);
                return RunResult {
                    status: RunStatus::Error,
                    rolls: 0,
                    elapsed_s: elapsed(),
                    message: e,
                    last_item: None,
                    match_result: None,
                    missing_orb: None,
                };
            }
            Ok(false) => {}
        }

        let Some(raw) = self.copy_item() else {
            let msg =
                "Initial Ctrl+C returned no item text. Verify item coordinates and PoE focus."
                    .to_string();
            self.notifier.notify_stop(&msg, 0);
            return RunResult {
                status: RunStatus::Error,
                rolls: 0,
                elapsed_s: elapsed(),
                message: msg,
                last_item: None,
                match_result: None,
                missing_orb: None,
            };
        };

        let Some(item) = parse_item(&raw) else {
            let msg = "Copied clipboard text is not a valid Path of Exile item.".to_string();
            self.notifier.notify_stop(&msg, 0);
            return RunResult {
                status: RunStatus::Error,
                rolls: 0,
                elapsed_s: elapsed(),
                message: msg,
                last_item: None,
                match_result: None,
                missing_orb: None,
            };
        };

        let min_sockets = self.cfg.rule.required_sockets();
        if let Err(reason) = item.can_use_currency(currency, min_sockets) {
            let msg = format!("Cannot craft ({}): {reason}", currency.as_str());
            self.notifier.notify_stop(&msg, 0);
            return RunResult {
                status: RunStatus::Error,
                rolls: 0,
                elapsed_s: elapsed(),
                message: msg,
                last_item: Some(item),
                match_result: None,
                missing_orb: None,
            };
        }

        let initial_match = evaluate(&item, &self.cfg.rule);
        if let Some(ref cb) = self.on_roll {
            cb(0, elapsed(), &item, &initial_match);
        }
        let can_pre_hit =
            currency != CurrencyKind::AlchScour || item.rarity.as_deref() == Some("Rare");
        if can_pre_hit && initial_match.matched {
            self.notifier
                .notify_hit(0, elapsed(), &initial_match.matched_lines);
            return RunResult {
                status: RunStatus::PreHit,
                rolls: 0,
                elapsed_s: elapsed(),
                message: "Item already matches target before rolling!".into(),
                last_item: Some(item),
                match_result: Some(initial_match),
                missing_orb: None,
            };
        }

        // Never scour/reroll an item that already has a Maven / Orb of Dominance Elevated (T0) mod.
        if !is_socket_mode {
            let mut elev_check_item = item.clone();
            if !elev_check_item.is_advanced
                && !elev_check_item.influences.is_empty()
                && let Some(adv_raw) = self.clipboard.copy_with_sentinel(
                    &|| self.vinput.press_ctrl_c(true),
                    self.cfg.copy_timeout_ms,
                    15,
                    8,
                )
                && let Some(adv_item) = parse_item(&adv_raw)
            {
                elev_check_item = adv_item;
            }
            if let Some(prot) = elev_check_item.expensive_mod_protection() {
                self.notifier.notify_stop(&prot, 0);
                return RunResult {
                    status: RunStatus::Error,
                    rolls: 0,
                    elapsed_s: elapsed(),
                    message: prot,
                    last_item: Some(elev_check_item),
                    match_result: None,
                    missing_orb: None,
                };
            }
        }

        let mut last_item = item;
        let mut prev_raw = raw;
        let mut stale_cycles = 0usize;
        let mut shift_guard = ShiftHoldGuard::new(self.vinput);
        let mut shift_enabled = self.cfg.shift_click && currency != CurrencyKind::AlchScour;
        let mut stash_nav = StashNavigator::new(
            self.cfg.tab_switch_delay_ms,
            self.cfg.hover_settle_ms,
            self.cfg.micro_nudge,
        );
        let mut verified_orbs: HashSet<&str> = HashSet::new();
        let needs_adv = self.cfg.rule.needs_advanced_copy();
        let primary_slot = if currency == CurrencyKind::AlchScour {
            "alch"
        } else {
            currency.as_str()
        };
        let eff_stale_retries = if is_socket_mode {
            self.cfg.stale_retries.min(1)
        } else {
            self.cfg.stale_retries
        };
        let eff_max_stale = if is_socket_mode {
            self.cfg.max_stale_cycles.max(15)
        } else {
            self.cfg.max_stale_cycles
        };

        while rolls < self.cfg.max_rolls {
            if stop.load(Ordering::Relaxed) {
                return RunResult {
                    status: RunStatus::Aborted,
                    rolls,
                    elapsed_s: elapsed(),
                    message: "Stopped by user".into(),
                    last_item: Some(last_item),
                    match_result: None,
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
                self.notifier.notify_stop(&msg, rolls);
                return RunResult {
                    status: RunStatus::Aborted,
                    rolls,
                    elapsed_s: elapsed(),
                    message: msg,
                    last_item: Some(last_item),
                    match_result: None,
                    missing_orb: None,
                };
            }

            if self.cursor_moved_away(self.cfg.item_pos) {
                return RunResult {
                    status: RunStatus::Aborted,
                    rolls,
                    elapsed_s: elapsed(),
                    message: "Stopped: cursor moved manually".into(),
                    last_item: Some(last_item),
                    match_result: None,
                    missing_orb: None,
                };
            }

            // Alch+Scour: scour first unless already Normal
            if currency == CurrencyKind::AlchScour
                && let Some(scour_pos) = self.cfg.secondary_pos
                && last_item.rarity.as_deref() != Some("Normal")
            {
                shift_guard.release();
                match stash_nav.ensure_tab_for_orb(
                    "scour",
                    &self.cfg.stash_tabs,
                    &self.cfg.orb_tabs,
                    self.hypr,
                    self.vinput,
                    stop,
                ) {
                    Ok(true) => {
                        return RunResult {
                            status: RunStatus::Aborted,
                            rolls,
                            elapsed_s: elapsed(),
                            message: "Stopped by user".into(),
                            last_item: Some(last_item),
                            match_result: None,
                            missing_orb: None,
                        };
                    }
                    Err(e) => {
                        self.notifier.notify_stop(&e, rolls);
                        return RunResult {
                            status: RunStatus::Error,
                            rolls,
                            elapsed_s: elapsed(),
                            message: e,
                            last_item: Some(last_item),
                            match_result: None,
                            missing_orb: None,
                        };
                    }
                    Ok(false) => {}
                }
                if self.cfg.verify_orb_before_pickup && !verified_orbs.contains("scour") {
                    match stash_nav.verify_orb_with_kind(
                        "scour",
                        scour_pos,
                        &self.cfg.stash_tabs,
                        self.hypr,
                        self.vinput,
                        self.clipboard,
                        self.cfg.copy_timeout_ms,
                        stop,
                    ) {
                        Ok(true) => {
                            return RunResult {
                                status: RunStatus::Aborted,
                                rolls,
                                elapsed_s: elapsed(),
                                message: "Stopped by user".into(),
                                last_item: Some(last_item),
                                match_result: None,
                                missing_orb: None,
                            };
                        }
                        Err(OrbVerifyError::Insufficient { orb, message }) => {
                            self.notifier.notify_stop(&message, rolls);
                            return RunResult {
                                status: RunStatus::InsufficientCurrency,
                                rolls,
                                elapsed_s: elapsed(),
                                message,
                                last_item: Some(last_item),
                                match_result: None,
                                missing_orb: Some(orb),
                            };
                        }
                        Err(OrbVerifyError::Transport(e)) => {
                            self.notifier.notify_stop(&e, rolls);
                            return RunResult {
                                status: RunStatus::Error,
                                rolls,
                                elapsed_s: elapsed(),
                                message: e,
                                last_item: Some(last_item),
                                match_result: None,
                                missing_orb: None,
                            };
                        }
                        Ok(false) => {
                            verified_orbs.insert("scour");
                        }
                    }
                }
                match self.move_and_hover(scour_pos, stop) {
                    Ok(true) => {
                        return RunResult {
                            status: RunStatus::Aborted,
                            rolls,
                            elapsed_s: elapsed(),
                            message: "Stopped by user".into(),
                            last_item: Some(last_item),
                            match_result: None,
                            missing_orb: None,
                        };
                    }
                    Err(e) => {
                        self.notifier.notify_stop(&e, rolls);
                        return RunResult {
                            status: RunStatus::Error,
                            rolls,
                            elapsed_s: elapsed(),
                            message: e,
                            last_item: Some(last_item),
                            match_result: None,
                            missing_orb: None,
                        };
                    }
                    Ok(false) => {}
                }
                self.vinput.right_click();
                if sleep_interruptible(Duration::from_millis(15), stop) {
                    return RunResult {
                        status: RunStatus::Aborted,
                        rolls,
                        elapsed_s: elapsed(),
                        message: "Stopped by user".into(),
                        last_item: Some(last_item),
                        match_result: None,
                        missing_orb: None,
                    };
                }
                match self.move_and_hover(self.cfg.item_pos, stop) {
                    Ok(true) => {
                        return RunResult {
                            status: RunStatus::Aborted,
                            rolls,
                            elapsed_s: elapsed(),
                            message: "Stopped by user".into(),
                            last_item: Some(last_item),
                            match_result: None,
                            missing_orb: None,
                        };
                    }
                    Err(e) => {
                        self.notifier.notify_stop(&e, rolls);
                        return RunResult {
                            status: RunStatus::Error,
                            rolls,
                            elapsed_s: elapsed(),
                            message: e,
                            last_item: Some(last_item),
                            match_result: None,
                            missing_orb: None,
                        };
                    }
                    Ok(false) => {}
                }
                self.vinput.left_click();
                if sleep_interruptible(Duration::from_millis(self.cfg.scour_alch_gap_ms), stop) {
                    return RunResult {
                        status: RunStatus::Aborted,
                        rolls,
                        elapsed_s: elapsed(),
                        message: "Stopped by user".into(),
                        last_item: Some(last_item),
                        match_result: None,
                        missing_orb: None,
                    };
                }
            }

            // Pick up primary currency (skipped when Shift-holding the same currency on item!)
            if !shift_guard.is_held() {
                match stash_nav.ensure_tab_for_orb(
                    primary_slot,
                    &self.cfg.stash_tabs,
                    &self.cfg.orb_tabs,
                    self.hypr,
                    self.vinput,
                    stop,
                ) {
                    Ok(true) => {
                        return RunResult {
                            status: RunStatus::Aborted,
                            rolls,
                            elapsed_s: elapsed(),
                            message: "Stopped by user".into(),
                            last_item: Some(last_item),
                            match_result: None,
                            missing_orb: None,
                        };
                    }
                    Err(e) => {
                        self.notifier.notify_stop(&e, rolls);
                        return RunResult {
                            status: RunStatus::Error,
                            rolls,
                            elapsed_s: elapsed(),
                            message: e,
                            last_item: Some(last_item),
                            match_result: None,
                            missing_orb: None,
                        };
                    }
                    Ok(false) => {}
                }
                if self.cfg.verify_orb_before_pickup && !verified_orbs.contains(primary_slot) {
                    match stash_nav.verify_orb_with_kind(
                        primary_slot,
                        self.cfg.alt_pos,
                        &self.cfg.stash_tabs,
                        self.hypr,
                        self.vinput,
                        self.clipboard,
                        self.cfg.copy_timeout_ms,
                        stop,
                    ) {
                        Ok(true) => {
                            return RunResult {
                                status: RunStatus::Aborted,
                                rolls,
                                elapsed_s: elapsed(),
                                message: "Stopped by user".into(),
                                last_item: Some(last_item),
                                match_result: None,
                                missing_orb: None,
                            };
                        }
                        Err(OrbVerifyError::Insufficient { orb, message }) => {
                            self.notifier.notify_stop(&message, rolls);
                            return RunResult {
                                status: RunStatus::InsufficientCurrency,
                                rolls,
                                elapsed_s: elapsed(),
                                message,
                                last_item: Some(last_item),
                                match_result: None,
                                missing_orb: Some(orb),
                            };
                        }
                        Err(OrbVerifyError::Transport(e)) => {
                            self.notifier.notify_stop(&e, rolls);
                            return RunResult {
                                status: RunStatus::Error,
                                rolls,
                                elapsed_s: elapsed(),
                                message: e,
                                last_item: Some(last_item),
                                match_result: None,
                                missing_orb: None,
                            };
                        }
                        Ok(false) => {
                            verified_orbs.insert(primary_slot);
                        }
                    }
                }
                match self.move_and_hover(self.cfg.alt_pos, stop) {
                    Ok(true) => {
                        return RunResult {
                            status: RunStatus::Aborted,
                            rolls,
                            elapsed_s: elapsed(),
                            message: "Stopped by user".into(),
                            last_item: Some(last_item),
                            match_result: None,
                            missing_orb: None,
                        };
                    }
                    Err(e) => {
                        self.notifier.notify_stop(&e, rolls);
                        return RunResult {
                            status: RunStatus::Error,
                            rolls,
                            elapsed_s: elapsed(),
                            message: e,
                            last_item: Some(last_item),
                            match_result: None,
                            missing_orb: None,
                        };
                    }
                    Ok(false) => {}
                }
                self.vinput.right_click();
                if sleep_interruptible(Duration::from_millis(15), stop) {
                    return RunResult {
                        status: RunStatus::Aborted,
                        rolls,
                        elapsed_s: elapsed(),
                        message: "Stopped by user".into(),
                        last_item: Some(last_item),
                        match_result: None,
                        missing_orb: None,
                    };
                }

                if shift_enabled {
                    shift_guard.hold();
                }

                // Move to item
                match self.move_and_hover(self.cfg.item_pos, stop) {
                    Ok(true) => {
                        return RunResult {
                            status: RunStatus::Aborted,
                            rolls,
                            elapsed_s: elapsed(),
                            message: "Stopped by user".into(),
                            last_item: Some(last_item),
                            match_result: None,
                            missing_orb: None,
                        };
                    }
                    Err(e) => {
                        self.notifier.notify_stop(&e, rolls);
                        return RunResult {
                            status: RunStatus::Error,
                            rolls,
                            elapsed_s: elapsed(),
                            message: e,
                            last_item: Some(last_item),
                            match_result: None,
                            missing_orb: None,
                        };
                    }
                    Ok(false) => {}
                }
            }
            self.vinput.left_click();
            rolls += 1;

            let jitter = rng.gen_range_inclusive(self.cfg.jitter_ms);
            let wait_ms = self.cfg.post_click_delay_ms + jitter;
            if sleep_interruptible(Duration::from_millis(wait_ms), stop) {
                return RunResult {
                    status: RunStatus::Aborted,
                    rolls,
                    elapsed_s: elapsed(),
                    message: "Stopped by user".into(),
                    last_item: Some(last_item),
                    match_result: None,
                    missing_orb: None,
                };
            }

            // Copy updated item with anti-overroll stale retry loop
            let mut new_raw: Option<String> = None;
            for attempt in 0..=eff_stale_retries {
                if stop.load(Ordering::Relaxed) {
                    return RunResult {
                        status: RunStatus::Aborted,
                        rolls,
                        elapsed_s: elapsed(),
                        message: "Stopped by user".into(),
                        last_item: Some(last_item),
                        match_result: None,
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
                    self.notifier.notify_stop(&msg, rolls);
                    return RunResult {
                        status: RunStatus::Aborted,
                        rolls,
                        elapsed_s: elapsed(),
                        message: msg,
                        last_item: Some(last_item),
                        match_result: None,
                        missing_orb: None,
                    };
                }

                new_raw = self.copy_item();
                // Auto-fallback: if Ctrl+C failed while Shift is held down (e.g. WM swallows Ctrl+Shift+C),
                // release Shift, disable shift-hold for this run, and retry copy cleanly.
                if new_raw.is_none() && shift_guard.is_held() {
                    shift_guard.release();
                    shift_enabled = false;
                    new_raw = self.copy_item();
                }
                if let Some(ref nr) = new_raw
                    && nr != &prev_raw
                {
                    break;
                }
                if attempt < eff_stale_retries
                    && sleep_interruptible(
                        Duration::from_millis(self.cfg.stale_retry_delay_ms),
                        stop,
                    )
                {
                    return RunResult {
                        status: RunStatus::Aborted,
                        rolls,
                        elapsed_s: elapsed(),
                        message: "Stopped by user".into(),
                        last_item: Some(last_item),
                        match_result: None,
                        missing_orb: None,
                    };
                }
            }

            let Some(nr) = new_raw else {
                let msg =
                    "Stopped: clipboard copy failed after roll (preventing potential overroll)"
                        .to_string();
                self.notifier.notify_stop(&msg, rolls);
                return RunResult {
                    status: RunStatus::Error,
                    rolls,
                    elapsed_s: elapsed(),
                    message: msg,
                    last_item: Some(last_item),
                    match_result: None,
                    missing_orb: None,
                };
            };

            if nr == prev_raw {
                // Release Shift so the next cycle re-picks up the orb in case the stack dropped off cursor.
                shift_guard.release();
                verified_orbs.clear();
                stale_cycles += 1;
                if stale_cycles >= eff_max_stale {
                    let msg = format!(
                        "Stopped: item did not change for {stale_cycles} consecutive rolls \
                         (out of currency, wrong orb coordinates, or server lag)"
                    );
                    self.notifier.notify_stop(&msg, rolls);
                    return RunResult {
                        status: RunStatus::Error,
                        rolls,
                        elapsed_s: elapsed(),
                        message: msg,
                        last_item: Some(last_item),
                        match_result: None,
                        missing_orb: None,
                    };
                }
                continue;
            }

            stale_cycles = 0;
            prev_raw = nr;

            let Some(mut item) = parse_item(&prev_raw) else {
                let msg = "Stopped: clipboard text is no longer a valid PoE item".to_string();
                self.notifier.notify_stop(&msg, rolls);
                return RunResult {
                    status: RunStatus::Error,
                    rolls,
                    elapsed_s: elapsed(),
                    message: msg,
                    last_item: Some(last_item),
                    match_result: None,
                    missing_orb: None,
                };
            };

            if needs_adv && !item.mods.is_empty() && !item.is_advanced {
                if shift_guard.is_held() {
                    shift_guard.release();
                    shift_enabled = false;
                }
                let mut recovered = false;
                for _ in 0..=2 {
                    if let Some(adv_raw) = self.copy_item()
                        && let Some(adv_item) = parse_item(&adv_raw)
                        && adv_item.is_advanced
                    {
                        prev_raw = adv_raw;
                        item = adv_item;
                        recovered = true;
                        break;
                    }
                    if sleep_interruptible(
                        Duration::from_millis(self.cfg.stale_retry_delay_ms),
                        stop,
                    ) {
                        return RunResult {
                            status: RunStatus::Aborted,
                            rolls,
                            elapsed_s: elapsed(),
                            message: "Stopped by user".into(),
                            last_item: Some(item),
                            match_result: None,
                            missing_orb: None,
                        };
                    }
                }
                if !recovered {
                    let msg = "Stopped: Ctrl+Alt+C returned non-advanced item text (preventing potential overroll!)".to_string();
                    self.notifier.notify_stop(&msg, rolls);
                    return RunResult {
                        status: RunStatus::Error,
                        rolls,
                        elapsed_s: elapsed(),
                        message: msg,
                        last_item: Some(item),
                        match_result: None,
                        missing_orb: None,
                    };
                }
            }

            last_item = item;
            if let Err(reason) = last_item.can_use_currency(currency, min_sockets) {
                let msg = format!("Stopped: item state changed ({reason})");
                self.notifier.notify_stop(&msg, rolls);
                return RunResult {
                    status: RunStatus::Error,
                    rolls,
                    elapsed_s: elapsed(),
                    message: msg,
                    last_item: Some(last_item),
                    match_result: None,
                    missing_orb: None,
                };
            }

            let m = evaluate(&last_item, &self.cfg.rule);
            if let Some(ref cb) = self.on_roll {
                cb(rolls, elapsed(), &last_item, &m);
            }

            let can_hit =
                currency != CurrencyKind::AlchScour || last_item.rarity.as_deref() == Some("Rare");
            if can_hit && m.matched {
                self.notifier.notify_hit(rolls, elapsed(), &m.matched_lines);
                return RunResult {
                    status: RunStatus::Hit,
                    rolls,
                    elapsed_s: elapsed(),
                    message: "Matched target!".into(),
                    last_item: Some(last_item),
                    match_result: Some(m),
                    missing_orb: None,
                };
            }
        }

        let msg = format!(
            "Reached max rolls cap ({}) without matching",
            self.cfg.max_rolls
        );
        self.notifier.notify_stop(&msg, rolls);
        RunResult {
            status: RunStatus::MaxRolls,
            rolls,
            elapsed_s: elapsed(),
            message: msg,
            last_item: Some(last_item),
            match_result: None,
            missing_orb: None,
        }
    }
}
