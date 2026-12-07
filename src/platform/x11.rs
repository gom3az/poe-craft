//! Pure-Rust Linux X11 backend (`x11rb` + `XTest` + `GrabKey`).
//! Works on i3, bspwm, XFCE, MATE, Cinnamon, KDE-X11, and GNOME-X11 with zero `/dev/uinput` setup.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};
use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{
    AtomEnum, ClientMessageEvent, ConnectionExt, EventMask, GrabMode, ModMask, Window,
};
use x11rb::protocol::xtest::ConnectionExt as XTestExt;
use x11rb::rust_connection::RustConnection;

use crate::hypr::{HyprLike, Point, window_matches};
use crate::platform::{HotkeyGuard, PlatformBackend};
use crate::uinput::VirtualInputLike;

const XK_ESCAPE: u32 = 0xff1b;
const XK_PAUSE: u32 = 0xff13;
const XK_F6: u32 = 0xffc3;
const XK_F7: u32 = 0xffc4;
const XK_F8: u32 = 0xffc5;
const XK_F9: u32 = 0xffc6;
const XK_F10: u32 = 0xffc7;
const XK_F11: u32 = 0xffc8;
const XK_F12: u32 = 0xffc9;
const XK_SHIFT_L: u32 = 0xffe1;
const XK_CONTROL_L: u32 = 0xffe3;
const XK_ALT_L: u32 = 0xffe9;
const XK_C: u32 = 0x0063;

fn key_name_to_keysym(name: &str) -> Option<u32> {
    match name.to_ascii_lowercase().as_str() {
        "f6" => Some(XK_F6),
        "f7" => Some(XK_F7),
        "f8" => Some(XK_F8),
        "f9" => Some(XK_F9),
        "f10" => Some(XK_F10),
        "f11" => Some(XK_F11),
        "f12" => Some(XK_F12),
        "esc" | "escape" => Some(XK_ESCAPE),
        "pause" => Some(XK_PAUSE),
        _ => None,
    }
}

fn keysym_to_keycode(conn: &RustConnection, target_sym: u32) -> Option<u8> {
    let min_kc = conn.setup().min_keycode;
    let max_kc = conn.setup().max_keycode;
    let count = max_kc.saturating_sub(min_kc).saturating_add(1);
    let mapping = conn
        .get_keyboard_mapping(min_kc, count)
        .ok()?
        .reply()
        .ok()?;
    let per = mapping.keysyms_per_keycode as usize;
    if per == 0 {
        return None;
    }
    for (i, chunk) in mapping.keysyms.chunks(per).enumerate() {
        if chunk.iter().take(2).any(|&sym| sym == target_sym) {
            return Some(min_kc.saturating_add(i as u8));
        }
    }
    None
}

pub struct X11Backend {
    conn: Arc<RustConnection>,
    root: Window,
    atom_active: u32,
    atom_client_list: u32,
    atom_net_wm_name: u32,
    atom_utf8: u32,
    kc_ctrl: u8,
    kc_shift: u8,
    kc_alt: u8,
    kc_c: u8,
}

impl X11Backend {
    pub fn connect() -> Result<Self, String> {
        let (conn, screen_num) = RustConnection::connect(None)
            .map_err(|e| format!("Failed to connect to X11 display: {e}"))?;
        let root = conn.setup().roots[screen_num].root;

        let atom_active = conn
            .intern_atom(false, b"_NET_ACTIVE_WINDOW")
            .ok()
            .and_then(|c| c.reply().ok())
            .map(|r| r.atom)
            .unwrap_or(0);
        let atom_client_list = conn
            .intern_atom(false, b"_NET_CLIENT_LIST")
            .ok()
            .and_then(|c| c.reply().ok())
            .map(|r| r.atom)
            .unwrap_or(0);
        let atom_net_wm_name = conn
            .intern_atom(false, b"_NET_WM_NAME")
            .ok()
            .and_then(|c| c.reply().ok())
            .map(|r| r.atom)
            .unwrap_or(0);
        let atom_utf8 = conn
            .intern_atom(false, b"UTF8_STRING")
            .ok()
            .and_then(|c| c.reply().ok())
            .map(|r| r.atom)
            .unwrap_or(0);

        let kc_ctrl = keysym_to_keycode(&conn, XK_CONTROL_L).unwrap_or(37);
        let kc_shift = keysym_to_keycode(&conn, XK_SHIFT_L).unwrap_or(50);
        let kc_alt = keysym_to_keycode(&conn, XK_ALT_L).unwrap_or(64);
        let kc_c = keysym_to_keycode(&conn, XK_C).unwrap_or(54);

        Ok(Self {
            conn: Arc::new(conn),
            root,
            atom_active,
            atom_client_list,
            atom_net_wm_name,
            atom_utf8,
            kc_ctrl,
            kc_shift,
            kc_alt,
            kc_c,
        })
    }

    fn window_info_json(&self, win: Window) -> Value {
        if win == 0 {
            return Value::Object(Default::default());
        }
        let title = self
            .conn
            .get_property(false, win, self.atom_net_wm_name, self.atom_utf8, 0, 256)
            .ok()
            .and_then(|c| c.reply().ok())
            .filter(|r| !r.value.is_empty())
            .map(|r| String::from_utf8_lossy(&r.value).trim().to_string())
            .or_else(|| {
                self.conn
                    .get_property(false, win, AtomEnum::WM_NAME, AtomEnum::STRING, 0, 256)
                    .ok()
                    .and_then(|c| c.reply().ok())
                    .map(|r| String::from_utf8_lossy(&r.value).trim().to_string())
            })
            .unwrap_or_default();

        let wm_class = self
            .conn
            .get_property(false, win, AtomEnum::WM_CLASS, AtomEnum::STRING, 0, 256)
            .ok()
            .and_then(|c| c.reply().ok())
            .map(|r| {
                r.value
                    .split(|&b| b == 0)
                    .filter(|s| !s.is_empty())
                    .map(|s| String::from_utf8_lossy(s).into_owned())
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .unwrap_or_default();

        json!({
            "address": format!("0x{win:x}"),
            "class": wm_class,
            "title": title,
        })
    }
}

impl HyprLike for X11Backend {
    fn get_cursor_pos(&self) -> Result<Point, String> {
        let reply = self
            .conn
            .query_pointer(self.root)
            .map_err(|e| format!("X11 QueryPointer error: {e}"))?
            .reply()
            .map_err(|e| format!("X11 QueryPointer reply error: {e}"))?;
        Ok(Point {
            x: i32::from(reply.root_x),
            y: i32::from(reply.root_y),
        })
    }

    fn move_cursor(&self, pt: Point) -> Result<(), String> {
        self.conn
            .warp_pointer(x11rb::NONE, self.root, 0, 0, 0, 0, pt.x as i16, pt.y as i16)
            .map_err(|e| format!("X11 WarpPointer error: {e}"))?;
        let _ = self.conn.flush();
        Ok(())
    }

    fn get_active_window(&self) -> Result<Value, String> {
        let prop = self
            .conn
            .get_property(false, self.root, self.atom_active, AtomEnum::WINDOW, 0, 1)
            .map_err(|e| format!("X11 active window error: {e}"))?
            .reply()
            .map_err(|e| format!("X11 active window reply error: {e}"))?;
        let win = prop.value32().and_then(|mut it| it.next()).unwrap_or(0);
        Ok(self.window_info_json(win))
    }

    fn focus_window_matching(&self, window_regex: &str) -> Result<bool, String> {
        let prop = self
            .conn
            .get_property(
                false,
                self.root,
                self.atom_client_list,
                AtomEnum::WINDOW,
                0,
                512,
            )
            .map_err(|e| format!("X11 client list error: {e}"))?
            .reply()
            .map_err(|e| format!("X11 client list reply error: {e}"))?;
        let Some(wins) = prop.value32() else {
            return Ok(false);
        };
        for win in wins {
            let info = self.window_info_json(win);
            if window_matches(&info, window_regex) {
                let ev = ClientMessageEvent::new(32, win, self.atom_active, [1, 0, 0, 0, 0]);
                let _ = self.conn.send_event(
                    false,
                    self.root,
                    EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
                    ev,
                );
                let _ = self.conn.flush();
                return Ok(true);
            }
        }
        Ok(false)
    }
}

impl VirtualInputLike for X11Backend {
    fn left_click(&self) {
        let _ = self.conn.xtest_fake_input(4, 1, 0, self.root, 0, 0, 0);
        let _ = self.conn.flush();
        thread::sleep(Duration::from_millis(15));
        let _ = self.conn.xtest_fake_input(5, 1, 0, self.root, 0, 0, 0);
        let _ = self.conn.flush();
    }

    fn right_click(&self) {
        let _ = self.conn.xtest_fake_input(4, 3, 0, self.root, 0, 0, 0);
        let _ = self.conn.flush();
        thread::sleep(Duration::from_millis(15));
        let _ = self.conn.xtest_fake_input(5, 3, 0, self.root, 0, 0, 0);
        let _ = self.conn.flush();
    }

    fn micro_nudge(&self) {
        if let Ok(pt) = self.get_cursor_pos() {
            let _ = self.move_cursor(Point {
                x: pt.x + 1,
                y: pt.y,
            });
            thread::sleep(Duration::from_millis(5));
            let _ = self.move_cursor(pt);
        }
    }

    fn press_ctrl_c(&self, advanced: bool) {
        // KeyPress = 2, KeyRelease = 3
        let _ = self
            .conn
            .xtest_fake_input(2, self.kc_ctrl, 0, self.root, 0, 0, 0);
        if advanced {
            let _ = self
                .conn
                .xtest_fake_input(2, self.kc_alt, 0, self.root, 0, 0, 0);
        }
        let _ = self.conn.flush();
        thread::sleep(Duration::from_millis(15));

        let _ = self
            .conn
            .xtest_fake_input(2, self.kc_c, 0, self.root, 0, 0, 0);
        let _ = self.conn.flush();
        thread::sleep(Duration::from_millis(18));

        let _ = self
            .conn
            .xtest_fake_input(3, self.kc_c, 0, self.root, 0, 0, 0);
        if advanced {
            let _ = self
                .conn
                .xtest_fake_input(3, self.kc_alt, 0, self.root, 0, 0, 0);
        }
        let _ = self
            .conn
            .xtest_fake_input(3, self.kc_ctrl, 0, self.root, 0, 0, 0);
        let _ = self.conn.flush();
    }

    fn shift_down(&self) {
        let _ = self
            .conn
            .xtest_fake_input(2, self.kc_shift, 0, self.root, 0, 0, 0);
        let _ = self.conn.flush();
    }

    fn shift_up(&self) {
        let _ = self
            .conn
            .xtest_fake_input(3, self.kc_shift, 0, self.root, 0, 0, 0);
        let _ = self.conn.flush();
    }

    fn alt_down(&self) {
        let _ = self
            .conn
            .xtest_fake_input(2, self.kc_alt, 0, self.root, 0, 0, 0);
        let _ = self.conn.flush();
    }

    fn alt_up(&self) {
        let _ = self
            .conn
            .xtest_fake_input(3, self.kc_alt, 0, self.root, 0, 0, 0);
        let _ = self.conn.flush();
    }
}

struct X11HotkeyGuard {
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl HotkeyGuard for X11HotkeyGuard {}

impl Drop for X11HotkeyGuard {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl PlatformBackend for X11Backend {
    fn backend_name(&self) -> &'static str {
        "Linux X11 (x11rb)"
    }

    fn input_description(&self) -> &'static str {
        "X11 XTest (no /dev/uinput needed)"
    }

    fn bind_hotkeys(
        &self,
        primary_key: &str,
        on_primary: Arc<dyn Fn() + Send + Sync>,
        abort_key: Option<&str>,
        on_abort: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Result<Box<dyn HotkeyGuard>, String> {
        let p_sym = key_name_to_keysym(primary_key)
            .ok_or_else(|| format!("Unsupported hotkey: {primary_key}"))?;
        let a_sym = match (abort_key, &on_abort) {
            (Some(k), Some(_)) => {
                Some(key_name_to_keysym(k).ok_or_else(|| format!("Unsupported hotkey: {k}"))?)
            }
            _ => None,
        };

        let (conn, screen_num) = RustConnection::connect(None)
            .map_err(|e| format!("X11 hotkey connection failed: {e}"))?;
        let root = conn.setup().roots[screen_num].root;
        let p_kc = keysym_to_keycode(&conn, p_sym)
            .ok_or_else(|| format!("X11 keycode not found for {primary_key}"))?;
        let a_kc = a_sym.and_then(|s| keysym_to_keycode(&conn, s));

        let lock_masks = [
            ModMask::from(0u16),
            ModMask::LOCK,
            ModMask::M2,
            ModMask::LOCK | ModMask::M2,
        ];
        let active_mods = [
            ModMask::from(0u16),
            ModMask::SHIFT,
            ModMask::CONTROL | ModMask::M1,
            ModMask::SHIFT | ModMask::CONTROL | ModMask::M1,
        ];
        let mut masks = Vec::with_capacity(lock_masks.len() * active_mods.len());
        for lm in lock_masks {
            for am in active_mods {
                masks.push(lm | am);
            }
        }
        for &m in &masks {
            let _ = conn.grab_key(false, root, m, p_kc, GrabMode::ASYNC, GrabMode::ASYNC);
            if let Some(ak) = a_kc
                && ak != p_kc
            {
                let _ = conn.grab_key(false, root, m, ak, GrabMode::ASYNC, GrabMode::ASYNC);
            }
        }
        let _ = conn.flush();

        let stop = Arc::new(AtomicBool::new(false));
        let stop_c = Arc::clone(&stop);
        let handle = thread::Builder::new()
            .name("poe-craft-x11-hotkeys".into())
            .spawn(move || {
                while !stop_c.load(Ordering::Relaxed) {
                    while let Ok(Some(ev)) = conn.poll_for_event() {
                        if let Event::KeyPress(kp) = ev {
                            if kp.detail == p_kc {
                                on_primary();
                            } else if a_kc == Some(kp.detail)
                                && let Some(ref cb) = on_abort
                            {
                                cb();
                            }
                        }
                    }
                    thread::sleep(Duration::from_millis(5));
                }
                for &m in &masks {
                    let _ = conn.ungrab_key(p_kc, root, m);
                    if let Some(ak) = a_kc {
                        let _ = conn.ungrab_key(ak, root, m);
                    }
                }
                let _ = conn.flush();
            })
            .map_err(|e| format!("Failed to spawn X11 hotkey thread: {e}"))?;

        Ok(Box::new(X11HotkeyGuard {
            stop,
            handle: Some(handle),
        }))
    }
}
