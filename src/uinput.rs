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
}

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
                ] {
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
