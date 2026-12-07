//! Native Windows Win32 backend (`SendInput`, `GetCursorPos`/`SetCursorPos`,
//! `GetForegroundWindow`, `EnumWindows`, `RegisterHotKey`) — zero external dependencies or setup.

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};
use windows_sys::Win32::Foundation::{BOOL, HWND, LPARAM, POINT};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_KEYUP, MOUSEEVENTF_LEFTDOWN,
    MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEINPUT,
    RegisterHotKey, SendInput, UnregisterHotKey, VK_CONTROL, VK_ESCAPE, VK_F6, VK_F7, VK_F8, VK_F9,
    VK_F10, VK_F11, VK_F12, VK_LSHIFT, VK_MENU, VK_PAUSE,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetCursorPos, GetForegroundWindow, GetWindowTextW, IsWindowVisible,
    MSG, PM_REMOVE, PeekMessageW, SetCursorPos, SetForegroundWindow, WM_HOTKEY,
};

use crate::hypr::{HyprLike, Point, window_matches};
use crate::platform::{HotkeyGuard, PlatformBackend};
use crate::uinput::VirtualInputLike;

fn key_name_to_vk(name: &str) -> Option<u32> {
    match name.to_ascii_lowercase().as_str() {
        "f6" => Some(VK_F6 as u32),
        "f7" => Some(VK_F7 as u32),
        "f8" => Some(VK_F8 as u32),
        "f9" => Some(VK_F9 as u32),
        "f10" => Some(VK_F10 as u32),
        "f11" => Some(VK_F11 as u32),
        "f12" => Some(VK_F12 as u32),
        "esc" | "escape" => Some(VK_ESCAPE as u32),
        "pause" => Some(VK_PAUSE as u32),
        _ => None,
    }
}

fn hwnd_to_json(hwnd: HWND) -> Value {
    if hwnd.is_null() {
        return Value::Object(Default::default());
    }
    let mut title_buf = [0u16; 256];
    let mut class_buf = [0u16; 256];
    let tlen = unsafe { GetWindowTextW(hwnd, title_buf.as_mut_ptr(), title_buf.len() as i32) };
    let clen = unsafe { GetClassNameW(hwnd, class_buf.as_mut_ptr(), class_buf.len() as i32) };
    let title = if tlen > 0 {
        OsString::from_wide(&title_buf[..tlen as usize])
            .to_string_lossy()
            .into_owned()
    } else {
        String::new()
    };
    let class = if clen > 0 {
        OsString::from_wide(&class_buf[..clen as usize])
            .to_string_lossy()
            .into_owned()
    } else {
        String::new()
    };
    json!({
        "address": format!("0x{:x}", hwnd as usize),
        "class": class,
        "title": title,
    })
}

fn send_mouse(flags: u32, dx: i32, dy: i32) {
    let input = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    unsafe {
        SendInput(1, &input, std::mem::size_of::<INPUT>() as i32);
    }
}

fn send_key(vk: u16, up: bool) {
    let input = INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: if up { KEYEVENTF_KEYUP } else { 0 },
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    unsafe {
        SendInput(1, &input, std::mem::size_of::<INPUT>() as i32);
    }
}

pub struct WindowsBackend;

impl WindowsBackend {
    pub fn new() -> Result<Self, String> {
        Ok(Self)
    }
}

impl HyprLike for WindowsBackend {
    fn get_cursor_pos(&self) -> Result<Point, String> {
        let mut pt = POINT { x: 0, y: 0 };
        let ok = unsafe { GetCursorPos(&mut pt) };
        if ok == 0 {
            return Err("Win32 GetCursorPos failed".into());
        }
        Ok(Point { x: pt.x, y: pt.y })
    }

    fn move_cursor(&self, pt: Point) -> Result<(), String> {
        let ok = unsafe { SetCursorPos(pt.x, pt.y) };
        if ok == 0 {
            return Err("Win32 SetCursorPos failed".into());
        }
        Ok(())
    }

    fn get_active_window(&self) -> Result<Value, String> {
        let hwnd = unsafe { GetForegroundWindow() };
        Ok(hwnd_to_json(hwnd))
    }

    fn focus_window_matching(&self, window_regex: &str) -> Result<bool, String> {
        struct SearchCtx<'a> {
            regex: &'a str,
            found: HWND,
        }
        unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
            let ctx = unsafe { &mut *(lparam as *mut SearchCtx<'_>) };
            if unsafe { IsWindowVisible(hwnd) } == 0 {
                return 1;
            }
            let info = hwnd_to_json(hwnd);
            if window_matches(&info, ctx.regex) {
                ctx.found = hwnd;
                return 0;
            }
            1
        }
        let mut ctx = SearchCtx {
            regex: window_regex,
            found: std::ptr::null_mut(),
        };
        unsafe {
            EnumWindows(Some(enum_cb), &mut ctx as *mut SearchCtx<'_> as LPARAM);
        }
        if !ctx.found.is_null() {
            unsafe {
                SetForegroundWindow(ctx.found);
            }
            return Ok(true);
        }
        Ok(false)
    }
}

impl VirtualInputLike for WindowsBackend {
    fn left_click(&self) {
        send_mouse(MOUSEEVENTF_LEFTDOWN, 0, 0);
        thread::sleep(Duration::from_millis(15));
        send_mouse(MOUSEEVENTF_LEFTUP, 0, 0);
    }

    fn right_click(&self) {
        send_mouse(MOUSEEVENTF_RIGHTDOWN, 0, 0);
        thread::sleep(Duration::from_millis(15));
        send_mouse(MOUSEEVENTF_RIGHTUP, 0, 0);
    }

    fn micro_nudge(&self) {
        send_mouse(MOUSEEVENTF_MOVE, 1, 0);
        thread::sleep(Duration::from_millis(5));
        send_mouse(MOUSEEVENTF_MOVE, -1, 0);
    }

    fn press_ctrl_c(&self, advanced: bool) {
        send_key(VK_CONTROL, false);
        if advanced {
            send_key(VK_MENU, false);
        }
        thread::sleep(Duration::from_millis(15));
        send_key(b'C' as u16, false);
        thread::sleep(Duration::from_millis(18));
        send_key(b'C' as u16, true);
        if advanced {
            send_key(VK_MENU, true);
        }
        send_key(VK_CONTROL, true);
    }

    fn shift_down(&self) {
        send_key(VK_LSHIFT, false);
    }

    fn shift_up(&self) {
        send_key(VK_LSHIFT, true);
    }

    fn alt_down(&self) {
        send_key(VK_MENU, false);
    }

    fn alt_up(&self) {
        send_key(VK_MENU, true);
    }
}

struct WinHotkeyGuard {
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl HotkeyGuard for WinHotkeyGuard {}

impl Drop for WinHotkeyGuard {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl PlatformBackend for WindowsBackend {
    fn backend_name(&self) -> &'static str {
        "Windows (Win32)"
    }

    fn input_description(&self) -> &'static str {
        "Win32 SendInput + RegisterHotKey"
    }

    fn bind_hotkeys(
        &self,
        primary_key: &str,
        on_primary: Arc<dyn Fn() + Send + Sync>,
        abort_key: Option<&str>,
        on_abort: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Result<Box<dyn HotkeyGuard>, String> {
        let p_vk = key_name_to_vk(primary_key)
            .ok_or_else(|| format!("Unsupported hotkey: {primary_key}"))?;
        let a_vk = match (abort_key, &on_abort) {
            (Some(k), Some(_)) => {
                Some(key_name_to_vk(k).ok_or_else(|| format!("Unsupported hotkey: {k}"))?)
            }
            _ => None,
        };

        let stop = Arc::new(AtomicBool::new(false));
        let stop_c = Arc::clone(&stop);
        let handle = thread::Builder::new()
            .name("poe-craft-win-hotkeys".into())
            .spawn(move || {
                // MOD_ALT=0x0001, MOD_CONTROL=0x0002, MOD_SHIFT=0x0004
                const MOD_COMBOS: [u32; 4] = [0, 0x0004, 0x0003, 0x0007];
                unsafe {
                    for (i, &mods) in MOD_COMBOS.iter().enumerate() {
                        let pid = (i as i32) + 1; // 1..=4
                        let _ = RegisterHotKey(std::ptr::null_mut(), pid, mods, p_vk);
                        if let Some(avk) = a_vk
                            && avk != p_vk
                        {
                            let aid = (i as i32) + 11; // 11..=14
                            let _ = RegisterHotKey(std::ptr::null_mut(), aid, mods, avk);
                        }
                    }
                }
                let mut msg: MSG = unsafe { std::mem::zeroed() };
                while !stop_c.load(Ordering::Relaxed) {
                    while unsafe { PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) }
                        != 0
                    {
                        if msg.message == WM_HOTKEY {
                            if (1..=4).contains(&msg.wParam) {
                                on_primary();
                            } else if (11..=14).contains(&msg.wParam)
                                && let Some(ref cb) = on_abort
                            {
                                cb();
                            }
                        }
                    }
                    thread::sleep(Duration::from_millis(5));
                }
                unsafe {
                    for i in 0..MOD_COMBOS.len() {
                        UnregisterHotKey(std::ptr::null_mut(), (i as i32) + 1);
                        if a_vk.is_some() {
                            UnregisterHotKey(std::ptr::null_mut(), (i as i32) + 11);
                        }
                    }
                }
            })
            .map_err(|e| format!("Failed to spawn Win32 hotkey thread: {e}"))?;

        Ok(Box::new(WinHotkeyGuard {
            stop,
            handle: Some(handle),
        }))
    }
}
