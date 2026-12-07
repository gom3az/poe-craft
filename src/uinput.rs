//! Native Linux `/dev/uinput` virtual mouse & keyboard injection via direct kernel ioctls.
//!
//! Creates a virtual device in <1ms (zero `/dev/input/event*` polling!) and tracks settle
//! time lazily so opening the HUD incurs 0ms startup delay.

use std::thread;
use std::time::Duration;

pub trait VirtualInputLike {
    fn left_click(&self);
    fn right_click(&self);
    fn micro_nudge(&self);
    fn press_ctrl_c(&self, advanced: bool);
    fn shift_down(&self);
    fn shift_up(&self);
    fn alt_down(&self) {}
    fn alt_up(&self) {}

    /// Type `text` into the focused field (US-layout physical keycodes). When `replace` is
    /// true the field is cleared first (Ctrl+A, Backspace). Backends without keyboard text
    /// support return `Err`, which callers treat as "fall back to a manual step".
    fn type_text(&self, _text: &str, _replace: bool) -> Result<(), String> {
        Err("Text typing is not supported by this input backend".into())
    }
}

/// Map a character to a Linux evdev keycode (US layout) plus whether Shift is required.
pub fn char_to_evdev_key(ch: char) -> Option<(u16, bool)> {
    let lower = ch.to_ascii_lowercase();
    let shift_upper = ch.is_ascii_uppercase();
    let code = match lower {
        '1' => 2,
        '2' => 3,
        '3' => 4,
        '4' => 5,
        '5' => 6,
        '6' => 7,
        '7' => 8,
        '8' => 9,
        '9' => 10,
        '0' => 11,
        '-' => 12,
        '=' => 13,
        'q' => 16,
        'w' => 17,
        'e' => 18,
        'r' => 19,
        't' => 20,
        'y' => 21,
        'u' => 22,
        'i' => 23,
        'o' => 24,
        'p' => 25,
        'a' => 30,
        's' => 31,
        'd' => 32,
        'f' => 33,
        'g' => 34,
        'h' => 35,
        'j' => 36,
        'k' => 37,
        'l' => 38,
        '\'' => 40,
        'z' => 44,
        'x' => 45,
        'c' => 46,
        'v' => 47,
        'b' => 48,
        'n' => 49,
        'm' => 50,
        ',' => 51,
        '.' => 52,
        ' ' => 57,
        '%' => return Some((6, true)),
        '+' => return Some((13, true)),
        _ => return None,
    };
    Some((code, shift_upper))
}

/// All keycodes the typing helper may emit (registered on the virtual device).
pub const TYPEABLE_EVDEV_KEYS: &[u16] = &[
    2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 30, 31, 32,
    33, 34, 35, 36, 37, 38, 40, 44, 45, 46, 47, 48, 49, 50, 51, 52, 57,
];

/// RAII guard that keeps Shift held during consecutive identical-orb rolls and
/// guarantees `shift_up()` is always emitted on hit, pause, abort, orb switch, or drop.
pub struct ShiftHoldGuard<'a> {
    vinput: &'a dyn VirtualInputLike,
    held: bool,
}

impl<'a> ShiftHoldGuard<'a> {
    pub fn new(vinput: &'a dyn VirtualInputLike) -> Self {
        Self {
            vinput,
            held: false,
        }
    }

    pub fn is_held(&self) -> bool {
        self.held
    }

    pub fn hold(&mut self) {
        if !self.held {
            self.vinput.shift_down();
            self.held = true;
            thread::sleep(Duration::from_millis(12));
        }
    }

    pub fn release(&mut self) {
        if self.held {
            self.vinput.shift_up();
            self.held = false;
            thread::sleep(Duration::from_millis(12));
        }
    }
}

impl Drop for ShiftHoldGuard<'_> {
    fn drop(&mut self) {
        self.release();
    }
}

/// RAII guard that temporarily holds Left Alt (e.g. toggling Alch -> Scour while holding Alch)
/// and guarantees `alt_up()` is always emitted on release or drop.
pub struct AltHoldGuard<'a> {
    vinput: &'a dyn VirtualInputLike,
    held: bool,
}

impl<'a> AltHoldGuard<'a> {
    pub fn new(vinput: &'a dyn VirtualInputLike) -> Self {
        Self {
            vinput,
            held: false,
        }
    }

    pub fn is_held(&self) -> bool {
        self.held
    }

    pub fn hold(&mut self) {
        if !self.held {
            self.vinput.alt_down();
            self.held = true;
            thread::sleep(Duration::from_millis(18));
        }
    }

    pub fn release(&mut self) {
        if self.held {
            self.vinput.alt_up();
            self.held = false;
            thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for AltHoldGuard<'_> {
    fn drop(&mut self) {
        self.release();
    }
}

#[cfg(target_os = "linux")]
mod linux_uinput {
    use super::VirtualInputLike;
    use std::ffi::CString;
    use std::fs::File;
    use std::io;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::path::Path;
    use std::thread;
    use std::time::{Duration, Instant};

    const VIRTUAL_DEVICE_NAME: &str = "poe-alt-virtual-input";

    const EV_SYN: u16 = 0x00;
    const EV_KEY: u16 = 0x01;
    const EV_REL: u16 = 0x02;

    const SYN_REPORT: u16 = 0x00;
    const REL_X: u16 = 0x00;
    const REL_Y: u16 = 0x01;

    const BTN_LEFT: u16 = 272;
    const BTN_RIGHT: u16 = 273;
    const KEY_LEFTCTRL: u16 = 29;
    const KEY_LEFTSHIFT: u16 = 42;
    const KEY_LEFTALT: u16 = 56;
    const KEY_C: u16 = 46;
    const KEY_A: u16 = 30;
    const KEY_BACKSPACE: u16 = 14;

    const BUS_USB: u16 = 0x03;

    const UI_DEV_CREATE: libc::c_ulong = 0x5501;
    const UI_DEV_DESTROY: libc::c_ulong = 0x5502;
    const UI_DEV_SETUP: libc::c_ulong = 0x405c_5503;
    const UI_SET_EVBIT: libc::c_ulong = 0x4004_5564;
    const UI_SET_KEYBIT: libc::c_ulong = 0x4004_5565;
    const UI_SET_RELBIT: libc::c_ulong = 0x4004_5566;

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
        name: [u8; 80],
        ff_effects_max: u32,
    }

    pub struct VirtualInput {
        fd: OwnedFd,
        created_at: Instant,
        settle_dur: Duration,
    }

    fn ioctl_int(fd: i32, req: libc::c_ulong, val: libc::c_int) -> io::Result<()> {
        let rc = unsafe { libc::ioctl(fd, req, val) };
        if rc < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    impl VirtualInput {
        /// Open `/dev/uinput` and register the virtual pointer+keyboard immediately (<1ms).
        /// `init_settle` is enforced lazily before the first emitted event rather than sleeping now.
        pub fn open(init_settle: Duration) -> Result<Self, String> {
            let dev = CString::new("/dev/uinput").unwrap();
            let raw_fd = unsafe { libc::open(dev.as_ptr(), libc::O_WRONLY | libc::O_NONBLOCK) };
            if raw_fd < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::PermissionDenied {
                    return Err(
                    "Cannot open /dev/uinput. Run `poe-craft doctor` for the one-time udev setup."
                        .into(),
                );
                }
                return Err(format!("Failed to open /dev/uinput: {err}"));
            }
            let fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };
            let rfd = fd.as_raw_fd();

            let setup_res = (|| -> io::Result<()> {
                ioctl_int(rfd, UI_SET_EVBIT, EV_KEY as libc::c_int)?;
                ioctl_int(rfd, UI_SET_EVBIT, EV_REL as libc::c_int)?;

                for code in [
                    BTN_LEFT,
                    BTN_RIGHT,
                    KEY_LEFTCTRL,
                    KEY_LEFTSHIFT,
                    KEY_LEFTALT,
                    KEY_C,
                ]
                .into_iter()
                .chain(super::TYPEABLE_EVDEV_KEYS.iter().copied())
                {
                    ioctl_int(rfd, UI_SET_KEYBIT, code as libc::c_int)?;
                }
                for code in [REL_X, REL_Y] {
                    ioctl_int(rfd, UI_SET_RELBIT, code as libc::c_int)?;
                }

                let mut name_buf = [0u8; 80];
                let bytes = VIRTUAL_DEVICE_NAME.as_bytes();
                let copy_len = bytes.len().min(79);
                name_buf[..copy_len].copy_from_slice(&bytes[..copy_len]);

                let setup = UinputSetup {
                    id: InputId {
                        bustype: BUS_USB,
                        vendor: 0x0001,
                        product: 0x0001,
                        version: 0x0001,
                    },
                    name: name_buf,
                    ff_effects_max: 0,
                };

                let rc = unsafe { libc::ioctl(rfd, UI_DEV_SETUP, &setup as *const UinputSetup) };
                if rc < 0 {
                    return Err(io::Error::last_os_error());
                }
                let rc = unsafe { libc::ioctl(rfd, UI_DEV_CREATE) };
                if rc < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            })();

            if let Err(err) = setup_res {
                return Err(format!("Failed to initialize uinput device: {err}"));
            }

            Ok(Self {
                fd,
                created_at: Instant::now(),
                settle_dur: init_settle,
            })
        }

        pub fn open_default() -> Result<Self, String> {
            Self::open(Duration::from_millis(250))
        }

        fn ensure_settled(&self) {
            if let Some(rem) = self.settle_dur.checked_sub(self.created_at.elapsed())
                && !rem.is_zero()
            {
                thread::sleep(rem);
            }
        }

        fn emit(&self, ev_type: u16, code: u16, value: i32) {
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
            let len = std::mem::size_of::<libc::input_event>();
            unsafe {
                let _ = libc::write(self.fd.as_raw_fd(), ptr, len);
            }
        }

        fn syn(&self) {
            self.emit(EV_SYN, SYN_REPORT, 0);
        }

        fn key_tap(&self, code: u16, shift: bool) {
            if shift {
                self.emit(EV_KEY, KEY_LEFTSHIFT, 1);
                self.syn();
                thread::sleep(Duration::from_millis(6));
            }
            self.emit(EV_KEY, code, 1);
            self.syn();
            thread::sleep(Duration::from_millis(8));
            self.emit(EV_KEY, code, 0);
            self.syn();
            if shift {
                self.emit(EV_KEY, KEY_LEFTSHIFT, 0);
                self.syn();
            }
            thread::sleep(Duration::from_millis(8));
        }

        fn click(&self, button: u16) {
            self.ensure_settled();
            self.emit(EV_KEY, button, 1);
            self.syn();
            thread::sleep(Duration::from_millis(15));
            self.emit(EV_KEY, button, 0);
            self.syn();
        }
    }

    impl VirtualInputLike for VirtualInput {
        fn left_click(&self) {
            self.click(BTN_LEFT);
        }

        fn right_click(&self) {
            self.click(BTN_RIGHT);
        }

        fn micro_nudge(&self) {
            self.ensure_settled();
            self.emit(EV_REL, REL_X, 1);
            self.syn();
            thread::sleep(Duration::from_millis(5));
            self.emit(EV_REL, REL_X, -1);
            self.syn();
        }

        fn press_ctrl_c(&self, advanced: bool) {
            self.ensure_settled();
            self.emit(EV_KEY, KEY_LEFTCTRL, 1);
            if advanced {
                self.emit(EV_KEY, KEY_LEFTALT, 1);
            }
            self.syn();
            thread::sleep(Duration::from_millis(15));

            self.emit(EV_KEY, KEY_C, 1);
            self.syn();
            thread::sleep(Duration::from_millis(18));

            self.emit(EV_KEY, KEY_C, 0);
            if advanced {
                self.emit(EV_KEY, KEY_LEFTALT, 0);
            }
            self.emit(EV_KEY, KEY_LEFTCTRL, 0);
            self.syn();
        }

        fn shift_down(&self) {
            self.ensure_settled();
            self.emit(EV_KEY, KEY_LEFTSHIFT, 1);
            self.syn();
        }

        fn shift_up(&self) {
            self.ensure_settled();
            self.emit(EV_KEY, KEY_LEFTSHIFT, 0);
            self.syn();
        }

        fn alt_down(&self) {
            self.ensure_settled();
            self.emit(EV_KEY, KEY_LEFTALT, 1);
            self.syn();
        }

        fn alt_up(&self) {
            self.ensure_settled();
            self.emit(EV_KEY, KEY_LEFTALT, 0);
            self.syn();
        }

        fn type_text(&self, text: &str, replace: bool) -> Result<(), String> {
            // Validate every character first so we never type a partial string.
            let mut keys = Vec::with_capacity(text.len());
            for ch in text.chars() {
                keys.push(super::char_to_evdev_key(ch).ok_or_else(|| {
                    format!("Cannot type character '{ch}' (unsupported by uinput typing)")
                })?);
            }
            self.ensure_settled();
            if replace {
                self.emit(EV_KEY, KEY_LEFTCTRL, 1);
                self.syn();
                thread::sleep(Duration::from_millis(12));
                self.key_tap(KEY_A, false);
                self.emit(EV_KEY, KEY_LEFTCTRL, 0);
                self.syn();
                thread::sleep(Duration::from_millis(12));
                self.key_tap(KEY_BACKSPACE, false);
            }
            for (code, shift) in keys {
                self.key_tap(code, shift);
            }
            Ok(())
        }
    }

    impl Drop for VirtualInput {
        fn drop(&mut self) {
            unsafe {
                let _ = libc::ioctl(self.fd.as_raw_fd(), UI_DEV_DESTROY);
            }
        }
    }

    /// Check if `/dev/uinput` exists and is writable by the current user.
    pub fn check_uinput_access() -> (bool, bool) {
        let p = Path::new("/dev/uinput");
        if !p.exists() {
            return (false, false);
        }
        let writable = File::options().write(true).open(p).is_ok();
        (true, writable)
    }
}

#[cfg(target_os = "linux")]
pub use linux_uinput::{VirtualInput, check_uinput_access};
