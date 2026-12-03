//! Cross-platform native `egui` / `eframe` GUI for `poe-craft` with integrated
//! single-process system tray, dynamic Material 3 theming, slim mini-bar mode,
//! and PoEDB Visual Recipe Builder.

mod builder_view;
mod craft_view;

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use eframe::egui::{self, Color32, CornerRadius, RichText, Stroke, Vec2, ViewportCommand};

use crate::app::{IpcRequest, start_single_instance_listener};
use crate::clipboard::{Clipboard, ClipboardLike};
use crate::config::{
    CoordProfile, PoePresetsConfig, default_coords_file, default_presets_file,
    default_recipes_file, load_presets_config, load_profile, orb_display_name, required_orb_slots,
    save_presets_config, save_profile,
};
use crate::engine::{AltSpamEngine, EngineConfig, RunStatus};
use crate::hypr::{DEFAULT_POE_WINDOW_REGEX, HyprLike, Point};
use crate::matcher::{MatchRule, evaluate};
use crate::mod_db::{ModDb, default_mod_db_file, sync_mod_db_from_repoe};
use crate::notify::Notifier;
use crate::parser::{CurrencyKind, parse_item};
use crate::platform::{HotkeyGuard, Platform};
use crate::recipe::{
    DecisionKind, Recipe, decide_next_action, delete_recipe_json, load_recipes, upsert_recipe_json,
    validate_recipe_target,
};
use crate::recipe_builder::{
    BuilderSpec, BuilderUi, compile_builder_recipe, infer_builder_spec_from_recipe,
};
use crate::recipe_engine::{RecipeEngine, RecipeEngineConfig, format_spent_map};
use crate::theme::{HudTheme, Rgb, load_theme};
use crate::tray::{CraftTrayStatus, TrayAction, TrayHandle, render_orb_rgba};
use crate::uinput::VirtualInputLike;

pub const GUI_APP_ID: &str = "poe-craft";
pub const GUI_NORMAL_SIZE: [f32; 2] = [660.0, 380.0];
pub const GUI_BUILDER_SIZE: [f32; 2] = [880.0, 560.0];
pub const GUI_DEFAULT_POS: [f32; 2] = [950.0, 140.0];
pub const GUI_BUILDER_POS: [f32; 2] = [840.0, 140.0];

#[derive(Debug, Clone)]
pub struct GuiOptions {
    pub profile_name: String,
    pub toggle_key: String,
    pub capture_key: String,
    pub window_regex: String,
    pub check_window: bool,
    pub sound: bool,
    pub desktop_notify: bool,
    pub start_hidden: bool,
}

impl Default for GuiOptions {
    fn default() -> Self {
        Self {
            profile_name: "default".into(),
            toggle_key: "f7".into(),
            capture_key: "f9".into(),
            window_regex: DEFAULT_POE_WINDOW_REGEX.into(),
            check_window: true,
            sound: true,
            desktop_notify: true,
            start_hidden: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuiPhase {
    Idle,
    Running,
    Paused,
    Hit,
    Error,
    Limit,
    Cal,
    Test,
}

impl GuiPhase {
    pub fn is_active(self) -> bool {
        matches!(self, Self::Running | Self::Cal | Self::Test)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Running => "rolling",
            Self::Paused => "paused",
            Self::Hit => "hit!",
            Self::Error => "error",
            Self::Limit => "limit",
            Self::Cal => "calibrating",
            Self::Test => "testing",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiTone {
    Muted,
    Primary,
    Secondary,
    Tertiary,
    Warning,
    Error,
    Text,
}

pub fn rgb_to_c32(rgb: Rgb) -> Color32 {
    Color32::from_rgb(rgb.0, rgb.1, rgb.2)
}

pub fn tone_color(t: &HudTheme, tone: UiTone) -> Color32 {
    rgb_to_c32(match tone {
        UiTone::Muted => t.muted,
        UiTone::Primary => t.primary,
        UiTone::Secondary => t.secondary,
        UiTone::Tertiary => t.tertiary,
        UiTone::Warning => t.warning,
        UiTone::Error => t.error,
        UiTone::Text => t.text,
    })
}

pub enum GuiEvent {
    ToggleVisible,
    ShowWindow,
    HideWindow,
    GlobalToggleF7,
    StopActive,
    RestoreIdleHotkeys,
    Quit,
}

pub struct SharedUiState {
    pub cfg: PoePresetsConfig,
    pub coords: Option<CoordProfile>,
    pub profile_name: String,
    pub presets_path: PathBuf,
    pub coords_path: PathBuf,
    pub recipes_path: PathBuf,
    pub recipes: Vec<Recipe>,
    pub mod_db: Option<Arc<ModDb>>,
    pub builder: Option<BuilderUi>,

    pub phase: GuiPhase,
    pub cal_step: usize,
    pub cal_total: usize,
    pub rolls: usize,
    pub rate: f64,
    pub elapsed_s: f64,
    pub spent_summary: String,
    pub status_msg: String,
    pub status_tone: UiTone,
    pub mod_lines: Vec<String>,

    pub naming_preset: bool,
    pub preset_name_buf: String,
    pub custom_mod_buf: String,
    pub craft_session_open: bool,
    pub active_craft_title: String,
    pub active_craft_goal: String,
    pub active_craft_item_name: String,
    pub show_calibrate: bool,
    pub visible: bool,
}

impl SharedUiState {
    pub fn ensure_mod_db(&mut self) -> Arc<ModDb> {
        if let Some(ref db) = self.mod_db {
            return Arc::clone(db);
        }
        let db = Arc::new(ModDb::load(&default_mod_db_file()));
        self.mod_db = Some(Arc::clone(&db));
        db
    }

    pub fn active_recipe(&self) -> Option<&Recipe> {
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
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| rec.default_target.clone())
    }

    pub fn set_active_recipe_target(&mut self, value: String) {
        if let Some(rec) = self.active_recipe().cloned() {
            self.cfg.recipe_targets.insert(rec.id, value);
            let _ = save_presets_config(&self.cfg, &self.presets_path);
        }
    }

    pub fn active_tab(&self) -> &str {
        match self.cfg.active_tab.as_str() {
            "mods" | "sockets" | "recipes" => &self.cfg.active_tab,
            _ => "mods",
        }
    }
}

pub struct PoeCraftApp {
    pub state: Arc<Mutex<SharedUiState>>,
    pub theme: HudTheme,
    pub opts: GuiOptions,
    pub platform: Option<Platform>,
    pub platform_err: Option<String>,
    pub clip: Option<Arc<Clipboard>>,
    pub notifier: Notifier,

    pub ev_tx: Sender<GuiEvent>,
    pub ev_rx: Receiver<GuiEvent>,
    pub repaint_ctx: Arc<Mutex<Option<egui::Context>>>,

    pub worker_stop: Arc<AtomicBool>,
    pub capture_trigger: Arc<AtomicBool>,
    pub worker_handle: Option<thread::JoinHandle<()>>,
    pub hotkey_guard: Option<Box<dyn HotkeyGuard>>,
    pub hotkey_mode: String,

    pub tray: Option<TrayHandle>,
    pub last_tray_sig: Option<(bool, CraftTrayStatus, usize, String)>,
    pub last_window_mode: u8, // 0 = normal, 1 = builder
    pub saved_normal_size: [f32; 2],
    pub style_applied: bool,
    pub ipc_stop: Arc<AtomicBool>,
}

impl PoeCraftApp {
    fn new(opts: GuiOptions) -> Self {
        let presets_path = default_presets_file();
        let coords_path = default_coords_file();
        let recipes_path = default_recipes_file();

        let cfg = load_presets_config(&presets_path);
        let coords = load_profile(&opts.profile_name, &coords_path);
        let (recipes, _) = load_recipes(&recipes_path, true, false);
        let theme = load_theme();

        let (platform, platform_err) = match Platform::detect() {
            Ok(p) => (Some(p), None),
            Err(e) => (None, Some(e)),
        };
        let clip = Clipboard::detect().ok().map(Arc::new);
        let notifier = Notifier::new(opts.sound, opts.desktop_notify);

        let initial_msg = if let Some(ref pe) = platform_err {
            format!("Backend warning: {pe}")
        } else if let Some(ref p) = platform {
            format!("Ready ({}) · F7 start/pause", p.backend_name())
        } else {
            "Ready · press F7 to start".into()
        };
        let initial_tone = if platform_err.is_some() {
            UiTone::Warning
        } else {
            UiTone::Muted
        };

        let state = Arc::new(Mutex::new(SharedUiState {
            cfg,
            coords,
            profile_name: opts.profile_name.clone(),
            presets_path,
            coords_path,
            recipes_path,
            recipes,
            mod_db: None,
            builder: None,
            phase: GuiPhase::Idle,
            cal_step: 1,
            cal_total: 2,
            rolls: 0,
            rate: 0.0,
            elapsed_s: 0.0,
            spent_summary: String::new(),
            status_msg: initial_msg,
            status_tone: initial_tone,
            mod_lines: Vec::new(),
            naming_preset: false,
            preset_name_buf: String::new(),
            custom_mod_buf: String::new(),
            craft_session_open: false,
            active_craft_title: String::new(),
            active_craft_goal: String::new(),
            active_craft_item_name: String::new(),
            show_calibrate: false,
            visible: !opts.start_hidden,
        }));

        let (ev_tx, ev_rx) = mpsc::channel::<GuiEvent>();
        let repaint_ctx: Arc<Mutex<Option<egui::Context>>> = Arc::new(Mutex::new(None));

        // Start integrated system tray
        let (tray_tx, tray_rx) = mpsc::channel::<TrayAction>();
        let tray = TrayHandle::start(tray_tx).ok();

        let ipc_stop = Arc::new(AtomicBool::new(false));

        let ev_tx_tray = ev_tx.clone();
        let rctx_tray = Arc::clone(&repaint_ctx);
        let state_tray = Arc::clone(&state);
        let ipc_stop_tray = Arc::clone(&ipc_stop);
        let _ = thread::Builder::new()
            .name("poe-craft-tray-ev".into())
            .spawn(move || {
                while let Ok(act) = tray_rx.recv() {
                    let ev = match act {
                        TrayAction::ToggleHud => GuiEvent::ToggleVisible,
                        TrayAction::TriggerF7 => GuiEvent::GlobalToggleF7,
                        TrayAction::Quit => GuiEvent::Quit,
                    };
                    dispatch_external_event(
                        ev,
                        &state_tray,
                        &ev_tx_tray,
                        &rctx_tray,
                        &ipc_stop_tray,
                    );
                }
            });

        // Start single-instance IPC listener (so Super+P / desktop launcher toggles this window!)
        let ev_tx_ipc = ev_tx.clone();
        let rctx_ipc = Arc::clone(&repaint_ctx);
        let state_ipc = Arc::clone(&state);
        let ipc_stop_cb = Arc::clone(&ipc_stop);
        start_single_instance_listener(Arc::clone(&ipc_stop), move |req| {
            let mapped = match req {
                IpcRequest::Show => Some(GuiEvent::ShowWindow),
                IpcRequest::Hide => Some(GuiEvent::HideWindow),
                IpcRequest::Toggle => Some(GuiEvent::ToggleVisible),
                IpcRequest::TriggerF7 => Some(GuiEvent::GlobalToggleF7),
                IpcRequest::Quit => Some(GuiEvent::Quit),
                _ => None,
            };
            if let Some(ev) = mapped {
                dispatch_external_event(ev, &state_ipc, &ev_tx_ipc, &rctx_ipc, &ipc_stop_cb);
            }
        });

        // Start Hyprland hover-focus watcher so hovering back over the pinned HUD from a
        // fullscreen game (`fullscreen: 2` + pointer constraint / `mouse_refocus = false`)
        // reliably restores keyboard & pointer focus to `poe-craft` without switching windows.
        #[cfg(target_os = "linux")]
        start_hypr_hover_focus_watcher(
            Arc::clone(&state),
            Arc::clone(&repaint_ctx),
            Arc::clone(&ipc_stop),
            !opts.start_hidden,
        );

        let mut app = Self {
            state,
            theme,
            opts,
            platform,
            platform_err,
            clip,
            notifier,
            ev_tx,
            ev_rx,
            repaint_ctx,
            worker_stop: Arc::new(AtomicBool::new(false)),
            capture_trigger: Arc::new(AtomicBool::new(false)),
            worker_handle: None,
            hotkey_guard: None,
            hotkey_mode: String::new(),
            tray,
            last_tray_sig: None,
            last_window_mode: 0,
            saved_normal_size: GUI_NORMAL_SIZE,
            style_applied: false,
            ipc_stop,
        };
        app.set_hotkeys("idle");
        app
    }

    pub fn request_repaint(&self) {
        if let Ok(g) = self.repaint_ctx.lock()
            && let Some(ref ctx) = *g
        {
            ctx.request_repaint();
        }
    }

    pub fn set_hotkeys(&mut self, mode: &str) {
        if self.hotkey_mode == mode {
            return;
        }
        self.hotkey_guard = None;
        self.hotkey_mode = mode.to_string();

        let Some(ref platform) = self.platform else {
            return;
        };

        let tx_t = self.ev_tx.clone();
        let rctx_t = Arc::clone(&self.repaint_ctx);
        let st_t = Arc::clone(&self.state);
        let ipc_t = Arc::clone(&self.ipc_stop);
        let on_toggle: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            dispatch_external_event(GuiEvent::GlobalToggleF7, &st_t, &tx_t, &rctx_t, &ipc_t);
        });

        let cap_trig = Arc::clone(&self.capture_trigger);
        let rctx_c = Arc::clone(&self.repaint_ctx);
        let on_capture: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            cap_trig.store(true, Ordering::SeqCst);
            if let Ok(g) = rctx_c.lock()
                && let Some(ref c) = *g
            {
                c.request_repaint();
            }
        });

        let wstop = Arc::clone(&self.worker_stop);
        let cap_a = Arc::clone(&self.capture_trigger);
        let tx_a = self.ev_tx.clone();
        let rctx_a = Arc::clone(&self.repaint_ctx);
        let on_abort: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            wstop.store(true, Ordering::SeqCst);
            cap_a.store(true, Ordering::SeqCst);
            let _ = tx_a.send(GuiEvent::StopActive);
            if let Ok(g) = rctx_a.lock()
                && let Some(ref c) = *g
            {
                c.request_repaint();
            }
        });

        let res = match mode {
            "idle" => platform.bind_hotkeys(&self.opts.toggle_key, on_toggle, None, None),
            "running" => platform.bind_hotkeys(
                &self.opts.toggle_key,
                on_toggle,
                Some("esc"),
                Some(on_abort),
            ),
            _ => platform.bind_hotkeys(
                &self.opts.capture_key,
                on_capture,
                Some("esc"),
                Some(on_abort),
            ),
        };

        match res {
            Ok(guard) => self.hotkey_guard = Some(guard),
            Err(e) => {
                if let Ok(mut st) = self.state.lock() {
                    st.status_msg = format!("Hotkey warning: {e}");
                    st.status_tone = UiTone::Warning;
                }
            }
        }
    }

    pub fn stop_worker(&mut self) {
        self.worker_stop.store(true, Ordering::SeqCst);
        self.capture_trigger.store(true, Ordering::SeqCst);
        if let Some(h) = self.worker_handle.take() {
            let _ = h.join();
        }
        self.worker_stop.store(false, Ordering::SeqCst);
        self.capture_trigger.store(false, Ordering::SeqCst);
    }

    fn apply_theme(&mut self, ctx: &egui::Context) {
        if self.style_applied {
            return;
        }
        self.style_applied = true;
        let t = self.theme;
        let mut visuals = egui::Visuals::dark();
        let bg = rgb_to_c32(t.bg);
        let extreme = rgb_to_c32(t.extreme_bg);
        let surf = rgb_to_c32(t.surface_edit);
        let surf_hi = rgb_to_c32(t.surface_hi);
        let border = rgb_to_c32(t.border);
        let border_hi = rgb_to_c32(t.border_hi);
        let pri = rgb_to_c32(t.primary);
        let txt = rgb_to_c32(t.text);
        let txt_soft = Color32::from_rgb(196, 204, 216);

        visuals.window_fill = bg;
        visuals.panel_fill = bg;
        visuals.extreme_bg_color = extreme;
        visuals.faint_bg_color = surf;
        visuals.override_text_color = Some(txt);
        visuals.selection.bg_fill = Color32::from_rgba_unmultiplied(pri.r(), pri.g(), pri.b(), 48);
        visuals.selection.stroke = Stroke::new(1.0, pri);

        // Keep identical 1.0px stroke and 0.0 expansion across states so hovering/clicking never jitters.
        visuals.widgets.noninteractive.bg_fill = surf;
        visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, border);
        visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, txt);
        visuals.widgets.noninteractive.corner_radius = CornerRadius::same(5);
        visuals.widgets.noninteractive.expansion = 0.0;

        visuals.widgets.inactive.bg_fill = surf;
        visuals.widgets.inactive.weak_bg_fill = surf;
        visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, border);
        visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, txt_soft);
        visuals.widgets.inactive.corner_radius = CornerRadius::same(5);
        visuals.widgets.inactive.expansion = 0.0;

        visuals.widgets.hovered.bg_fill = surf_hi;
        visuals.widgets.hovered.weak_bg_fill = surf_hi;
        visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, border_hi);
        visuals.widgets.hovered.fg_stroke = Stroke::new(1.0, txt);
        visuals.widgets.hovered.corner_radius = CornerRadius::same(5);
        visuals.widgets.hovered.expansion = 0.0;

        visuals.widgets.active.bg_fill = surf_hi;
        visuals.widgets.active.bg_stroke = Stroke::new(1.0, pri);
        visuals.widgets.active.fg_stroke = Stroke::new(1.0, pri);
        visuals.widgets.active.corner_radius = CornerRadius::same(5);
        visuals.widgets.active.expansion = 0.0;

        visuals.widgets.open.bg_fill = surf_hi;
        visuals.widgets.open.weak_bg_fill = surf_hi;
        visuals.widgets.open.bg_stroke = Stroke::new(1.0, pri);
        visuals.widgets.open.fg_stroke = Stroke::new(1.0, txt);
        visuals.widgets.open.corner_radius = CornerRadius::same(5);
        visuals.widgets.open.expansion = 0.0;

        visuals.window_corner_radius = CornerRadius::same(8);
        visuals.window_stroke = Stroke::new(1.0, border_hi);
        visuals.popup_shadow = egui::epaint::Shadow::NONE;

        let mut style = (*ctx.style()).clone();
        style.visuals = visuals;
        style.spacing.item_spacing = egui::vec2(6.0, 4.0);
        style.spacing.button_padding = egui::vec2(8.0, 3.0);
        style.spacing.interact_size = egui::vec2(28.0, 22.0);
        let mut scroll = egui::style::ScrollStyle::solid();
        scroll.bar_width = 6.0;
        scroll.bar_inner_margin = 3.0;
        scroll.bar_outer_margin = 2.0;
        scroll.handle_min_length = 24.0;
        style.spacing.scroll = scroll;
        style.animation_time = 0.0;
        ctx.set_style(style);

        // Ensure initial Hyprland placement starts comfortably down from the top bar
        // (even if an earlier session registered the dynamic rule at a higher y).
        #[cfg(target_os = "linux")]
        if std::env::var("HYPRLAND_INSTANCE_SIGNATURE").is_ok_and(|s| !s.trim().is_empty()) {
            let hypr = crate::hypr::HyprlandClient::new();
            if let Ok(Some(win)) = hypr.find_window_by_class(GUI_APP_ID)
                && win.at.1 < GUI_DEFAULT_POS[1] as i32
            {
                let _ = hypr.resize_and_move_window(
                    &win.address,
                    win.size.0.max(GUI_NORMAL_SIZE[0] as i32),
                    win.size.1.max(GUI_NORMAL_SIZE[1] as i32),
                    win.at.0,
                    GUI_DEFAULT_POS[1] as i32,
                );
            }
        }
    }

    fn sync_window_visibility(&mut self, ctx: &egui::Context, visible: bool) {
        if let Ok(mut st) = self.state.lock() {
            st.visible = visible;
        }
        #[cfg(target_os = "linux")]
        if hypr_apply_visibility_now(visible) {
            self.sync_tray();
            return;
        }
        ctx.send_viewport_cmd(ViewportCommand::Visible(visible));
        if visible {
            ctx.send_viewport_cmd(ViewportCommand::Focus);
        }
        self.sync_tray();
    }

    fn sync_window_size(&mut self, ctx: &egui::Context) {
        let has_builder = self.state.lock().unwrap().builder.is_some();
        let mode: u8 = u8::from(has_builder);
        let cur_sz = ctx.screen_rect().size();
        if mode == 0 && self.last_window_mode == 0 && cur_sz.x >= 460.0 && cur_sz.y >= 260.0 {
            self.saved_normal_size = [cur_sz.x, cur_sz.y];
        }
        if mode == self.last_window_mode {
            return;
        }
        self.last_window_mode = mode;

        let sz = if has_builder {
            [
                cur_sz.x.max(GUI_BUILDER_SIZE[0]),
                cur_sz.y.max(GUI_BUILDER_SIZE[1]),
            ]
        } else {
            self.saved_normal_size
        };

        // On Hyprland, resize via compositor IPC while anchoring the window's top-left corner
        // (Hyprland resizes from center by default, which otherwise shifts the titlebar off-screen
        // when expanding into the Visual Recipe Builder).
        #[cfg(target_os = "linux")]
        if std::env::var("HYPRLAND_INSTANCE_SIGNATURE").is_ok_and(|s| !s.trim().is_empty()) {
            let hypr = crate::hypr::HyprlandClient::new();
            if let Ok(Some(win)) = hypr.find_window_by_class(GUI_APP_ID) {
                let target_x = win.at.0.max(16);
                let target_y = win.at.1.max(48);
                let _ = hypr.resize_and_move_window(
                    &win.address,
                    sz[0] as i32,
                    sz[1] as i32,
                    target_x,
                    target_y,
                );
                return;
            }
        }
        ctx.send_viewport_cmd(ViewportCommand::InnerSize(Vec2::new(sz[0], sz[1])));
    }

    fn sync_tray(&mut self) {
        let Some(ref tray) = self.tray else {
            return;
        };
        let (vis, status, rolls, msg) = {
            let st = self.state.lock().unwrap();
            let ts = match st.phase {
                GuiPhase::Running => CraftTrayStatus::Running,
                GuiPhase::Hit => CraftTrayStatus::Hit,
                GuiPhase::Error | GuiPhase::Limit => CraftTrayStatus::Error,
                GuiPhase::Cal | GuiPhase::Test => CraftTrayStatus::Armed,
                GuiPhase::Idle | GuiPhase::Paused => CraftTrayStatus::Idle,
            };
            (st.visible, ts, st.rolls, st.status_msg.clone())
        };
        let sig = (vis, status, rolls, msg.clone());
        if self.last_tray_sig.as_ref() == Some(&sig) {
            return;
        }
        self.last_tray_sig = Some(sig);
        tray.update(|s| {
            s.hud_visible = vis;
            s.hud_alive = true;
            s.craft_status = status;
            s.rolls = rolls;
            s.summary = msg;
        });
    }

    pub fn start_rolling(&mut self) {
        let Some(platform) = self.platform.clone() else {
            if let Ok(mut st) = self.state.lock() {
                st.status_msg = self
                    .platform_err
                    .clone()
                    .unwrap_or_else(|| "Platform backend unavailable".into());
                st.status_tone = UiTone::Error;
            }
            return;
        };
        let Some(clip) = self.clip.clone() else {
            if let Ok(mut st) = self.state.lock() {
                st.status_msg = "Clipboard unavailable".into();
                st.status_tone = UiTone::Error;
            }
            return;
        };

        self.stop_worker();
        let (tab, cfg_snap, coords_opt, rec_opt, rec_target) = {
            let st = self.state.lock().unwrap();
            if st.builder.is_some() {
                return;
            }
            (
                st.active_tab().to_string(),
                st.cfg.clone(),
                st.coords.clone(),
                st.active_recipe().cloned(),
                st.active_recipe_target(),
            )
        };

        if tab == "recipes" {
            let Some(rec) = rec_opt else {
                let mut st = self.state.lock().unwrap();
                st.status_msg = "No recipe selected".into();
                st.status_tone = UiTone::Error;
                return;
            };
            if let Some(err) = validate_recipe_target(&rec, &rec_target) {
                let mut st = self.state.lock().unwrap();
                st.status_msg = err;
                st.status_tone = UiTone::Error;
                return;
            }
            let Some(prof) = coords_opt.filter(|p| {
                p.missing_slots(rec.orbs.iter().map(String::as_str))
                    .is_empty()
            }) else {
                let mut st = self.state.lock().unwrap();
                st.status_msg = "Click Calibrate to capture missing orb coordinates first".into();
                st.status_tone = UiTone::Warning;
                return;
            };

            let mut r_cfg = RecipeEngineConfig::new(
                rec.clone(),
                prof.currencies.clone(),
                prof.item_pos,
                rec_target,
            );
            r_cfg.max_steps = cfg_snap.max_rolls;
            r_cfg.post_click_delay_ms = cfg_snap.delay_ms;
            r_cfg.check_window = self.opts.check_window;
            r_cfg.window_regex = self.opts.window_regex.clone();

            {
                let mut st = self.state.lock().unwrap();
                st.phase = GuiPhase::Running;
                st.craft_session_open = true;
                st.show_calibrate = false;
                st.active_craft_title = rec.name.clone();
                st.active_craft_goal = if rec.uses_target() {
                    format!("Target: {}", r_cfg.target)
                } else if let Some(ref bspec) = rec.builder_spec {
                    bspec.preview_stop_text()
                } else if !rec.description.is_empty() {
                    rec.description.clone()
                } else {
                    format!("Orbs: {}", rec.orbs.join(", "))
                };
                st.active_craft_item_name.clear();
                st.mod_lines.clear();
                st.rolls = 0;
                st.elapsed_s = 0.0;
                st.rate = 0.0;
                st.spent_summary.clear();
                st.status_msg = format!("Running {}... (F7 pause / Esc stop)", rec.name);
                st.status_tone = UiTone::Tertiary;
            }
            self.set_hotkeys("running");

            let state = Arc::clone(&self.state);
            let stop = Arc::clone(&self.worker_stop);
            let notifier = self.notifier.clone();
            let ev_tx = self.ev_tx.clone();
            let rctx = Arc::clone(&self.repaint_ctx);

            self.worker_handle = Some(thread::spawn(move || {
                let _ = platform.focus_window_matching(&r_cfg.window_regex);
                let st_cb = Arc::clone(&state);
                let rc_cb = Arc::clone(&rctx);
                let engine = RecipeEngine::new(r_cfg, &platform, &platform, &*clip, &notifier)
                    .with_on_step(move |step, elapsed, spent, item, dec| {
                        if let Ok(mut st) = st_cb.lock() {
                            st.rolls = step;
                            st.elapsed_s = elapsed;
                            st.rate = if elapsed > 0.05 {
                                step as f64 / elapsed
                            } else {
                                0.0
                            };
                            st.spent_summary = format_spent_map(spent);
                            st.status_msg = dec.message.clone();
                            st.active_craft_item_name = item.name();
                            let mut lines: Vec<String> =
                                item.explicit_lines.iter().take(4).cloned().collect();
                            if lines.is_empty() {
                                lines.push(item.affix_summary());
                            }
                            st.mod_lines = lines;
                        }
                        if let Ok(g) = rc_cb.lock()
                            && let Some(ref c) = *g
                        {
                            c.request_repaint();
                        }
                    });

                let res = engine.run(&stop);
                if let Ok(mut st) = state.lock() {
                    st.rolls = res.steps;
                    st.elapsed_s = res.elapsed_s;
                    st.spent_summary = res.format_spent();
                    match res.status {
                        RunStatus::Hit | RunStatus::PreHit => {
                            st.phase = GuiPhase::Hit;
                            st.status_msg = format!("HIT! {}", res.message);
                            st.status_tone = UiTone::Secondary;
                        }
                        RunStatus::Aborted => {
                            st.phase = GuiPhase::Paused;
                            st.status_msg = format!("Paused: {}", res.message);
                            st.status_tone = UiTone::Warning;
                        }
                        RunStatus::MaxRolls => {
                            st.phase = GuiPhase::Limit;
                            st.status_msg = res.message;
                            st.status_tone = UiTone::Warning;
                        }
                        RunStatus::Error => {
                            st.phase = GuiPhase::Error;
                            st.status_msg = res.message;
                            st.status_tone = UiTone::Error;
                        }
                    }
                }
                let _ = ev_tx.send(GuiEvent::RestoreIdleHotkeys);
                if let Ok(g) = rctx.lock()
                    && let Some(ref c) = *g
                {
                    c.request_repaint();
                }
            }));
            return;
        }

        // Single-currency / Alch+Scour rolling
        let rule = match MatchRule::new(
            cfg_snap.active_regex.clone(),
            cfg_snap.mode,
            Vec::new(),
            Vec::new(),
            false,
            cfg_snap.include_fractured,
            false,
            cfg_snap.currency,
        ) {
            Ok(r) => r,
            Err(e) => {
                let mut st = self.state.lock().unwrap();
                st.status_msg = format!("Invalid target: {e}");
                st.status_tone = UiTone::Error;
                return;
            }
        };
        let Some(prof) = coords_opt.filter(|p| p.has_currency(cfg_snap.currency)) else {
            let mut st = self.state.lock().unwrap();
            st.status_msg = "Click Calibrate to capture orb + item positions first".into();
            st.status_tone = UiTone::Warning;
            return;
        };

        let (primary_pos, secondary_pos) = if cfg_snap.currency == CurrencyKind::AlchScour {
            (prof.get_slot("alch").unwrap(), prof.get_slot("scour"))
        } else {
            (prof.get_slot(cfg_snap.currency.as_str()).unwrap(), None)
        };

        let mut ecfg = EngineConfig::new(primary_pos, prof.item_pos, rule);
        ecfg.currency = cfg_snap.currency;
        ecfg.secondary_pos = secondary_pos;
        ecfg.max_rolls = cfg_snap.max_rolls;
        ecfg.post_click_delay_ms = cfg_snap.delay_ms;
        ecfg.check_window = self.opts.check_window;
        ecfg.window_regex = self.opts.window_regex.clone();

        {
            let mut st = self.state.lock().unwrap();
            st.phase = GuiPhase::Running;
            st.craft_session_open = true;
            st.show_calibrate = false;
            st.active_craft_title = format!("{} ({})", cfg_snap.currency.tab_label(), tab);
            st.active_craft_goal = cfg_snap.active_regex.clone();
            st.active_craft_item_name.clear();
            st.mod_lines.clear();
            st.rolls = 0;
            st.elapsed_s = 0.0;
            st.rate = 0.0;
            st.spent_summary.clear();
            st.status_msg = format!("Rolling ({})... (F7 pause / Esc stop)", cfg_snap.currency);
            st.status_tone = UiTone::Tertiary;
        }
        self.set_hotkeys("running");

        let state = Arc::clone(&self.state);
        let stop = Arc::clone(&self.worker_stop);
        let notifier = self.notifier.clone();
        let ev_tx = self.ev_tx.clone();
        let rctx = Arc::clone(&self.repaint_ctx);

        self.worker_handle = Some(thread::spawn(move || {
            let _ = platform.focus_window_matching(&ecfg.window_regex);
            let cur_tag = ecfg.currency.short_tag().to_ascii_lowercase();
            let cur_tag_cb = cur_tag.clone();
            let st_cb = Arc::clone(&state);
            let rc_cb = Arc::clone(&rctx);
            let engine = AltSpamEngine::new(ecfg, &platform, &platform, &*clip, &notifier)
                .with_on_roll(move |rolls, elapsed, item, mres| {
                    if let Ok(mut st) = st_cb.lock() {
                        st.rolls = rolls;
                        st.elapsed_s = elapsed;
                        st.rate = if elapsed > 0.05 {
                            rolls as f64 / elapsed
                        } else {
                            0.0
                        };
                        if rolls > 0 {
                            st.spent_summary = format!("{cur_tag_cb}:{rolls}");
                        }
                        st.active_craft_item_name = item.name();
                        st.mod_lines = if mres.target_text.is_empty() {
                            vec![item.affix_summary()]
                        } else {
                            mres.target_text.lines().take(4).map(String::from).collect()
                        };
                    }
                    if let Ok(g) = rc_cb.lock()
                        && let Some(ref c) = *g
                    {
                        c.request_repaint();
                    }
                });

            let res = engine.run(&stop);
            if let Ok(mut st) = state.lock() {
                st.rolls = res.rolls;
                st.elapsed_s = res.elapsed_s;
                if res.rolls > 0 {
                    st.spent_summary = format!("{cur_tag}:{}", res.rolls);
                }
                match res.status {
                    RunStatus::Hit | RunStatus::PreHit => {
                        st.phase = GuiPhase::Hit;
                        st.status_msg = format!("HIT! {}", res.message);
                        st.status_tone = UiTone::Secondary;
                    }
                    RunStatus::Aborted => {
                        st.phase = GuiPhase::Paused;
                        st.status_msg = format!("Paused: {}", res.message);
                        st.status_tone = UiTone::Warning;
                    }
                    RunStatus::MaxRolls => {
                        st.phase = GuiPhase::Limit;
                        st.status_msg = res.message;
                        st.status_tone = UiTone::Warning;
                    }
                    RunStatus::Error => {
                        st.phase = GuiPhase::Error;
                        st.status_msg = res.message;
                        st.status_tone = UiTone::Error;
                    }
                }
            }
            let _ = ev_tx.send(GuiEvent::RestoreIdleHotkeys);
            if let Ok(g) = rctx.lock()
                && let Some(ref c) = *g
            {
                c.request_repaint();
            }
        }));
    }

    pub fn start_calibrate(&mut self, all_slots: bool) {
        let (slots, need_item) = {
            let st = self.state.lock().unwrap();
            let all_needed: Vec<String> = if st.active_tab() == "recipes" {
                st.active_recipe()
                    .map(|r| r.orbs.clone())
                    .unwrap_or_else(|| vec!["alt".into()])
            } else {
                required_orb_slots(st.cfg.currency)
                    .into_iter()
                    .map(String::from)
                    .collect()
            };
            let missing: Vec<String> = if let (false, Some(c)) = (all_slots, st.coords.as_ref()) {
                let m: Vec<String> = all_needed
                    .iter()
                    .filter(|s| c.get_slot(s).is_none())
                    .cloned()
                    .collect();
                if m.is_empty() { all_needed } else { m }
            } else {
                all_needed.clone()
            };
            let need_item = all_slots || st.coords.is_none();
            (missing, need_item)
        };
        self.start_calibrate_slots(slots, need_item);
    }

    pub fn start_calibrate_slots(&mut self, slots: Vec<String>, need_item: bool) {
        let Some(platform) = self.platform.clone() else {
            return;
        };
        self.stop_worker();

        let (profile_name, coords_path, cap_key) = {
            let st = self.state.lock().unwrap();
            (
                st.profile_name.clone(),
                st.coords_path.clone(),
                self.opts.capture_key.to_ascii_uppercase(),
            )
        };

        let total = slots.len() + usize::from(need_item);
        if total == 0 {
            return;
        }
        {
            let mut st = self.state.lock().unwrap();
            st.phase = GuiPhase::Cal;
            st.cal_step = 1;
            st.cal_total = total;
            st.status_tone = UiTone::Tertiary;
        }
        self.set_hotkeys("capture");

        let state = Arc::clone(&self.state);
        let cap_trig = Arc::clone(&self.capture_trigger);
        let stop = Arc::clone(&self.worker_stop);
        let ev_tx = self.ev_tx.clone();
        let rctx = Arc::clone(&self.repaint_ctx);
        let win_re = self.opts.window_regex.clone();

        self.worker_handle = Some(thread::spawn(move || {
            let _ = platform.focus_window_matching(&win_re);
            let mut captured: HashMap<String, Point> = HashMap::new();
            let mut step = 0usize;

            for slot in &slots {
                step += 1;
                let name = orb_display_name(slot);
                if let Ok(mut st) = state.lock() {
                    st.cal_step = step;
                    st.status_msg = format!("[{step}/{total}] Hover {name} & press {cap_key}");
                }
                if let Ok(g) = rctx.lock()
                    && let Some(ref c) = *g
                {
                    c.request_repaint();
                }
                cap_trig.store(false, Ordering::SeqCst);
                while !cap_trig.load(Ordering::Relaxed) && !stop.load(Ordering::Relaxed) {
                    thread::sleep(Duration::from_millis(25));
                }
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                if let Ok(pt) = platform.get_cursor_pos() {
                    captured.insert(slot.clone(), pt);
                }
            }

            let mut item_pos: Option<Point> = None;
            if need_item && !stop.load(Ordering::Relaxed) {
                step += 1;
                if let Ok(mut st) = state.lock() {
                    st.cal_step = step;
                    st.status_msg = format!("[{step}/{total}] Hover Target Item & press {cap_key}");
                }
                if let Ok(g) = rctx.lock()
                    && let Some(ref c) = *g
                {
                    c.request_repaint();
                }
                cap_trig.store(false, Ordering::SeqCst);
                while !cap_trig.load(Ordering::Relaxed) && !stop.load(Ordering::Relaxed) {
                    thread::sleep(Duration::from_millis(25));
                }
                if !stop.load(Ordering::Relaxed) {
                    item_pos = platform.get_cursor_pos().ok();
                }
            }

            if !stop.load(Ordering::Relaxed) {
                let existing = state.lock().unwrap().coords.clone();
                let prof = match existing {
                    Some(cur) => cur.with_slots(&captured, item_pos),
                    None => {
                        let mut map = BTreeMap::new();
                        for (k, v) in captured {
                            map.insert(k, v);
                        }
                        CoordProfile::new(item_pos.unwrap_or(Point { x: 0, y: 0 }), map)
                    }
                };
                if let Ok(mut st) = state.lock() {
                    match save_profile(&prof, &profile_name, &coords_path) {
                        Ok(()) => {
                            st.coords = Some(prof);
                            st.phase = GuiPhase::Idle;
                            st.status_msg = "Calibration saved!".into();
                            st.status_tone = UiTone::Secondary;
                        }
                        Err(e) => {
                            st.phase = GuiPhase::Error;
                            st.status_msg = format!("Save failed: {e}");
                            st.status_tone = UiTone::Error;
                        }
                    }
                }
            } else if let Ok(mut st) = state.lock() {
                st.phase = GuiPhase::Idle;
                st.status_msg = "Calibration cancelled".into();
                st.status_tone = UiTone::Warning;
            }

            let _ = ev_tx.send(GuiEvent::RestoreIdleHotkeys);
            if let Ok(g) = rctx.lock()
                && let Some(ref c) = *g
            {
                c.request_repaint();
            }
        }));
    }

    pub fn start_test(&mut self) {
        let (Some(platform), Some(clip)) = (self.platform.clone(), self.clip.clone()) else {
            return;
        };
        self.stop_worker();

        let (tab, cfg_snap, rec_opt, rec_target) = {
            let st = self.state.lock().unwrap();
            (
                st.active_tab().to_string(),
                st.cfg.clone(),
                st.active_recipe().cloned(),
                st.active_recipe_target(),
            )
        };
        let rule_opt = if tab != "recipes" {
            match MatchRule::new(
                cfg_snap.active_regex.clone(),
                cfg_snap.mode,
                Vec::new(),
                Vec::new(),
                false,
                cfg_snap.include_fractured,
                false,
                cfg_snap.currency,
            ) {
                Ok(r) => Some(r),
                Err(e) => {
                    let mut st = self.state.lock().unwrap();
                    st.status_msg = format!("Invalid target: {e}");
                    st.status_tone = UiTone::Error;
                    return;
                }
            }
        } else {
            None
        };

        let ck = self.opts.capture_key.to_ascii_uppercase();
        {
            let mut st = self.state.lock().unwrap();
            st.phase = GuiPhase::Test;
            st.status_msg = format!("Hover item in PoE & press {ck} to test (Esc stop)");
            st.status_tone = UiTone::Tertiary;
        }
        self.set_hotkeys("capture");

        let state = Arc::clone(&self.state);
        let cap_trig = Arc::clone(&self.capture_trigger);
        let stop = Arc::clone(&self.worker_stop);
        let ev_tx = self.ev_tx.clone();
        let rctx = Arc::clone(&self.repaint_ctx);
        let win_re = self.opts.window_regex.clone();

        self.worker_handle = Some(thread::spawn(move || {
            let _ = platform.focus_window_matching(&win_re);
            let adv = if tab == "recipes" {
                rec_opt.as_ref().is_some_and(Recipe::needs_advanced_copy)
            } else {
                rule_opt
                    .as_ref()
                    .is_some_and(MatchRule::needs_advanced_copy)
            };

            while !stop.load(Ordering::Relaxed) {
                cap_trig.store(false, Ordering::SeqCst);
                while !cap_trig.load(Ordering::Relaxed) && !stop.load(Ordering::Relaxed) {
                    thread::sleep(Duration::from_millis(25));
                }
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                let raw = clip
                    .copy_with_sentinel(&|| platform.press_ctrl_c(adv), 350, 15, 8)
                    .unwrap_or_default();
                if let Ok(mut st) = state.lock() {
                    if let Some(item) = parse_item(&raw) {
                        if tab == "recipes"
                            && let Some(ref rec) = rec_opt
                        {
                            let dec = decide_next_action(&item, rec, &rec_target);
                            match dec.kind {
                                DecisionKind::Use => {
                                    st.status_msg = format!(
                                        "WOULD DO: use:{} · {}",
                                        dec.orb.as_deref().unwrap_or("?"),
                                        dec.rule_name
                                    );
                                    st.status_tone = UiTone::Tertiary;
                                }
                                DecisionKind::StopHit => {
                                    st.status_msg = format!("WOULD HIT: {}", dec.message);
                                    st.status_tone = UiTone::Secondary;
                                }
                                DecisionKind::StopError => {
                                    st.status_msg = format!("WOULD STOP: {}", dec.message);
                                    st.status_tone = UiTone::Error;
                                }
                            }
                            st.mod_lines = vec![
                                item.affix_summary(),
                                if dec.matched_names.is_empty() {
                                    "(no matcher hit)".into()
                                } else {
                                    dec.matched_names.join(", ")
                                },
                            ];
                        } else if let Some(ref rule) = rule_opt {
                            let res = evaluate(&item, rule);
                            st.mod_lines = if res.target_text.is_empty() {
                                vec!["(no explicit mods)".into()]
                            } else {
                                res.target_text.lines().take(2).map(String::from).collect()
                            };
                            if res.matched {
                                st.status_msg = format!("MATCH · {}", item.name());
                                st.status_tone = UiTone::Secondary;
                            } else {
                                st.status_msg = format!("NO MATCH · {}", item.name());
                                st.status_tone = UiTone::Error;
                            }
                        }
                    } else {
                        st.status_msg = "Not a PoE item — hover item and try again".into();
                        st.status_tone = UiTone::Warning;
                    }
                }
                if let Ok(g) = rctx.lock()
                    && let Some(ref c) = *g
                {
                    c.request_repaint();
                }
            }
            if let Ok(mut st) = state.lock()
                && st.phase == GuiPhase::Test
            {
                st.phase = GuiPhase::Idle;
            }
            let _ = ev_tx.send(GuiEvent::RestoreIdleHotkeys);
            if let Ok(g) = rctx.lock()
                && let Some(ref c) = *g
            {
                c.request_repaint();
            }
        }));
    }

    pub fn start_builder_scan(&mut self) {
        let (Some(platform), Some(clip)) = (self.platform.clone(), self.clip.clone()) else {
            return;
        };
        self.stop_worker();
        let ck = self.opts.capture_key.to_ascii_uppercase();
        if let Ok(mut st) = self.state.lock()
            && let Some(ref mut b) = st.builder
        {
            b.scanning = true;
            b.msg = format!("Hover item in PoE & press {ck} to scan base + mods (Esc cancel)");
            b.is_error = false;
        }
        self.set_hotkeys("capture");

        let state = Arc::clone(&self.state);
        let cap_trig = Arc::clone(&self.capture_trigger);
        let stop = Arc::clone(&self.worker_stop);
        let ev_tx = self.ev_tx.clone();
        let rctx = Arc::clone(&self.repaint_ctx);
        let win_re = self.opts.window_regex.clone();

        self.worker_handle = Some(thread::spawn(move || {
            let _ = platform.focus_window_matching(&win_re);
            cap_trig.store(false, Ordering::SeqCst);
            while !cap_trig.load(Ordering::Relaxed) && !stop.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_millis(25));
            }
            if !stop.load(Ordering::Relaxed) {
                let raw = clip
                    .copy_with_sentinel(&|| platform.press_ctrl_c(true), 400, 15, 8)
                    .unwrap_or_default();
                if let Ok(mut st) = state.lock() {
                    let db = st.ensure_mod_db();
                    if let Some(item) = parse_item(&raw) {
                        if let Some(ref mut b) = st.builder {
                            b.apply_scanned_item(&db, &item);
                            b.ensure_search(&db);
                        }
                    } else if let Some(ref mut b) = st.builder {
                        b.msg = format!("Not a PoE item — hover item & press {ck}");
                        b.is_error = true;
                    }
                }
            }
            if let Ok(mut st) = state.lock()
                && let Some(ref mut b) = st.builder
            {
                b.scanning = false;
            }
            let _ = ev_tx.send(GuiEvent::ShowWindow);
            let _ = ev_tx.send(GuiEvent::RestoreIdleHotkeys);
            if let Ok(g) = rctx.lock()
                && let Some(ref c) = *g
            {
                c.request_repaint();
            }
        }));
    }

    pub fn start_sync_db(&mut self) {
        if let Ok(mut st) = self.state.lock()
            && let Some(ref mut b) = st.builder
        {
            if b.syncing_db {
                return;
            }
            b.syncing_db = true;
            b.msg = "Downloading RePoE GGPK mod database (native TLS)…".into();
            b.is_error = false;
        }
        let state = Arc::clone(&self.state);
        let rctx = Arc::clone(&self.repaint_ctx);
        thread::spawn(move || {
            let dest = default_mod_db_file();
            let res = sync_mod_db_from_repoe(&dest);
            if let Ok(mut st) = state.lock() {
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
            }
            if let Ok(g) = rctx.lock()
                && let Some(ref c) = *g
            {
                c.request_repaint();
            }
        });
    }

    pub fn open_new_builder(&mut self) {
        let mut st = self.state.lock().unwrap();
        let db = st.ensure_mod_db();
        let mut ui = BuilderUi::new(BuilderSpec::default());
        ui.ensure_search(&db);
        st.builder = Some(ui);
        st.show_calibrate = false;
    }

    pub fn open_edit_builder(&mut self, idx: usize) {
        let mut st = self.state.lock().unwrap();
        let Some(rec) = st.recipes.get(idx).cloned() else {
            return;
        };
        let spec = infer_builder_spec_from_recipe(&rec);
        let db = st.ensure_mod_db();
        let mut ui = BuilderUi::new(spec);
        ui.ensure_search(&db);
        st.builder = Some(ui);
        st.show_calibrate = false;
    }

    pub fn save_builder(&mut self) {
        let mut st = self.state.lock().unwrap();
        let Some(spec) = st.builder.as_ref().map(|b| b.spec.clone()) else {
            return;
        };
        match compile_builder_recipe(&spec)
            .and_then(|val| upsert_recipe_json(&st.recipes_path, val))
        {
            Ok(saved_id) => {
                let (recs, _) = load_recipes(&st.recipes_path, true, true);
                st.recipes = recs;
                st.cfg.active_recipe_id = saved_id.clone();
                let _ = save_presets_config(&st.cfg, &st.presets_path);
                let name = st
                    .active_recipe()
                    .map(|r| r.name.clone())
                    .unwrap_or(saved_id);
                st.builder = None;
                st.status_msg = format!("Saved recipe '{name}' — ready for Test/F7");
                st.status_tone = UiTone::Secondary;
            }
            Err(e) => {
                if let Some(ref mut b) = st.builder {
                    b.msg = e;
                    b.is_error = true;
                }
            }
        }
    }

    pub fn delete_recipe(&mut self, idx: usize) {
        let mut st = self.state.lock().unwrap();
        let Some(rec) = st.recipes.get(idx).cloned() else {
            return;
        };
        if let Ok(true) = delete_recipe_json(&st.recipes_path, &rec.id) {
            let (recs, _) = load_recipes(&st.recipes_path, true, false);
            st.recipes = recs;
            if st.cfg.active_recipe_id == rec.id {
                st.cfg.active_recipe_id =
                    st.recipes.first().map(|r| r.id.clone()).unwrap_or_default();
                let _ = save_presets_config(&st.cfg, &st.presets_path);
            }
            st.status_msg = format!("Deleted recipe '{}'", rec.name);
            st.status_tone = UiTone::Muted;
        }
    }
}

impl eframe::App for PoeCraftApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.repaint_ctx.lock().unwrap().is_none() {
            *self.repaint_ctx.lock().unwrap() = Some(ctx.clone());
        }
        self.apply_theme(ctx);

        // Drain async events from tray, IPC, and hotkeys
        while let Ok(ev) = self.ev_rx.try_recv() {
            match ev {
                GuiEvent::ToggleVisible => {
                    let cur = self.state.lock().unwrap().visible;
                    self.sync_window_visibility(ctx, !cur);
                }
                GuiEvent::ShowWindow => self.sync_window_visibility(ctx, true),
                GuiEvent::HideWindow => self.sync_window_visibility(ctx, false),
                GuiEvent::GlobalToggleF7 => {
                    let (in_builder, running) = {
                        let st = self.state.lock().unwrap();
                        (st.builder.is_some(), st.phase == GuiPhase::Running)
                    };
                    if in_builder {
                        if let Ok(mut st) = self.state.lock()
                            && let Some(ref mut b) = st.builder
                        {
                            b.msg = "Save or Cancel recipe builder before pressing F7".into();
                            b.is_error = false;
                        }
                    } else if running {
                        self.worker_stop.store(true, Ordering::SeqCst);
                    } else {
                        self.start_rolling();
                    }
                }
                GuiEvent::StopActive => {
                    self.stop_worker();
                    if let Ok(mut st) = self.state.lock()
                        && st.phase.is_active()
                    {
                        st.phase = if st.phase == GuiPhase::Running {
                            GuiPhase::Paused
                        } else {
                            GuiPhase::Idle
                        };
                        st.status_msg = "Stopped".into();
                        st.status_tone = UiTone::Warning;
                    }
                    self.set_hotkeys("idle");
                }
                GuiEvent::RestoreIdleHotkeys => {
                    if self.worker_handle.as_ref().is_none_or(|h| h.is_finished()) {
                        if let Some(h) = self.worker_handle.take() {
                            let _ = h.join();
                        }
                        self.set_hotkeys("idle");
                    }
                }
                GuiEvent::Quit => {
                    self.stop_worker();
                    self.hotkey_guard = None;
                    self.ipc_stop.store(true, Ordering::SeqCst);
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                    return;
                }
            }
        }

        // Handle OS window close button -> minimize to tray instead of quitting unless Quit was requested
        if ctx.input(|i| i.viewport().close_requested()) && !self.ipc_stop.load(Ordering::Relaxed) {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            self.sync_window_visibility(ctx, false);
        }

        self.sync_window_size(ctx);
        self.sync_tray();

        let (has_builder, craft_session, show_cal) = {
            let st = self.state.lock().unwrap();
            (
                st.builder.is_some(),
                st.craft_session_open || st.phase == GuiPhase::Running,
                st.show_calibrate || st.phase == GuiPhase::Cal,
            )
        };

        if has_builder {
            builder_view::draw_builder_view(self, ctx);
        } else if craft_session {
            craft_view::draw_active_craft_view(self, ctx);
        } else if show_cal {
            craft_view::draw_calibrate_view(self, ctx);
        } else {
            craft_view::draw_main_view(self, ctx);
        }

        draw_window_border(ctx, rgb_to_c32(self.theme.border_hi));
        draw_resize_handles(ctx, rgb_to_c32(self.theme.border_hi));

        // Light periodic wake only while actively rolling/calibrating
        if self.state.lock().unwrap().phase.is_active() {
            ctx.request_repaint_after(Duration::from_millis(80));
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.stop_worker();
        self.hotkey_guard = None;
        self.ipc_stop.store(true, Ordering::SeqCst);
        crate::app::cleanup_ipc_endpoint();
    }
}

#[cfg(target_os = "linux")]
fn start_hypr_hover_focus_watcher(
    state: Arc<Mutex<SharedUiState>>,
    repaint_ctx: Arc<Mutex<Option<egui::Context>>>,
    stop: Arc<AtomicBool>,
    focus_on_open: bool,
) {
    if std::env::var("HYPRLAND_INSTANCE_SIGNATURE")
        .ok()
        .is_none_or(|s| s.trim().is_empty())
    {
        return;
    }
    let _ = thread::Builder::new()
        .name("poe-craft-hover-focus".into())
        .spawn(move || {
            use std::time::Instant;

            let hypr = crate::hypr::HyprlandClient::new();
            let mut did_initial_focus = !focus_on_open;
            let mut cached_win: Option<crate::hypr::WindowInfo> = None;
            let mut last_win_refresh = Instant::now() - Duration::from_secs(10);
            let mut last_focus_at = Instant::now() - Duration::from_secs(10);
            let mut last_cursor: Option<Point> = None;
            let mut was_inside = false;

            while !stop.load(Ordering::Relaxed) {
                let (visible, paused) = state
                    .lock()
                    .map(|st| {
                        let scanning = st.builder.as_ref().is_some_and(|b| b.scanning);
                        (st.visible, st.phase.is_active() || scanning)
                    })
                    .unwrap_or((false, true));

                if !visible {
                    was_inside = false;
                    last_cursor = None;
                    thread::sleep(Duration::from_millis(180));
                    continue;
                }

                // Focus once right after initial mapping (bypasses fullscreen game pointer constraint).
                if !did_initial_focus {
                    if let Ok(Some(w)) = hypr.find_window_by_class(GUI_APP_ID)
                        && w.size.0 > 0
                        && !w.is_in_tray()
                    {
                        thread::sleep(Duration::from_millis(120));
                        let _ = hypr.focus_window_by_address(&w.address);
                        cached_win = Some(w);
                        last_win_refresh = Instant::now();
                        last_focus_at = Instant::now();
                        did_initial_focus = true;
                    } else {
                        thread::sleep(Duration::from_millis(50));
                        continue;
                    }
                }

                if paused {
                    was_inside = false;
                    thread::sleep(Duration::from_millis(100));
                    continue;
                }

                let Ok(cursor) = hypr.get_cursor_pos() else {
                    thread::sleep(Duration::from_millis(120));
                    continue;
                };

                // Only act when the mouse actually moves (never overrides keyboard window switching).
                let moved_dist = match last_cursor {
                    Some(prev) => (cursor.x - prev.x).abs() + (cursor.y - prev.y).abs(),
                    None => 0,
                };
                if last_cursor == Some(cursor) {
                    thread::sleep(Duration::from_millis(50));
                    continue;
                }
                last_cursor = Some(cursor);

                // Refresh HUD window geometry periodically (in case user dragged/resized it).
                if cached_win.is_none() || last_win_refresh.elapsed() >= Duration::from_millis(250)
                {
                    cached_win = hypr.find_window_by_class(GUI_APP_ID).ok().flatten();
                    last_win_refresh = Instant::now();
                }

                let Some(ref w) = cached_win else {
                    was_inside = false;
                    thread::sleep(Duration::from_millis(80));
                    continue;
                };
                if w.is_in_tray() {
                    was_inside = false;
                    thread::sleep(Duration::from_millis(120));
                    continue;
                }

                let inside = w.contains_point(cursor);
                let entered = inside && !was_inside;
                let wiggled_inside = inside
                    && was_inside
                    && moved_dist >= 6
                    && last_focus_at.elapsed() >= Duration::from_millis(350);

                if entered || wiggled_inside {
                    // Re-verify fresh window rect + active window before dispatching focus.
                    if let Ok(Some(fresh)) = hypr.find_window_by_class(GUI_APP_ID) {
                        let still_inside = !fresh.is_in_tray() && fresh.contains_point(cursor);
                        cached_win = Some(fresh.clone());
                        last_win_refresh = Instant::now();
                        if still_inside {
                            let active_cls = hypr
                                .get_active_window()
                                .ok()
                                .and_then(|v| {
                                    v.get("class")
                                        .and_then(serde_json::Value::as_str)
                                        .map(String::from)
                                })
                                .unwrap_or_default();
                            if active_cls != GUI_APP_ID {
                                let _ = hypr.focus_window_by_address(&fresh.address);
                                last_focus_at = Instant::now();
                                if let Ok(g) = repaint_ctx.lock()
                                    && let Some(ref ctx) = *g
                                {
                                    ctx.request_repaint();
                                }
                            }
                        }
                    }
                }

                was_inside = inside;
                thread::sleep(Duration::from_millis(50));
            }
        });
}

#[cfg(target_os = "linux")]
fn hypr_apply_visibility_now(visible: bool) -> bool {
    if std::env::var("HYPRLAND_INSTANCE_SIGNATURE")
        .ok()
        .is_none_or(|s| s.trim().is_empty())
    {
        return false;
    }
    let hypr = crate::hypr::HyprlandClient::new();
    let Ok(Some(win)) = hypr.find_window_by_class(GUI_APP_ID) else {
        return false;
    };
    if visible {
        if win.is_in_tray() {
            let _ = hypr.show_window_from_tray(&win);
        }
    } else if !win.is_in_tray() {
        let _ = hypr.hide_window_to_tray(&win);
    }
    true
}

#[cfg(target_os = "linux")]
fn hypr_query_visible_now() -> Option<bool> {
    if std::env::var("HYPRLAND_INSTANCE_SIGNATURE")
        .ok()
        .is_none_or(|s| s.trim().is_empty())
    {
        return None;
    }
    let hypr = crate::hypr::HyprlandClient::new();
    hypr.find_window_by_class(GUI_APP_ID)
        .ok()
        .flatten()
        .map(|w| !w.is_in_tray())
}

/// Dispatch an external event arriving from the IPC socket, tray icon, or global hotkey.
///
/// On Wayland/Hyprland, moving a window to a hidden special workspace pauses `wl_surface::frame`
/// callbacks so `eframe::App::update()` will not run until the window is unparked. Applying
/// Hyprland visibility and `ViewportCommand::Close` immediately from the caller thread guarantees
/// instant `show`, `hide`, `toggle`, `F7`, and `quit` even while minimized to tray.
fn dispatch_external_event(
    ev: GuiEvent,
    state: &Arc<Mutex<SharedUiState>>,
    ev_tx: &Sender<GuiEvent>,
    repaint_ctx: &Arc<Mutex<Option<egui::Context>>>,
    ipc_stop: &Arc<AtomicBool>,
) {
    let forwarded = match ev {
        GuiEvent::ToggleVisible => {
            #[cfg(target_os = "linux")]
            let cur_visible = hypr_query_visible_now()
                .unwrap_or_else(|| state.lock().map(|s| s.visible).unwrap_or(true));
            #[cfg(not(target_os = "linux"))]
            let cur_visible = state.lock().map(|s| s.visible).unwrap_or(true);

            let target = !cur_visible;
            if let Ok(mut st) = state.lock() {
                st.visible = target;
            }
            #[cfg(target_os = "linux")]
            let _ = hypr_apply_visibility_now(target);
            if target {
                GuiEvent::ShowWindow
            } else {
                GuiEvent::HideWindow
            }
        }
        GuiEvent::ShowWindow => {
            if let Ok(mut st) = state.lock() {
                st.visible = true;
            }
            #[cfg(target_os = "linux")]
            let _ = hypr_apply_visibility_now(true);
            GuiEvent::ShowWindow
        }
        GuiEvent::HideWindow => {
            if let Ok(mut st) = state.lock() {
                st.visible = false;
            }
            #[cfg(target_os = "linux")]
            let _ = hypr_apply_visibility_now(false);
            GuiEvent::HideWindow
        }
        GuiEvent::GlobalToggleF7 => {
            #[cfg(target_os = "linux")]
            if hypr_query_visible_now() == Some(false) {
                if let Ok(mut st) = state.lock() {
                    st.visible = true;
                }
                let _ = hypr_apply_visibility_now(true);
            }
            GuiEvent::GlobalToggleF7
        }
        GuiEvent::Quit => {
            ipc_stop.store(true, Ordering::SeqCst);
            let _ = ev_tx.send(GuiEvent::Quit);
            if let Ok(g) = repaint_ctx.lock()
                && let Some(ref ctx) = *g
            {
                ctx.send_viewport_cmd(ViewportCommand::Close);
                ctx.request_repaint();
            }
            // If the Wayland surface is parked on a hidden special workspace, winit may never
            // wake up to run `on_exit`; clean up and exit cleanly after a short grace period.
            #[cfg(target_os = "linux")]
            if hypr_query_visible_now() == Some(false) {
                let _ = thread::Builder::new()
                    .name("poe-craft-quit-failsafe".into())
                    .spawn(|| {
                        thread::sleep(Duration::from_millis(160));
                        let _ = crate::hypr::HyprlandClient::new().eval_lua(
                            "hl.unbind(\"F7\"); hl.unbind(\"F9\"); hl.unbind(\"Escape\")",
                        );
                        crate::app::cleanup_ipc_endpoint();
                        std::process::exit(0);
                    });
            }
            return;
        }
        other => other,
    };

    let _ = ev_tx.send(forwarded);
    if let Ok(g) = repaint_ctx.lock()
        && let Some(ref ctx) = *g
    {
        ctx.request_repaint();
    }
}

/// Launch the native cross-platform `egui` GUI application (with integrated system tray).
pub fn run_native_gui(opts: GuiOptions) -> i32 {
    // On Hyprland, register a dynamic floating/pinned rule for `poe-craft` so zero lines in hyprland.lua are required!
    #[cfg(target_os = "linux")]
    if std::env::var("HYPRLAND_INSTANCE_SIGNATURE").is_ok_and(|s| !s.trim().is_empty()) {
        let hypr = crate::hypr::HyprlandClient::new();
        let lua = format!(
            "if not _G._poe_craft_gui_rule then \
             _G._poe_craft_gui_rule = hl.window_rule({{ \
               name = \"{GUI_APP_ID}\", \
               match = {{ class = \"^{GUI_APP_ID}$\" }}, \
               float = true, \
               size = {{ {}, {} }}, \
               move = {{ {}, {} }}, \
               pin = true \
             }}) \
             end",
            GUI_NORMAL_SIZE[0] as i32,
            GUI_NORMAL_SIZE[1] as i32,
            GUI_DEFAULT_POS[0] as i32,
            GUI_DEFAULT_POS[1] as i32,
        );
        let _ = hypr.eval_lua(&lua);
    }

    let (iw, ih, rgba) = render_orb_rgba(CraftTrayStatus::Idle, true);
    let icon = egui::IconData {
        rgba,
        width: iw,
        height: ih,
    };

    let viewport = egui::ViewportBuilder::default()
        .with_title("PoE Craft")
        .with_app_id(GUI_APP_ID)
        .with_inner_size(GUI_NORMAL_SIZE)
        .with_min_inner_size([480.0, 280.0])
        .with_resizable(true)
        .with_decorations(false)
        .with_always_on_top()
        .with_visible(!opts.start_hidden)
        .with_icon(Arc::new(icon));

    let native_options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    match eframe::run_native(
        "PoE Craft",
        native_options,
        Box::new(move |_cc| Ok(Box::new(PoeCraftApp::new(opts)))),
    ) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("poe-craft GUI error: {e}");
            1
        }
    }
}

/// Solid primary CTA button (used sparingly for the single top action per view).
pub fn primary_button(ui: &mut egui::Ui, label: &str, accent: Color32) -> egui::Response {
    let fill = Color32::from_rgb(
        (f32::from(accent.r()) * 0.84) as u8,
        (f32::from(accent.g()) * 0.84) as u8,
        (f32::from(accent.b()) * 0.84) as u8,
    );
    let is_red = accent.r() > 180 && accent.g() < 130;
    let ink = if is_red {
        Color32::from_rgb(250, 251, 252)
    } else {
        Color32::from_rgb(8, 15, 12)
    };
    ui.add(
        egui::Button::new(RichText::new(label).color(ink).size(12.0).strong())
            .fill(fill)
            .stroke(Stroke::new(1.0, accent))
            .min_size(egui::vec2(0.0, 22.0))
            .corner_radius(CornerRadius::same(5)),
    )
}

/// Restrained toggle/pill button: neutral surface with crisp hover feedback when inactive,
/// subtle translucent accent fill + border when active.
pub fn badge_button(
    ui: &mut egui::Ui,
    label: &str,
    color: Color32,
    active: bool,
) -> egui::Response {
    let mut btn = egui::Button::new(RichText::new(label).color(color).size(12.0))
        .min_size(egui::vec2(0.0, 22.0))
        .corner_radius(CornerRadius::same(5));
    if active {
        let bg = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 26);
        let stroke = Stroke::new(
            1.0,
            Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 160),
        );
        btn = btn.fill(bg).stroke(stroke);
    }
    ui.add(btn)
}

/// Calm neutral button that inherits hover/active elevation from global visuals.
pub fn neutral_button(ui: &mut egui::Ui, label: &str, color: Color32) -> egui::Response {
    badge_button(ui, label, color, false)
}

/// Quiet destructive/close action button (neutral surface, softened crimson text).
pub fn danger_button(ui: &mut egui::Ui, label: &str, err: Color32) -> egui::Response {
    let soft_err = Color32::from_rgba_unmultiplied(err.r(), err.g(), err.b(), 210);
    badge_button(ui, label, soft_err, false)
}

/// Borderless quiet icon/utility button (transparent at rest, crisp pill on hover).
pub fn ghost_button(
    ui: &mut egui::Ui,
    label: &str,
    idle_col: Color32,
    hover_col: Color32,
    hover_bg: Color32,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(22.0, 22.0), egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let hovered = resp.hovered();
        if hovered {
            ui.painter()
                .rect_filled(rect, CornerRadius::same(5), hover_bg);
        }
        let col = if hovered { hover_col } else { idle_col };
        let galley =
            ui.painter()
                .layout_no_wrap(label.to_string(), egui::FontId::proportional(12.5), col);
        let pos = rect.center() - galley.size() * 0.5;
        ui.painter().galley(pos, galley, col);
    }
    resp
}

/// Crisp painted circular status indicator dot with optional soft outer glow.
pub fn status_dot(ui: &mut egui::Ui, color: Color32, glow: bool) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(10.0, 14.0), egui::Sense::hover());
    if ui.is_rect_visible(rect) {
        let c = rect.center();
        if glow {
            ui.painter().circle_filled(
                c,
                5.2,
                Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 44),
            );
        }
        ui.painter().circle_filled(c, 3.0, color);
    }
}

/// Compact inline tag pill (`P`, `S`, `ELEV`, `T1-T8`, `RE`, etc.).
pub fn micro_pill(ui: &mut egui::Ui, text: &str, color: Color32, strong: bool) {
    let fill = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 24);
    let stroke = Stroke::new(
        1.0,
        Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 88),
    );
    egui::Frame::NONE
        .fill(fill)
        .stroke(stroke)
        .corner_radius(CornerRadius::same(3))
        .inner_margin(egui::Margin::symmetric(4, 1))
        .show(ui, |ui| {
            let mut rt = RichText::new(text).color(color).size(10.0);
            if strong {
                rt = rt.strong();
            }
            ui.label(rt);
        });
}

/// Live status pill with glowing status dot (`● rolling`, `● hit!`, `● paused`).
/// Painted directly to an exact 20px height so it centers crisply inside 24-26px titlebars
/// without ever clipping its bottom border.
pub fn status_pill(ui: &mut egui::Ui, label: &str, color: Color32, glow: bool) {
    let galley =
        ui.painter()
            .layout_no_wrap(label.to_string(), egui::FontId::proportional(11.0), color);
    let pad_x = 8.0;
    let dot_space = 11.0;
    let w = (pad_x * 2.0 + dot_space + galley.size().x).ceil();
    let h = 20.0;
    let (rect, _) = ui.allocate_exact_size(egui::vec2(w, h), egui::Sense::hover());
    if ui.is_rect_visible(rect) {
        let fill = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 24);
        let stroke = Stroke::new(
            1.0,
            Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 125),
        );
        ui.painter().rect(
            rect.shrink(0.5),
            CornerRadius::same(10),
            fill,
            stroke,
            egui::StrokeKind::Inside,
        );
        let dot_c = egui::pos2(rect.min.x + pad_x + 3.0, rect.center().y);
        if glow {
            ui.painter().circle_filled(
                dot_c,
                4.8,
                Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 44),
            );
        }
        ui.painter().circle_filled(dot_c, 2.8, color);
        let text_pos = egui::pos2(
            rect.min.x + pad_x + dot_space,
            rect.center().y - galley.size().y * 0.5,
        );
        ui.painter().galley(text_pos, galley, color);
    }
}

/// Paints a crisp 2.5px rounded left accent stripe inside a card or active row rect.
pub fn paint_left_accent(ui: &egui::Ui, rect: egui::Rect, color: Color32) {
    let bar = egui::Rect::from_min_max(
        egui::pos2(rect.min.x + 1.0, rect.min.y + 3.0),
        egui::pos2(rect.min.x + 3.5, rect.max.y - 3.0),
    );
    ui.painter().rect_filled(bar, CornerRadius::same(2), color);
}

/// Paints a crisp 1px outer frame + subtle top specular hairline around the borderless window.
fn draw_window_border(ctx: &egui::Context, border_col: Color32) {
    let rect = ctx.screen_rect().shrink(0.5);
    let painter = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Foreground,
        egui::Id::new("poe_craft_win_border"),
    ));
    painter.rect_stroke(
        rect,
        CornerRadius::ZERO,
        Stroke::new(1.0, border_col),
        egui::StrokeKind::Inside,
    );
    painter.line_segment(
        [
            egui::pos2(rect.min.x + 1.0, rect.min.y + 1.0),
            egui::pos2(rect.max.x - 1.0, rect.min.y + 1.0),
        ],
        Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 16)),
    );
}

/// Deterministic fixed-split horizontal row: right side reserves `right_w` pixels and left side
/// gets the exact remaining width with hard clip rects — zero overlap, zero horizontal reflow.
pub fn split_row(
    ui: &mut egui::Ui,
    height: f32,
    right_w: f32,
    add_left: impl FnOnce(&mut egui::Ui),
    add_right: impl FnOnce(&mut egui::Ui),
) {
    let avail_w = ui.available_width().max(1.0);
    let (row_rect, _) = ui.allocate_exact_size(egui::vec2(avail_w, height), egui::Sense::hover());
    let gap = 6.0;
    let rw = right_w.min((row_rect.width() - gap).max(0.0));
    let lw = (row_rect.width() - rw - gap).max(0.0);

    let left_rect = egui::Rect::from_min_size(row_rect.min, egui::vec2(lw, height));
    let mut left_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(left_rect)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    left_ui.set_clip_rect(left_rect.intersect(ui.clip_rect()));
    add_left(&mut left_ui);

    let right_rect = egui::Rect::from_min_size(
        egui::pos2(row_rect.max.x - rw, row_rect.min.y),
        egui::vec2(rw, height),
    );
    let mut right_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(right_rect)
            .layout(egui::Layout::right_to_left(egui::Align::Center)),
    );
    right_ui.set_clip_rect(right_rect.intersect(ui.clip_rect()));
    add_right(&mut right_ui);
}

/// Borderless window edge & corner resize handles (works on Wayland, X11, and Windows).
fn draw_resize_handles(ctx: &egui::Context, grip_col: Color32) {
    use egui::ResizeDirection as Dir;

    let screen = ctx.screen_rect();
    let edge = 5.0;
    let bot_corner = 14.0;
    let top_corner = 6.0;

    let zones: [(&str, egui::Rect, Dir, egui::CursorIcon); 8] = [
        (
            "rsz_se",
            egui::Rect::from_min_max(
                egui::pos2(screen.max.x - bot_corner, screen.max.y - bot_corner),
                screen.max,
            ),
            Dir::SouthEast,
            egui::CursorIcon::ResizeNwSe,
        ),
        (
            "rsz_sw",
            egui::Rect::from_min_max(
                egui::pos2(screen.min.x, screen.max.y - bot_corner),
                egui::pos2(screen.min.x + bot_corner, screen.max.y),
            ),
            Dir::SouthWest,
            egui::CursorIcon::ResizeNeSw,
        ),
        (
            "rsz_ne",
            egui::Rect::from_min_max(
                egui::pos2(screen.max.x - top_corner, screen.min.y),
                egui::pos2(screen.max.x, screen.min.y + top_corner),
            ),
            Dir::NorthEast,
            egui::CursorIcon::ResizeNeSw,
        ),
        (
            "rsz_nw",
            egui::Rect::from_min_max(
                screen.min,
                egui::pos2(screen.min.x + top_corner, screen.min.y + top_corner),
            ),
            Dir::NorthWest,
            egui::CursorIcon::ResizeNwSe,
        ),
        (
            "rsz_e",
            egui::Rect::from_min_max(
                egui::pos2(screen.max.x - edge, screen.min.y + top_corner),
                egui::pos2(screen.max.x, screen.max.y - bot_corner),
            ),
            Dir::East,
            egui::CursorIcon::ResizeHorizontal,
        ),
        (
            "rsz_w",
            egui::Rect::from_min_max(
                egui::pos2(screen.min.x, screen.min.y + top_corner),
                egui::pos2(screen.min.x + edge, screen.max.y - bot_corner),
            ),
            Dir::West,
            egui::CursorIcon::ResizeHorizontal,
        ),
        (
            "rsz_s",
            egui::Rect::from_min_max(
                egui::pos2(screen.min.x + bot_corner, screen.max.y - edge),
                egui::pos2(screen.max.x - bot_corner, screen.max.y),
            ),
            Dir::South,
            egui::CursorIcon::ResizeVertical,
        ),
        (
            "rsz_n",
            egui::Rect::from_min_max(
                egui::pos2(screen.min.x + top_corner, screen.min.y),
                egui::pos2(screen.max.x - top_corner, screen.min.y + edge),
            ),
            Dir::North,
            egui::CursorIcon::ResizeVertical,
        ),
    ];

    for (id_s, rect, dir, cursor) in zones {
        egui::Area::new(egui::Id::new(id_s))
            .order(egui::Order::Foreground)
            .fixed_pos(rect.min)
            .interactable(true)
            .show(ctx, |ui| {
                let (r, resp) = ui.allocate_exact_size(rect.size(), egui::Sense::drag());
                if resp.hovered() || resp.dragged() {
                    ctx.set_cursor_icon(cursor);
                }
                if resp.drag_started() {
                    ctx.send_viewport_cmd(ViewportCommand::BeginResize(dir));
                }
                if id_s == "rsz_se" {
                    let p = ui.painter();
                    let br = r.max;
                    let stroke = Stroke::new(
                        1.0,
                        Color32::from_rgba_unmultiplied(
                            grip_col.r(),
                            grip_col.g(),
                            grip_col.b(),
                            160,
                        ),
                    );
                    for offset in [4.0, 8.0, 12.0] {
                        p.line_segment(
                            [
                                egui::pos2(br.x - offset, br.y - 2.0),
                                egui::pos2(br.x - 2.0, br.y - offset),
                            ],
                            stroke,
                        );
                    }
                }
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recipe::parse_recipe_value;
    use crate::recipe_builder::{BuilderModChoice, CraftOrb, MatchLogic, ModRole};

    fn dummy_app() -> PoeCraftApp {
        let spec = BuilderSpec {
            name: "Test Redeemer Boots".into(),
            orbs: vec![
                CraftOrb::Transmute,
                CraftOrb::Alt,
                CraftOrb::Aug,
                CraftOrb::Scour,
            ],
            match_logic: MatchLogic::Any1,
            mods: vec![
                BuilderModChoice {
                    id: "m1".into(),
                    label: "#% chance to gain Onslaught for # seconds on Kill".into(),
                    regex: r"chance to gain Onslaught".into(),
                    kind: "suffix".into(),
                    role: ModRole::Want,
                    max_tier: Some(1),
                    group: 'A',
                },
                BuilderModChoice {
                    id: "m2".into(),
                    label: "#% increased Movement Speed".into(),
                    regex: r"increased Movement Speed".into(),
                    kind: "prefix".into(),
                    role: ModRole::Want,
                    max_tier: Some(2),
                    group: 'B',
                },
            ],
            ..Default::default()
        };
        let rec = parse_recipe_value(&compile_builder_recipe(&spec).unwrap()).unwrap();
        let cfg = PoePresetsConfig {
            active_tab: "recipes".into(),
            active_recipe_id: rec.id.clone(),
            ..Default::default()
        };

        let state = Arc::new(Mutex::new(SharedUiState {
            cfg,
            coords: None,
            profile_name: "default".into(),
            presets_path: PathBuf::from("/tmp/poe-craft-test-presets.json"),
            coords_path: PathBuf::from("/tmp/poe-craft-test-coords.json"),
            recipes_path: PathBuf::from("/tmp/poe-craft-test-recipes.json"),
            recipes: vec![rec],
            mod_db: None,
            builder: None,
            phase: GuiPhase::Idle,
            cal_step: 1,
            cal_total: 2,
            rolls: 0,
            rate: 0.0,
            elapsed_s: 0.0,
            spent_summary: String::new(),
            status_msg: "Ready".into(),
            status_tone: UiTone::Muted,
            mod_lines: Vec::new(),
            naming_preset: false,
            preset_name_buf: String::new(),
            custom_mod_buf: String::new(),
            craft_session_open: false,
            active_craft_title: String::new(),
            active_craft_goal: String::new(),
            active_craft_item_name: String::new(),
            show_calibrate: false,
            visible: true,
        }));
        let (ev_tx, ev_rx) = mpsc::channel();
        PoeCraftApp {
            state,
            theme: HudTheme::default(),
            opts: GuiOptions::default(),
            platform: None,
            platform_err: None,
            clip: None,
            notifier: Notifier::new(false, false),
            ev_tx,
            ev_rx,
            repaint_ctx: Arc::new(Mutex::new(None)),
            worker_stop: Arc::new(AtomicBool::new(false)),
            capture_trigger: Arc::new(AtomicBool::new(false)),
            worker_handle: None,
            hotkey_guard: None,
            hotkey_mode: "idle".into(),
            tray: None,
            last_tray_sig: None,
            last_window_mode: 0,
            saved_normal_size: GUI_NORMAL_SIZE,
            style_applied: false,
            ipc_stop: Arc::new(AtomicBool::new(false)),
        }
    }

    #[test]
    fn headless_render_edit_builder_and_all_views() {
        let mut app = dummy_app();
        let ctx = egui::Context::default();
        app.apply_theme(&ctx);

        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::pos2(0.0, 0.0),
                egui::vec2(880.0, 560.0),
            )),
            ..Default::default()
        };

        // 1. Main view
        let _ = ctx.run(input.clone(), |ctx| {
            craft_view::draw_main_view(&mut app, ctx);
        });

        // 2. Click Edit -> open_edit_builder -> render builder view for 3 frames
        app.open_edit_builder(0);
        for _ in 0..3 {
            let t0 = std::time::Instant::now();
            let _ = ctx.run(input.clone(), |ctx| {
                builder_view::draw_builder_view(&mut app, ctx);
                draw_window_border(ctx, rgb_to_c32(app.theme.border_hi));
                draw_resize_handles(ctx, rgb_to_c32(app.theme.border_hi));
            });
            let ms = t0.elapsed().as_millis();
            assert!(ms < 2000, "builder frame took too long: {ms}ms");
        }

        // 3. Active craft & Calibrate views
        {
            let mut st = app.state.lock().unwrap();
            st.spent_summary = "alt:142 aug:38 regal:12 scour:11 transmute:11".into();
            st.mod_lines = vec!["10% chance to gain Onslaught for 4 seconds on Kill".into()];
        }
        let _ = ctx.run(input.clone(), |ctx| {
            craft_view::draw_active_craft_view(&mut app, ctx);
        });
        let _ = ctx.run(input, |ctx| {
            craft_view::draw_calibrate_view(&mut app, ctx);
        });
    }
}
