//! Bulk map crafting over a special PoE Map Stash Tab (tiered, 12x6 per subtab).
//! MVP scope: selected T1-T16 tiers, currently open base-subtab per tier.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::clipboard::ClipboardLike;
use crate::config::{CoordProfile, MAP_GRID_COLS, MAP_GRID_ROWS, OrbVerifyError, StashNavigator};
use crate::hypr::{HyprLike, Point};
use crate::matcher::{MatchRule, evaluate};
use crate::parser::{CurrencyKind, parse_item};
use crate::uinput::VirtualInputLike;
use std::io::Write as _;

fn mlog(msg: &str) {
    eprintln!("[map-batch] {msg}");
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open("/tmp/poe-craft-map.log") {
        let _ = writeln!(f, "{}", msg);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MapSource {
    Stash,
    Inventory,
}

impl MapSource {
    pub fn parse(s: &str) -> Self {
        if s.eq_ignore_ascii_case("inventory") { Self::Inventory } else { Self::Stash }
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
    pub rule: MatchRule,
    pub currency: CurrencyKind, // Chaos or AlchScour
    pub source: MapSource,
    pub selected_tiers: Vec<u8>,
    pub wisdom_pos: Option<Point>,
    pub exalt_pos: Option<Point>,
    pub use_exalt_slam: bool,
}

#[derive(Debug, Clone)]
pub struct MapBatchProgress {
    pub tier: u8,
    pub cell_index: usize,
    pub cell_total: usize,
    pub maps_done: usize,
    pub maps_good: usize,
    pub maps_bad: usize,
    pub maps_skipped: usize,
    pub rolls_on_map: usize,
    pub message: String,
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
    if cols == 0 || rows == 0 { return out; }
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
            out.push(Point { x: x.round() as i32, y: y.round() as i32 });
        }
    }
    out
}

fn is_map_item(item: &crate::parser::ParsedItem) -> bool {
    // Conservative: PoE map tooltips include "Map Tier:" or class/name hints.
    let raw = item.raw_text.to_ascii_lowercase();
    if raw.contains("map tier:") { return true; }
    if raw.contains("item class: maps") { return true; }
    if raw.contains("item class: map") { return true; }
    let name = item.name().to_ascii_lowercase();
    name.ends_with(" map") || name.contains(" map\n")
}

fn tier_label(tier: u8) -> String {
    if tier == 0 { "Inv".to_string() } else { format!("T{}", tier) }
}

fn explicit_mod_count(item: &crate::parser::ParsedItem) -> usize {
    if item.is_advanced && !item.mods.is_empty() {
        item.mods.len()
    } else {
        item.explicit_lines.iter().filter(|l| !l.trim().is_empty()).count()
    }
}

pub struct MapBatchEngine<'a> {
    pub hypr: &'a dyn HyprLike,
    pub vinput: &'a dyn VirtualInputLike,
    pub clipboard: &'a dyn ClipboardLike,
    pub profile: &'a CoordProfile,
    pub cfg: &'a MapBatchConfig,
}

impl<'a> MapBatchEngine<'a> {
    fn move_and_hover(&self, pt: Point, stop: &AtomicBool) -> Result<bool, String> {
        self.hypr.move_cursor(pt).map_err(|e| e.to_string())?;
        // Critical: real uinput motion event so PoE registers hover/tooltip (warp alone is not enough).
        self.vinput.micro_nudge();
        std::thread::sleep(Duration::from_millis(self.cfg.hover_settle_ms.max(40)));
        Ok(stop.load(Ordering::Relaxed))
    }

    pub fn run<F>(&self, stop: &AtomicBool, mut on_progress: F) -> MapBatchResult
    where
        F: FnMut(MapBatchProgress),
    {
        let mut maps_done = 0usize;
        let mut maps_good = 0usize;
        let mut maps_bad = 0usize;
        let mut maps_skipped = 0usize;
        let mut errors = 0usize;

        let is_good = |it: &crate::parser::ParsedItem| {
            let rarity = it.rarity.as_deref().unwrap_or("").to_ascii_lowercase();
            if rarity == "normal" || rarity == "magic" { return false; } // must be rolled to rare
            evaluate(it, &self.cfg.rule).matched
        };

        let mut work: Vec<(u8, Vec<Point>, Option<(Point, Point)>)> = Vec::new(); // (label_tier, points, stash_ctx)
        match self.cfg.source {
            MapSource::Stash => {
                let maps_tab = match self.profile.stash_tabs.get("maps") {
                    Some(e) => e.pos,
                    None => return MapBatchResult { stopped: false, message: "Maps stash tab not calibrated (capture 'Maps Tab' in Calibration)".into(), maps_done, maps_good, maps_bad, maps_skipped, errors },
                };
                let (tl, tr, bl) = match (self.profile.map_grid_tl, self.profile.map_grid_tr, self.profile.map_grid_bl) {
                    (Some(a), Some(b), Some(c)) => (a,b,c),
                    _ => return MapBatchResult { stopped: false, message: "Map grid not calibrated (capture 3 grid corners)".into(), maps_done, maps_good, maps_bad, maps_skipped, errors },
                };
                let points = map_grid_points(tl, tr, bl, MAP_GRID_COLS, MAP_GRID_ROWS);
                if self.cfg.selected_tiers.is_empty() {
                    return MapBatchResult { stopped: false, message: "No tiers selected".into(), maps_done, maps_good, maps_bad, maps_skipped, errors };
                }
                for tier in &self.cfg.selected_tiers {
                    let tier_pos = match self.profile.map_tier_button(*tier) {
                        Some(p) => p,
                        None => return MapBatchResult { stopped: false, message: format!("Tier T{} button not calibrated", tier), maps_done, maps_good, maps_bad, maps_skipped, errors },
                    };
                    work.push((*tier, points.clone(), Some((maps_tab, tier_pos))));
                }
            }
            MapSource::Inventory => {
                let (tl, tr, bl) = match (self.profile.inv_grid_tl, self.profile.inv_grid_tr, self.profile.inv_grid_bl) {
                    (Some(a), Some(b), Some(c)) => (a,b,c),
                    _ => return MapBatchResult { stopped: false, message: "Inventory grid not calibrated (capture 3 inventory grid corners)".into(), maps_done, maps_good, maps_bad, maps_skipped, errors },
                };
                let points = map_grid_points(tl, tr, bl, crate::config::INV_GRID_COLS, crate::config::INV_GRID_ROWS);
                work.push((0, points, None));
            }
        }

        let mut nav = StashNavigator::new(self.cfg.delay_ms, self.cfg.post_click_settle_ms, true);

        for (tier, points, stash_ctx) in work {
            if stop.load(Ordering::Relaxed) {
                return MapBatchResult { stopped: true, message: "Stopped by user".into(), maps_done, maps_good, maps_bad, maps_skipped, errors };
            }
            if let Some((maps_tab, tier_pos)) = stash_ctx {
                if let Err(e) = self.ensure_maps_context(maps_tab, tier_pos, stop) {
                    return MapBatchResult { stopped: stop.load(Ordering::Relaxed), message: e, maps_done, maps_good, maps_bad, maps_skipped, errors };
                }
                nav.reset();
            }

            let total_cells = points.len();
            let mut empty_streak: usize = 0;
            const EMPTY_TAIL_CUTOFF: usize = 4;

            for (idx, cell) in points.iter().copied().enumerate() {
                if stop.load(Ordering::Relaxed) {
                    return MapBatchResult { stopped: true, message: "Stopped by user".into(), maps_done, maps_good, maps_bad, maps_skipped, errors };
                }

                let item = match self.copy_item_at(cell, stop) {
                    Ok(Some(it)) => { empty_streak = 0; it }
                    Ok(None) => {
                        empty_streak += 1;
                        maps_skipped += 1;
                        on_progress(MapBatchProgress { tier, cell_index: idx+1, cell_total: total_cells, maps_done, maps_good, maps_bad, maps_skipped, rolls_on_map: 0, message: format!("{} {}/{}: empty/unreadable (streak {}/{})", tier_label(tier), idx+1, total_cells, empty_streak, EMPTY_TAIL_CUTOFF) });
                        if empty_streak >= EMPTY_TAIL_CUTOFF {
                            on_progress(MapBatchProgress { tier, cell_index: idx+1, cell_total: total_cells, maps_done, maps_good, maps_bad, maps_skipped, rolls_on_map: 0, message: format!("{}: empty tail cutoff reached, moving on", tier_label(tier)) });
                            break;
                        }
                        continue;
                    }
                    Err(e) => {
                        if stop.load(Ordering::Relaxed) {
                            return MapBatchResult { stopped: true, message: "Stopped by user".into(), maps_done, maps_good, maps_bad, maps_skipped, errors };
                        }
                        errors += 1;
                        on_progress(MapBatchProgress { tier, cell_index: idx+1, cell_total: total_cells, maps_done, maps_good, maps_bad, maps_skipped, rolls_on_map: 0, message: format!("{} {}/{}: copy error: {}", tier_label(tier), idx+1, total_cells, e) });
                        continue;
                    }
                };

                if !is_map_item(&item) {
                    empty_streak = 0;
                    maps_skipped += 1;
                    on_progress(MapBatchProgress { tier, cell_index: idx+1, cell_total: total_cells, maps_done, maps_good, maps_bad, maps_skipped, rolls_on_map: 0, message: format!("{} {}/{}: not a map (skipped)", tier_label(tier), idx+1, total_cells) });
                    continue;
                }

                let mut working_item = item;
                if working_item.is_unidentified {
                    let Some(wisdom_pos) = self.cfg.wisdom_pos else {
                        maps_skipped += 1;
                        on_progress(MapBatchProgress { tier, cell_index: idx+1, cell_total: total_cells, maps_done, maps_good, maps_bad, maps_skipped, rolls_on_map: 0, message: format!("{} {}/{}: unidentified, no Wisdom calibrated (skipped)", tier_label(tier), idx+1, total_cells) });
                        continue;
                    };
                    match self.apply_orb_to_cell(&mut nav, "wisdom", wisdom_pos, stash_ctx, cell, stop) {
                        Ok(ApplyOutcome::Applied) => {
                            if let Some((maps_tab, tier_pos)) = stash_ctx {
                                if let Err(e) = self.ensure_maps_context(maps_tab, tier_pos, stop) { return MapBatchResult { stopped: stop.load(Ordering::Relaxed), message: e, maps_done, maps_good, maps_bad, maps_skipped, errors }; }
                                nav.reset();
                            }
                            match self.copy_item_at(cell, stop) {
                                Ok(Some(it)) => working_item = it,
                                Ok(None) => { maps_skipped += 1; on_progress(MapBatchProgress { tier, cell_index: idx+1, cell_total: total_cells, maps_done, maps_good, maps_bad, maps_skipped, rolls_on_map: 0, message: format!("{} {}/{}: unreadable after Wisdom (skipped)", tier_label(tier), idx+1, total_cells) }); continue; }
                                Err(e) => { if stop.load(Ordering::Relaxed) { return MapBatchResult { stopped:true, message:"Stopped by user".into(), maps_done,maps_good,maps_bad,maps_skipped,errors }; } errors+=1; on_progress(MapBatchProgress { tier, cell_index: idx+1, cell_total: total_cells, maps_done, maps_good, maps_bad, maps_skipped, rolls_on_map: 0, message: format!("{} {}/{}: copy after Wisdom failed: {}", tier_label(tier), idx+1, total_cells, e) }); continue; }
                            }
                        }
                        Ok(ApplyOutcome::Stopped) => return MapBatchResult { stopped: true, message: "Stopped by user".into(), maps_done, maps_good, maps_bad, maps_skipped, errors },
                        Err(e) => { errors += 1; on_progress(MapBatchProgress { tier, cell_index: idx+1, cell_total: total_cells, maps_done, maps_good, maps_bad, maps_skipped, rolls_on_map: 0, message: format!("{} {}/{}: Wisdom failed: {}", tier_label(tier), idx+1, total_cells, e) }); continue; }
                    }
                }

                if !is_map_item(&working_item) {
                    maps_skipped += 1;
                    on_progress(MapBatchProgress { tier, cell_index: idx+1, cell_total: total_cells, maps_done, maps_good, maps_bad, maps_skipped, rolls_on_map: 0, message: format!("{} {}/{}: not a map (skipped)", tier_label(tier), idx+1, total_cells) });
                    continue;
                }
                if working_item.is_corrupted {
                    maps_skipped += 1;
                    on_progress(MapBatchProgress { tier, cell_index: idx+1, cell_total: total_cells, maps_done, maps_good, maps_bad, maps_skipped, rolls_on_map: 0, message: format!("{} {}/{}: corrupted (skipped)", tier_label(tier), idx+1, total_cells) });
                    continue;
                }

                let mut rolls_on_map = 0usize;
                let mut item_ok = is_good(&working_item);
                let mut roll_err: Option<String> = None;
                let mut not_a_map = false;
                let mut final_good = true;
                let mut exalt_used = 0usize;

                'map_cycle: loop {
                    while !item_ok {
                        if stop.load(Ordering::Relaxed) { return MapBatchResult { stopped:true, message:"Stopped by user".into(), maps_done, maps_good, maps_bad, maps_skipped, errors }; }
                        if !is_map_item(&working_item) { not_a_map = true; break 'map_cycle; }
                        if rolls_on_map >= self.cfg.max_rolls_per_map { break; }
                        if working_item.is_corrupted { roll_err = Some("Item is corrupted (cannot roll)".into()); break 'map_cycle; }

                        let rarity = working_item.rarity.as_deref().unwrap_or("").to_ascii_lowercase();
                        let step_result = match self.cfg.currency {
                            CurrencyKind::AlchScour => {
                                if rarity == "normal" {
                                    let alch_pos = match self.profile.currencies.get("alch").copied() { Some(p)=>p, None=>{ roll_err=Some("Alch not calibrated".into()); break 'map_cycle; } };
                                    self.apply_orb_to_cell(&mut nav, "alch", alch_pos, stash_ctx, cell, stop)
                                } else {
                                    let scour_pos = match self.profile.currencies.get("scour").copied() { Some(p)=>p, None=>{ roll_err=Some("Scour not calibrated".into()); break 'map_cycle; } };
                                    match self.apply_orb_to_cell(&mut nav, "scour", scour_pos, stash_ctx, cell, stop) {
                                        Ok(ApplyOutcome::Applied) => {
                                            let alch_pos = match self.profile.currencies.get("alch").copied() { Some(p)=>p, None=>{ roll_err=Some("Alch not calibrated".into()); break 'map_cycle; } };
                                            self.apply_orb_to_cell(&mut nav, "alch", alch_pos, stash_ctx, cell, stop)
                                        }
                                        other => other,
                                    }
                                }
                            }
                            CurrencyKind::Chaos => {
                                if rarity == "normal" {
                                    let alch_pos = match self.profile.currencies.get("alch").copied() { Some(p)=>p, None=>{ roll_err=Some("Alch not calibrated (needed for normal map before chaos)".into()); break 'map_cycle; } };
                                    self.apply_orb_to_cell(&mut nav, "alch", alch_pos, stash_ctx, cell, stop)
                                } else if rarity == "magic" {
                                    let scour_pos = match self.profile.currencies.get("scour").copied() { Some(p)=>p, None=>{ roll_err=Some("Scour not calibrated (needed for magic map before chaos)".into()); break 'map_cycle; } };
                                    match self.apply_orb_to_cell(&mut nav, "scour", scour_pos, stash_ctx, cell, stop) {
                                        Ok(ApplyOutcome::Applied) => {
                                            let alch_pos = match self.profile.currencies.get("alch").copied() { Some(p)=>p, None=>{ roll_err=Some("Alch not calibrated".into()); break 'map_cycle; } };
                                            self.apply_orb_to_cell(&mut nav, "alch", alch_pos, stash_ctx, cell, stop)
                                        }
                                        other => other,
                                    }
                                } else {
                                    let chaos_pos = match self.profile.currencies.get("chaos").copied() { Some(p)=>p, None=>{ roll_err=Some("Chaos not calibrated".into()); break 'map_cycle; } };
                                    self.apply_orb_to_cell(&mut nav, "chaos", chaos_pos, stash_ctx, cell, stop)
                                }
                            }
                            _ => { roll_err = Some("Unsupported map currency (use Chaos or Alch+Scour)".into()); break 'map_cycle; }
                        };

                        match step_result {
                            Ok(ApplyOutcome::Applied) => { rolls_on_map += 1; }
                            Ok(ApplyOutcome::Stopped) => return MapBatchResult { stopped:true, message:"Stopped by user".into(), maps_done, maps_good, maps_bad, maps_skipped, errors },
                            Err(e) => { roll_err = Some(e); break 'map_cycle; }
                        }

                        match self.copy_item_at(cell, stop) {
                            Ok(Some(it)) => {
                                if !is_map_item(&it) { not_a_map = true; break 'map_cycle; }
                                item_ok = is_good(&it);
                                working_item = it;
                            }
                            Ok(None) => { roll_err = Some("unreadable after roll".into()); break 'map_cycle; }
                            Err(e) => { if stop.load(Ordering::Relaxed) { return MapBatchResult { stopped:true, message:"Stopped by user".into(), maps_done,maps_good,maps_bad,maps_skipped,errors }; } roll_err = Some(e); break 'map_cycle; }
                        }
                    }

                    if !item_ok {
                        break 'map_cycle;
                    }

                    let rarity = working_item.rarity.as_deref().unwrap_or("").to_ascii_lowercase();
                    if rarity == "rare" && self.cfg.use_exalt_slam {
                        let Some(exalt_pos) = self.cfg.exalt_pos else {
                            roll_err = Some("Exalt not calibrated".into());
                            break 'map_cycle;
                        };
                        if !working_item.is_advanced {
                            match self.copy_item_at_mode(cell, true, stop) {
                                Ok(Some(adv_it)) => {
                                    if !is_map_item(&adv_it) { not_a_map = true; break 'map_cycle; }
                                    working_item = adv_it;
                                }
                                Ok(None) => { roll_err = Some("unreadable before exalt".into()); break 'map_cycle; }
                                Err(e) => {
                                    if stop.load(Ordering::Relaxed) { return MapBatchResult { stopped:true, message:"Stopped by user".into(), maps_done,maps_good,maps_bad,maps_skipped,errors }; }
                                    roll_err = Some(format!("copy before exalt failed: {e}"));
                                    break 'map_cycle;
                                }
                            }
                        }
                        let mut reroll_after_exalt = false;
                        loop {
                            if stop.load(Ordering::Relaxed) { return MapBatchResult { stopped:true, message:"Stopped by user".into(), maps_done, maps_good, maps_bad, maps_skipped, errors }; }
                            let nmods = explicit_mod_count(&working_item);
                            if nmods >= 6 { break; }
                            if exalt_used >= 6 { break; } // safety
                            match self.apply_orb_to_cell(&mut nav, "exalt", exalt_pos, stash_ctx, cell, stop) {
                                Ok(ApplyOutcome::Applied) => { exalt_used += 1; }
                                Ok(ApplyOutcome::Stopped) => return MapBatchResult { stopped:true, message:"Stopped by user".into(), maps_done, maps_good, maps_bad, maps_skipped, errors },
                                Err(e) => { roll_err = Some(format!("exalt failed: {e}")); break 'map_cycle; }
                            }
                            match self.copy_item_at_mode(cell, true, stop) {
                                Ok(Some(it)) => {
                                    if !is_map_item(&it) { not_a_map = true; break 'map_cycle; }
                                    let ok = evaluate(&it, &self.cfg.rule).matched;
                                    let new_n = explicit_mod_count(&it);
                                    working_item = it;
                                    if !ok {
                                        if rolls_on_map < self.cfg.max_rolls_per_map {
                                            item_ok = false;
                                            reroll_after_exalt = true;
                                        } else {
                                            final_good = false;
                                        }
                                        break;
                                    }
                                    if new_n <= nmods { break; } // no progress safeguard
                                }
                                Ok(None) => { roll_err = Some("unreadable after exalt".into()); break 'map_cycle; }
                                Err(e) => {
                                    if stop.load(Ordering::Relaxed) { return MapBatchResult { stopped:true, message:"Stopped by user".into(), maps_done,maps_good,maps_bad,maps_skipped,errors }; }
                                    roll_err = Some(format!("copy after exalt failed: {e}"));
                                    break 'map_cycle;
                                }
                            }
                        }
                        if reroll_after_exalt {
                            continue 'map_cycle;
                        }
                    }
                    break 'map_cycle;
                }

                if not_a_map {
                    maps_skipped += 1;
                    on_progress(MapBatchProgress { tier, cell_index: idx+1, cell_total: total_cells, maps_done, maps_good, maps_bad, maps_skipped, rolls_on_map, message: format!("{} {}/{}: not a map (skipped)", tier_label(tier), idx+1, total_cells) });
                    continue;
                }

                if let Some(e) = roll_err {
                    errors += 1;
                    maps_done += 1;
                    on_progress(MapBatchProgress { tier, cell_index: idx+1, cell_total: total_cells, maps_done, maps_good, maps_bad, maps_skipped, rolls_on_map, message: format!("{} {}/{}: error: {}", tier_label(tier), idx+1, total_cells, e) });
                    if self.cfg.max_maps > 0 && maps_done >= self.cfg.max_maps {
                        return MapBatchResult { stopped: false, message: format!("Done (max maps reached: {}). good={}, bad={}, skipped={}, errors={}", self.cfg.max_maps, maps_good, maps_bad, maps_skipped, errors), maps_done, maps_good, maps_bad, maps_skipped, errors };
                    }
                    continue;
                }

                if !item_ok {
                    maps_bad += 1;
                    maps_done += 1;
                    on_progress(MapBatchProgress { tier, cell_index: idx+1, cell_total: total_cells, maps_done, maps_good, maps_bad, maps_skipped, rolls_on_map, message: format!("{} {}/{}: BAD (max rolls reached)", tier_label(tier), idx+1, total_cells) });
                    if self.cfg.max_maps > 0 && maps_done >= self.cfg.max_maps {
                        return MapBatchResult { stopped: false, message: format!("Done (max maps reached: {}). good={}, bad={}, skipped={}, errors={}", self.cfg.max_maps, maps_good, maps_bad, maps_skipped, errors), maps_done, maps_good, maps_bad, maps_skipped, errors };
                    }
                    continue;
                }

                maps_done += 1;
                if final_good {
                    maps_good += 1;
                    let nmods = explicit_mod_count(&working_item);
                    on_progress(MapBatchProgress { tier, cell_index: idx+1, cell_total: total_cells, maps_done, maps_good, maps_bad, maps_skipped, rolls_on_map, message: format!("{} {}/{}: GOOD ({} mods, {} rolls, {} exalts)", tier_label(tier), idx+1, total_cells, nmods, rolls_on_map, exalt_used) });
                } else {
                    maps_bad += 1;
                    on_progress(MapBatchProgress { tier, cell_index: idx+1, cell_total: total_cells, maps_done, maps_good, maps_bad, maps_skipped, rolls_on_map, message: format!("{} {}/{}: BAD (broke rule after exalt)", tier_label(tier), idx+1, total_cells) });
                }
                if self.cfg.max_maps > 0 && maps_done >= self.cfg.max_maps {
                    return MapBatchResult { stopped: false, message: format!("Done (max maps reached: {}). good={}, bad={}, skipped={}, errors={}", self.cfg.max_maps, maps_good, maps_bad, maps_skipped, errors), maps_done, maps_good, maps_bad, maps_skipped, errors };
                }
            }
        }

        MapBatchResult { stopped: false, message: format!("Done. good={}, bad={}, skipped={}, errors={}", maps_good, maps_bad, maps_skipped, errors), maps_done, maps_good, maps_bad, maps_skipped, errors }
    }

    fn is_poe_active(&self) -> bool {
        if !self.cfg.check_window { return true; }
        self.hypr.is_window_matching(&self.cfg.window_regex).unwrap_or(false)
    }

    fn ensure_poe_focused(&self) -> Result<(), String> {
        if !self.cfg.check_window { return Ok(()); }
        if self.is_poe_active() { return Ok(()); }
        let _ = self.hypr.focus_window_matching(&self.cfg.window_regex);
        std::thread::sleep(Duration::from_millis(150));
        if self.is_poe_active() { return Ok(()); }
        Err(format!("Path of Exile window is not active/focused (regex: {})", self.cfg.window_regex))
    }

    fn ensure_maps_context(&self, maps_tab: Point, tier_pos: Point, stop: &AtomicBool) -> Result<(), String> {
        if stop.load(Ordering::Relaxed) { return Err("Stopped by user".into()); }
        self.ensure_poe_focused()?;
        // Click maps tab, then tier. Give the stash UI time to switch.
        let settle = self.cfg.post_click_settle_ms.max(120);
        mlog(&format!("focus ok; click maps tab at ({},{})", maps_tab.x, maps_tab.y));
        if self.move_and_hover(maps_tab, stop)? { return Err("Stopped by user".into()); }
        let _ = self.vinput.left_click();
        mlog("  maps tab clicked");
        std::thread::sleep(Duration::from_millis(settle));
        // Click tier (twice with settle - Map Stash Tab tier selector can miss first click).
        for i in 0..2 {
            if stop.load(Ordering::Relaxed) { return Err("Stopped by user".into()); }
            mlog(&format!("click tier at ({},{}) attempt {}", tier_pos.x, tier_pos.y, i+1));
            if self.move_and_hover(tier_pos, stop)? { return Err("Stopped by user".into()); }
            let _ = self.vinput.left_click();
            std::thread::sleep(Duration::from_millis(settle));
        }
        mlog("maps context ensured");
        Ok(())
    }

    fn copy_item_at(&self, cell: Point, stop: &AtomicBool) -> Result<Option<crate::parser::ParsedItem>, String> {
        self.copy_item_at_mode(cell, false, stop)
    }

    fn copy_item_at_mode(&self, cell: Point, advanced: bool, stop: &AtomicBool) -> Result<Option<crate::parser::ParsedItem>, String> {
        let mut last_reason = String::from("no clipboard text");
        for attempt in 0..2 {
            if stop.load(Ordering::Relaxed) { return Err("Stopped by user".into()); }
            self.ensure_poe_focused()?;
            mlog(&format!("copy cell ({},{}) adv={} attempt {}", cell.x, cell.y, advanced, attempt+1));
            if self.move_and_hover(cell, stop)? { return Err("Stopped by user".into()); }
            let raw = self.clipboard.copy_with_sentinel(
                &|| self.vinput.press_ctrl_c(advanced),
                self.cfg.copy_timeout_ms,
                15,
                8,
            );
            let Some(raw) = raw else { last_reason = "no clipboard text (Ctrl+C)".into(); mlog(&format!("  -> {last_reason}")); continue; };
            let head: String = raw.chars().take(60).collect::<String>().replace('\n', "\\n");
            mlog(&format!("  -> clipboard {} chars: {}", raw.len(), head));
            match parse_item(&raw) {
                Some(item) => {
                    mlog(&format!("  -> parsed: name='{}' rarity={:?} identified={} map={}", item.name(), item.rarity, !item.is_unidentified, is_map_item(&item)));
                    return Ok(Some(item));
                }
                None => {
                    last_reason = format!("clipboard not a PoE item: {head}");
                    mlog(&format!("  -> parse failed"));
                    continue;
                }
            }
        }
        mlog(&format!("cell ({},{}) unreadable: {}", cell.x, cell.y, last_reason));
        Ok(None)
    }

    fn apply_orb_to_cell(
        &self,
        nav: &mut StashNavigator,
        orb: &str,
        orb_pos: Point,
        stash_ctx: Option<(Point, Point)>, // Some((maps_tab, tier_pos)) for stash mode
        cell: Point,
        stop: &AtomicBool,
    ) -> Result<ApplyOutcome, String> {
        if stop.load(Ordering::Relaxed) { return Ok(ApplyOutcome::Stopped); }
        // For stash mode: ensure maps+tier selected BEFORE picking up currency (no left-clicks while holding orb).
        if let Some((maps_tab, tier_pos)) = stash_ctx {
            self.ensure_maps_context(maps_tab, tier_pos, stop)?;
        } else {
            self.ensure_poe_focused()?;
        }
        nav.reset();

        // Switch to currency tab and verify orb.
        if nav.ensure_tab_for_orb(orb, &self.profile.stash_tabs, &self.profile.orb_tabs, self.hypr, self.vinput, stop)
            .map_err(|e| e.to_string())? { return Ok(ApplyOutcome::Stopped); }
        match nav.verify_orb_with_kind(orb, orb_pos, &self.profile.stash_tabs, self.hypr, self.vinput, self.clipboard, self.cfg.copy_timeout_ms, stop) {
            Ok(true) => return Ok(ApplyOutcome::Stopped),
            Ok(false) => {}
            Err(OrbVerifyError::Insufficient { message, .. }) => return Err(message),
            Err(OrbVerifyError::Transport(e)) => return Err(e),
        }

        // Pick up orb (right click).
        if self.move_and_hover(orb_pos, stop)? { return Ok(ApplyOutcome::Stopped); }
        let _ = self.vinput.right_click();
        std::thread::sleep(Duration::from_millis(60));

        // Return context: stash mode clicks maps tab only (no tier click while holding). Inventory mode: no tab click needed.
        if let Some((maps_tab, _tier_pos)) = stash_ctx {
            mlog(&format!("return to maps tab at ({},{}) while holding {}", maps_tab.x, maps_tab.y, orb));
            if self.move_and_hover(maps_tab, stop)? { return Ok(ApplyOutcome::Stopped); }
            let _ = self.vinput.left_click();
            std::thread::sleep(Duration::from_millis(self.cfg.post_click_settle_ms.max(120)));
        }
        nav.reset();

        // Apply to cell.
        if self.move_and_hover(cell, stop)? { return Ok(ApplyOutcome::Stopped); }
        let _ = self.vinput.left_click();
        std::thread::sleep(Duration::from_millis(90));
        Ok(ApplyOutcome::Applied)
    }
}

enum ApplyOutcome { Applied, Stopped }
