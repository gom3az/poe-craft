//! Self-contained native Rust TrueColor mouse+keyboard HUD for Path of Exile crafting.
//!
//! Renders frame 1 immediately on startup (<10ms) with zero uinput polling delay.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io::Write;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use signal_hook::flag;

use crate::app::{HudStatusUpdate, IpcRequest, send_ipc_best_effort};
use crate::clipboard::{Clipboard, ClipboardLike};
use crate::config::{
    CoordProfile, DELAY_CHOICES, MAX_ROLLS_CHOICES, PoePresetsConfig, Preset, VALID_TABS,
    default_coords_file, default_presets_file, default_recipes_file, default_target,
    load_presets_config, load_profile, orb_display_name, orb_short_name, required_orb_slots,
    save_presets_config, save_profile, tab_label,
};
use crate::engine::{AltSpamEngine, EngineConfig, RunStatus};
use crate::hypr::{
    HUD_BUILDER_HEIGHT, HUD_BUILDER_POS_X, HUD_BUILDER_POS_Y, HUD_BUILDER_WIDTH, HUD_HEIGHT,
    HUD_POS_X, HUD_POS_Y, HUD_WIDTH, HUD_WINDOW_CLASS, HyprLike, HyprlandClient,
    HyprlandHotkeyListener, Point,
};
use crate::matcher::{MatchMode, MatchRule, evaluate};
use crate::mod_db::{INFLUENCE_KEYS, ModDb, default_mod_db_file, sync_mod_db_from_repoe};
use crate::notify::Notifier;
use crate::parser::{CurrencyKind, parse_item};
use crate::recipe::{
    DecisionKind, Recipe, decide_next_action, delete_recipe_json, load_recipes, upsert_recipe_json,
    validate_recipe_target,
};
use crate::recipe_builder::{
    BuilderSpec, BuilderTextField, BuilderUi, CraftOrb, MOD_GROUPS, ModRole,
    compile_builder_recipe, format_tier, infer_builder_spec_from_recipe, next_mod_group,
    next_tier_for_entry, short_mod_label,
};
use crate::recipe_engine::{RecipeEngine, RecipeEngineConfig, format_spent_map};
use crate::theme::{BOLD, HudTheme, RESET, REV, bg, fg, load_theme};
use crate::tray::CraftTrayStatus;
use crate::uinput::{VirtualInput, VirtualInputLike};

fn clip_chars(text: &str, max_width: usize) -> String {
    if max_width == 0 {
        return String::new();
    }
    let clean: String = text
        .chars()
        .filter(|&c| c != '\r')
        .map(|c| if c == '\n' { ' ' } else { c })
        .collect();
    let count = clean.chars().count();
    if count <= max_width {
        return clean;
    }
    if max_width <= 3 {
        return clean.chars().take(max_width).collect();
    }
    let mut out: String = clean.chars().take(max_width - 3).collect();
    out.push_str("...");
    out
}

fn pad_right_chars(s: &str, width: usize) -> String {
    let len = s.chars().count();
    if len >= width {
        s.to_string()
    } else {
        format!("{s}{}", " ".repeat(width - len))
    }
}

fn char_slice(s: &str, start: usize, end: usize) -> String {
    s.chars()
        .skip(start)
        .take(end.saturating_sub(start))
        .collect()
}

fn insert_at_char(buf: &mut String, cursor: &mut usize, text: &str) {
    let byte_idx = buf
        .char_indices()
        .nth(*cursor)
        .map(|(i, _)| i)
        .unwrap_or(buf.len());
    buf.insert_str(byte_idx, text);
    *cursor += text.chars().count();
}

fn backspace_at_char(buf: &mut String, cursor: &mut usize) {
    if *cursor == 0 {
        return;
    }
    let start_b = buf
        .char_indices()
        .nth(*cursor - 1)
        .map(|(i, _)| i)
        .unwrap_or(buf.len());
    let end_b = buf
        .char_indices()
        .nth(*cursor)
        .map(|(i, _)| i)
        .unwrap_or(buf.len());
    buf.replace_range(start_b..end_b, "");
    *cursor -= 1;
}

fn delete_at_char(buf: &mut String, cursor: usize) {
    let len = buf.chars().count();
    if cursor >= len {
        return;
    }
    let start_b = buf
        .char_indices()
        .nth(cursor)
        .map(|(i, _)| i)
        .unwrap_or(buf.len());
    let end_b = buf
        .char_indices()
        .nth(cursor + 1)
        .map(|(i, _)| i)
        .unwrap_or(buf.len());
    buf.replace_range(start_b..end_b, "");
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Idle,
    Running,
    Paused,
    Hit,
    Error,
    Limit,
    Cal,
    Test,
}

impl Phase {
    pub fn is_active(self) -> bool {
        matches!(self, Phase::Running | Phase::Cal | Phase::Test)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Muted,
    Primary,
    Secondary,
    Tertiary,
    Warning,
    Error,
    Text,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseKind {
    Left,
    Right,
    Hover,
    WheelUp,
    WheelDown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MouseEv {
    pub kind: MouseKind,
    pub x: usize,
    pub y: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputEvent {
    Mouse(MouseEv),
    Key(String),
}

pub fn parse_input_events(data: &[u8]) -> (Vec<InputEvent>, Vec<u8>) {
    let mut events = Vec::new();
    let mut i = 0usize;
    let n = data.len();

    while i < n {
        let b = data[i];
        if b == 0x1b {
            let rem = &data[i..];
            if rem.len() == 1 {
                events.push(InputEvent::Key("esc".into()));
                i += 1;
                continue;
            }
            if rem.starts_with(b"\x1b[<") {
                if let Some(end_rel) = rem[3..].iter().position(|&c| c == b'M' || c == b'm') {
                    let action = rem[3 + end_rel];
                    let body = &rem[3..3 + end_rel];
                    if let Ok(s) = std::str::from_utf8(body) {
                        let parts: Vec<&str> = s.split(';').collect();
                        if parts.len() == 3
                            && let (Ok(cb), Ok(cx1), Ok(cy1)) = (
                                parts[0].parse::<u32>(),
                                parts[1].parse::<usize>(),
                                parts[2].parse::<usize>(),
                            )
                        {
                            let cx = cx1.saturating_sub(1);
                            let cy = cy1.saturating_sub(1);
                            if action == b'M' {
                                let kind = match cb {
                                    0 => Some(MouseKind::Left),
                                    2 => Some(MouseKind::Right),
                                    32 | 35 => Some(MouseKind::Hover),
                                    64 => Some(MouseKind::WheelUp),
                                    65 => Some(MouseKind::WheelDown),
                                    _ => None,
                                };
                                if let Some(k) = kind {
                                    events.push(InputEvent::Mouse(MouseEv {
                                        kind: k,
                                        x: cx,
                                        y: cy,
                                    }));
                                }
                            }
                        }
                    }
                    i += 3 + end_rel + 1;
                    continue;
                }
                if rem.len() < 20 {
                    return (events, rem.to_vec());
                }
                i += 1;
                continue;
            }
            if rem.starts_with(b"\x1b[") {
                if rem.len() < 3 {
                    return (events, rem.to_vec());
                }
                match rem[2] {
                    b'A' => {
                        events.push(InputEvent::Key("up".into()));
                        i += 3;
                        continue;
                    }
                    b'B' => {
                        events.push(InputEvent::Key("down".into()));
                        i += 3;
                        continue;
                    }
                    b'C' => {
                        events.push(InputEvent::Key("right".into()));
                        i += 3;
                        continue;
                    }
                    b'D' => {
                        events.push(InputEvent::Key("left".into()));
                        i += 3;
                        continue;
                    }
                    b'H' => {
                        events.push(InputEvent::Key("home".into()));
                        i += 3;
                        continue;
                    }
                    b'F' => {
                        events.push(InputEvent::Key("end".into()));
                        i += 3;
                        continue;
                    }
                    b'Z' => {
                        events.push(InputEvent::Key("shift_tab".into()));
                        i += 3;
                        continue;
                    }
                    b'3' => {
                        if rem.len() < 4 {
                            return (events, rem.to_vec());
                        }
                        if rem[3] == b'~' {
                            events.push(InputEvent::Key("delete".into()));
                            i += 4;
                            continue;
                        }
                    }
                    _ => {}
                }
                let mut j = 2;
                while j < rem.len() && !(0x40..=0x7e).contains(&rem[j]) {
                    j += 1;
                }
                if j >= rem.len() {
                    return (events, rem.to_vec());
                }
                i += j + 1;
                continue;
            }
            events.push(InputEvent::Key("esc".into()));
            i += 1;
            continue;
        }

        match b {
            0x09 => {
                events.push(InputEvent::Key("tab".into()));
                i += 1;
            }
            0x0d | 0x0a => {
                events.push(InputEvent::Key("enter".into()));
                i += 1;
            }
            0x7f | 0x08 => {
                events.push(InputEvent::Key("backspace".into()));
                i += 1;
            }
            0x03 => {
                events.push(InputEvent::Key("ctrl_c".into()));
                i += 1;
            }
            0x0e => {
                events.push(InputEvent::Key("ctrl_n".into()));
                i += 1;
            }
            0x11 => {
                events.push(InputEvent::Key("ctrl_q".into()));
                i += 1;
            }
            0x13 => {
                events.push(InputEvent::Key("ctrl_s".into()));
                i += 1;
            }
            0x15 => {
                events.push(InputEvent::Key("ctrl_u".into()));
                i += 1;
            }
            0x16 => {
                events.push(InputEvent::Key("ctrl_v".into()));
                i += 1;
            }
            0x20..=0x7e => {
                events.push(InputEvent::Key((b as char).to_string()));
                i += 1;
            }
            0x80..=0xff => {
                let need = if (b & 0xe0) == 0xc0 {
                    2
                } else if (b & 0xf0) == 0xe0 {
                    3
                } else if (b & 0xf8) == 0xf0 {
                    4
                } else {
                    i += 1;
                    continue;
                };
                if i + need > n {
                    return (events, data[i..].to_vec());
                }
                if let Ok(s) = std::str::from_utf8(&data[i..i + need]) {
                    events.push(InputEvent::Key(s.to_string()));
                }
                i += need;
            }
            _ => i += 1,
        }
    }

    (events, Vec::new())
}

#[derive(Debug, Clone)]
pub struct HitBox {
    pub id: String,
    pub y: usize,
    pub x0: usize,
    pub x1: usize,
}

impl HitBox {
    pub fn contains(&self, x: usize, y: usize) -> bool {
        self.y == y && self.x0 <= x && x < self.x1
    }
}

pub struct HudState {
    pub cfg: PoePresetsConfig,
    pub coords: Option<CoordProfile>,
    pub profile_name: String,
    pub presets_path: PathBuf,
    pub coords_path: PathBuf,
    pub recipes_path: PathBuf,
    pub recipes: Vec<Recipe>,
    pub toggle_key: String,
    pub capture_key: String,
    pub theme: HudTheme,

    pub phase: Phase,
    pub cal_step: usize,
    pub cal_total: usize,
    pub rolls: usize,
    pub rate: f64,
    pub elapsed_s: f64,
    pub spent_summary: String,
    pub item_name: String,
    pub status_msg: String,
    pub status_tone: Tone,
    pub mod_lines: Vec<String>,

    pub editing_regex: bool,
    pub edit_buf: String,
    pub edit_cursor: usize,

    pub naming_preset: bool,
    pub name_buf: String,
    pub name_cursor: usize,
    pub pending_save_regex: String,

    pub selected_preset: usize,
    pub preset_scroll: usize,
    pub hover_id: Option<String>,
    pub hitboxes: Vec<HitBox>,
    pub has_tray: bool,
    pub mod_db: Option<Arc<ModDb>>,
    pub builder: Option<BuilderUi>,
}

impl HudState {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        cfg: PoePresetsConfig,
        coords: Option<CoordProfile>,
        profile_name: String,
        presets_path: PathBuf,
        coords_path: PathBuf,
        recipes_path: PathBuf,
        recipes: Vec<Recipe>,
        toggle_key: String,
        capture_key: String,
        theme: HudTheme,
    ) -> Self {
        Self {
            cfg,
            coords,
            profile_name,
            presets_path,
            coords_path,
            recipes_path,
            recipes,
            toggle_key,
            capture_key,
            theme,
            phase: Phase::Idle,
            cal_step: 1,
            cal_total: 2,
            rolls: 0,
            rate: 0.0,
            elapsed_s: 0.0,
            spent_summary: String::new(),
            item_name: String::new(),
            status_msg: "Ready · type target or press F7".into(),
            status_tone: Tone::Muted,
            mod_lines: Vec::new(),
            editing_regex: false,
            edit_buf: String::new(),
            edit_cursor: 0,
            naming_preset: false,
            name_buf: String::new(),
            name_cursor: 0,
            pending_save_regex: String::new(),
            selected_preset: 0,
            preset_scroll: 0,
            hover_id: None,
            hitboxes: Vec::new(),
            has_tray: false,
            mod_db: None,
            builder: None,
        }
    }

    fn tone_fg(&self, tone: Tone) -> String {
        let t = self.theme;
        fg(match tone {
            Tone::Muted => t.muted,
            Tone::Primary => t.primary,
            Tone::Secondary => t.secondary,
            Tone::Tertiary => t.tertiary,
            Tone::Warning => t.warning,
            Tone::Error => t.error,
            Tone::Text => t.text,
        })
    }

    fn phase_tone(&self) -> Tone {
        match self.phase {
            Phase::Idle => Tone::Muted,
            Phase::Running | Phase::Cal | Phase::Test => Tone::Tertiary,
            Phase::Paused | Phase::Limit => Tone::Warning,
            Phase::Hit => Tone::Secondary,
            Phase::Error => Tone::Error,
        }
    }

    fn phase_label(&self) -> String {
        match self.phase {
            Phase::Cal => format!("cal {}/{}", self.cal_step, self.cal_total),
            Phase::Idle => "idle".into(),
            Phase::Running => "rolling".into(),
            Phase::Paused => "paused".into(),
            Phase::Hit => "hit!".into(),
            Phase::Error => "error".into(),
            Phase::Limit => "limit".into(),
            Phase::Test => "testing".into(),
        }
    }

    pub fn active_tab(&self) -> &str {
        if VALID_TABS.contains(&self.cfg.active_tab.as_str()) {
            &self.cfg.active_tab
        } else {
            "mods"
        }
    }

    pub fn is_socket_currency(&self) -> bool {
        self.active_tab() == "sockets" || self.cfg.currency.is_socket()
    }

    pub fn active_recipe(&self) -> Option<&Recipe> {
        if self.recipes.is_empty() {
            return None;
        }
        self.recipes
            .iter()
            .find(|r| r.id == self.cfg.active_recipe_id)
            .or_else(|| self.recipes.first())
    }

    pub fn active_recipe_target(&self) -> String {
        let Some(rec) = self.active_recipe() else {
            return String::new();
        };
        self.cfg
            .recipe_targets
            .get(&rec.id)
            .cloned()
            .unwrap_or_else(|| rec.default_target.clone())
    }

    pub fn visible_presets(&self) -> Vec<(usize, &Preset)> {
        let allowed = match self.active_tab() {
            "mods" => CurrencyKind::MOD_GROUP,
            "sockets" => CurrencyKind::SOCKET_GROUP,
            _ => return Vec::new(),
        };
        self.cfg
            .presets
            .iter()
            .enumerate()
            .filter(|(_, p)| allowed.contains(&p.currency))
            .collect()
    }

    pub fn save_cfg(&mut self) {
        if let Err(e) = save_presets_config(&self.cfg, &self.presets_path) {
            self.status_msg = format!("Failed to save presets: {e}");
            self.status_tone = Tone::Error;
        }
    }

    pub fn reload_recipes(&mut self) {
        let (loaded, errs) = load_recipes(&self.recipes_path, true, true);
        self.recipes = loaded;
        if let Some(rec) = self.active_recipe() {
            self.cfg.active_recipe_id = rec.id.clone();
        }
        if !errs.is_empty() {
            self.status_msg = format!(
                "Reloaded ({}) with warning: {}",
                self.recipes.len(),
                errs[0]
            );
            self.status_tone = Tone::Warning;
        } else {
            self.status_msg = format!("Reloaded {} recipes from recipes.json", self.recipes.len());
            self.status_tone = Tone::Secondary;
        }
    }

    pub fn set_tab(&mut self, tab: &str) {
        if !VALID_TABS.contains(&tab) || tab == self.active_tab() || self.phase.is_active() {
            return;
        }
        let old_tab = self.active_tab().to_string();
        if old_tab == "mods" || old_tab == "sockets" {
            let cur_txt = if self.editing_regex {
                self.edit_buf.trim().to_string()
            } else {
                self.cfg.active_regex.trim().to_string()
            };
            if !cur_txt.is_empty() {
                self.cfg
                    .last_targets
                    .insert(self.cfg.currency.as_str().into(), cur_txt);
            }
        } else if old_tab == "recipes"
            && let Some(rec) = self.active_recipe()
            && rec.uses_target()
        {
            let rid = rec.id.clone();
            let cur_txt = if self.editing_regex {
                self.edit_buf.trim().to_string()
            } else {
                self.active_recipe_target()
            };
            if !cur_txt.is_empty() {
                self.cfg.recipe_targets.insert(rid, cur_txt);
            }
        }

        self.cfg.active_tab = tab.to_string();
        match tab {
            "mods" => {
                self.cfg.currency = self.cfg.mod_currency;
                self.cfg.active_regex = self
                    .cfg
                    .last_targets
                    .get(self.cfg.currency.as_str())
                    .cloned()
                    .unwrap_or_else(|| default_target(self.cfg.currency).into());
            }
            "sockets" => {
                self.cfg.currency = self.cfg.socket_currency;
                self.cfg.active_regex = self
                    .cfg
                    .last_targets
                    .get(self.cfg.currency.as_str())
                    .cloned()
                    .unwrap_or_else(|| default_target(self.cfg.currency).into());
            }
            _ => {
                if self.recipes.is_empty() {
                    let (r, _) = load_recipes(&self.recipes_path, true, true);
                    self.recipes = r;
                }
                if let Some(rec) = self.active_recipe() {
                    self.cfg.active_recipe_id = rec.id.clone();
                }
            }
        }

        self.editing_regex = false;
        self.naming_preset = false;
        self.selected_preset = 0;
        self.preset_scroll = 0;
        self.rolls = 0;
        self.rate = 0.0;
        self.spent_summary.clear();
        self.mod_lines.clear();
        if matches!(
            self.phase,
            Phase::Hit | Phase::Error | Phase::Limit | Phase::Paused
        ) {
            self.phase = Phase::Idle;
        }
        self.save_cfg();
        self.refresh_tab_status();
    }

    fn refresh_tab_status(&mut self) {
        if self.active_tab() == "recipes" {
            let Some(rec) = self.active_recipe().cloned() else {
                self.status_msg = "No recipes loaded".into();
                self.status_tone = Tone::Warning;
                return;
            };
            let missing = self.coords.as_ref().is_none_or(|c| {
                !c.missing_slots(rec.orbs.iter().map(String::as_str))
                    .is_empty()
            });
            if missing {
                self.status_msg = format!("{} · click Calibrate for missing orbs", rec.name);
                self.status_tone = Tone::Warning;
            } else {
                self.status_msg = format!("Recipe: {} · ready", rec.name);
                self.status_tone = Tone::Muted;
            }
            return;
        }

        let lbl = self.cfg.currency.tab_label();
        if self
            .coords
            .as_ref()
            .is_none_or(|c| !c.has_currency(self.cfg.currency))
        {
            self.status_msg = format!("{lbl} · click Calibrate to set orb position");
            self.status_tone = Tone::Warning;
        } else {
            self.status_msg = format!("Mode: {lbl} · ready");
            self.status_tone = Tone::Muted;
        }
    }

    pub fn cycle_tab(&mut self, delta: isize) {
        let cur = VALID_TABS
            .iter()
            .position(|&t| t == self.active_tab())
            .unwrap_or(0) as isize;
        let len = VALID_TABS.len() as isize;
        let nxt = ((cur + delta).rem_euclid(len)) as usize;
        self.set_tab(VALID_TABS[nxt]);
    }

    pub fn cycle_currency(&mut self, delta: isize) {
        if self.phase.is_active() {
            return;
        }
        let group = match self.active_tab() {
            "mods" => CurrencyKind::MOD_GROUP,
            "sockets" => CurrencyKind::SOCKET_GROUP,
            _ => return,
        };
        let old = self.cfg.currency;
        let cur_txt = if self.editing_regex {
            self.edit_buf.trim().to_string()
        } else {
            self.cfg.active_regex.trim().to_string()
        };
        if !cur_txt.is_empty() {
            self.cfg.last_targets.insert(old.as_str().into(), cur_txt);
        }
        let idx = group.iter().position(|&c| c == old).unwrap_or(0) as isize;
        let nxt = group[((idx + delta).rem_euclid(group.len() as isize)) as usize];
        self.cfg.currency = nxt;
        if self.active_tab() == "mods" {
            self.cfg.mod_currency = nxt;
        } else {
            self.cfg.socket_currency = nxt;
        }
        self.cfg.active_regex = self
            .cfg
            .last_targets
            .get(nxt.as_str())
            .cloned()
            .unwrap_or_else(|| default_target(nxt).into());
        self.editing_regex = false;
        self.naming_preset = false;
        self.rolls = 0;
        self.rate = 0.0;
        self.mod_lines.clear();
        if matches!(
            self.phase,
            Phase::Hit | Phase::Error | Phase::Limit | Phase::Paused
        ) {
            self.phase = Phase::Idle;
        }
        self.save_cfg();
        self.refresh_tab_status();
    }

    pub fn select_recipe(&mut self, idx: usize) {
        if let Some(rec) = self.recipes.get(idx).cloned() {
            self.cfg.active_recipe_id = rec.id;
            self.selected_preset = idx;
            self.editing_regex = false;
            self.rolls = 0;
            self.spent_summary.clear();
            self.mod_lines.clear();
            self.save_cfg();
            self.refresh_tab_status();
        }
    }

    fn validate_target(&self, text: &str) -> Option<String> {
        if self.active_tab() == "recipes" {
            let rec = self.active_recipe()?;
            return validate_recipe_target(rec, text);
        }
        if text.is_empty() {
            return Some("Target cannot be empty".into());
        }
        if let Err(e) = MatchRule::new(
            text.to_string(),
            self.cfg.mode,
            Vec::new(),
            Vec::new(),
            false,
            self.cfg.include_fractured,
            false,
            self.cfg.currency,
        ) {
            let kind = if self.is_socket_currency() {
                "target"
            } else {
                "regex"
            };
            return Some(format!("Invalid {kind}: {e}"));
        }
        None
    }

    pub fn begin_edit_regex(&mut self) {
        if self.active_tab() == "recipes" {
            let Some(rec) = self.active_recipe() else {
                return;
            };
            if !rec.uses_target() {
                return;
            }
            if !self.editing_regex {
                self.editing_regex = true;
                self.edit_buf = self.active_recipe_target();
                self.edit_cursor = self.edit_buf.chars().count();
            }
            return;
        }
        if !self.editing_regex {
            self.editing_regex = true;
            self.edit_buf = self.cfg.active_regex.clone();
            self.edit_cursor = self.edit_buf.chars().count();
        }
    }

    pub fn commit_edit_regex(&mut self) -> bool {
        let text = self.edit_buf.trim().to_string();
        if let Some(err) = self.validate_target(&text) {
            self.status_msg = err;
            self.status_tone = Tone::Error;
            return false;
        }
        if self.active_tab() == "recipes" {
            if let Some(rec) = self.active_recipe() {
                let rid = rec.id.clone();
                self.cfg.recipe_targets.insert(rid, text);
            }
        } else {
            self.cfg.active_regex = text.clone();
            self.cfg
                .last_targets
                .insert(self.cfg.currency.as_str().into(), text);
        }
        self.editing_regex = false;
        self.save_cfg();
        self.status_msg = if self.is_socket_currency() || self.active_tab() == "recipes" {
            "Active target updated".into()
        } else {
            "Active regex updated".into()
        };
        self.status_tone = Tone::Secondary;
        true
    }

    pub fn begin_save_preset(&mut self) -> bool {
        if self.active_tab() == "recipes" {
            return false;
        }
        let regex = if self.editing_regex {
            self.edit_buf.trim().to_string()
        } else {
            self.cfg.active_regex.trim().to_string()
        };
        if let Some(err) = self.validate_target(&regex) {
            self.status_msg = err;
            self.status_tone = Tone::Error;
            return false;
        }
        if self.editing_regex {
            self.cfg.active_regex = regex.clone();
            self.cfg
                .last_targets
                .insert(self.cfg.currency.as_str().into(), regex.clone());
            self.editing_regex = false;
            self.save_cfg();
        }
        self.pending_save_regex = regex.clone();
        self.naming_preset = true;
        self.name_buf.clear();
        self.name_cursor = 0;
        self.status_msg = format!("Naming preset for {regex}");
        self.status_tone = Tone::Primary;
        true
    }

    pub fn commit_save_preset(&mut self) -> bool {
        let regex = if !self.pending_save_regex.trim().is_empty() {
            self.pending_save_regex.trim().to_string()
        } else {
            self.cfg.active_regex.trim().to_string()
        };
        if regex.is_empty() {
            self.naming_preset = false;
            return false;
        }
        let name = if self.name_buf.trim().is_empty() {
            regex.clone()
        } else {
            self.name_buf.trim().to_string()
        };
        self.naming_preset = false;
        self.name_buf.clear();
        self.name_cursor = 0;
        self.pending_save_regex.clear();

        let is_sock = self.is_socket_currency();
        for p in &mut self.cfg.presets {
            let same_mode = is_sock || p.mode == self.cfg.mode;
            if p.currency == self.cfg.currency && p.regex == regex && same_mode {
                p.name = name.clone();
                self.save_cfg();
                self.status_msg = format!("Renamed preset to {name}");
                self.status_tone = Tone::Secondary;
                return true;
            }
        }

        self.cfg.presets.insert(
            0,
            Preset {
                name: name.clone(),
                regex,
                mode: self.cfg.mode,
                currency: self.cfg.currency,
            },
        );
        self.selected_preset = 0;
        self.preset_scroll = 0;
        self.save_cfg();
        self.status_msg = format!("Saved preset: {name}");
        self.status_tone = Tone::Secondary;
        true
    }

    pub fn cycle_mode(&mut self) {
        let idx = MatchMode::ALL
            .iter()
            .position(|&m| m == self.cfg.mode)
            .unwrap_or(0);
        self.cfg.mode = MatchMode::ALL[(idx + 1) % MatchMode::ALL.len()];
        self.save_cfg();
    }

    pub fn cycle_max_rolls(&mut self) {
        let idx = MAX_ROLLS_CHOICES
            .iter()
            .position(|&m| m == self.cfg.max_rolls)
            .unwrap_or(2);
        self.cfg.max_rolls = MAX_ROLLS_CHOICES[(idx + 1) % MAX_ROLLS_CHOICES.len()];
        self.save_cfg();
    }

    pub fn cycle_delay(&mut self) {
        let idx = DELAY_CHOICES
            .iter()
            .position(|&d| d == self.cfg.delay_ms)
            .unwrap_or(1);
        self.cfg.delay_ms = DELAY_CHOICES[(idx + 1) % DELAY_CHOICES.len()];
        self.save_cfg();
    }

    pub fn toggle_fractured(&mut self) {
        self.cfg.include_fractured = !self.cfg.include_fractured;
        self.save_cfg();
    }

    pub fn load_preset(&mut self, real_idx: usize) {
        let Some(p) = self.cfg.presets.get(real_idx).cloned() else {
            return;
        };
        if !self.cfg.active_regex.trim().is_empty()
            && (self.active_tab() == "mods" || self.active_tab() == "sockets")
        {
            self.cfg.last_targets.insert(
                self.cfg.currency.as_str().into(),
                self.cfg.active_regex.clone(),
            );
        }
        self.cfg.currency = p.currency;
        if p.currency.is_socket() {
            self.cfg.active_tab = "sockets".into();
            self.cfg.socket_currency = p.currency;
        } else {
            self.cfg.active_tab = "mods".into();
            self.cfg.mod_currency = p.currency;
        }
        self.cfg.active_regex = p.regex.clone();
        self.cfg
            .last_targets
            .insert(p.currency.as_str().into(), p.regex);
        self.cfg.mode = p.mode;
        self.editing_regex = false;
        self.save_cfg();
        self.status_msg = format!("Loaded {}", p.name);
        self.status_tone = Tone::Tertiary;
    }

    pub fn delete_preset(&mut self, real_idx: usize) {
        if real_idx >= self.cfg.presets.len() {
            return;
        }
        let removed = self.cfg.presets.remove(real_idx);
        let vis_len = self.visible_presets().len();
        if vis_len > 0 {
            self.selected_preset = self.selected_preset.min(vis_len - 1);
            self.preset_scroll = self.preset_scroll.min(vis_len - 1);
        } else {
            self.selected_preset = 0;
            self.preset_scroll = 0;
        }
        self.save_cfg();
        self.status_msg = format!("Removed {}", removed.name);
        self.status_tone = Tone::Warning;
    }

    fn list_len(&self) -> usize {
        if self.active_tab() == "recipes" {
            self.recipes.len()
        } else {
            self.visible_presets().len()
        }
    }

    pub fn scroll_presets(&mut self, delta: isize, visible_slots: usize) {
        let total = self.list_len();
        if total == 0 {
            return;
        }
        let max_scroll = total.saturating_sub(visible_slots.max(1));
        let next = (self.preset_scroll as isize + delta).clamp(0, max_scroll as isize) as usize;
        self.preset_scroll = next;
    }

    #[allow(clippy::too_many_arguments)]
    fn pill(
        &mut self,
        box_id: &str,
        label: &str,
        y: usize,
        x: usize,
        tone: Tone,
        bold: bool,
        filled: bool,
    ) -> (String, usize) {
        let hovered = self.hover_id.as_deref() == Some(box_id);
        let text = if filled || hovered {
            format!(" {label} ")
        } else {
            label.to_string()
        };
        let w = text.chars().count();
        self.hitboxes.push(HitBox {
            id: box_id.to_string(),
            y,
            x0: x,
            x1: x + w,
        });
        let color_fg = self.tone_fg(if hovered && tone == Tone::Muted {
            Tone::Primary
        } else {
            tone
        });
        let b = if bold || hovered { BOLD } else { "" };
        let fill = if hovered || filled {
            bg(self.theme.surface_hi)
        } else {
            String::new()
        };
        (format!("{fill}{b}{color_fg}{text}{RESET}"), x + w)
    }

    pub fn ensure_mod_db(&mut self) -> Arc<ModDb> {
        if let Some(ref db) = self.mod_db {
            return Arc::clone(db);
        }
        let db = Arc::new(ModDb::load(&default_mod_db_file()));
        self.mod_db = Some(Arc::clone(&db));
        db
    }

    pub fn open_new_recipe_builder(&mut self) {
        let db = self.ensure_mod_db();
        let mut ui = BuilderUi::new(BuilderSpec::default());
        ui.ensure_search(&db);
        self.editing_regex = false;
        self.naming_preset = false;
        self.builder = Some(ui);
    }

    pub fn open_edit_recipe_builder(&mut self, idx: usize) -> bool {
        let Some(rec) = self.recipes.get(idx).cloned() else {
            return false;
        };
        let spec = infer_builder_spec_from_recipe(&rec);
        let db = self.ensure_mod_db();
        let mut ui = BuilderUi::new(spec);
        ui.ensure_search(&db);
        self.editing_regex = false;
        self.naming_preset = false;
        self.builder = Some(ui);
        true
    }

    pub fn delete_custom_recipe(&mut self, idx: usize) {
        let Some(rec) = self.recipes.get(idx).cloned() else {
            return;
        };
        if rec.is_builtin {
            self.status_msg = "Built-in recipes cannot be deleted".into();
            self.status_tone = Tone::Warning;
            return;
        }
        match delete_recipe_json(&self.recipes_path, &rec.id) {
            Ok(true) => {
                let (recs, _) = load_recipes(&self.recipes_path, true, true);
                self.recipes = recs;
                if self.cfg.active_recipe_id == rec.id {
                    self.cfg.active_recipe_id = self
                        .recipes
                        .first()
                        .map(|r| r.id.clone())
                        .unwrap_or_default();
                    let _ = save_presets_config(&self.cfg, &self.presets_path);
                }
                self.selected_preset = self
                    .selected_preset
                    .min(self.recipes.len().saturating_sub(1));
                self.status_msg = format!("Deleted recipe '{}'", rec.name);
                self.status_tone = Tone::Muted;
            }
            Ok(false) => {
                self.status_msg = "Recipe not found in recipes.json".into();
                self.status_tone = Tone::Warning;
            }
            Err(e) => {
                self.status_msg = e;
                self.status_tone = Tone::Error;
            }
        }
    }

    pub fn save_builder_recipe(&mut self) -> Result<String, String> {
        let spec = {
            let Some(ref mut b) = self.builder else {
                return Err("Builder not open".into());
            };
            if b.editing_field == Some(BuilderTextField::Name) {
                b.spec.name = b.text_buf.trim().to_string();
                b.editing_field = None;
            }
            b.spec.clone()
        };
        let compiled = compile_builder_recipe(&spec)?;
        let saved_id = upsert_recipe_json(&self.recipes_path, compiled)?;
        let (recs, _) = load_recipes(&self.recipes_path, true, true);
        self.recipes = recs;
        if let Some(pos) = self.recipes.iter().position(|r| r.id == saved_id) {
            self.select_recipe(pos);
            self.selected_preset = pos;
        }
        let saved_name = self
            .active_recipe()
            .map(|r| r.name.clone())
            .unwrap_or(saved_id);
        self.builder = None;
        self.status_msg = format!("Saved recipe '{saved_name}' — ready for Test/F7");
        self.status_tone = Tone::Secondary;
        Ok(saved_name)
    }

    pub fn render(&mut self, width: usize, height: usize) -> String {
        if self.builder.is_some() {
            return self.render_builder(width, height);
        }
        let t = self.theme;
        let w = width.max(48);
        let h = height.max(12);
        let pad = 2usize;
        let inner_w = w - pad * 2;
        let margin = " ".repeat(pad);
        self.hitboxes.clear();
        let mut lines: Vec<String> = Vec::with_capacity(h);

        let f_primary = fg(t.primary);
        let f_text = fg(t.text);
        let f_muted = fg(t.muted);
        let f_sec = fg(t.secondary);
        let f_err = fg(t.error);
        let b_hi = bg(t.surface_hi);
        let b_edit = bg(t.surface_edit);

        // Row 0: Domain tabs (`Mods  Sockets  Recipes`) + Phase + Minimize `─` + Close `×`
        let y = 0;
        let phase_lbl = format!("● {}", self.phase_label());
        let phase_fg = self.tone_fg(self.phase_tone());
        let min_lbl = " ─ ";
        let close_lbl = " × ";
        let controls_len = if self.has_tray {
            min_lbl.chars().count() + close_lbl.chars().count()
        } else {
            close_lbl.chars().count()
        };
        let right0_len = phase_lbl.chars().count() + 2 + controls_len;

        let mut tab_x = pad;
        let mut tab_parts = String::new();
        let cur_tab = self.active_tab().to_string();
        for (idx, &tid) in VALID_TABS.iter().enumerate() {
            if idx > 0 {
                tab_parts.push(' ');
                tab_x += 1;
            }
            let pill_txt = format!(" {} ", tab_label(tid));
            let pill_w = pill_txt.chars().count();
            let box_id = format!("tab:{tid}");
            let is_cur = cur_tab == tid;
            let is_hov = self.hover_id.as_deref() == Some(box_id.as_str());
            self.hitboxes.push(HitBox {
                id: box_id,
                y,
                x0: tab_x,
                x1: tab_x + pill_w,
            });
            if is_cur {
                tab_parts.push_str(&format!("{b_hi}{f_primary}{BOLD}{pill_txt}{RESET}"));
            } else if is_hov {
                tab_parts.push_str(&format!("{b_hi}{f_text}{pill_txt}{RESET}"));
            } else {
                tab_parts.push_str(&format!("{f_muted}{pill_txt}{RESET}"));
            }
            tab_x += pill_w;
        }

        let gap0 = (pad + inner_w).saturating_sub(tab_x + right0_len).max(1);
        let mut rx0 = tab_x + gap0 + phase_lbl.chars().count() + 2;
        let phase_bold = if matches!(self.phase, Phase::Running | Phase::Hit | Phase::Error) {
            BOLD
        } else {
            ""
        };
        let phase_str = format!("{phase_fg}{phase_bold}{phase_lbl}{RESET}");
        let mut ctrl_str = String::new();
        if self.has_tray {
            let min_w = min_lbl.chars().count();
            let hov_min = self.hover_id.as_deref() == Some("minimize");
            self.hitboxes.push(HitBox {
                id: "minimize".into(),
                y,
                x0: rx0,
                x1: rx0 + min_w,
            });
            let min_style = if hov_min {
                format!("{b_hi}{f_primary}{BOLD}")
            } else {
                f_muted.clone()
            };
            ctrl_str.push_str(&format!("{min_style}{min_lbl}{RESET}"));
            rx0 += min_w;
        }
        let hov_x = self.hover_id.as_deref() == Some("close");
        self.hitboxes.push(HitBox {
            id: "close".into(),
            y,
            x0: rx0,
            x1: rx0 + close_lbl.chars().count(),
        });
        let x_style = if hov_x {
            format!("{b_hi}{f_err}{BOLD}")
        } else {
            f_muted.clone()
        };
        ctrl_str.push_str(&format!("{x_style}{close_lbl}{RESET}"));
        lines.push(format!(
            "{margin}{tab_parts}{}{phase_str}  {ctrl_str}",
            " ".repeat(gap0)
        ));

        // Row 1: Target input bar / naming preset / recipe description
        let y = 1;
        if cur_tab == "recipes" {
            let rec_opt = self.active_recipe().cloned();
            match rec_opt {
                None => {
                    lines.push(format!(
                        "{margin}{f_muted}No recipes found — click reload{RESET}"
                    ));
                }
                Some(rec) if !rec.uses_target() => {
                    let desc_raw = if rec.description.is_empty() {
                        format!("{} (configured in recipes.json)", rec.name)
                    } else {
                        rec.description.clone()
                    };
                    let desc = clip_chars(&desc_raw, inner_w.saturating_sub(2));
                    lines.push(format!(
                        "{margin}{f_primary}{BOLD}›{RESET} {f_muted}{desc}{RESET}"
                    ));
                }
                Some(_) => {
                    let field_w = inner_w.saturating_sub(2).max(10);
                    let t_disp = if self.editing_regex {
                        let start = self.edit_cursor.saturating_sub(field_w - 1);
                        let vis = char_slice(&self.edit_buf, start, start + field_w);
                        let cpos = self.edit_cursor - start;
                        let before = char_slice(&vis, 0, cpos);
                        let at = vis
                            .chars()
                            .nth(cpos)
                            .map(|c| c.to_string())
                            .unwrap_or_else(|| " ".into());
                        let after = char_slice(&vis, cpos + 1, usize::MAX);
                        let fill = field_w
                            .saturating_sub(before.chars().count() + 1 + after.chars().count());
                        format!(
                            "{b_edit}{f_text}{before}{REV}{at}{RESET}{b_edit}{f_text}{after}{}{RESET}",
                            " ".repeat(fill)
                        )
                    } else {
                        let vis = pad_right_chars(
                            &clip_chars(&self.active_recipe_target(), field_w),
                            field_w,
                        );
                        let hv = if self.hover_id.as_deref() == Some("regex_field") {
                            b_hi.as_str()
                        } else {
                            ""
                        };
                        format!("{hv}{f_text}{vis}{RESET}")
                    };
                    self.hitboxes.push(HitBox {
                        id: "regex_field".into(),
                        y,
                        x0: pad,
                        x1: pad + 2 + field_w,
                    });
                    lines.push(format!("{margin}{f_primary}{BOLD}›{RESET} {t_disp}"));
                }
            }
        } else if self.naming_preset {
            let prefix = "name › ";
            let save_ok = " save ";
            let field_w = inner_w
                .saturating_sub(prefix.chars().count() + save_ok.chars().count() + 1)
                .max(10);
            let field_disp = if !self.name_buf.is_empty() {
                let start = self.name_cursor.saturating_sub(field_w - 1);
                let vis = char_slice(&self.name_buf, start, start + field_w);
                let cpos = self.name_cursor - start;
                let before = char_slice(&vis, 0, cpos);
                let at = vis
                    .chars()
                    .nth(cpos)
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| " ".into());
                let after = char_slice(&vis, cpos + 1, usize::MAX);
                let fill =
                    field_w.saturating_sub(before.chars().count() + 1 + after.chars().count());
                format!(
                    "{b_edit}{f_text}{before}{REV}{at}{RESET}{b_edit}{f_text}{after}{}{RESET}",
                    " ".repeat(fill)
                )
            } else {
                let ph = clip_chars(
                    "Preset name (Enter = use target)",
                    field_w.saturating_sub(1),
                );
                let fill = field_w.saturating_sub(1 + ph.chars().count());
                format!(
                    "{b_edit}{REV} {RESET}{b_edit}{f_muted}{ph}{}{RESET}",
                    " ".repeat(fill)
                )
            };
            let rx = pad + prefix.chars().count() + field_w + 1;
            let hov_s = self.hover_id.as_deref() == Some("name_commit");
            self.hitboxes.push(HitBox {
                id: "name_commit".into(),
                y,
                x0: rx,
                x1: rx + save_ok.chars().count(),
            });
            let s_bg = if hov_s { b_hi.as_str() } else { "" };
            lines.push(format!(
                "{margin}{f_primary}{BOLD}{prefix}{RESET}{field_disp} {s_bg}{f_sec}{BOLD}{save_ok}{RESET}"
            ));
        } else {
            let current_regex = if self.editing_regex {
                self.edit_buf.clone()
            } else {
                self.cfg.active_regex.clone()
            };
            let trimmed = current_regex.trim();
            let is_sock = self.is_socket_currency();
            let already_saved = self.cfg.presets.iter().any(|p| {
                p.regex == trimmed
                    && p.currency == self.cfg.currency
                    && (is_sock || p.mode == self.cfg.mode)
            });
            let save_lbl = if !trimmed.is_empty() && !already_saved {
                " + save "
            } else {
                ""
            };
            let right_plain_len = if save_lbl.is_empty() {
                0
            } else {
                save_lbl.chars().count() + 1
            };
            let field_w = inner_w.saturating_sub(2 + right_plain_len).max(10);

            let regex_disp = if self.editing_regex {
                let start = self.edit_cursor.saturating_sub(field_w - 1);
                let vis = char_slice(&self.edit_buf, start, start + field_w);
                let cpos = self.edit_cursor - start;
                let before = char_slice(&vis, 0, cpos);
                let at = vis
                    .chars()
                    .nth(cpos)
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| " ".into());
                let after = char_slice(&vis, cpos + 1, usize::MAX);
                let fill =
                    field_w.saturating_sub(before.chars().count() + 1 + after.chars().count());
                format!(
                    "{b_edit}{f_text}{before}{REV}{at}{RESET}{b_edit}{f_text}{after}{}{RESET}",
                    " ".repeat(fill)
                )
            } else {
                let vis = pad_right_chars(&clip_chars(&self.cfg.active_regex, field_w), field_w);
                let hv = if self.hover_id.as_deref() == Some("regex_field") {
                    b_hi.as_str()
                } else {
                    ""
                };
                format!("{hv}{f_text}{vis}{RESET}")
            };

            self.hitboxes.push(HitBox {
                id: "regex_field".into(),
                y,
                x0: pad,
                x1: pad + 2 + field_w,
            });

            if !save_lbl.is_empty() {
                let rx = pad + 2 + field_w + 1;
                let hov_s = self.hover_id.as_deref() == Some("regex_save");
                self.hitboxes.push(HitBox {
                    id: "regex_save".into(),
                    y,
                    x0: rx,
                    x1: rx + save_lbl.chars().count(),
                });
                let s_bg = if hov_s { b_hi.as_str() } else { "" };
                let s_fg = if hov_s { &f_primary } else { &f_muted };
                lines.push(format!(
                    "{margin}{f_primary}{BOLD}›{RESET} {regex_disp} {s_bg}{s_fg}{save_lbl}{RESET}"
                ));
            } else {
                lines.push(format!("{margin}{f_primary}{BOLD}›{RESET} {regex_disp}"));
            }
        }

        // Row 2: dashed separator
        lines.push(format!("{margin}{f_muted}{}{RESET}", "╌".repeat(inner_w)));

        // Row 3: Action buttons + settings chips
        let y = 3;
        let ax = pad;
        let (start_txt, start_tone) = if self.phase == Phase::Running {
            ("■ Pause", Tone::Warning)
        } else {
            ("▶ Start", Tone::Secondary)
        };
        let (p_start, ax) = self.pill("btn_start", start_txt, y, ax, start_tone, true, true);
        let cal_tone = if self.phase == Phase::Cal {
            Tone::Tertiary
        } else {
            Tone::Text
        };
        let (p_cal, ax) = self.pill("btn_cal", "⌖ Calibrate", y, ax + 1, cal_tone, false, true);
        let test_tone = if self.phase == Phase::Test {
            Tone::Tertiary
        } else {
            Tone::Text
        };
        let (p_test, ax) = self.pill("btn_test", "✓ Test", y, ax + 1, test_tone, false, true);

        let setting_items: Vec<(&str, String, Tone)> = if cur_tab == "recipes" {
            vec![
                ("chip_new_recipe", "+ new".into(), Tone::Secondary),
                ("chip_edit_recipe", "✎ edit".into(), Tone::Primary),
                ("chip_reload", "↻ reload".into(), Tone::Muted),
                ("chip_rolls", self.cfg.max_rolls.to_string(), Tone::Muted),
                (
                    "chip_delay",
                    format!("{}ms", self.cfg.delay_ms),
                    Tone::Muted,
                ),
            ]
        } else if cur_tab == "sockets" {
            vec![
                (
                    "chip_currency",
                    self.cfg.currency.short_tag().into(),
                    Tone::Primary,
                ),
                ("chip_rolls", self.cfg.max_rolls.to_string(), Tone::Muted),
                (
                    "chip_delay",
                    format!("{}ms", self.cfg.delay_ms),
                    Tone::Muted,
                ),
            ]
        } else {
            let frac_lbl = if self.cfg.include_fractured {
                "frac"
            } else {
                "nofrac"
            };
            vec![
                (
                    "chip_currency",
                    self.cfg.currency.tab_label().to_ascii_lowercase(),
                    Tone::Primary,
                ),
                ("chip_mode", self.cfg.mode.as_str().into(), Tone::Tertiary),
                ("chip_rolls", self.cfg.max_rolls.to_string(), Tone::Muted),
                (
                    "chip_delay",
                    format!("{}ms", self.cfg.delay_ms),
                    Tone::Muted,
                ),
                (
                    "chip_frac",
                    frac_lbl.into(),
                    if self.cfg.include_fractured {
                        Tone::Warning
                    } else {
                        Tone::Muted
                    },
                ),
            ]
        };

        let settings_plain_len: usize = setting_items
            .iter()
            .map(|(_, l, _)| l.chars().count())
            .sum::<usize>()
            + 3 * setting_items.len().saturating_sub(1);
        let gap_s = (pad + inner_w) as isize - ax as isize - settings_plain_len as isize;

        let render_settings = |sy: usize, start_x: usize, state: &mut Self| -> String {
            let mut sx = start_x;
            let mut parts = String::new();
            for (idx, (sid, slbl, stone)) in setting_items.iter().enumerate() {
                if idx > 0 {
                    parts.push_str(&format!("{f_muted} · {RESET}"));
                    sx += 3;
                }
                let sw = slbl.chars().count();
                let hov = state.hover_id.as_deref() == Some(*sid);
                state.hitboxes.push(HitBox {
                    id: (*sid).to_string(),
                    y: sy,
                    x0: sx,
                    x1: sx + sw,
                });
                let scol = state.tone_fg(if hov { Tone::Primary } else { *stone });
                let sbg = if hov { b_hi.as_str() } else { "" };
                let sb = if hov { BOLD } else { "" };
                parts.push_str(&format!("{sbg}{sb}{scol}{slbl}{RESET}"));
                sx += sw;
            }
            parts
        };

        if gap_s >= 2 {
            let g = gap_s as usize;
            let s_str = render_settings(y, ax + g, self);
            lines.push(format!(
                "{margin}{p_start} {p_cal} {p_test}{}{s_str}",
                " ".repeat(g)
            ));
            lines.push(String::new());
        } else {
            lines.push(format!("{margin}{p_start} {p_cal} {p_test}"));
            let s_str = render_settings(y + 1, pad, self);
            lines.push(format!("{margin}{s_str}"));
        }

        // Rows 5-7: Status / mods / decision with `▎` accent bar
        let accent_tone = if self.phase != Phase::Idle {
            self.phase_tone()
        } else {
            self.status_tone
        };
        let accent_fg = self.tone_fg(accent_tone);

        let coords_txt = if cur_tab == "recipes" {
            match self.active_recipe() {
                None => "no recipe".into(),
                Some(rec) => match self.coords {
                    Some(ref c) => c.format_for_orbs(&rec.orbs),
                    None => format!("uncalibrated ({} orbs)", rec.orbs.len()),
                },
            }
        } else if let Some(ref c) = self.coords {
            c.format_for_currency(self.cfg.currency)
        } else {
            format!("uncalibrated ({})", self.cfg.currency.short_tag())
        };

        let left_stat = if self.rolls > 0 {
            if cur_tab == "recipes" && !self.spent_summary.is_empty() {
                format!("Step {} · {}", self.rolls, self.spent_summary)
            } else {
                format!(
                    "{} / {} rolls  ·  {:.1}/s",
                    self.rolls, self.cfg.max_rolls, self.rate
                )
            }
        } else {
            self.status_msg.clone()
        };

        let stat_fg = self.tone_fg(if self.rolls > 0 {
            Tone::Text
        } else {
            self.status_tone
        });
        let left_w = left_stat.chars().count();
        let coords_w = coords_txt.chars().count();
        if left_w + 2 + coords_w <= inner_w.saturating_sub(2) {
            let stat_gap = inner_w - 2 - left_w - coords_w;
            lines.push(format!(
                "{margin}{accent_fg}▎{RESET} {stat_fg}{left_stat}{RESET}{}{f_muted}{coords_txt}{RESET}",
                " ".repeat(stat_gap)
            ));
        } else {
            lines.push(format!(
                "{margin}{accent_fg}▎{RESET} {stat_fg}{}{RESET}",
                clip_chars(&left_stat, inner_w.saturating_sub(2))
            ));
        }

        let mod_fg = if self.phase == Phase::Hit {
            &f_sec
        } else {
            &f_text
        };
        if !self.mod_lines.is_empty() {
            lines.push(format!(
                "{margin}{accent_fg}▎{RESET} {mod_fg}{}{RESET}",
                clip_chars(&self.mod_lines[0], inner_w.saturating_sub(2))
            ));
            if self.mod_lines.len() > 1 {
                lines.push(format!(
                    "{margin}{accent_fg}▎{RESET} {mod_fg}{}{RESET}",
                    clip_chars(&self.mod_lines[1], inner_w.saturating_sub(2))
                ));
            } else {
                let sfg = self.tone_fg(self.status_tone);
                let sclip = clip_chars(&self.status_msg, inner_w.saturating_sub(2));
                lines.push(format!("{margin}{accent_fg}▎{RESET} {sfg}{sclip}{RESET}"));
            }
        } else {
            let idle_tip = if cur_tab == "recipes" {
                "Hover item & Test for dry-run preview, or press F7"
            } else {
                "Hover item & Test, or press F7 to start"
            };
            lines.push(format!(
                "{margin}{f_muted}▎{RESET} {f_muted}{}{RESET}",
                clip_chars(idle_tip, inner_w.saturating_sub(2))
            ));
            lines.push(String::new());
        }

        // Row 8: List separator with scroll indicator when overflowing
        let list_start_y = lines.len() + 1;
        let list_slots = h.saturating_sub(list_start_y + 2).max(1);
        let total_items = self.list_len();
        let max_scroll = total_items.saturating_sub(list_slots);
        self.preset_scroll = self.preset_scroll.min(max_scroll);

        if total_items > list_slots {
            let first_vis = self.preset_scroll + 1;
            let last_vis = total_items.min(self.preset_scroll + list_slots);
            let sc_lbl = format!(" {first_vis}-{last_vis}/{total_items} ↕");
            let dashes = inner_w.saturating_sub(sc_lbl.chars().count()).max(4);
            lines.push(format!(
                "{margin}{f_muted}{}{f_primary}{sc_lbl}{RESET}",
                "╌".repeat(dashes)
            ));
        } else {
            lines.push(format!("{margin}{f_muted}{}{RESET}", "╌".repeat(inner_w)));
        }

        // Rows 9..h-2: Recipes or Presets list
        if cur_tab == "recipes" {
            let active_id = self.active_recipe().map(|r| r.id.clone());
            for slot in 0..list_slots {
                let py = list_start_y + slot;
                let ridx = self.preset_scroll + slot;
                if ridx >= self.recipes.len() {
                    lines.push(String::new());
                    continue;
                }
                let r = &self.recipes[ridx];
                let is_active = active_id.as_deref() == Some(r.id.as_str());
                let is_custom = !r.is_builtin;
                let row_id = format!("recipe:{ridx}");
                let edit_id = format!("recipe_edit:{ridx}");
                let del_id = format!("recipe_del:{ridx}");
                let is_hovered = self.hover_id.as_deref() == Some(row_id.as_str())
                    || self.hover_id.as_deref() == Some(edit_id.as_str())
                    || self.hover_id.as_deref() == Some(del_id.as_str())
                    || ridx == self.selected_preset;

                // Always show `✎` edit on every recipe; also show `×` delete on custom recipes
                let actions_w = if is_custom { 6 } else { 3 };
                let body_w = inner_w.saturating_sub(actions_w).max(12);
                self.hitboxes.push(HitBox {
                    id: row_id.clone(),
                    y: py,
                    x0: pad,
                    x1: pad + body_w,
                });
                let mut ax = pad + body_w;
                self.hitboxes.push(HitBox {
                    id: edit_id.clone(),
                    y: py,
                    x0: ax,
                    x1: ax + 3,
                });
                ax += 3;
                if is_custom {
                    self.hitboxes.push(HitBox {
                        id: del_id.clone(),
                        y: py,
                        x0: ax,
                        x1: ax + 3,
                    });
                }

                let sel_glyph = if is_hovered {
                    format!("{f_primary}░{RESET}")
                } else {
                    " ".into()
                };
                let def_glyph = if is_active {
                    format!("{f_primary}◇{RESET}")
                } else {
                    " ".into()
                };
                let avail = body_w.saturating_sub(4).max(8);

                let orbs_txt = r
                    .orbs
                    .iter()
                    .map(|o| orb_short_name(o).to_ascii_lowercase())
                    .collect::<Vec<_>>()
                    .join(", ");
                let name_max = avail
                    .saturating_sub(orbs_txt.chars().count().min(avail / 2) + 2)
                    .max(10);
                let name_txt = clip_chars(&r.name, name_max);
                let orbs_max = avail.saturating_sub(name_txt.chars().count() + 2);
                let orbs_disp = if orbs_max >= 4 {
                    clip_chars(&orbs_txt, orbs_max)
                } else {
                    String::new()
                };

                let row_bg = if self.hover_id.as_deref() == Some(row_id.as_str()) {
                    b_hi.as_str()
                } else {
                    ""
                };
                let nb = if is_active { BOLD } else { "" };
                let body_str = if !orbs_disp.is_empty() {
                    let rgap = avail
                        .saturating_sub(name_txt.chars().count() + orbs_disp.chars().count())
                        .max(2);
                    format!(
                        "{row_bg}{sel_glyph} {def_glyph} {f_text}{nb}{name_txt}{RESET}{row_bg}{}{f_muted}{orbs_disp}{RESET}",
                        " ".repeat(rgap)
                    )
                } else {
                    let rpad = avail.saturating_sub(name_txt.chars().count());
                    format!(
                        "{row_bg}{sel_glyph} {def_glyph} {f_text}{nb}{name_txt}{RESET}{row_bg}{}{RESET}",
                        " ".repeat(rpad)
                    )
                };

                let mut act_str = String::new();
                let e_str = if self.hover_id.as_deref() == Some(edit_id.as_str()) {
                    format!("{b_hi}{f_primary}{BOLD} ✎ {RESET}")
                } else if is_hovered || is_active {
                    format!("{f_muted} ✎ {RESET}")
                } else {
                    "   ".into()
                };
                act_str.push_str(&e_str);
                if is_custom {
                    let d_str = if self.hover_id.as_deref() == Some(del_id.as_str()) {
                        format!("{b_hi}{f_err}{BOLD} × {RESET}")
                    } else if is_hovered {
                        format!("{f_muted} × {RESET}")
                    } else {
                        "   ".into()
                    };
                    act_str.push_str(&d_str);
                }
                lines.push(format!("{margin}{body_str}{act_str}"));
            }
        } else {
            let vis_presets: Vec<(usize, Preset)> = self
                .visible_presets()
                .into_iter()
                .map(|(i, p)| (i, p.clone()))
                .collect();
            let total_p = vis_presets.len();
            self.preset_scroll = self.preset_scroll.min(total_p.saturating_sub(list_slots));
            let is_sock = self.is_socket_currency();

            for slot in 0..list_slots {
                let py = list_start_y + slot;
                let vidx = self.preset_scroll + slot;
                if vidx >= total_p {
                    lines.push(String::new());
                    continue;
                }
                let (real_idx, ref p) = vis_presets[vidx];
                let is_active = p.regex == self.cfg.active_regex
                    && p.currency == self.cfg.currency
                    && (is_sock || p.mode == self.cfg.mode);
                let row_id = format!("preset:{real_idx}");
                let del_id = format!("preset_del:{real_idx}");
                let is_hovered = self.hover_id.as_deref() == Some(row_id.as_str())
                    || self.hover_id.as_deref() == Some(del_id.as_str())
                    || vidx == self.selected_preset;

                let del_w = 3usize;
                let del_x = pad + inner_w.saturating_sub(del_w);
                let body_w = inner_w.saturating_sub(del_w + 1).max(10);
                self.hitboxes.push(HitBox {
                    id: row_id.clone(),
                    y: py,
                    x0: pad,
                    x1: pad + body_w,
                });
                self.hitboxes.push(HitBox {
                    id: del_id.clone(),
                    y: py,
                    x0: del_x,
                    x1: del_x + del_w,
                });

                let sel_glyph = if is_hovered {
                    format!("{f_primary}░{RESET}")
                } else {
                    " ".into()
                };
                let def_glyph = if is_active {
                    format!("{f_primary}◇{RESET}")
                } else {
                    " ".into()
                };
                let avail = body_w.saturating_sub(4).max(6);

                let show_tag =
                    (cur_tab == "mods" && p.currency != CurrencyKind::Alt) || cur_tab == "sockets";
                let tag_txt = if show_tag {
                    format!(" [{}]", p.currency.short_tag())
                } else {
                    String::new()
                };
                let tag_w = tag_txt.chars().count();
                let name_max = (avail / 2).saturating_sub(tag_w).max(8);
                let name_txt = clip_chars(&p.name, name_max);
                let reg_max = avail.saturating_sub(name_txt.chars().count() + tag_w + 2);
                let reg_txt = if reg_max >= 4 {
                    clip_chars(&p.regex, reg_max)
                } else {
                    String::new()
                };

                let row_bg = if self.hover_id.as_deref() == Some(row_id.as_str()) {
                    b_hi.as_str()
                } else {
                    ""
                };
                let tag_disp = if !tag_txt.is_empty() {
                    format!("{row_bg}{f_muted}{tag_txt}{RESET}")
                } else {
                    String::new()
                };
                let nb = if is_active { BOLD } else { "" };
                let body_str = if !reg_txt.is_empty() && reg_txt != name_txt {
                    let rgap = avail
                        .saturating_sub(name_txt.chars().count() + tag_w + reg_txt.chars().count())
                        .max(2);
                    format!(
                        "{row_bg}{sel_glyph} {def_glyph} {f_text}{nb}{name_txt}{RESET}{tag_disp}{row_bg}{}{f_muted}{reg_txt}{RESET}",
                        " ".repeat(rgap)
                    )
                } else {
                    let rpad = avail.saturating_sub(name_txt.chars().count() + tag_w);
                    format!(
                        "{row_bg}{sel_glyph} {def_glyph} {f_text}{nb}{name_txt}{RESET}{tag_disp}{row_bg}{}{RESET}",
                        " ".repeat(rpad)
                    )
                };

                let del_str = if self.hover_id.as_deref() == Some(del_id.as_str()) {
                    format!("{b_hi}{f_err}{BOLD} × {RESET}")
                } else if self.hover_id.as_deref() == Some(row_id.as_str()) {
                    format!("{f_muted} × {RESET}")
                } else {
                    "   ".into()
                };
                lines.push(format!("{margin}{body_str} {del_str}"));
            }
        }

        while lines.len() < h - 1 {
            lines.push(String::new());
        }

        let tk = self.toggle_key.to_ascii_uppercase();
        let ck = self.capture_key.to_ascii_uppercase();
        let hint = if self.naming_preset {
            "Type preset name · Enter save · Esc cancel".to_string()
        } else if self.editing_regex {
            if cur_tab == "recipes" {
                "Enter apply · Ctrl+V paste · Esc cancel".to_string()
            } else {
                "Enter apply · Ctrl+S save preset · Ctrl+V paste · Esc cancel".to_string()
            }
        } else if self.phase == Phase::Cal {
            format!("{ck} capture cursor in PoE · Esc cancel")
        } else if self.phase == Phase::Test {
            format!("{ck} test hovered item in PoE · Esc stop")
        } else if cur_tab == "recipes" {
            if self.has_tray {
                format!(
                    "Tab switch · {tk} start/pause · Esc tray · Ctrl+Q quit · r-click Cal = all"
                )
            } else {
                format!(
                    "Tab switch · {tk} start/pause · r-click Calibrate = all orbs · recipes.json"
                )
            }
        } else if self.has_tray {
            format!("Tab switch · {tk} start/pause · Ctrl+S save · Esc tray · Ctrl+Q quit")
        } else {
            format!("Tab switch · {tk} start/pause · Ctrl+S save preset · Super+P hide")
        };
        lines.push(format!(
            "{margin}{f_muted}{}{RESET}",
            clip_chars(&hint, inner_w)
        ));

        let mut out = String::with_capacity(4096);
        for (idx, line) in lines.iter().take(h).enumerate() {
            out.push_str(&format!("\x1b[{};1H{line}\x1b[K", idx + 1));
        }
        out.push_str("\x1b[J");
        out
    }

    pub fn hit_at(&self, x: usize, y: usize) -> Option<String> {
        self.hitboxes
            .iter()
            .find(|b| b.contains(x, y))
            .map(|b| b.id.clone())
    }

    pub fn handle_mouse(&mut self, ev: MouseEv, visible_slots: usize) -> Option<String> {
        if self.builder.is_some() {
            return self.handle_builder_mouse(ev, visible_slots);
        }
        match ev.kind {
            MouseKind::Hover => {
                self.hover_id = self.hit_at(ev.x, ev.y);
                return None;
            }
            MouseKind::WheelUp => {
                self.scroll_presets(-1, visible_slots);
                return None;
            }
            MouseKind::WheelDown => {
                self.scroll_presets(1, visible_slots);
                return None;
            }
            MouseKind::Right => {
                let target = self.hit_at(ev.x, ev.y);
                if target.as_deref() == Some("chip_currency") {
                    self.cycle_currency(-1);
                    return None;
                }
                if target.as_deref() == Some("btn_cal") {
                    self.editing_regex = false;
                    return Some("calibrate_all".into());
                }
                if self.naming_preset {
                    self.naming_preset = false;
                    return None;
                }
                if self.editing_regex {
                    self.editing_regex = false;
                    return None;
                }
                if self.phase.is_active() {
                    return Some("stop_active".into());
                }
                return None;
            }
            MouseKind::Left => {}
        }

        let Some(target) = self.hit_at(ev.x, ev.y) else {
            if self.naming_preset {
                self.naming_preset = false;
            } else if self.editing_regex {
                self.commit_edit_regex();
            }
            return None;
        };

        if target == "minimize" {
            return Some("minimize".into());
        }
        if target == "close" {
            return Some(if self.has_tray {
                "quit_app".into()
            } else {
                "close".into()
            });
        }
        if let Some(tab) = target.strip_prefix("tab:") {
            self.set_tab(tab);
            return None;
        }
        if target == "name_commit" {
            self.commit_save_preset();
            return None;
        }
        if target == "regex_field" {
            self.naming_preset = false;
            self.begin_edit_regex();
            return None;
        }
        if target == "regex_save" {
            self.begin_save_preset();
            return None;
        }
        if target == "chip_currency" {
            self.cycle_currency(1);
            return None;
        }
        if target == "chip_new_recipe" {
            self.open_new_recipe_builder();
            return Some("builder_open".into());
        }
        if target == "chip_edit_recipe" {
            let idx = self
                .recipes
                .iter()
                .position(|r| r.id == self.cfg.active_recipe_id)
                .unwrap_or(self.selected_preset);
            if self.open_edit_recipe_builder(idx) {
                return Some("builder_open".into());
            }
            return None;
        }
        if target == "chip_reload" {
            self.reload_recipes();
            return None;
        }
        if target == "chip_mode" {
            self.cycle_mode();
            return None;
        }
        if target == "chip_rolls" {
            self.cycle_max_rolls();
            return None;
        }
        if target == "chip_delay" {
            self.cycle_delay();
            return None;
        }
        if target == "chip_frac" {
            self.toggle_fractured();
            return None;
        }
        if target == "btn_start" {
            if self.editing_regex && !self.commit_edit_regex() {
                return None;
            }
            return Some(if self.phase == Phase::Running {
                "pause".into()
            } else {
                "start".into()
            });
        }
        if target == "btn_cal" {
            self.editing_regex = false;
            return Some("calibrate".into());
        }
        if target == "btn_test" {
            if self.editing_regex && !self.commit_edit_regex() {
                return None;
            }
            return Some("test".into());
        }
        if let Some(rest) = target.strip_prefix("recipe_edit:") {
            if let Ok(idx) = rest.parse::<usize>()
                && self.open_edit_recipe_builder(idx)
            {
                return Some("builder_open".into());
            }
            return None;
        }
        if let Some(rest) = target.strip_prefix("recipe_del:") {
            if let Ok(idx) = rest.parse::<usize>() {
                self.delete_custom_recipe(idx);
            }
            return None;
        }
        if let Some(rest) = target.strip_prefix("recipe:") {
            if let Ok(idx) = rest.parse::<usize>() {
                self.select_recipe(idx);
            }
            return None;
        }
        if let Some(rest) = target.strip_prefix("preset:") {
            if let Ok(idx) = rest.parse::<usize>() {
                self.load_preset(idx);
            }
            return None;
        }
        if let Some(rest) = target.strip_prefix("preset_del:") {
            if let Ok(idx) = rest.parse::<usize>() {
                self.delete_preset(idx);
            }
            return None;
        }
        None
    }

    pub fn handle_key(
        &mut self,
        key: &str,
        clipboard_text: &str,
        visible_slots: usize,
    ) -> Option<String> {
        if key == "ctrl_c" {
            return Some("close".into());
        }
        if self.builder.is_some() {
            return self.handle_builder_key(key, clipboard_text, visible_slots);
        }
        if key == "ctrl_n"
            && self.active_tab() == "recipes"
            && !self.editing_regex
            && !self.naming_preset
        {
            self.open_new_recipe_builder();
            return Some("builder_open".into());
        }

        if self.naming_preset {
            match key {
                "esc" => {
                    self.naming_preset = false;
                    self.status_msg = "Save cancelled".into();
                    self.status_tone = Tone::Muted;
                }
                "enter" => {
                    self.commit_save_preset();
                }
                "backspace" => backspace_at_char(&mut self.name_buf, &mut self.name_cursor),
                "delete" => delete_at_char(&mut self.name_buf, self.name_cursor),
                "left" => self.name_cursor = self.name_cursor.saturating_sub(1),
                "right" => {
                    self.name_cursor = (self.name_cursor + 1).min(self.name_buf.chars().count())
                }
                "home" => self.name_cursor = 0,
                "end" => self.name_cursor = self.name_buf.chars().count(),
                "ctrl_u" => {
                    self.name_buf.clear();
                    self.name_cursor = 0;
                }
                "ctrl_v" => {
                    let clean = clipboard_text
                        .replace('\r', "")
                        .replace('\n', " ")
                        .trim()
                        .to_string();
                    if !clean.is_empty() {
                        insert_at_char(&mut self.name_buf, &mut self.name_cursor, &clean);
                    }
                }
                other
                    if other.chars().count() == 1
                        && !other.chars().next().unwrap().is_control() =>
                {
                    insert_at_char(&mut self.name_buf, &mut self.name_cursor, other);
                }
                _ => {}
            }
            return None;
        }

        if key == "ctrl_q" {
            return Some(if self.has_tray {
                "quit_app".into()
            } else {
                "close".into()
            });
        }
        if key == "ctrl_s" {
            self.begin_save_preset();
            return None;
        }
        if key == "tab" {
            self.cycle_tab(1);
            return None;
        }
        if key == "shift_tab" {
            self.cycle_tab(-1);
            return None;
        }

        if !self.editing_regex {
            match key {
                "esc" => {
                    return Some(if self.phase.is_active() {
                        "stop_active".into()
                    } else if self.has_tray {
                        "minimize".into()
                    } else {
                        "close".into()
                    });
                }
                "up" => {
                    let total = self.list_len();
                    if total > 0 {
                        self.selected_preset = self.selected_preset.saturating_sub(1);
                        if self.selected_preset < self.preset_scroll {
                            self.preset_scroll = self.selected_preset;
                        }
                    }
                    return None;
                }
                "down" => {
                    let total = self.list_len();
                    if total > 0 {
                        self.selected_preset = (self.selected_preset + 1).min(total - 1);
                        let vs = visible_slots.max(1);
                        if self.selected_preset >= self.preset_scroll + vs {
                            self.preset_scroll = self.selected_preset + 1 - vs;
                        }
                    }
                    return None;
                }
                "enter" => {
                    if self.active_tab() == "recipes" {
                        if self.selected_preset < self.recipes.len() {
                            self.select_recipe(self.selected_preset);
                        }
                    } else {
                        let vis_idx = self
                            .visible_presets()
                            .get(self.selected_preset)
                            .map(|(i, _)| *i);
                        if let Some(real_idx) = vis_idx {
                            self.load_preset(real_idx);
                        }
                    }
                    return None;
                }
                "delete" if self.active_tab() != "recipes" => {
                    let vis_idx = self
                        .visible_presets()
                        .get(self.selected_preset)
                        .map(|(i, _)| *i);
                    if let Some(real_idx) = vis_idx {
                        self.delete_preset(real_idx);
                    }
                    return None;
                }
                "backspace" | "ctrl_u" | "ctrl_v" | "left" | "right" | "home" | "end" => {
                    if self.active_tab() == "recipes"
                        && self.active_recipe().is_none_or(|r| !r.uses_target())
                    {
                        return None;
                    }
                    self.begin_edit_regex();
                }
                other
                    if other.chars().count() == 1
                        && !other.chars().next().unwrap().is_control() =>
                {
                    if self.active_tab() == "recipes"
                        && self.active_recipe().is_none_or(|r| !r.uses_target())
                    {
                        return None;
                    }
                    self.begin_edit_regex();
                }
                _ => return None,
            }
        }

        match key {
            "esc" => {
                self.editing_regex = false;
                self.status_msg = "Edit cancelled".into();
                self.status_tone = Tone::Muted;
            }
            "enter" => {
                self.commit_edit_regex();
            }
            "backspace" => backspace_at_char(&mut self.edit_buf, &mut self.edit_cursor),
            "delete" => delete_at_char(&mut self.edit_buf, self.edit_cursor),
            "left" => self.edit_cursor = self.edit_cursor.saturating_sub(1),
            "right" => self.edit_cursor = (self.edit_cursor + 1).min(self.edit_buf.chars().count()),
            "home" => self.edit_cursor = 0,
            "end" => self.edit_cursor = self.edit_buf.chars().count(),
            "ctrl_u" => {
                self.edit_buf.clear();
                self.edit_cursor = 0;
            }
            "ctrl_v" => {
                let clean = clipboard_text
                    .replace('\r', "")
                    .replace('\n', " ")
                    .trim()
                    .to_string();
                if !clean.is_empty() {
                    insert_at_char(&mut self.edit_buf, &mut self.edit_cursor, &clean);
                }
            }
            other if other.chars().count() == 1 && !other.chars().next().unwrap().is_control() => {
                insert_at_char(&mut self.edit_buf, &mut self.edit_cursor, other);
            }
            _ => {}
        }
        None
    }

    fn render_builder(&mut self, width: usize, height: usize) -> String {
        let db = self.ensure_mod_db();
        if let Some(ref mut b) = self.builder {
            b.ensure_search(&db);
        }

        let t = self.theme;
        let w = width.max(58);
        let h = height.max(16);
        let pad = 2usize;
        let inner_w = w - pad * 2;
        let margin = " ".repeat(pad);
        self.hitboxes.clear();

        let f_primary = fg(t.primary);
        let f_sec = fg(t.secondary);
        let f_ter = fg(t.tertiary);
        let f_warn = fg(t.warning);
        let f_err = fg(t.error);
        let f_text = fg(t.text);
        let f_muted = fg(t.muted);
        let b_hi = bg(t.surface_hi);
        let b_edit = bg(t.surface_edit);

        let Some(b) = self.builder.clone() else {
            return String::new();
        };

        let mut lines: Vec<String> = Vec::with_capacity(h);

        // Row 0: Title + [Scan F9] + [Sync DB] + [Cancel]
        let y = 0;
        let title_str = format!("◆ Recipe Builder ({} mods)", db.mods.len());
        let scan_lbl = if b.scanning {
            "⌖ F9 in PoE…"
        } else {
            "⌖ Scan F9"
        };
        let sync_lbl = if b.syncing_db {
            "↻ Syncing…"
        } else {
            "↻ Sync DB"
        };
        let cancel_lbl = "Cancel";
        let right_w = (scan_lbl.chars().count() + 2)
            + 1
            + (sync_lbl.chars().count() + 2)
            + 1
            + (cancel_lbl.chars().count() + 2);
        let title_clip = clip_chars(&title_str, inner_w.saturating_sub(right_w + 2));
        let gap0 = inner_w
            .saturating_sub(title_clip.chars().count() + right_w)
            .max(1);
        let rx = pad + title_clip.chars().count() + gap0;
        let (p_scan, rx) = self.pill(
            "b_scan",
            scan_lbl,
            y,
            rx,
            if b.scanning {
                Tone::Warning
            } else {
                Tone::Tertiary
            },
            b.scanning,
            true,
        );
        let (p_sync, rx) = self.pill("b_sync_db", sync_lbl, y, rx + 1, Tone::Muted, false, true);
        let (p_cancel, _) = self.pill("b_cancel", cancel_lbl, y, rx + 1, Tone::Error, false, true);
        lines.push(format!(
            "{margin}{f_primary}{BOLD}{title_clip}{RESET}{}{p_scan} {p_sync} {p_cancel}",
            " ".repeat(gap0)
        ));

        // Row 1: Name field + [✓ Save]
        let y = 1;
        let save_txt = "✓ Save";
        let save_w = save_txt.chars().count() + 2;
        let prefix_lbl = "Name › ";
        let field_w = inner_w
            .saturating_sub(prefix_lbl.chars().count() + save_w + 1)
            .max(12);
        let name_disp = if b.editing_field == Some(BuilderTextField::Name) {
            let start = b.text_cursor.saturating_sub(field_w - 1);
            let vis = char_slice(&b.text_buf, start, start + field_w);
            let cpos = b.text_cursor - start;
            let before = char_slice(&vis, 0, cpos);
            let at = vis
                .chars()
                .nth(cpos)
                .map(|c| c.to_string())
                .unwrap_or_else(|| " ".into());
            let after = char_slice(&vis, cpos + 1, usize::MAX);
            let fill = field_w.saturating_sub(before.chars().count() + 1 + after.chars().count());
            format!(
                "{b_edit}{f_text}{before}{REV}{at}{RESET}{b_edit}{f_text}{after}{}{RESET}",
                " ".repeat(fill)
            )
        } else {
            let disp_src = if b.spec.name.trim().is_empty() {
                b.spec.effective_name()
            } else {
                b.spec.name.clone()
            };
            let vis = pad_right_chars(&clip_chars(&disp_src, field_w), field_w);
            let hv = if self.hover_id.as_deref() == Some("b_name") {
                b_hi.as_str()
            } else {
                ""
            };
            let col = if b.spec.name.trim().is_empty() {
                &f_muted
            } else {
                &f_text
            };
            format!("{hv}{col}{vis}{RESET}")
        };
        self.hitboxes.push(HitBox {
            id: "b_name".into(),
            y,
            x0: pad,
            x1: pad + prefix_lbl.chars().count() + field_w,
        });
        let sx = pad + prefix_lbl.chars().count() + field_w + 1;
        let (p_save, _) = self.pill("b_save", save_txt, y, sx, Tone::Secondary, true, true);
        lines.push(format!(
            "{margin}{f_primary}{BOLD}{prefix_lbl}{RESET}{name_disp} {p_save}"
        ));

        // Row 2: Separator
        lines.push(format!("{margin}{f_muted}{}{RESET}", "╌".repeat(inner_w)));

        // Row 3: Composable Orb checklist pills
        let y = 3;
        let mut x = pad + 6;
        let mut m_parts = format!("{f_muted}Orbs: {RESET}");
        for (i, &orb) in CraftOrb::ALL.iter().enumerate() {
            if i > 0 {
                m_parts.push(' ');
                x += 1;
            }
            let active = b.spec.has_orb(orb);
            let bid = format!("b_orb:{i}");
            let (p, nx) = self.pill(
                &bid,
                orb.short_label(),
                y,
                x,
                if active { Tone::Primary } else { Tone::Muted },
                active,
                active,
            );
            m_parts.push_str(&p);
            x = nx;
        }
        lines.push(format!("{margin}{m_parts}"));

        // Row 4: PoEDB Group + Base Sub-Type + ilvl
        let y = 4;
        let base_lbl = b
            .spec
            .profile_id
            .as_deref()
            .and_then(|id| db.profile_by_id(id))
            .map(|p| p.label.clone())
            .unwrap_or_else(|| "Any Base".into());
        let ilvl_lbl = b
            .spec
            .ilvl
            .map(|i| format!("ilvl {i}"))
            .unwrap_or_else(|| "ilvl Any".into());
        let mut r4 = format!("{f_muted}Base:   {RESET}");
        let mut x = pad + 8;
        let (p_grp, nx) = self.pill("b_group", &b.spec.group, y, x, Tone::Primary, true, false);
        r4.push_str(&p_grp);
        r4.push(' ');
        x = nx + 1;
        let (p_base, nx) = self.pill(
            "b_profile",
            &clip_chars(&base_lbl, 26),
            y,
            x,
            Tone::Tertiary,
            b.spec.profile_id.is_some(),
            false,
        );
        r4.push_str(&p_base);
        r4.push(' ');
        x = nx + 1;
        let (p_ilvl, _) = self.pill(
            "b_ilvl",
            &ilvl_lbl,
            y,
            x,
            if b.spec.ilvl.is_some() {
                Tone::Warning
            } else {
                Tone::Muted
            },
            b.spec.ilvl.is_some(),
            false,
        );
        r4.push_str(&p_ilvl);
        lines.push(format!("{margin}{r4}"));

        // Row 5: Match logic (OR / AND / Multi-group) + Default Tier + pDPS + 6 Influence toggles
        let y = 5;
        let multi_grp = b.spec.distinct_want_groups().len() >= 2;
        let tier_lbl = format!("Tier {}", format_tier(b.spec.default_max_tier));
        let dps_lbl = b
            .spec
            .min_pdps
            .map(|d| format!("pDPS {d}+"))
            .unwrap_or_else(|| "pDPS Off".into());
        let mut r5 = format!("{f_muted}Goal:   {RESET}");
        let mut x = pad + 8;
        let (p_ml, nx) = self.pill(
            "b_match_logic",
            b.spec.match_logic.label_for_groups(multi_grp),
            y,
            x,
            Tone::Primary,
            true,
            false,
        );
        r5.push_str(&p_ml);
        r5.push(' ');
        x = nx + 1;
        let (p_tr, nx) = self.pill("b_def_tier", &tier_lbl, y, x, Tone::Warning, true, false);
        r5.push_str(&p_tr);
        r5.push(' ');
        x = nx + 1;
        let (p_dp, nx) = self.pill(
            "b_pdps",
            &dps_lbl,
            y,
            x,
            if b.spec.min_pdps.is_some() {
                Tone::Secondary
            } else {
                Tone::Muted
            },
            b.spec.min_pdps.is_some(),
            false,
        );
        r5.push_str(&p_dp);
        r5.push_str(&format!("{f_muted} Inf:{RESET}"));
        x = nx + 5;
        for (ikey, short_i, _) in INFLUENCE_KEYS {
            if x + 4 > pad + inner_w {
                break;
            }
            let on = b.spec.influences.iter().any(|inf| inf == ikey);
            let bid = format!("b_inf:{ikey}");
            let (pi, nix) = self.pill(
                &bid,
                short_i,
                y,
                x,
                if on { Tone::Tertiary } else { Tone::Muted },
                on,
                on,
            );
            r5.push_str(&pi);
            x = nix;
        }
        lines.push(format!("{margin}{r5}"));

        // Row 6: Options toggles OR inline Custom Mod input bar
        let y = 6;
        if b.editing_field == Some(BuilderTextField::CustomRegex) {
            let mode_lbl = if b.custom_is_regex { "regex" } else { "plain" };
            let kind_lbl = b.custom_kind.as_str();
            let add_lbl = "+ Add";
            let mut x = pad;
            let (pm, nx) = self.pill("b_custom_mode", mode_lbl, y, x, Tone::Tertiary, true, false);
            x = nx + 1;
            let (pk, nx) = self.pill("b_custom_kind", kind_lbl, y, x, Tone::Primary, true, false);
            x = nx + 1;
            let add_w = add_lbl.chars().count() + 2;
            let cw = (pad + inner_w).saturating_sub(x + add_w + 3).max(10);
            let start = b.text_cursor.saturating_sub(cw - 1);
            let vis = char_slice(&b.text_buf, start, start + cw);
            let cpos = b.text_cursor - start;
            let before = char_slice(&vis, 0, cpos);
            let at = vis
                .chars()
                .nth(cpos)
                .map(|c| c.to_string())
                .unwrap_or_else(|| " ".into());
            let after = char_slice(&vis, cpos + 1, usize::MAX);
            let fill = cw.saturating_sub(before.chars().count() + 1 + after.chars().count());
            let c_disp = format!(
                "{b_edit}{f_text}{before}{REV}{at}{RESET}{b_edit}{f_text}{after}{}{RESET}",
                " ".repeat(fill)
            );
            let (pa, _) = self.pill(
                "b_custom_commit",
                add_lbl,
                y,
                x + 2 + cw + 1,
                Tone::Secondary,
                true,
                true,
            );
            lines.push(format!(
                "{margin}{pm} {pk} {f_primary}›{RESET} {c_disp} {pa}"
            ));
        } else {
            let mut r6 = format!("{f_muted}Opts:   {RESET}");
            let mut x = pad + 8;
            let opts_spec = [
                (
                    "b_opt_smart_aug",
                    "Smart Aug",
                    b.spec.smart_aug,
                    b.spec.has_orb(CraftOrb::Aug),
                ),
                ("b_opt_frac", "Frac", b.spec.include_fractured, true),
            ];
            for (oid, olbl, on, relevant) in opts_spec {
                let mark = if on { "✓" } else { " " };
                let txt = format!("[{mark}] {olbl}");
                let tone = if !relevant {
                    Tone::Muted
                } else if on {
                    Tone::Secondary
                } else {
                    Tone::Text
                };
                let (po, nx) = self.pill(oid, &txt, y, x, tone, false, false);
                r6.push_str(&po);
                r6.push(' ');
                x = nx + 1;
            }
            r6.push_str(&format!("{f_muted}Grp:{RESET}"));
            x += 4;
            for &gch in MOD_GROUPS {
                let on = b.active_mod_group == gch;
                let gid = format!("b_mgrp:{gch}");
                let glbl = gch.to_string();
                let (pg, ngx) = self.pill(
                    &gid,
                    &glbl,
                    y,
                    x,
                    if on { Tone::Primary } else { Tone::Muted },
                    on,
                    on,
                );
                r6.push_str(&pg);
                x = ngx;
            }
            let cust_lbl = "+ Custom";
            let cust_w = cust_lbl.chars().count() + 2;
            let gap = (pad + inner_w).saturating_sub(x + cust_w);
            let (pc, _) = self.pill(
                "b_open_custom",
                cust_lbl,
                y,
                x + gap,
                Tone::Primary,
                true,
                false,
            );
            r6.push_str(&" ".repeat(gap));
            r6.push_str(&pc);
            lines.push(format!("{margin}{r6}"));
        }

        // Rows 7..8: Selected mod chips (up to 2 wrapped rows)
        let mut chip_rows: Vec<String> = Vec::new();
        if b.spec.mods.is_empty() {
            chip_rows.push(format!(
                "{margin}{f_muted}Mods:   (none — l-click = Want into Grp {}, r-click = ! Exclude){RESET}",
                b.active_mod_group
            ));
            chip_rows.push(String::new());
        } else {
            let mut cur_line = format!("{margin}{f_muted}Mods:   {RESET}");
            let mut cx = pad + 8;
            let mut row_y = 7usize;
            for (midx, m) in b.spec.mods.iter().enumerate() {
                let is_want = m.role == ModRole::Want;
                let grp_w = if is_want { 2 } else { 0 }; // "A:"
                let badge = if is_want {
                    format!("{}·{}", short_mod_label(&m.label), format_tier(m.max_tier))
                } else {
                    format!("! {}", short_mod_label(&m.label))
                };
                let body_w = badge.chars().count() + 2;
                let total_w = grp_w + body_w + 3;
                if cx + total_w > pad + inner_w && cx > pad + 8 {
                    if row_y == 7 {
                        chip_rows.push(cur_line);
                        cur_line = format!("{margin}        ");
                        cx = pad + 8;
                        row_y = 8;
                    } else {
                        let rem = b.spec.mods.len() - midx;
                        cur_line.push_str(&format!("{f_muted}+{rem} more{RESET}"));
                        break;
                    }
                }
                if is_want {
                    let gcid = format!("b_chip_grp:{midx}");
                    let hov_g = self.hover_id.as_deref() == Some(gcid.as_str());
                    self.hitboxes.push(HitBox {
                        id: gcid,
                        y: row_y,
                        x0: cx,
                        x1: cx + 2,
                    });
                    let g_tone = match m.group {
                        'B' => Tone::Tertiary,
                        'C' => Tone::Warning,
                        _ => Tone::Primary,
                    };
                    let g_fg = self.tone_fg(g_tone);
                    let g_bg = if hov_g { b_hi.as_str() } else { "" };
                    cur_line.push_str(&format!("{g_bg}{g_fg}{BOLD}{}:{RESET}", m.group));
                    cx += 2;
                }
                let bid = format!("b_chip:{midx}");
                let did = format!("b_chip_del:{midx}");
                let tone = if is_want {
                    Tone::Secondary
                } else {
                    Tone::Error
                };
                let (pb, nx) = self.pill(&bid, &badge, row_y, cx, tone, true, false);
                let hov_d = self.hover_id.as_deref() == Some(did.as_str());
                self.hitboxes.push(HitBox {
                    id: did,
                    y: row_y,
                    x0: nx,
                    x1: nx + 2,
                });
                let d_style = if hov_d {
                    format!("{b_hi}{f_err}{BOLD}")
                } else {
                    f_muted.clone()
                };
                cur_line.push_str(&format!("{pb}{d_style}× {RESET} "));
                cx = nx + 3;
            }
            chip_rows.push(cur_line);
            while chip_rows.len() < 2 {
                chip_rows.push(String::new());
            }
        }
        lines.extend(chip_rows.into_iter().take(2));

        // Row 9: Search bar + Kind filter + scroll counter
        let y = 9;
        let kind_lbl = match b.kind_filter.as_deref() {
            Some("prefix") => "Prefix",
            Some("suffix") => "Suffix",
            _ => "All",
        };
        let list_start_y = 10usize;
        let list_slots = h.saturating_sub(list_start_y + 3).max(4);
        let total_rows = b.total_list_rows();
        let scroll = b.scroll.min(total_rows.saturating_sub(list_slots));
        let count_lbl = if total_rows > list_slots {
            format!(
                " {}-{}/{} ↕",
                scroll + 1,
                total_rows.min(scroll + list_slots),
                total_rows
            )
        } else {
            format!(" {total_rows} mods")
        };
        let kind_w = kind_lbl.chars().count() + 2;
        let s_pref = "🔍 › ";
        let s_field_w = inner_w
            .saturating_sub(s_pref.chars().count() + kind_w + count_lbl.chars().count() + 2)
            .max(12);
        let search_disp = if b.editing_field == Some(BuilderTextField::Search) {
            let start = b.text_cursor.saturating_sub(s_field_w - 1);
            let vis = char_slice(&b.text_buf, start, start + s_field_w);
            let cpos = b.text_cursor - start;
            let before = char_slice(&vis, 0, cpos);
            let at = vis
                .chars()
                .nth(cpos)
                .map(|c| c.to_string())
                .unwrap_or_else(|| " ".into());
            let after = char_slice(&vis, cpos + 1, usize::MAX);
            let fill = s_field_w.saturating_sub(before.chars().count() + 1 + after.chars().count());
            format!(
                "{b_edit}{f_text}{before}{REV}{at}{RESET}{b_edit}{f_text}{after}{}{RESET}",
                " ".repeat(fill)
            )
        } else {
            let src = if b.search_query.is_empty() {
                "Type to filter (e.g. phys, suppress, #spd, merciless)…".to_string()
            } else {
                b.search_query.clone()
            };
            let vis = pad_right_chars(&clip_chars(&src, s_field_w), s_field_w);
            let hv = if self.hover_id.as_deref() == Some("b_search") {
                b_hi.as_str()
            } else {
                ""
            };
            let col = if b.search_query.is_empty() {
                &f_muted
            } else {
                &f_text
            };
            format!("{hv}{col}{vis}{RESET}")
        };
        self.hitboxes.push(HitBox {
            id: "b_search".into(),
            y,
            x0: pad,
            x1: pad + s_pref.chars().count() + s_field_w,
        });
        let kx = pad + s_pref.chars().count() + s_field_w + 1;
        let (p_kind, _) = self.pill("b_kind", kind_lbl, y, kx, Tone::Tertiary, true, false);
        lines.push(format!(
            "{margin}{f_primary}{BOLD}{s_pref}{RESET}{search_disp} {p_kind}{f_muted}{count_lbl}{RESET}"
        ));

        // Rows 10..h-3: Scrollable PoEDB Mod Pool (Scanned Item Mods + RePoE DB hits)
        let n_scanned = b.scanned_mods.len();
        for slot in 0..list_slots {
            let py = list_start_y + slot;
            let ridx = scroll + slot;
            if ridx >= total_rows {
                lines.push(String::new());
                continue;
            }
            if ridx < n_scanned {
                let sc = &b.scanned_mods[ridx];
                let row_id = format!("b_scan_mod:{ridx}");
                let sid = format!("scan:{}", crate::recipe_builder::slugify_id(&sc.label));
                let sel_role = b.spec.mods.iter().find(|m| m.id == sid).map(|m| m.role);
                self.hitboxes.push(HitBox {
                    id: row_id.clone(),
                    y: py,
                    x0: pad,
                    x1: pad + inner_w,
                });
                let hov =
                    self.hover_id.as_deref() == Some(row_id.as_str()) || ridx == b.selected_row;
                let rbg = if self.hover_id.as_deref() == Some(row_id.as_str()) {
                    b_hi.as_str()
                } else {
                    ""
                };
                let mark = match sel_role {
                    Some(ModRole::Want) => format!("{f_sec}{BOLD}✓{RESET}"),
                    Some(ModRole::Exclude) => format!("{f_err}{BOLD}!{RESET}"),
                    None => format!("{f_muted}·{RESET}"),
                };
                let ktag = match sc.kind.as_str() {
                    "prefix" => format!("{f_primary}[P]{RESET}"),
                    "suffix" => format!("{f_ter}[S]{RESET}"),
                    _ => format!("{f_muted}[M]{RESET}"),
                };
                let tier_s = sc.tier.map(|t| format!("T{t}")).unwrap_or_default();
                let right = if !sc.mod_name.is_empty() {
                    format!("{tier_s} {}", sc.mod_name)
                } else {
                    tier_s
                };
                let avail_lbl = inner_w.saturating_sub(15 + right.chars().count()).max(12);
                let lbl = clip_chars(&sc.label, avail_lbl);
                let gap = inner_w
                    .saturating_sub(14 + lbl.chars().count() + right.chars().count())
                    .max(1);
                let cur_g = if hov {
                    format!("{f_primary}░{RESET}")
                } else {
                    " ".into()
                };
                lines.push(format!(
                    "{margin}{rbg}{cur_g} {mark} {f_ter}[Scan]{RESET} {ktag} {f_text}{lbl}{RESET}{rbg}{}{f_muted}{right}{RESET}",
                    " ".repeat(gap)
                ));
            } else {
                let hidx = ridx - n_scanned;
                let hit = &b.cached_hits[hidx];
                let entry = &db.mods[hit.entry_idx];
                let row_id = format!("b_db_mod:{}", hit.entry_idx);
                let sel_role = b
                    .spec
                    .mods
                    .iter()
                    .find(|m| m.id == entry.id)
                    .map(|m| m.role);
                self.hitboxes.push(HitBox {
                    id: row_id.clone(),
                    y: py,
                    x0: pad,
                    x1: pad + inner_w,
                });
                let hov =
                    self.hover_id.as_deref() == Some(row_id.as_str()) || ridx == b.selected_row;
                let rbg = if self.hover_id.as_deref() == Some(row_id.as_str()) {
                    b_hi.as_str()
                } else {
                    ""
                };
                let mark = match sel_role {
                    Some(ModRole::Want) => format!("{f_sec}{BOLD}✓{RESET}"),
                    Some(ModRole::Exclude) => format!("{f_err}{BOLD}!{RESET}"),
                    None => format!("{f_muted}·{RESET}"),
                };
                let ktag = if entry.kind == "prefix" {
                    format!("{f_primary}[P]{RESET}")
                } else {
                    format!("{f_ter}[S]{RESET}")
                };
                let src_badge = if entry.source != "base" {
                    let s2: String = entry.source.chars().take(2).collect();
                    format!("[{}]", s2.to_ascii_uppercase())
                } else {
                    String::new()
                };
                let tags_s = if entry.mod_tags.is_empty() {
                    String::new()
                } else {
                    format!(
                        "[{}]",
                        entry
                            .mod_tags
                            .iter()
                            .take(2)
                            .cloned()
                            .collect::<Vec<_>>()
                            .join(" ")
                    )
                };
                let right = format!(
                    "{} {}T i{} w{}",
                    clip_chars(&hit.top_tier_name, 14),
                    hit.eligible_tiers,
                    hit.top_tier_ilvl,
                    hit.weight
                );
                let prefix_w = 8 + if src_badge.is_empty() {
                    0
                } else {
                    src_badge.chars().count() + 1
                };
                let meta_w = right.chars().count()
                    + if tags_s.is_empty() {
                        0
                    } else {
                        tags_s.chars().count() + 1
                    };
                let avail_lbl = inner_w.saturating_sub(prefix_w + meta_w + 2).max(14);
                let lbl = clip_chars(&entry.label, avail_lbl);
                let gap = inner_w
                    .saturating_sub(prefix_w + lbl.chars().count() + meta_w)
                    .max(1);
                let cur_g = if hov {
                    format!("{f_primary}░{RESET}")
                } else {
                    " ".into()
                };
                let src_col = if src_badge.is_empty() {
                    String::new()
                } else {
                    format!("{f_warn}{src_badge}{RESET} ")
                };
                let tag_col = if tags_s.is_empty() {
                    String::new()
                } else {
                    format!("{f_primary}{tags_s}{RESET} ")
                };
                lines.push(format!(
                    "{margin}{rbg}{cur_g} {mark} {ktag} {src_col}{f_text}{lbl}{RESET}{rbg}{}{tag_col}{f_muted}{right}{RESET}",
                    " ".repeat(gap)
                ));
            }
        }

        // Rows h-3..h-2: Live compiled summary + odds bar
        let accent = if b.is_error {
            &f_err
        } else if !b.msg.is_empty() {
            &f_sec
        } else {
            &f_primary
        };
        let line1 = if !b.msg.is_empty() {
            b.msg.clone()
        } else {
            let odds_s = b
                .estimate_odds(&db)
                .and_then(|o| o.avg_alts_any1)
                .map(|avg| format!(" · Est: ~1 in {avg} Alts"))
                .unwrap_or_default();
            let want_c = b.spec.want_mods().len();
            let excl_c = b.spec.exclude_mods().len();
            format!(
                "{} · {want_c} want, {excl_c} exclude{odds_s}",
                b.spec.orbs_label()
            )
        };
        let line2 = b.spec.preview_stop_text();
        lines.push(format!(
            "{margin}{accent}▎{RESET} {f_text}{}{RESET}",
            clip_chars(&line1, inner_w.saturating_sub(2))
        ));
        lines.push(format!(
            "{margin}{accent}▎{RESET} {f_muted}{}{RESET}",
            clip_chars(&line2, inner_w.saturating_sub(2))
        ));

        while lines.len() < h - 1 {
            lines.push(String::new());
        }

        // Row h-1: Footer hint
        let hint = "Type to search (#phys #spd) · l-click Want · r-click ! Exclude · F9 scan item · Ctrl+S save · Esc back";
        lines.push(format!(
            "{margin}{f_muted}{}{RESET}",
            clip_chars(hint, inner_w)
        ));

        let mut out = String::with_capacity(6144);
        for (idx, line) in lines.iter().take(h).enumerate() {
            out.push_str(&format!("\x1b[{};1H{line}\x1b[K", idx + 1));
        }
        out.push_str("\x1b[J");
        out
    }

    fn handle_builder_mouse(&mut self, ev: MouseEv, visible_slots: usize) -> Option<String> {
        let db = self.ensure_mod_db();
        match ev.kind {
            MouseKind::Hover => {
                self.hover_id = self.hit_at(ev.x, ev.y);
                return None;
            }
            MouseKind::WheelUp => {
                if let Some(ref mut b) = self.builder {
                    b.scroll = b.scroll.saturating_sub(2);
                }
                return None;
            }
            MouseKind::WheelDown => {
                if let Some(ref mut b) = self.builder {
                    let max_sc = b.total_list_rows().saturating_sub(visible_slots.max(4));
                    b.scroll = (b.scroll + 2).min(max_sc);
                }
                return None;
            }
            MouseKind::Right => {
                let target = self.hit_at(ev.x, ev.y);
                if let Some(t) = target {
                    if t == "b_group" {
                        if let Some(ref mut b) = self.builder {
                            b.cycle_group(&db, -1);
                        }
                        return None;
                    }
                    if t == "b_profile" {
                        if let Some(ref mut b) = self.builder {
                            b.cycle_profile(&db, -1);
                        }
                        return None;
                    }
                    if t == "b_ilvl" {
                        if let Some(ref mut b) = self.builder {
                            b.cycle_ilvl(-1);
                        }
                        return None;
                    }
                    if let Some(rest) = t.strip_prefix("b_db_mod:")
                        && let Ok(eidx) = rest.parse::<usize>()
                    {
                        if let Some(ref mut b) = self.builder {
                            b.toggle_db_mod(&db, eidx, ModRole::Exclude);
                        }
                        return None;
                    }
                    if let Some(rest) = t.strip_prefix("b_scan_mod:")
                        && let Ok(sidx) = rest.parse::<usize>()
                    {
                        if let Some(ref mut b) = self.builder {
                            b.toggle_scanned_mod(sidx, ModRole::Exclude);
                        }
                        return None;
                    }
                    if let Some(rest) = t.strip_prefix("b_chip:")
                        && let Ok(midx) = rest.parse::<usize>()
                    {
                        if let Some(ref mut b) = self.builder
                            && let Some(m) = b.spec.mods.get_mut(midx)
                        {
                            m.role = if m.role == ModRole::Want {
                                m.max_tier = None;
                                ModRole::Exclude
                            } else {
                                m.max_tier = b.spec.default_max_tier;
                                ModRole::Want
                            };
                        }
                        return None;
                    }
                }
                return None;
            }
            MouseKind::Left => {}
        }

        let Some(target) = self.hit_at(ev.x, ev.y) else {
            if let Some(ref mut b) = self.builder {
                if b.editing_field == Some(BuilderTextField::Name) {
                    b.spec.name = b.text_buf.trim().to_string();
                } else if b.editing_field == Some(BuilderTextField::Search) {
                    b.search_query = b.text_buf.clone();
                    b.cache_dirty = true;
                }
                b.editing_field = None;
            }
            return None;
        };

        if target == "b_cancel" {
            self.builder = None;
            self.status_msg = "Builder cancelled".into();
            self.status_tone = Tone::Muted;
            return Some("builder_close".into());
        }
        if target == "b_save" {
            match self.save_builder_recipe() {
                Ok(_) => return Some("builder_close".into()),
                Err(e) => {
                    if let Some(ref mut b) = self.builder {
                        b.msg = e;
                        b.is_error = true;
                    }
                    return None;
                }
            }
        }
        if target == "b_scan" {
            return Some("builder_scan".into());
        }
        if target == "b_sync_db" {
            return Some("builder_sync_db".into());
        }
        if target == "b_name" {
            if let Some(ref mut b) = self.builder {
                b.editing_field = Some(BuilderTextField::Name);
                b.text_buf = b.spec.name.clone();
                b.text_cursor = b.text_buf.chars().count();
            }
            return None;
        }
        if target == "b_search" {
            if let Some(ref mut b) = self.builder {
                b.editing_field = Some(BuilderTextField::Search);
                b.text_buf = b.search_query.clone();
                b.text_cursor = b.text_buf.chars().count();
            }
            return None;
        }
        if target == "b_open_custom" {
            if let Some(ref mut b) = self.builder {
                b.editing_field = Some(BuilderTextField::CustomRegex);
                b.text_buf.clear();
                b.text_cursor = 0;
            }
            return None;
        }
        if target == "b_custom_mode" {
            if let Some(ref mut b) = self.builder {
                b.custom_is_regex = !b.custom_is_regex;
            }
            return None;
        }
        if target == "b_custom_kind" {
            if let Some(ref mut b) = self.builder {
                b.custom_kind = match b.custom_kind.as_str() {
                    "any" => "prefix".into(),
                    "prefix" => "suffix".into(),
                    _ => "any".into(),
                };
            }
            return None;
        }
        if target == "b_custom_commit" {
            if let Some(ref mut b) = self.builder {
                let raw = b.text_buf.clone();
                match b.add_custom_mod(&raw) {
                    Ok(()) => {
                        b.editing_field = None;
                        b.text_buf.clear();
                        b.text_cursor = 0;
                    }
                    Err(e) => {
                        b.msg = e;
                        b.is_error = true;
                    }
                }
            }
            return None;
        }
        if let Some(rest) = target.strip_prefix("b_orb:")
            && let Ok(i) = rest.parse::<usize>()
            && let Some(&orb) = CraftOrb::ALL.get(i)
        {
            if let Some(ref mut b) = self.builder {
                b.spec.toggle_orb(orb);
            }
            return None;
        }
        if target == "b_group" {
            if let Some(ref mut b) = self.builder {
                b.cycle_group(&db, 1);
            }
            return None;
        }
        if target == "b_profile" {
            if let Some(ref mut b) = self.builder {
                b.cycle_profile(&db, 1);
            }
            return None;
        }
        if target == "b_ilvl" {
            if let Some(ref mut b) = self.builder {
                b.cycle_ilvl(1);
            }
            return None;
        }
        if target == "b_match_logic" {
            if let Some(ref mut b) = self.builder {
                b.spec.match_logic = b.spec.match_logic.next();
            }
            return None;
        }
        if target == "b_def_tier" {
            let db = self.ensure_mod_db();
            if let Some(ref mut b) = self.builder {
                b.cycle_default_tier(&db);
            }
            return None;
        }
        if target == "b_pdps" {
            if let Some(ref mut b) = self.builder {
                b.cycle_pdps();
            }
            return None;
        }
        if let Some(ikey) = target.strip_prefix("b_inf:") {
            if let Some(ref mut b) = self.builder {
                b.toggle_influence(ikey);
            }
            return None;
        }
        if target == "b_opt_smart_aug" {
            if let Some(ref mut b) = self.builder {
                b.spec.smart_aug = !b.spec.smart_aug;
            }
            return None;
        }
        if target == "b_opt_frac" {
            if let Some(ref mut b) = self.builder {
                b.spec.include_fractured = !b.spec.include_fractured;
            }
            return None;
        }
        if target == "b_kind" {
            if let Some(ref mut b) = self.builder {
                b.cycle_kind_filter();
            }
            return None;
        }
        if let Some(rest) = target.strip_prefix("b_mgrp:")
            && let Some(ch) = rest.chars().next()
        {
            if let Some(ref mut b) = self.builder {
                b.active_mod_group = ch;
            }
            return None;
        }
        if let Some(rest) = target.strip_prefix("b_chip_grp:")
            && let Ok(midx) = rest.parse::<usize>()
        {
            if let Some(ref mut b) = self.builder
                && let Some(m) = b.spec.mods.get_mut(midx)
            {
                m.group = next_mod_group(m.group);
            }
            return None;
        }
        if let Some(rest) = target.strip_prefix("b_chip_del:")
            && let Ok(midx) = rest.parse::<usize>()
        {
            if let Some(ref mut b) = self.builder
                && midx < b.spec.mods.len()
            {
                b.spec.mods.remove(midx);
            }
            return None;
        }
        if let Some(rest) = target.strip_prefix("b_chip:")
            && let Ok(midx) = rest.parse::<usize>()
        {
            let db = self.ensure_mod_db();
            if let Some(ref mut b) = self.builder {
                let ilvl = b.spec.ilvl;
                if let Some(m) = b.spec.mods.get_mut(midx)
                    && m.role == ModRole::Want
                {
                    let entry = db.mod_by_id(&m.id);
                    m.max_tier = next_tier_for_entry(m.max_tier, entry, ilvl);
                }
            }
            return None;
        }
        if let Some(rest) = target.strip_prefix("b_scan_mod:")
            && let Ok(sidx) = rest.parse::<usize>()
        {
            if let Some(ref mut b) = self.builder {
                b.toggle_scanned_mod(sidx, ModRole::Want);
            }
            return None;
        }
        if let Some(rest) = target.strip_prefix("b_db_mod:")
            && let Ok(eidx) = rest.parse::<usize>()
        {
            if let Some(ref mut b) = self.builder {
                b.toggle_db_mod(&db, eidx, ModRole::Want);
            }
            return None;
        }
        None
    }

    fn handle_builder_key(
        &mut self,
        key: &str,
        clipboard_text: &str,
        visible_slots: usize,
    ) -> Option<String> {
        let db = self.ensure_mod_db();

        if key == "ctrl_s" {
            match self.save_builder_recipe() {
                Ok(_) => return Some("builder_close".into()),
                Err(e) => {
                    if let Some(ref mut b) = self.builder {
                        b.msg = e;
                        b.is_error = true;
                    }
                    return None;
                }
            }
        }

        let editing = self.builder.as_ref().and_then(|b| b.editing_field);
        if let Some(field) = editing {
            match key {
                "esc" => {
                    if let Some(ref mut b) = self.builder {
                        if field == BuilderTextField::Search {
                            b.search_query = b.text_buf.clone();
                            b.cache_dirty = true;
                        }
                        b.editing_field = None;
                    }
                }
                "enter" => {
                    if let Some(ref mut b) = self.builder {
                        match field {
                            BuilderTextField::Name => {
                                b.spec.name = b.text_buf.trim().to_string();
                                b.editing_field = None;
                            }
                            BuilderTextField::Search => {
                                b.search_query = b.text_buf.clone();
                                b.cache_dirty = true;
                                b.editing_field = None;
                            }
                            BuilderTextField::CustomRegex => {
                                let raw = b.text_buf.clone();
                                match b.add_custom_mod(&raw) {
                                    Ok(()) => {
                                        b.editing_field = None;
                                        b.text_buf.clear();
                                        b.text_cursor = 0;
                                    }
                                    Err(e) => {
                                        b.msg = e;
                                        b.is_error = true;
                                    }
                                }
                            }
                        }
                    }
                }
                "backspace" => {
                    if let Some(ref mut b) = self.builder {
                        backspace_at_char(&mut b.text_buf, &mut b.text_cursor);
                        if field == BuilderTextField::Search {
                            b.search_query = b.text_buf.clone();
                            b.scroll = 0;
                            b.selected_row = 0;
                            b.cache_dirty = true;
                        }
                    }
                }
                "delete" => {
                    if let Some(ref mut b) = self.builder {
                        delete_at_char(&mut b.text_buf, b.text_cursor);
                        if field == BuilderTextField::Search {
                            b.search_query = b.text_buf.clone();
                            b.cache_dirty = true;
                        }
                    }
                }
                "left" => {
                    if let Some(ref mut b) = self.builder {
                        b.text_cursor = b.text_cursor.saturating_sub(1);
                    }
                }
                "right" => {
                    if let Some(ref mut b) = self.builder {
                        b.text_cursor = (b.text_cursor + 1).min(b.text_buf.chars().count());
                    }
                }
                "home" => {
                    if let Some(ref mut b) = self.builder {
                        b.text_cursor = 0;
                    }
                }
                "end" => {
                    if let Some(ref mut b) = self.builder {
                        b.text_cursor = b.text_buf.chars().count();
                    }
                }
                "ctrl_u" => {
                    if let Some(ref mut b) = self.builder {
                        b.text_buf.clear();
                        b.text_cursor = 0;
                        if field == BuilderTextField::Search {
                            b.search_query.clear();
                            b.scroll = 0;
                            b.selected_row = 0;
                            b.cache_dirty = true;
                        }
                    }
                }
                "ctrl_v" => {
                    let clean = clipboard_text
                        .replace('\r', "")
                        .replace('\n', " ")
                        .trim()
                        .to_string();
                    if !clean.is_empty()
                        && let Some(ref mut b) = self.builder
                    {
                        insert_at_char(&mut b.text_buf, &mut b.text_cursor, &clean);
                        if field == BuilderTextField::Search {
                            b.search_query = b.text_buf.clone();
                            b.scroll = 0;
                            b.selected_row = 0;
                            b.cache_dirty = true;
                        }
                    }
                }
                other
                    if other.chars().count() == 1
                        && !other.chars().next().unwrap().is_control() =>
                {
                    if let Some(ref mut b) = self.builder {
                        insert_at_char(&mut b.text_buf, &mut b.text_cursor, other);
                        if field == BuilderTextField::Search {
                            b.search_query = b.text_buf.clone();
                            b.scroll = 0;
                            b.selected_row = 0;
                            b.cache_dirty = true;
                        }
                    }
                }
                _ => {}
            }
            return None;
        }

        match key {
            "esc" => {
                self.builder = None;
                self.status_msg = "Builder closed".into();
                self.status_tone = Tone::Muted;
                return Some("builder_close".into());
            }
            "up" => {
                if let Some(ref mut b) = self.builder {
                    b.selected_row = b.selected_row.saturating_sub(1);
                    if b.selected_row < b.scroll {
                        b.scroll = b.selected_row;
                    }
                }
            }
            "down" => {
                if let Some(ref mut b) = self.builder {
                    let total = b.total_list_rows();
                    if total > 0 {
                        b.selected_row = (b.selected_row + 1).min(total - 1);
                        let vs = visible_slots.max(4);
                        if b.selected_row >= b.scroll + vs {
                            b.scroll = b.selected_row + 1 - vs;
                        }
                    }
                }
            }
            "enter" | " " => {
                if let Some(ref mut b) = self.builder {
                    b.ensure_search(&db);
                    let ridx = b.selected_row;
                    if ridx < b.scanned_mods.len() {
                        b.toggle_scanned_mod(ridx, ModRole::Want);
                    } else if let Some(hit) = b.cached_hits.get(ridx - b.scanned_mods.len()) {
                        let eidx = hit.entry_idx;
                        b.toggle_db_mod(&db, eidx, ModRole::Want);
                    }
                }
            }
            "backspace" => {
                if let Some(ref mut b) = self.builder
                    && !b.search_query.is_empty()
                {
                    b.search_query.pop();
                    b.scroll = 0;
                    b.selected_row = 0;
                    b.cache_dirty = true;
                }
            }
            "ctrl_u" => {
                if let Some(ref mut b) = self.builder {
                    b.search_query.clear();
                    b.scroll = 0;
                    b.selected_row = 0;
                    b.cache_dirty = true;
                }
            }
            other if other.chars().count() == 1 && !other.chars().next().unwrap().is_control() => {
                // Typing immediately filters the PoEDB mod pool!
                if let Some(ref mut b) = self.builder {
                    b.search_query.push_str(other);
                    b.scroll = 0;
                    b.selected_row = 0;
                    b.cache_dirty = true;
                }
            }
            _ => {}
        }
        None
    }
}

fn terminal_size() -> (usize, usize) {
    unsafe {
        let mut ws: libc::winsize = std::mem::zeroed();
        if libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut ws) == 0
            && ws.ws_col > 0
            && ws.ws_row > 0
        {
            return (ws.ws_col as usize, ws.ws_row as usize);
        }
    }
    (68, 16)
}

struct RawTermGuard {
    fd: i32,
    old: Option<libc::termios>,
}

impl RawTermGuard {
    fn enter() -> Self {
        let fd = libc::STDIN_FILENO;
        let is_tty = unsafe { libc::isatty(fd) } == 1;
        if !is_tty {
            return Self { fd, old: None };
        }
        let mut old: libc::termios = unsafe { std::mem::zeroed() };
        if unsafe { libc::tcgetattr(fd, &mut old) } != 0 {
            return Self { fd, old: None };
        }
        let mut raw = old;
        unsafe { libc::cfmakeraw(&mut raw) };
        let _ = unsafe { libc::tcsetattr(fd, libc::TCSANOW, &raw) };
        let _ =
            std::io::stdout().write_all(b"\x1b[?1049h\x1b[?25l\x1b[?1000h\x1b[?1003h\x1b[?1006h");
        let _ = std::io::stdout().flush();
        Self { fd, old: Some(old) }
    }
}

impl Drop for RawTermGuard {
    fn drop(&mut self) {
        if let Some(old) = self.old.take() {
            let _ = std::io::stdout()
                .write_all(b"\x1b[?1006l\x1b[?1003l\x1b[?1000l\x1b[?25h\x1b[?1049l");
            let _ = std::io::stdout().flush();
            unsafe {
                let _ = libc::tcsetattr(self.fd, libc::TCSADRAIN, &old);
            }
        }
    }
}

struct WakePipe {
    read_fd: OwnedFd,
    write_fd: OwnedFd,
}

impl WakePipe {
    fn new() -> Result<Self, String> {
        let mut fds = [0i32; 2];
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return Err("Failed to create wake pipe".into());
        }
        unsafe {
            libc::fcntl(fds[0], libc::F_SETFL, libc::O_NONBLOCK);
            libc::fcntl(fds[1], libc::F_SETFL, libc::O_NONBLOCK);
        }
        Ok(Self {
            read_fd: unsafe { OwnedFd::from_raw_fd(fds[0]) },
            write_fd: unsafe { OwnedFd::from_raw_fd(fds[1]) },
        })
    }

    fn wake(&self) {
        let b = [b'x'];
        unsafe {
            let _ = libc::write(self.write_fd.as_raw_fd(), b.as_ptr().cast(), 1);
        }
    }

    fn drain(&self) {
        let mut buf = [0u8; 64];
        loop {
            let rc =
                unsafe { libc::read(self.read_fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
            if rc <= 0 {
                break;
            }
        }
    }
}

fn focus_poe(hypr: &HyprlandClient, window_regex: &str) -> bool {
    for _ in 0..3 {
        if hypr.is_window_matching(window_regex).unwrap_or(false) {
            return true;
        }
        if !hypr.focus_window_matching(window_regex).unwrap_or(false) {
            return false;
        }
        thread::sleep(Duration::from_millis(120));
    }
    hypr.is_window_matching(window_regex).unwrap_or(false)
}

#[derive(Debug, Clone)]
pub struct HudOptions {
    pub profile_name: String,
    pub toggle_key: String,
    pub capture_key: String,
    pub window_regex: String,
    pub check_window: bool,
    pub sound: bool,
    pub desktop_notify: bool,
    pub tray_sock: Option<PathBuf>,
}

struct InteractiveRunner {
    hypr: HyprlandClient,
    clip: Arc<Clipboard>,
    notifier: Notifier,
    vinput: Arc<VirtualInput>,
    window_regex: String,
    check_window: bool,
    tray_sock: Option<PathBuf>,
    last_tray_push: Option<(CraftTrayStatus, usize, String)>,
    quit_requested: bool,

    state: Arc<Mutex<HudState>>,
    pending_actions: Arc<Mutex<VecDeque<String>>>,
    wake: Arc<WakePipe>,
    should_exit: Arc<AtomicBool>,
    worker_stop: Arc<AtomicBool>,
    capture_trigger: Arc<AtomicBool>,
    worker_handle: Option<thread::JoinHandle<()>>,
    hk: Option<HyprlandHotkeyListener>,
    hk_mode: String,
}

impl InteractiveRunner {
    fn set_hotkeys(&mut self, mode: &str) {
        if self.hk_mode == mode {
            return;
        }
        if let Some(mut old) = self.hk.take() {
            old.stop();
        }
        self.hk_mode = mode.to_string();

        let (toggle_key, capture_key) = {
            let st = self.state.lock().unwrap();
            (st.toggle_key.clone(), st.capture_key.clone())
        };

        let pending_t = Arc::clone(&self.pending_actions);
        let wake_t = Arc::clone(&self.wake);
        let on_toggle: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            pending_t.lock().unwrap().push_back("global_toggle".into());
            wake_t.wake();
        });

        let cap_trig = Arc::clone(&self.capture_trigger);
        let wake_c = Arc::clone(&self.wake);
        let on_capture: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            cap_trig.store(true, Ordering::SeqCst);
            wake_c.wake();
        });

        let wstop = Arc::clone(&self.worker_stop);
        let cap_a = Arc::clone(&self.capture_trigger);
        let pending_a = Arc::clone(&self.pending_actions);
        let wake_a = Arc::clone(&self.wake);
        let on_abort: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            wstop.store(true, Ordering::SeqCst);
            cap_a.store(true, Ordering::SeqCst);
            pending_a.lock().unwrap().push_back("stop_active".into());
            wake_a.wake();
        });

        let res = match mode {
            "idle" => {
                HyprlandHotkeyListener::start(self.hypr.clone(), &toggle_key, on_toggle, None, None)
            }
            "running" => HyprlandHotkeyListener::start(
                self.hypr.clone(),
                &toggle_key,
                on_toggle,
                Some("esc"),
                Some(on_abort),
            ),
            _ => HyprlandHotkeyListener::start(
                self.hypr.clone(),
                &capture_key,
                on_capture,
                Some("esc"),
                Some(on_abort),
            ),
        };

        match res {
            Ok(listener) => self.hk = Some(listener),
            Err(err) => {
                let mut st = self.state.lock().unwrap();
                st.status_msg = format!("Hotkey error: {err}");
                st.status_tone = Tone::Error;
                self.wake.wake();
            }
        }
    }

    fn stop_worker(&mut self) {
        self.worker_stop.store(true, Ordering::SeqCst);
        self.capture_trigger.store(true, Ordering::SeqCst);
        if let Some(h) = self.worker_handle.take() {
            let _ = h.join();
        }
        self.worker_stop.store(false, Ordering::SeqCst);
        self.capture_trigger.store(false, Ordering::SeqCst);
    }

    fn start_rolling(&mut self) {
        let is_recipe = self.state.lock().unwrap().active_tab() == "recipes";
        if is_recipe {
            self.start_recipe();
            return;
        }
        self.stop_worker();

        let eng_cfg = {
            let mut st = self.state.lock().unwrap();
            let currency = st.cfg.currency;
            let rule = match MatchRule::new(
                st.cfg.active_regex.clone(),
                st.cfg.mode,
                Vec::new(),
                Vec::new(),
                false,
                st.cfg.include_fractured,
                false,
                currency,
            ) {
                Ok(r) => r,
                Err(e) => {
                    st.phase = Phase::Error;
                    st.status_msg = format!("Invalid target: {e}");
                    st.status_tone = Tone::Error;
                    self.wake.wake();
                    return;
                }
            };
            let Some(ref coords) = st.coords else {
                st.phase = Phase::Error;
                st.status_msg = format!(
                    "Not calibrated for {} — click Calibrate first",
                    currency.tab_label()
                );
                st.status_tone = Tone::Warning;
                self.wake.wake();
                return;
            };
            if !coords.has_currency(currency) {
                st.phase = Phase::Error;
                st.status_msg = format!(
                    "Not calibrated for {} — click Calibrate first",
                    currency.tab_label()
                );
                st.status_tone = Tone::Warning;
                self.wake.wake();
                return;
            }
            let (primary_pos, secondary_pos) = if currency == CurrencyKind::AlchScour {
                (coords.get_slot("alch").unwrap(), coords.get_slot("scour"))
            } else {
                (coords.get_slot(currency.as_str()).unwrap(), None)
            };

            let mut ec = EngineConfig::new(primary_pos, coords.item_pos, rule);
            ec.currency = currency;
            ec.secondary_pos = secondary_pos;
            ec.max_rolls = st.cfg.max_rolls;
            ec.post_click_delay_ms = st.cfg.delay_ms;
            ec.check_window = self.check_window;
            ec.window_regex = self.window_regex.clone();

            st.phase = Phase::Running;
            st.rolls = 0;
            st.rate = 0.0;
            st.spent_summary.clear();
            st.mod_lines.clear();
            st.status_msg = "Focusing Path of Exile...".into();
            st.status_tone = Tone::Tertiary;
            ec
        };

        self.set_hotkeys("running");
        self.wake.wake();

        let hypr = self.hypr.clone();
        let clip = Arc::clone(&self.clip);
        let notifier = self.notifier.clone();
        let vinput = Arc::clone(&self.vinput);
        let state = Arc::clone(&self.state);
        let pending = Arc::clone(&self.pending_actions);
        let wake = Arc::clone(&self.wake);
        let stop = Arc::clone(&self.worker_stop);
        let check_window = self.check_window;
        let window_regex = self.window_regex.clone();

        self.worker_handle = Some(thread::spawn(move || {
            let poe_ok = focus_poe(&hypr, &window_regex);
            if check_window && !poe_ok {
                let mut st = state.lock().unwrap();
                st.phase = Phase::Error;
                st.status_msg = "Path of Exile window not active".into();
                st.status_tone = Tone::Error;
                pending
                    .lock()
                    .unwrap()
                    .push_back("restore_idle_hotkeys".into());
                wake.wake();
                return;
            }

            let state_cb = Arc::clone(&state);
            let wake_cb = Arc::clone(&wake);
            let engine =
                AltSpamEngine::new(eng_cfg, &hypr, vinput.as_ref(), clip.as_ref(), &notifier)
                    .with_on_roll(move |rolls, elapsed_s, item, m| {
                        let rate = if elapsed_s > 0.1 && rolls > 0 {
                            rolls as f64 / elapsed_s
                        } else {
                            0.0
                        };
                        let mods: Vec<String> = if m.target_text.is_empty() {
                            vec!["(no explicit mods)".into()]
                        } else {
                            m.target_text.lines().take(2).map(String::from).collect()
                        };
                        let mut st = state_cb.lock().unwrap();
                        st.rolls = rolls;
                        st.rate = rate;
                        st.elapsed_s = elapsed_s;
                        st.item_name = item.name();
                        st.mod_lines = mods;
                        st.status_msg = item.name();
                        st.status_tone = Tone::Muted;
                        wake_cb.wake();
                    });

            let res = engine.run(&stop);
            {
                let mut st = state.lock().unwrap();
                st.rolls = res.rolls;
                st.elapsed_s = res.elapsed_s;
                match res.status {
                    RunStatus::Hit | RunStatus::PreHit => {
                        st.phase = Phase::Hit;
                        st.status_msg =
                            format!("Matched in {} rolls ({:.1}s)", res.rolls, res.elapsed_s);
                        st.status_tone = Tone::Secondary;
                        if let Some(ref mr) = res.match_result
                            && !mr.matched_lines.is_empty()
                        {
                            st.mod_lines = mr.matched_lines.iter().take(2).cloned().collect();
                        }
                    }
                    RunStatus::Aborted => {
                        st.phase = Phase::Paused;
                        st.status_msg = format!("{} ({} rolls)", res.message, res.rolls);
                        st.status_tone = Tone::Warning;
                    }
                    RunStatus::MaxRolls => {
                        st.phase = Phase::Limit;
                        st.status_msg = res.message;
                        st.status_tone = Tone::Warning;
                    }
                    RunStatus::Error => {
                        st.phase = Phase::Error;
                        st.status_msg = res.message;
                        st.status_tone = Tone::Error;
                    }
                }
                pending
                    .lock()
                    .unwrap()
                    .push_back("restore_idle_hotkeys".into());
            }
            wake.wake();
        }));
    }

    fn start_recipe(&mut self) {
        self.stop_worker();

        let r_cfg = {
            let mut st = self.state.lock().unwrap();
            let Some(rec) = st.active_recipe().cloned() else {
                st.phase = Phase::Error;
                st.status_msg = "No recipe selected".into();
                st.status_tone = Tone::Error;
                self.wake.wake();
                return;
            };
            let target = st.active_recipe_target();
            if let Some(err) = validate_recipe_target(&rec, &target) {
                st.phase = Phase::Error;
                st.status_msg = err;
                st.status_tone = Tone::Error;
                self.wake.wake();
                return;
            }
            let missing = match st.coords {
                None => rec.orbs.clone(),
                Some(ref c) => c.missing_slots(rec.orbs.iter().map(String::as_str)),
            };
            if !missing.is_empty() {
                let names = missing
                    .iter()
                    .map(|o| orb_short_name(o))
                    .collect::<Vec<_>>()
                    .join(", ");
                st.phase = Phase::Error;
                st.status_msg = format!("Missing coords ({names}) — click Calibrate");
                st.status_tone = Tone::Warning;
                self.wake.wake();
                return;
            }
            let coords = st.coords.as_ref().unwrap();
            let mut rc = RecipeEngineConfig::new(
                rec.clone(),
                coords.currencies.clone(),
                coords.item_pos,
                target,
            );
            rc.max_steps = st.cfg.max_rolls;
            rc.post_click_delay_ms = st.cfg.delay_ms;
            rc.check_window = self.check_window;
            rc.window_regex = self.window_regex.clone();

            st.phase = Phase::Running;
            st.rolls = 0;
            st.rate = 0.0;
            st.spent_summary.clear();
            st.mod_lines.clear();
            st.status_msg = format!("Focusing PoE ({})...", rec.name);
            st.status_tone = Tone::Tertiary;
            rc
        };

        self.set_hotkeys("running");
        self.wake.wake();

        let hypr = self.hypr.clone();
        let clip = Arc::clone(&self.clip);
        let notifier = self.notifier.clone();
        let vinput = Arc::clone(&self.vinput);
        let state = Arc::clone(&self.state);
        let pending = Arc::clone(&self.pending_actions);
        let wake = Arc::clone(&self.wake);
        let stop = Arc::clone(&self.worker_stop);
        let check_window = self.check_window;
        let window_regex = self.window_regex.clone();

        self.worker_handle = Some(thread::spawn(move || {
            let poe_ok = focus_poe(&hypr, &window_regex);
            if check_window && !poe_ok {
                let mut st = state.lock().unwrap();
                st.phase = Phase::Error;
                st.status_msg = "Path of Exile window not active".into();
                st.status_tone = Tone::Error;
                pending
                    .lock()
                    .unwrap()
                    .push_back("restore_idle_hotkeys".into());
                wake.wake();
                return;
            }

            let state_cb = Arc::clone(&state);
            let wake_cb = Arc::clone(&wake);
            let engine = RecipeEngine::new(r_cfg, &hypr, vinput.as_ref(), clip.as_ref(), &notifier)
                .with_on_step(move |steps, elapsed_s, spent, item, decision| {
                    let spent_txt = format_spent_map(spent);
                    let act_line = if decision.kind == DecisionKind::Use {
                        if let Some(ref orb) = decision.orb {
                            format!("→ {}  ({})", orb_display_name(orb), decision.rule_name)
                        } else {
                            decision.message.clone()
                        }
                    } else {
                        decision.message.clone()
                    };
                    let item_line = if !item.sockets_raw.is_empty() && item.mods.is_empty() {
                        item.sockets_summary()
                    } else {
                        item.affix_summary()
                    };
                    let mut st = state_cb.lock().unwrap();
                    st.rolls = steps;
                    st.elapsed_s = elapsed_s;
                    st.spent_summary = if spent.is_empty() {
                        String::new()
                    } else {
                        spent_txt
                    };
                    st.mod_lines = vec![act_line, item_line];
                    st.status_msg = item.name();
                    st.status_tone = Tone::Muted;
                    wake_cb.wake();
                });

            let res = engine.run(&stop);
            {
                let spent_fmt = res.format_spent();
                let mut st = state.lock().unwrap();
                st.rolls = res.steps;
                st.elapsed_s = res.elapsed_s;
                st.spent_summary = spent_fmt.clone();
                match res.status {
                    RunStatus::Hit | RunStatus::PreHit => {
                        st.phase = Phase::Hit;
                        st.status_msg = format!("{} ({spent_fmt})", res.message);
                        st.status_tone = Tone::Secondary;
                    }
                    RunStatus::Aborted => {
                        st.phase = Phase::Paused;
                        st.status_msg = format!("{} ({spent_fmt})", res.message);
                        st.status_tone = Tone::Warning;
                    }
                    RunStatus::MaxRolls => {
                        st.phase = Phase::Limit;
                        st.status_msg = res.message;
                        st.status_tone = Tone::Warning;
                    }
                    RunStatus::Error => {
                        st.phase = Phase::Error;
                        st.status_msg = res.message;
                        st.status_tone = Tone::Error;
                    }
                }
                pending
                    .lock()
                    .unwrap()
                    .push_back("restore_idle_hotkeys".into());
            }
            wake.wake();
        }));
    }

    fn start_calibrate(&mut self, force_all: bool) {
        self.stop_worker();

        let (orb_slots, need_item, tab, label_ctx, ctx_orbs, ck, profile_name, coords_path) = {
            let mut st = self.state.lock().unwrap();
            let ck = st.capture_key.to_ascii_uppercase();
            let tab = st.active_tab().to_string();
            let (orb_slots, need_item, label_ctx, ctx_orbs) = if tab == "recipes" {
                let Some(rec) = st.active_recipe().cloned() else {
                    st.phase = Phase::Error;
                    st.status_msg = "No orbs to calibrate in active recipe".into();
                    st.status_tone = Tone::Error;
                    self.wake.wake();
                    return;
                };
                if rec.orbs.is_empty() {
                    st.phase = Phase::Error;
                    st.status_msg = "No orbs to calibrate in active recipe".into();
                    st.status_tone = Tone::Error;
                    self.wake.wake();
                    return;
                }
                if !force_all {
                    if let Some(ref existing) = st.coords {
                        let missing = existing.missing_slots(rec.orbs.iter().map(String::as_str));
                        if !missing.is_empty() {
                            (missing, false, rec.name.clone(), rec.orbs.clone())
                        } else {
                            (rec.orbs.clone(), true, rec.name.clone(), rec.orbs.clone())
                        }
                    } else {
                        (rec.orbs.clone(), true, rec.name.clone(), rec.orbs.clone())
                    }
                } else {
                    (rec.orbs.clone(), true, rec.name.clone(), rec.orbs.clone())
                }
            } else {
                let currency = st.cfg.currency;
                let slots: Vec<String> = required_orb_slots(currency)
                    .into_iter()
                    .map(String::from)
                    .collect();
                (slots.clone(), true, currency.as_str().to_string(), slots)
            };

            let total_steps = orb_slots.len() + usize::from(need_item);
            let first_orb = orb_display_name(&orb_slots[0]);
            st.phase = Phase::Cal;
            st.cal_step = 1;
            st.cal_total = total_steps;
            st.mod_lines.clear();
            st.status_msg = format!("Step 1/{total_steps}: Hover {first_orb} in PoE & press {ck}");
            st.status_tone = Tone::Tertiary;
            (
                orb_slots,
                need_item,
                tab,
                label_ctx,
                ctx_orbs,
                ck,
                st.profile_name.clone(),
                st.coords_path.clone(),
            )
        };

        self.set_hotkeys("capture");
        self.wake.wake();

        let hypr = self.hypr.clone();
        let state = Arc::clone(&self.state);
        let pending = Arc::clone(&self.pending_actions);
        let wake = Arc::clone(&self.wake);
        let stop = Arc::clone(&self.worker_stop);
        let cap_trig = Arc::clone(&self.capture_trigger);
        let window_regex = self.window_regex.clone();

        self.worker_handle = Some(thread::spawn(move || {
            let _ = focus_poe(&hypr, &window_regex);
            let mut captured: HashMap<String, Point> = HashMap::new();
            let total_steps = orb_slots.len() + usize::from(need_item);

            for (idx, slot) in orb_slots.iter().enumerate() {
                let orb_name = orb_display_name(slot);
                if idx > 0 {
                    let prev_slot = &orb_slots[idx - 1];
                    let prev_pt = captured[prev_slot];
                    let prev_name = orb_display_name(prev_slot);
                    let mut st = state.lock().unwrap();
                    st.cal_step = idx + 1;
                    st.status_msg = format!(
                        "Step {}/{total_steps}: {prev_name} ({},{}) saved · hover {orb_name} & press {ck}",
                        idx + 1,
                        prev_pt.x,
                        prev_pt.y
                    );
                    st.status_tone = Tone::Secondary;
                    wake.wake();
                }

                cap_trig.store(false, Ordering::SeqCst);
                while !cap_trig.swap(false, Ordering::SeqCst) {
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                    thread::sleep(Duration::from_millis(25));
                }
                if stop.load(Ordering::Relaxed) {
                    let mut st = state.lock().unwrap();
                    st.phase = Phase::Idle;
                    st.status_msg = "Calibration cancelled".into();
                    st.status_tone = Tone::Warning;
                    pending
                        .lock()
                        .unwrap()
                        .push_back("restore_idle_hotkeys".into());
                    wake.wake();
                    return;
                }
                match hypr.get_cursor_pos() {
                    Ok(pt) => {
                        captured.insert(slot.clone(), pt);
                    }
                    Err(e) => {
                        let mut st = state.lock().unwrap();
                        st.phase = Phase::Error;
                        st.status_msg = e;
                        st.status_tone = Tone::Error;
                        pending
                            .lock()
                            .unwrap()
                            .push_back("restore_idle_hotkeys".into());
                        wake.wake();
                        return;
                    }
                }
            }

            let mut item_pos: Option<Point> = None;
            if need_item {
                let last_slot = orb_slots.last().unwrap();
                let last_pt = captured[last_slot];
                let last_name = orb_display_name(last_slot);
                {
                    let mut st = state.lock().unwrap();
                    st.cal_step = total_steps;
                    st.status_msg = format!(
                        "Step {total_steps}/{total_steps}: {last_name} ({},{}) saved · hover Item & press {ck}",
                        last_pt.x, last_pt.y
                    );
                    st.status_tone = Tone::Secondary;
                }
                wake.wake();

                cap_trig.store(false, Ordering::SeqCst);
                while !cap_trig.swap(false, Ordering::SeqCst) {
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                    thread::sleep(Duration::from_millis(25));
                }
                if stop.load(Ordering::Relaxed) {
                    let mut st = state.lock().unwrap();
                    st.phase = Phase::Idle;
                    st.status_msg = "Calibration cancelled".into();
                    st.status_tone = Tone::Warning;
                    pending
                        .lock()
                        .unwrap()
                        .push_back("restore_idle_hotkeys".into());
                    wake.wake();
                    return;
                }
                match hypr.get_cursor_pos() {
                    Ok(pt) => item_pos = Some(pt),
                    Err(e) => {
                        let mut st = state.lock().unwrap();
                        st.phase = Phase::Error;
                        st.status_msg = e;
                        st.status_tone = Tone::Error;
                        pending
                            .lock()
                            .unwrap()
                            .push_back("restore_idle_hotkeys".into());
                        wake.wake();
                        return;
                    }
                }
            }

            let existing = state.lock().unwrap().coords.clone();
            let prof = match existing {
                Some(cur) => cur.with_slots(&captured, item_pos),
                None => {
                    let mut map = BTreeMap::new();
                    for (k, v) in captured {
                        map.insert(k, v);
                    }
                    CoordProfile::new(item_pos.unwrap(), map)
                }
            };

            if let Err(e) = save_profile(&prof, &profile_name, &coords_path) {
                let mut st = state.lock().unwrap();
                st.phase = Phase::Error;
                st.status_msg = e.to_string();
                st.status_tone = Tone::Error;
                pending
                    .lock()
                    .unwrap()
                    .push_back("restore_idle_hotkeys".into());
                wake.wake();
                return;
            }

            {
                let summary = if tab == "recipes" {
                    prof.format_for_orbs(&ctx_orbs)
                } else {
                    CurrencyKind::parse(&label_ctx)
                        .map(|c| prof.format_for_currency(c))
                        .unwrap_or_else(|| prof.format_for_orbs(&ctx_orbs))
                };
                let mut st = state.lock().unwrap();
                st.coords = Some(prof);
                st.phase = Phase::Idle;
                st.status_msg = format!("Calibrated · {summary}");
                st.status_tone = Tone::Secondary;
                pending
                    .lock()
                    .unwrap()
                    .push_back("restore_idle_hotkeys".into());
            }
            wake.wake();
        }));
    }

    fn start_test(&mut self) {
        self.stop_worker();

        let (is_recipe, rec, rec_target, rule, needs_adv) = {
            let mut st = self.state.lock().unwrap();
            let ck = st.capture_key.to_ascii_uppercase();
            let is_recipe = st.active_tab() == "recipes";
            let mut rec_out: Option<Recipe> = None;
            let mut rec_target = String::new();
            let mut rule_out: Option<MatchRule> = None;
            let needs_adv;

            if is_recipe {
                let Some(r) = st.active_recipe().cloned() else {
                    st.phase = Phase::Error;
                    st.status_msg = "No recipe selected".into();
                    st.status_tone = Tone::Error;
                    self.wake.wake();
                    return;
                };
                rec_target = st.active_recipe_target();
                if let Some(err) = validate_recipe_target(&r, &rec_target) {
                    st.phase = Phase::Error;
                    st.status_msg = err;
                    st.status_tone = Tone::Error;
                    self.wake.wake();
                    return;
                }
                needs_adv = r.needs_advanced_copy();
                rec_out = Some(r);
            } else {
                match MatchRule::new(
                    st.cfg.active_regex.clone(),
                    st.cfg.mode,
                    Vec::new(),
                    Vec::new(),
                    false,
                    st.cfg.include_fractured,
                    false,
                    st.cfg.currency,
                ) {
                    Ok(rule) => {
                        needs_adv = rule.needs_advanced_copy();
                        rule_out = Some(rule);
                    }
                    Err(e) => {
                        st.phase = Phase::Error;
                        st.status_msg = format!("Invalid target: {e}");
                        st.status_tone = Tone::Error;
                        self.wake.wake();
                        return;
                    }
                }
            }

            st.phase = Phase::Test;
            st.mod_lines.clear();
            st.status_msg = format!("Hover any item in PoE & press {ck} to test");
            st.status_tone = Tone::Tertiary;
            (is_recipe, rec_out, rec_target, rule_out, needs_adv)
        };

        self.set_hotkeys("capture");
        self.wake.wake();

        let hypr = self.hypr.clone();
        let clip = Arc::clone(&self.clip);
        let vinput = Arc::clone(&self.vinput);
        let state = Arc::clone(&self.state);
        let pending = Arc::clone(&self.pending_actions);
        let wake = Arc::clone(&self.wake);
        let stop = Arc::clone(&self.worker_stop);
        let cap_trig = Arc::clone(&self.capture_trigger);
        let window_regex = self.window_regex.clone();

        self.worker_handle = Some(thread::spawn(move || {
            let _ = focus_poe(&hypr, &window_regex);
            while !stop.load(Ordering::Relaxed) {
                cap_trig.store(false, Ordering::SeqCst);
                while !cap_trig.swap(false, Ordering::SeqCst) {
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                    thread::sleep(Duration::from_millis(25));
                }
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                let raw = clip.copy_with_sentinel(&|| vinput.press_ctrl_c(needs_adv), 350, 15, 8);
                {
                    let mut st = state.lock().unwrap();
                    match raw {
                        None => {
                            st.mod_lines.clear();
                            st.status_msg =
                                "Clipboard empty — hover item in PoE & try again".into();
                            st.status_tone = Tone::Warning;
                        }
                        Some(txt) => match parse_item(&txt) {
                            None => {
                                st.mod_lines.clear();
                                st.status_msg = "Copied text is not a Path of Exile item".into();
                                st.status_tone = Tone::Warning;
                            }
                            Some(item) => {
                                if is_recipe {
                                    if let Some(ref r) = rec {
                                        let dec = decide_next_action(&item, r, &rec_target);
                                        match dec.kind {
                                            DecisionKind::Use => {
                                                let orb = dec.orb.as_deref().unwrap_or("");
                                                st.status_msg = format!(
                                                    "WOULD DO: use:{orb} · {}",
                                                    dec.rule_name
                                                );
                                                st.status_tone = Tone::Tertiary;
                                            }
                                            DecisionKind::StopHit => {
                                                st.status_msg =
                                                    format!("WOULD HIT: {}", dec.message);
                                                st.status_tone = Tone::Secondary;
                                            }
                                            DecisionKind::StopError => {
                                                st.status_msg =
                                                    format!("WOULD STOP: {}", dec.message);
                                                st.status_tone = Tone::Error;
                                            }
                                        }
                                        let second = if !item.sockets_raw.is_empty() {
                                            item.sockets_summary()
                                        } else if dec.matched_names.is_empty() {
                                            "(no matcher hit)".into()
                                        } else {
                                            dec.matched_names.join(", ")
                                        };
                                        st.mod_lines = vec![item.affix_summary(), second];
                                    }
                                } else if let Some(ref rule) = rule {
                                    let res = evaluate(&item, rule);
                                    st.mod_lines = if res.target_text.is_empty() {
                                        vec!["(no explicit mods)".into()]
                                    } else {
                                        res.target_text.lines().take(2).map(String::from).collect()
                                    };
                                    if res.matched {
                                        st.status_msg = format!("MATCH · {}", item.name());
                                        st.status_tone = Tone::Secondary;
                                    } else {
                                        st.status_msg = format!("NO MATCH · {}", item.name());
                                        st.status_tone = Tone::Error;
                                    }
                                }
                            }
                        },
                    }
                }
                wake.wake();
            }

            {
                let mut st = state.lock().unwrap();
                if st.phase == Phase::Test {
                    st.phase = Phase::Idle;
                    st.status_msg = "Test stopped".into();
                    st.status_tone = Tone::Muted;
                }
                pending
                    .lock()
                    .unwrap()
                    .push_back("restore_idle_hotkeys".into());
            }
            wake.wake();
        }));
    }

    fn push_tray_status(&mut self, force: bool) {
        let Some(ref sock) = self.tray_sock else {
            return;
        };
        let (status, rolls, summary) = {
            let st = self.state.lock().unwrap();
            let ts = match st.phase {
                Phase::Running => CraftTrayStatus::Running,
                Phase::Hit => CraftTrayStatus::Hit,
                Phase::Error | Phase::Limit => CraftTrayStatus::Error,
                Phase::Cal | Phase::Test => CraftTrayStatus::Armed,
                Phase::Idle | Phase::Paused => CraftTrayStatus::Idle,
            };
            let summary = if st.status_msg.trim().is_empty() {
                "Ready".into()
            } else {
                st.status_msg.clone()
            };
            (ts, st.rolls, summary)
        };
        let key = (status, rolls, summary.clone());
        if !force && self.last_tray_push.as_ref() == Some(&key) {
            return;
        }
        self.last_tray_push = Some(key);
        send_ipc_best_effort(
            sock,
            &IpcRequest::Status(HudStatusUpdate {
                pid: Some(std::process::id()),
                status,
                summary,
                rolls,
                closed: false,
            }),
        );
    }

    fn resize_hud_window(&self, width: i32, height: i32, x: i32, y: i32) {
        if let Some(ref sock) = self.tray_sock {
            send_ipc_best_effort(
                sock,
                &IpcRequest::ResizeHud {
                    width,
                    height,
                    x,
                    y,
                },
            );
        } else if let Ok(Some(win)) = self.hypr.find_window_by_class(HUD_WINDOW_CLASS) {
            let _ = self
                .hypr
                .resize_and_move_window(&win.address, width, height, x, y);
        }
    }

    fn start_builder_scan(&mut self) {
        self.stop_worker();
        let capture_key = {
            let mut st = self.state.lock().unwrap();
            let ck = st.capture_key.clone();
            if let Some(ref mut b) = st.builder {
                b.scanning = true;
                b.msg = format!(
                    "Hover item in PoE & press {} to scan base + mods (Esc cancel)",
                    ck.to_ascii_uppercase()
                );
                b.is_error = false;
            }
            ck
        };
        self.set_hotkeys("capture");
        self.wake.wake();

        let state = Arc::clone(&self.state);
        let clip = Arc::clone(&self.clip);
        let vinput = Arc::clone(&self.vinput);
        let hypr = self.hypr.clone();
        let cap_trig = Arc::clone(&self.capture_trigger);
        let wstop = Arc::clone(&self.worker_stop);
        let pending = Arc::clone(&self.pending_actions);
        let wake = Arc::clone(&self.wake);

        self.worker_handle = Some(thread::spawn(move || {
            let _ = hypr.focus_window_matching(crate::hypr::DEFAULT_POE_WINDOW_REGEX);
            cap_trig.store(false, Ordering::SeqCst);
            while !cap_trig.load(Ordering::Relaxed) && !wstop.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_millis(25));
            }
            if !wstop.load(Ordering::Relaxed) {
                let raw = clip
                    .copy_with_sentinel(&|| vinput.press_ctrl_c(true), 400, 15, 8)
                    .unwrap_or_default();
                let mut st = state.lock().unwrap();
                let db = st.ensure_mod_db();
                if let Some(item) = parse_item(&raw) {
                    if let Some(ref mut b) = st.builder {
                        b.apply_scanned_item(&db, &item);
                        b.ensure_search(&db);
                    }
                } else if let Some(ref mut b) = st.builder {
                    b.msg = format!(
                        "Could not read PoE item — hover item and press {} again",
                        capture_key.to_ascii_uppercase()
                    );
                    b.is_error = true;
                }
            }
            {
                let mut st = state.lock().unwrap();
                if let Some(ref mut b) = st.builder {
                    b.scanning = false;
                }
            }
            if let Ok(Some(win)) = hypr.find_window_by_class(HUD_WINDOW_CLASS) {
                let _ = hypr.focus_window_by_address(&win.address);
            }
            pending
                .lock()
                .unwrap()
                .push_back("restore_idle_hotkeys".into());
            wake.wake();
        }));
    }

    fn start_sync_db(&mut self) {
        {
            let mut st = self.state.lock().unwrap();
            if let Some(ref mut b) = st.builder {
                if b.syncing_db {
                    return;
                }
                b.syncing_db = true;
                b.msg = "Downloading RePoE GGPK mod database…".into();
                b.is_error = false;
            }
        }
        self.wake.wake();
        let state = Arc::clone(&self.state);
        let wake = Arc::clone(&self.wake);
        thread::spawn(move || {
            let dest = default_mod_db_file();
            let res = sync_mod_db_from_repoe(&dest);
            let mut st = state.lock().unwrap();
            match res {
                Ok(sum) => {
                    let fresh = Arc::new(ModDb::load(&dest));
                    st.mod_db = Some(Arc::clone(&fresh));
                    if let Some(ref mut b) = st.builder {
                        b.syncing_db = false;
                        b.cache_dirty = true;
                        b.ensure_search(&fresh);
                        b.msg = format!(
                            "Synced RePoE DB: {} profiles, {} mod groups ({} tiers)",
                            sum.profiles, sum.mods, sum.tiers
                        );
                        b.is_error = false;
                    }
                }
                Err(e) => {
                    if let Some(ref mut b) = st.builder {
                        b.syncing_db = false;
                        b.msg = format!("Sync failed: {e}");
                        b.is_error = true;
                    }
                }
            }
            wake.wake();
        });
    }

    fn dispatch_cmd(&mut self, cmd: &str) {
        match cmd {
            "builder_open" => {
                self.resize_hud_window(
                    HUD_BUILDER_WIDTH,
                    HUD_BUILDER_HEIGHT,
                    HUD_BUILDER_POS_X,
                    HUD_BUILDER_POS_Y,
                );
            }
            "builder_close" => {
                self.stop_worker();
                self.set_hotkeys("idle");
                self.resize_hud_window(HUD_WIDTH, HUD_HEIGHT, HUD_POS_X, HUD_POS_Y);
            }
            "builder_scan" => self.start_builder_scan(),
            "builder_sync_db" => self.start_sync_db(),
            "minimize" => {
                if let Some(ref sock) = self.tray_sock {
                    send_ipc_best_effort(sock, &IpcRequest::Hide);
                } else {
                    self.should_exit.store(true, Ordering::SeqCst);
                }
            }
            "quit_app" => {
                self.quit_requested = true;
                if let Some(ref sock) = self.tray_sock {
                    send_ipc_best_effort(sock, &IpcRequest::Quit);
                }
                self.should_exit.store(true, Ordering::SeqCst);
            }
            "close" => self.should_exit.store(true, Ordering::SeqCst),
            "global_toggle" => {
                if self.state.lock().unwrap().builder.is_some() {
                    let mut st = self.state.lock().unwrap();
                    if let Some(ref mut b) = st.builder {
                        b.msg = "Save or Cancel recipe builder before pressing F7".into();
                        b.is_error = false;
                    }
                    return;
                }
                let is_running = self.state.lock().unwrap().phase == Phase::Running;
                if is_running {
                    self.worker_stop.store(true, Ordering::SeqCst);
                } else {
                    self.start_rolling();
                }
            }
            "start" => self.start_rolling(),
            "pause" | "stop_active" => {
                self.stop_worker();
                {
                    let mut st = self.state.lock().unwrap();
                    if st.phase.is_active() {
                        st.phase = if st.phase == Phase::Running {
                            Phase::Paused
                        } else {
                            Phase::Idle
                        };
                        st.status_msg = "Stopped".into();
                        st.status_tone = Tone::Warning;
                    }
                }
                self.set_hotkeys("idle");
            }
            "calibrate" => self.start_calibrate(false),
            "calibrate_all" => self.start_calibrate(true),
            "test" => self.start_test(),
            "restore_idle_hotkeys" => {
                let finished = self.worker_handle.as_ref().is_none_or(|h| h.is_finished());
                if finished {
                    if let Some(h) = self.worker_handle.take() {
                        let _ = h.join();
                    }
                    self.set_hotkeys("idle");
                }
            }
            _ => {}
        }
    }
}

pub fn run_interactive_hud(opts: HudOptions) -> i32 {
    let presets_path = default_presets_file();
    let coords_path = default_coords_file();
    let recipes_path = default_recipes_file();

    let cfg = load_presets_config(&presets_path);
    let coords = load_profile(&opts.profile_name, &coords_path);
    let (recipes, _) = load_recipes(&recipes_path, true, true);
    let theme = load_theme();

    let clip = match Clipboard::detect() {
        Ok(c) => Arc::new(c),
        Err(e) => {
            eprintln!("poe-craft hud error: {e}");
            return 1;
        }
    };
    let wake = match WakePipe::new() {
        Ok(w) => Arc::new(w),
        Err(e) => {
            eprintln!("poe-craft hud error: {e}");
            return 1;
        }
    };

    let has_tray = opts.tray_sock.is_some();
    let mut hud_state = HudState::new(
        cfg,
        coords,
        opts.profile_name,
        presets_path,
        coords_path,
        recipes_path,
        recipes,
        opts.toggle_key,
        opts.capture_key,
        theme,
    );
    hud_state.has_tray = has_tray;
    let state = Arc::new(Mutex::new(hud_state));

    // Enter raw terminal & draw frame 1 IMMEDIATELY before opening uinput / binding hotkeys!
    let _term_guard = RawTermGuard::enter();
    {
        let (cols, rows) = terminal_size();
        let frame = state.lock().unwrap().render(cols, rows);
        let _ = std::io::stdout().write_all(frame.as_bytes());
        let _ = std::io::stdout().flush();
    }

    let vinput = match VirtualInput::open_default() {
        Ok(v) => Arc::new(v),
        Err(e) => {
            drop(_term_guard);
            eprintln!("poe-craft hud error: {e}");
            return 1;
        }
    };

    let should_exit = Arc::new(AtomicBool::new(false));
    let winch_flag = Arc::new(AtomicBool::new(false));
    let _ = flag::register(signal_hook::consts::SIGINT, Arc::clone(&should_exit));
    let _ = flag::register(signal_hook::consts::SIGTERM, Arc::clone(&should_exit));
    let _ = flag::register(signal_hook::consts::SIGWINCH, Arc::clone(&winch_flag));

    let mut runner = InteractiveRunner {
        hypr: HyprlandClient::new(),
        clip,
        notifier: Notifier::new(opts.sound, opts.desktop_notify),
        vinput,
        window_regex: opts.window_regex,
        check_window: opts.check_window,
        tray_sock: opts.tray_sock,
        last_tray_push: None,
        quit_requested: false,
        state,
        pending_actions: Arc::new(Mutex::new(VecDeque::new())),
        wake,
        should_exit,
        worker_stop: Arc::new(AtomicBool::new(false)),
        capture_trigger: Arc::new(AtomicBool::new(false)),
        worker_handle: None,
        hk: None,
        hk_mode: String::new(),
    };

    runner.set_hotkeys("idle");
    runner.push_tray_status(true);
    let mut pending_bytes: Vec<u8> = Vec::new();
    let stdin_fd = libc::STDIN_FILENO;

    while !runner.should_exit.load(Ordering::Relaxed) {
        runner.push_tray_status(false);
        let (cols, rows) = terminal_size();
        let frame = runner.state.lock().unwrap().render(cols, rows);
        if std::io::stdout().write_all(frame.as_bytes()).is_err()
            || std::io::stdout().flush().is_err()
        {
            break;
        }

        let mut fds = [
            libc::pollfd {
                fd: stdin_fd,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: runner.wake.read_fd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        let rc = unsafe { libc::poll(fds.as_mut_ptr(), 2, 200) };
        if rc < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() != std::io::ErrorKind::Interrupted {
                break;
            }
        }

        let _ = winch_flag.swap(false, Ordering::Relaxed);
        if (fds[1].revents & libc::POLLIN) != 0 {
            runner.wake.drain();
        }

        if (fds[0].revents & libc::POLLIN) != 0 {
            let mut buf = [0u8; 4096];
            let n = unsafe { libc::read(stdin_fd, buf.as_mut_ptr().cast(), buf.len()) };
            if n <= 0 {
                break;
            }
            pending_bytes.extend_from_slice(&buf[..n as usize]);
            let (events, leftover) = parse_input_events(&pending_bytes);
            pending_bytes = leftover;

            let in_builder = runner.state.lock().unwrap().builder.is_some();
            let list_slots = if in_builder {
                rows.saturating_sub(13).max(4)
            } else {
                rows.saturating_sub(11).max(1)
            };
            for ev in events {
                let cmd = match ev {
                    InputEvent::Mouse(m) => {
                        runner.state.lock().unwrap().handle_mouse(m, list_slots)
                    }
                    InputEvent::Key(k) => {
                        let clip_txt = if k == "ctrl_v" {
                            runner.clip.get_text()
                        } else {
                            String::new()
                        };
                        runner
                            .state
                            .lock()
                            .unwrap()
                            .handle_key(&k, &clip_txt, list_slots)
                    }
                };
                if let Some(c) = cmd {
                    runner.dispatch_cmd(&c);
                    if runner.should_exit.load(Ordering::Relaxed) {
                        break;
                    }
                }
            }
        }

        while !runner.should_exit.load(Ordering::Relaxed) {
            let next = runner.pending_actions.lock().unwrap().pop_front();
            let Some(cmd) = next else {
                break;
            };
            runner.dispatch_cmd(&cmd);
        }
    }

    runner.stop_worker();
    if let Some(mut hk) = runner.hk.take() {
        hk.stop();
    }
    if !runner.quit_requested
        && let Some(ref sock) = runner.tray_sock
    {
        send_ipc_best_effort(
            sock,
            &IpcRequest::Status(HudStatusUpdate {
                pid: None,
                status: CraftTrayStatus::Idle,
                summary: "Minimized (click to open)".into(),
                rolls: 0,
                closed: true,
            }),
        );
    }
    0
}
