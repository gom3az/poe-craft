//! Cross-platform system tray icon:
//! - Linux: pure-Rust freedesktop StatusNotifierItem + DBusMenu (`zbus`)
//! - Windows: native Win32 taskbar tray (`tray-icon`)

#[cfg(target_os = "linux")]
use std::collections::HashMap;
use std::sync::mpsc::Sender;
#[cfg(target_os = "linux")]
use std::sync::{Arc, Mutex};
#[cfg(target_os = "linux")]
use std::thread;
#[cfg(target_os = "linux")]
use std::time::Duration;

use serde::{Deserialize, Serialize};
#[cfg(target_os = "linux")]
use zbus::blocking::Connection;
#[cfg(target_os = "linux")]
use zbus::interface;
#[cfg(target_os = "linux")]
use zbus::object_server::SignalEmitter;
#[cfg(target_os = "linux")]
use zbus::zvariant::{OwnedObjectPath, OwnedValue, StructureBuilder, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CraftTrayStatus {
    #[default]
    Idle,
    Armed,
    Running,
    Hit,
    Error,
}

impl CraftTrayStatus {
    pub fn sni_status(self) -> &'static str {
        match self {
            Self::Hit => "NeedsAttention",
            _ => "Active",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Idle => "Idle",
            Self::Armed => "Armed (F7)",
            Self::Running => "Crafting...",
            Self::Hit => "HIT!",
            Self::Error => "Stopped",
        }
    }
}

#[derive(Debug, Clone)]
pub struct TraySnapshot {
    pub hud_visible: bool,
    pub hud_alive: bool,
    pub craft_status: CraftTrayStatus,
    pub summary: String,
    pub rolls: usize,
    pub revision: u32,
}

impl Default for TraySnapshot {
    fn default() -> Self {
        Self {
            hud_visible: true,
            hud_alive: false,
            craft_status: CraftTrayStatus::Idle,
            summary: "Ready".into(),
            rolls: 0,
            revision: 1,
        }
    }
}

#[derive(Debug, Clone)]
pub enum TrayAction {
    ToggleHud,
    TriggerF7,
    CheckUpdates,
    Quit,
}

type Rgb = (u8, u8, u8);
type Pixmap = (i32, i32, Vec<u8>);
#[cfg(target_os = "linux")]
type ToolTip = (String, Vec<Pixmap>, String, String);
#[cfg(target_os = "linux")]
type MenuTuple = (i32, HashMap<String, OwnedValue>, Vec<OwnedValue>);

/// Render a crisp 24x24 anti-aliased PoE crafting orb icon in big-endian ARGB32
/// format as required by `org.kde.StatusNotifierItem.IconPixmap`.
pub fn render_orb_pixmap(status: CraftTrayStatus, hud_visible: bool) -> Pixmap {
    const SIZE: i32 = 24;
    let mut data = vec![0u8; (SIZE * SIZE * 4) as usize];

    let (ring_rgb, core_rgb, glow_rgb): (Rgb, Rgb, Rgb) = match status {
        CraftTrayStatus::Idle if hud_visible => ((52, 211, 153), (245, 176, 65), (255, 245, 220)),
        CraftTrayStatus::Idle => ((127, 138, 154), (196, 148, 72), (235, 224, 198)),
        CraftTrayStatus::Armed => ((245, 176, 65), (251, 191, 36), (255, 248, 225)),
        CraftTrayStatus::Running => ((94, 194, 198), (52, 211, 153), (225, 252, 248)),
        CraftTrayStatus::Hit => ((74, 222, 128), (52, 211, 153), (235, 255, 242)),
        CraftTrayStatus::Error => ((239, 107, 115), (214, 78, 88), (255, 225, 228)),
    };

    let center = (SIZE as f32 - 1.0) * 0.5;
    let outer_r = 10.6_f32;
    let inner_r = 7.4_f32;
    let gem_r = 4.6_f32;

    for y in 0..SIZE {
        for x in 0..SIZE {
            let dx = x as f32 - center;
            let dy = y as f32 - center;
            let dist = (dx * dx + dy * dy).sqrt();
            let idx = ((y * SIZE + x) * 4) as usize;

            if dist > outer_r + 0.8 {
                continue;
            }

            // Anti-aliased outer alpha
            let edge_alpha = ((outer_r + 0.6 - dist) / 1.2).clamp(0.0, 1.0);
            let a = (edge_alpha * 255.0).round() as u8;

            let (r, g, b) = if dist > inner_r {
                // Metallic outer crafting ring with subtle top-left highlight
                let shade = (1.0 - (dx + dy) / (2.4 * outer_r)).clamp(0.65, 1.18);
                (
                    (ring_rgb.0 as f32 * shade).clamp(0.0, 255.0) as u8,
                    (ring_rgb.1 as f32 * shade).clamp(0.0, 255.0) as u8,
                    (ring_rgb.2 as f32 * shade).clamp(0.0, 255.0) as u8,
                )
            } else if dist > gem_r {
                // Dark recessed channel between ring and center orb
                (30, 30, 46)
            } else {
                // Glowing faceted center orb
                let hx = dx + 1.4;
                let hy = dy + 1.4;
                let hdist = (hx * hx + hy * hy).sqrt();
                let t = (1.0 - hdist / (gem_r * 1.4)).clamp(0.0, 1.0);
                (
                    (core_rgb.0 as f32 * (1.0 - t) + glow_rgb.0 as f32 * t) as u8,
                    (core_rgb.1 as f32 * (1.0 - t) + glow_rgb.1 as f32 * t) as u8,
                    (core_rgb.2 as f32 * (1.0 - t) + glow_rgb.2 as f32 * t) as u8,
                )
            };

            // Big-endian ARGB32: A, R, G, B
            data[idx] = a;
            data[idx + 1] = r;
            data[idx + 2] = g;
            data[idx + 3] = b;
        }
    }

    // Small active dot in bottom-right when HUD is minimized (subtle tray indicator)
    if !hud_visible && status == CraftTrayStatus::Idle {
        for y in 16..22 {
            for x in 16..22 {
                let dx = x as f32 - 18.5;
                let dy = y as f32 - 18.5;
                let d = (dx * dx + dy * dy).sqrt();
                if d <= 2.4 {
                    let idx = ((y * SIZE + x) * 4) as usize;
                    data[idx] = 255;
                    data[idx + 1] = 49;
                    data[idx + 2] = 50;
                    data[idx + 3] = 68;
                }
            }
        }
    }

    (SIZE, SIZE, data)
}

/// Convert the 24x24 orb icon into standard RGBA8 byte order (for `egui` window icon & Win32 tray).
pub fn render_orb_rgba(status: CraftTrayStatus, hud_visible: bool) -> (u32, u32, Vec<u8>) {
    let (w, h, argb) = render_orb_pixmap(status, hud_visible);
    let mut rgba = Vec::with_capacity(argb.len());
    for px in argb.chunks_exact(4) {
        rgba.push(px[1]);
        rgba.push(px[2]);
        rgba.push(px[3]);
        rgba.push(px[0]);
    }
    (w as u32, h as u32, rgba)
}

#[cfg(target_os = "linux")]
mod linux_tray {
    use super::*;

    struct StatusNotifierItem {
        state: Arc<Mutex<TraySnapshot>>,
        tx: Sender<TrayAction>,
    }

    #[interface(name = "org.kde.StatusNotifierItem")]
    impl StatusNotifierItem {
        #[zbus(property)]
        fn category(&self) -> String {
            "ApplicationStatus".into()
        }

        #[zbus(property)]
        fn id(&self) -> String {
            "poe-craft".into()
        }

        #[zbus(property)]
        fn title(&self) -> String {
            "PoE Craft".into()
        }

        #[zbus(property)]
        fn status(&self) -> String {
            self.state
                .lock()
                .map(|s| s.craft_status.sni_status().to_string())
                .unwrap_or_else(|_| "Active".into())
        }

        #[zbus(property)]
        fn window_id(&self) -> i32 {
            0
        }

        #[zbus(property)]
        fn icon_name(&self) -> String {
            // Leave empty so Waybar uses the dynamic status-colored ARGB32 IconPixmap.
            String::new()
        }

        #[zbus(property)]
        fn icon_theme_path(&self) -> String {
            String::new()
        }

        #[zbus(property)]
        fn icon_pixmap(&self) -> Vec<Pixmap> {
            let (st, vis) = self
                .state
                .lock()
                .map(|s| (s.craft_status, s.hud_visible))
                .unwrap_or((CraftTrayStatus::Idle, true));
            vec![render_orb_pixmap(st, vis)]
        }

        #[zbus(property)]
        fn overlay_icon_name(&self) -> String {
            String::new()
        }

        #[zbus(property)]
        fn overlay_icon_pixmap(&self) -> Vec<Pixmap> {
            Vec::new()
        }

        #[zbus(property)]
        fn attention_icon_name(&self) -> String {
            String::new()
        }

        #[zbus(property)]
        fn attention_icon_pixmap(&self) -> Vec<Pixmap> {
            vec![render_orb_pixmap(CraftTrayStatus::Hit, true)]
        }

        #[zbus(property)]
        fn attention_movie_name(&self) -> String {
            String::new()
        }

        #[zbus(property)]
        fn tool_tip(&self) -> ToolTip {
            let snap = self.state.lock().map(|s| s.clone()).unwrap_or_default();
            let vis_label = if snap.hud_visible {
                "HUD visible"
            } else {
                "Minimized to tray"
            };
            let desc = if snap.rolls > 0 {
                format!(
                    "{} ({} rolls) · {} · Click to toggle",
                    snap.craft_status.label(),
                    snap.rolls,
                    vis_label
                )
            } else if !snap.summary.is_empty() {
                format!("{} · {} · Click to toggle", snap.summary, vis_label)
            } else {
                format!("{} · Click to toggle", vis_label)
            };
            (String::new(), Vec::new(), "PoE Craft".into(), desc)
        }

        #[zbus(property)]
        fn item_is_menu(&self) -> bool {
            false
        }

        #[zbus(property)]
        fn menu(&self) -> OwnedObjectPath {
            OwnedObjectPath::try_from("/MenuBar").expect("valid object path")
        }

        fn context_menu(&self, _x: i32, _y: i32) {}

        fn activate(&self, _x: i32, _y: i32) {
            let _ = self.tx.send(TrayAction::ToggleHud);
        }

        fn secondary_activate(&self, _x: i32, _y: i32) {
            let _ = self.tx.send(TrayAction::TriggerF7);
        }

        fn scroll(&self, _delta: i32, _orientation: &str) {}

        #[zbus(signal)]
        async fn new_title(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;

        #[zbus(signal)]
        async fn new_icon(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;

        #[zbus(signal)]
        async fn new_attention_icon(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;

        #[zbus(signal)]
        async fn new_overlay_icon(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;

        #[zbus(signal)]
        async fn new_tool_tip(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;

        #[zbus(signal)]
        async fn new_status(emitter: &SignalEmitter<'_>, status: &str) -> zbus::Result<()>;
    }

    struct DBusMenu {
        state: Arc<Mutex<TraySnapshot>>,
        tx: Sender<TrayAction>,
    }

    fn str_val(s: &str) -> OwnedValue {
        OwnedValue::try_from(Value::from(s)).expect("string value")
    }

    fn bool_val(b: bool) -> OwnedValue {
        OwnedValue::from(b)
    }

    fn make_item_value(
        id: i32,
        props: HashMap<String, OwnedValue>,
        children: Vec<OwnedValue>,
    ) -> OwnedValue {
        let st = StructureBuilder::new()
            .add_field(id)
            .add_field(props)
            .add_field(children)
            .build()
            .expect("menu structure");
        OwnedValue::try_from(Value::Structure(st)).expect("owned menu value")
    }

    impl DBusMenu {
        fn item_props(&self, id: i32, snap: &TraySnapshot) -> HashMap<String, OwnedValue> {
            let mut p = HashMap::new();
            match id {
                0 => {
                    p.insert("children-display".into(), str_val("submenu"));
                }
                1 => {
                    let label = if snap.hud_visible {
                        "Minimize HUD to Tray"
                    } else {
                        "Show HUD"
                    };
                    p.insert("label".into(), str_val(label));
                    p.insert("enabled".into(), bool_val(true));
                    p.insert("visible".into(), bool_val(true));
                }
                2 => {
                    let label = if snap.craft_status == CraftTrayStatus::Running {
                        "Pause Crafting (F7)"
                    } else {
                        "Start Crafting (F7)"
                    };
                    p.insert("label".into(), str_val(label));
                    p.insert("enabled".into(), bool_val(snap.hud_alive));
                    p.insert("visible".into(), bool_val(true));
                }
                3 | 5 => {
                    p.insert("type".into(), str_val("separator"));
                    p.insert("visible".into(), bool_val(true));
                }
                4 => {
                    let text = if snap.rolls > 0 {
                        format!(
                            "Status: {} ({} rolls)",
                            snap.craft_status.label(),
                            snap.rolls
                        )
                    } else {
                        format!("Status: {}", snap.craft_status.label())
                    };
                    p.insert("label".into(), str_val(&text));
                    p.insert("enabled".into(), bool_val(false));
                    p.insert("visible".into(), bool_val(true));
                }
                6 => {
                    p.insert("label".into(), str_val("Check for Updates"));
                    p.insert("enabled".into(), bool_val(true));
                    p.insert("visible".into(), bool_val(true));
                }
                7 => {
                    p.insert("label".into(), str_val("Quit PoE Craft"));
                    p.insert("enabled".into(), bool_val(true));
                    p.insert("visible".into(), bool_val(true));
                }
                _ => {}
            }
            p
        }
    }

    #[interface(name = "com.canonical.dbusmenu")]
    impl DBusMenu {
        #[zbus(property)]
        fn version(&self) -> u32 {
            3
        }

        #[zbus(property)]
        fn text_direction(&self) -> String {
            "ltr".into()
        }

        #[zbus(property)]
        fn status(&self) -> String {
            "normal".into()
        }

        #[zbus(property)]
        fn icon_theme_path(&self) -> Vec<String> {
            Vec::new()
        }

        fn get_layout(
            &self,
            parent_id: i32,
            _recursion_depth: i32,
            _property_names: Vec<String>,
        ) -> (u32, MenuTuple) {
            let snap = self.state.lock().map(|s| s.clone()).unwrap_or_default();
            if parent_id == 0 {
                let children = [1, 2, 3, 4, 5, 6, 7]
                    .into_iter()
                    .map(|cid| make_item_value(cid, self.item_props(cid, &snap), Vec::new()))
                    .collect();
                (snap.revision, (0, self.item_props(0, &snap), children))
            } else {
                (
                    snap.revision,
                    (parent_id, self.item_props(parent_id, &snap), Vec::new()),
                )
            }
        }

        fn get_group_properties(
            &self,
            ids: Vec<i32>,
            _property_names: Vec<String>,
        ) -> Vec<(i32, HashMap<String, OwnedValue>)> {
            let snap = self.state.lock().map(|s| s.clone()).unwrap_or_default();
            let target_ids: Vec<i32> = if ids.is_empty() {
                vec![0, 1, 2, 3, 4, 5, 6, 7]
            } else {
                ids
            };
            target_ids
                .into_iter()
                .map(|id| (id, self.item_props(id, &snap)))
                .collect()
        }

        fn get_property(&self, id: i32, name: &str) -> OwnedValue {
            let snap = self.state.lock().map(|s| s.clone()).unwrap_or_default();
            self.item_props(id, &snap)
                .remove(name)
                .unwrap_or_else(|| str_val(""))
        }

        fn event(&self, id: i32, event_id: &str, _data: OwnedValue, _timestamp: u32) {
            if event_id != "clicked" {
                return;
            }
            match id {
                1 => {
                    let _ = self.tx.send(TrayAction::ToggleHud);
                }
                2 => {
                    let _ = self.tx.send(TrayAction::TriggerF7);
                }
                6 => {
                    let _ = self.tx.send(TrayAction::CheckUpdates);
                }
                7 => {
                    let _ = self.tx.send(TrayAction::Quit);
                }
                _ => {}
            }
        }

        fn event_group(&self, events: Vec<(i32, String, OwnedValue, u32)>) -> Vec<i32> {
            for (id, ev, data, ts) in events {
                self.event(id, &ev, data, ts);
            }
            Vec::new()
        }

        fn about_to_show(&self, _id: i32) -> bool {
            false
        }

        fn about_to_show_group(&self, _ids: Vec<i32>) -> (Vec<i32>, Vec<i32>) {
            (Vec::new(), Vec::new())
        }

        #[zbus(signal)]
        async fn layout_updated(
            emitter: &SignalEmitter<'_>,
            revision: u32,
            parent: i32,
        ) -> zbus::Result<()>;
    }

    pub struct TrayHandle {
        conn: Connection,
        state: Arc<Mutex<TraySnapshot>>,
        bus_name: String,
        watcher_stop: Arc<std::sync::atomic::AtomicBool>,
    }

    impl TrayHandle {
        pub fn start(tx: Sender<TrayAction>) -> Result<Self, String> {
            let state = Arc::new(Mutex::new(TraySnapshot::default()));
            let pid = std::process::id();
            let bus_name = format!("org.kde.StatusNotifierItem-{pid}-1");

            let sni = StatusNotifierItem {
                state: Arc::clone(&state),
                tx: tx.clone(),
            };
            let menu = DBusMenu {
                state: Arc::clone(&state),
                tx,
            };

            let conn = zbus::blocking::connection::Builder::session()
                .map_err(|e| format!("Failed to open session D-Bus: {e}"))?
                .name(bus_name.as_str())
                .map_err(|e| format!("Failed to claim SNI bus name: {e}"))?
                .serve_at("/StatusNotifierItem", sni)
                .map_err(|e| format!("Failed to serve /StatusNotifierItem: {e}"))?
                .serve_at("/MenuBar", menu)
                .map_err(|e| format!("Failed to serve /MenuBar: {e}"))?
                .build()
                .map_err(|e| format!("Failed to start D-Bus tray service: {e}"))?;

            let _ = register_with_watcher(&conn, &bus_name);

            // Watch for Waybar restarts and re-register our SNI item if the watcher owner changes.
            let watcher_stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let stop_c = Arc::clone(&watcher_stop);
            let conn_c = conn.clone();
            let bus_c = bus_name.clone();
            let _ = thread::Builder::new()
                .name("poe-craft-sni-watch".into())
                .spawn(move || {
                    let mut last_owner: Option<String> = get_watcher_owner(&conn_c);
                    while !stop_c.load(std::sync::atomic::Ordering::Relaxed) {
                        thread::sleep(Duration::from_secs(3));
                        if stop_c.load(std::sync::atomic::Ordering::Relaxed) {
                            break;
                        }
                        let owner = get_watcher_owner(&conn_c);
                        if owner.is_some() && owner != last_owner {
                            let _ = register_with_watcher(&conn_c, &bus_c);
                        }
                        last_owner = owner;
                    }
                });

            Ok(Self {
                conn,
                state,
                bus_name,
                watcher_stop,
            })
        }

        pub fn update(&self, mutate: impl FnOnce(&mut TraySnapshot)) {
            let (status_str, rev) = {
                let Ok(mut guard) = self.state.lock() else {
                    return;
                };
                mutate(&mut guard);
                guard.revision = guard.revision.saturating_add(1).max(1);
                (guard.craft_status.sni_status(), guard.revision)
            };

            if let Ok(iface) = self
                .conn
                .object_server()
                .interface::<_, StatusNotifierItem>("/StatusNotifierItem")
            {
                let emitter = iface.signal_emitter();
                let _ = zbus::block_on(StatusNotifierItem::new_icon(emitter));
                let _ = zbus::block_on(StatusNotifierItem::new_tool_tip(emitter));
                let _ = zbus::block_on(StatusNotifierItem::new_status(emitter, status_str));
            }
            if let Ok(iface) = self
                .conn
                .object_server()
                .interface::<_, DBusMenu>("/MenuBar")
            {
                let emitter = iface.signal_emitter();
                let _ = zbus::block_on(DBusMenu::layout_updated(emitter, rev, 0));
            }
        }

        pub fn ensure_registered(&self) {
            let _ = register_with_watcher(&self.conn, &self.bus_name);
        }
    }

    impl Drop for TrayHandle {
        fn drop(&mut self) {
            self.watcher_stop
                .store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }

    fn register_with_watcher(conn: &Connection, bus_name: &str) -> Result<(), String> {
        let proxy = zbus::blocking::Proxy::new(
            conn,
            "org.kde.StatusNotifierWatcher",
            "/StatusNotifierWatcher",
            "org.kde.StatusNotifierWatcher",
        )
        .map_err(|e| format!("SNI watcher proxy error: {e}"))?;
        let _: () = proxy
            .call("RegisterStatusNotifierItem", &(bus_name,))
            .map_err(|e| format!("RegisterStatusNotifierItem failed: {e}"))?;
        Ok(())
    }

    fn get_watcher_owner(conn: &Connection) -> Option<String> {
        let proxy = zbus::blocking::Proxy::new(
            conn,
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
        )
        .ok()?;
        proxy
            .call::<_, _, String>("GetNameOwner", &("org.kde.StatusNotifierWatcher",))
            .ok()
    }
}

#[cfg(target_os = "linux")]
pub use linux_tray::TrayHandle;

#[cfg(target_os = "windows")]
mod windows_tray {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
    use tray_icon::{
        Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent,
    };

    pub struct TrayHandle {
        _tray: TrayIcon,
        state: Arc<Mutex<TraySnapshot>>,
    }

    impl TrayHandle {
        pub fn start(tx: Sender<TrayAction>) -> Result<Self, String> {
            let state = Arc::new(Mutex::new(TraySnapshot::default()));
            let menu = Menu::new();
            let toggle_item = MenuItem::with_id("toggle", "Show / Hide HUD", true, None);
            let f7_item = MenuItem::with_id("f7", "Start / Pause (F7)", true, None);
            let update_item = MenuItem::with_id("update", "Check for Updates", true, None);
            let quit_item = MenuItem::with_id("quit", "Quit PoE Craft", true, None);
            let _ = menu.append(&toggle_item);
            let _ = menu.append(&f7_item);
            let _ = menu.append(&update_item);
            let _ = menu.append(&PredefinedMenuItem::separator());
            let _ = menu.append(&quit_item);

            let (w, h, rgba) = render_orb_rgba(CraftTrayStatus::Idle, true);
            let icon = Icon::from_rgba(rgba, w, h).map_err(|e| format!("Tray icon error: {e}"))?;

            let tray = TrayIconBuilder::new()
                .with_menu(Box::new(menu))
                .with_tooltip("PoE Craft")
                .with_icon(icon)
                .build()
                .map_err(|e| format!("Win32 tray init error: {e}"))?;

            let tx_ev = tx.clone();
            std::thread::Builder::new()
                .name("poe-craft-win-tray".into())
                .spawn(move || {
                    loop {
                        if let Ok(ev) = TrayIconEvent::receiver().try_recv()
                            && let TrayIconEvent::Click {
                                button: MouseButton::Left,
                                button_state: MouseButtonState::Up,
                                ..
                            } = ev
                        {
                            let _ = tx_ev.send(TrayAction::ToggleHud);
                        }
                        if let Ok(mev) = MenuEvent::receiver().try_recv() {
                            match mev.id.0.as_str() {
                                "toggle" => {
                                    let _ = tx_ev.send(TrayAction::ToggleHud);
                                }
                                "f7" => {
                                    let _ = tx_ev.send(TrayAction::TriggerF7);
                                }
                                "update" => {
                                    let _ = tx_ev.send(TrayAction::CheckUpdates);
                                }
                                "quit" => {
                                    let _ = tx_ev.send(TrayAction::Quit);
                                    break;
                                }
                                _ => {}
                            }
                        }
                        std::thread::sleep(std::time::Duration::from_millis(25));
                    }
                })
                .ok();

            Ok(Self { _tray: tray, state })
        }

        pub fn update(&self, mutate: impl FnOnce(&mut TraySnapshot)) {
            if let Ok(mut guard) = self.state.lock() {
                mutate(&mut guard);
                let (w, h, rgba) = render_orb_rgba(guard.craft_status, guard.hud_visible);
                if let Ok(icon) = Icon::from_rgba(rgba, w, h) {
                    let _ = self._tray.set_icon(Some(icon));
                }
                let tip = if guard.rolls > 0 {
                    format!(
                        "PoE Craft — {} ({} rolls)",
                        guard.craft_status.label(),
                        guard.rolls
                    )
                } else {
                    format!("PoE Craft — {}", guard.summary)
                };
                let _ = self._tray.set_tooltip(Some(tip));
            }
        }

        pub fn ensure_registered(&self) {}
    }
}

#[cfg(target_os = "windows")]
pub use windows_tray::TrayHandle;

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
pub struct TrayHandle;

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
impl TrayHandle {
    pub fn start(_tx: Sender<TrayAction>) -> Result<Self, String> {
        Ok(Self)
    }
    pub fn update(&self, _mutate: impl FnOnce(&mut TraySnapshot)) {}
    pub fn ensure_registered(&self) {}
}
