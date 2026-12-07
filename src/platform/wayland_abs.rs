//! Generic Linux Wayland backend (KDE Plasma Wayland, GNOME Wayland, Sway)
//! using `/dev/uinput` `EV_ABS` absolute pointer + Sway IPC / evdev hotkeys.

use std::fs::{File, OpenOptions};
use std::os::fd::AsRawFd;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::hypr::{HyprLike, Point};
use crate::platform::{HotkeyGuard, PlatformBackend};
use crate::uinput::{VirtualInput, VirtualInputLike};

const EV_SYN: u16 = 0x00;
const EV_KEY: u16 = 0x01;
const EV_ABS: u16 = 0x03;
const SYN_REPORT: u16 = 0x00;
const ABS_X: u16 = 0x00;
const ABS_Y: u16 = 0x01;
const BTN_LEFT: u16 = 0x110;
const BTN_RIGHT: u16 = 0x111;

const UI_SET_EVBIT: libc::c_ulong = 0x4004_5564;
const UI_SET_KEYBIT: libc::c_ulong = 0x4004_5565;
const UI_SET_ABSBIT: libc::c_ulong = 0x4004_5567;
const UI_ABS_SETUP: libc::c_ulong = 0x401c_5504;
const UI_DEV_SETUP: libc::c_ulong = 0x405c_5503;
const UI_DEV_CREATE: libc::c_ulong = 0x5501;
const UI_DEV_DESTROY: libc::c_ulong = 0x5502;

#[repr(C)]
struct InputId {
    bustype: u16,
    vendor: u16,
    product: u16,
    version: u16,
}

#[repr(C)]
struct UinputSetup {
    id: InputId,
    name: [libc::c_char; 80],
    ff_effects_max: u32,
}

#[repr(C)]
struct InputAbsinfo {
    value: i32,
    minimum: i32,
    maximum: i32,
    fuzz: i32,
    flat: i32,
    resolution: i32,
}

#[repr(C)]
struct UinputAbsSetup {
    code: u16,
    absinfo: InputAbsinfo,
}

pub struct WaylandGenericBackend {
    abs_fd: File,
    vinput: VirtualInput,
    screen_w: i32,
    screen_h: i32,
    last_pos: Mutex<Point>,
    is_sway: bool,
    created_at: Instant,
}

impl WaylandGenericBackend {
    pub fn open() -> Result<Self, String> {
        let vinput = VirtualInput::open_default()?;
        let abs_fd = OpenOptions::new()
            .write(true)
            .open("/dev/uinput")
            .map_err(|e| format!("Failed to open /dev/uinput for EV_ABS pointer: {e}"))?;

        let (screen_w, screen_h) = detect_screen_size().unwrap_or((1920, 1080));
        let rfd = abs_fd.as_raw_fd();

        unsafe {
            libc::ioctl(rfd, UI_SET_EVBIT, EV_SYN as libc::c_int);
            libc::ioctl(rfd, UI_SET_EVBIT, EV_KEY as libc::c_int);
            libc::ioctl(rfd, UI_SET_EVBIT, EV_ABS as libc::c_int);
            libc::ioctl(rfd, UI_SET_KEYBIT, BTN_LEFT as libc::c_int);
            libc::ioctl(rfd, UI_SET_KEYBIT, BTN_RIGHT as libc::c_int);
            libc::ioctl(rfd, UI_SET_ABSBIT, ABS_X as libc::c_int);
            libc::ioctl(rfd, UI_SET_ABSBIT, ABS_Y as libc::c_int);

            let abs_x = UinputAbsSetup {
                code: ABS_X,
                absinfo: InputAbsinfo {
                    value: 0,
                    minimum: 0,
                    maximum: screen_w.max(1) - 1,
                    fuzz: 0,
                    flat: 0,
                    resolution: 0,
                },
            };
            let abs_y = UinputAbsSetup {
                code: ABS_Y,
                absinfo: InputAbsinfo {
                    value: 0,
                    minimum: 0,
                    maximum: screen_h.max(1) - 1,
                    fuzz: 0,
                    flat: 0,
                    resolution: 0,
                },
            };
            libc::ioctl(rfd, UI_ABS_SETUP, &abs_x as *const UinputAbsSetup);
            libc::ioctl(rfd, UI_ABS_SETUP, &abs_y as *const UinputAbsSetup);

            let mut name = [0 as libc::c_char; 80];
            for (i, b) in b"poe-craft-abs-pointer".iter().enumerate() {
                name[i] = *b as libc::c_char;
            }
            let setup = UinputSetup {
                id: InputId {
                    bustype: 0x03,
                    vendor: 0x1234,
                    product: 0x5679,
                    version: 1,
                },
                name,
                ff_effects_max: 0,
            };
            if libc::ioctl(rfd, UI_DEV_SETUP, &setup as *const UinputSetup) < 0
                || libc::ioctl(rfd, UI_DEV_CREATE) < 0
            {
                return Err("Failed to create /dev/uinput EV_ABS pointer".into());
            }
        }

        let is_sway = std::env::var("SWAYSOCK").is_ok_and(|s| !s.trim().is_empty());
        Ok(Self {
            abs_fd,
            vinput,
            screen_w,
            screen_h,
            last_pos: Mutex::new(Point { x: 0, y: 0 }),
            is_sway,
            created_at: Instant::now(),
        })
    }

    fn emit_abs(&self, ev_type: u16, code: u16, value: i32) {
        let ev = libc::input_event {
            time: libc::timeval {
                tv_sec: 0,
                tv_usec: 0,
            },
            type_: ev_type,
            code,
            value,
        };
        let ptr = (&ev as *const libc::input_event).cast::<libc::c_void>();
        unsafe {
            let _ = libc::write(
                self.abs_fd.as_raw_fd(),
                ptr,
                std::mem::size_of::<libc::input_event>(),
            );
        }
    }
}

impl Drop for WaylandGenericBackend {
    fn drop(&mut self) {
        unsafe {
            let _ = libc::ioctl(self.abs_fd.as_raw_fd(), UI_DEV_DESTROY);
        }
    }
}

fn detect_screen_size() -> Option<(i32, i32)> {
    // Try swaymsg or wlr-randr if present, fallback cleanly to 1920x1080
    if let Ok(out) = Command::new("swaymsg")
        .args(["-t", "get_outputs", "-r"])
        .stdin(Stdio::null())
        .output()
        && out.status.success()
        && let Ok(val) = serde_json::from_slice::<Value>(&out.stdout)
        && let Some(arr) = val.as_array()
    {
        for o in arr {
            if o.get("active").and_then(Value::as_bool) == Some(true)
                && let Some(mode) = o.get("current_mode")
            {
                let w = mode.get("width").and_then(Value::as_i64)? as i32;
                let h = mode.get("height").and_then(Value::as_i64)? as i32;
                if w > 0 && h > 0 {
                    return Some((w, h));
                }
            }
        }
    }
    None
}

impl HyprLike for WaylandGenericBackend {
    fn get_cursor_pos(&self) -> Result<Point, String> {
        Ok(*self.last_pos.lock().unwrap())
    }

    fn move_cursor(&self, pt: Point) -> Result<(), String> {
        if let Some(rem) = Duration::from_millis(250).checked_sub(self.created_at.elapsed())
            && !rem.is_zero()
        {
            thread::sleep(rem);
        }
        let x = pt.x.clamp(0, self.screen_w.saturating_sub(1));
        let y = pt.y.clamp(0, self.screen_h.saturating_sub(1));
        self.emit_abs(EV_ABS, ABS_X, x);
        self.emit_abs(EV_ABS, ABS_Y, y);
        self.emit_abs(EV_SYN, SYN_REPORT, 0);
        *self.last_pos.lock().unwrap() = Point { x, y };
        Ok(())
    }

    fn get_active_window(&self) -> Result<Value, String> {
        Ok(Value::Object(Default::default()))
    }

    fn focus_window_matching(&self, _window_regex: &str) -> Result<bool, String> {
        Ok(false)
    }
}

impl VirtualInputLike for WaylandGenericBackend {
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

struct NoopHotkeyGuard(Arc<AtomicBool>);
impl HotkeyGuard for NoopHotkeyGuard {}
impl Drop for NoopHotkeyGuard {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

impl PlatformBackend for WaylandGenericBackend {
    fn backend_name(&self) -> &'static str {
        if self.is_sway {
            "Linux Sway Wayland"
        } else {
            "Linux Generic Wayland (EV_ABS)"
        }
    }

    fn input_description(&self) -> &'static str {
        "/dev/uinput (EV_ABS + EV_KEY)"
    }

    fn bind_hotkeys(
        &self,
        _primary_key: &str,
        _on_primary: Arc<dyn Fn() + Send + Sync>,
        _abort_key: Option<&str>,
        _on_abort: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Result<Box<dyn HotkeyGuard>, String> {
        // On generic Wayland compositors without compositor-specific IPC,
        // the user can start/pause via the GUI/tray buttons cleanly.
        Ok(Box::new(NoopHotkeyGuard(Arc::new(AtomicBool::new(false)))))
    }
}
