//! Cross-platform native `egui` / `eframe` GUI for `poe-craft` with integrated
//! single-process system tray, dynamic Material 3 theming, slim mini-bar mode,
//! and PoEDB Visual Recipe Builder.

mod builder_view;
mod craft_view;
mod guides_view;
mod workflow_view;

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, CornerRadius, RichText, Stroke, Vec2, ViewportCommand};

use crate::app::{IpcRequest, start_single_instance_listener};
use crate::clipboard::{Clipboard, ClipboardLike};
use crate::config::{
    CoordProfile, PoePresetsConfig, default_config_dir, default_coords_file,
    default_presets_file, default_recipes_file, load_presets_config, load_profile,
    orb_display_name, required_orb_slots, save_presets_config, save_profile,
};
use crate::engine::{AltSpamEngine, EngineConfig, RunStatus};
use crate::guides::{
    GuideCategory, GuideStepAction, GuidesStore, default_guides_file, load_guides_store,
    save_guides_store,
};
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
use crate::workflow::{
    ItemSlot, WorkflowCommand, WorkflowConfig, WorkflowEngine, WorkflowLiveState,
    wait_for_trigger_or_stop,
};

pub const GUI_APP_ID: &str = "poe-craft";
pub const GUI_NORMAL_SIZE: [f32; 2] = [980.0, 620.0];
pub const GUI_BUILDER_SIZE: [f32; 2] = [880.0, 560.0];
pub const GUI_COMPACT_SIZE: [f32; 2] = [430.0, 165.0];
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
    pub auto_updates: bool,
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
            auto_updates: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuiPhase {
    Idle,
    Running,
    WaitingUser,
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
            Self::WaitingUser => "waiting",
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

#[derive(Debug, PartialEq, Eq)]
pub enum GuiEvent {
    ToggleVisible,
    ShowWindow,
    HideWindow,
    GlobalToggleF7,
    PauseActive,
    StopActive,
    RestoreIdleHotkeys,
    CheckForUpdates,
    InstallUpdate,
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
    pub guides_path: PathBuf,
    pub guides_store: GuidesStore,
    pub guide_search: String,
    pub guide_category: Option<GuideCategory>,
    pub active_guide_id: Option<String>,
    pub guide_editor: Option<guides_view::GuideEditorState>,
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
    pub map_mod_search: String,
    pub map_mod_kind: String, // "all" | "prefix" | "suffix"
    pub craft_session_open: bool,
    pub compact_craft_view: bool,
    pub active_craft_title: String,
    pub active_craft_goal: String,
    pub active_craft_item_name: String,
    pub active_craft_max_rolls: Option<usize>,
    pub show_calibrate: bool,
    pub visible: bool,
    pub workflow_setup_guide_id: Option<String>,
    pub workflow_live: Option<WorkflowLiveState>,
    pub recipe_target_slot: ItemSlot,
    pub custom_tab_buf: String,
    pub waiting_currency: Option<(String, String)>,
    pub trade_leagues: Vec<String>,
    /// Selected base name override for Guides trade actions.
    pub guide_trade_base: Option<String>,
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
            "sockets" | "recipes" | "guides" | "maps" => &self.cfg.active_tab,
            _ => "recipes",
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
    pub workflow_cmd_tx: Arc<Mutex<Option<Sender<WorkflowCommand>>>>,
    pub last_pause_at: Arc<Mutex<Option<Instant>>>,
    pub hotkey_guard: Option<Box<dyn HotkeyGuard>>,
    pub hotkey_mode: String,

    pub tray: Option<TrayHandle>,
    pub last_tray_sig: Option<(bool, CraftTrayStatus, usize, String)>,
    pub last_window_mode: u8, // 0 = normal, 1 = builder
    pub saved_normal_size: [f32; 2],
    pub style_applied: bool,
    pub ipc_stop: Arc<AtomicBool>,
    pub update_state: Arc<Mutex<crate::updater::UpdateState>>,
    pub update_busy: Arc<AtomicBool>,
    pub last_update_check: Arc<Mutex<Option<Instant>>>,
}

impl PoeCraftApp {
    fn new(opts: GuiOptions) -> Self {
        let presets_path = default_presets_file();
        let coords_path = default_coords_file();
        let recipes_path = default_recipes_file();
        let guides_path = default_guides_file();

        let cfg = load_presets_config(&presets_path);
        let auto_updates_flag = opts.auto_updates;
        let auto_updates = auto_updates_flag && cfg.auto_check_updates;
        let coords = load_profile(&opts.profile_name, &coords_path);
        let (recipes, _) = load_recipes(&recipes_path, true, false);
        let guides_store = load_guides_store(&guides_path);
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

        let trade_leagues = {
            let cached = crate::trade::load_cached_trade_leagues(&crate::trade::default_trade_leagues_file());
            let mut ids = crate::trade::league_ids_for_dropdown(&cached);
            if !ids.iter().any(|x| x.eq_ignore_ascii_case(&cfg.trade_league)) {
                ids.insert(0, cfg.trade_league.clone());
            }
            ids
        };

        let state = Arc::new(Mutex::new(SharedUiState {
            cfg,
            coords,
            profile_name: opts.profile_name.clone(),
            presets_path,
            coords_path,
            recipes_path,
            recipes,
            guides_path,
            guides_store,
            guide_search: String::new(),
            guide_category: None,
            active_guide_id: None,
            guide_editor: None,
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
            map_mod_search: String::new(),
            map_mod_kind: "all".to_string(),
            craft_session_open: false,
            compact_craft_view: false,
            active_craft_title: String::new(),
            active_craft_goal: String::new(),
            active_craft_item_name: String::new(),
            active_craft_max_rolls: None,
            show_calibrate: false,
            visible: !opts.start_hidden,
            workflow_setup_guide_id: None,
            workflow_live: None,
            recipe_target_slot: ItemSlot::Target,
            custom_tab_buf: String::new(),
            waiting_currency: None,
            trade_leagues,
            guide_trade_base: None,
        }));

        let (ev_tx, ev_rx) = mpsc::channel::<GuiEvent>();
        let repaint_ctx: Arc<Mutex<Option<egui::Context>>> = Arc::new(Mutex::new(None));

        // Start integrated system tray
        let (tray_tx, tray_rx) = mpsc::channel::<TrayAction>();
        let tray = TrayHandle::start(tray_tx).ok();

        let ipc_stop = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::new(AtomicBool::new(false));
        let workflow_cmd_tx: Arc<Mutex<Option<Sender<WorkflowCommand>>>> =
            Arc::new(Mutex::new(None));
        let last_pause_at: Arc<Mutex<Option<Instant>>> = Arc::new(Mutex::new(None));

        let tray_ctx = ExternalDispatchCtx {
            state: Arc::clone(&state),
            ev_tx: ev_tx.clone(),
            repaint_ctx: Arc::clone(&repaint_ctx),
            ipc_stop: Arc::clone(&ipc_stop),
            worker_stop: Arc::clone(&worker_stop),
            workflow_cmd_tx: Arc::clone(&workflow_cmd_tx),
            last_pause_at: Arc::clone(&last_pause_at),
        };
        let _ = thread::Builder::new()
            .name("poe-craft-tray-ev".into())
            .spawn(move || {
                while let Ok(act) = tray_rx.recv() {
                    let ev = match act {
                        TrayAction::ToggleHud => GuiEvent::ToggleVisible,
                        TrayAction::TriggerF7 => GuiEvent::GlobalToggleF7,
                        TrayAction::CheckUpdates => GuiEvent::CheckForUpdates,
                        TrayAction::Quit => GuiEvent::Quit,
                    };
                    dispatch_external_event(ev, &tray_ctx);
                }
            });

        // Start single-instance IPC listener (so Super+P / desktop launcher toggles this window!)
        let ipc_ctx = ExternalDispatchCtx {
            state: Arc::clone(&state),
            ev_tx: ev_tx.clone(),
            repaint_ctx: Arc::clone(&repaint_ctx),
            ipc_stop: Arc::clone(&ipc_stop),
            worker_stop: Arc::clone(&worker_stop),
            workflow_cmd_tx: Arc::clone(&workflow_cmd_tx),
            last_pause_at: Arc::clone(&last_pause_at),
        };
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
                dispatch_external_event(ev, &ipc_ctx);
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
            worker_stop,
            capture_trigger: Arc::new(AtomicBool::new(false)),
            worker_handle: None,
            workflow_cmd_tx,
            last_pause_at,
            hotkey_guard: None,
            hotkey_mode: String::new(),
            tray,
            last_tray_sig: None,
            last_window_mode: u8::MAX,
            saved_normal_size: GUI_NORMAL_SIZE,
            style_applied: false,
            ipc_stop,
            update_state: Arc::new(Mutex::new(if auto_updates { crate::updater::UpdateState::Idle } else { crate::updater::UpdateState::Disabled { reason: if !auto_updates_flag { "disabled by --no-updates".into() } else { "disabled in config (auto_check_updates=false)".into() } } })),
            update_busy: Arc::new(AtomicBool::new(false)),
            last_update_check: Arc::new(Mutex::new(None)),
        };
        app.set_hotkeys("idle");
        if auto_updates {
            app.spawn_update_check();
        }
        app
    }

    fn spawn_update_check(&self) {
        if self.update_busy.swap(true, Ordering::SeqCst) {
            return;
        }
        {
            let mut st = self.update_state.lock().unwrap();
            *st = crate::updater::UpdateState::Checking;
        }
        if let Ok(mut t) = self.last_update_check.lock() { *t = Some(Instant::now()); }
        let state = Arc::clone(&self.update_state);
        let busy = Arc::clone(&self.update_busy);
        let repaint = Arc::clone(&self.repaint_ctx);
        let last = Arc::clone(&self.last_update_check);
        thread::Builder::new().name("poe-craft-update-check".into()).spawn(move || {
            let result = crate::updater::check_for_update(env!("CARGO_PKG_VERSION"), "gom3az", "poe-craft");
            *state.lock().unwrap() = result;
            if let Ok(mut t) = last.lock() { *t = Some(Instant::now()); }
            busy.store(false, Ordering::SeqCst);
            if let Ok(g) = repaint.lock() { if let Some(ctx) = g.as_ref() { ctx.request_repaint(); } }
        }).ok();
    }

    fn spawn_update_install(&self) {
        if self.update_busy.swap(true, Ordering::SeqCst) {
            return;
        }
        let (version, url, sha256, can_auto) = {
            let st = self.update_state.lock().unwrap();
            match &*st {
                crate::updater::UpdateState::Available { version, url, sha256, can_auto_install, .. } =>
                    (version.clone(), url.clone(), sha256.clone(), *can_auto_install),
                _ => {
                    self.update_busy.store(false, Ordering::SeqCst);
                    return;
                }
            }
        };
        if !can_auto {
            self.update_busy.store(false, Ordering::SeqCst);
            let mut st = self.update_state.lock().unwrap();
            *st = crate::updater::UpdateState::Error { message: "Automatic install not supported on this platform/install.".into(), checked_at: Some(crate::updater::now_rfc3339_utc()) };
            return;
        }
        {
            let mut st = self.update_state.lock().unwrap();
            *st = crate::updater::UpdateState::Downloading { version: version.clone() };
        }
        let state = Arc::clone(&self.update_state);
        let busy = Arc::clone(&self.update_busy);
        let repaint = Arc::clone(&self.repaint_ctx);
        let ev_tx = self.ev_tx.clone();
        thread::Builder::new().name("poe-craft-update-install".into()).spawn(move || {
            let result = crate::updater::download_and_install_windows(&version, &url, &sha256);
            match result {
                Ok(s @ crate::updater::UpdateState::ReadyToRestart { .. }) => {
                    *state.lock().unwrap() = s.clone();
                    busy.store(false, Ordering::SeqCst);
                    if let Ok(g) = repaint.lock() { if let Some(ctx) = g.as_ref() { ctx.request_repaint(); } }
                    // relaunch: quit app then spawn new exe
                    if let crate::updater::UpdateState::ReadyToRestart { new_exe_path, .. } = s {
                        let _ = crate::app::send_ipc(&crate::app::default_control_socket(), &crate::app::IpcRequest::Quit);
                        std::thread::sleep(std::time::Duration::from_millis(700));
                        let _ = std::process::Command::new(&new_exe_path)
                            .arg("show")
                            .stdin(std::process::Stdio::null())
                            .stdout(std::process::Stdio::null())
                            .stderr(std::process::Stdio::null())
                            .spawn();
                        let _ = ev_tx.send(GuiEvent::Quit);
                    }
                }
                Ok(other) => {
                    *state.lock().unwrap() = other;
                    busy.store(false, Ordering::SeqCst);
                }
                Err(e) => {
                    *state.lock().unwrap() = crate::updater::UpdateState::Error { message: e, checked_at: Some(crate::updater::now_rfc3339_utc()) };
                    busy.store(false, Ordering::SeqCst);
                }
            }
            if let Ok(g) = repaint.lock() { if let Some(ctx) = g.as_ref() { ctx.request_repaint(); } }
        }).ok();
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

        let toggle_ctx = ExternalDispatchCtx {
            state: Arc::clone(&self.state),
            ev_tx: self.ev_tx.clone(),
            repaint_ctx: Arc::clone(&self.repaint_ctx),
            ipc_stop: Arc::clone(&self.ipc_stop),
            worker_stop: Arc::clone(&self.worker_stop),
            workflow_cmd_tx: Arc::clone(&self.workflow_cmd_tx),
            last_pause_at: Arc::clone(&self.last_pause_at),
        };
        let on_toggle: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            dispatch_external_event(GuiEvent::GlobalToggleF7, &toggle_ctx);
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
        let wf_tx_a = Arc::clone(&self.workflow_cmd_tx);
        let cap_a = Arc::clone(&self.capture_trigger);
        let tx_a = self.ev_tx.clone();
        let rctx_a = Arc::clone(&self.repaint_ctx);
        let on_abort: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            wstop.store(true, Ordering::SeqCst);
            if let Ok(g) = wf_tx_a.lock()
                && let Some(ref tx) = *g
            {
                let _ = tx.send(WorkflowCommand::Abort);
            }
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
        if let Ok(g) = self.workflow_cmd_tx.lock()
            && let Some(ref tx) = *g
        {
            let _ = tx.send(WorkflowCommand::Abort);
        }
        self.worker_stop.store(true, Ordering::SeqCst);
        self.capture_trigger.store(true, Ordering::SeqCst);
        if let Some(h) = self.worker_handle.take() {
            let _ = h.join();
        }
        if let Ok(mut g) = self.workflow_cmd_tx.lock() {
            *g = None;
        }
        self.worker_stop.store(false, Ordering::SeqCst);
        self.capture_trigger.store(false, Ordering::SeqCst);
    }

    pub fn send_workflow_command(&self, cmd: WorkflowCommand) {
        if let Ok(g) = self.workflow_cmd_tx.lock()
            && let Some(ref tx) = *g
        {
            let _ = tx.send(cmd);
        }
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
        // NOTE: do not resize here — Hyprland IPC uses pixels while GUI_NORMAL_SIZE is logical points.
        #[cfg(target_os = "linux")]
        if std::env::var("HYPRLAND_INSTANCE_SIGNATURE").is_ok_and(|s| !s.trim().is_empty()) {
            let hypr = crate::hypr::HyprlandClient::new();
            if let Ok(Some(win)) = hypr.find_window_by_class(GUI_APP_ID)
                && win.at.1 < GUI_DEFAULT_POS[1] as i32
            {
                let lua = format!(
                    "local w = hl.get_window(\"address:{}\"); if w then hl.dispatch(hl.dsp.window.move({{ window = w, x = {}, y = {}, relative = false }})) end",
                    win.address.replace('\\', "\\\\").replace('\"', "\\\""),
                    win.at.0,
                    GUI_DEFAULT_POS[1] as i32,
                );
                let _ = hypr.eval_lua(&lua);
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
        let (has_builder, is_compact) = {
            let st = self.state.lock().unwrap();
            let active_craft = st.craft_session_open
                || st.phase == GuiPhase::Running
                || st.workflow_live.is_some();
            (
                st.builder.is_some(),
                active_craft && st.compact_craft_view && !st.show_calibrate && st.phase != GuiPhase::Cal,
            )
        };
        let mode: u8 = if has_builder {
            1
        } else if is_compact {
            2
        } else {
            0
        };
        let cur_sz = ctx.screen_rect().size();
        if mode == 0 && self.last_window_mode == 0 && cur_sz.x >= 460.0 && cur_sz.y >= 260.0 {
            self.saved_normal_size = [cur_sz.x.max(GUI_NORMAL_SIZE[0]), cur_sz.y.max(GUI_NORMAL_SIZE[1])];
        }
        if mode == self.last_window_mode {
            return;
        }

        let sz = match mode {
            1 => [
                cur_sz.x.max(GUI_BUILDER_SIZE[0]),
                cur_sz.y.max(GUI_BUILDER_SIZE[1]),
            ],
            2 => GUI_COMPACT_SIZE,
            _ => self.saved_normal_size,
        };

        let ppp = ctx.pixels_per_point().max(1.0);
        // On Hyprland, resize via compositor IPC (pixels). Convert logical points -> pixels.
        #[cfg(target_os = "linux")]
        if std::env::var("HYPRLAND_INSTANCE_SIGNATURE").is_ok_and(|s| !s.trim().is_empty()) {
            let hypr = crate::hypr::HyprlandClient::new();
            if let Ok(Some(win)) = hypr.find_window_by_class(GUI_APP_ID) {
                let w_px = (sz[0] * ppp).round() as i32;
                let h_px = (sz[1] * ppp).round() as i32;
                if mode == 1 {
                    let target_x = win.at.0.max(16);
                    let target_y = win.at.1.max(48);
                    let _ = hypr.resize_and_move_window(&win.address, w_px, h_px, target_x, target_y);
                } else {
                    // Center on focused monitor (top-center for compact HUD so stash/inventory stay clear).
                    let mut positioned = false;
                    if let Ok(out) = std::process::Command::new("hyprctl").args(["monitors", "-j"]).output() {
                        if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&out.stdout) {
                            let mon = v.as_array().and_then(|a| {
                                a.iter().find(|m| m.get("focused").and_then(|x| x.as_bool()).unwrap_or(false))
                                    .or_else(|| a.first())
                            });
                            if let Some(m) = mon {
                                let mw = m.get("width").and_then(|x| x.as_i64()).unwrap_or(2560) as i32;
                                let mh = m.get("height").and_then(|x| x.as_i64()).unwrap_or(1440) as i32;
                                let mx = m.get("x").and_then(|x| x.as_i64()).unwrap_or(0) as i32;
                                let my = m.get("y").and_then(|x| x.as_i64()).unwrap_or(0) as i32;
                                let tx = mx + ((mw - w_px) / 2).max(16);
                                let ty = if mode == 2 {
                                    my + 48
                                } else {
                                    my + ((mh - h_px) / 2).max(48)
                                };
                                let _ = hypr.resize_and_move_window(&win.address, w_px, h_px, tx, ty);
                                positioned = true;
                            }
                        }
                    }
                    if !positioned {
                        let _ = hypr.resize_window_only(&win.address, w_px, h_px);
                    }
                }
                ctx.send_viewport_cmd(ViewportCommand::InnerSize(Vec2::new(sz[0], sz[1])));
                self.last_window_mode = mode;
                return;
            }
            // Window not found yet; retry next frame.
            ctx.send_viewport_cmd(ViewportCommand::InnerSize(Vec2::new(sz[0], sz[1])));
            return;
        }
        ctx.send_viewport_cmd(ViewportCommand::InnerSize(Vec2::new(sz[0], sz[1])));
        self.last_window_mode = mode;
    }

    fn sync_tray(&mut self) {
        let Some(ref tray) = self.tray else {
            return;
        };
        let (vis, status, rolls, msg) = {
            let st = self.state.lock().unwrap();
            let ts = match st.phase {
                GuiPhase::Running => CraftTrayStatus::Running,
                GuiPhase::WaitingUser => CraftTrayStatus::Armed,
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

        if tab == "maps" {
            self.start_map_batch();
            return;
        }
        if tab == "guides" {
            let mut st = self.state.lock().unwrap();
            st.status_msg =
                "Switch to Sockets, Craft Plans, or Maps (or click a guide step button) before pressing F7"
                    .into();
            st.status_tone = UiTone::Warning;
            return;
        }

        if tab == "recipes" {
            let Some(rec) = rec_opt else {
                let mut st = self.state.lock().unwrap();
                st.status_msg = "No craft plan selected".into();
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

            let (target_slot, mod_db) = {
                let mut st = self.state.lock().unwrap();
                let db = st.ensure_mod_db();
                (st.recipe_target_slot, db)
            };
            let target_pos = match target_slot {
                ItemSlot::Donor => prof.donor_item_pos.unwrap_or(prof.item_pos),
                ItemSlot::Target => prof.item_pos,
            };
            let mut r_cfg = RecipeEngineConfig::new(
                rec.clone(),
                prof.currencies.clone(),
                target_pos,
                rec_target,
            );
            r_cfg.max_steps = cfg_snap.max_rolls;
            r_cfg.post_click_delay_ms = cfg_snap.delay_ms;
            r_cfg.check_window = self.opts.check_window;
            r_cfg.window_regex = self.opts.window_regex.clone();
            r_cfg.shift_click = cfg_snap.shift_click;
            r_cfg.stash_tabs = prof.stash_tabs.clone();
            r_cfg.orb_tabs = prof.orb_tabs.clone();
            r_cfg.mod_db = Some(mod_db);
            r_cfg.verify_orb_before_pickup = true;

            {
                let mut st = self.state.lock().unwrap();
                st.phase = GuiPhase::Running;
                st.craft_session_open = true;
                st.compact_craft_view = true;
                st.show_calibrate = false;
                st.waiting_currency = None;
                st.active_craft_title = rec.name.clone();
                st.active_craft_max_rolls = None;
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
                        RunStatus::InsufficientCurrency => {
                            let orb_name = res
                                .missing_orb
                                .as_deref()
                                .map(orb_display_name)
                                .unwrap_or_else(|| "Currency".into());
                            if cfg_snap.wait_on_insufficient_currency {
                                st.phase = GuiPhase::WaitingUser;
                                st.waiting_currency = Some((orb_name.clone(), res.message));
                                st.status_msg = format!(
                                    "Waiting for restock: {orb_name} — restock then press F7 to resume"
                                );
                                st.status_tone = UiTone::Warning;
                            } else {
                                st.phase = GuiPhase::Error;
                                st.waiting_currency = None;
                                st.status_msg = res.message;
                                st.status_tone = UiTone::Error;
                            }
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
        ecfg.shift_click = cfg_snap.shift_click;
        ecfg.stash_tabs = prof.stash_tabs.clone();
        ecfg.orb_tabs = prof.orb_tabs.clone();
        ecfg.verify_orb_before_pickup = true;

        {
            let mut st = self.state.lock().unwrap();
            st.phase = GuiPhase::Running;
            st.craft_session_open = true;
            st.compact_craft_view = true;
            st.show_calibrate = false;
            st.waiting_currency = None;
            st.active_craft_title = format!("{} ({})", cfg_snap.currency.tab_label(), tab);
            st.active_craft_max_rolls = None;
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
                    RunStatus::InsufficientCurrency => {
                        let orb_name = res
                            .missing_orb
                            .as_deref()
                            .map(orb_display_name)
                            .unwrap_or_else(|| cfg_snap.currency.tab_label().into());
                        if cfg_snap.wait_on_insufficient_currency {
                            st.phase = GuiPhase::WaitingUser;
                            st.waiting_currency = Some((orb_name.clone(), res.message));
                            st.status_msg = format!(
                                "Waiting for restock: {orb_name} — restock then press F7 to resume"
                            );
                            st.status_tone = UiTone::Warning;
                        } else {
                            st.phase = GuiPhase::Error;
                            st.waiting_currency = None;
                            st.status_msg = res.message;
                            st.status_tone = UiTone::Error;
                        }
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

    /// Guided capture for the crafting bench panel. The bench must already be open with the
    /// target item placed in the bench slot. Captures: item slot -> search -> first result ->
    /// craft -> close.
    pub fn reload_coords_profile(&mut self) {
        let (profile_name, coords_path) = {
            let st = self.state.lock().unwrap();
            (st.profile_name.clone(), st.coords_path.clone())
        };
        let coords = load_profile(&profile_name, &coords_path);
        let mut st = self.state.lock().unwrap();
        let msg = match &coords {
            Some(c) => format!(
                "Loaded profile '{}' ({} currencies, item {},{}) from {}",
                profile_name,
                c.currencies.len(),
                c.item_pos.x,
                c.item_pos.y,
                coords_path.display()
            ),
            None => format!(
                "No coords found for profile '{}' at {}",
                profile_name,
                coords_path.display()
            ),
        };
        st.coords = coords;
        st.status_msg = msg;
        st.status_tone = if st.coords.is_some() { UiTone::Secondary } else { UiTone::Warning };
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
                let existing = state
                    .lock()
                    .unwrap()
                    .coords
                    .clone()
                    .or_else(|| load_profile(&profile_name, &coords_path));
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

    pub fn start_capture_inventory_items(&mut self, need_donor: bool) {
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
        let total = if need_donor { 2 } else { 1 };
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
            let mut target_pt = None;
            let mut donor_pt = None;

            if let Ok(mut st) = state.lock() {
                st.cal_step = 1;
                st.status_msg =
                    format!("[1/{total}] Hover TARGET (kept) item in Inventory & press {cap_key}");
            }
            if let Ok(g) = rctx.lock()
                && let Some(ref c) = *g
            {
                c.request_repaint();
            }
            if wait_for_trigger_or_stop(&cap_trig, &stop) {
                target_pt = platform.get_cursor_pos().ok();
            }

            if need_donor && !stop.load(Ordering::Relaxed) {
                if let Ok(mut st) = state.lock() {
                    st.cal_step = 2;
                    st.status_msg = format!(
                        "[2/{total}] Hover DONOR (destroyed) item in Inventory & press {cap_key}"
                    );
                }
                if let Ok(g) = rctx.lock()
                    && let Some(ref c) = *g
                {
                    c.request_repaint();
                }
                if wait_for_trigger_or_stop(&cap_trig, &stop) {
                    donor_pt = platform.get_cursor_pos().ok();
                }
            }

            if !stop.load(Ordering::Relaxed) {
                let existing = state
                    .lock()
                    .unwrap()
                    .coords
                    .clone()
                    .or_else(|| load_profile(&profile_name, &coords_path));
                let prof = match existing {
                    Some(cur) => cur.with_inventory_items(target_pt, donor_pt),
                    None => {
                        let mut p = CoordProfile::new(
                            target_pt.unwrap_or(Point { x: 0, y: 0 }),
                            BTreeMap::new(),
                        );
                        p.donor_item_pos = donor_pt;
                        p
                    }
                };
                if let Ok(mut st) = state.lock() {
                    match save_profile(&prof, &profile_name, &coords_path) {
                        Ok(()) => {
                            st.coords = Some(prof);
                            st.phase = GuiPhase::Idle;
                            st.status_msg = if need_donor {
                                "Saved Target + Donor inventory positions!".into()
                            } else {
                                "Saved Target inventory position!".into()
                            };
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
                st.status_msg = "Item capture cancelled".into();
                st.status_tone = UiTone::Warning;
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

    pub fn start_capture_donor_only(&mut self) {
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
        {
            let mut st = self.state.lock().unwrap();
            st.phase = GuiPhase::Cal;
            st.cal_step = 1;
            st.cal_total = 1;
            st.status_msg =
                format!("[1/1] Hover DONOR (destroyed) item in Inventory & press {cap_key}");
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
            if wait_for_trigger_or_stop(&cap_trig, &stop)
                && let Ok(pt) = platform.get_cursor_pos()
            {
                let existing = state
                    .lock()
                    .unwrap()
                    .coords
                    .clone()
                    .or_else(|| load_profile(&profile_name, &coords_path));
                let prof = match existing {
                    Some(cur) => cur.with_inventory_items(None, Some(pt)),
                    None => {
                        let mut p = CoordProfile::new(Point { x: 0, y: 0 }, BTreeMap::new());
                        p.donor_item_pos = Some(pt);
                        p
                    }
                };
                if let Ok(mut st) = state.lock() {
                    match save_profile(&prof, &profile_name, &coords_path) {
                        Ok(()) => {
                            st.coords = Some(prof);
                            st.phase = GuiPhase::Idle;
                            st.status_msg = "Saved Donor inventory position!".into();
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
                st.status_msg = "Donor capture cancelled".into();
                st.status_tone = UiTone::Warning;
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

    pub fn start_calibrate_stash_tab(&mut self, tab_id: String, parent_tab: Option<String>) {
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
        let label = crate::config::stash_tab_display_name(&tab_id);
        {
            let mut st = self.state.lock().unwrap();
            st.phase = GuiPhase::Cal;
            st.cal_step = 1;
            st.cal_total = 1;
            st.status_msg = format!("[1/1] Hover '{label}' Stash Tab header & press {cap_key}");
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
            if wait_for_trigger_or_stop(&cap_trig, &stop)
                && let Ok(pt) = platform.get_cursor_pos()
            {
                let existing = state
                    .lock()
                    .unwrap()
                    .coords
                    .clone()
                    .or_else(|| load_profile(&profile_name, &coords_path));
                let prof = match existing {
                    Some(cur) => cur.with_stash_tab(tab_id.clone(), pt, parent_tab),
                    None => CoordProfile::new(Point { x: 0, y: 0 }, BTreeMap::new())
                        .with_stash_tab(tab_id.clone(), pt, parent_tab),
                };
                if let Ok(mut st) = state.lock() {
                    match save_profile(&prof, &profile_name, &coords_path) {
                        Ok(()) => {
                            st.coords = Some(prof);
                            st.phase = GuiPhase::Idle;
                            st.status_msg =
                                format!("Saved stash tab '{label}' ({}, {})", pt.x, pt.y);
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
                st.status_msg = "Stash tab capture cancelled".into();
                st.status_tone = UiTone::Warning;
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

    /// 4-press guided capture for PoE's Currency Stash Tab + its 3 inner sub-tabs:
    /// Currency (outer) -> General -> Atlas -> League.
    pub fn start_calibrate_currency_subtabs(&mut self) {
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
        let steps: Vec<(&'static str, &'static str, Option<&'static str>)> = vec![
            ("currency", "Currency (outer stash tab header)", None),
            (
                "currency_general",
                "Currency → General sub-tab",
                Some("currency"),
            ),
            (
                "currency_atlas",
                "Currency → Atlas sub-tab",
                Some("currency"),
            ),
            (
                "currency_league",
                "Currency → League sub-tab",
                Some("currency"),
            ),
        ];
        let total = steps.len();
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
            let mut captured: Vec<(String, Point, Option<String>)> = Vec::new();

            for (idx, (tid, label, parent)) in steps.iter().enumerate() {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                if let Ok(mut st) = state.lock() {
                    st.cal_step = idx + 1;
                    st.status_msg =
                        format!("[{}/{total}] Hover {label} & press {cap_key}", idx + 1);
                }
                if let Ok(g) = rctx.lock()
                    && let Some(ref c) = *g
                {
                    c.request_repaint();
                }
                if !wait_for_trigger_or_stop(&cap_trig, &stop) {
                    break;
                }
                if let Ok(pt) = platform.get_cursor_pos() {
                    captured.push((tid.to_string(), pt, parent.map(String::from)));
                }
            }

            if !stop.load(Ordering::Relaxed) && !captured.is_empty() {
                let existing = state
                    .lock()
                    .unwrap()
                    .coords
                    .clone()
                    .or_else(|| load_profile(&profile_name, &coords_path));
                let mut prof = existing
                    .unwrap_or_else(|| CoordProfile::new(Point { x: 0, y: 0 }, BTreeMap::new()));
                for (tid, pt, parent) in captured {
                    prof = prof.with_stash_tab(tid, pt, parent);
                }
                if let Ok(mut st) = state.lock() {
                    match save_profile(&prof, &profile_name, &coords_path) {
                        Ok(()) => {
                            st.coords = Some(prof);
                            st.phase = GuiPhase::Idle;
                            st.status_msg =
                                "Saved Currency + General / Atlas / League sub-tabs!".into();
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
                st.status_msg = "Currency sub-tab capture cancelled".into();
                st.status_tone = UiTone::Warning;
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

    /// 16-press capture for Map Stash Tab tier selector buttons (T1..T16, two rows).
    pub fn start_calibrate_map_tiers(&mut self) {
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
        let total = (crate::config::MAP_TIER_MAX - crate::config::MAP_TIER_MIN + 1) as usize;
        {
            let mut st = self.state.lock().unwrap();
            st.phase = GuiPhase::Cal;
            st.cal_step = 1;
            st.cal_total = total;
            st.status_msg = format!("[1/{total}] Hover Map Tier 1 button & press {cap_key}");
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
            let mut captured: Vec<(u8, Point)> = Vec::new();
            for tier in crate::config::MAP_TIER_MIN..=crate::config::MAP_TIER_MAX {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                let step = (tier - crate::config::MAP_TIER_MIN + 1) as usize;
                if let Ok(mut st) = state.lock() {
                    st.cal_step = step;
                    st.status_msg = format!("[{step}/{total}] Hover Map Tier {tier} button & press {cap_key}");
                }
                if let Ok(g) = rctx.lock()
                    && let Some(ref c) = *g
                {
                    c.request_repaint();
                }
                if !wait_for_trigger_or_stop(&cap_trig, &stop) {
                    break;
                }
                if let Ok(pt) = platform.get_cursor_pos() {
                    captured.push((tier, pt));
                }
            }

            if !stop.load(Ordering::Relaxed) && !captured.is_empty() {
                let existing = state
                    .lock()
                    .unwrap()
                    .coords
                    .clone()
                    .or_else(|| load_profile(&profile_name, &coords_path));
                let mut prof = existing
                    .unwrap_or_else(|| CoordProfile::new(Point { x: 0, y: 0 }, BTreeMap::new()));
                for (tier, pt) in &captured {
                    prof = prof.with_map_tier_button(*tier, *pt);
                }
                if let Ok(mut st) = state.lock() {
                    match save_profile(&prof, &profile_name, &coords_path) {
                        Ok(()) => {
                            let n = captured.len();
                            st.coords = Some(prof);
                            st.phase = GuiPhase::Idle;
                            st.status_msg = format!("Saved {n}/{total} map tier buttons");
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
                st.status_msg = "Map tier capture cancelled".into();
                st.status_tone = UiTone::Warning;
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

    /// 3-press capture for Map Stash 12x6 grid: top-left, top-right, bottom-left.
    pub fn start_calibrate_map_grid(&mut self) {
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
        let labels = [
            "Top-left map cell (row 1, col 1)",
            "Top-right map cell (row 1, col 12)",
            "Bottom-left map cell (row 6, col 1)",
        ];
        let total = labels.len();
        {
            let mut st = self.state.lock().unwrap();
            st.phase = GuiPhase::Cal;
            st.cal_step = 1;
            st.cal_total = total;
            st.status_msg = format!("[1/{total}] Hover {} & press {cap_key}", labels[0]);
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
            let mut pts: Vec<Point> = Vec::new();
            for (i, label) in labels.iter().enumerate() {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                if let Ok(mut st) = state.lock() {
                    st.cal_step = i + 1;
                    st.status_msg = format!("[{}/{total}] Hover {} & press {cap_key}", i + 1, label);
                }
                if let Ok(g) = rctx.lock()
                    && let Some(ref c) = *g
                {
                    c.request_repaint();
                }
                if !wait_for_trigger_or_stop(&cap_trig, &stop) {
                    break;
                }
                if let Ok(pt) = platform.get_cursor_pos() {
                    pts.push(pt);
                }
            }

            if !stop.load(Ordering::Relaxed) && pts.len() == 3 {
                let existing = state
                    .lock()
                    .unwrap()
                    .coords
                    .clone()
                    .or_else(|| load_profile(&profile_name, &coords_path));
                let prof = match existing {
                    Some(cur) => cur.with_map_grid(pts[0], pts[1], pts[2]),
                    None => CoordProfile::new(Point { x: 0, y: 0 }, BTreeMap::new()).with_map_grid(pts[0], pts[1], pts[2]),
                };
                if let Ok(mut st) = state.lock() {
                    match save_profile(&prof, &profile_name, &coords_path) {
                        Ok(()) => {
                            st.coords = Some(prof);
                            st.phase = GuiPhase::Idle;
                            st.status_msg = "Saved map 12x6 grid (TL/TR/BL)".into();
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
                st.status_msg = "Map grid capture cancelled".into();
                st.status_tone = UiTone::Warning;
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

    pub fn start_calibrate_inv_grid(&mut self) {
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
        let labels = [
            "Top-left inventory cell (row 1, col 1)",
            "Top-right inventory cell (row 1, col 12)",
            "Bottom-left inventory cell (row 5, col 1)",
        ];
        let total = labels.len();
        {
            let mut st = self.state.lock().unwrap();
            st.phase = GuiPhase::Cal;
            st.cal_step = 1;
            st.cal_total = total;
            st.status_msg = format!("[1/{total}] Hover {} & press {cap_key}", labels[0]);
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
            let mut pts: Vec<Point> = Vec::new();
            for (i, label) in labels.iter().enumerate() {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                if let Ok(mut st) = state.lock() {
                    st.cal_step = i + 1;
                    st.status_msg = format!("[{}/{total}] Hover {} & press {cap_key}", i + 1, label);
                }
                if let Ok(g) = rctx.lock()
                    && let Some(ref c) = *g
                {
                    c.request_repaint();
                }
                if !wait_for_trigger_or_stop(&cap_trig, &stop) {
                    break;
                }
                if let Ok(pt) = platform.get_cursor_pos() {
                    pts.push(pt);
                }
            }

            if !stop.load(Ordering::Relaxed) && pts.len() == 3 {
                let existing = state
                    .lock()
                    .unwrap()
                    .coords
                    .clone()
                    .or_else(|| load_profile(&profile_name, &coords_path));
                let prof = match existing {
                    Some(cur) => cur.with_inv_grid(pts[0], pts[1], pts[2]),
                    None => CoordProfile::new(Point { x: 0, y: 0 }, BTreeMap::new()).with_inv_grid(pts[0], pts[1], pts[2]),
                };
                if let Ok(mut st) = state.lock() {
                    match save_profile(&prof, &profile_name, &coords_path) {
                        Ok(()) => {
                            st.coords = Some(prof);
                            st.phase = GuiPhase::Idle;
                            st.status_msg = "Saved inventory 12x5 grid (TL/TR/BL)".into();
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
                st.status_msg = "Inventory grid capture cancelled".into();
                st.status_tone = UiTone::Warning;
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

    pub fn start_map_batch(&mut self) {
        let Some(platform) = self.platform.clone() else {
            if let Ok(mut st) = self.state.lock() {
                st.status_msg = self.platform_err.clone().unwrap_or_else(|| "Platform backend unavailable".into());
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

        let (cfg_snap, coords_opt) = {
            let st = self.state.lock().unwrap();
            (st.cfg.clone(), st.coords.clone())
        };
        let Some(coords) = coords_opt else {
            let mut st = self.state.lock().unwrap();
            st.status_msg = "Calibrate coords/profile first".into();
            st.status_tone = UiTone::Warning;
            return;
        };

        let source = crate::map_batch_engine::MapSource::parse(&cfg_snap.map_source);
        if source == crate::map_batch_engine::MapSource::Stash {
            if cfg_snap.map_selected_tiers.is_empty() {
                let mut st = self.state.lock().unwrap();
                st.status_msg = "Select at least one map tier (T1-T16)".into();
                st.status_tone = UiTone::Warning;
                return;
            }
            if !coords.has_map_grid() {
                let mut st = self.state.lock().unwrap();
                st.status_msg = "Calibrate map grid (TL/TR/BL 12x6) first".into();
                st.status_tone = UiTone::Warning;
                return;
            }
            if !coords.stash_tabs.contains_key("maps") {
                let mut st = self.state.lock().unwrap();
                st.status_msg = "Calibrate Maps stash tab position first".into();
                st.status_tone = UiTone::Warning;
                return;
            }
            let missing_tiers: Vec<u8> = cfg_snap.map_selected_tiers.iter().copied().filter(|t| coords.map_tier_button(*t).is_none()).collect();
            if !missing_tiers.is_empty() {
                let mut st = self.state.lock().unwrap();
                st.status_msg = format!("Missing calibrated tier buttons: {:?}", missing_tiers);
                st.status_tone = UiTone::Warning;
                return;
            }
        } else {
            if !coords.has_inv_grid() {
                let mut st = self.state.lock().unwrap();
                st.status_msg = "Calibrate inventory grid (TL/TR/BL 12x5) first".into();
                st.status_tone = UiTone::Warning;
                return;
            }
        }

        // currency checks
        let mut missing_cur: Vec<&str> = Vec::new();
        match cfg_snap.map_currency {
            crate::parser::CurrencyKind::Chaos => {
                if coords.currencies.get("chaos").is_none() { missing_cur.push("chaos"); }
                // normal/magic maps need alch/scour before chaos
                if coords.currencies.get("alch").is_none() { missing_cur.push("alch"); }
                if coords.currencies.get("scour").is_none() { missing_cur.push("scour"); }
            }
            crate::parser::CurrencyKind::AlchScour => {
                if coords.currencies.get("alch").is_none() { missing_cur.push("alch"); }
                if coords.currencies.get("scour").is_none() { missing_cur.push("scour"); }
            }
            _ => {}
        }
        if coords.currencies.get("wisdom").is_none() {
            missing_cur.push("wisdom");
        }
        if cfg_snap.map_use_exalt_slam && coords.currencies.get("exalt").is_none() {
            missing_cur.push("exalt");
        }
        if !missing_cur.is_empty() {
            let mut st = self.state.lock().unwrap();
            st.status_msg = format!("Calibrate slots first: {} (wisdom needed for unidentified maps)", missing_cur.join(", "));
            st.status_tone = UiTone::Warning;
            return;
        }
        // stash tab resolution checks for used currencies
        let mut needed_orbs: Vec<&str> = match cfg_snap.map_currency {
            crate::parser::CurrencyKind::AlchScour => vec!["alch", "scour"],
            _ => vec!["chaos", "alch", "scour"],
        };
        if coords.currencies.get("wisdom").is_some() { needed_orbs.push("wisdom"); }
        if cfg_snap.map_use_exalt_slam && coords.currencies.get("exalt").is_some() { needed_orbs.push("exalt"); }
        let unresolved: Vec<String> = needed_orbs.iter().filter(|o| crate::config::tab_click_chain_for_orb_maps(o, &coords.stash_tabs, &coords.orb_tabs).is_empty()).map(|s| s.to_string()).collect();
        if !unresolved.is_empty() {
            let mut st = self.state.lock().unwrap();
            st.status_msg = format!("No stash-tab resolution for: {} (calibrate currency/maps tabs)", unresolved.join(", "));
            st.status_tone = UiTone::Warning;
            return;
        }

        let (unwanted, wanted) = if !cfg_snap.map_unwanted_mod_ids.is_empty() || !cfg_snap.map_wanted_mod_ids.is_empty() {
            let db = crate::mod_db::ModDb::load(&crate::mod_db::default_mod_db_file());
            db.build_map_mod_rules_grouped(&cfg_snap.map_unwanted_mod_ids, &cfg_snap.map_wanted_mod_ids)
        } else {
            fn split_mod_lines(s: &str) -> Vec<String> {
                let mut out = Vec::new();
                for line in s.lines() {
                    let t = line.trim();
                    if t.is_empty() { continue; }
                    if regex::Regex::new(t).is_ok() {
                        out.push(t.to_string());
                    } else {
                        for part in t.split('|') {
                            let p = part.trim();
                            if !p.is_empty() { out.push(p.to_string()); }
                        }
                    }
                }
                out
            }
            (split_mod_lines(&cfg_snap.map_unwanted_regex), split_mod_lines(&cfg_snap.map_wanted_regex))
        };
        let rule = match crate::matcher::MatchRule::for_map_mods_with_modes(
            wanted,
            unwanted,
            "or",
            &cfg_snap.map_wanted_mode,
            cfg_snap.map_currency,
        ) {
            Ok(r) => r,
            Err(e) => {
                let mut st = self.state.lock().unwrap();
                st.status_msg = format!("Bad map mod regex: {e}");
                st.status_tone = UiTone::Error;
                return;
            }
        };

        let batch_cfg = crate::map_batch_engine::MapBatchConfig {
            window_regex: self.opts.window_regex.clone(),
            check_window: self.opts.check_window,
            max_rolls_per_map: cfg_snap.map_max_rolls.max(1),
            max_maps: cfg_snap.map_max_maps,
            delay_ms: cfg_snap.delay_ms,
            copy_timeout_ms: 350,
            hover_settle_ms: 20,
            post_click_settle_ms: cfg_snap.delay_ms.max(45),
            shift_click: cfg_snap.shift_click,
            rule,
            currency: cfg_snap.map_currency,
            source,
            selected_tiers: cfg_snap.map_selected_tiers.clone(),
            wisdom_pos: coords.currencies.get("wisdom").copied(),
            exalt_pos: coords.currencies.get("exalt").copied(),
            use_exalt_slam: cfg_snap.map_use_exalt_slam,
        };

        {
            let mut st = self.state.lock().unwrap();
            st.phase = GuiPhase::Running;
            st.craft_session_open = true;
            st.compact_craft_view = true;
            st.active_craft_title = match source {
                crate::map_batch_engine::MapSource::Stash => {
                    format!("Map Batch ({} tiers)", batch_cfg.selected_tiers.len())
                }
                crate::map_batch_engine::MapSource::Inventory => "Map Batch (Inventory)".into(),
            };
            st.active_craft_goal = format!(
                "{} · max {} rolls/map · require {} · {}",
                match batch_cfg.currency {
                    crate::parser::CurrencyKind::AlchScour => "Alch+Scour",
                    _ => "Chaos",
                },
                batch_cfg.max_rolls_per_map,
                if cfg_snap.map_wanted_mode.eq_ignore_ascii_case("or") {
                    "ANY (OR)"
                } else {
                    "ALL (AND)"
                },
                if batch_cfg.use_exalt_slam {
                    "Exalt slam on"
                } else {
                    "No exalt"
                }
            );
            st.active_craft_item_name.clear();
            st.active_craft_max_rolls = Some(if batch_cfg.max_maps > 0 {
                batch_cfg.max_maps * batch_cfg.max_rolls_per_map
            } else {
                batch_cfg.max_rolls_per_map
            });
            st.mod_lines.clear();
            st.spent_summary.clear();
            st.waiting_currency = None;
            st.status_msg = match source {
                crate::map_batch_engine::MapSource::Stash => format!("Starting map batch ({} tiers)...", batch_cfg.selected_tiers.len()),
                crate::map_batch_engine::MapSource::Inventory => "Starting inventory map batch (12x5)...".into(),
            };
            st.status_tone = UiTone::Primary;
            st.rolls = 0;
            st.rate = 0.0;
            st.elapsed_s = 0.0;
        }
        self.set_hotkeys("running");

        let state = Arc::clone(&self.state);
        let stop = Arc::clone(&self.worker_stop);
        let ev_tx = self.ev_tx.clone();
        let rctx = Arc::clone(&self.repaint_ctx);
        stop.store(false, Ordering::SeqCst);
        let coords = coords;
        let batch_cfg = batch_cfg;

        self.worker_handle = Some(thread::spawn(move || {
            let _ = platform.focus_window_matching(&batch_cfg.window_regex);
            std::thread::sleep(Duration::from_millis(150));
            let engine = crate::map_batch_engine::MapBatchEngine {
                hypr: &platform,
                vinput: &platform,
                clipboard: clip.as_ref(),
                profile: &coords,
                cfg: &batch_cfg,
            };
            let start = std::time::Instant::now();
            let result = engine.run(&stop, |p| {
                if let Ok(mut st) = state.lock() {
                    st.rolls = p.total_rolls;
                    if batch_cfg.max_maps == 0 && p.cell_total > 0 {
                        st.active_craft_max_rolls = Some(p.cell_total * batch_cfg.max_rolls_per_map);
                    }
                    st.elapsed_s = start.elapsed().as_secs_f64();
                    st.rate = if st.elapsed_s > 0.05 {
                        p.total_rolls as f64 / st.elapsed_s
                    } else {
                        0.0
                    };
                    st.status_msg = p.message;
                    if !p.current_item_name.is_empty() {
                        st.active_craft_item_name = p.current_item_name;
                    }
                    if !p.current_mod_lines.is_empty() {
                        st.mod_lines = p.current_mod_lines;
                    }
                    if !p.spent_summary.is_empty() {
                        st.spent_summary = p.spent_summary;
                    }
                    st.status_tone = if st.status_msg.contains("BAD") || st.status_msg.contains("error") { UiTone::Warning } else { UiTone::Secondary };
                }
                if let Ok(g) = rctx.lock() { if let Some(ref c) = *g { c.request_repaint(); } }
            });
            if let Ok(mut st) = state.lock() {
                st.phase = GuiPhase::Idle;
                st.status_msg = result.message;
                st.status_tone = if result.stopped {
                    UiTone::Warning
                } else if result.errors > 0 || result.maps_bad > 0 {
                    UiTone::Warning
                } else {
                    UiTone::Secondary
                };
                st.elapsed_s = start.elapsed().as_secs_f64();
            }
            let _ = ev_tx.send(GuiEvent::RestoreIdleHotkeys);
            if let Ok(g) = rctx.lock() { if let Some(ref c) = *g { c.request_repaint(); } }
        }));
    }

    pub fn start_workflow(&mut self, guide_id: &str) {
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

        let (guide_opt, done_set, coords_opt, cfg_snap, mod_db) = {
            let mut st = self.state.lock().unwrap();
            let db = st.ensure_mod_db();
            let g = st
                .guides_store
                .all_guides()
                .into_iter()
                .find(|g| g.id == guide_id);
            let done = st
                .guides_store
                .completed_steps
                .get(guide_id)
                .cloned()
                .unwrap_or_default();
            (
                g,
                done,
                st.coords.clone(),
                st.cfg.clone(),
                db,
            )
        };

        let Some(guide) = guide_opt else {
            return;
        };
        let Some(profile) = coords_opt else {
            let mut st = self.state.lock().unwrap();
            st.status_msg = "Point at your inventory item(s) and calibrate orbs first".into();
            st.status_tone = UiTone::Warning;
            return;
        };
        if guide.needs_donor_item() && profile.donor_item_pos.is_none() {
            let mut st = self.state.lock().unwrap();
            st.status_msg =
                "This craft merges two items — click 'Point Both Items (F9)' first".into();
            st.status_tone = UiTone::Warning;
            return;
        }

        let steps = guide.to_workflow_steps();
        let mut wf_cfg = WorkflowConfig::new(
            guide.id.clone(),
            guide.title.clone(),
            steps.clone(),
            done_set.clone(),
            profile,
        );
        wf_cfg.mod_db = Some(mod_db);
        wf_cfg.max_rolls_per_step = cfg_snap.max_rolls;
        wf_cfg.post_click_delay_ms = cfg_snap.delay_ms;
        wf_cfg.check_window = self.opts.check_window;
        wf_cfg.window_regex = self.opts.window_regex.clone();
        wf_cfg.shift_click = cfg_snap.shift_click;
        wf_cfg.verify_orb_before_pickup = true;
        wf_cfg.wait_on_insufficient_currency = cfg_snap.wait_on_insufficient_currency;
        wf_cfg.confirm_irreversible = cfg_snap.confirm_irreversible;
        wf_cfg.run_log_path = Some(default_config_dir().join("runs.jsonl"));

        let initial_live = WorkflowLiveState::new(
            guide.id.clone(),
            guide.title.clone(),
            &steps,
            &done_set,
            cfg_snap.shift_click,
        );

        let (cmd_tx, cmd_rx) = mpsc::channel::<WorkflowCommand>();
        if let Ok(mut g) = self.workflow_cmd_tx.lock() {
            *g = Some(cmd_tx);
        }

        {
            let mut st = self.state.lock().unwrap();
            st.phase = GuiPhase::Running;
            st.show_calibrate = false;
            st.compact_craft_view = true;
            st.workflow_live = Some(initial_live);
            st.status_msg = format!("Starting automated craft: {}", guide.title);
            st.status_tone = UiTone::Tertiary;
        }
        self.set_hotkeys("running");

        let state = Arc::clone(&self.state);
        let stop = Arc::clone(&self.worker_stop);
        let notifier = self.notifier.clone();
        let ev_tx = self.ev_tx.clone();
        let rctx = Arc::clone(&self.repaint_ctx);
        let gid = guide.id.clone();

        self.worker_handle = Some(thread::spawn(move || {
            let _ = platform.focus_window_matching(&wf_cfg.window_regex);
            let st_upd = Arc::clone(&state);
            let rc_upd = Arc::clone(&rctx);
            let st_done = Arc::clone(&state);
            let gid_done = gid.clone();
            let st_reset = Arc::clone(&state);
            let gid_reset = gid.clone();

            let engine = WorkflowEngine::new(wf_cfg, &platform, &platform, &*clip, &notifier)
                .with_on_update(move |live_snap| {
                    if let Ok(mut st) = st_upd.lock() {
                        st.workflow_live = Some(live_snap.clone());
                        st.rolls = live_snap.rolls;
                        st.elapsed_s = live_snap.elapsed_s;
                        st.status_msg = live_snap.status_msg.clone();
                        if live_snap.manual_prompt.is_some() {
                            st.phase = GuiPhase::WaitingUser;
                            st.status_tone = UiTone::Warning;
                        } else if live_snap.finished_status.is_none() {
                            st.phase = GuiPhase::Running;
                            st.status_tone = UiTone::Tertiary;
                        }
                    }
                    if let Ok(g) = rc_upd.lock()
                        && let Some(ref c) = *g
                    {
                        c.request_repaint();
                    }
                })
                .with_on_step_done(move |step_idx| {
                    if let Ok(mut st) = st_done.lock() {
                        let set = st
                            .guides_store
                            .completed_steps
                            .entry(gid_done.clone())
                            .or_default();
                        if set.insert(step_idx) {
                            let _ = save_guides_store(&st.guides_store, &st.guides_path);
                        }
                    }
                })
                .with_on_steps_reset(move |indices| {
                    if let Ok(mut st) = st_reset.lock() {
                        let mut changed = false;
                        if let Some(set) = st.guides_store.completed_steps.get_mut(&gid_reset) {
                            for idx in indices {
                                if set.remove(idx) {
                                    changed = true;
                                }
                            }
                            if set.is_empty() {
                                st.guides_store.completed_steps.remove(&gid_reset);
                            }
                        }
                        if changed {
                            let _ = save_guides_store(&st.guides_store, &st.guides_path);
                        }
                    }
                });

            let res = engine.run(&stop, &cmd_rx);
            if let Ok(mut st) = state.lock() {
                match res.status {
                    RunStatus::Hit | RunStatus::PreHit => {
                        st.phase = GuiPhase::Hit;
                        st.status_msg = res.message;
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
                    RunStatus::InsufficientCurrency => {
                        st.phase = GuiPhase::Error;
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

    /// Stop any active worker, clear completed progress for `pos_idx..` (`0` = full Start Over),
    /// persist the reset guide progress, and immediately restart the workflow.
    pub fn restart_workflow_from_pos(&mut self, guide_id: &str, pos_idx: usize) {
        self.stop_worker();
        {
            let mut st = self.state.lock().unwrap();
            if pos_idx == 0 {
                st.guides_store.reset_guide(guide_id);
            } else if let Some(guide) = st
                .guides_store
                .all_guides()
                .into_iter()
                .find(|g| g.id == guide_id)
            {
                let steps = guide.to_workflow_steps();
                if let Some(set) = st.guides_store.completed_steps.get_mut(guide_id) {
                    for s in steps.iter().skip(pos_idx) {
                        set.remove(&s.index);
                    }
                    if set.is_empty() {
                        st.guides_store.completed_steps.remove(guide_id);
                    }
                }
            }
            let _ = save_guides_store(&st.guides_store, &st.guides_path);
        }
        self.start_workflow(guide_id);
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

    pub fn apply_guide_step_action(&mut self, action: GuideStepAction) {
        let mut st = self.state.lock().unwrap();
        match action {
            GuideStepAction::OpenBuilder { spec, .. } => {
                let db = st.ensure_mod_db();
                let mut ui = BuilderUi::new(spec);
                ui.ensure_search(&db);
                st.cfg.active_tab = "recipes".into();
                let _ = save_presets_config(&st.cfg, &st.presets_path);
                st.builder = Some(ui);
                st.show_calibrate = false;
            }
            GuideStepAction::LoadQuickRoll {
                currency,
                regex,
                mode,
                include_fractured,
                ..
            } => {
                // The standalone Mods tab was removed; non-socket quick rolls land on Recipes.
                st.cfg.active_tab = if currency.is_socket() {
                    "sockets".into()
                } else {
                    "recipes".into()
                };
                st.cfg.currency = currency;
                st.cfg.active_regex = regex;
                st.cfg.mode = mode;
                st.cfg.include_fractured = include_fractured;
                let _ = save_presets_config(&st.cfg, &st.presets_path);
                st.status_msg = format!(
                    "Loaded from guide ({}) — ready for Test/F7",
                    currency.tab_label()
                );
                st.status_tone = UiTone::Secondary;
            }
        }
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
                st.status_msg = format!("Saved craft plan '{name}' — ready for Test/F7");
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
            st.status_msg = format!("Deleted craft plan '{}'", rec.name);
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

        // Footer: update status + build label
        {
            let (msg, action_label, can_install) = {
                let st = self.update_state.lock().unwrap();
                match &*st {
                    crate::updater::UpdateState::Checking => ("Checking for updates...".to_string(), None, false),
                    crate::updater::UpdateState::Available { version, can_auto_install, manual_reason, .. } => {
                        if *can_auto_install {
                            (format!("Update v{version} available"), Some("Download & Restart"), true)
                        } else {
                            (format!("Update v{version} available ({})", manual_reason.clone().unwrap_or_else(|| "manual".into())), Some("Open Release"), false)
                        }
                    }
                    crate::updater::UpdateState::Downloading { version } => (format!("Downloading update v{version}..."), None, false),
                    crate::updater::UpdateState::ReadyToRestart { version, .. } => (format!("Update v{version} ready - restarting..."), None, false),
                    crate::updater::UpdateState::Error { message, .. } => (format!("Update check failed: {message}"), Some("Retry"), false),
                    _ => (String::new(), None, false),
                }
            };
            egui::TopBottomPanel::bottom("app_footer").show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if !msg.is_empty() {
                        ui.label(RichText::new(msg).small());
                        if let Some(label) = action_label {
                            if ui.small_button(label).clicked() {
                                if can_install {
                                    let _ = self.ev_tx.send(GuiEvent::InstallUpdate);
                                } else if label == "Retry" || label == "Open Release" {
                                    if label == "Open Release" {
                                        let url = {
                                            let st = self.update_state.lock().unwrap();
                                            match &*st { crate::updater::UpdateState::Available { notes_url, .. } => notes_url.clone(), _ => "https://github.com/gom3az/poe-craft/releases/latest".into() }
                                        };
                                        #[cfg(target_os = "windows")]
                                        { let _ = std::process::Command::new("cmd").args(["/C","start","", &url]).spawn(); }
                                        #[cfg(not(target_os = "windows"))]
                                        { let _ = std::process::Command::new("xdg-open").arg(&url).spawn(); }
                                    } else {
                                        let _ = self.ev_tx.send(GuiEvent::CheckForUpdates);
                                    }
                                }
                            }
                        }
                        if ui.small_button("Dismiss").clicked() {
                            *self.update_state.lock().unwrap() = crate::updater::UpdateState::Idle;
                        }
                        ui.separator();
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(RichText::new(crate::version::build_label()).small().color(Color32::GRAY));
                    });
                });
            });
        }

        // Periodic update check (16h), EE2-style.
        if self.opts.auto_updates {
            let cfg_enabled = self.state.lock().map(|s| s.cfg.auto_check_updates).unwrap_or(true);
            if cfg_enabled && !self.update_busy.load(Ordering::SeqCst) {
                let due = self.last_update_check.lock().ok().and_then(|t| *t)
                    .map(|t| t.elapsed() >= Duration::from_secs(16 * 60 * 60))
                    .unwrap_or(true);
                if due {
                    let state = self.update_state.lock().unwrap().clone();
                    let should = matches!(state, crate::updater::UpdateState::Idle | crate::updater::UpdateState::UpToDate { .. } | crate::updater::UpdateState::Error { .. });
                    if should { self.spawn_update_check(); }
                }
            }
        }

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
                    let (in_builder, phase, wf_setup_id, wf_live_id, waiting_cur, awaiting_confirm) = {
                        let st = self.state.lock().unwrap();
                        (
                            st.builder.is_some(),
                            st.phase,
                            st.workflow_setup_guide_id.clone(),
                            st.workflow_live.as_ref().map(|w| w.guide_id.clone()),
                            st.waiting_currency.is_some(),
                            st.workflow_live
                                .as_ref()
                                .and_then(|w| w.manual_prompt.as_ref())
                                .is_some_and(|p| p.awaiting_confirm),
                        )
                    };
                    if in_builder {
                        if let Ok(mut st) = self.state.lock()
                            && let Some(ref mut b) = st.builder
                        {
                            b.msg = "Save or Cancel craft plan builder before pressing F7".into();
                            b.is_error = false;
                        }
                    } else if phase == GuiPhase::WaitingUser {
                        if waiting_cur && wf_live_id.is_none() {
                            self.start_rolling();
                        } else if awaiting_confirm {
                            self.send_workflow_command(WorkflowCommand::Confirm);
                        } else {
                            self.send_workflow_command(WorkflowCommand::VerifyAndContinue);
                        }
                    } else if phase == GuiPhase::Running {
                        self.send_workflow_command(WorkflowCommand::Abort);
                        self.worker_stop.store(true, Ordering::SeqCst);
                    } else if let Some(gid) = wf_live_id {
                        self.start_workflow(&gid);
                    } else if let Some(gid) = wf_setup_id {
                        self.start_workflow(&gid);
                    } else {
                        self.start_rolling();
                    }
                }
                GuiEvent::PauseActive => {
                    self.stop_worker();
                    if let Ok(mut st) = self.state.lock()
                        && matches!(st.phase, GuiPhase::Running | GuiPhase::WaitingUser)
                    {
                        st.phase = GuiPhase::Paused;
                        st.status_msg = "Paused (F7)".into();
                        st.status_tone = UiTone::Warning;
                    }
                    self.set_hotkeys("idle");
                }
                GuiEvent::CheckForUpdates => {
                    self.spawn_update_check();
                }
                GuiEvent::InstallUpdate => {
                    self.spawn_update_install();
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

        let (has_builder, show_cal, has_wf_live, has_wf_setup, craft_session) = {
            let st = self.state.lock().unwrap();
            (
                st.builder.is_some(),
                st.show_calibrate || st.phase == GuiPhase::Cal,
                st.workflow_live.is_some(),
                st.workflow_setup_guide_id.is_some(),
                st.craft_session_open || st.phase == GuiPhase::Running,
            )
        };

        if has_builder {
            builder_view::draw_builder_view(self, ctx);
        } else if show_cal {
            craft_view::draw_calibrate_view(self, ctx);
        } else if has_wf_live {
            workflow_view::draw_workflow_active_view(self, ctx);
        } else if has_wf_setup {
            workflow_view::draw_workflow_setup_view(self, ctx);
        } else if craft_session {
            craft_view::draw_active_craft_view(self, ctx);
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

#[derive(Clone)]
struct ExternalDispatchCtx {
    state: Arc<Mutex<SharedUiState>>,
    ev_tx: Sender<GuiEvent>,
    repaint_ctx: Arc<Mutex<Option<egui::Context>>>,
    ipc_stop: Arc<AtomicBool>,
    worker_stop: Arc<AtomicBool>,
    workflow_cmd_tx: Arc<Mutex<Option<Sender<WorkflowCommand>>>>,
    last_pause_at: Arc<Mutex<Option<Instant>>>,
}

const F7_POST_PAUSE_DEBOUNCE: Duration = Duration::from_millis(350);

/// Dispatch an external event arriving from the IPC socket, tray icon, or global hotkey.
///
/// On Wayland/Hyprland, moving a window to a hidden special workspace (or covering it behind a
/// fullscreen game) pauses `wl_surface::frame` callbacks so `eframe::App::update()` may not wake
/// up promptly. Handling `F7` pause, `WaitingUser` verify, Hyprland visibility, and `Quit`
/// directly on the caller thread guarantees instant, occlusion-proof response without race-restarts.
fn dispatch_external_event(ev: GuiEvent, dctx: &ExternalDispatchCtx) {
    let forwarded = match ev {
        GuiEvent::ToggleVisible => {
            #[cfg(target_os = "linux")]
            let cur_visible = hypr_query_visible_now()
                .unwrap_or_else(|| dctx.state.lock().map(|s| s.visible).unwrap_or(true));
            #[cfg(not(target_os = "linux"))]
            let cur_visible = dctx.state.lock().map(|s| s.visible).unwrap_or(true);

            let target = !cur_visible;
            if let Ok(mut st) = dctx.state.lock() {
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
            if let Ok(mut st) = dctx.state.lock() {
                st.visible = true;
            }
            #[cfg(target_os = "linux")]
            let _ = hypr_apply_visibility_now(true);
            GuiEvent::ShowWindow
        }
        GuiEvent::HideWindow => {
            if let Ok(mut st) = dctx.state.lock() {
                st.visible = false;
            }
            #[cfg(target_os = "linux")]
            let _ = hypr_apply_visibility_now(false);
            GuiEvent::HideWindow
        }
        GuiEvent::GlobalToggleF7 => {
            let phase = dctx.state.lock().map(|s| s.phase).unwrap_or(GuiPhase::Idle);

            if phase == GuiPhase::Running {
                // Stop the worker IMMEDIATELY on the hotkey thread (zero wait for Wayland frame
                // callbacks or Hyprland IPC!), and emit `PauseActive` instead of `GlobalToggleF7`
                // so `App::update()` can never mistake the just-paused state for a resume request.
                dctx.worker_stop.store(true, Ordering::SeqCst);
                if let Ok(g) = dctx.workflow_cmd_tx.lock()
                    && let Some(ref tx) = *g
                {
                    let _ = tx.send(WorkflowCommand::Abort);
                }
                if let Ok(mut lp) = dctx.last_pause_at.lock() {
                    *lp = Some(Instant::now());
                }
                if let Ok(mut st) = dctx.state.lock() {
                    st.status_msg = "Pausing (F7)...".into();
                    st.status_tone = UiTone::Warning;
                }
                #[cfg(target_os = "linux")]
                if hypr_query_visible_now() == Some(false) {
                    if let Ok(mut st) = dctx.state.lock() {
                        st.visible = true;
                    }
                    let _ = hypr_apply_visibility_now(true);
                }
                GuiEvent::PauseActive
            } else if phase == GuiPhase::WaitingUser {
                // If a Guide workflow is waiting on ManualWait/Restock, wake it immediately even
                // when occluded by PoE. Otherwise (direct Mods/Sockets/Recipes restock wait),
                // forward GlobalToggleF7 so App::update() resumes start_rolling().
                let sent_wf = if let Ok(g) = dctx.workflow_cmd_tx.lock()
                    && let Some(ref tx) = *g
                {
                    tx.send(WorkflowCommand::VerifyAndContinue).is_ok()
                } else {
                    false
                };
                if sent_wf {
                    if let Ok(g) = dctx.repaint_ctx.lock()
                        && let Some(ref ctx) = *g
                    {
                        ctx.request_repaint();
                    }
                    return;
                }
                #[cfg(target_os = "linux")]
                if hypr_query_visible_now() == Some(false) {
                    if let Ok(mut st) = dctx.state.lock() {
                        st.visible = true;
                    }
                    let _ = hypr_apply_visibility_now(true);
                }
                GuiEvent::GlobalToggleF7
            } else {
                // Suppress accidental double-tap / key-repeat right after pausing.
                if let Ok(lp) = dctx.last_pause_at.lock()
                    && lp.is_some_and(|t| t.elapsed() < F7_POST_PAUSE_DEBOUNCE)
                {
                    return;
                }
                #[cfg(target_os = "linux")]
                if hypr_query_visible_now() == Some(false) {
                    if let Ok(mut st) = dctx.state.lock() {
                        st.visible = true;
                    }
                    let _ = hypr_apply_visibility_now(true);
                }
                GuiEvent::GlobalToggleF7
            }
        }
        GuiEvent::Quit => {
            dctx.ipc_stop.store(true, Ordering::SeqCst);
            let _ = dctx.ev_tx.send(GuiEvent::Quit);
            if let Ok(g) = dctx.repaint_ctx.lock()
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

    let _ = dctx.ev_tx.send(forwarded);
    if let Ok(g) = dctx.repaint_ctx.lock()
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
            "hl = hl or require('hl') \
             if hl and hl.window_rule then \
             pcall(function() if _G._poe_craft_gui_rule then _G._poe_craft_gui_rule:drop() end end) \
             _G._poe_craft_gui_rule = hl.window_rule({{ \
               name = \"{GUI_APP_ID}\", \
               match = {{ class = \"^{GUI_APP_ID}$\" }}, \
               float = true, \
               move = {{ {}, {} }}, \
               pin = true \
             }}) \
             end",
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
        .with_min_inner_size([360.0, 130.0])
        .with_resizable(true)
        .with_decorations(false)
        .with_always_on_top()
        .with_visible(!opts.start_hidden)
        .with_icon(Arc::new(icon));

    let native_options = eframe::NativeOptions {
        viewport,
        persistence_path: None,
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
            .wrap_mode(egui::TextWrapMode::Extend)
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
        .wrap_mode(egui::TextWrapMode::Extend)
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
///
/// Painted directly via `allocate_exact_size` (rather than an inner `egui::Frame`)
/// so `ui.horizontal_wrapped` measures the pill's full single-line width and moves
/// the whole pill onto the next row instead of squashing its text into a narrow column.
pub fn micro_pill(ui: &mut egui::Ui, text: &str, color: Color32, strong: bool) -> egui::Response {
    let mut rt = RichText::new(text).color(color).size(10.0);
    if strong {
        rt = rt.strong();
    }
    let pad_x = 5.0;
    let pad_y = 2.0;
    // Measure against the full row width (`max_rect.width()`), NOT `available_width()`
    // (which is only the tiny leftover space on the current wrapped line).
    let max_pill_w = ui.max_rect().width().max(40.0);
    let max_text_w = (max_pill_w - pad_x * 2.0).max(20.0);
    let galley = egui::WidgetText::from(rt).into_galley(
        ui,
        Some(egui::TextWrapMode::Wrap),
        max_text_w,
        egui::TextStyle::Body,
    );
    let w = (galley.size().x + pad_x * 2.0).ceil();
    let h = (galley.size().y + pad_y * 2.0).ceil().max(17.0);
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, h), egui::Sense::hover());
    if ui.is_rect_visible(rect) {
        let fill = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 24);
        let stroke = Stroke::new(
            1.0,
            Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 88),
        );
        ui.painter().rect(
            rect.shrink(0.5),
            CornerRadius::same(3),
            fill,
            stroke,
            egui::StrokeKind::Inside,
        );
        let text_pos = egui::pos2(rect.min.x + pad_x, rect.center().y - galley.size().y * 0.5);
        ui.painter().galley(text_pos, galley, color);
    }
    resp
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
            guides_path: PathBuf::from("/tmp/poe-craft-test-guides.json"),
            guides_store: GuidesStore::default(),
            guide_search: String::new(),
            guide_category: None,
            active_guide_id: None,
            guide_editor: None,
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
            map_mod_search: String::new(),
            map_mod_kind: "all".to_string(),
            craft_session_open: false,
            compact_craft_view: false,
            active_craft_title: String::new(),
            active_craft_goal: String::new(),
            active_craft_item_name: String::new(),
            active_craft_max_rolls: None,
            show_calibrate: false,
            visible: true,
            workflow_setup_guide_id: None,
            workflow_live: None,
            recipe_target_slot: ItemSlot::Target,
            custom_tab_buf: String::new(),
            waiting_currency: None,
            trade_leagues: vec!["Standard".into(), "Hardcore".into()],
            guide_trade_base: None,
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
            workflow_cmd_tx: Arc::new(Mutex::new(None)),
            last_pause_at: Arc::new(Mutex::new(None)),
            hotkey_guard: None,
            hotkey_mode: "idle".into(),
            tray: None,
            last_tray_sig: None,
            last_window_mode: u8::MAX,
            saved_normal_size: GUI_NORMAL_SIZE,
            style_applied: false,
            ipc_stop: Arc::new(AtomicBool::new(false)),
            update_state: Arc::new(Mutex::new(crate::updater::UpdateState::Idle)),
            update_busy: Arc::new(AtomicBool::new(false)),
            last_update_check: Arc::new(Mutex::new(None)),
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
        let _ = ctx.run(input.clone(), |ctx| {
            craft_view::draw_calibrate_view(&mut app, ctx);
        });

        // 4. Guides tab: List, Detail, Editor, and one-click Builder handoff
        {
            let mut st = app.state.lock().unwrap();
            st.cfg.active_tab = "guides".into();
        }
        let _ = ctx.run(input.clone(), |ctx| {
            craft_view::draw_main_view(&mut app, ctx);
        });
        {
            let mut st = app.state.lock().unwrap();
            st.active_guide_id = Some("guide_tailwind_onslaught_boots".into());
        }
        let _ = ctx.run(input.clone(), |ctx| {
            craft_view::draw_main_view(&mut app, ctx);
        });
        {
            let mut st = app.state.lock().unwrap();
            st.guide_editor = Some(guides_view::GuideEditorState::new_blank());
        }
        let _ = ctx.run(input.clone(), |ctx| {
            craft_view::draw_main_view(&mut app, ctx);
        });

        // Workflow Setup & Active Workflow (with ManualWait prompt) headless render checks
        {
            let mut st = app.state.lock().unwrap();
            st.guide_editor = None;
            st.workflow_setup_guide_id = Some("guide_tailwind_onslaught_boots".into());
        }
        let _ = ctx.run(input.clone(), |ctx| {
            workflow_view::draw_workflow_setup_view(&mut app, ctx);
        });
        // Narrow viewport (380x480) check to guarantee Section 2 never clips/panics at small widths
        let narrow_input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(380.0, 480.0),
            )),
            ..Default::default()
        };
        let _ = ctx.run(narrow_input, |ctx| {
            workflow_view::draw_workflow_setup_view(&mut app, ctx);
        });
        {
            let guide = crate::guides::builtin_guides()
                .into_iter()
                .find(|g| g.id == "guide_tailwind_onslaught_boots")
                .unwrap();
            let mut live = WorkflowLiveState::new(
                guide.id.clone(),
                guide.title.clone(),
                &guide.to_workflow_steps(),
                &std::collections::BTreeSet::new(),
                true,
            );
            live.manual_prompt = Some(crate::workflow::ManualWaitPrompt {
                step_idx: 5,
                title: "Guarantee Elusive".into(),
                kind: crate::workflow::ManualStepKind::Harvest,
                slot: ItemSlot::Target,
                detail: "Craft Suffixes Cannot Be Changed -> Harvest Reforge Critical".into(),
                tip: Some("Lock suffixes first!".into()),
                checklist: vec!["Mod: Elusive on Critical Strike".into()],
                last_report: None,
                last_error: Some("Missing: Elusive on Critical Strike".into()),
                fallback_reason: None,
                awaiting_confirm: false,
            });
            let mut st = app.state.lock().unwrap();
            st.phase = GuiPhase::WaitingUser;
            st.workflow_live = Some(live);
        }
        let _ = ctx.run(input, |ctx| {
            workflow_view::draw_workflow_active_view(&mut app, ctx);
        });

        // One-click handoff into Visual Recipe Builder
        let first_action = crate::guides::builtin_guides()[0]
            .steps
            .iter()
            .find_map(|s| s.action.clone())
            .expect("first guide has builder action");
        app.apply_guide_step_action(first_action);
        assert!(app.state.lock().unwrap().builder.is_some());
        assert_eq!(app.state.lock().unwrap().active_tab(), "recipes");
    }

    #[test]
    fn micro_pill_and_buttons_wrap_without_squashing_in_narrow_width() {
        let ctx = egui::Context::default();
        let narrow = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(360.0, 480.0),
            )),
            ..Default::default()
        };
        let labels = [
            "✓ Alt [General]",
            "✓ Aug [General]",
            "✓ Scour [General]",
            "✓ Alch [General]",
            "✓ Trans [General]",
            "! Hunter Ex [Atlas]",
            "! Redeemer Ex [Atlas]",
            "! Awakener [Atlas]",
        ];
        let mut pill_rects: Vec<egui::Rect> = Vec::new();
        let mut btn_rects: Vec<egui::Rect> = Vec::new();
        let mut container_right = 0.0_f32;

        // Run two frames so egui layout converges completely.
        for _ in 0..2 {
            pill_rects.clear();
            btn_rects.clear();
            let _ = ctx.run(narrow.clone(), |ctx| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE.inner_margin(egui::Margin::symmetric(12, 10)))
                    .show(ctx, |ui| {
                        egui::ScrollArea::vertical()
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                egui::Frame::NONE
                                    .inner_margin(egui::Margin {
                                        left: 13,
                                        right: 10,
                                        top: 8,
                                        bottom: 8,
                                    })
                                    .show(ui, |ui| {
                                        ui.set_min_width(ui.available_width());
                                        container_right = ui.max_rect().right();
                                        ui.horizontal_wrapped(|ui| {
                                            ui.spacing_mut().item_spacing = egui::vec2(6.0, 4.0);
                                            btn_rects.push(
                                                primary_button(
                                                    ui,
                                                    "Calibrate 3 Missing",
                                                    Color32::YELLOW,
                                                )
                                                .rect,
                                            );
                                            btn_rects.push(
                                                neutral_button(
                                                    ui,
                                                    "Stash Tabs / Calibrate",
                                                    Color32::WHITE,
                                                )
                                                .rect,
                                            );
                                            btn_rects.push(
                                                badge_button(
                                                    ui,
                                                    "Calibrate General/Atlas/League (F9)",
                                                    Color32::LIGHT_BLUE,
                                                    true,
                                                )
                                                .rect,
                                            );
                                        });
                                        ui.horizontal_wrapped(|ui| {
                                            ui.spacing_mut().item_spacing = egui::vec2(5.0, 4.0);
                                            for lbl in &labels {
                                                pill_rects.push(
                                                    micro_pill(ui, lbl, Color32::GREEN, false).rect,
                                                );
                                            }
                                        });
                                    });
                            });
                    });
            });
        }

        // Every pill must stay single-line (not squashed into tall narrow columns)
        // and stay inside the card's right edge.
        let mut pill_rows = std::collections::BTreeSet::new();
        for (lbl, r) in labels.iter().zip(pill_rects.iter()) {
            assert!(
                r.height() <= 20.0,
                "pill `{lbl}` was squashed vertically: rect={r:?}"
            );
            assert!(
                r.right() <= container_right + 2.0,
                "pill `{lbl}` overflowed container right ({container_right}): rect={r:?}"
            );
            pill_rows.insert(r.min.y.round() as i32);
        }
        assert!(
            pill_rows.len() >= 2,
            "expected pills to wrap across multiple rows at 360px width, got rows={pill_rows:?}, rects={pill_rects:?}"
        );

        // Buttons must also stay single-line and wrap cleanly instead of squashing.
        let mut btn_rows = std::collections::BTreeSet::new();
        for (i, r) in btn_rects.iter().enumerate() {
            assert!(
                r.height() <= 26.0,
                "button #{i} was squashed vertically: rect={r:?}"
            );
            assert!(
                r.right() <= container_right + 2.0,
                "button #{i} overflowed container right ({container_right}): rect={r:?}"
            );
            btn_rows.insert(r.min.y.round() as i32);
        }
        assert!(
            btn_rows.len() >= 2,
            "expected buttons to wrap across multiple rows at 360px width, got rows={btn_rows:?}, rects={btn_rects:?}"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn hypr_lua_bind_opts_include_ignore_mods_and_submap_universal() {
        let consuming = crate::hypr::format_lua_bind_opts(false);
        assert!(consuming.contains("ignore_mods = true"));
        assert!(consuming.contains("dont_inhibit = true"));
        assert!(consuming.contains("submap_universal = true"));
        assert!(!consuming.contains("non_consuming = true"));

        let passthrough = crate::hypr::format_lua_bind_opts(true);
        assert!(passthrough.contains("non_consuming = true"));
        assert!(passthrough.contains("ignore_mods = true"));
        assert!(passthrough.contains("dont_inhibit = true"));
        assert!(passthrough.contains("submap_universal = true"));
    }

    #[test]
    fn dispatch_f7_while_running_sets_worker_stop_immediately_and_emits_pause_active() {
        let app = dummy_app();
        let (wf_tx, wf_rx) = mpsc::channel::<WorkflowCommand>();
        *app.workflow_cmd_tx.lock().unwrap() = Some(wf_tx);
        app.state.lock().unwrap().phase = GuiPhase::Running;

        let dctx = ExternalDispatchCtx {
            state: Arc::clone(&app.state),
            ev_tx: app.ev_tx.clone(),
            repaint_ctx: Arc::clone(&app.repaint_ctx),
            ipc_stop: Arc::clone(&app.ipc_stop),
            worker_stop: Arc::clone(&app.worker_stop),
            workflow_cmd_tx: Arc::clone(&app.workflow_cmd_tx),
            last_pause_at: Arc::clone(&app.last_pause_at),
        };

        // Press F7 while running -> must set worker_stop IMMEDIATELY on caller thread,
        // send WorkflowCommand::Abort, and emit PauseActive (NOT GlobalToggleF7).
        dispatch_external_event(GuiEvent::GlobalToggleF7, &dctx);
        assert!(app.worker_stop.load(Ordering::SeqCst));
        assert!(matches!(wf_rx.try_recv(), Ok(WorkflowCommand::Abort)));
        assert_eq!(app.ev_rx.try_recv().ok(), Some(GuiEvent::PauseActive));

        // Simulate worker exiting to Paused immediately after stop, followed by an accidental
        // double-tap / key-repeat F7 within the 350ms debounce window -> must be ignored!
        app.state.lock().unwrap().phase = GuiPhase::Paused;
        dispatch_external_event(GuiEvent::GlobalToggleF7, &dctx);
        assert!(app.ev_rx.try_recv().is_err());
    }

    #[test]
    fn dispatch_f7_while_waiting_user_sends_verify_immediately() {
        let app = dummy_app();
        let (wf_tx, wf_rx) = mpsc::channel::<WorkflowCommand>();
        *app.workflow_cmd_tx.lock().unwrap() = Some(wf_tx);
        app.state.lock().unwrap().phase = GuiPhase::WaitingUser;

        let dctx = ExternalDispatchCtx {
            state: Arc::clone(&app.state),
            ev_tx: app.ev_tx.clone(),
            repaint_ctx: Arc::clone(&app.repaint_ctx),
            ipc_stop: Arc::clone(&app.ipc_stop),
            worker_stop: Arc::clone(&app.worker_stop),
            workflow_cmd_tx: Arc::clone(&app.workflow_cmd_tx),
            last_pause_at: Arc::clone(&app.last_pause_at),
        };

        dispatch_external_event(GuiEvent::GlobalToggleF7, &dctx);
        assert!(matches!(
            wf_rx.try_recv(),
            Ok(WorkflowCommand::VerifyAndContinue)
        ));
        // Must NOT queue a duplicate GlobalToggleF7 into ev_rx.
        assert!(app.ev_rx.try_recv().is_err());

        // When WaitingUser is for a direct Mods/Sockets/Recipes restock wait (workflow_cmd_tx is None),
        // F7 must forward GlobalToggleF7 so App::update() resumes start_rolling().
        *app.workflow_cmd_tx.lock().unwrap() = None;
        app.state.lock().unwrap().waiting_currency =
            Some(("Orb of Alteration".into(), "Empty slot".into()));
        dispatch_external_event(GuiEvent::GlobalToggleF7, &dctx);
        assert_eq!(app.ev_rx.try_recv().ok(), Some(GuiEvent::GlobalToggleF7));
    }

    #[test]
    fn headless_render_active_craft_restock_wait_card() {
        let mut app = dummy_app();
        let ctx = egui::Context::default();
        app.apply_theme(&ctx);
        {
            let mut st = app.state.lock().unwrap();
            st.phase = GuiPhase::WaitingUser;
            st.craft_session_open = true;
            st.active_craft_title = "Alt (mods)".into();
            st.active_craft_goal = "^y|^y".into();
            st.waiting_currency = Some((
                "Orb of Alteration".into(),
                "Insufficient currency: expected Orb of Alteration at (120, 200), found empty slot"
                    .into(),
            ));
        }
        let narrow = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(380.0, 480.0),
            )),
            ..Default::default()
        };
        let _ = ctx.run(narrow, |ctx| {
            craft_view::draw_active_craft_view(&mut app, ctx);
        });
    }

    #[test]
    fn headless_render_compact_craft_and_workflow_views() {
        let mut app = dummy_app();
        let ctx = egui::Context::default();
        app.apply_theme(&ctx);
        {
            let mut st = app.state.lock().unwrap();
            st.phase = GuiPhase::Running;
            st.craft_session_open = true;
            st.compact_craft_view = true;
            st.active_craft_title = "Map Batch (Inventory)".into();
            st.active_craft_item_name = "Mystic Stone Map (Tier 16)".into();
            st.rolls = 12;
            st.active_craft_max_rolls = Some(100);
            st.rate = 3.4;
            st.spent_summary = "12c · 2ex".into();
            st.status_msg = "Inv 3/20: rolling...".into();
        }
        let compact_rect = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(GUI_COMPACT_SIZE[0], GUI_COMPACT_SIZE[1]),
            )),
            ..Default::default()
        };
        let _ = ctx.run(compact_rect.clone(), |ctx| {
            craft_view::draw_active_craft_view(&mut app, ctx);
        });

        {
            let mut st = app.state.lock().unwrap();
            st.craft_session_open = false;
            st.phase = GuiPhase::WaitingUser;
            st.workflow_live = Some(WorkflowLiveState {
                guide_id: "g1".into(),
                guide_title: "Tailwind Boots".into(),
                steps: vec![crate::workflow::WorkflowStepSummary {
                    index: 0,
                    title: "Roll Tailwind".into(),
                    badge: "Alt".into(),
                    status: crate::workflow::WorkflowStepStatus::WaitingForUser,
                }],
                current_step_idx: Some(0),
                active_slot: crate::workflow::ItemSlot::Target,
                active_tab_label: None,
                shift_click_enabled: true,
                rolls: 42,
                rate: 3.5,
                elapsed_s: 12.0,
                spent: std::collections::BTreeMap::from([("alt".into(), 42)]),
                item_name: "Two-Toned Boots".into(),
                mod_lines: Vec::new(),
                status_msg: "Waiting for user".into(),
                manual_prompt: None,
                finished_status: None,
                donor_roll_pos: None,
                target_roll_pos: None,
            });
        }
        let _ = ctx.run(compact_rect, |ctx| {
            workflow_view::draw_workflow_active_view(&mut app, ctx);
        });
    }
}
