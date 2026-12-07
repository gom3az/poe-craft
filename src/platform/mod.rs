//! Unified cross-platform backend abstraction for cursor/window control,
//! synthetic input injection, and global hotkeys (`F7`/`F9`/`Esc`).
//!
//! Automatically selects:
//! - Windows: native Win32 (`SendInput`, `GetCursorPos`/`SetCursorPos`, `RegisterHotKey`)
//! - Linux Hyprland: direct Unix socket IPC (`hl.*` Lua + fallback) + `/dev/uinput`
//! - Linux X11: pure-Rust `x11rb` (`XTest`, `QueryPointer`/`WarpPointer`, `GrabKey`)
//! - Linux Generic Wayland (KDE/GNOME/Sway): `/dev/uinput` `EV_ABS` absolute pointer + Sway IPC / evdev hotkeys

use std::sync::Arc;

use serde_json::Value;

use crate::hypr::{HyprLike, Point};
use crate::uinput::VirtualInputLike;

#[cfg(target_os = "linux")]
pub mod wayland_abs;
#[cfg(target_os = "windows")]
pub mod windows;
#[cfg(target_os = "linux")]
pub mod x11;

/// RAII guard for active global hotkeys; unbinds automatically on `Drop`.
pub trait HotkeyGuard: Send {}

#[cfg(target_os = "linux")]
impl HotkeyGuard for crate::hypr::HyprlandHotkeyListener {}

/// Unified OS backend trait implemented by Windows, Hyprland, X11, and Generic Wayland.
pub trait PlatformBackend: HyprLike + VirtualInputLike + Send + Sync {
    fn backend_name(&self) -> &'static str;
    fn input_description(&self) -> &'static str;
    fn bind_hotkeys(
        &self,
        primary_key: &str,
        on_primary: Arc<dyn Fn() + Send + Sync>,
        abort_key: Option<&str>,
        on_abort: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Result<Box<dyn HotkeyGuard>, String>;
}

/// Concrete runtime-dispatched platform handle (implements `HyprLike` + `VirtualInputLike`).
pub struct Platform {
    inner: Arc<dyn PlatformBackend>,
}

impl Clone for Platform {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

impl Platform {
    pub fn backend_name(&self) -> &'static str {
        self.inner.backend_name()
    }

    pub fn input_description(&self) -> &'static str {
        self.inner.input_description()
    }

    pub fn bind_hotkeys(
        &self,
        primary_key: &str,
        on_primary: Arc<dyn Fn() + Send + Sync>,
        abort_key: Option<&str>,
        on_abort: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Result<Box<dyn HotkeyGuard>, String> {
        self.inner
            .bind_hotkeys(primary_key, on_primary, abort_key, on_abort)
    }

    /// Detect and initialize the best native backend for the current OS / display server.
    pub fn detect() -> Result<Self, String> {
        #[cfg(target_os = "windows")]
        {
            let backend = windows::WindowsBackend::new()?;
            return Ok(Self {
                inner: Arc::new(backend),
            });
        }

        #[cfg(target_os = "linux")]
        {
            // 1. Hyprland (direct Unix socket IPC + /dev/uinput)
            if std::env::var("HYPRLAND_INSTANCE_SIGNATURE").is_ok_and(|s| !s.trim().is_empty()) {
                let hypr = crate::hypr::HyprlandClient::new();
                let vinput = crate::uinput::VirtualInput::open_default()?;
                return Ok(Self {
                    inner: Arc::new(HyprlandLinuxBackend { hypr, vinput }),
                });
            }

            // 2. X11 (pure-Rust x11rb + XTest — zero udev / uinput permissions needed)
            let has_wayland = std::env::var("WAYLAND_DISPLAY").is_ok_and(|s| !s.trim().is_empty());
            let has_x11 = std::env::var("DISPLAY").is_ok_and(|s| !s.trim().is_empty());
            if has_x11 && !has_wayland {
                let x11_b = x11::X11Backend::connect()?;
                return Ok(Self {
                    inner: Arc::new(x11_b),
                });
            }

            // 3. Generic Wayland (KDE/GNOME/Sway) via /dev/uinput EV_ABS + Sway/Portal/X11 fallback
            if has_wayland {
                if let Ok(wl) = wayland_abs::WaylandGenericBackend::open() {
                    return Ok(Self {
                        inner: Arc::new(wl),
                    });
                }
                if has_x11 && let Ok(x11_b) = x11::X11Backend::connect() {
                    return Ok(Self {
                        inner: Arc::new(x11_b),
                    });
                }
            }

            Err("No supported display server detected (expected Hyprland, Wayland, or X11).".into())
        }

        #[cfg(not(any(target_os = "linux", target_os = "windows")))]
        {
            Err("Unsupported operating system".into())
        }
    }

    /// Detect a read-only diagnostic summary without failing if `/dev/uinput` isn't opened yet.
    pub fn detected_display_label() -> &'static str {
        #[cfg(target_os = "windows")]
        {
            "Windows (Win32 SendInput + RegisterHotKey)"
        }
        #[cfg(target_os = "linux")]
        {
            if std::env::var("HYPRLAND_INSTANCE_SIGNATURE").is_ok_and(|s| !s.trim().is_empty()) {
                "Linux Hyprland (Unix socket IPC + /dev/uinput)"
            } else if std::env::var("WAYLAND_DISPLAY").is_ok_and(|s| !s.trim().is_empty()) {
                if std::env::var("SWAYSOCK").is_ok_and(|s| !s.trim().is_empty()) {
                    "Linux Sway Wayland (SWAYSOCK + /dev/uinput EV_ABS)"
                } else {
                    "Linux Generic Wayland (/dev/uinput EV_ABS + XDG Portal)"
                }
            } else if std::env::var("DISPLAY").is_ok_and(|s| !s.trim().is_empty()) {
                "Linux X11 (x11rb + XTest + GrabKey)"
            } else {
                "Linux (headless / unknown display server)"
            }
        }
        #[cfg(not(any(target_os = "linux", target_os = "windows")))]
        {
            "Unsupported OS"
        }
    }
}

impl HyprLike for Platform {
    fn get_cursor_pos(&self) -> Result<Point, String> {
        self.inner.get_cursor_pos()
    }

    fn move_cursor(&self, pt: Point) -> Result<(), String> {
        self.inner.move_cursor(pt)
    }

    fn get_active_window(&self) -> Result<Value, String> {
        self.inner.get_active_window()
    }

    fn focus_window_matching(&self, window_regex: &str) -> Result<bool, String> {
        self.inner.focus_window_matching(window_regex)
    }
}

impl VirtualInputLike for Platform {
    fn left_click(&self) {
        self.inner.left_click();
    }

    fn right_click(&self) {
        self.inner.right_click();
    }

    fn micro_nudge(&self) {
        self.inner.micro_nudge();
    }

    fn press_ctrl_c(&self, advanced: bool) {
        self.inner.press_ctrl_c(advanced);
    }

    fn shift_down(&self) {
        self.inner.shift_down();
    }

    fn shift_up(&self) {
        self.inner.shift_up();
    }

    fn alt_down(&self) {
        self.inner.alt_down();
    }

    fn alt_up(&self) {
        self.inner.alt_up();
    }

    fn type_text(&self, text: &str, replace: bool) -> Result<(), String> {
        self.inner.type_text(text, replace)
    }
}

#[cfg(target_os = "linux")]
struct HyprlandLinuxBackend {
    hypr: crate::hypr::HyprlandClient,
    vinput: crate::uinput::VirtualInput,
}

#[cfg(target_os = "linux")]
impl HyprLike for HyprlandLinuxBackend {
    fn get_cursor_pos(&self) -> Result<Point, String> {
        self.hypr.get_cursor_pos()
    }

    fn move_cursor(&self, pt: Point) -> Result<(), String> {
        self.hypr.move_cursor(pt)
    }

    fn get_active_window(&self) -> Result<Value, String> {
        self.hypr.get_active_window()
    }

    fn focus_window_matching(&self, window_regex: &str) -> Result<bool, String> {
        self.hypr.focus_window_matching(window_regex)
    }
}

#[cfg(target_os = "linux")]
impl VirtualInputLike for HyprlandLinuxBackend {
    fn left_click(&self) {
        self.vinput.left_click();
    }

    fn right_click(&self) {
        self.vinput.right_click();
    }

    fn micro_nudge(&self) {
        self.vinput.micro_nudge();
    }

    fn press_ctrl_c(&self, advanced: bool) {
        self.vinput.press_ctrl_c(advanced);
    }

    fn shift_down(&self) {
        self.vinput.shift_down();
    }

    fn shift_up(&self) {
        self.vinput.shift_up();
    }

    fn alt_down(&self) {
        self.vinput.alt_down();
    }

    fn alt_up(&self) {
        self.vinput.alt_up();
    }

    fn type_text(&self, text: &str, replace: bool) -> Result<(), String> {
        self.vinput.type_text(text, replace)
    }
}

#[cfg(target_os = "linux")]
impl PlatformBackend for HyprlandLinuxBackend {
    fn backend_name(&self) -> &'static str {
        if self.hypr.has_direct_socket() {
            "Hyprland (direct socket)"
        } else {
            "Hyprland (hyprctl)"
        }
    }

    fn input_description(&self) -> &'static str {
        "/dev/uinput (direct kernel ioctls)"
    }

    fn bind_hotkeys(
        &self,
        primary_key: &str,
        on_primary: Arc<dyn Fn() + Send + Sync>,
        abort_key: Option<&str>,
        on_abort: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Result<Box<dyn HotkeyGuard>, String> {
        let hk = crate::hypr::HyprlandHotkeyListener::start(
            self.hypr.clone(),
            primary_key,
            on_primary,
            abort_key,
            on_abort,
        )?;
        Ok(Box::new(hk))
    }
}
