//! Hyprland IPC wrapper: direct Unix socket (`$XDG_RUNTIME_DIR/hypr/.../.socket.sock`)
//! with automatic `hyprctl` subprocess fallback, plus Lua `hl.bind` global hotkeys.

#[cfg(target_os = "linux")]
use std::env;
#[cfg(target_os = "linux")]
use std::io::{Read, Write};
#[cfg(target_os = "linux")]
use std::os::unix::net::UnixStream;
#[cfg(target_os = "linux")]
use std::path::PathBuf;
#[cfg(target_os = "linux")]
use std::process::{Command, Stdio};
#[cfg(target_os = "linux")]
use std::sync::Arc;
#[cfg(target_os = "linux")]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(target_os = "linux")]
use std::thread;
#[cfg(target_os = "linux")]
use std::time::Duration;

use regex::RegexBuilder;
use serde::{Deserialize, Serialize};
use serde_json::Value;
#[cfg(target_os = "linux")]
use signal_hook::flag;

pub const DEFAULT_POE_WINDOW_REGEX: &str = r"path\s*of\s*exile|steam_app_238960|pathofexile";
pub const DEFAULT_OVERLAY_WINDOW_REGEX: &str = r"awakened[- ]poe[- ]trade|exiled[- ]exchange";

pub const VALID_HOTKEYS: &[&str] = &["f6", "f7", "f8", "f9", "f10", "f11", "f12", "esc", "pause"];

pub fn hypr_keysym(key: &str) -> Option<&'static str> {
    match key.to_ascii_lowercase().as_str() {
        "f6" => Some("F6"),
        "f7" => Some("F7"),
        "f8" => Some("F8"),
        "f9" => Some("F9"),
        "f10" => Some("F10"),
        "f11" => Some("F11"),
        "f12" => Some("F12"),
        "esc" => Some("Escape"),
        "pause" => Some("Pause"),
        _ => None,
    }
}

pub const HUD_WINDOW_CLASS: &str = "poe-craft-hud";
pub const TRAY_SPECIAL_WORKSPACE: &str = "special:poe-craft-tray";
pub const HUD_WIDTH: i32 = 620;
pub const HUD_HEIGHT: i32 = 320;
pub const HUD_POS_X: i32 = 970;
pub const HUD_POS_Y: i32 = 52;
pub const HUD_BUILDER_WIDTH: i32 = 820;
pub const HUD_BUILDER_HEIGHT: i32 = 500;
pub const HUD_BUILDER_POS_X: i32 = 870;
pub const HUD_BUILDER_POS_Y: i32 = 52;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Point {
    pub x: i32,
    pub y: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowInfo {
    pub address: String,
    pub class: String,
    pub workspace_id: i64,
    pub workspace_name: String,
    pub floating: bool,
    pub pinned: bool,
    pub pid: i64,
    pub at: (i32, i32),
    pub size: (i32, i32),
}

impl WindowInfo {
    pub fn is_in_tray(&self) -> bool {
        self.workspace_name == TRAY_SPECIAL_WORKSPACE || self.workspace_name.starts_with("special:")
    }

    pub fn contains_point(&self, pt: Point) -> bool {
        self.size.0 > 0
            && self.size.1 > 0
            && pt.x >= self.at.0
            && pt.x < self.at.0 + self.size.0
            && pt.y >= self.at.1
            && pt.y < self.at.1 + self.size.1
    }
}

pub fn window_matches(win: &Value, window_regex: &str) -> bool {
    let Some(obj) = win.as_object() else {
        return false;
    };
    if obj.is_empty() || window_regex.is_empty() {
        return false;
    }
    let haystack = ["class", "initialClass", "title", "initialTitle"]
        .iter()
        .filter_map(|k| obj.get(*k).and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join(" ");
    RegexBuilder::new(window_regex)
        .case_insensitive(true)
        .build()
        .is_ok_and(|re| re.is_match(&haystack))
}

pub fn window_label(win: &Value) -> String {
    let Some(obj) = win.as_object() else {
        return "none".into();
    };
    if obj.is_empty() {
        return "none".into();
    }
    let cls = obj
        .get("class")
        .or_else(|| obj.get("initialClass"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let title = obj
        .get("title")
        .or_else(|| obj.get("initialTitle"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if !cls.is_empty() && !title.is_empty() && !cls.eq_ignore_ascii_case(title) {
        let short_t: String = title.chars().take(32).collect();
        format!("{cls}: {short_t}")
    } else if !cls.is_empty() {
        cls.to_string()
    } else if !title.is_empty() {
        title.to_string()
    } else {
        "unknown".into()
    }
}

pub trait HyprLike {
    fn get_cursor_pos(&self) -> Result<Point, String>;
    fn move_cursor(&self, pt: Point) -> Result<(), String>;
    fn get_active_window(&self) -> Result<Value, String>;
    fn focus_window_matching(&self, window_regex: &str) -> Result<bool, String>;

    fn is_window_matching(&self, window_regex: &str) -> Result<bool, String> {
        let win = self.get_active_window()?;
        Ok(window_matches(&win, window_regex))
    }
}

#[derive(Debug, Clone)]
pub struct HyprlandClient {
    #[cfg(target_os = "linux")]
    socket_path: Option<PathBuf>,
    #[cfg(target_os = "linux")]
    hyprctl_bin: String,
    #[cfg(target_os = "linux")]
    use_lua_cursor: Arc<std::sync::atomic::AtomicU8>, // 0 = unknown, 1 = lua, 2 = legacy
}

impl Default for HyprlandClient {
    fn default() -> Self {
        Self::new()
    }
}

/// Hyprland Lua `hl.bind` option table:
/// - `ignore_mods = true`: matches `F7` / `Escape` / `F9` even while `/dev/uinput` holds `Shift`
///   during Shift-click fast rolling or `Ctrl+Alt` during item copy.
/// - `dont_inhibit = true`: bypasses game/fullscreen shortcut inhibitors.
/// - `submap_universal = true`: triggers across any active Hyprland submap.
pub fn format_lua_bind_opts(non_consuming: bool) -> &'static str {
    if non_consuming {
        "{ non_consuming = true, ignore_mods = true, dont_inhibit = true, submap_universal = true }"
    } else {
        "{ ignore_mods = true, dont_inhibit = true, submap_universal = true }"
    }
}

#[cfg(target_os = "linux")]
impl HyprlandClient {
    pub fn new() -> Self {
        let socket_path = env::var("HYPRLAND_INSTANCE_SIGNATURE")
            .ok()
            .and_then(|sig| {
                let sig = sig.trim();
                if sig.is_empty() {
                    return None;
                }
                let runtime = env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".into());
                let candidate = PathBuf::from(&runtime)
                    .join("hypr")
                    .join(sig)
                    .join(".socket.sock");
                if candidate.exists() {
                    Some(candidate)
                } else {
                    let legacy = PathBuf::from("/tmp/hypr").join(sig).join(".socket.sock");
                    if legacy.exists() { Some(legacy) } else { None }
                }
            });

        Self {
            socket_path,
            hyprctl_bin: "hyprctl".into(),
            use_lua_cursor: Arc::new(std::sync::atomic::AtomicU8::new(0)),
        }
    }

    pub fn has_direct_socket(&self) -> bool {
        self.socket_path.is_some()
    }

    fn send_socket(&self, payload: &str) -> Option<Result<String, String>> {
        let path = self.socket_path.as_ref()?;
        let mut stream = match UnixStream::connect(path) {
            Ok(s) => s,
            Err(_) => return None,
        };
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
        if let Err(e) = stream.write_all(payload.as_bytes()) {
            return Some(Err(format!("Hyprland socket write failed: {e}")));
        }
        let mut out = String::new();
        if let Err(e) = stream.read_to_string(&mut out) {
            return Some(Err(format!("Hyprland socket read failed: {e}")));
        }
        Some(Ok(out))
    }

    fn run_hyprctl(&self, args: &[&str]) -> Result<String, String> {
        let output = Command::new(&self.hyprctl_bin)
            .args(args)
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("Failed to run {}: {e}", self.hyprctl_bin))?;
        if !output.status.success() {
            let err = String::from_utf8_lossy(&output.stderr);
            let out = String::from_utf8_lossy(&output.stdout);
            let msg = if !err.trim().is_empty() {
                err.trim().to_string()
            } else {
                out.trim().to_string()
            };
            return Err(format!("hyprctl {} failed: {msg}", args.join(" ")));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    fn ipc(&self, socket_cmd: &str, hyprctl_args: &[&str]) -> Result<String, String> {
        if let Some(res) = self.send_socket(socket_cmd) {
            return res;
        }
        self.run_hyprctl(hyprctl_args)
    }

    pub fn eval_lua(&self, code: &str) -> Result<String, String> {
        // Hyprland socket protocol: `eval <code>` (or fallback `hyprctl eval <code>`)
        let out = self
            .ipc(&format!("eval {code}"), &["eval", code])?
            .trim()
            .to_string();
        if !out.is_empty() && !out.eq_ignore_ascii_case("ok") {
            return Err(format!("hyprctl eval failed: {out}"));
        }
        Ok(out)
    }

    pub fn get_clients(&self) -> Result<Vec<Value>, String> {
        let out = self.ipc("j/clients", &["clients", "-j"])?;
        let trimmed = out.trim();
        if trimmed.is_empty() {
            return Ok(Vec::new());
        }
        let data: Value =
            serde_json::from_str(trimmed).map_err(|e| format!("Invalid clients JSON: {e}"))?;
        Ok(data.as_array().cloned().unwrap_or_default())
    }

    pub fn get_active_workspace_id(&self) -> Result<i64, String> {
        let out = self.ipc("j/activeworkspace", &["activeworkspace", "-j"])?;
        let trimmed = out.trim();
        if trimmed.is_empty() {
            return Ok(1);
        }
        let data: Value = serde_json::from_str(trimmed)
            .map_err(|e| format!("Invalid activeworkspace JSON: {e}"))?;
        Ok(data.get("id").and_then(Value::as_i64).unwrap_or(1).max(1))
    }

    pub fn find_window_by_class(&self, class: &str) -> Result<Option<WindowInfo>, String> {
        for win in self.get_clients()? {
            let cls = win
                .get("class")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let init_cls = win
                .get("initialClass")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            if cls != class && init_cls != class {
                continue;
            }
            let Some(addr_raw) = win.get("address").and_then(Value::as_str) else {
                continue;
            };
            let address = addr_raw.trim().trim_start_matches("address:").to_string();
            if address.is_empty() {
                continue;
            }
            let ws = win.get("workspace");
            let workspace_id = ws
                .and_then(|w| w.get("id"))
                .and_then(Value::as_i64)
                .unwrap_or(0);
            let workspace_name = ws
                .and_then(|w| w.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let floating = win
                .get("floating")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let pinned = win.get("pinned").and_then(Value::as_bool).unwrap_or(false);
            let pid = win.get("pid").and_then(Value::as_i64).unwrap_or(0);
            let at = win
                .get("at")
                .and_then(Value::as_array)
                .filter(|a| a.len() == 2)
                .map(|a| {
                    (
                        a[0].as_i64().unwrap_or(0) as i32,
                        a[1].as_i64().unwrap_or(0) as i32,
                    )
                })
                .unwrap_or((0, 0));
            let size = win
                .get("size")
                .and_then(Value::as_array)
                .filter(|a| a.len() == 2)
                .map(|a| {
                    (
                        a[0].as_i64().unwrap_or(0) as i32,
                        a[1].as_i64().unwrap_or(0) as i32,
                    )
                })
                .unwrap_or((0, 0));
            return Ok(Some(WindowInfo {
                address,
                class: if cls.is_empty() {
                    init_cls.to_string()
                } else {
                    cls.to_string()
                },
                workspace_id,
                workspace_name,
                floating,
                pinned,
                pid,
                at,
                size,
            }));
        }
        Ok(None)
    }

    pub fn dispatch(&self, cmd: &str, arg: &str) -> Result<String, String> {
        let socket_cmd = if arg.is_empty() {
            format!("dispatch {cmd}")
        } else {
            format!("dispatch {cmd} {arg}")
        };
        if arg.is_empty() {
            self.ipc(&socket_cmd, &["dispatch", cmd])
        } else {
            self.ipc(&socket_cmd, &["dispatch", cmd, arg])
        }
    }

    pub fn focus_window_by_address(&self, addr: &str) -> Result<(), String> {
        let addr = addr.trim();
        if addr.is_empty() {
            return Ok(());
        }
        let selector = if addr.starts_with("address:") {
            addr.to_string()
        } else {
            format!("address:{addr}")
        };
        let sel_lua = selector.replace('\\', "\\\\").replace('"', "\\\"");
        let lua = format!(
            "local w = hl.get_window(\"{sel_lua}\"); \
             if w then hl.dispatch(hl.dsp.focus({{ window = w }})) end"
        );
        if self.eval_lua(&lua).is_err() {
            let _ = self.dispatch("focuswindow", &selector)?;
        }
        Ok(())
    }

    /// Register a dynamic floating/pinned/positioned Hyprland Lua window rule for the HUD
    /// so zero static rules are required in `hyprland.lua`.
    pub fn ensure_hud_window_rule(&self) {
        let lua = format!(
            "if not _G._poe_craft_rule then \
             _G._poe_craft_rule = hl.window_rule({{ \
               name = \"{HUD_WINDOW_CLASS}\", \
               match = {{ class = \"^{HUD_WINDOW_CLASS}$\" }}, \
               float = true, \
               size = {{ {HUD_WIDTH}, {HUD_HEIGHT} }}, \
               move = {{ {HUD_POS_X}, {HUD_POS_Y} }}, \
               pin = true \
             }}) \
             end"
        );
        let _ = self.eval_lua(&lua);
    }

    /// Minimize a floating/pinned HUD window to the hidden special tray workspace.
    pub fn hide_window_to_tray(&self, info: &WindowInfo) -> Result<(), String> {
        let sel = format!("address:{}", info.address);
        let sel_lua = sel.replace('\\', "\\\\").replace('"', "\\\"");
        let lua = format!(
            "local w = hl.get_window(\"{sel_lua}\"); \
             if w then \
               local m = w.monitor; \
               if w.pinned then hl.dispatch(hl.dsp.window.pin({{ window = w }})) end; \
               hl.dispatch(hl.dsp.window.move({{ window = w, workspace = \"{TRAY_SPECIAL_WORKSPACE}\", follow = false }})); \
               if m and m.active_special_workspace and m.active_special_workspace.name == \"{TRAY_SPECIAL_WORKSPACE}\" then \
                 m:set_special_workspace(nil) \
               end \
             end"
        );
        if self.eval_lua(&lua).is_ok() {
            return Ok(());
        }
        if info.pinned {
            let _ = self.dispatch("pin", &sel);
        }
        let _ = self.dispatch(
            "movetoworkspacesilent",
            &format!("{TRAY_SPECIAL_WORKSPACE},{sel}"),
        )?;
        Ok(())
    }

    /// Restore a minimized HUD window back to the current active workspace, float+pin+focus it.
    pub fn show_window_from_tray(&self, info: &WindowInfo) -> Result<(), String> {
        let sel = format!("address:{}", info.address);
        let ws_id = self.get_active_workspace_id().unwrap_or(1);
        let sel_lua = sel.replace('\\', "\\\\").replace('"', "\\\"");
        let lua = format!(
            "local w = hl.get_window(\"{sel_lua}\"); \
             if w then \
               hl.dispatch(hl.dsp.window.move({{ window = w, workspace = {ws_id}, follow = false }})); \
               if not w.floating then hl.dispatch(hl.dsp.window.float({{ window = w, action = \"float\" }})) end; \
               if not w.pinned then hl.dispatch(hl.dsp.window.pin({{ window = w }})) end; \
               hl.dispatch(hl.dsp.focus({{ window = w }})) \
             end"
        );
        if self.eval_lua(&lua).is_ok() {
            return Ok(());
        }
        if info.is_in_tray() || info.workspace_id != ws_id {
            let _ = self.dispatch("movetoworkspacesilent", &format!("{ws_id},{sel}"))?;
        }
        if !info.floating {
            let _ = self.dispatch("setfloating", &sel);
        }
        let _ = self.dispatch(
            "resizewindowpixel",
            &format!("exact {HUD_WIDTH} {HUD_HEIGHT},{sel}"),
        );
        let _ = self.dispatch(
            "movewindowpixel",
            &format!("exact {HUD_POS_X} {HUD_POS_Y},{sel}"),
        );
        if !info.pinned {
            let _ = self.dispatch("pin", &sel);
        }
        let _ = self.focus_window_by_address(&info.address);
        Ok(())
    }

    /// Resize and reposition a floating window by address via Hyprland Lua (with legacy fallback).
    pub fn resize_and_move_window(
        &self,
        addr: &str,
        width: i32,
        height: i32,
        x: i32,
        y: i32,
    ) -> Result<(), String> {
        let sel = if addr.starts_with("address:") {
            addr.to_string()
        } else {
            format!("address:{addr}")
        };
        let sel_lua = sel.replace('\\', "\\\\").replace('"', "\\\"");
        let lua = format!(
            "local w = hl.get_window(\"{sel_lua}\"); \
             if w then \
               hl.dispatch(hl.dsp.window.resize({{ window = w, x = {width}, y = {height}, relative = false }})); \
               hl.dispatch(hl.dsp.window.move({{ window = w, x = {x}, y = {y}, relative = false }})) \
             end"
        );
        if self.eval_lua(&lua).is_ok() {
            return Ok(());
        }
        let _ = self.dispatch(
            "resizewindowpixel",
            &format!("exact {width} {height},{sel}"),
        );
        let _ = self.dispatch("movewindowpixel", &format!("exact {x} {y},{sel}"));
        Ok(())
    }

    /// Resize a floating window in-place (preserving its current position) via Hyprland Lua.
    pub fn resize_window_only(&self, addr: &str, width: i32, height: i32) -> Result<(), String> {
        let sel = if addr.starts_with("address:") {
            addr.to_string()
        } else {
            format!("address:{addr}")
        };
        let sel_lua = sel.replace('\\', "\\\\").replace('"', "\\\"");
        let lua = format!(
            "local w = hl.get_window(\"{sel_lua}\"); \
             if w then \
               hl.dispatch(hl.dsp.window.resize({{ window = w, x = {width}, y = {height}, relative = false }})) \
             end"
        );
        if self.eval_lua(&lua).is_ok() {
            return Ok(());
        }
        let _ = self.dispatch(
            "resizewindowpixel",
            &format!("exact {width} {height},{sel}"),
        );
        Ok(())
    }

    /// Close a specific window by address cleanly via Lua API (with legacy fallback).
    pub fn close_window_by_address(&self, addr: &str) -> Result<(), String> {
        let sel = if addr.starts_with("address:") {
            addr.to_string()
        } else {
            format!("address:{addr}")
        };
        let sel_lua = sel.replace('\\', "\\\\").replace('"', "\\\"");
        let lua = format!(
            "local w = hl.get_window(\"{sel_lua}\"); \
             if w then hl.dispatch(hl.dsp.window.close({{ window = w }})) end"
        );
        if self.eval_lua(&lua).is_ok() {
            return Ok(());
        }
        let _ = self.dispatch("closewindow", &sel)?;
        Ok(())
    }

    pub fn bind_key(
        &self,
        keysym: &str,
        command: &str,
        _handle_id: &str,
        non_consuming: bool,
    ) -> Result<String, String> {
        let opts = format_lua_bind_opts(non_consuming);
        let cmd_lua = command.replace('\\', "\\\\").replace('"', "\\\"");
        let key_lua = keysym.replace('\\', "\\\\").replace('"', "\\\"");
        // Always use `hl.unbind("<key>")` rather than `CLuaKeybind:unbind()`.
        // Hyprland v0.56.2's `CLuaKeybind::unbind()` segfaults the compositor if called on
        // an expired/replaced keybind handle, whereas `hl.unbind("<key>")` is idempotent.
        let lua = format!(
            "hl.unbind(\"{key_lua}\"); \
             hl.bind(\"{key_lua}\", hl.dsp.exec_cmd(\"{cmd_lua}\"), {opts})"
        );
        match self.eval_lua(&lua) {
            Ok(_) => Ok(format!("lua_key:{keysym}")),
            Err(lua_err) => {
                let keyword = if non_consuming { "bindin" } else { "bindi" };
                let spec = format!(", {keysym}, exec, {command}");
                let out = self
                    .ipc(
                        &format!("keyword {keyword} {spec}"),
                        &["keyword", keyword, &spec],
                    )
                    .map_err(|_| lua_err)?;
                let trimmed = out.trim();
                if !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("ok") {
                    return Err(format!("hyprctl keyword {keyword} failed: {trimmed}"));
                }
                Ok(format!("legacy:{keysym}"))
            }
        }
    }

    pub fn unbind_key(&self, handle: &str) -> Result<(), String> {
        if let Some(key) = handle.strip_prefix("lua_key:") {
            let key_lua = key.replace('\\', "\\\\").replace('"', "\\\"");
            let lua = format!("hl.unbind(\"{key_lua}\")");
            let _ = self.eval_lua(&lua)?;
            Ok(())
        } else {
            let keysym = handle.strip_prefix("legacy:").unwrap_or(handle);
            let spec = format!(", {keysym}");
            let _ = self.ipc(
                &format!("keyword unbind {spec}"),
                &["keyword", "unbind", &spec],
            )?;
            Ok(())
        }
    }
}

#[cfg(target_os = "linux")]
#[cfg(target_os = "linux")]
impl HyprLike for HyprlandClient {
    fn get_cursor_pos(&self) -> Result<Point, String> {
        let out = self.ipc("cursorpos", &["cursorpos"])?;
        let trimmed = out.trim();
        let (xs, ys) = trimmed
            .split_once(',')
            .ok_or_else(|| format!("Unexpected cursorpos output: {trimmed:?}"))?;
        let x = xs
            .trim()
            .parse::<i32>()
            .map_err(|_| format!("Invalid cursorpos integers: {trimmed:?}"))?;
        let y = ys
            .trim()
            .parse::<i32>()
            .map_err(|_| format!("Invalid cursorpos integers: {trimmed:?}"))?;
        Ok(Point { x, y })
    }

    fn move_cursor(&self, pt: Point) -> Result<(), String> {
        let lua = format!(
            "hl.dispatch(hl.dsp.cursor.move({{ x = {}, y = {} }}))",
            pt.x, pt.y
        );
        let mode = self.use_lua_cursor.load(Ordering::Relaxed);
        if mode == 1 {
            self.eval_lua(&lua)?;
            return Ok(());
        }
        if mode == 2 {
            let x_s = pt.x.to_string();
            let y_s = pt.y.to_string();
            self.ipc(
                &format!("dispatch movecursor {} {}", pt.x, pt.y),
                &["dispatch", "movecursor", &x_s, &y_s],
            )?;
            return Ok(());
        }

        match self.eval_lua(&lua) {
            Ok(_) => {
                self.use_lua_cursor.store(1, Ordering::Relaxed);
                Ok(())
            }
            Err(lua_err) => {
                let x_s = pt.x.to_string();
                let y_s = pt.y.to_string();
                match self.ipc(
                    &format!("dispatch movecursor {} {}", pt.x, pt.y),
                    &["dispatch", "movecursor", &x_s, &y_s],
                ) {
                    Ok(_) => {
                        self.use_lua_cursor.store(2, Ordering::Relaxed);
                        Ok(())
                    }
                    Err(_) => Err(lua_err),
                }
            }
        }
    }

    fn get_active_window(&self) -> Result<Value, String> {
        let out = self.ipc("j/activewindow", &["activewindow", "-j"])?;
        let trimmed = out.trim();
        if trimmed.is_empty() {
            return Ok(Value::Object(Default::default()));
        }
        let data: Value =
            serde_json::from_str(trimmed).map_err(|e| format!("Invalid activewindow JSON: {e}"))?;
        if data.is_object() {
            Ok(data)
        } else {
            Ok(Value::Object(Default::default()))
        }
    }

    fn focus_window_matching(&self, window_regex: &str) -> Result<bool, String> {
        for win in self.get_clients()? {
            if !window_matches(&win, window_regex) {
                continue;
            }
            let Some(addr) = win.get("address").and_then(Value::as_str) else {
                continue;
            };
            let addr = addr.trim();
            if addr.is_empty() {
                continue;
            }
            let selector = if addr.starts_with("address:") {
                addr.to_string()
            } else {
                format!("address:{addr}")
            };
            let sel_lua = selector.replace('\\', "\\\\").replace('"', "\\\"");
            let lua = format!(
                "local w = hl.get_window(\"{sel_lua}\"); \
                 if w then hl.dispatch(hl.dsp.focus({{ window = w }})) end"
            );
            if self.eval_lua(&lua).is_err() {
                let _ = self.ipc(
                    &format!("dispatch focuswindow {selector}"),
                    &["dispatch", "focuswindow", &selector],
                )?;
            }
            return Ok(true);
        }
        Ok(false)
    }
}

/// Temporary global Hyprland hotkeys using SIGUSR1 (primary) and SIGUSR2 (abort).
#[cfg(target_os = "linux")]
#[cfg(target_os = "linux")]
pub struct HyprlandHotkeyListener {
    hypr: HyprlandClient,
    bound: Vec<String>,
    stop_watcher: Arc<AtomicBool>,
    watcher_handle: Option<thread::JoinHandle<()>>,
    sig_ids: Vec<signal_hook::SigId>,
}

#[cfg(target_os = "linux")]
#[cfg(target_os = "linux")]
impl HyprlandHotkeyListener {
    pub fn start(
        hypr: HyprlandClient,
        primary_key: &str,
        on_primary: Arc<dyn Fn() + Send + Sync>,
        abort_key: Option<&str>,
        on_abort: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Result<Self, String> {
        let primary_sym =
            hypr_keysym(primary_key).ok_or_else(|| format!("Unsupported hotkey: {primary_key}"))?;
        let abort_sym = match (abort_key, &on_abort) {
            (Some(k), Some(_)) => {
                Some(hypr_keysym(k).ok_or_else(|| format!("Unsupported abort hotkey: {k}"))?)
            }
            _ => None,
        };

        let usr1_flag = Arc::new(AtomicBool::new(false));
        let usr2_flag = Arc::new(AtomicBool::new(false));
        let mut sig_ids = Vec::new();
        let id1 = flag::register(signal_hook::consts::SIGUSR1, Arc::clone(&usr1_flag))
            .map_err(|e| format!("Failed to register SIGUSR1: {e}"))?;
        sig_ids.push(id1);
        if abort_sym.is_some() {
            let id2 = flag::register(signal_hook::consts::SIGUSR2, Arc::clone(&usr2_flag))
                .map_err(|e| format!("Failed to register SIGUSR2: {e}"))?;
            sig_ids.push(id2);
        }

        let pid = std::process::id();
        let mut bound = Vec::new();
        let bind_res: Result<(), String> = (|| {
            let h1 = hypr.bind_key(
                primary_sym,
                &format!("/usr/bin/kill -USR1 {pid}"),
                &format!("poe_alt_{pid}_primary"),
                false,
            )?;
            bound.push(h1);
            if let Some(asym) = abort_sym
                && asym != primary_sym
            {
                let h2 = hypr.bind_key(
                    asym,
                    &format!("/usr/bin/kill -USR2 {pid}"),
                    &format!("poe_alt_{pid}_abort"),
                    true,
                )?;
                bound.push(h2);
            }
            Ok(())
        })();

        if let Err(err) = bind_res {
            for h in bound.iter().rev() {
                let _ = hypr.unbind_key(h);
            }
            for id in sig_ids {
                signal_hook::low_level::unregister(id);
            }
            return Err(err);
        }

        let stop_watcher = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop_watcher);
        let handle = thread::Builder::new()
            .name("poe-craft-hotkeys".into())
            .spawn(move || {
                while !stop_clone.load(Ordering::Relaxed) {
                    if usr1_flag.swap(false, Ordering::SeqCst) {
                        on_primary();
                    }
                    if usr2_flag.swap(false, Ordering::SeqCst)
                        && let Some(ref cb) = on_abort
                    {
                        cb();
                    }
                    thread::sleep(Duration::from_millis(5));
                }
            })
            .ok();

        Ok(Self {
            hypr,
            bound,
            stop_watcher,
            watcher_handle: handle,
            sig_ids,
        })
    }

    pub fn stop(&mut self) {
        self.stop_watcher.store(true, Ordering::SeqCst);
        if let Some(h) = self.watcher_handle.take() {
            let _ = h.join();
        }
        for handle in self.bound.drain(..).rev() {
            let _ = self.hypr.unbind_key(&handle);
        }
        for id in self.sig_ids.drain(..) {
            signal_hook::low_level::unregister(id);
        }
    }
}

#[cfg(target_os = "linux")]
impl Drop for HyprlandHotkeyListener {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(not(target_os = "linux"))]
impl HyprlandClient {
    pub fn new() -> Self { Self {} }
    pub fn has_direct_socket(&self) -> bool { false }
}

#[cfg(not(target_os = "linux"))]
impl HyprLike for HyprlandClient {
    fn get_cursor_pos(&self) -> Result<Point, String> { Err("Hyprland unavailable on this platform".into()) }
    fn move_cursor(&self, _pt: Point) -> Result<(), String> { Err("Hyprland unavailable on this platform".into()) }
    fn get_active_window(&self) -> Result<Value, String> { Err("Hyprland unavailable on this platform".into()) }
    fn focus_window_matching(&self, _window_regex: &str) -> Result<bool, String> { Ok(false) }
}
