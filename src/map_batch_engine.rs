//! Bulk map crafting over a special PoE Map Stash Tab (tiered, 12x6 per subtab) or Inventory (12x5).
//! Uses cached orb verification, Shift-hold orb reuse, cursor tracking, stale-copy protection,
//! and batched Scour/Alch passes for Stash Alch+Scour mode.

use std::collections::{HashMap, HashSet};
use std::io::Write as _;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::clipboard::ClipboardLike;
use crate::config::{CoordProfile, MAP_GRID_COLS, MAP_GRID_ROWS, OrbVerifyError, StashNavigator};
use crate::hypr::{HyprLike, Point};
use crate::matcher::{MatchRule, evaluate};
use crate::parser::{CurrencyKind, ParsedItem, parse_item};
use crate::uinput::{AltHoldGuard, ShiftHoldGuard, VirtualInputLike};

fn mlog(msg: &str) {
    eprintln!("[map-batch] {msg}");
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open("/tmp/poe-craft-map.log")
    {
        let _ = writeln!(f, "{msg}");
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MapSource {
    Stash,
    Inventory,
}

impl MapSource {
    pub fn parse(s: &str) -> Self {
        if s.eq_ignore_ascii_case("inventory") {
            Self::Inventory
        } else {
            Self::Stash
        }
    }
}

#[derive(Debug, Clone)]
pub struct MapBatchConfig {
    pub window_regex: String,
    pub check_window: bool,
    pub max_rolls_per_map: usize,
    pub max_maps: usize, // 0 = unlimited
    pub delay_ms: u64,
    pub copy_timeout_ms: u64,
    pub hover_settle_ms: u64,
    pub post_click_settle_ms: u64,
    pub shift_click: bool,
    pub rule: MatchRule,
    pub currency: CurrencyKind, // Chaos or AlchScour
    pub source: MapSource,
    pub selected_tiers: Vec<u8>,
    pub wisdom_pos: Option<Point>,
    pub exalt_pos: Option<Point>,
    pub use_exalt_slam: bool,
}

#[derive(Debug, Clone, Default)]
pub struct MapBatchProgress {
    pub tier: u8,
    pub cell_index: usize,
    pub cell_total: usize,
    pub maps_done: usize,
    pub maps_good: usize,
    pub maps_bad: usize,
    pub maps_skipped: usize,
    pub rolls_on_map: usize,
    pub total_rolls: usize,
    pub message: String,
    pub current_item_name: String,
    pub current_mod_lines: Vec<String>,
    pub spent_summary: String,
}

#[derive(Debug, Clone)]
pub struct MapBatchResult {
    pub stopped: bool,
    pub message: String,
    pub maps_done: usize,
    pub maps_good: usize,
    pub maps_bad: usize,
    pub maps_skipped: usize,
    pub errors: usize,
}

pub fn map_grid_points(tl: Point, tr: Point, bl: Point, cols: usize, rows: usize) -> Vec<Point> {
    let mut out = Vec::with_capacity(cols * rows);
    if cols == 0 || rows == 0 {
        return out;
    }
    let cols_m = (cols.saturating_sub(1)) as f64;
    let rows_m = (rows.saturating_sub(1)) as f64;
    // Column-major: down each column (rows), then next column. (R1C1,R2C1,...,R6C1,R1C2,...)
    for c in 0..cols {
        let cf = if cols_m > 0.0 { c as f64 / cols_m } else { 0.0 };
        for r in 0..rows {
            let rf = if rows_m > 0.0 { r as f64 / rows_m } else { 0.0 };
            let row_left_x = tl.x as f64 + (bl.x as f64 - tl.x as f64) * rf;
            let row_left_y = tl.y as f64 + (bl.y as f64 - tl.y as f64) * rf;
            let row_right_x = tr.x as f64 + (bl.x as f64 - tl.x as f64) * rf;
            let row_right_y = tr.y as f64 + (bl.y as f64 - tl.y as f64) * rf;
            let x = row_left_x + (row_right_x - row_left_x) * cf;
            let y = row_left_y + (row_right_y - row_left_y) * cf;
            out.push(Point {
                x: x.round() as i32,
                y: y.round() as i32,
            });
        }
    }
    out
}

fn is_map_item(item: &ParsedItem) -> bool {
    let raw = item.raw_text.to_ascii_lowercase();
    if raw.contains("map tier:") || raw.contains("item class: maps") || raw.contains("item class: map") {
        return true;
    }
    let name = item.name().to_ascii_lowercase();
    name.ends_with(" map") || name.contains(" map\n")
}

fn tier_label(tier: u8) -> String {
    if tier == 0 {
        "Inv".to_string()
    } else {
        format!("T{tier}")
    }
}

fn explicit_mod_count(item: &ParsedItem) -> usize {
    if item.is_advanced && !item.mods.is_empty() {
        item.mods.len()
    } else {
        item.explicit_lines
            .iter()
            .filter(|l| !l.trim().is_empty())
            .count()
    }
}

fn is_good_map(item: &ParsedItem, rule: &MatchRule) -> bool {
    let rarity = item.rarity.as_deref().unwrap_or("").to_ascii_lowercase();
    if rarity == "normal" || rarity == "magic" {
        return false; // must be rolled to rare
    }
    evaluate(item, rule).matched
}

const EMPTY_TAIL_CUTOFF: usize = 4;

enum CopyAfterRoll {
    Changed(ParsedItem),
    Unchanged,
    Unreadable,
}

struct BatchRunner<'a> {
    engine: &'a MapBatchEngine<'a>,
    stop: &'a AtomicBool,
    nav: StashNavigator,
    shift_guard: ShiftHoldGuard<'a>,
    alt_guard: AltHoldGuard<'a>,
    shift_enabled: bool,
    shift_copy_verified: bool,
    verified_orbs: HashSet<&'static str>,
    orb_stock: HashMap<&'static str, usize>,
    orbs_spent: HashMap<&'static str, usize>,
    last_item_name: String,
    last_mod_lines: Vec<String>,
    held_orb: Option<&'static str>,
    cursor_pos: Option<Point>,
    maps_done: usize,
    maps_good: usize,
    maps_bad: usize,
    maps_skipped: usize,
    errors: usize,
    total_rolls: usize,
    fatal_err: Option<String>,
}

impl<'a> BatchRunner<'a> {
    fn new(engine: &'a MapBatchEngine<'a>, stop: &'a AtomicBool) -> Self {
        let hover_ms = engine.cfg.hover_settle_ms.max(15);
        Self {
            engine,
            stop,
            nav: StashNavigator::new(engine.cfg.delay_ms.min(90), hover_ms, true),
            shift_guard: ShiftHoldGuard::new(engine.vinput),
            alt_guard: AltHoldGuard::new(engine.vinput),
            shift_enabled: engine.cfg.shift_click,
            shift_copy_verified: false,
            verified_orbs: HashSet::new(),
            orb_stock: HashMap::new(),
            orbs_spent: HashMap::new(),
            last_item_name: String::new(),
            last_mod_lines: Vec::new(),
            held_orb: None,
            cursor_pos: None,
            maps_done: 0,
            maps_good: 0,
            maps_bad: 0,
            maps_skipped: 0,
            errors: 0,
            total_rolls: 0,
            fatal_err: None,
        }
    }

    fn record_item_snapshot(&mut self, item: &ParsedItem) {
        self.last_item_name = item.name().to_string();
        self.last_mod_lines = item
            .explicit_lines
            .iter()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect();
    }

    fn format_spent(&self) -> String {
        let mut parts = Vec::new();
        for key in ["wisdom", "scour", "alch", "chaos", "exalt"] {
            if let Some(&n) = self.orbs_spent.get(key)
                && n > 0
            {
                parts.push(format!("{key}:{n}"));
            }
        }
        parts.join(" ")
    }

    fn emit_progress<F>(
        &self,
        on_progress: &mut F,
        tier: u8,
        cell_index: usize,
        cell_total: usize,
        rolls_on_map: usize,
        message: String,
    ) where
        F: FnMut(MapBatchProgress),
    {
        on_progress(MapBatchProgress {
            tier,
            cell_index,
            cell_total,
            maps_done: self.maps_done,
            maps_good: self.maps_good,
            maps_bad: self.maps_bad,
            maps_skipped: self.maps_skipped,
            rolls_on_map,
            total_rolls: self.total_rolls,
            message,
            current_item_name: self.last_item_name.clone(),
            current_mod_lines: self.last_mod_lines.clone(),
            spent_summary: self.format_spent(),
        });
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    fn result(&self, stopped: bool, message: String) -> MapBatchResult {
        MapBatchResult {
            stopped,
            message,
            maps_done: self.maps_done,
            maps_good: self.maps_good,
            maps_bad: self.maps_bad,
            maps_skipped: self.maps_skipped,
            errors: self.errors,
        }
    }

    fn max_maps_reached(&self) -> bool {
        self.engine.cfg.max_maps > 0 && self.maps_done >= self.engine.cfg.max_maps
    }

    fn move_and_hover(&mut self, pt: Point) -> Result<bool, String> {
        if self.cursor_pos == Some(pt) {
            return Ok(self.stopped());
        }
        self.engine.hypr.move_cursor(pt).map_err(|e| e.to_string())?;
        // Real uinput motion event so PoE registers hover/tooltip (warp alone is not enough).
        self.engine.vinput.micro_nudge();
        std::thread::sleep(Duration::from_millis(self.engine.cfg.hover_settle_ms.max(15)));
        self.cursor_pos = Some(pt);
        Ok(self.stopped())
    }

    fn is_poe_active(&self) -> bool {
        if !self.engine.cfg.check_window {
            return true;
        }
        self.engine
            .hypr
            .is_window_matching(&self.engine.cfg.window_regex)
            .unwrap_or(false)
    }

    fn ensure_poe_focused(&self) -> Result<(), String> {
        if !self.engine.cfg.check_window || self.is_poe_active() {
            return Ok(());
        }
        let _ = self
            .engine
            .hypr
            .focus_window_matching(&self.engine.cfg.window_regex);
        std::thread::sleep(Duration::from_millis(120));
        if self.is_poe_active() {
            return Ok(());
        }
        Err(format!(
            "Path of Exile window is not active/focused (regex: {})",
            self.engine.cfg.window_regex
        ))
    }

    fn drop_held_orb(&mut self) {
        self.alt_guard.release();
        self.shift_guard.release();
        if self.held_orb.take().is_some() {
            // Right-clicking cancels the orb held on the cursor without consuming it.
            self.engine.vinput.right_click();
            std::thread::sleep(Duration::from_millis(15));
        }
    }

    fn ensure_maps_context(&mut self, maps_tab: Point, tier_pos: Point) -> Result<(), String> {
        if self.stopped() {
            return Err("Stopped by user".into());
        }
        self.drop_held_orb();
        self.ensure_poe_focused()?;
        let settle = self.engine.cfg.post_click_settle_ms.max(80);
        mlog(&format!("click maps tab at ({},{})", maps_tab.x, maps_tab.y));
        if self.move_and_hover(maps_tab)? {
            return Err("Stopped by user".into());
        }
        self.engine.vinput.left_click();
        std::thread::sleep(Duration::from_millis(settle));
        // Map Stash Tab tier selector can miss first click, so click twice at tier start.
        for _ in 0..2 {
            if self.stopped() {
                return Err("Stopped by user".into());
            }
            if self.move_and_hover(tier_pos)? {
                return Err("Stopped by user".into());
            }
            self.engine.vinput.left_click();
            std::thread::sleep(Duration::from_millis(settle));
        }
        self.nav.reset();
        mlog("maps context ensured");
        Ok(())
    }

    fn copy_once(&mut self, cell: Point, advanced: bool) -> Result<Option<String>, String> {
        if self.stopped() {
            return Err("Stopped by user".into());
        }
        self.ensure_poe_focused()?;
        if self.move_and_hover(cell)? {
            return Err("Stopped by user".into());
        }
        let mut raw = self.engine.clipboard.copy_with_sentinel(
            &|| self.engine.vinput.press_ctrl_c(advanced),
            self.engine.cfg.copy_timeout_ms,
            8,
            5,
        );
        if raw.is_some() && self.shift_guard.is_held() {
            self.shift_copy_verified = true;
        }
        // Auto-fallback only if WM genuinely swallows Ctrl+Shift+C (first shift copy fails
        // on a non-empty cell, while retrying without Shift succeeds).
        if raw.is_none() && self.shift_guard.is_held() {
            self.drop_held_orb();
            raw = self.engine.clipboard.copy_with_sentinel(
                &|| self.engine.vinput.press_ctrl_c(advanced),
                self.engine.cfg.copy_timeout_ms,
                8,
                5,
            );
            if raw.is_some() && !self.shift_copy_verified {
                self.shift_enabled = false;
            }
        }
        Ok(raw)
    }

    fn copy_item_at_mode(
        &mut self,
        cell: Point,
        advanced: bool,
        attempts: usize,
    ) -> Result<Option<ParsedItem>, String> {
        for attempt in 0..attempts.max(1) {
            let Some(raw) = self.copy_once(cell, advanced)? else {
                mlog(&format!(
                    "copy cell ({},{}) adv={} attempt {} -> no clipboard text",
                    cell.x,
                    cell.y,
                    advanced,
                    attempt + 1
                ));
                continue;
            };
            if let Some(item) = parse_item(&raw) {
                mlog(&format!(
                    "copy cell ({},{}) adv={} -> '{}' rarity={:?}",
                    cell.x,
                    cell.y,
                    advanced,
                    item.name(),
                    item.rarity
                ));
                return Ok(Some(item));
            }
            mlog(&format!(
                "copy cell ({},{}) adv={} attempt {} -> not a PoE item",
                cell.x,
                cell.y,
                advanced,
                attempt + 1
            ));
        }
        Ok(None)
    }

    fn copy_after_roll(
        &mut self,
        cell: Point,
        prev_raw: &str,
        advanced: bool,
    ) -> Result<CopyAfterRoll, String> {
        for attempt in 0..3 {
            let Some(raw) = self.copy_once(cell, advanced)? else {
                continue;
            };
            if raw != prev_raw {
                return match parse_item(&raw) {
                    Some(item) => Ok(CopyAfterRoll::Changed(item)),
                    None => Ok(CopyAfterRoll::Unreadable),
                };
            }
            if attempt < 2 {
                std::thread::sleep(Duration::from_millis(35));
            }
        }
        if parse_item(prev_raw).is_some() {
            // Confirm one last time if raw is still identical.
            if let Some(raw) = self.copy_once(cell, advanced)? {
                if raw != prev_raw {
                    return match parse_item(&raw) {
                        Some(it) => Ok(CopyAfterRoll::Changed(it)),
                        None => Ok(CopyAfterRoll::Unreadable),
                    };
                }
                return Ok(CopyAfterRoll::Unchanged);
            }
        }
        Ok(CopyAfterRoll::Unreadable)
    }

    fn verify_orb_if_needed(&mut self, orb: &'static str, orb_pos: Point) -> Result<bool, String> {
        if self.verified_orbs.contains(orb) {
            return Ok(true);
        }
        if self
            .nav
            .ensure_tab_for_orb(
                orb,
                &self.engine.profile.stash_tabs,
                &self.engine.profile.orb_tabs,
                self.engine.hypr,
                self.engine.vinput,
                self.stop,
            )
            .map_err(|e| e.to_string())?
        {
            return Ok(false);
        }
        self.cursor_pos = None;
        match self.nav.verify_orb_with_kind(
            orb,
            orb_pos,
            &self.engine.profile.stash_tabs,
            self.engine.hypr,
            self.engine.vinput,
            self.engine.clipboard,
            self.engine.cfg.copy_timeout_ms,
            self.stop,
        ) {
            Ok(true) => Ok(false),
            Ok(false) => {
                self.verified_orbs.insert(orb);
                self.cursor_pos = Some(orb_pos);
                // Record exact stack size if readable so we re-verify as soon as it hits 0.
                if let Some(raw) = self.engine.clipboard.copy_with_sentinel(
                    &|| self.engine.vinput.press_ctrl_c(false),
                    self.engine.cfg.copy_timeout_ms,
                    8,
                    5,
                ) && let Some(sz) = parse_item(&raw).and_then(|i| i.stack_size)
                {
                    mlog(&format!("verified orb '{orb}' stock={sz}"));
                    self.orb_stock.insert(orb, sz as usize);
                } else {
                    mlog(&format!("verified orb '{orb}'"));
                }
                Ok(true)
            }
            Err(OrbVerifyError::Insufficient { message, .. }) => {
                mlog(&format!("orb '{orb}' insufficient: {message}"));
                self.fatal_err = Some(message.clone());
                Err(message)
            }
            Err(OrbVerifyError::Transport(e)) => Err(e),
        }
    }

    /// Ensure `orb` is picked up onto the cursor (and in Stash mode, return to `maps_tab`).
    /// When `shift_enabled` is true, holds Shift so the orb stays on cursor across clicks.
    fn prepare_orb(
        &mut self,
        orb: &'static str,
        orb_pos: Point,
        stash_ctx: Option<(Point, Point)>,
    ) -> Result<bool, String> {
        if self.stopped() {
            return Ok(false);
        }
        if self.held_orb == Some(orb) {
            return Ok(true);
        }

        // Release any different orb before switching.
        if self.held_orb.is_some() {
            self.drop_held_orb();
        }
        self.ensure_poe_focused()?;

        if !self.verify_orb_if_needed(orb, orb_pos)? {
            return Ok(false);
        }

        if self
            .nav
            .ensure_tab_for_orb(
                orb,
                &self.engine.profile.stash_tabs,
                &self.engine.profile.orb_tabs,
                self.engine.hypr,
                self.engine.vinput,
                self.stop,
            )
            .map_err(|e| e.to_string())?
        {
            return Ok(false);
        }

        if self.move_and_hover(orb_pos)? {
            return Ok(false);
        }
        self.engine.vinput.right_click();
        std::thread::sleep(Duration::from_millis(20));

        if let Some((maps_tab, _tier_pos)) = stash_ctx {
            if self.move_and_hover(maps_tab)? {
                return Ok(false);
            }
            self.engine.vinput.left_click();
            std::thread::sleep(Duration::from_millis(
                self.engine.cfg.post_click_settle_ms.max(80),
            ));
            self.nav.reset();
        }

        if self.shift_enabled {
            self.shift_guard.hold();
            self.held_orb = Some(orb);
        }
        Ok(true)
    }

    fn apply_prepared_orb(&mut self, cell: Point, post_click_ms: u64) -> Result<bool, String> {
        if self.move_and_hover(cell)? {
            return Ok(false);
        }
        self.engine.vinput.left_click();
        std::thread::sleep(Duration::from_millis(post_click_ms));
        if !self.shift_guard.is_held() {
            self.held_orb = None;
        }
        Ok(true)
    }

    fn apply_orb_to_cell(
        &mut self,
        orb: &'static str,
        orb_pos: Point,
        stash_ctx: Option<(Point, Point)>,
        cell: Point,
        post_click_ms: u64,
    ) -> Result<bool, String> {
        if !self.prepare_orb(orb, orb_pos, stash_ctx)? {
            return Ok(false);
        }
        self.apply_prepared_orb(cell, post_click_ms)
    }

    fn consume_orb_stock(&mut self, orb: &'static str) {
        *self.orbs_spent.entry(orb).or_insert(0) += 1;
        if let Some(rem) = self.orb_stock.get_mut(orb) {
            *rem = rem.saturating_sub(1);
            if *rem == 0 {
                self.verified_orbs.remove(orb);
            }
        }
    }

    fn orb_pos(&mut self, orb: &str) -> Result<Point, String> {
        self.engine.profile.currencies.get(orb).copied().ok_or_else(|| {
            let msg = format!("{orb} not calibrated");
            self.fatal_err = Some(msg.clone());
            msg
        })
    }

    fn exalt_slam_cell(
        &mut self,
        cell: Point,
        stash_ctx: Option<(Point, Point)>,
        working_item: &mut ParsedItem,
        exalt_used: &mut usize,
    ) -> Result<ExaltOutcome, String> {
        let Some(exalt_pos) = self.engine.cfg.exalt_pos else {
            return Err("Exalt not calibrated".into());
        };
        if !working_item.is_advanced {
            match self.copy_item_at_mode(cell, true, 2)? {
                Some(adv_it) => {
                    if !is_map_item(&adv_it) {
                        return Ok(ExaltOutcome::NotAMap);
                    }
                    *working_item = adv_it;
                }
                None => return Err("unreadable before exalt".into()),
            }
        }

        loop {
            if self.stopped() {
                return Ok(ExaltOutcome::Stopped);
            }
            let nmods = explicit_mod_count(working_item);
            if nmods >= 6 || *exalt_used >= 6 {
                return Ok(ExaltOutcome::Done);
            }
            let prev_raw = working_item.raw_text.clone();
            if !self.apply_orb_to_cell("exalt", exalt_pos, stash_ctx, cell, 45)? {
                return Ok(ExaltOutcome::Stopped);
            }
            *exalt_used += 1;
            *self.orbs_spent.entry("exalt").or_insert(0) += 1;

            match self.copy_after_roll(cell, &prev_raw, true)? {
                CopyAfterRoll::Changed(it) => {
                    if !is_map_item(&it) {
                        return Ok(ExaltOutcome::NotAMap);
                    }
                    self.record_item_snapshot(&it);
                    let ok = evaluate(&it, &self.engine.cfg.rule).matched;
                    let new_n = explicit_mod_count(&it);
                    *working_item = it;
                    if !ok {
                        return Ok(ExaltOutcome::BrokeRule);
                    }
                    if new_n <= nmods {
                        return Ok(ExaltOutcome::Done);
                    }
                }
                CopyAfterRoll::Unchanged => {
                    self.drop_held_orb();
                    self.verified_orbs.remove("exalt");
                    self.verify_orb_if_needed("exalt", exalt_pos)?;
                    return Ok(ExaltOutcome::Done);
                }
                CopyAfterRoll::Unreadable => return Err("unreadable after exalt".into()),
            }
        }
    }

    fn run_per_cell_tier<F>(
        &mut self,
        tier: u8,
        points: &[Point],
        stash_ctx: Option<(Point, Point)>,
        on_progress: &mut F,
    ) -> Option<MapBatchResult>
    where
        F: FnMut(MapBatchProgress),
    {
        let total_cells = points.len();
        let mut empty_streak = 0usize;
        let click_settle = self.engine.cfg.post_click_settle_ms.max(45);

        for (idx, cell) in points.iter().copied().enumerate() {
            if self.stopped() {
                return Some(self.result(true, "Stopped by user".into()));
            }

            let item = match self.copy_item_at_mode(cell, false, 1) {
                Ok(Some(it)) => {
                    empty_streak = 0;
                    it
                }
                Ok(None) => {
                    empty_streak += 1;
                    self.maps_skipped += 1;
                    self.emit_progress(on_progress, tier, idx + 1, total_cells, 0, format!(
                            "{} {}/{}: empty/unreadable (streak {}/{})",
                            tier_label(tier),
                            idx + 1,
                            total_cells,
                            empty_streak,
                            EMPTY_TAIL_CUTOFF
                        ));
                    if empty_streak >= EMPTY_TAIL_CUTOFF {
                        self.emit_progress(on_progress, tier, idx + 1, total_cells, 0, format!(
                                "{}: empty tail cutoff reached, moving on",
                                tier_label(tier)
                            ));
                        break;
                    }
                    continue;
                }
                Err(e) => {
                    if self.stopped() {
                        return Some(self.result(true, "Stopped by user".into()));
                    }
                    self.errors += 1;
                    self.emit_progress(on_progress, tier, idx + 1, total_cells, 0, format!(
                            "{} {}/{}: copy error: {}",
                            tier_label(tier),
                            idx + 1,
                            total_cells,
                            e
                        ));
                    continue;
                }
            };

            if !is_map_item(&item) {
                self.maps_skipped += 1;
                self.emit_progress(on_progress, tier, idx + 1, total_cells, 0, format!("{} {}/{}: not a map (skipped)", tier_label(tier), idx + 1, total_cells));
                continue;
            }

            let mut working_item = item;
            self.record_item_snapshot(&working_item);
            if working_item.is_unidentified {
                let Some(wisdom_pos) = self.engine.cfg.wisdom_pos else {
                    self.maps_skipped += 1;
                    self.emit_progress(on_progress, tier, idx + 1, total_cells, 0, format!(
                            "{} {}/{}: unidentified, no Wisdom calibrated (skipped)",
                            tier_label(tier),
                            idx + 1,
                            total_cells
                        ));
                    continue;
                };
                match self.apply_orb_to_cell("wisdom", wisdom_pos, stash_ctx, cell, 45) {
                    Ok(true) => match self.copy_item_at_mode(cell, false, 2) {
                        Ok(Some(it)) => working_item = it,
                        Ok(None) => {
                            self.maps_skipped += 1;
                            self.emit_progress(on_progress, tier, idx + 1, total_cells, 0, format!(
                                    "{} {}/{}: unreadable after Wisdom (skipped)",
                                    tier_label(tier),
                                    idx + 1,
                                    total_cells
                                ));
                            continue;
                        }
                        Err(e) => {
                            if self.stopped() {
                                return Some(self.result(true, "Stopped by user".into()));
                            }
                            self.errors += 1;
                            self.emit_progress(on_progress, tier, idx + 1, total_cells, 0, format!(
                                    "{} {}/{}: copy after Wisdom failed: {}",
                                    tier_label(tier),
                                    idx + 1,
                                    total_cells,
                                    e
                                ));
                            continue;
                        }
                    },
                    Ok(false) => return Some(self.result(true, "Stopped by user".into())),
                    Err(e) => {
                        self.errors += 1;
                        self.emit_progress(on_progress, tier, idx + 1, total_cells, 0, format!(
                                "{} {}/{}: Wisdom failed: {}",
                                tier_label(tier),
                                idx + 1,
                                total_cells,
                                e
                            ));
                        continue;
                    }
                }
            }

            if !is_map_item(&working_item) {
                self.maps_skipped += 1;
                self.emit_progress(on_progress, tier, idx + 1, total_cells, 0, format!("{} {}/{}: not a map (skipped)", tier_label(tier), idx + 1, total_cells));
                continue;
            }
            if working_item.is_corrupted {
                self.maps_skipped += 1;
                self.emit_progress(on_progress, tier, idx + 1, total_cells, 0, format!("{} {}/{}: corrupted (skipped)", tier_label(tier), idx + 1, total_cells));
                continue;
            }

            let mut rolls_on_map = 0usize;
            let mut item_ok = is_good_map(&working_item, &self.engine.cfg.rule);
            let mut roll_err: Option<String> = None;
            let mut not_a_map = false;
            let mut final_good = true;
            let mut exalt_used = 0usize;

            'map_cycle: loop {
                while !item_ok {
                    if self.stopped() {
                        return Some(self.result(true, "Stopped by user".into()));
                    }
                    if !is_map_item(&working_item) {
                        not_a_map = true;
                        break 'map_cycle;
                    }
                    if rolls_on_map >= self.engine.cfg.max_rolls_per_map {
                        break;
                    }
                    if working_item.is_corrupted {
                        roll_err = Some("Item is corrupted (cannot roll)".into());
                        break 'map_cycle;
                    }

                    let prev_raw = working_item.raw_text.clone();
                    let rarity = working_item
                        .rarity
                        .as_deref()
                        .unwrap_or("")
                        .to_ascii_lowercase();
                    let step_res: Result<(bool, &'static str), String> = match self.engine.cfg.currency {
                        CurrencyKind::AlchScour => {
                            if rarity == "normal" {
                                match self.orb_pos("alch") {
                                    Ok(p) => self.apply_orb_to_cell("alch", p, stash_ctx, cell, click_settle).map(|ok| (ok, "alch")),
                                    Err(e) => Err(e),
                                }
                            } else if self.shift_enabled {
                                // PoE mechanic: holding Alt while holding Alch switches to Scour;
                                // releasing Alt switches back to Alch with zero mouse moves.
                                match (self.orb_pos("scour"), self.orb_pos("alch")) {
                                    (Ok(scour_pos), Ok(alch_pos)) => {
                                        let scour_ready = if self.verified_orbs.contains("scour") {
                                            Ok(true)
                                        } else {
                                            if self.held_orb.is_some() {
                                                self.drop_held_orb();
                                            }
                                            self.verify_orb_if_needed("scour", scour_pos)
                                        };
                                        match scour_ready {
                                            Ok(false) => Ok((false, "scour")),
                                            Err(e) => Err(e),
                                            Ok(true) => match self.prepare_orb("alch", alch_pos, stash_ctx) {
                                                Ok(false) => Ok((false, "alch")),
                                                Err(e) => Err(e),
                                                Ok(true) => {
                                                    self.alt_guard.hold();
                                                    let scour_ok = self.apply_prepared_orb(cell, 30);
                                                    self.alt_guard.release();
                                                    match scour_ok {
                                                        Ok(false) => Ok((false, "scour")),
                                                        Err(e) => Err(e),
                                                        Ok(true) => {
                                                            self.consume_orb_stock("scour");
                                                            let alch_res = self
                                                                .apply_prepared_orb(cell, click_settle)
                                                                .map(|ok| (ok, "alch"));
                                                            if matches!(alch_res, Ok((true, _))) {
                                                                self.consume_orb_stock("alch");
                                                            }
                                                            alch_res
                                                        }
                                                    }
                                                }
                                            },
                                        }
                                    }
                                    (Err(e), _) | (_, Err(e)) => Err(e),
                                }
                            } else {
                                match (self.orb_pos("scour"), self.orb_pos("alch")) {
                                    (Ok(scour_pos), Ok(alch_pos)) => {
                                        match self.apply_orb_to_cell("scour", scour_pos, stash_ctx, cell, 35) {
                                            Ok(true) => self
                                                .apply_orb_to_cell("alch", alch_pos, stash_ctx, cell, click_settle)
                                                .map(|ok| (ok, "alch")),
                                            Ok(false) => Ok((false, "scour")),
                                            Err(e) => Err(e),
                                        }
                                    }
                                    (Err(e), _) | (_, Err(e)) => Err(e),
                                }
                            }
                        }
                        CurrencyKind::Chaos => {
                            if rarity == "normal" {
                                match self.orb_pos("alch") {
                                    Ok(p) => self.apply_orb_to_cell("alch", p, stash_ctx, cell, click_settle).map(|ok| (ok, "alch")),
                                    Err(_) => Err("Alch not calibrated (needed for normal map before chaos)".into()),
                                }
                            } else if rarity == "magic" {
                                match (self.orb_pos("scour"), self.orb_pos("alch")) {
                                    (Ok(scour_pos), Ok(alch_pos)) => {
                                        match self.apply_orb_to_cell("scour", scour_pos, stash_ctx, cell, 35) {
                                            Ok(true) => self
                                                .apply_orb_to_cell("alch", alch_pos, stash_ctx, cell, click_settle)
                                                .map(|ok| (ok, "alch")),
                                            Ok(false) => Ok((false, "scour")),
                                            Err(e) => Err(e),
                                        }
                                    }
                                    (Err(_), _) => Err("Scour not calibrated (needed for magic map before chaos)".into()),
                                    (_, Err(e)) => Err(e),
                                }
                            } else {
                                match self.orb_pos("chaos") {
                                    Ok(p) => self.apply_orb_to_cell("chaos", p, stash_ctx, cell, click_settle).map(|ok| (ok, "chaos")),
                                    Err(e) => Err(e),
                                }
                            }
                        }
                        _ => Err("Unsupported map currency (use Chaos or Alch+Scour)".into()),
                    };

                    let used_orb = match step_res {
                        Ok((true, orb)) => {
                            rolls_on_map += 1;
                            self.total_rolls += 1;
                            if !(self.engine.cfg.currency == CurrencyKind::AlchScour
                                && self.shift_enabled
                                && orb == "alch")
                            {
                                *self.orbs_spent.entry(orb).or_insert(0) += 1;
                            }
                            orb
                        }
                        Ok((false, _)) => return Some(self.result(true, "Stopped by user".into())),
                        Err(e) => {
                            roll_err = Some(e);
                            break 'map_cycle;
                        }
                    };

                    match self.copy_after_roll(cell, &prev_raw, false) {
                        Ok(CopyAfterRoll::Changed(it)) => {
                            if !is_map_item(&it) {
                                not_a_map = true;
                                break 'map_cycle;
                            }
                            self.record_item_snapshot(&it);
                            item_ok = is_good_map(&it, &self.engine.cfg.rule);
                            working_item = it;
                            if !item_ok {
                                self.emit_progress(
                                    on_progress,
                                    tier,
                                    idx + 1,
                                    total_cells,
                                    rolls_on_map,
                                    format!(
                                        "{} {}/{}: rolling ({}/{})",
                                        tier_label(tier),
                                        idx + 1,
                                        total_cells,
                                        rolls_on_map,
                                        self.engine.cfg.max_rolls_per_map
                                    ),
                                );
                            }
                        }
                        Ok(CopyAfterRoll::Unchanged) => {
                            // Re-verify currency in case stack ran out mid-batch.
                            self.drop_held_orb();
                            self.verified_orbs.remove(used_orb);
                            if self.engine.cfg.currency == CurrencyKind::AlchScour {
                                self.verified_orbs.remove("scour");
                                if let Ok(scour_pos) = self.orb_pos("scour")
                                    && let Err(e) = self.verify_orb_if_needed("scour", scour_pos)
                                {
                                    roll_err = Some(e);
                                    break 'map_cycle;
                                }
                            }
                            if let Ok(pos) = self.orb_pos(used_orb)
                                && let Err(e) = self.verify_orb_if_needed(used_orb, pos)
                            {
                                roll_err = Some(e);
                                break 'map_cycle;
                            }
                        }
                        Ok(CopyAfterRoll::Unreadable) => {
                            roll_err = Some("unreadable after roll".into());
                            break 'map_cycle;
                        }
                        Err(e) => {
                            if self.stopped() {
                                return Some(self.result(true, "Stopped by user".into()));
                            }
                            roll_err = Some(e);
                            break 'map_cycle;
                        }
                    }
                }

                if !item_ok {
                    break 'map_cycle;
                }

                let rarity = working_item
                    .rarity
                    .as_deref()
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if rarity == "rare" && self.engine.cfg.use_exalt_slam {
                    match self.exalt_slam_cell(cell, stash_ctx, &mut working_item, &mut exalt_used) {
                        Ok(ExaltOutcome::Done) => {}
                        Ok(ExaltOutcome::BrokeRule) => {
                            if rolls_on_map < self.engine.cfg.max_rolls_per_map {
                                item_ok = false;
                                continue 'map_cycle;
                            }
                            final_good = false;
                        }
                        Ok(ExaltOutcome::NotAMap) => {
                            not_a_map = true;
                            break 'map_cycle;
                        }
                        Ok(ExaltOutcome::Stopped) => {
                            return Some(self.result(true, "Stopped by user".into()));
                        }
                        Err(e) => {
                            roll_err = Some(e);
                            break 'map_cycle;
                        }
                    }
                }
                break 'map_cycle;
            }

            if not_a_map {
                self.maps_skipped += 1;
                self.emit_progress(
                    on_progress,
                    tier,
                    idx + 1,
                    total_cells,
                    rolls_on_map,
                    format!("{} {}/{}: not a map (skipped)", tier_label(tier), idx + 1, total_cells),
                );
                continue;
            }

            if let Some(e) = roll_err {
                self.errors += 1;
                self.maps_done += 1;
                self.emit_progress(
                    on_progress,
                    tier,
                    idx + 1,
                    total_cells,
                    rolls_on_map,
                    format!("{} {}/{}: error: {}", tier_label(tier), idx + 1, total_cells, e),
                );
                if let Some(fatal) = self.fatal_err.take() {
                    return Some(self.result(false, fatal));
                }
                if self.max_maps_reached() {
                    return Some(self.result(
                        false,
                        format!(
                            "Done (max maps reached: {}). good={}, bad={}, skipped={}, errors={}",
                            self.engine.cfg.max_maps,
                            self.maps_good,
                            self.maps_bad,
                            self.maps_skipped,
                            self.errors
                        ),
                    ));
                }
                continue;
            }

            self.maps_done += 1;
            if !item_ok {
                self.maps_bad += 1;
                self.emit_progress(
                    on_progress,
                    tier,
                    idx + 1,
                    total_cells,
                    rolls_on_map,
                    format!(
                        "{} {}/{}: BAD (max rolls reached)",
                        tier_label(tier),
                        idx + 1,
                        total_cells
                    ),
                );
            } else if final_good {
                self.maps_good += 1;
                let nmods = explicit_mod_count(&working_item);
                self.emit_progress(
                    on_progress,
                    tier,
                    idx + 1,
                    total_cells,
                    rolls_on_map,
                    format!(
                        "{} {}/{}: GOOD ({} mods, {} rolls, {} exalts)",
                        tier_label(tier),
                        idx + 1,
                        total_cells,
                        nmods,
                        rolls_on_map,
                        exalt_used
                    ),
                );
            } else {
                self.maps_bad += 1;
                self.emit_progress(
                    on_progress,
                    tier,
                    idx + 1,
                    total_cells,
                    rolls_on_map,
                    format!(
                        "{} {}/{}: BAD (broke rule after exalt)",
                        tier_label(tier),
                        idx + 1,
                        total_cells
                    ),
                );
            }

            if self.max_maps_reached() {
                return Some(self.result(
                    false,
                    format!(
                        "Done (max maps reached: {}). good={}, bad={}, skipped={}, errors={}",
                        self.engine.cfg.max_maps,
                        self.maps_good,
                        self.maps_bad,
                        self.maps_skipped,
                        self.errors
                    ),
                ));
            }
        }
        None
    }

    /// Batched pass runner for Stash + AlchScour: sweeps Wisdom, Scour, and Alch across all
    /// active cells in the tier to minimize stash tab switches.
    fn run_stash_alch_scour_tier<F>(
        &mut self,
        tier: u8,
        points: &[Point],
        stash_ctx: (Point, Point),
        on_progress: &mut F,
    ) -> Option<MapBatchResult>
    where
        F: FnMut(MapBatchProgress),
    {
        struct CellState {
            idx: usize,
            cell: Point,
            item: ParsedItem,
            rolls: usize,
            exalts: usize,
            done: bool,
        }

        let total_cells = points.len();
        let max_maps = self.engine.cfg.max_maps;
        let max_rolls = self.engine.cfg.max_rolls_per_map;
        let click_settle = self.engine.cfg.post_click_settle_ms.max(45);

        let mut empty_streak = 0usize;
        let mut unid_cells: Vec<(usize, Point)> = Vec::new();
        let mut active: Vec<CellState> = Vec::new();
        let mut seen_valid = 0usize;

        // Pass 0: Scan tier cells.
        for (idx, cell) in points.iter().copied().enumerate() {
            if self.stopped() {
                return Some(self.result(true, "Stopped by user".into()));
            }
            if max_maps > 0 && seen_valid >= max_maps {
                break;
            }
            match self.copy_item_at_mode(cell, false, 1) {
                Ok(Some(it)) => {
                    empty_streak = 0;
                    if !is_map_item(&it) {
                        self.maps_skipped += 1;
                        continue;
                    }
                    if it.is_unidentified {
                        unid_cells.push((idx, cell));
                        seen_valid += 1;
                        continue;
                    }
                    if it.is_corrupted {
                        self.maps_skipped += 1;
                        continue;
                    }
                    seen_valid += 1;
                    active.push(CellState {
                        idx,
                        cell,
                        item: it,
                        rolls: 0,
                        exalts: 0,
                        done: false,
                    });
                }
                Ok(None) => {
                    empty_streak += 1;
                    self.maps_skipped += 1;
                    if empty_streak >= EMPTY_TAIL_CUTOFF {
                        self.emit_progress(on_progress, tier, idx + 1, total_cells, 0, format!(
                                "{}: empty tail cutoff reached, moving on",
                                tier_label(tier)
                            ));
                        break;
                    }
                }
                Err(e) => {
                    if self.stopped() {
                        return Some(self.result(true, "Stopped by user".into()));
                    }
                    self.errors += 1;
                    self.emit_progress(on_progress, tier, idx + 1, total_cells, 0, format!(
                            "{} {}/{}: copy error: {}",
                            tier_label(tier),
                            idx + 1,
                            total_cells,
                            e
                        ));
                }
            }
        }

        // Pass 1: Batch Wisdom on unidentified maps.
        if !unid_cells.is_empty() {
            if let Some(wisdom_pos) = self.engine.cfg.wisdom_pos {
                match self.prepare_orb("wisdom", wisdom_pos, Some(stash_ctx)) {
                    Ok(true) => {
                        for &(_, cell) in &unid_cells {
                            match self.apply_prepared_orb(cell, 30) {
                                Ok(true) => {}
                                Ok(false) => return Some(self.result(true, "Stopped by user".into())),
                                Err(e) => {
                                    self.errors += 1;
                                    self.emit_progress(on_progress, tier, 0, total_cells, 0, format!("{}: Wisdom failed: {}", tier_label(tier), e));
                                    break;
                                }
                            }
                        }
                        self.drop_held_orb();
                        for (idx, cell) in unid_cells {
                            match self.copy_item_at_mode(cell, false, 2) {
                                Ok(Some(it)) if is_map_item(&it) && !it.is_corrupted => {
                                    active.push(CellState {
                                        idx,
                                        cell,
                                        item: it,
                                        rolls: 0,
                                        exalts: 0,
                                        done: false,
                                    });
                                }
                                Ok(_) => self.maps_skipped += 1,
                                Err(e) => {
                                    if self.stopped() {
                                        return Some(self.result(true, "Stopped by user".into()));
                                    }
                                    self.errors += 1;
                                    self.emit_progress(on_progress, tier, idx + 1, total_cells, 0, format!(
                                            "{} {}/{}: copy after Wisdom failed: {}",
                                            tier_label(tier),
                                            idx + 1,
                                            total_cells,
                                            e
                                        ));
                                }
                            }
                        }
                    }
                    Ok(false) => return Some(self.result(true, "Stopped by user".into())),
                    Err(e) => {
                        self.errors += 1;
                        self.emit_progress(on_progress, tier, 0, total_cells, 0, format!("{}: Wisdom failed: {}", tier_label(tier), e));
                    }
                }
            } else {
                self.maps_skipped += unid_cells.len();
            }
        }

        // Evaluate already-good maps (and Exalt slam if enabled).
        for entry in &mut active {
            if is_good_map(&entry.item, &self.engine.cfg.rule) {
                let rarity = entry.item.rarity.as_deref().unwrap_or("").to_ascii_lowercase();
                if rarity == "rare" && self.engine.cfg.use_exalt_slam {
                    match self.exalt_slam_cell(
                        entry.cell,
                        Some(stash_ctx),
                        &mut entry.item,
                        &mut entry.exalts,
                    ) {
                        Ok(ExaltOutcome::Done) => {
                            entry.done = true;
                            self.maps_done += 1;
                            self.maps_good += 1;
                        }
                        Ok(ExaltOutcome::BrokeRule) => {
                            if entry.rolls >= max_rolls {
                                entry.done = true;
                                self.maps_done += 1;
                                self.maps_bad += 1;
                            }
                        }
                        Ok(ExaltOutcome::NotAMap) => {
                            entry.done = true;
                            self.maps_skipped += 1;
                        }
                        Ok(ExaltOutcome::Stopped) => {
                            return Some(self.result(true, "Stopped by user".into()));
                        }
                        Err(e) => {
                            entry.done = true;
                            self.errors += 1;
                            self.maps_done += 1;
                            self.emit_progress(on_progress, tier, entry.idx + 1, total_cells, entry.rolls, format!(
                                    "{} {}/{}: error: {}",
                                    tier_label(tier),
                                    entry.idx + 1,
                                    total_cells,
                                    e
                                ));
                        }
                    }
                } else {
                    entry.done = true;
                    self.maps_done += 1;
                    self.maps_good += 1;
                }
                if entry.done && self.max_maps_reached() {
                    return Some(self.result(
                        false,
                        format!(
                            "Done (max maps reached: {}). good={}, bad={}, skipped={}, errors={}",
                            max_maps, self.maps_good, self.maps_bad, self.maps_skipped, self.errors
                        ),
                    ));
                }
            }
        }

        // Pass 2+: Alternate Scour pass -> Alch pass -> Evaluate pass until all active maps finish.
        loop {
            if self.stopped() {
                return Some(self.result(true, "Stopped by user".into()));
            }
            let pending_indices: Vec<usize> = active
                .iter()
                .enumerate()
                .filter(|(_, e)| !e.done && e.rolls < max_rolls)
                .map(|(i, _)| i)
                .collect();
            if pending_indices.is_empty() {
                break;
            }

            let scour_pos = match self.orb_pos("scour") {
                Ok(p) => p,
                Err(e) => return Some(self.result(false, e)),
            };
            let alch_pos = match self.orb_pos("alch") {
                Ok(p) => p,
                Err(e) => return Some(self.result(false, e)),
            };

            let to_scour: Vec<usize> = pending_indices
                .iter()
                .copied()
                .filter(|&i| {
                    active[i]
                        .item
                        .rarity
                        .as_deref()
                        .unwrap_or("")
                        .to_ascii_lowercase()
                        != "normal"
                })
                .collect();

            if !to_scour.is_empty() {
                match self.prepare_orb("scour", scour_pos, Some(stash_ctx)) {
                    Ok(true) => {}
                    Ok(false) => return Some(self.result(true, "Stopped by user".into())),
                    Err(e) => return Some(self.result(false, e)),
                }
                for &i in &to_scour {
                    match self.apply_prepared_orb(active[i].cell, 30) {
                        Ok(true) => {}
                        Ok(false) => return Some(self.result(true, "Stopped by user".into())),
                        Err(e) => return Some(self.result(false, e)),
                    }
                }
            }

            match self.prepare_orb("alch", alch_pos, Some(stash_ctx)) {
                Ok(true) => {}
                Ok(false) => return Some(self.result(true, "Stopped by user".into())),
                Err(e) => return Some(self.result(false, e)),
            }
            for &i in &pending_indices {
                match self.apply_prepared_orb(active[i].cell, click_settle) {
                    Ok(true) => {
                        active[i].rolls += 1;
                        self.total_rolls += 1;
                    }
                    Ok(false) => return Some(self.result(true, "Stopped by user".into())),
                    Err(e) => return Some(self.result(false, e)),
                }
            }
            self.drop_held_orb();

            let mut need_exalt: Vec<usize> = Vec::new();
            for &i in &pending_indices {
                let prev_raw = active[i].item.raw_text.clone();
                match self.copy_after_roll(active[i].cell, &prev_raw, false) {
                    Ok(CopyAfterRoll::Changed(it)) => {
                        if !is_map_item(&it) {
                            active[i].done = true;
                            self.maps_skipped += 1;
                            continue;
                        }
                        let good = is_good_map(&it, &self.engine.cfg.rule);
                        active[i].item = it;
                        if good {
                            let rarity = active[i]
                                .item
                                .rarity
                                .as_deref()
                                .unwrap_or("")
                                .to_ascii_lowercase();
                            if rarity == "rare" && self.engine.cfg.use_exalt_slam {
                                need_exalt.push(i);
                            } else {
                                active[i].done = true;
                                self.maps_done += 1;
                                self.maps_good += 1;
                                let nmods = explicit_mod_count(&active[i].item);
                                self.emit_progress(on_progress, tier, active[i].idx + 1, total_cells, active[i].rolls, format!(
                                        "{} {}/{}: GOOD ({} mods, {} rolls, {} exalts)",
                                        tier_label(tier),
                                        active[i].idx + 1,
                                        total_cells,
                                        nmods,
                                        active[i].rolls,
                                        active[i].exalts
                                    ));
                            }
                        } else if active[i].rolls >= max_rolls {
                            active[i].done = true;
                            self.maps_done += 1;
                            self.maps_bad += 1;
                            self.emit_progress(on_progress, tier, active[i].idx + 1, total_cells, active[i].rolls, format!(
                                    "{} {}/{}: BAD (max rolls reached)",
                                    tier_label(tier),
                                    active[i].idx + 1,
                                    total_cells
                                ));
                        }
                    }
                    Ok(CopyAfterRoll::Unchanged) => {
                        self.verified_orbs.remove("alch");
                        if let Err(e) = self.prepare_orb("alch", alch_pos, Some(stash_ctx)) {
                            return Some(self.result(false, e));
                        }
                        self.drop_held_orb();
                    }
                    Ok(CopyAfterRoll::Unreadable) => {
                        active[i].done = true;
                        self.errors += 1;
                        self.maps_done += 1;
                    }
                    Err(e) => {
                        if self.stopped() {
                            return Some(self.result(true, "Stopped by user".into()));
                        }
                        active[i].done = true;
                        self.errors += 1;
                        self.maps_done += 1;
                        self.emit_progress(on_progress, tier, active[i].idx + 1, total_cells, active[i].rolls, format!(
                                "{} {}/{}: error: {}",
                                tier_label(tier),
                                active[i].idx + 1,
                                total_cells,
                                e
                            ));
                    }
                }
                if self.max_maps_reached() {
                    return Some(self.result(
                        false,
                        format!(
                            "Done (max maps reached: {}). good={}, bad={}, skipped={}, errors={}",
                            max_maps, self.maps_good, self.maps_bad, self.maps_skipped, self.errors
                        ),
                    ));
                }
            }

            for i in need_exalt {
                let mut item_clone = active[i].item.clone();
                let mut exalts = active[i].exalts;
                let res = self.exalt_slam_cell(
                    active[i].cell,
                    Some(stash_ctx),
                    &mut item_clone,
                    &mut exalts,
                );
                active[i].item = item_clone;
                active[i].exalts = exalts;
                match res {
                    Ok(ExaltOutcome::Done) => {
                        active[i].done = true;
                        self.maps_done += 1;
                        self.maps_good += 1;
                        let nmods = explicit_mod_count(&active[i].item);
                        self.emit_progress(on_progress, tier, active[i].idx + 1, total_cells, active[i].rolls, format!(
                                "{} {}/{}: GOOD ({} mods, {} rolls, {} exalts)",
                                tier_label(tier),
                                active[i].idx + 1,
                                total_cells,
                                nmods,
                                active[i].rolls,
                                active[i].exalts
                            ));
                    }
                    Ok(ExaltOutcome::BrokeRule) => {
                        if active[i].rolls >= max_rolls {
                            active[i].done = true;
                            self.maps_done += 1;
                            self.maps_bad += 1;
                            self.emit_progress(on_progress, tier, active[i].idx + 1, total_cells, active[i].rolls, format!(
                                    "{} {}/{}: BAD (broke rule after exalt)",
                                    tier_label(tier),
                                    active[i].idx + 1,
                                    total_cells
                                ));
                        }
                    }
                    Ok(ExaltOutcome::NotAMap) => {
                        active[i].done = true;
                        self.maps_skipped += 1;
                    }
                    Ok(ExaltOutcome::Stopped) => {
                        return Some(self.result(true, "Stopped by user".into()));
                    }
                    Err(e) => {
                        active[i].done = true;
                        self.errors += 1;
                        self.maps_done += 1;
                        self.emit_progress(on_progress, tier, active[i].idx + 1, total_cells, active[i].rolls, format!(
                                "{} {}/{}: error: {}",
                                tier_label(tier),
                                active[i].idx + 1,
                                total_cells,
                                e
                            ));
                    }
                }
                if self.max_maps_reached() {
                    return Some(self.result(
                        false,
                        format!(
                            "Done (max maps reached: {}). good={}, bad={}, skipped={}, errors={}",
                            max_maps, self.maps_good, self.maps_bad, self.maps_skipped, self.errors
                        ),
                    ));
                }
            }
        }
        None
    }
}

impl Drop for BatchRunner<'_> {
    fn drop(&mut self) {
        self.drop_held_orb();
    }
}

enum ExaltOutcome {
    Done,
    BrokeRule,
    NotAMap,
    Stopped,
}

pub struct MapBatchEngine<'a> {
    pub hypr: &'a dyn HyprLike,
    pub vinput: &'a dyn VirtualInputLike,
    pub clipboard: &'a dyn ClipboardLike,
    pub profile: &'a CoordProfile,
    pub cfg: &'a MapBatchConfig,
}

impl<'a> MapBatchEngine<'a> {
    pub fn run<F>(&self, stop: &AtomicBool, mut on_progress: F) -> MapBatchResult
    where
        F: FnMut(MapBatchProgress),
    {
        let mut runner = BatchRunner::new(self, stop);

        let mut work: Vec<(u8, Vec<Point>, Option<(Point, Point)>)> = Vec::new();
        match self.cfg.source {
            MapSource::Stash => {
                let maps_tab = match self.profile.stash_tabs.get("maps") {
                    Some(e) => e.pos,
                    None => {
                        return runner.result(
                            false,
                            "Maps stash tab not calibrated (capture 'Maps Tab' in Calibration)".into(),
                        );
                    }
                };
                let (tl, tr, bl) = match (
                    self.profile.map_grid_tl,
                    self.profile.map_grid_tr,
                    self.profile.map_grid_bl,
                ) {
                    (Some(a), Some(b), Some(c)) => (a, b, c),
                    _ => {
                        return runner.result(
                            false,
                            "Map grid not calibrated (capture 3 grid corners)".into(),
                        );
                    }
                };
                let points = map_grid_points(tl, tr, bl, MAP_GRID_COLS, MAP_GRID_ROWS);
                if self.cfg.selected_tiers.is_empty() {
                    return runner.result(false, "No tiers selected".into());
                }
                for tier in &self.cfg.selected_tiers {
                    let tier_pos = match self.profile.map_tier_button(*tier) {
                        Some(p) => p,
                        None => {
                            return runner.result(
                                false,
                                format!("Tier T{} button not calibrated", tier),
                            );
                        }
                    };
                    work.push((*tier, points.clone(), Some((maps_tab, tier_pos))));
                }
            }
            MapSource::Inventory => {
                let (tl, tr, bl) = match (
                    self.profile.inv_grid_tl,
                    self.profile.inv_grid_tr,
                    self.profile.inv_grid_bl,
                ) {
                    (Some(a), Some(b), Some(c)) => (a, b, c),
                    _ => {
                        return runner.result(
                            false,
                            "Inventory grid not calibrated (capture 3 inventory grid corners)".into(),
                        );
                    }
                };
                let points = map_grid_points(
                    tl,
                    tr,
                    bl,
                    crate::config::INV_GRID_COLS,
                    crate::config::INV_GRID_ROWS,
                );
                work.push((0, points, None));
            }
        }

        for (tier, points, stash_ctx) in work {
            if runner.stopped() {
                return runner.result(true, "Stopped by user".into());
            }
            if let Some((maps_tab, tier_pos)) = stash_ctx
                && let Err(e) = runner.ensure_maps_context(maps_tab, tier_pos)
            {
                return runner.result(runner.stopped(), e);
            }

            let early = match (self.cfg.source, self.cfg.currency, self.cfg.shift_click) {
                (MapSource::Stash, CurrencyKind::AlchScour, false) => runner
                    .run_stash_alch_scour_tier(
                        tier,
                        &points,
                        stash_ctx.unwrap(),
                        &mut on_progress,
                    ),
                _ => runner.run_per_cell_tier(tier, &points, stash_ctx, &mut on_progress),
            };
            runner.drop_held_orb();
            if let Some(res) = early {
                return res;
            }
        }

        runner.result(
            false,
            format!(
                "Done. good={}, bad={}, skipped={}, errors={}",
                runner.maps_good, runner.maps_bad, runner.maps_skipped, runner.errors
            ),
        )
    }
}
